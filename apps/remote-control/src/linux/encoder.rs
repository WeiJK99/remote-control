//! Bounded Annex-B framing and a supervised FFmpeg H.264 encoder.
use anyhow::{Context, Result, ensure};
use std::{
    io::{Read, Write},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

#[derive(Default)]
pub struct Stop {
    pub stopped: AtomicBool,
    children: Mutex<Vec<Child>>,
}
impl Stop {
    pub fn register(&self, mut child: Child) {
        let mut children = self.children.lock().unwrap();
        children.retain_mut(|c| c.try_wait().ok().flatten().is_none());
        if self.stopped.load(Ordering::Acquire) {
            let _ = child.kill();
            let _ = child.wait();
        } else {
            children.push(child);
        }
    }
    pub fn shutdown(&self) {
        self.stopped.store(true, Ordering::Release);
        for mut child in self.children.lock().unwrap().drain(..) {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}
pub struct Lifetime(pub Arc<Stop>);
impl Drop for Lifetime {
    fn drop(&mut self) {
        self.0.shutdown();
    }
}

#[derive(Default)]
pub struct AnnexB {
    buffer: Vec<u8>,
}
fn nals(data: &[u8]) -> Vec<(usize, u8)> {
    let mut result = Vec::new();
    let mut i = 0;
    while i + 3 < data.len() {
        let prefix = if data[i..].starts_with(&[0, 0, 0, 1]) {
            4
        } else if data[i..].starts_with(&[0, 0, 1]) {
            3
        } else {
            i += 1;
            continue;
        };
        if let Some(header) = data.get(i + prefix) {
            result.push((i, header & 31));
        }
        i += prefix + 1;
    }
    result
}
impl AnnexB {
    pub fn push(&mut self, data: &[u8]) -> Result<Vec<Vec<u8>>> {
        ensure!(
            self.buffer
                .len()
                .checked_add(data.len())
                .is_some_and(|n| n <= 16 * 1024 * 1024),
            "H.264 access unit exceeds 16 MiB"
        );
        self.buffer.extend_from_slice(data);
        let mut frames = Vec::new();
        loop {
            let mut auds = nals(&self.buffer)
                .into_iter()
                .filter(|(_, kind)| *kind == 9);
            if auds.next().is_none() {
                break;
            }
            let Some((next, _)) = auds.next() else {
                break;
            };
            frames.push(self.buffer.drain(..next).collect());
        }
        Ok(frames)
    }
    pub fn finish(&mut self) -> Option<Vec<u8>> {
        nals(&self.buffer)
            .iter()
            .any(|(_, kind)| matches!(*kind, 1 | 5))
            .then(|| std::mem::take(&mut self.buffer))
    }
}
pub fn key_frame(data: &[u8]) -> bool {
    nals(data).iter().any(|(_, kind)| *kind == 5)
}

pub struct Encoder {
    input: ChildStdin,
    pid: u32,
    stop: Arc<Stop>,
    output_thread: Option<std::thread::JoinHandle<()>>,
}
impl Encoder {
    pub fn start(
        width: u16,
        height: u16,
        out_width: u16,
        out_height: u16,
        fps: u32,
        kbps: u32,
        stop: Arc<Stop>,
        on_frame: impl Fn(Vec<u8>) -> Result<()> + Send + 'static,
    ) -> Result<Self> {
        let mut child = Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-nostdin",
                "-f",
                "rawvideo",
                "-pixel_format",
                "rgb24",
                "-video_size",
                &format!("{width}x{height}"),
                "-framerate",
                &fps.to_string(),
                "-i",
                "pipe:0",
                "-an",
                "-vf",
                &format!("scale={out_width}:{out_height}:flags=fast_bilinear"),
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-tune",
                "zerolatency",
                "-pix_fmt",
                "yuv420p",
                "-b:v",
                &format!("{kbps}k"),
                "-maxrate",
                &format!("{kbps}k"),
                "-bufsize",
                &format!("{}k", kbps.max(100)),
                "-g",
                &fps.to_string(),
                "-bf",
                "0",
                "-x264-params",
                "aud=1:repeat-headers=1:scenecut=0",
                "-f",
                "h264",
                "-flush_packets",
                "1",
                "pipe:1",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .context("start ffmpeg (install ffmpeg with libx264 support)")?;
        let pid = child.id();
        let input = child.stdin.take().unwrap();
        let mut output = child.stdout.take().unwrap();
        stop.register(child);
        let state = stop.clone();
        let output_thread = std::thread::Builder::new()
            .name("h264-output".into())
            .spawn(move || {
                let result = (|| -> Result<()> {
                    let mut parser = AnnexB::default();
                    let mut buffer = [0; 65536];
                    loop {
                        let count = output.read(&mut buffer)?;
                        if count == 0 {
                            break;
                        }
                        for frame in parser.push(&buffer[..count])? {
                            if state.stopped.load(Ordering::Acquire) {
                                return Ok(());
                            }
                            on_frame(frame)?;
                        }
                    }
                    if !state.stopped.load(Ordering::Acquire) {
                        if let Some(frame) = parser.finish() {
                            on_frame(frame)?;
                        }
                    }
                    Ok(())
                })();
                if let Err(e) = result {
                    eprintln!("H.264 output: {e:#}");
                    state.shutdown();
                }
            })?;
        Ok(Self {
            input,
            pid,
            stop,
            output_thread: Some(output_thread),
        })
    }
    pub fn write(&mut self, rgb: &[u8]) -> Result<()> {
        self.input
            .write_all(rgb)
            .context("write RGB frame to ffmpeg")
    }
}
impl Drop for Encoder {
    fn drop(&mut self) {
        {
            let mut children = self.stop.children.lock().unwrap();
            if let Some(index) = children.iter().position(|c| c.id() == self.pid) {
                let mut child = children.swap_remove(index);
                let _ = child.kill();
                let _ = child.wait();
            }
        }
        // Join outside the process lock: an output failure also calls shutdown.
        if let Some(output_thread) = self.output_thread.take() {
            let _ = output_thread.join();
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn access_units_survive_every_chunk_boundary() {
        let first = [0, 0, 0, 1, 9, 240, 0, 0, 1, 7, 99, 0, 0, 1, 5, 1, 2];
        let second = [0, 0, 1, 9, 240, 0, 0, 0, 1, 1, 3, 4];
        let all = [first.as_slice(), second.as_slice()].concat();
        for split in 0..=all.len() {
            let mut parser = AnnexB::default();
            let mut out = parser.push(&all[..split]).unwrap();
            out.extend(parser.push(&all[split..]).unwrap());
            out.push(parser.finish().unwrap());
            assert_eq!(out, vec![first.to_vec(), second.to_vec()]);
            assert!(key_frame(&out[0]));
            assert!(!key_frame(&out[1]));
        }
    }
    #[test]
    fn rejects_unbounded_encoder_output() {
        assert!(
            AnnexB::default()
                .push(&vec![0; 16 * 1024 * 1024 + 1])
                .is_err()
        );
    }
}
