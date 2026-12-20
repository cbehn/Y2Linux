//! Thin Y2Allen companion IPC bridge (`y2-platform homelab <status|travel|cron|setup|tailscale|ssh|navidrome|radio|gifts>`).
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
use y2p_core::{
    command,
    json::{Object, ObjectExt},
    Root,
};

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

/// Route canonical `homelab <action> [target] [value] [extra] [--probe]` invocations.
pub fn route(args: &[&str]) -> Option<Command> {
    let ["homelab", action, rest @ ..] = args else {
        return None;
    };
    if ![
        "status",
        "travel",
        "cron",
        "setup",
        "tailscale",
        "ssh",
        "navidrome",
        "radio",
        "gifts",
    ]
    .contains(action)
    {
        return None;
    }
    let (probe, pos) = match rest.split_last() {
        Some((&"--probe", head)) => (true, head),
        _ => (false, rest),
    };
    if pos.len() > 3 {
        return None;
    }
    let action = (*action).to_string();
    let target = pos.first().map(|s| (*s).to_string());
    let value = pos.get(1).map(|s| (*s).to_string());
    let extra = pos.get(2).map(|s| (*s).to_string());
    Some(Box::new(move |root| {
        run(
            root,
            &action,
            target.as_deref(),
            value.as_deref(),
            extra.as_deref(),
            probe,
        )
    }))
}

fn run(
    root: &Root,
    action: &str,
    target: Option<&str>,
    value: Option<&str>,
    extra: Option<&str>,
    probe: bool,
) -> Outcome {
    match run_inner(root, action, target, value, extra, probe) {
        Ok(reply) => Ok(reply),
        Err(error) => Reply::unsorted(
            &Object::new()
                .with("state", "Failed")
                .with("failure", error.message()),
            1,
        ),
    }
}

fn run_inner(
    root: &Root,
    action: &str,
    target: Option<&str>,
    value: Option<&str>,
    extra: Option<&str>,
    probe: bool,
) -> Outcome {
    match action {
        "status" => run_status(root, probe),
        "travel" => run_travel(root, target.unwrap_or("status")),
        "cron" => run_cron(root, target.unwrap_or("list"), value),
        "setup" => run_setup(root, target.unwrap_or("status"), value),
        "tailscale" => run_tailscale(root, target.unwrap_or("status")),
        "ssh" => run_ssh(root, target.unwrap_or("status"), value),
        "navidrome" => run_navidrome(root, target.unwrap_or("status"), value, extra),
        "radio" => run_radio(root, target.unwrap_or("status"), value, extra),
        "gifts" => run_gifts(root, target.unwrap_or("list"), value, extra),
        _ => Err(Failure::value("unknown_homelab_action")),
    }
}

fn extract_companion_error(output: Option<&str>, reason: Option<&str>) -> String {
    if let Some(raw) = output.map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(raw) {
            if let Some(msg) = parsed
                .get("failure")
                .or_else(|| parsed.get("error"))
                .or_else(|| parsed.get("message"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return msg.to_string();
            }
        }
        return raw.to_string();
    }
    match reason {
        Some("command_timeout") => "Companion command timed out".to_string(),
        Some("command_unavailable") => "y2-companion binary unavailable".to_string(),
        Some(other) if !other.is_empty() => other.to_string(),
        _ => "companion_failed".to_string(),
    }
}

