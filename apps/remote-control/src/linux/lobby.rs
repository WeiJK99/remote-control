use anyhow::{Context, Result, ensure};
use std::{path::Path, process::Command};
pub fn run(key: Option<&Path>) -> Result<()> {
    let executable = std::env::current_exe()?;
    let mut command = Command::new("python3");
    command
        .args(["-c", include_str!("lobby_helper.py")])
        .arg(executable);
    if let Some(key) = key {
        command.arg(key);
    }
    let status = command
        .status()
        .context("open GTK connection window (python3-gi and GTK3 required)")?;
    ensure!(status.success(), "connection window exited with {status}");
    Ok(())
}
