//! Explicit authorization and desktop sessions over the existing QUIC protocol.
use super::{
    capture::{Frame, X11Capture},
    encoder::{self, Encoder, Lifetime, Stop},
    input::X11Input,
    input_guard::{InputGuard, InputVerdict},
    portal,
    proto::{self, FrameHeader, MonitorDesc, Msg, Quality, Streaming, read_msg},
    video_tx::VideoTx,
};
use anyhow::{Context, Result, bail, ensure};
use clap::{Args, ValueEnum};
use iroh::{
    EndpointId, SecretKey,
    endpoint::{Connection, RecvStream, SendStream},
};
use std::{
    collections::BTreeSet,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::mpsc;
#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum Backend {
    Auto,
    X11,
    Wayland,
}
#[derive(Args, Clone)]
pub struct HostArgs {
    /// Device IDs explicitly authorized to control this desktop (repeatable).
    #[arg(long, required = true)]
    pub allow: Vec<EndpointId>,
    #[arg(long, default_value_t = 47822)]
    pub port: u16,
    #[arg(long,default_value_t=30,value_parser=clap::value_parser!(u32).range(1..=60))]
    pub fps: u32,
    #[arg(long,default_value_t=8000,value_parser=clap::value_parser!(u32).range(100..=100000))]
    pub kbps: u32,
    #[arg(long, default_value_t = 1920)]
    pub max_width: u16,
    #[arg(long,value_enum,default_value_t=Backend::Auto)]
    pub backend: Backend,
    #[arg(long)]
    pub read_only: bool,
    #[arg(long)]
    pub no_lan: bool,
    /// Disable clipboard synchronization for all sessions.
    #[arg(long)]
    pub no_clipboard: bool,
    /// Disable system audio capture.
    #[arg(long)]
    pub no_audio: bool,
    #[arg(long)]
    pub name: Option<String>,
}
fn wayland(args: &HostArgs) -> bool {
    match args.backend {
        Backend::Wayland => true,
        Backend::X11 => false,
        Backend::Auto => {
            std::env::var("XDG_SESSION_TYPE").as_deref() == Ok("wayland")
                || std::env::var_os("WAYLAND_DISPLAY").is_some()
        }
    }
}
pub async fn run(key: SecretKey, key_path: PathBuf, args: HostArgs) -> Result<()> {
    ensure!(
        !args.allow.is_empty(),
        "host requires at least one --allow DEVICE_ID; use id on the controlling device"
    );
    let _lock = super::identity::OnlineLock::acquire(&key_path)?;
    let floor = super::cc::Floor::new();
    let endpoint = super::net::endpoint(key, args.port, floor.clone()).await?;
    let allowed: Arc<BTreeSet<_>> = Arc::new(args.allow.iter().copied().collect());
    let name = args.name.clone().unwrap_or_else(|| {
        std::fs::read_to_string("/etc/hostname")
            .unwrap_or_else(|_| "Ubuntu".into())
            .trim()
            .into()
    });
    eprintln!(
        "Linux host {} on UDP {}; backend {:?}; Ctrl+C stops all sessions",
        endpoint.id(),
        rc_proto::discovery::iroh_v4_port(&endpoint),
        args.backend
    );
    eprintln!(
        "Authorized devices: {}; read-only: {}",
        allowed.len(),
        args.read_only
    );
    if !args.no_lan {
        let name = name.clone();
        let ep = endpoint.clone();
        tokio::spawn(async move {
            if let Err(e) = rc_proto::discovery::respond_until_closed(ep, move |_| {
                Some((name.clone(), proto::FORM_DESKTOP))
            })
            .await
            {
                eprintln!("LAN responder: {e}");
            }
        });
    }
    let busy = Arc::new(AtomicBool::new(false));
    let mut sessions = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            _=tokio::signal::ctrl_c()=>break,
            Some(result)=sessions.join_next(),if !sessions.is_empty()=>{if let Err(e)=result {eprintln!("host task: {e}");}},
            incoming=endpoint.accept()=>{
                let Some(incoming)=incoming else {break;};
                let (allowed,name,args,floor,busy)=(allowed.clone(),name.clone(),args.clone(),floor.clone(),busy.clone());
                sessions.spawn(async move {if let Err(e)=serve(incoming,allowed,name,args,floor,busy).await {eprintln!("Linux session: {e:#}");}});
            }
        }
    }
    endpoint.close().await;
    sessions.abort_all();
    while sessions.join_next().await.is_some() {}
    Ok(())
}
struct Busy(Arc<AtomicBool>);
impl Drop for Busy {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}
async fn serve(
    incoming: iroh::endpoint::Incoming,
    allowed: Arc<BTreeSet<EndpointId>>,
    name: String,
    args: HostArgs,
    floor: super::cc::Floor,
    busy: Arc<AtomicBool>,
) -> Result<()> {
    let mut accepting = incoming.accept()?;
    let alpn = accepting.alpn().await?;
    let conn = accepting.await?;
    if alpn == proto::MEET_ALPN {
        loop {
            let (mut send, mut recv) = conn.accept_bi().await?;
            let msg = tokio::time::timeout(Duration::from_secs(5), read_msg(&mut recv)).await??;
            let response =
                if allowed.contains(&conn.remote_id()) && matches!(msg, Msg::MeetHi { .. }) {
                    Msg::MeetWelcome {
                        name: name.clone(),
                        home: String::new(),
                        event: proto::EVENT_REMEMBER,
                        platform: proto::PLATFORM_PC,
                        form: proto::FORM_DESKTOP,
                        version: env!("RC_APP_VERSION").into(),
                    }
                } else {
                    Msg::MeetRefuse {
                        reason: proto::REFUSE_UNKNOWN,
                    }
                };
            send.write_all(&response.encode()).await?;
            send.finish()?;
        }
    }
    if alpn == super::term::ALPN {
        if args.read_only {
            conn.close(proto::CLOSE_DENIED.into(), b"host is read-only");
            return Ok(());
        }
        return super::term::serve(conn, allowed).await;
    }
    ensure!(alpn == proto::ALPN, "unsupported ALPN");
    let (send, mut recv) = tokio::time::timeout(Duration::from_secs(5), conn.accept_bi()).await??;
    let hello = tokio::time::timeout(Duration::from_secs(5), read_msg(&mut recv)).await??;
    let Msg::Hello {
        proof,
        quality,
        vdisplay,
        ..
    } = hello
    else {
        bail!("expected desktop hello");
    };
    let device = match super::proof::identify(conn.remote_id(), &proof) {
        Ok(device) => device,
        Err(e) => {
            conn.close(proto::CLOSE_DENIED.into(), b"invalid device proof");
            return Err(e);
        }
    };
    if !allowed.contains(&device) {
        conn.close(
            proto::CLOSE_DENIED.into(),
            b"device not explicitly authorized",
        );
        bail!("unauthorized device {device}");
    }
    if busy
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        conn.close(proto::CLOSE_BUSY.into(), b"host is busy");
        return Ok(());
    }
    let _busy = Busy(busy);
    eprintln!("Desktop connected: {device}");
    let result = session(
        conn.clone(),
        send,
        recv,
        quality,
        vdisplay.read_only || args.read_only,
        args,
        floor,
    )
    .await;
    conn.close(0u32.into(), b"desktop session ended");
    eprintln!("Desktop disconnected: {device}");
    result
}