fn relay_companion(root: &Root, argv: &[&str], timeout: f64) -> Outcome {
    let outcome = command::run_with(root, argv, timeout, command::LIMIT, true);
    if !outcome.ok {
        let msg = extract_companion_error(outcome.output.as_deref(), outcome.reason.as_deref());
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
        "enable" | "login" | "logout" => 20.0,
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

fn run_navidrome(root: &Root, action: &str, arg1: Option<&str>, arg2: Option<&str>) -> Outcome {
    match (action, arg1, arg2) {
        ("status", None, None) => relay_companion(root, &[COMPANION, "navidrome", "status"], 10.0),
        ("set", Some(key), Some(val)) => {
            relay_companion(root, &[COMPANION, "navidrome", "set", key, val], 5.0)
        }
        ("plan", None, None) => relay_companion(root, &[COMPANION, "navidrome", "plan"], 60.0),
        ("start", mode_opt, None) => {
            let mode = mode_opt.unwrap_or("normal");
            relay_companion(root, &[COMPANION, "navidrome", "start", mode], 10.0)
        }
        ("cancel", None, None) => relay_companion(root, &[COMPANION, "navidrome", "cancel"], 5.0),
        _ => Err(Failure::value("navidrome_arguments_invalid")),
    }
}

fn run_radio(root: &Root, action: &str, arg1: Option<&str>, arg2: Option<&str>) -> Outcome {
    match (action, arg1, arg2) {
        ("status", None, None) => relay_companion(root, &[COMPANION, "radio", "status"], 5.0),
        ("set", Some(key), Some(val)) => {
            relay_companion(root, &[COMPANION, "radio", "set", key, val], 5.0)
        }
        _ => Err(Failure::value("radio_arguments_invalid")),
    }
}

fn run_gifts(root: &Root, action: &str, arg1: Option<&str>, arg2: Option<&str>) -> Outcome {
    match (action, arg1, arg2) {
        ("check", None, None) => relay_companion(root, &[COMPANION, "gifts", "check"], 30.0),
        ("list", None, None) => relay_companion(root, &[COMPANION, "gifts", "list"], 5.0),
        ("mark-seen", Some(drop_id), None) => {
            relay_companion(root, &[COMPANION, "gifts", "mark-seen", drop_id], 5.0)
        }
        _ => Err(Failure::value("gifts_arguments_invalid")),
    }
}

fn setup_start(root: &Root, mode: &str) -> Outcome {
    if !matches!(mode, "homelab" | "ssh" | "radio") {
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

#[cfg(test)]
mod tests {
    use super::*;
    use y2p_core::command::Outcome as CmdOutcome;

    #[test]
    fn tailscale_failure_emits_failure_field_for_reborn() {
        let dir = std::env::temp_dir().join(format!("y2-homelab-test-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let root = Root::fixture(&dir).with_answers(vec![(
            vec![
                COMPANION.to_string(),
                "tailscale".to_string(),
                "login".to_string(),
            ],
            CmdOutcome {
                ok: false,
                reason: Some("command_failed".to_string()),
                output: Some(
                    r#"{"state":"Failed","failure":"Connect Wi-Fi before signing in to Tailscale"}"#
                        .to_string(),
                ),
            },
        )]);
        let cmd = route(&["homelab", "tailscale", "login"]).expect("route");
        let reply = cmd(&root).expect("failed reply record");
        assert_eq!(reply.code, 1);
        let json: serde_json::Value = serde_json::from_str(&reply.stdout).unwrap();
        assert_eq!(json["state"], "Failed");
        assert_eq!(
            json["failure"],
            "Connect Wi-Fi before signing in to Tailscale"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn timeout_reason_is_humanized() {
        assert_eq!(
            extract_companion_error(None, Some("command_timeout")),
            "Companion command timed out"
        );
    }

    #[test]
    fn navidrome_routes_set_and_plan_with_expected_args() {
        let dir = std::env::temp_dir().join(format!("y2-homelab-nav-test-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let root = Root::fixture(&dir).with_answers(vec![(
            vec![
                COMPANION.to_string(),
                "navidrome".to_string(),
                "set".to_string(),
                "tier1_percent".to_string(),
                "60".to_string(),
            ],
            CmdOutcome {
                ok: true,
                reason: None,
                output: Some(r#"{"tier1_percent":60}"#.to_string()),
            },
        )]);
        let cmd = route(&["homelab", "navidrome", "set", "tier1_percent", "60"]).expect("route");
        let reply = cmd(&root).expect("navidrome set reply");
        assert_eq!(reply.code, 0);
        assert!(reply.stdout.contains("\"tier1_percent\":60"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn radio_routes_status_set_and_setup_radio() {
        let dir = std::env::temp_dir().join(format!("y2-homelab-radio-test-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let root = Root::fixture(&dir).with_answers(vec![
            (
                vec![
                    COMPANION.to_string(),
                    "radio".to_string(),
                    "status".to_string(),
                ],
                CmdOutcome {
                    ok: true,
                    reason: None,
                    output: Some(r#"{"auto_reconnect":true,"stations":[]}"#.to_string()),
                },
            ),
            (
                vec![
                    COMPANION.to_string(),
                    "radio".to_string(),
                    "set".to_string(),
                    "auto_reconnect".to_string(),
                    "off".to_string(),
                ],
                CmdOutcome {
                    ok: true,
                    reason: None,
                    output: Some(r#"{"auto_reconnect":false,"stations":[]}"#.to_string()),
                },
            ),
        ]);

        let status_cmd = route(&["homelab", "radio", "status"]).expect("radio status route");
        let status_reply = status_cmd(&root).expect("radio status reply");
        assert_eq!(status_reply.code, 0);
        assert!(status_reply.stdout.contains("\"auto_reconnect\":true"));

        let set_cmd =
            route(&["homelab", "radio", "set", "auto_reconnect", "off"]).expect("radio set route");
        let set_reply = set_cmd(&root).expect("radio set reply");
        assert_eq!(set_reply.code, 0);
        assert!(set_reply.stdout.contains("\"auto_reconnect\":false"));

        assert!(route(&["homelab", "setup", "start", "radio"]).is_some());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn gifts_routes_check_list_and_mark_seen() {
        let dir = std::env::temp_dir().join(format!("y2-homelab-gifts-test-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let root = Root::fixture(&dir).with_answers(vec![
            (
                vec![COMPANION.to_string(), "gifts".to_string(), "check".to_string()],
                CmdOutcome {
                    ok: true,
                    reason: None,
                    output: Some(r#"{"time_valid":true,"drops":[]}"#.to_string()),
                },
            ),
            (
                vec![COMPANION.to_string(), "gifts".to_string(), "list".to_string()],
                CmdOutcome {
                    ok: true,
                    reason: None,
                    output: Some(r#"{"time_valid":true,"drops":[]}"#.to_string()),
                },
            ),
            (
                vec![
                    COMPANION.to_string(),
                    "gifts".to_string(),
                    "mark-seen".to_string(),
                    "ch01-xmas".to_string(),
                ],
                CmdOutcome {
                    ok: true,
                    reason: None,
                    output: Some(r#"{"time_valid":true,"unseen_count":0,"drops":[]}"#.to_string()),
                },
            ),
        ]);

        let check_reply = route(&["homelab", "gifts", "check"]).unwrap()(&root).unwrap();
        assert_eq!(check_reply.code, 0);
        assert!(check_reply.stdout.contains("\"time_valid\":true"));

        let list_reply = route(&["homelab", "gifts", "list"]).unwrap()(&root).unwrap();
        assert_eq!(list_reply.code, 0);

        let seen_reply =
            route(&["homelab", "gifts", "mark-seen", "ch01-xmas"]).unwrap()(&root).unwrap();
        assert_eq!(seen_reply.code, 0);
        assert!(seen_reply.stdout.contains("\"unseen_count\":0"));
        let _ = fs::remove_dir_all(&dir);
    }
}
