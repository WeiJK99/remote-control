//! User-session monitor capture and playback, shared Opus/PCM24 wire format.
#[allow(dead_code, unused_imports)]
#[path = "../audio/codec.rs"]
mod codec;
#[allow(dead_code, unused_imports)]
#[path = "../audio/red.rs"]
pub(crate) mod red;
use super::proto::AudioCfg;
use anyhow::{Context, Result, ensure};
use bytes::Bytes;
use codec::{CODEC_PCM24, FRAME_SAMPLES, SAMPLE_RATE};
use iroh::endpoint::Connection;
use std::{
    io::{Read, Write},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::mpsc;
struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
fn nonblocking(fd: std::os::fd::RawFd) -> Result<()> {
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    ensure!(
        flags >= 0 && unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } >= 0,
        "set audio pipe nonblocking"
    );
    Ok(())
}
fn monitor() -> Result<String> {
    let out = Command::new("pactl")
        .env("LC_ALL", "C")
        .arg("info")
        .output()
        .context("pactl (install pulseaudio-utils)")?;
    ensure!(
        out.status.success(),
        "PulseAudio/PipeWire user audio server unavailable"
    );
    let info = String::from_utf8(out.stdout)?;
    let sink = info
        .lines()
        .find_map(|s| s.strip_prefix("Default Sink: "))
        .context("default audio sink missing")?;
    Ok(format!("{sink}.monitor"))
}
pub struct AudioHost {
    config: Arc<Mutex<AudioCfg>>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl AudioHost {
    pub fn start(conn: Connection, red_level: Arc<std::sync::atomic::AtomicU8>) -> Result<Self> {
        let config = Arc::new(Mutex::new(AudioCfg {
            enabled: false,
            ..Default::default()
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let (c, s) = (config.clone(), stop.clone());
        let rt = tokio::runtime::Handle::current();
        let thread = std::thread::Builder::new()
            .name("linux-audio-capture".into())
            .spawn(move || {
                if let Err(e) = capture(conn, c, s, red_level, rt) {
                    eprintln!("Audio capture unavailable: {e:#}");
                }
            })?;
        Ok(Self {
            config,
            stop,
            thread: Some(thread),
        })
    }
    pub fn configure(&self, mut cfg: AudioCfg) {
        cfg.channels = cfg.channels.clamp(1, 2);
        *self.config.lock().unwrap() = cfg;
    }
}
impl Drop for AudioHost {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
fn capture(
    conn: Connection,
    config: Arc<Mutex<AudioCfg>>,
    stop: Arc<AtomicBool>,
    red_level: Arc<std::sync::atomic::AtomicU8>,
    rt: tokio::runtime::Handle,
) -> Result<()> {
    use std::os::fd::AsRawFd;
    let _runtime = rt.enter();
    let mut previous = None;
    let mut process: Option<Process> = None;
    let mut pipe = None;
    let mut encoder = codec::Encoder::new(2)?;
    let mut red = red::RedEncoder::new();
    let mut seq = 0u16;
    let mut bytes = Vec::new();
    let mut buffer = [0; 16384];
    let began = Instant::now();
    let mut stream: Option<iroh::endpoint::SendStream> = None;
    while !stop.load(Ordering::Acquire) && conn.close_reason().is_none() {
        let cfg = *config.lock().unwrap();
        // Host speaker volume is intentionally left untouched; capture is a monitor stream.
        let rate = if cfg.lossless && cfg.max_rate_hz > 0 {
            codec::normalize_lossless_rate(cfg.max_rate_hz).min(SAMPLE_RATE)
        } else {
            SAMPLE_RATE
        };
        let spec = (cfg.enabled, cfg.channels, cfg.lossless, rate);
        if previous != Some(spec) {
            drop(pipe.take());
            drop(process.take());
            bytes.clear();
            red.reset();
            if let Some(mut s) = stream.take() {
                let _: Result<(), _> = iroh::endpoint::SendStream::finish(&mut s);
            }
            if cfg.enabled {
                let source = monitor()?;
                let mut child = Command::new("parec")
                    .args([
                        "--raw",
                        "--format=float32le",
                        &format!("--rate={rate}"),
                        &format!("--channels={}", cfg.channels),
                        "--latency-msec=40",
                        &format!("--device={source}"),
                    ])
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::inherit())
                    .spawn()?;
                let output = child.stdout.take().unwrap();
                nonblocking(output.as_raw_fd())?;
                pipe = Some(output);
                process = Some(Process(child));
            }
            previous = Some(spec);
        }
        let Some(output) = pipe.as_mut() else {
            std::thread::sleep(Duration::from_millis(20));
            continue;
        };
        match output.read(&mut buffer) {
            Ok(0) => anyhow::bail!("audio monitor closed"),
            Ok(n) => bytes.extend_from_slice(&buffer[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            }
            Err(e) => return Err(e.into()),
        }
        let size = (rate as usize / 50) * usize::from(cfg.channels) * 4;
        while bytes.len() >= size {
            let pcm: Vec<f32> = bytes
                .drain(..size)
                .collect::<Vec<_>>()
                .chunks_exact(4)
                .map(|b| f32::from_le_bytes(b.try_into().unwrap()))
                .collect();
            if cfg.lossless {
                let mut body = vec![CODEC_PCM24];
                body.extend_from_slice(&seq.to_be_bytes());
                body.push(cfg.channels);
                body.extend_from_slice(&rate.to_be_bytes());
                let mut samples = Vec::new();
                codec::encode_pcm24(&pcm, &mut samples);
                body.extend(samples);
                let result = rt.block_on(tokio::time::timeout(Duration::from_secs(1), async {
                    let mut s = match stream.take() {
                        Some(s) => s,
                        None => {
                            let mut s = conn.open_uni().await?;
                            s.set_priority(10)?;
                            s.write_all(&[super::proto::STREAM_AUDIO]).await?;
                            s
                        }
                    };
                    let result = tokio::time::timeout(Duration::from_secs(1), async {
                        s.write_all(&(body.len() as u32).to_be_bytes()).await?;
                        s.write_all(&body).await
                    })
                    .await;
                    match result {
                        Ok(Ok(())) => Ok(s),
                        _ => anyhow::bail!("lossless audio stream stalled"),
                    }
                }));
                stream = Some(result.context("lossless audio stream stalled")??);
            } else {
                let level = red_level.load(Ordering::Relaxed);
                encoder.set_red_level(level);
                let mut packet = [0; codec::MAX_PACKET_BYTES];
                let n = encoder.encode(cfg.channels, &pcm, &mut packet)?;
                let packet = red.encode_with_limit(
                    seq,
                    cfg.channels,
                    &packet[..n],
                    level,
                    began.elapsed().as_millis() as u64,
                    conn.max_datagram_size()
                        .unwrap_or(1200)
                        .min(red::MAX_RED_DATAGRAM),
                );
                let _ = conn.send_datagram(packet.into());
            }
            seq = seq.wrapping_add(1);
        }
    }
    Ok(())
}

pub struct Player {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl Player {
    pub fn start(mut packets: mpsc::Receiver<Bytes>) -> Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let state = stop.clone();
        let thread = std::thread::Builder::new()
            .name("linux-audio-player".into())
            .spawn(move || {
                let result = (|| -> Result<()> {
                    use std::os::fd::AsRawFd;
                    let mut child = Command::new("pacat")
                        .args([
                            "--playback",
                            "--raw",
                            "--format=float32le",
                            "--rate=48000",
                            "--channels=2",
                            "--latency-msec=60",
                        ])
                        .stdin(Stdio::piped())
                        .stdout(Stdio::null())
                        .stderr(Stdio::inherit())
                        .spawn()
                        .context("pacat playback (pulseaudio-utils)")?;
                    let mut input = child.stdin.take().unwrap();
                    let _process = Process(child);
                    nonblocking(input.as_raw_fd())?;
                    let mut decoder = codec::Decoder::new(2)?;
                    let mut expected = None::<u16>;
                    let mut pending = Vec::<u8>::new();
                    let mut pcm = vec![0.0; FRAME_SAMPLES * 2];
                    let mut resampler = codec::DownmixResampler::new();
                    while !state.load(Ordering::Acquire) {
                        // Drop old queued audio after a decoder stall instead of growing latency.
                        while packets.len() > 50 {
                            let _ = packets.try_recv();
                            expected = None;
                        }
                        for _ in 0..8 {
                            let d = match packets.try_recv() {
                                Ok(d) => d,
                                Err(mpsc::error::TryRecvError::Disconnected) => return Ok(()),
                                Err(_) => break,
                            };
                            let mut stereo = Vec::new();
                            if d.first() == Some(&rc_stream::wire::T_AUDIO_PCM24) {
                                if d.len() < 8 {
                                    continue;
                                }
                                let ch = d[3].clamp(1, 2) as usize;
                                let rate = u32::from_be_bytes(d[4..8].try_into()?);
                                if !(8000..=192000).contains(&rate) {
                                    continue;
                                }
                                let mut source = Vec::new();
                                codec::decode_pcm24(&d[8..], &mut source);
                                resampler.process_f32(&source, rate, ch, 48000, 2, &mut stereo);
                            } else if let Some(frames) = red::decode_audio_datagram(&d) {
                                for frame in frames {
                                    if let Some(next) = expected {
                                        let delta = frame.seq.wrapping_sub(next) as i16;
                                        if delta < 0 {
                                            continue;
                                        }
                                        for _ in 0..delta.min(3) {
                                            let n = decoder.decode_plc(&mut pcm)?;
                                            for p in pcm[..n * decoder.channels() as usize]
                                                .chunks_exact(decoder.channels() as usize)
                                            {
                                                stereo.extend([p[0], *p.get(1).unwrap_or(&p[0])]);
                                            }
                                        }
                                    }
                                    let n = decoder.decode(frame.ch, &frame.payload, &mut pcm)?;
                                    for p in
                                        pcm[..n * frame.ch as usize].chunks_exact(frame.ch as usize)
                                    {
                                        stereo.extend([p[0], *p.get(1).unwrap_or(&p[0])]);
                                    }
                                    expected = Some(frame.seq.wrapping_add(1));
                                }
                            }
                            if pending.len() + stereo.len() * 4 > 96000 {
                                pending.clear();
                            }
                            pending.extend(stereo.into_iter().flat_map(f32::to_le_bytes));
                        }
                        if !pending.is_empty() {
                            match input.write(&pending) {
                                Ok(n) => {
                                    pending.drain(..n);
                                }
                                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                                Err(e) => return Err(e.into()),
                            }
                        }
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Ok(())
                })();
                if let Err(e) = result {
                    eprintln!("Audio playback unavailable: {e:#}");
                }
            })?;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
}
impl Drop for Player {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
pub async fn receive_lossless(
    mut recv: iroh::endpoint::RecvStream,
    tx: mpsc::Sender<Bytes>,
) -> Result<()> {
    loop {
        let mut head = [0; 4];
        if recv.read_exact(&mut head).await.is_err() {
            return Ok(());
        }
        let len = u32::from_be_bytes(head) as usize;
        ensure!((8..=65536).contains(&len), "invalid lossless audio size");
        let mut body = vec![0; len];
        recv.read_exact(&mut body).await?;
        ensure!(body[0] == CODEC_PCM24, "unknown lossless codec");
        body[0] = rc_stream::wire::T_AUDIO_PCM24;
        let _ = tx.try_send(body.into());
    }
}
