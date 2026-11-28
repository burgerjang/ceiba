//! The status line of a Claude Code session: the login's own status line command when it has one, else the model and a context bar.

use std::fmt::Write as _;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

const OWN_COMMAND_TIMEOUT: Duration = Duration::from_secs(3);
const BAR_CELLS: usize = 10;

/// The line for the status line input `input`, which Claude Code writes as JSON.
pub fn run(input: &[u8], config_dir: &Path) -> String {
    own_command(config_dir)
        .and_then(|command| run_command(&command, input))
        .unwrap_or_else(|| line(input))
}

/// The Claude config folder of this session: `CLAUDE_CONFIG_DIR`, else `~/.claude`.
pub fn config_dir() -> PathBuf {
    match std::env::var_os("CLAUDE_CONFIG_DIR").filter(|dir| !dir.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".claude"),
    }
}

/// The status line command that the login set for itself, if any; Ceiba's own command is not one.
fn own_command(config_dir: &Path) -> Option<String> {
    let text = std::fs::read(config_dir.join("settings.json")).ok()?;
    let settings: Value = serde_json::from_slice(&text).ok()?;
    let line = settings.get("statusLine")?;
    if line.get("type").and_then(Value::as_str) != Some("command") {
        return None;
    }
    let command = line.get("command")?.as_str()?.trim();
    (!command.is_empty() && !command.contains("ceiba-hook")).then(|| command.to_string())
}

fn run_command(command: &str, input: &[u8]) -> Option<String> {
    let mut child = Command::new("sh")
        .args(["-c", command])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(input);
    }
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if started.elapsed() < OWN_COMMAND_TIMEOUT => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let output = child.wait_with_output().ok()?;
    let text = String::from_utf8_lossy(&output.stdout)
        .trim_end()
        .to_string();
    (output.status.success() && !text.is_empty()).then_some(text)
}

/// `[Opus 5.5] ██░░░░░░░░ 23%`: the model and how full the context window is.
pub fn line(input: &[u8]) -> String {
    let json: Value = serde_json::from_slice(input).unwrap_or(Value::Null);
    let model = json
        .pointer("/model/display_name")
        .or_else(|| json.pointer("/model/id"))
        .and_then(Value::as_str)
        .unwrap_or("?");
    let mut out = format!("[{model}]");
    if let Some(percent) = context_percent(&json) {
        let filled = (percent * BAR_CELLS).div_ceil(100).min(BAR_CELLS);
        let color = match percent {
            0..=69 => "32",
            70..=84 => "33",
            _ => "31",
        };
        let _ = write!(
            out,
            " \x1b[{color}m{}{}\x1b[0m {percent}%",
            "█".repeat(filled),
            "░".repeat(BAR_CELLS - filled)
        );
    }
    out
}

fn context_percent(json: &Value) -> Option<usize> {
    let size = json
        .pointer("/context_window/context_window_size")?
        .as_u64()?;
    if size == 0 {
        return None;
    }
    let usage = json.pointer("/context_window/current_usage");
    let part = |key: &str| {
        usage
            .and_then(|usage| usage.get(key))
            .and_then(Value::as_u64)
            .unwrap_or(0)
    };
    let used = part("input_tokens")
        + part("cache_creation_input_tokens")
        + part("cache_read_input_tokens");
    Some(((used * 100 + size / 2) / size).min(100) as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    const INPUT: &[u8] = br#"{"model":{"id":"claude-opus-5-5","display_name":"Opus 5.5"},
        "context_window":{"context_window_size":200000,"current_usage":{"input_tokens":6000,"cache_creation_input_tokens":4000,"cache_read_input_tokens":36000}}}"#;

    #[test]
    fn the_line_shows_the_model_and_a_context_bar() {
        assert_eq!(line(INPUT), "[Opus 5.5] \x1b[32m███░░░░░░░\x1b[0m 23%");
        assert_eq!(
            line(br#"{"model":{"id":"claude-opus-5-5"}}"#),
            "[claude-opus-5-5]"
        );
        assert_eq!(line(b"not json"), "[?]");
    }

    #[test]
    fn a_full_context_turns_the_bar_red() {
        let full = br#"{"model":{"display_name":"Opus 5.5"},"context_window":{"context_window_size":100,"current_usage":{"input_tokens":91}}}"#;
        assert_eq!(line(full), "[Opus 5.5] \x1b[31m██████████\x1b[0m 91%");
    }

    #[test]
    fn the_login_keeps_its_own_status_line_command() {
        let dir = tempfile::tempdir().expect("temp dir");
        assert_eq!(run(INPUT, dir.path()), line(INPUT));
        let settings = |command: &str| {
            let text = serde_json::json!({"statusLine": {"type": "command", "command": command}});
            std::fs::write(dir.path().join("settings.json"), text.to_string()).expect("settings");
        };
        settings("cat >/dev/null; printf 'my hud'");
        assert_eq!(run(INPUT, dir.path()), "my hud");
        settings("exit 3");
        assert_eq!(
            run(INPUT, dir.path()),
            line(INPUT),
            "a failing command falls back"
        );
        settings("'/home/jane/.ceiba/bin/ceiba-hook' claude statusline");
        assert_eq!(
            run(INPUT, dir.path()),
            line(INPUT),
            "Ceiba does not call itself"
        );
    }
}
