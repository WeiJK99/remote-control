//! Platform-specific application entry points.
#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

// Keep exported macros outside include!: crate::log! must resolve directly.
#[cfg(windows)]
/// `log!(...)`: one line on stdout with the seconds since start.
#[macro_export]
macro_rules! log {
    ($($t:tt)*) => {{
        if !$crate::stats::QUIET.load(std::sync::atomic::Ordering::Relaxed) {
            println!("[{:>8.3}] {}", $crate::stats::now_us() as f64 / 1e6, format!($($t)*));
        }
    }};
}

#[cfg(windows)]
include!("windows_main.rs");

#[cfg(target_os = "linux")]
mod linux;

#[cfg(target_os = "linux")]
use linux::{audio, cc, lossim, net, proto, stats, trace};

#[cfg(target_os = "linux")]
#[macro_export]
macro_rules! log {
    ($($t:tt)*) => { eprintln!($($t)*) };
}

#[cfg(target_os = "linux")]
fn main() -> anyhow::Result<()> {
    linux::run()
}

#[cfg(not(any(windows, target_os = "linux")))]
compile_error!("remote-control desktop supports Windows and Linux");
