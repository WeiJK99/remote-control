//! Linux CLI and explicitly authorized desktop sessions.
pub(crate) use rc_proto::{cc, proto};
pub(crate) mod audio;
mod capture;
mod clipboard;
mod doctor;
mod encoder;
mod host;
mod identity;
mod input;
#[path = "../input_guard.rs"]
mod input_guard;
mod lobby;
#[allow(dead_code)]
#[path = "../lossim.rs"]
pub(crate) mod lossim;
pub(crate) mod net;
mod portal;
#[allow(dead_code)]
#[path = "../ident.rs"]
mod proof;
#[allow(dead_code)]
#[path = "../stats.rs"]
pub(crate) mod stats;
mod term;
pub(crate) mod trace;
#[allow(dead_code)]
#[path = "../video_rx.rs"]
mod video_rx;
#[allow(dead_code)]
#[path = "../video_tx.rs"]
mod video_tx;
mod view;
use anyhow::{Result, bail};
use clap::{CommandFactory, Parser, Subcommand};
use serde::Serialize;
use std::{net::Ipv4Addr, path::PathBuf, time::Duration};

#[derive(Parser)]
#[command(version = env!("RC_APP_VERSION"), about = "Remote Control for Linux (desktop preview)")]
struct Cli {
    /// Identity file (default: $XDG_CONFIG_HOME/remote-control/device.key).
    #[arg(long, global = true)]
    key: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<Command>,
}
#[derive(Subcommand)]
enum Command {
    /// Host an explicitly authorized Linux desktop session.
    Host(host::HostArgs),
    /// Open the graphical connection and host window.
    Lobby,
    /// Connect to a device and open the Linux desktop viewer.
    View(view::ViewArgs),
    /// Print this device's persistent identity.
    Id,
    /// Open an interactive remote terminal.
    Shell(term::TerminalArgs),
    /// Execute a remote shell command with streamed output.
    Exec(term::ExecArgs),
    /// Discover devices on local IPv4 networks (does not establish trust).
    Devices {
        #[arg(long, default_value = "2", value_parser = scan_seconds)]
        scan: f64,
        #[arg(long)]
        json: bool,
    },
    /// Capture the current X11 screen to a new PNG file.
    Snapshot {
        #[arg(long)]
        output: PathBuf,
    },
    /// Inspect Linux prerequisites without changing settings.
    Doctor {
        #[arg(long)]
        json: bool,
    },
}
fn scan_seconds(value: &str) -> std::result::Result<f64, String> {
    let seconds: f64 = value
        .parse()
        .map_err(|_| "scan must be a number".to_string())?;
    if !seconds.is_finite() || !(0.1..=60.0).contains(&seconds) {
        return Err("scan must be between 0.1 and 60 seconds".into());
    }
    Ok(seconds)
}
fn networks() -> Vec<(Ipv4Addr, Ipv4Addr)> {
    let mut result = Vec::new();
    for iface in netdev::get_interfaces() {
        if !iface.is_up() || iface.is_loopback() {
            continue;
        }
        for net in iface.ipv4 {
            if net.prefix_len() < 32 && !net.addr().is_link_local() {
                let pair = (net.addr(), net.broadcast());
                if !result.contains(&pair) {
                    result.push(pair);
                }
            }
        }
    }
    result
}
#[derive(Serialize)]
struct Device {
    id: String,
    name: String,
    address: String,
    form: u8,
}
pub fn run() -> Result<()> {
    let cli = Cli::parse();
    let Some(command) = cli.command else {
        if std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some() {
            return lobby::run(cli.key.as_deref());
        }
        Cli::command().print_help()?;
        println!();
        return Ok(());
    };
    match &command {
        Command::Lobby => return lobby::run(cli.key.as_deref()),
        Command::Doctor { json } => return doctor::print(*json),
        Command::Snapshot { output } => return capture::snapshot(output),
        _ => {}
    }
    let key_path = match cli.key {
        Some(path) => path,
        None => identity::key_path(
            std::env::var_os("XDG_CONFIG_HOME").as_deref(),
            std::env::var_os("HOME").as_deref(),
        )?,
    };
    let key = identity::load_or_create(&key_path)?;
    match command {
        Command::Shell(args) => {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?;
            let code = runtime.block_on(term::client(key, args, None))?;
            std::process::exit(code);
        }
        Command::Exec(args) => {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?;
            let code = runtime.block_on(term::client(key, args.target, Some(args.command)))?;
            std::process::exit(code);
        }
        Command::View(args) => {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?;
            return runtime.block_on(view::run(key, args));
        }
        Command::Host(args) => {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?;
            return runtime.block_on(host::run(key, key_path, args));
        }
        Command::Id => println!("{}", key.public()),
        Command::Devices { scan, json } => {
            let ifaces = networks();
            if ifaces.is_empty() {
                bail!("no active IPv4 broadcast interfaces found");
            }
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            let found = runtime.block_on(rc_proto::discovery::scan_ifaces(
                Duration::from_secs_f64(scan),
                &key.public(),
                &ifaces,
                &[],
            ))?;
            let devices: Vec<Device> = found
                .into_iter()
                .map(|d| Device {
                    id: d.id.to_string(),
                    name: d.name,
                    address: d.addr.to_string(),
                    form: d.form,
                })
                .collect();
            if json {
                println!("{}", serde_json::to_string_pretty(&devices)?);
            } else {
                for device in &devices {
                    println!("{}\t{}\t{}", device.name, device.address, device.id);
                }
                if devices.is_empty() {
                    println!("no devices discovered");
                }
            }
        }
        Command::Lobby | Command::Doctor { .. } | Command::Snapshot { .. } => unreachable!(),
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scan_is_bounded_and_finite() {
        for value in ["NaN", "inf", "-1", "0", "61", "oops"] {
            assert!(scan_seconds(value).is_err());
        }
        for value in ["0.1", "2", "60"] {
            assert!(scan_seconds(value).is_ok());
        }
    }
    #[test]
    fn cli_validates_commands_and_duration() {
        assert!(Cli::try_parse_from(["remote-control", "host"]).is_err());
        assert!(Cli::try_parse_from(["remote-control", "view"]).is_err());
        assert!(Cli::try_parse_from(["remote-control", "devices", "--scan", "NaN"]).is_err());
    }
}
