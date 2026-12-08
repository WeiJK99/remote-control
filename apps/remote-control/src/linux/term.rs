//! Existing rc/term/1 wire protocol with a Linux PTY/process backend.
use anyhow::{Context, Result, bail, ensure};
use clap::Args;
use iroh::{
    EndpointId, SecretKey,
    endpoint::{Connection, RecvStream, SendStream},
};
use std::{collections::BTreeSet, net::SocketAddr, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::mpsc,
};
pub const ALPN: &[u8] = b"rc/term/1";

pub const OPEN: u8 = 1;
pub const WAITING: u8 = 2;
pub const READY: u8 = 3;
/// Client -> host: keys for the shell, stdin for a command.
pub const INPUT: u8 = 10;
pub const INPUT_END: u8 = 11;
pub const RESIZE: u8 = 12;
/// Host -> client: the shell's output, a command's stdout.
pub const OUTPUT: u8 = 20;
pub const STDERR: u8 = 21;
pub const EXIT: u8 = 22;
const MAX_FRAME: usize = 1 << 20;

pub type Frame = (u8, Vec<u8>);

pub fn frame(kind: u8, payload: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(5 + payload.len());
    v.push(kind);
    v.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    v.extend_from_slice(payload);
    v
}

/// The next frame, or None at the end of the stream.
pub async fn read_frame(recv: &mut RecvStream) -> Result<Option<Frame>> {
    let mut head = [0u8; 5];
    match recv.read_exact(&mut head).await {
        Ok(()) => {}
        Err(iroh::endpoint::ReadExactError::FinishedEarly(0)) => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let len = u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize;
    if len > MAX_FRAME {
        bail!("frame of {len} bytes is too large");
    }
    let mut buf = vec![0u8; len];
    recv.read_exact(&mut buf).await?;
    Ok(Some((head[0], buf)))
}

pub async fn write_frame(send: &mut SendStream, kind: u8, payload: &[u8]) -> Result<()> {
    send.write_all(&frame(kind, payload)).await?;
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum What {
    Shell,
    Exec,
    /// A file or folder to the host.
    Put,
    /// A file or folder from the host.
    Get,
}

/// The client's first frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Open {
    /// The device proof for the client's session key (see `ident`).
    pub proof: String,
    pub what: What,
    pub cols: u16,
    pub rows: u16,
    /// The command, or the path on the host.
    pub text: String,
    /// Where the command runs (empty: the user's profile folder).
    pub cwd: String,
}

fn put_str(v: &mut Vec<u8>, s: &str) {
    v.extend_from_slice(&(s.len() as u32).to_be_bytes());
    v.extend_from_slice(s.as_bytes());
}

/// Reads the fields of a payload in order.
pub struct Fields<'a>(&'a [u8]);

impl<'a> Fields<'a> {
    pub fn new(b: &'a [u8]) -> Self {
        Fields(b)
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        if self.0.len() < n {
            bail!("frame too short");
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }

    pub fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_be_bytes(self.take(2)?.try_into()?))
    }

    pub fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into()?))
    }

    pub fn str(&mut self) -> Result<String> {
        let n = self.u32()? as usize;
        Ok(String::from_utf8(self.take(n)?.to_vec())?)
    }
}

impl Open {
    pub fn encode(&self) -> Vec<u8> {
        let mut v = Vec::new();
        put_str(&mut v, &self.proof);
        v.push(match self.what {
            What::Shell => 1,
            What::Exec => 2,
            What::Put => 3,
            What::Get => 4,
        });
        v.extend_from_slice(&self.cols.to_be_bytes());
        v.extend_from_slice(&self.rows.to_be_bytes());
        put_str(&mut v, &self.text);
        put_str(&mut v, &self.cwd);
        v
    }

    pub fn decode(b: &[u8]) -> Result<Open> {
        let mut f = Fields::new(b);
        let proof = f.str()?;
        let what = match f.take(1)?[0] {
            1 => What::Shell,
            2 => What::Exec,
            3 => What::Put,
            4 => What::Get,
            w => bail!("unknown request {w}"),
        };
        Ok(Open {
            proof,
            what,
            cols: f.u16()?,
            rows: f.u16()?,
            text: f.str()?,
            cwd: f.str()?,
        })
    }
}

