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
        ])
        .relay_mode(RelayMode::Disabled)
        .transport_config(rc_proto::net::meet_transport_config_with_floor(floor))
        .bind_addr(format!("0.0.0.0:{port}"))?
        .bind()
        .await?)
}
