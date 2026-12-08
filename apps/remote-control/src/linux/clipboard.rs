//! Text/PNG clipboard streams, interoperable with the Windows clipboard protocol.
use super::proto::{Msg, STREAM_AUDIO, STREAM_CLIPBOARD};
use anyhow::{Context, Result, ensure};
use iroh::endpoint::{Connection, RecvStream};
use rc_proto::clipboard::Order;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::mpsc,
};
const MAX_TRANSFER: usize = 64 << 20;
fn validate(format: u8, data: &[u8]) -> Result<()> {
    ensure!(data.len() <= MAX_TRANSFER, "clipboard exceeds 64 MiB");
    match format {
        1 => {
            ensure!(data.len() <= 16 << 20, "text too large");
            std::str::from_utf8(data)?;
        }
        2 => {
            let mut decoder = png::Decoder::new(std::io::Cursor::new(data));
            decoder.set_limits(png::Limits { bytes: 160_000_000 });
            let mut reader = decoder.read_info()?;
            let info = reader.info();
            ensure!(
                info.width > 0
                    && info.height > 0
                    && u64::from(info.width) * u64::from(info.height) <= 40_000_000,
                "PNG dimensions exceed limit"
            );
            ensure!(
                reader.output_buffer_size() <= 160_000_000,
                "decoded PNG too large"
            );
            let mut pixels = vec![0; reader.output_buffer_size()];
            reader.next_frame(&mut pixels)?;
        }
        _ => anyhow::bail!("clipboard supports text and PNG only"),
    }
    Ok(())
}
pub struct Clipboard {
    order: Arc<Mutex<Order>>,
    remote: mpsc::Sender<(u32, u8, Vec<u8>)>,
    task: tokio::task::JoinHandle<()>,
}
impl Clipboard {
    pub fn start(
        conn: Connection,
        ctrl: mpsc::UnboundedSender<Msg>,
        host: bool,
    ) -> Result<Arc<Self>> {
        let order = Arc::new(Mutex::new(Order::new(host)));
        let state = order.clone();
        let (remote, mut incoming) = mpsc::channel::<(u32, u8, Vec<u8>)>(2);
        let mut child = tokio::process::Command::new("python3")
            .args(["-u", "-c", include_str!("clipboard_helper.py")])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::inherit())
            .kill_on_drop(true)
            .spawn()
            .context("start GTK clipboard helper")?;
        let mut input = child.stdin.take().unwrap();
        let mut output = child.stdout.take().unwrap();
        let task = tokio::spawn(async move {
            let result=async {
    let mut sending=None::<Incoming>;
    let (local_tx,mut local_rx)=mpsc::channel(2);
    let reader=tokio::spawn(async move {loop {match read_helper(&mut output).await {Ok(value)=>{if local_tx.send(value).await.is_err(){break;}},Err(_)=>break}}});
    let _reader=Incoming(reader);
    loop {tokio::select! {
     _=conn.closed()=>break,
     changed=local_rx.recv()=>{
      let (format,data)=changed.context("clipboard helper ended")?;if format==0 {eprintln!("Clipboard ready");continue;}validate(format,&data)?;
      let(seq,seen)=state.lock().unwrap().local_copy();
      ctrl.send(Msg::ClipOffer{seq,seen,format,bytes:data.len() as u32})?;
      drop(sending.take());
      let conn=conn.clone();sending=Some(Incoming(tokio::spawn(async move{let _=send(&conn,seq,seen,format,&data).await;})));
     },
     Some((seq,format,data))=incoming.recv()=>{
                        if !state.lock().unwrap().applied_is_current(seq){continue;}
      input.write_all(&[format]).await?;input.write_all(&(data.len() as u32).to_be_bytes()).await?;input.write_all(&data).await?;input.flush().await?;
     }
    }}
    drop(sending);anyhow::Ok(())
   }.await;
            if let Err(e) = result {
                eprintln!("Clipboard disabled: {e:#}");
            }
            let _ = child.kill().await;
            let _ = child.wait().await;
        });
        Ok(Arc::new(Self {
            order,
            remote,
            task,
        }))
    }
    pub fn offer(&self, seq: u32) {
        self.order.lock().unwrap().heard(seq);
    }
    pub async fn receive(&self, mut recv: RecvStream) -> Result<()> {
        let mut head = [0; 13];
        recv.read_exact(&mut head).await?;
        let seq = u32::from_be_bytes(head[..4].try_into()?);
        let seen = u32::from_be_bytes(head[4..8].try_into()?);
        let format = head[8];
        let len = u32::from_be_bytes(head[9..].try_into()?) as usize;
        ensure!(len <= MAX_TRANSFER, "clipboard too large");
        ensure!(matches!(format, 1 | 2), "clipboard files are not supported");
        {
            let mut order = self.order.lock().unwrap();
            order.heard(seq);
            if !order.wanted(seq) {
                return Ok(());
            }
        }
        let mut data = vec![0; len];
        recv.read_exact(&mut data).await?;
        // Validate before committing conflict state or scheduling a local selection change.
        let data = tokio::task::spawn_blocking(move || {
            validate(format, &data)?;
            anyhow::Ok(data)
        })
        .await??;
        if self.order.lock().unwrap().apply(seq, seen) {
            self.remote.send((seq, format, data)).await?;
        }
        Ok(())
    }
}
impl Drop for Clipboard {
    fn drop(&mut self) {
        self.task.abort();
    }
}
async fn read_helper(output: &mut tokio::process::ChildStdout) -> Result<(u8, Vec<u8>)> {
    let mut head = [0; 5];
    output.read_exact(&mut head).await?;
    let len = u32::from_be_bytes(head[1..].try_into()?) as usize;
    ensure!(len <= MAX_TRANSFER, "clipboard helper size limit");
    let mut body = vec![0; len];
    output.read_exact(&mut body).await?;
    Ok((head[0], body))
}
async fn send(conn: &Connection, seq: u32, seen: u32, format: u8, data: &[u8]) -> Result<()> {
    let mut s = conn.open_uni().await?;
    s.set_priority(-1)?;
    let mut head = vec![STREAM_CLIPBOARD];
    head.extend(seq.to_be_bytes());
    head.extend(seen.to_be_bytes());
    head.push(format);
    head.extend((data.len() as u32).to_be_bytes());
    s.write_all(&head).await?;
    s.write_all(data).await?;
    s.finish()?;
    s.stopped().await?;
    Ok(())
}
pub struct Incoming(tokio::task::JoinHandle<()>);
impl Drop for Incoming {
    fn drop(&mut self) {
        self.0.abort();
    }
}
pub fn incoming(
    conn: Connection,
    clip: Option<&Arc<Clipboard>>,
    audio: Option<mpsc::Sender<bytes::Bytes>>,
) -> Incoming {
    let clip = clip.map(Arc::downgrade);
    Incoming(tokio::spawn(async move {
        // Bounded concurrent streams; lossless audio occupies at most one slot.
        let slots = Arc::new(tokio::sync::Semaphore::new(4));
        let mut tasks = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
             _=conn.closed()=>break,
             Some(_)=tasks.join_next(),if !tasks.is_empty()=>{},
             stream=conn.accept_uni()=>{
              let Ok(mut recv)=stream else{break;};let Ok(permit)=slots.clone().try_acquire_owned() else{let _=recv.stop(0u32.into());continue;};
              let(clip,audio)=(clip.clone(),audio.clone());tasks.spawn(async move{
               let _permit=permit;
               let result=async{
                let mut kind=[0];tokio::time::timeout(Duration::from_secs(5),recv.read_exact(&mut kind)).await??;
                match kind[0]{
                 STREAM_CLIPBOARD=>{if let Some(c)=clip.and_then(|c|c.upgrade()){tokio::time::timeout(Duration::from_secs(20),c.receive(recv)).await??;}},
                 STREAM_AUDIO=>{if let Some(tx)=audio{super::audio::receive_lossless(recv,tx).await?;}},_=>{let _=recv.stop(0u32.into());}
                }anyhow::Ok(())
               }.await;if let Err(e)=result{eprintln!("Incoming stream: {e:#}");}
              });
             }
            }
        }
    }))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_bad_text_and_compressed_image_dimensions() {
        assert!(validate(1, &[255]).is_err());
        assert!(validate(3, b"file").is_err());
        let mut image = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut image, 40001, 1000);
            encoder.set_color(png::ColorType::Rgb);
            let _writer = encoder.write_header().unwrap();
        }
        assert!(validate(2, &image).is_err());
        assert!(validate(2, b"not png").is_err());
    }
}