struct SessionThreads {
    stop: Arc<Stop>,
    threads: Vec<std::thread::JoinHandle<()>>,
}
impl Drop for SessionThreads {
    fn drop(&mut self) {
        self.stop.shutdown();
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

enum Capture {
    X11(X11Capture),
    Portal(portal::PortalCapture),
}
impl Capture {
    fn frame(&mut self) -> Result<Frame> {
        match self {
            Self::X11(c) => c.frame_with_cursor(),
            Self::Portal(c) => c.frame(),
        }
    }
}
enum Input {
    X11(X11Input),
    Portal(portal::PortalInput),
    None,
}
impl Input {
    fn apply(&mut self, m: &Msg) -> Result<()> {
        match self {
            Self::X11(i) => i.apply(m),
            Self::Portal(i) => i.apply(m),
            Self::None => Ok(()),
        }
    }
}
fn dimensions(width: u16, height: u16, q: Quality, args: &HostArgs) -> (u16, u16, u32, u32) {
    let mut scale = 1.0f64;
    for (limit, size) in [
        (q.fit_w, width),
        (q.fit_h, height),
        (args.max_width, width),
        (q.short, width.min(height)),
    ] {
        if limit > 0 {
            scale = scale.min(f64::from(limit) / f64::from(size));
        }
    }
    let w = ((f64::from(width) * scale) as u16).max(2) & !1;
    let h = ((f64::from(height) * scale) as u16).max(2) & !1;
    let fps = if q.fps == 0 {
        args.fps
    } else {
        args.fps.min(u32::from(q.fps))
    }
    .max(1);
    let kbps = if q.kbps == 0 {
        args.kbps
    } else {
        args.kbps.min(q.kbps)
    }
    .max(100);
    (w, h, fps, kbps)
}
async fn session(
    conn: Connection,
    mut send: SendStream,
    recv: RecvStream,
    quality: Quality,
    read_only: bool,
    args: HostArgs,
    floor: super::cc::Floor,
) -> Result<()> {
    send.write_all(&Msg::Waiting.encode()).await?;
    let stop = Arc::new(Stop::default());
    let _lifetime = Lifetime(stop.clone());
    let args_open = args.clone();
    let state = stop.clone();
    let opening = tokio::task::spawn_blocking(move || -> Result<_> {
        let (mut capture, mut input) = if wayland(&args_open) {
            let (c, i) = portal::open(read_only, state)?;
            (Capture::Portal(c), Input::Portal(i))
        } else {
            (
                Capture::X11(X11Capture::connect()?),
                if read_only {
                    Input::None
                } else {
                    Input::X11(X11Input::connect()?)
                },
            )
        };
        let captured_at = Instant::now();
        let frame = capture.frame()?;
        if let Input::Portal(i) = &mut input {
            i.dimensions(frame.width, frame.height);
        }
        Ok((capture, input, frame, captured_at))
    });
    let (mut capture, mut input, first, first_started) = tokio::select! {
        result = tokio::time::timeout(Duration::from_secs(100), opening) => {
            result.context("desktop authorization timed out")???
        },
        reason = conn.closed() => bail!("controller disconnected during desktop authorization: {reason}"),
    };
    let (wtx, mut wrx) = mpsc::unbounded_channel::<Msg>();
    let clipboard = if read_only || args.no_clipboard {
        None
    } else {
        match super::clipboard::Clipboard::start(conn.clone(), wtx.clone(), true) {
            Ok(clip) => Some(clip),
            Err(e) => {
                eprintln!("Clipboard unavailable: {e:#}");
                None
            }
        }
    };
    let _incoming = super::clipboard::incoming(conn.clone(), clipboard.as_ref(), None);

    let want_key = Arc::new(AtomicBool::new(true));
    let tx = VideoTx::start(
        conn.clone(),
        floor,
        args.fps,
        args.kbps as f64 * 1000.0,
        want_key.clone(),
    );
    let audio = if args.no_audio {
        None
    } else {
        Some(super::audio::AudioHost::start(
            conn.clone(),
            tx.audio_red_level(),
        )?)
    };
    let current = Arc::new(Mutex::new(quality));
    let (itx, irx) = std::sync::mpsc::sync_channel::<Msg>(64);
    let mut workers = SessionThreads {
        stop: stop.clone(),
        threads: Vec::new(),
    };
    let state = stop.clone();
    workers.threads.push(
        std::thread::Builder::new()
            .name("linux-input".into())
            .spawn(move || {
                while !state.stopped.load(Ordering::Acquire) {
                    match irx.recv_timeout(Duration::from_millis(50)) {
                        Ok(msg) => {
                            if let Err(e) = input.apply(&msg) {
                                eprintln!("Linux input: {e:#}");
                            }
                        }
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                        Err(_) => break,
                    }
                }
                let _ = input.apply(&Msg::ReleaseAll);
            })?,
    );
    let request_key = want_key.clone();
    let (state, send_video, settings, out) =
        (stop.clone(), tx.clone(), current.clone(), wtx.clone());
    workers.threads.push(
        std::thread::Builder::new()
            .name("linux-capture".into())
            .spawn(move || {
                let result = (|| -> Result<()> {
                    let mut frame = first;
                    let mut captured_at = first_started;
                    let mut timestamps = Arc::new(Mutex::new(std::collections::VecDeque::<(
                        Instant,
                        Instant,
                    )>::new()));
                    let mut encoder: Option<Encoder> = None;
                    let mut previous = None;
                    while !state.stopped.load(Ordering::Acquire) {
                        let q = *settings.lock().unwrap();
                        let spec = dimensions(frame.width, frame.height, q, &args);
                        let rekey = want_key.swap(false, Ordering::AcqRel);
                        if encoder.is_none()
                            || previous != Some((frame.width, frame.height, spec))
                            || rekey
                        {
                            drop(encoder.take());
                            let (w, h, fps, kbps) = spec;
                            send_video.configure(fps, kbps as f64 * 1000.0);
                            let video = send_video.clone();
                            timestamps = Arc::new(Mutex::new(std::collections::VecDeque::new()));
                            let stamps = timestamps.clone();
                            encoder = Some(Encoder::start(
                                frame.width,
                                frame.height,
                                w,
                                h,
                                fps,
                                kbps,
                                state.clone(),
                                move |body| {
                                    let now = Instant::now();
                                    let (capture_start, encode_start) =
                                        stamps.lock().unwrap().pop_front().unwrap_or((now, now));
                                    let elapsed = |start: Instant| {
                                        now.saturating_duration_since(start)
                                            .as_micros()
                                            .min(u128::from(u32::MAX))
                                            as u32
                                    };
                                    let normal = (kbps as usize * 1000 / 8 / fps as usize).max(1);
                                    video.submit(
                                        FrameHeader {
                                            key: encoder::key_frame(&body),
                                            hevc: false,
                                            yuv444: false,
                                            width: w,
                                            height: h,
                                            host_us: elapsed(capture_start),
                                        },
                                        &body,
                                        normal,
                                        normal,
                                        elapsed(capture_start),
                                        elapsed(encode_start),
                                    );
                                    Ok(())
                                },
                            )?);
                            out.send(Msg::Info {
                                width: w,
                                height: h,
                                encoder: "Linux FFmpeg H.264 (libx264)".into(),
                                streaming: Streaming {
                                    fps: fps as u8,
                                    max_kbps: kbps,
                                    can444: false,
                                    yuv444: false,
                                },
                            })
                            .map_err(|_| anyhow::anyhow!("session writer ended"))?;
                            out.send(Msg::Monitors {
                                list: vec![MonitorDesc {
                                    name: "Linux desktop".into(),
                                    id: "linux-desktop".into(),
                                    width: u32::from(frame.width),
                                    height: u32::from(frame.height),
                                    primary: true,
                                    hz: fps as u16,
                                    ..Default::default()
                                }],
                                current: 0,
                            })
                            .ok();
                            previous = Some((frame.width, frame.height, spec));
                        }
                        if matches!(
                            send_video.plan(spec.3.saturating_mul(1000)),
                            super::video_tx::Plan::Encode { .. }
                        ) {
                            timestamps
                                .lock()
                                .unwrap()
                                .push_back((captured_at, Instant::now()));
                            encoder.as_mut().unwrap().write(&frame.rgb)?;
                        }
                        if state.stopped.load(Ordering::Acquire) {
                            break;
                        }
                        let delay = Duration::from_secs_f64(1.0 / f64::from(spec.2))
                            .saturating_sub(captured_at.elapsed());
                        std::thread::sleep(delay);
                        captured_at = Instant::now();
                        frame = capture.frame()?;
                    }
                    Ok(())
                })();
                if let Err(e) = result {
                    eprintln!("Linux capture: {e:#}");
                    state.shutdown();
                }
            })?,
    );
    let mut messages = super::net::ControlReader::new(recv);
    let mut guard = InputGuard::new();
    let mut stale = false;
    let started = Instant::now();
    let mut stats = tokio::time::interval(Duration::from_secs(1));
    loop {
        tokio::select! {
            _=conn.closed()=>break,
            _=stats.tick()=>{if stop.stopped.load(Ordering::Acquire) {break;}wtx.send(Msg::Stats(tx.take_stats())).ok();},
            Some(msg)=wrx.recv()=>{tx.notify_ctrl();tokio::time::timeout(Duration::from_secs(5),send.write_all(&msg.encode())).await??;},
            message=messages.recv()=>{
                let message=message?;
                match message {
                    Msg::Ping{t_us}=>{wtx.send(Msg::Pong{t_us}).ok();},
                    Msg::Quality(q)=>*current.lock().unwrap()=q,
                    Msg::Audio(cfg)=>{if let Some(audio)=&audio {audio.configure(cfg);}},
                    Msg::ClipOffer{seq,..}=>{if let Some(clip)=&clipboard{clip.offer(seq);}},
                    Msg::RequestKeyframe=>request_key.store(true,Ordering::Release),
                    Msg::InputTick{ms}=>{stale=matches!(guard.check(ms,started.elapsed().as_millis() as u64),InputVerdict::Drop{..});if stale {itx.try_send(Msg::ReleaseAll).ok();}},
                    Msg::ReleaseAll=>{itx.try_send(Msg::ReleaseAll).ok();},
                    Msg::MouseMove{..}|Msg::MouseDelta{..}|Msg::MouseButton{..}|Msg::Key{..}|Msg::Wheel{..}|Msg::TextInput{..} if !read_only && !stale=>{
                        if itx.try_send(message).is_err() {bail!("input queue overflow; ending session to release held input");}
                    },
                    Msg::SetPrivacyScreen{..}=>{wtx.send(Msg::PrivacyScreenState{on:false,error:"Linux privacy screen is unavailable".into(),allowed:false}).ok();},
                    Msg::VirtualDisplayCreate{..}|Msg::VirtualDisplayDriverInstall=>{wtx.send(Msg::VirtualDisplayError{message:"Linux virtual displays are unavailable".into()}).ok();},
                    _=>{}
                }
            }
        }
    }
    drop(itx);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rc_stream::{fec::Assembler, wire::Ack};
    use x11rb::{connection::Connection as _, protocol::xproto::ConnectionExt as _};

    fn options() -> HostArgs {
        HostArgs {
            allow: vec![],
            port: 0,
            fps: 10,
            kbps: 1000,
            max_width: 640,
            backend: Backend::X11,
            read_only: false,
            no_lan: true,
            no_clipboard: true,
            no_audio: true,
            name: None,
        }
    }
    #[test]
    fn quality_never_upscales_or_exceeds_host_caps() {
        let mut args = options();
        args.max_width = 1920;
        assert_eq!(
            dimensions(3840, 2160, Quality::default(), &args),
            (1920, 1080, 10, 1000)
        );
        let q = Quality {
            fit_w: 800,
            fit_h: 600,
            fps: 60,
            kbps: 500,
            ..Default::default()
        };
        assert_eq!(dimensions(1920, 1080, q, &args), (800, 450, 10, 500));
        assert_eq!(dimensions(1, 1, q, &args), (2, 2, 10, 500));
    }
    #[tokio::test]
    #[ignore = "requires an isolated X11 desktop and ffmpeg; run under xvfb-run"]
    async fn x11_authenticated_video_and_input_round_trip() -> Result<()> {
        exercise(false).await
    }
    #[tokio::test]
    #[ignore = "requires an isolated X11 desktop and ffmpeg"]
    async fn x11_read_only_rejects_input() -> Result<()> {
        exercise(true).await
    }
    async fn exercise(read_only: bool) -> Result<()> {
        ensure!(
            std::env::var("RC_TEST_X11").as_deref() == Ok("1"),
            "set RC_TEST_X11=1 only for an isolated test display"
        );
        tokio::time::timeout(Duration::from_secs(25), async {
            let server_key = SecretKey::generate();
            let client_key = SecretKey::generate();
            let client_id = client_key.public();
            let device = SecretKey::generate();
            let proof = super::super::proof::issue(&device, client_id);
            let server =
                super::super::net::endpoint(server_key, 0, super::super::cc::Floor::new()).await?;
            let client =
                super::super::net::endpoint(client_key, 0, super::super::cc::Floor::new()).await?;
            let addr = std::net::SocketAddr::from((
                [127, 0, 0, 1],
                rc_proto::discovery::iroh_v4_port(&server),
            ));
            let task_server = server.clone();
            let allowed = Arc::new([device.public()].into_iter().collect());
            let mut config = options();
            config.read_only = read_only;
            let server_task = tokio::spawn(async move {
                serve(
                    task_server.accept().await.unwrap(),
                    allowed,
                    "test".into(),
                    config,
                    super::super::cc::Floor::new(),
                    Arc::new(AtomicBool::new(false)),
                )
                .await
            });
            let conn = client
                .connect(
                    iroh::EndpointAddr::new(server.id()).with_ip_addr(addr),
                    proto::ALPN,
                )
                .await?;
            let (mut send, mut recv) = conn.open_bi().await?;
            send.write_all(
                &Msg::Hello {
                    caps: proto::CAN_NO_WINDOWS,
                    proof,
                    quality: Quality::default(),
                    vdisplay: Default::default(),
                }
                .encode(),
            )
            .await?;
            let info = loop {
                let msg = read_msg(&mut recv).await?;
                match msg {
                    Msg::Info { .. } => break msg,
                    // Stats and monitor updates are allowed before encoder metadata.
                    Msg::Waiting | Msg::Stats(_) | Msg::Monitors { .. } => {}
                    other => bail!("unexpected message before desktop info: {other:?}"),
                }
            };
            assert!(matches!(
                info,
                Msg::Info {
                    width: 1..,
                    height: 1..,
                    ..
                }
            ));
            let mut assembler = Assembler::new(Duration::from_millis(300));
            let frame = loop {
                let datagram = conn.read_datagram().await?;
                if let Some(frame) = assembler.push(&datagram, Instant::now()) {
                    break frame;
                }
            };
            let (header, payload) = FrameHeader::parse(&frame.data).context("frame header")?;
            assert!(header.key);
            assert!(encoder::key_frame(payload));
            conn.send_datagram(
                Ack {
                    frame: frame.frame,
                    recovered: false,
                    resent: false,
                    prev_mask: 0,
                }
                .encode()
                .to_vec()
                .into(),
            )?;
            let mut decoder = std::process::Command::new("ffmpeg")
                .args([
                    "-v",
                    "error",
                    "-f",
                    "h264",
                    "-i",
                    "pipe:0",
                    "-frames:v",
                    "1",
                    "-f",
                    "null",
                    "-",
                ])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::piped())
                .spawn()?;
            use std::io::Write;
            decoder.stdin.take().unwrap().write_all(payload)?;
            let decoded = decoder.wait_with_output()?;
            assert!(
                decoded.status.success(),
                "{}",
                String::from_utf8_lossy(&decoded.stderr)
            );
            let (x, screen) = x11rb::connect(None)?;
            let root = x.setup().roots[screen].root;
            let initial = x.query_pointer(root)?.reply()?;
            send.write_all(&Msg::MouseMove { x: 65535, y: 0 }.encode())
                .await?;
            send.write_all(
                &Msg::Key {
                    scan: 0x1e,
                    down: true,
                }
                .encode(),
            )
            .await?;
            for message in [
                Msg::MouseButton {
                    button: 0,
                    down: true,
                },
                Msg::Key {
                    scan: 0xe01d,
                    down: true,
                },
            ] {
                send.write_all(&message.encode()).await?;
            }
            let held = || -> Result<bool> {
                let keys = x.query_keymap()?.reply()?.keys;
                let down = |key: usize| keys[key / 8] & (1 << (key % 8)) != 0;
                Ok(down(38)
                    && down(105)
                    && x.query_pointer(root)?
                        .reply()?
                        .mask
                        .contains(x11rb::protocol::xproto::KeyButMask::BUTTON1))
            };
            if read_only {
                tokio::time::sleep(Duration::from_millis(150)).await;
                assert_eq!(x.query_keymap()?.reply()?.keys[38 / 8] & (1 << (38 % 8)), 0);
                let p = x.query_pointer(root)?.reply()?;
                assert_eq!(p.mask, initial.mask);
                assert_eq!(
                    x.query_keymap()?.reply()?.keys[105 / 8] & (1 << (105 % 8)),
                    0
                );
                assert_eq!((p.root_x, p.root_y), (initial.root_x, initial.root_y));
            } else {
                for _ in 0..100 {
                    if held()? {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                assert_ne!(x.query_keymap()?.reply()?.keys[38 / 8] & (1 << (38 % 8)), 0);
                assert!(held()?, "extended key and mouse press did not arrive");
                let pointer = x.query_pointer(root)?.reply()?;
                let geometry = x.get_geometry(root)?.reply()?;
                assert_eq!(pointer.root_x, geometry.width as i16 - 1);
                assert_eq!(pointer.root_y, 0);
                send.write_all(&Msg::MouseDelta { dx: -13, dy: 11 }.encode())
                    .await?;
                send.write_all(&Msg::ReleaseAll.encode()).await?;
                for _ in 0..100 {
                    if x.query_keymap()?.reply()?.keys[105 / 8] & (1 << (105 % 8)) == 0 {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                assert!(!held()?, "explicit ReleaseAll did not release input");
                let pointer = x.query_pointer(root)?.reply()?;
                assert_eq!(
                    (pointer.root_x, pointer.root_y),
                    (geometry.width as i16 - 14, 11)
                );
                assert!(
                    !pointer
                        .mask
                        .contains(x11rb::protocol::xproto::KeyButMask::BUTTON1)
                );
                for message in [
                    Msg::Key {
                        scan: 0x1e,
                        down: true,
                    },
                    Msg::Key {
                        scan: 0xe01d,
                        down: true,
                    },
                    Msg::MouseButton {
                        button: 0,
                        down: true,
                    },
                ] {
                    send.write_all(&message.encode()).await?;
                }
                for _ in 0..100 {
                    if held()? {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                assert!(held()?);
            }
            conn.close(0u32.into(), b"test disconnect with key held");
            let _ = server_task.await?;
            for _ in 0..100 {
                if x.query_keymap()?.reply()?.keys[38 / 8] & (1 << (38 % 8)) == 0 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert_eq!(
                x.query_keymap()?.reply()?.keys[38 / 8] & (1 << (38 % 8)),
                0,
                "held key remained after disconnect"
            );
            assert_eq!(
                x.query_keymap()?.reply()?.keys[105 / 8] & (1 << (105 % 8)),
                0,
                "extended key remained after disconnect"
            );
            assert!(
                !x.query_pointer(root)?
                    .reply()?
                    .mask
                    .contains(x11rb::protocol::xproto::KeyButMask::BUTTON1),
                "mouse button remained after disconnect"
            );
            server.close().await;
            client.close().await;
            Ok::<(), anyhow::Error>(())
        })
        .await??;
        Ok(())
    }

    #[tokio::test]
    async fn unauthorized_and_invalid_proof_never_reach_capture() -> Result<()> {
        for proof in [String::new(), "rcd1invalid".into()] {
            let server = super::super::net::endpoint(
                SecretKey::generate(),
                0,
                super::super::cc::Floor::new(),
            )
            .await?;
            let client = super::super::net::endpoint(
                SecretKey::generate(),
                0,
                super::super::cc::Floor::new(),
            )
            .await?;
            let addr = std::net::SocketAddr::from((
                [127, 0, 0, 1],
                rc_proto::discovery::iroh_v4_port(&server),
            ));
            let ep = server.clone();
            let task = tokio::spawn(async move {
                serve(
                    ep.accept().await.unwrap(),
                    Arc::new(BTreeSet::new()),
                    "test".into(),
                    options(),
                    super::super::cc::Floor::new(),
                    Arc::new(AtomicBool::new(false)),
                )
                .await
            });
            let conn = client
                .connect(
                    iroh::EndpointAddr::new(server.id()).with_ip_addr(addr),
                    proto::ALPN,
                )
                .await?;
            let (mut send, _recv) = conn.open_bi().await?;
            send.write_all(
                &Msg::Hello {
                    caps: 0,
                    proof,
                    quality: Quality::default(),
                    vdisplay: Default::default(),
                }
                .encode(),
            )
            .await?;
            let closed = tokio::time::timeout(Duration::from_secs(5), conn.closed()).await?;
            match closed {
                iroh::endpoint::ConnectionError::ApplicationClosed(reason) => {
                    assert_eq!(reason.error_code, proto::CLOSE_DENIED.into())
                }
                other => panic!("unexpected rejection: {other:?}"),
            }
            assert!(task.await?.is_err());
            server.close().await;
            client.close().await;
        }
        Ok(())
    }
}