pub fn resize(cols: u16, rows: u16) -> Vec<u8> {
    [cols.to_be_bytes(), rows.to_be_bytes()].concat()
}

pub async fn serve(conn: Connection, allowed: Arc<BTreeSet<EndpointId>>) -> Result<()> {
    let (mut send, mut recv) =
        tokio::time::timeout(Duration::from_secs(5), conn.accept_bi()).await??;
    let (kind, body) = tokio::time::timeout(Duration::from_secs(5), read_frame(&mut recv))
        .await??
        .context("missing terminal open")?;
    ensure!(kind == OPEN, "expected terminal open");
    let open = Open::decode(&body)?;
    let device = match super::proof::identify(conn.remote_id(), &open.proof) {
        Ok(device) => device,
        Err(e) => {
            conn.close(
                super::proto::CLOSE_DENIED.into(),
                b"invalid terminal device proof",
            );
            return Err(e);
        }
    };
    if !allowed.contains(&device) {
        conn.close(
            super::proto::CLOSE_DENIED.into(),
            b"terminal device not authorized",
        );
        bail!("unauthorized terminal device");
    }
    ensure!(
        matches!(open.what, What::Shell | What::Exec),
        "terminal file transfer is not supported yet"
    );
    let config = serde_json::json!({"shell":open.what==What::Shell,"text":open.text,"cwd":open.cwd,
        "cols":open.cols.clamp(1,1000),"rows":open.rows.clamp(1,1000)});
    let mut child = tokio::process::Command::new("python3")
        .args([
            "-u",
            "-c",
            include_str!("terminal_helper.py"),
            &config.to_string(),
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit())
        .spawn()
        .context("start Linux terminal")?;
    let mut input = child.stdin.take().unwrap();
    let mut output = child.stdout.take().unwrap();
    tokio::spawn(async move {
        let _ = child.wait().await;
    });
    write_frame(&mut send, READY, &[]).await?;
    let result = async {
        let incoming = async {
            while let Some((kind, body)) = read_frame(&mut recv).await? {
                ensure!(
                    matches!(kind, INPUT | INPUT_END | RESIZE),
                    "unexpected terminal input"
                );
                input.write_all(&frame(kind, &body)).await?;
            }
            anyhow::Ok(())
        };
        let outgoing = async {
            loop {
                let mut header = [0; 5];
                output.read_exact(&mut header).await?;
                let len = u32::from_be_bytes(header[1..].try_into()?) as usize;
                ensure!(len <= MAX_FRAME, "excessive terminal output");
                let mut body = vec![0; len];
                output.read_exact(&mut body).await?;
                write_frame(&mut send, header[0], &body).await?;
                if header[0] == EXIT {
                    send.finish()?;
                    send.stopped().await?;
                    break;
                }
            }
            anyhow::Ok(())
        };
        tokio::select! { r=outgoing=>r, r=incoming=>r, _=conn.closed()=>Ok(()) }
    }
    .await;
    result
}
#[derive(Args)]
pub struct TerminalArgs {
    pub device: EndpointId,
    #[arg(long)]
    pub addr: SocketAddr,
    #[arg(long)]
    pub cwd: Option<String>,
}
#[derive(Args)]
pub struct ExecArgs {
    #[command(flatten)]
    pub target: TerminalArgs,
    /// Command executed by the remote user's shell.
    pub command: String,
}
struct RawTerminal(Option<libc::termios>);
impl RawTerminal {
    fn enter(shell: bool) -> Self {
        unsafe {
            let mut state = std::mem::zeroed();
            if shell && libc::tcgetattr(0, &mut state) == 0 {
                let mut raw = state;
                libc::cfmakeraw(&mut raw);
                libc::tcsetattr(0, libc::TCSANOW, &raw);
                Self(Some(state))
            } else {
                Self(None)
            }
        }
    }
}
impl Drop for RawTerminal {
    fn drop(&mut self) {
        if let Some(s) = self.0 {
            unsafe {
                libc::tcsetattr(0, libc::TCSANOW, &s);
            }
        }
    }
}
fn terminal_size() -> (u16, u16) {
    let mut size: libc::winsize = unsafe { std::mem::zeroed() };
    if unsafe { libc::ioctl(0, libc::TIOCGWINSZ, &mut size) } == 0 {
        (size.ws_col.max(1), size.ws_row.max(1))
    } else {
        (100, 30)
    }
}
pub async fn client(key: SecretKey, target: TerminalArgs, command: Option<String>) -> Result<i32> {
    let shell = command.is_none();
    let (cols, rows) = terminal_size();
    let session_key = SecretKey::generate();
    let proof = super::proof::issue(&key, session_key.public());
    let endpoint = super::net::endpoint(session_key, 0, super::cc::Floor::new()).await?;
    let conn = tokio::time::timeout(
        Duration::from_secs(15),
        endpoint.connect(
            iroh::EndpointAddr::new(target.device).with_ip_addr(target.addr),
            ALPN,
        ),
    )
    .await??;
    let (mut send, mut recv) = conn.open_bi().await?;
    write_frame(
        &mut send,
        OPEN,
        &Open {
            proof,
            what: if shell { What::Shell } else { What::Exec },
            cols,
            rows,
            text: command.unwrap_or_default(),
            cwd: target.cwd.unwrap_or_default(),
        }
        .encode(),
    )
    .await?;
    loop {
        match read_frame(&mut recv).await? {
            Some((READY, _)) => break,
            Some((WAITING, _)) => {}
            other => bail!("terminal refused: {other:?}"),
        }
    }
    let _raw = RawTerminal::enter(shell);
    use std::{fs::OpenOptions, io::Read, os::unix::fs::OpenOptionsExt};
    let mut input = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open("/dev/stdin")?;
    let (stdin_tx, mut stdin_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(8);
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let state = stop.clone();
    struct StdinStop(Arc<std::sync::atomic::AtomicBool>);
    impl Drop for StdinStop {
        fn drop(&mut self) {
            self.0.store(true, std::sync::atomic::Ordering::Release);
        }
    }
    let _stdin_guard = StdinStop(stop);
    std::thread::spawn(move || {
        use std::os::fd::AsRawFd;
        let mut buffer = [0; 65536];
        while !state.load(std::sync::atomic::Ordering::Acquire) {
            let mut poll = libc::pollfd {
                fd: input.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            if unsafe { libc::poll(&mut poll, 1, 50) } <= 0 {
                continue;
            }
            match input.read(&mut buffer) {
                Ok(n) => {
                    let mut data = buffer[..n].to_vec();
                    loop {
                        match stdin_tx.try_send(data) {
                            Ok(()) => break,
                            Err(mpsc::error::TrySendError::Full(value)) => {
                                data = value;
                                if state.load(std::sync::atomic::Ordering::Acquire) {
                                    return;
                                }
                                std::thread::sleep(Duration::from_millis(5));
                            }
                            Err(_) => return,
                        }
                    }
                    if n == 0 {
                        break;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(_) => break,
            }
        }
    });
    let mut resize_signal =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::window_change())?;
    let sending = async {
        let mut ended = false;
        loop {
            tokio::select! {
                data=stdin_rx.recv(),if !ended=>{match data{
                    Some(data) if !data.is_empty()=>write_frame(&mut send,INPUT,&data).await?,
                    _=>{write_frame(&mut send,INPUT_END,&[]).await?;ended=true;}
                }},
                _=resize_signal.recv(),if shell=>{let(c,r)=terminal_size();write_frame(&mut send,RESIZE,&resize(c,r)).await?;},
                else=>std::future::pending::<()>().await,
            }
        }
        #[allow(unreachable_code)]
        anyhow::Ok(())
    };
    let receiving = async {
        use std::io::Write;
        while let Some((kind, body)) = read_frame(&mut recv).await? {
            match kind {
                OUTPUT => {
                    std::io::stdout().write_all(&body)?;
                    std::io::stdout().flush()?;
                }
                STDERR => {
                    std::io::stderr().write_all(&body)?;
                    std::io::stderr().flush()?;
                }
                EXIT => {
                    ensure!(body.len() == 4, "invalid exit code");
                    return Ok(u32::from_be_bytes(body.try_into().unwrap()).min(255) as i32);
                }
                _ => {}
            }
        }
        bail!("terminal ended without exit status")
    };
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let result = tokio::select! {
        r=receiving=>r,
        r=sending=>{r?;bail!("terminal input ended")},
        _=terminate.recv()=>Ok(143),
        _=tokio::signal::ctrl_c()=>Ok(130),
    };
    conn.close(0u32.into(), b"terminal ended");
    endpoint.close().await;
    result
}
