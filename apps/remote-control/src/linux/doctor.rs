use anyhow::Result;
use serde::Serialize;
use std::{collections::BTreeMap, fs, process::Command};
#[derive(Serialize)]
struct Report {
    version: &'static str,
    architecture: &'static str,
    os: BTreeMap<String, String>,
    session_type: String,
    display: Option<String>,
    wayland_display: Option<String>,
    session_bus_configured: bool,
    render_nodes: Vec<String>,
    tools: BTreeMap<&'static str, Option<String>>,
    desktop_sessions_implemented: bool,
    desktop_backends: Vec<&'static str>,
    wayland_requires_user_authorization: bool,
    notes: Vec<&'static str>,
}
fn os_fields(input: &str) -> BTreeMap<String, String> {
    input
        .lines()
        .filter_map(|line| {
            let (name, value) = line.split_once('=')?;
            if !["ID", "VERSION_ID", "PRETTY_NAME"].contains(&name) {
                return None;
            }
            Some((name.to_string(), value.trim_matches('"').to_string()))
        })
        .collect()
}
fn tool_version(name: &str, arg: &str) -> Option<String> {
    let output = Command::new(name).arg(arg).output().ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .next()
        .map(str::to_owned)
}
pub fn print(json: bool) -> Result<()> {
    let mut nodes: Vec<String> = fs::read_dir("/dev/dri")
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("renderD"))
        })
        .map(|p| p.display().to_string())
        .collect();
    nodes.sort();
    let mut notes = vec![
        "Linux desktop preview: explicit device authorization, X11 hosting/input, GTK viewer and Wayland Portal backend are implemented. Audio, text/PNG clipboard, remote shell/exec and the GTK connection window are implemented. Pure Wayland clipboard and file transfer are not implemented.",
    ];
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        notes.push("This process has no graphical display environment; run desktop probes inside the signed-in user's desktop session.");
    }
    let report = Report {
        version: env!("RC_APP_VERSION"),
        architecture: std::env::consts::ARCH,
        os: os_fields(&fs::read_to_string("/etc/os-release").unwrap_or_default()),
        session_type: std::env::var("XDG_SESSION_TYPE").unwrap_or_else(|_| "unknown".into()),
        display: std::env::var("DISPLAY").ok(),
        wayland_display: std::env::var("WAYLAND_DISPLAY").ok(),
        session_bus_configured: std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some(),
        render_nodes: nodes,
        tools: BTreeMap::from([
            ("ffmpeg", tool_version("ffmpeg", "-version")),
            ("pactl", tool_version("pactl", "--version")),
            ("pw-cli", tool_version("pw-cli", "--version")),
        ]),
        desktop_sessions_implemented: true,
        desktop_backends: vec!["x11", "wayland-portal"],
        wayland_requires_user_authorization: true,
        notes,
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!("Remote Control {} - Linux desktop preview", report.version);
        println!(
            "OS: {}",
            report
                .os
                .get("PRETTY_NAME")
                .map(String::as_str)
                .unwrap_or("unknown")
        );
        println!("Architecture: {}", report.architecture);
        println!("Session of this process: {}", report.session_type);
        println!("DISPLAY: {}", report.display.as_deref().unwrap_or("unset"));
        println!(
            "WAYLAND_DISPLAY: {}",
            report.wayland_display.as_deref().unwrap_or("unset")
        );
        println!("Render nodes: {}", report.render_nodes.join(", "));
        for (tool, version) in report.tools {
            println!("{tool}: {}", version.as_deref().unwrap_or("unavailable"));
        }
        for note in report.notes {
            println!("Note: {note}");
        }
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn release_file_is_data_not_shell_code() {
        let fields = os_fields(
            "ID=ubuntu\nVERSION_ID=\"22.04\"\nPRETTY_NAME=\"Ubuntu 22.04.5 LTS\"\nOTHER=$(touch /tmp/wrong)\n",
        );
        assert_eq!(fields["VERSION_ID"], "22.04");
        assert_eq!(fields["PRETTY_NAME"], "Ubuntu 22.04.5 LTS");
        assert_eq!(fields.len(), 3);
    }
}
