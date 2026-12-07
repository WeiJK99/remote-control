//! Windows D3D11 benchmark entry point.
#[cfg(windows)]
include!("../pattern_windows.rs");
#[cfg(not(windows))]
fn main() -> anyhow::Result<()> {
    anyhow::bail!("pattern requires Windows and D3D11")
}
