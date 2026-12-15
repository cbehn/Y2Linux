//! Thin Y2Allen companion IPC bridge (`y2-platform homelab <status|travel|cron|setup|tailscale|ssh>`).
// SPDX-License-Identifier: GPL-2.0-only
use super::Command;
use crate::reply::{Failure, Outcome, Reply};
use std::{
    fs,
    path::Path,
    process::{Command as Process, Stdio},
    thread,
    time::{Duration, Instant},
};
use y2p_core::{command, Root};

const COMPANION: &str = "/usr/sbin/y2-companion";
const RADIO: &str = "/usr/sbin/y2-radio";
const SETUP_PID: &str = "/run/y2/setup-server.pid";
const SETUP_SESSION: &str = "/run/y2/setup-session.json";

/// Spawn `y2-companion event <event>` detached when running on the real player root.
pub(crate) fn spawn_event(root: &Root, event: &str) {
    if !root.is_real() || !Path::new(COMPANION).is_file() {
        return;
    }
    let _ = Process::new(COMPANION)
        .args(["event", event])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

/// Route canonical `homelab <action> [target] [value] [--probe]` invocations.
pub fn route(args: &[&str]) -> Option<Command> {
    let ["homelab", action, rest @ ..] = args else {
        return None;
    };
    if !["status", "travel", "cron", "setup", "tailscale", "ssh"].contains(action) {
        return None;
    }
    let (probe, pos) = match rest.split_last() {
        Some((&"--probe", head)) => (true, head),
        _ => (false, rest),
    };
    if pos.len() > 2 {
        return None;
    }
    let action = (*action).to_string();
    let target = pos.first().map(|s| (*s).to_string());
    let value = pos.get(1).map(|s| (*s).to_string());
    Some(Box::new(move |root| {
        run(root, &action, target.as_deref(), value.as_deref(), probe)
    }))
}

fn run(
    root: &Root,
    action: &str,
    target: Option<&str>,
    value: Option<&str>,
    probe: bool,
) -> Outcome {
    match action {
        "status" => run_status(root, probe),
        "travel" => run_travel(root, target.unwrap_or("status")),
        "cron" => run_cron(root, target.unwrap_or("list"), value),
        "setup" => run_setup(root, target.unwrap_or("status"), value),
        "tailscale" => run_tailscale(root, target.unwrap_or("status")),
        "ssh" => run_ssh(root, target.unwrap_or("status"), value),
        _ => Err(Failure::value("unknown_homelab_action")),
    }
}

fn relay_companion(root: &Root, argv: &[&str], timeout: f64) -> Outcome {
    let outcome = command::run(root, argv, timeout);
    if !outcome.ok {
        let msg = outcome
            .output
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(outcome.reason.as_deref())
            .unwrap_or("companion_failed");
        return Err(Failure::value(msg));
    }
    let text = outcome.output.unwrap_or_else(|| "{}".to_string());
    Ok(Reply::text(text.trim().to_string()))
}

fn run_status(root: &Root, probe: bool) -> Outcome {
    if probe {
        relay_companion(root, &[COMPANION, "status", "--full", "--probe"], 15.0)
    } else {
        relay_companion(root, &[COMPANION, "status", "--full"], 10.0)
    }
}

fn run_travel(root: &Root, action: &str) -> Outcome {
    if !matches!(action, "status" | "on" | "off") {
        return Err(Failure::value("travel_action_invalid"));
    }
    let reply = relay_companion(root, &[COMPANION, "travel", action], 5.0)?;
    if matches!(action, "on" | "off") && Path::new(RADIO).is_file() {
        let switch = if action == "on" { "off" } else { "on" };
        let _ = command::run(root, &[RADIO, "wifi", switch], 10.0);
    }
    Ok(reply)
}

fn run_cron(root: &Root, action: &str, line: Option<&str>) -> Outcome {
    match (action, line) {
        ("list", None) => relay_companion(root, &[COMPANION, "cron", "list"], 5.0),
        ("toggle", Some(line)) => relay_companion(root, &[COMPANION, "cron", "toggle", line], 5.0),
        ("run", Some(line)) => relay_companion(root, &[COMPANION, "cron", "run", line], 30.0),
        _ => Err(Failure::value("cron_arguments_invalid")),
    }
}

fn run_setup(root: &Root, action: &str, mode: Option<&str>) -> Outcome {
    match action {
        "start" => setup_start(root, mode.unwrap_or("homelab")),
        "stop" => setup_stop(root),
        "status" => setup_status(root),
        _ => Err(Failure::value("setup_action_invalid")),
    }
}

fn run_tailscale(root: &Root, action: &str) -> Outcome {
    let timeout = match action {
        "status" | "cancel" | "disable" => 5.0,
        "enable" | "login" | "logout" => 15.0,
        _ => return Err(Failure::value("tailscale_action_invalid")),
    };
    relay_companion(root, &[COMPANION, "tailscale", action], timeout)
}

fn run_ssh(root: &Root, action: &str, value: Option<&str>) -> Outcome {
    match (action, value) {
        ("status", None) => relay_companion(root, &[COMPANION, "ssh", "status"], 5.0),
        ("enable", None) => relay_companion(root, &[COMPANION, "ssh", "enable"], 10.0),
        ("disable", None) => relay_companion(root, &[COMPANION, "ssh", "disable"], 5.0),
        ("auto-off", Some(val)) => relay_companion(root, &[COMPANION, "ssh", "auto-off", val], 5.0),
        ("clear-keys", None) => relay_companion(root, &[COMPANION, "ssh", "clear-keys"], 5.0),
        _ => Err(Failure::value("ssh_arguments_invalid")),
    }
}

fn setup_start(root: &Root, mode: &str) -> Outcome {
    if !matches!(mode, "homelab" | "ssh") {
        return Err(Failure::value("setup_mode_invalid"));
    }
    let _ = setup_stop(root);
    let child = Process::new(COMPANION)
        .args(["setup", mode])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| Failure::os(e, Path::new(COMPANION)))?;

    let pid_path = root.path(SETUP_PID);
    if let Some(parent) = pid_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(&pid_path, format!("{}\n", child.id()));

    let session_path = root.path(SETUP_SESSION);
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if let Ok(raw) = fs::read_to_string(&session_path) {
            let trimmed = raw.trim();
            if trimmed.contains("\"listening\"") {
                return Ok(Reply::text(trimmed.to_string()));
            }
        }
        thread::sleep(Duration::from_millis(50));
    }
    Ok(Reply::text("{\"state\":\"starting\"}".to_string()))
}

fn setup_stop(root: &Root) -> Outcome {
    let pid_path = root.path(SETUP_PID);
    if let Ok(raw) = fs::read_to_string(&pid_path) {
        let pid = raw.trim();
        if !pid.is_empty() && pid.chars().all(|c| c.is_ascii_digit()) {
            let _ = command::run(root, &["/bin/kill", "-TERM", pid], 2.0);
        }
        let _ = fs::remove_file(&pid_path);
    }
    Ok(Reply::text("{\"state\":\"cancelled\"}".to_string()))
}

fn setup_status(root: &Root) -> Outcome {
    let session_path = root.path(SETUP_SESSION);
    if let Ok(raw) = fs::read_to_string(&session_path) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return Ok(Reply::text(trimmed.to_string()));
        }
    }
    Ok(Reply::text("{\"state\":\"idle\"}".to_string()))
}
