//! Linux GTK viewer using shared frame recovery and transport feedback.
use super::{
    encoder::{Lifetime, Stop},
    proto::{self, Msg, Quality, VdisplayHello},
    video_rx::{self, FrameQueue, RxCounters},
};
use anyhow::{Context, Result, bail, ensure};
use clap::Args;
use iroh::{EndpointId, SecretKey};
use std::{
    io::{BufRead, BufReader, Write},
    net::SocketAddr,
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::mpsc;
#[derive(Args)]
pub struct ViewArgs {
    /// Host's device identity (from its id command or LAN discovery).
    pub device: EndpointId,
    /// Direct host address, for example 192.168.1.112:47822.
    #[arg(long)]
    pub addr: SocketAddr,
    #[arg(long)]
    pub read_only: bool,
    #[arg(long)]
    pub no_clipboard: bool,
    #[arg(long)]
    pub no_audio: bool,
    #[arg(long)]
    pub lossless_audio: bool,
    #[arg(long,default_value_t=30,value_parser=clap::value_parser!(u8).range(1..=60))]
    pub fps: u8,
}
fn event(value: serde_json::Value) -> Result<Msg> {
    let integer =
        |key: &str| -> Result<i64> { value[key].as_i64().with_context(|| format!("input {key}")) };
    let down = || -> Result<bool> { value["down"].as_bool().context("input down") };
    Ok(match value["type"].as_str().context("input type")? {
        "release" => Msg::ReleaseAll,
        "move" => Msg::MouseMove {
            x: u16::try_from(integer("x")?)?,
            y: u16::try_from(integer("y")?)?,
        },
        "button" => Msg::MouseButton {
            button: u8::try_from(integer("button")?)?,
            down: down()?,
        },
        "key" => {
            let evdev = u16::try_from(integer("evdev")?)?;
            let scan = (1..=0xe0ff)
                .find(|scan| super::input::evdev(*scan) == Some(evdev))
                .context("unsupported evdev key")?;
            Msg::Key {
                scan,
                down: down()?,
            }
        }
        "wheel" => Msg::Wheel {
            delta: i16::try_from(integer("delta")?)?,
            horizontal: value["horizontal"].as_bool().context("input horizontal")?,
        },
        _ => bail!("unknown viewer event"),
    })
}
struct ViewConnection(iroh::endpoint::Connection);
impl Drop for ViewConnection {
    fn drop(&mut self) {
        self.0.close(0u32.into(), b"viewer ended");
    }
}
struct FrameLifetime(Arc<FrameQueue>);
impl Drop for FrameLifetime {
    fn drop(&mut self) {
        self.0.close();
    }
}
struct ReceiveTask(tokio::task::JoinHandle<()>);
impl Drop for ReceiveTask {
    fn drop(&mut self) {
        self.0.abort();
    }
}
pub async fn run(device_key: SecretKey, args: ViewArgs) -> Result<()> {
    super::trace::init("view");
    let session_key = SecretKey::generate();
    let proof = super::proof::issue(&device_key, session_key.public());
    let endpoint = super::net::endpoint(session_key, 0, super::cc::Floor::new()).await?;
    let connection = tokio::time::timeout(
        Duration::from_secs(15),
        endpoint.connect(
            iroh::EndpointAddr::new(args.device).with_ip_addr(args.addr),
            proto::ALPN,
        ),
    )
    .await??;
    let _connection_guard = ViewConnection(connection.clone());
    let (mut send, recv) = connection.open_bi().await?;
    send.write_all(
        &Msg::Hello {
            caps: proto::CAN_NO_WINDOWS,
            proof,
            quality: Quality {
                fps: args.fps,
                ..Default::default()
            },
            vdisplay: VdisplayHello {
                read_only: args.read_only,
                ..Default::default()
            },
        }
        .encode(),
    )
    .await?;
    let stop = Arc::new(Stop::default());
    let _lifetime = Lifetime(stop.clone());
    let mut helper = Command::new("python3");
    helper.args(["-u", "-c", include_str!("viewer_helper.py")]);
    if args.read_only {
        helper.arg("--read-only");
    }
    let mut child = helper
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .context("start GTK viewer (python3-gi, Gtk3 and GStreamer libav required)")?;
    let mut video = child.stdin.take().unwrap();
    let input = child.stdout.take().unwrap();
    stop.register(child);
    let frames = Arc::new(FrameQueue::default());
    let _frames_guard = FrameLifetime(frames.clone());
    let (ctrl, mut commands) = mpsc::unbounded_channel::<Msg>();
    let clipboard = if args.read_only || args.no_clipboard {
        None
    } else {
        match super::clipboard::Clipboard::start(connection.clone(), ctrl.clone(), false) {
            Ok(c) => Some(c),
            Err(e) => {
                eprintln!("Clipboard unavailable: {e:#}");
                None
            }
        }
    };
    let (audio_tx, audio_rx) = mpsc::channel(100);
    let _player = if args.no_audio {
        None
    } else {
        Some(super::audio::Player::start(audio_rx)?)
    };
    let _incoming = super::clipboard::incoming(
        connection.clone(),
        clipboard.as_ref(),
        if args.no_audio {
            None
        } else {
            Some(audio_tx.clone())
        },
    );
    ctrl.send(Msg::Audio(proto::AudioCfg {
        enabled: !args.no_audio,
        lossless: args.lossless_audio,
        ..Default::default()
    }))
    .ok();

    let (done, mut ended) = mpsc::channel::<String>(2);
    let q = frames.clone();
    let finished = done.clone();
    std::thread::Builder::new()
        .name("linux-view-decode".into())
        .spawn(move || {
            let result = (|| -> Result<()> {
                while let Some(batch) = q.take_wait(Duration::from_millis(100)) {
                    for frame in batch {
                        ensure!(
                            !frame.header.hevc,
                            "host sent HEVC despite H.264-only negotiation"
                        );
                        video.write_all(&frame.data)?;
                    }
                }
                Ok(())
            })();
            finished
                .blocking_send(format!("video decoder ended: {result:?}"))
                .ok();
        })?;
    let events = ctrl.clone();
    let finished = done.clone();
    std::thread::Builder::new()
        .name("linux-view-input".into())
        .spawn(move || {
            let mut input = BufReader::new(input);
            let mut line = String::new();
            loop {
                line.clear();
                match input.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) if line.len() > 65536 => break,
                    Ok(_) => match serde_json::from_str(&line)
                        .map_err(anyhow::Error::from)
                        .and_then(event)
                    {
                        Ok(msg) => {
                            if events.send(msg).is_err() {
                                break;
                            }
                        }
                        Err(e) => eprintln!("viewer input ignored: {e}"),
                    },
                }
            }
            events.send(Msg::ReleaseAll).ok();
            finished.blocking_send("viewer window closed".into()).ok();
        })?;
    let receive = tokio::spawn(video_rx::run(
        connection.clone(),
        frames.clone(),
        ctrl.clone(),
        Arc::new(Mutex::new(RxCounters::default())),
        None,
        if args.no_audio { None } else { Some(audio_tx) },
    ));
    let _receive_guard = ReceiveTask(receive);
    let mut messages = super::net::ControlReader::new(recv);
    let mut ping = tokio::time::interval(Duration::from_secs(1));
    let began = std::time::Instant::now();
    let result = loop {
        tokio::select! {
            _=tokio::signal::ctrl_c()=>break Ok(()),
            message=ended.recv()=>{eprintln!("{}",message.unwrap_or_else(||"viewer ended".into()));break Ok(());},
            reason=connection.closed()=>break Err(anyhow::anyhow!("host disconnected: {reason}")),
            _=ping.tick()=>{ctrl.send(Msg::Ping{t_us:began.elapsed().as_micros() as u64}).ok();},
            Some(message)=commands.recv()=>{
                send.write_all(&Msg::InputTick{ms:began.elapsed().as_millis() as u32}.encode()).await?;
                send.write_all(&message.encode()).await?;
            },
            message=messages.recv()=>{match message? {Msg::Info{width,height,encoder,..}=>eprintln!("{width}x{height}: {encoder}"),Msg::Waiting=>eprintln!("Waiting for desktop authorization"),Msg::ClipOffer{seq,..}=>{if let Some(clip)=&clipboard{clip.offer(seq);}},_=>{}}}
        }
    };
    let _ = send.write_all(&Msg::ReleaseAll.encode()).await;
    connection.close(0u32.into(), b"viewer closed");

    frames.close();
    endpoint.close().await;
    result
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn gtk_keys_use_protocol_scan_codes() {
        assert_eq!(
            event(serde_json::json!({"type":"key","evdev":97,"down":true})).unwrap(),
            Msg::Key {
                scan: 0xe01d,
                down: true
            }
        );
        assert!(event(serde_json::json!({"type":"move","x":65536,"y":0})).is_err());
    }
}
