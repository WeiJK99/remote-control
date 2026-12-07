//! Native Linux CLI foundation; desktop backends are developed separately.
mod capture;
mod doctor;
mod identity;
use anyhow::{Result, bail};
use clap::{CommandFactory, Parser, Subcommand};
use serde::Serialize;
use std::{net::Ipv4Addr, path::PathBuf, time::Duration};

#[derive(Parser)]
#[command(version = env!("RC_APP_VERSION"), about = "Remote Control for Linux (CLI preview)")]
struct Cli {
    /// Identity file (default: $XDG_CONFIG_HOME/remote-control/device.key).
    #[arg(long, global = true)]
    key: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<Command>,
}
#[derive(Subcommand)]
enum Command {
    /// Print this device's persistent identity.
    Id,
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
        Cli::command().print_help()?;
        println!();
        return Ok(());
    };
    match &command {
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
        Command::Doctor { .. } | Command::Snapshot { .. } => unreachable!(),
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
    fn cli_rejects_unimplemented_commands_and_invalid_duration() {
        assert!(Cli::try_parse_from(["remote-control", "host"]).is_err());
        assert!(Cli::try_parse_from(["remote-control", "view"]).is_err());
        assert!(Cli::try_parse_from(["remote-control", "devices", "--scan", "NaN"]).is_err());
    }
}
