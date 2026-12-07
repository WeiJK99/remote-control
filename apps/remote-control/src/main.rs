//! Platform-specific application entry points.
#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

#[cfg(windows)]
include!("windows_main.rs");

#[cfg(target_os = "linux")]
mod linux;

#[cfg(target_os = "linux")]
fn main() -> anyhow::Result<()> {
    linux::run()
}

#[cfg(not(any(windows, target_os = "linux")))]
compile_error!("remote-control desktop supports Windows and Linux");
