//! Optional monotonic frame traces shared by Linux host and viewer processes.
use std::{
    io::Write,
    sync::{Mutex, OnceLock},
};
static FILE: OnceLock<Option<Mutex<std::fs::File>>> = OnceLock::new();
pub fn init(role: &str) {
    FILE.get_or_init(|| {
        use std::os::unix::fs::OpenOptionsExt;
        let dir = std::env::var_os("RC_TRACE_DIR")?;
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(std::path::Path::new(&dir).join(format!("{role}-trace.csv")))
            .ok()
            .map(Mutex::new)
    });
}
pub fn on() -> bool {
    FILE.get().is_some_and(|f| f.is_some())
}
pub fn mark(frame: u32, stage: &str, timestamp: Option<i64>) {
    if let Some(Some(file)) = FILE.get() {
        let now = timestamp.unwrap_or_else(|| {
            let mut ts = libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            };
            // SAFETY: ts is a valid writable timespec, CLOCK_MONOTONIC is valid.
            unsafe {
                libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts);
            }
            ts.tv_sec * 1_000_000 + ts.tv_nsec / 1000
        });
        let _ = writeln!(file.lock().unwrap(), "{frame},{stage},{now}");
    }
}
pub fn value(frame: u32, name: &str, value: i64) {
    if let Some(Some(file)) = FILE.get() {
        let _ = writeln!(file.lock().unwrap(), "{frame},{name},{value}");
    }
}
