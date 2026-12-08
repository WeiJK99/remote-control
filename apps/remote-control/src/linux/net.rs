//! Linux endpoint and path adapters for the existing video sender.
use anyhow::Result;
use iroh::{
    Endpoint, RelayMode, SecretKey, TransportAddr,
    endpoint::{Connection, presets},
};
pub(crate) use rc_proto::net::SEND_BUFFER;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathKind {
    None,
    Direct,
    Relay,
    Public,
}
impl PathKind {
    pub fn code(self) -> u8 {
        match self {
            Self::None => 0,
            Self::Direct => 1,
            Self::Relay => 2,
            Self::Public => 3,
        }
    }
}
fn kind(addr: &TransportAddr) -> PathKind {
    match addr {
        TransportAddr::Ip(_) => PathKind::Direct,
        TransportAddr::Relay(url) if rc_proto::net::public_index(url).is_some() => PathKind::Public,
        TransportAddr::Relay(_) => PathKind::Relay,
        _ => PathKind::None,
    }
}
pub fn selected_path(conn: &Connection) -> (PathKind, String, f64) {
    for path in conn.paths().iter() {
        if path.is_selected() {
            return (
                kind(path.remote_addr()),
                format!("{:?}", path.remote_addr()),
                path.rtt().as_secs_f64() * 1000.0,
            );
        }
    }
    (PathKind::None, String::new(), 0.0)
}
pub fn selected_path_kind_rtt(conn: &Connection) -> (PathKind, f64) {
    let (kind, _, rtt) = selected_path(conn);
    (kind, rtt)
}
pub fn path_congestion(conn: &Connection) -> Option<(u64, Option<u64>, u64, u64)> {
    let paths = conn.paths();
    let path = paths.iter().find(|p| p.is_selected())?;
    let stats = path.stats();
    Some((
        stats.cwnd,
        stats.bandwidth_estimate,
        stats.lost_packets,
        stats.congestion_events,
    ))
}
pub fn pacing_path(conn: &Connection) -> (Option<u64>, PathKind, f64) {
    let paths = conn.paths();
    for path in paths.iter() {
        if path.is_selected() {
            return (
                path.stats().bandwidth_estimate,
                kind(path.remote_addr()),
                path.rtt().as_secs_f64() * 1000.0,
            );
        }
    }
    (None, PathKind::None, 0.0)
}
pub async fn endpoint(key: SecretKey, port: u16, floor: rc_proto::cc::Floor) -> Result<Endpoint> {
    Ok(Endpoint::builder(presets::Minimal)
        .secret_key(key)
        .alpns(vec![
            rc_proto::proto::ALPN.to_vec(),
            rc_proto::proto::MEET_ALPN.to_vec(),
            super::term::ALPN.to_vec(),
        ])
        .relay_mode(RelayMode::Disabled)
        .transport_config(rc_proto::net::meet_transport_config_with_floor(floor))
        .bind_addr(format!("0.0.0.0:{port}"))?
        .bind()
        .await?)
}

/// Keep length-prefixed reads alive when another session event wins select!.
/// Cancelling only the channel receive cannot discard a partial wire frame.
pub struct ControlReader {
    messages: tokio::sync::mpsc::Receiver<Result<super::proto::Msg>>,
    task: tokio::task::JoinHandle<()>,
}
impl ControlReader {
    pub fn new(mut recv: iroh::endpoint::RecvStream) -> Self {
        let (tx, messages) = tokio::sync::mpsc::channel(32);
        let task = tokio::spawn(async move {
            loop {
                let message = super::proto::read_msg(&mut recv).await;
                let ended = message.is_err();
                if tx.send(message).await.is_err() || ended {
                    break;
                }
            }
        });
        Self { messages, task }
    }
    pub async fn recv(&mut self) -> Result<super::proto::Msg> {
        self.messages
            .recv()
            .await
            .unwrap_or_else(|| Err(anyhow::anyhow!("control reader ended")))
    }
}
impl Drop for ControlReader {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::super::proto::{self, Msg};
    use super::*;
    use std::time::Duration;
    #[tokio::test]
    async fn fragmented_control_frame_survives_cancelled_receives() -> Result<()> {
        tokio::time::timeout(Duration::from_secs(10), async {
            let server = endpoint(SecretKey::generate(), 0, rc_proto::cc::Floor::new()).await?;
            let client = endpoint(SecretKey::generate(), 0, rc_proto::cc::Floor::new()).await?;
            let accepting = server.clone();
            let task = tokio::spawn(async move { accepting.accept().await.unwrap().await });
            let address = std::net::SocketAddr::from((
                [127, 0, 0, 1],
                rc_proto::discovery::iroh_v4_port(&server),
            ));
            let conn = client
                .connect(
                    iroh::EndpointAddr::new(server.id()).with_ip_addr(address),
                    proto::ALPN,
                )
                .await?;
            let peer = task.await??;
            let (mut send, _recv) = conn.open_bi().await?;
            let expected = Msg::Ping { t_us: 123456789 };
            let wire = expected.encode();
            send.write_all(&wire[..2]).await?;
            let (_send, recv) = peer.accept_bi().await?;
            let mut reader = ControlReader::new(recv);
            // Cancel consumers in both the middle of the length and the body.
            for part in [&wire[2..5], &wire[5..]] {
                for _ in 0..3 {
                    assert!(
                        tokio::time::timeout(Duration::from_millis(15), reader.recv())
                            .await
                            .is_err()
                    );
                }
                send.write_all(part).await?;
            }
            assert_eq!(reader.recv().await?, expected);
            send.write_all(&Msg::ReleaseAll.encode()).await?;
            assert_eq!(reader.recv().await?, Msg::ReleaseAll);
            drop(reader);
            conn.close(0u32.into(), b"test done");
            client.close().await;
            server.close().await;
            anyhow::Ok(())
        })
        .await?
    }
}
