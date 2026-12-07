//! Private inherited pipes carry bounded Portal RGB frames and input events.
use super::{capture::Frame, encoder::Stop, input, proto::Msg};
use anyhow::{Context, Result, ensure};
use std::{
    io::{Read, Write},
    process::{ChildStdin, ChildStdout, Command, Stdio},
    sync::Arc,
};
pub struct PortalCapture {
    output: ChildStdout,
}
pub struct PortalInput {
    input: ChildStdin,
    width: u16,
    height: u16,
}
pub fn open(read_only: bool, stop: Arc<Stop>) -> Result<(PortalCapture, PortalInput)> {
    let mut command = Command::new("python3");
    command.args(["-u", "-c", include_str!("portal_helper.py")]);
    if read_only {
        command.arg("--read-only");
    }
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .context("start Portal helper (python3-gi, GStreamer and PipeWire plugins required)")?;
    let output = child.stdout.take().unwrap();
    let input = child.stdin.take().unwrap();
    stop.register(child);
    Ok((
        PortalCapture { output },
        PortalInput {
            input,
            width: 0,
            height: 0,
        },
    ))
}
impl PortalCapture {
    pub fn frame(&mut self) -> Result<Frame> {
        let mut header = [0; 16];
        self.output
            .read_exact(&mut header)
            .context("Portal frame unavailable; authorization may have been denied or closed")?;
        ensure!(&header[..4] == b"RCFR", "invalid Portal frame header");
        let width = u32::from_be_bytes(header[4..8].try_into().unwrap());
        let height = u32::from_be_bytes(header[8..12].try_into().unwrap());
        let length = u32::from_be_bytes(header[12..16].try_into().unwrap());
        ensure!(
            width > 0 && height > 0 && width <= 65535 && height <= 65535,
            "invalid Portal frame dimensions"
        );
        let expected = u64::from(width) * u64::from(height) * 3;
        ensure!(
            expected == u64::from(length) && expected <= 256 * 1024 * 1024,
            "excessive or invalid Portal frame size"
        );
        let mut rgb = vec![0; length as usize];
        self.output.read_exact(&mut rgb)?;
        Ok(Frame {
            width: width as u16,
            height: height as u16,
            rgb,
        })
    }
}
impl PortalInput {
    pub fn dimensions(&mut self, width: u16, height: u16) {
        self.width = width;
        self.height = height;
    }
    pub fn apply(&mut self, msg: &Msg) -> Result<()> {
        use serde_json::json;
        let message = match msg {
            Msg::MouseMove { x, y } => {
                json!({"type":"move","x":f64::from(*x)/65535.0,"y":f64::from(*y)/65535.0})
            }
            Msg::MouseDelta { dx, dy } => json!({"type":"delta","dx":dx,"dy":dy}),
            Msg::MouseButton { button, down } => {
                let button = match button {
                    0 => 272,
                    1 => 273,
                    2 => 274,
                    3 => 275,
                    4 => 276,
                    _ => return Ok(()),
                };
                json!({"type":"button","button":button,"down":down})
            }
            Msg::Key { scan, down } => {
                let key = input::evdev(*scan).context("unsupported Set-1 key")?;
                json!({"type":"key","key":key,"down":down})
            }
            Msg::Wheel { delta, horizontal } => {
                let steps = f64::from(*delta) / 120.0;
                json!({"type":"wheel","dx":if *horizontal {steps*15.0}else{0.0},"dy":if *horizontal{0.0}else{-steps*15.0}})
            }
            Msg::TextInput { text } => json!({"type":"text","text":text}),
            Msg::ReleaseAll => json!({"type":"release"}),
            _ => return Ok(()),
        };
        serde_json::to_writer(&mut self.input, &message)?;
        self.input.write_all(b"\n")?;
        self.input.flush()?;
        Ok(())
    }
}
impl Drop for PortalInput {
    fn drop(&mut self) {
        let _ = self.apply(&Msg::ReleaseAll);
    }
}
