//! The hook link end to end: `ceiba run claude --print-command` attaches the hooks, and the `StopFailure` and `Notification` lines of `hooks.json` write the limit to the pane status.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{json, Value};

const SESSION: &str = "0e5a3f0c-7d59-4b1e-9d53-3f6e2a1c9b10";

struct Launch {
    env: Vec<(String, String)>,
    plugin: PathBuf,
    data: PathBuf,
    pane: String,
    work: PathBuf,
}

fn base_env(root: &Path) -> Vec<(String, String)> {
    let text = |path: PathBuf| path.to_string_lossy().into_owned();
    vec![
        ("HOME".to_string(), text(root.join("home"))),
        ("PATH".to_string(), "/usr/bin:/bin".to_string()),
        ("CEIBA_HOME".to_string(), text(root.join("data"))),
    ]
}

/// Prepares one Claude Code launch the way `ceiba run` does and reads the variables and the plugin folder it prints.
fn launch(root: &Path) -> Launch {
    let work = root.join("work");
    std::fs::create_dir_all(&work).expect("work");
    std::fs::create_dir_all(root.join("home")).expect("home");
    let output = Command::new(env!("CARGO_BIN_EXE_ceiba"))
        .args(["run", "claude", "--print-command"])
        .env_clear()
        .envs(base_env(root))
        .current_dir(&work)
        .output()
        .expect("ceiba runs");
    assert!(output.status.success(), "{output:?}");
    let line = String::from_utf8_lossy(&output.stdout).into_owned();
    let words: Vec<&str> = line.split_whitespace().collect();
    let env: Vec<(String, String)> = words
        .iter()
        .take_while(|word| word.starts_with("CEIBA_"))
        .filter_map(|word| word.split_once('='))
        .map(|(name, value)| (name.to_string(), value.trim_matches('\'').to_string()))
        .collect();
    let plugin = words
        .iter()
        .position(|word| *word == "--plugin-dir")
        .and_then(|at| words.get(at + 1))
        .map(|dir| PathBuf::from(dir.trim_matches('\'')))
        .expect("a plugin folder");
    let pane = env
        .iter()
        .find(|(name, _)| name == "CEIBA_PANE")
        .map(|(_, value)| value.clone())
        .expect("a pane");
    Launch {
        env,
        plugin,
        data: root.join("data"),
        pane,
        work,
    }
}

/// Runs the hook line that `hooks.json` gives for `event` under `sh`, the way Claude Code runs it.
fn run_hook(root: &Path, launch: &Launch, event: &str, input: &Value) -> std::process::Output {
    let hooks: Value = serde_json::from_slice(
        &std::fs::read(launch.plugin.join("hooks/hooks.json")).expect("hooks.json"),
    )
    .expect("JSON");
    let line = hooks["hooks"][event][0]["hooks"][0]["command"]
        .as_str()
        .unwrap_or_else(|| panic!("no `{event}` hook in {hooks}"))
        .to_string();
    let mut child = Command::new("/bin/sh")
        .args(["-c", &line])
        .env_clear()
        .envs(base_env(root))
        .envs(launch.env.iter().cloned())
        .current_dir(&launch.work)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the hook runs");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(input.to_string().as_bytes())
        .expect("input");
    child.wait_with_output().expect("the hook ends")
}

fn status(launch: &Launch) -> Value {
    let path = launch
        .data
        .join("run")
        .join(&launch.pane)
        .join("status.json");
    serde_json::from_slice(&std::fs::read(&path).expect("status.json")).expect("JSON")
}

fn input(launch: &Launch, transcript: &Path, event: &str, extra: Value) -> Value {
    let mut value = json!({
        "session_id": SESSION,
        "cwd": launch.work,
        "transcript_path": transcript,
        "hook_event_name": event,
    });
    if let (Some(object), Some(extra)) = (value.as_object_mut(), extra.as_object()) {
        object.extend(extra.clone());
    }
    value
}

#[test]
fn a_stop_failure_on_the_usage_limit_reaches_the_status_file_through_the_hook_line() {
    let dir = tempfile::tempdir().expect("temp dir");
    let root = dir.path().canonicalize().expect("a real path");
    let launch = launch(&root);
    let transcript = root.join("transcript.jsonl");
    std::fs::write(
        &transcript,
        include_str!("../../ceiba-agents/tests/fixtures/limit/claude_limit.jsonl"),
    )
    .expect("transcript");
    let prompt = run_hook(
        &root,
        &launch,
        "UserPromptSubmit",
        &input(
            &launch,
            &transcript,
            "UserPromptSubmit",
            json!({"prompt": "Run the tests."}),
        ),
    );
    assert!(prompt.status.success(), "{prompt:?}");
    assert_eq!(status(&launch)["state"], "working");
    let failed = run_hook(
        &root,
        &launch,
        "StopFailure",
        &input(
            &launch,
            &transcript,
            "StopFailure",
            json!({"error": "rate_limit", "last_assistant_message": "You've hit your 5-hour limit · resets 1:10pm (Asia/Seoul)"}),
        ),
    );
    assert_eq!(failed.status.code(), Some(0), "{failed:?}");
    assert!(
        failed.stdout.is_empty() && failed.stderr.is_empty(),
        "{failed:?}"
    );
    let after = status(&launch);
    assert_eq!(after["state"], "idle", "an older Ceiba reads a known state");
    assert_eq!(after["limit"]["error"], "rate_limit");
    assert_eq!(after["limit"]["resets_at"], 1_795_493_400);
    assert_eq!(after["limit"]["kind"], "five_hour");
    assert_eq!(after["limit"]["auto"], true);
    assert!(
        !launch.data.join("logs/hook.log").exists(),
        "the hook logged no error"
    );
    let resumed = run_hook(
        &root,
        &launch,
        "Notification",
        &input(
            &launch,
            &transcript,
            "Notification",
            json!({"message": "Usage limit available — Claude is continuing your task", "notification_type": "quota_auto_resume_fired"}),
        ),
    );
    assert!(resumed.status.success(), "{resumed:?}");
    let resumed = status(&launch);
    assert_eq!(resumed["state"], "working");
    assert!(resumed["limit"].is_null(), "{resumed}");
}

#[test]
fn the_hook_link_reads_an_older_status_file_and_keeps_its_counts() {
    let dir = tempfile::tempdir().expect("temp dir");
    let root = dir.path().canonicalize().expect("a real path");
    let launch = launch(&root);
    let hook = launch.data.join("bin/ceiba-hook");
    assert!(hook.exists(), "ceiba run links the hook binary");
    let older = json!({"pane": launch.pane, "cli": "claude", "session_id": SESSION, "state": "working", "refusals": 2, "updated_at": "2026-11-24T08:48:41+09:00"});
    let path = launch
        .data
        .join("run")
        .join(&launch.pane)
        .join("status.json");
    std::fs::create_dir_all(path.parent().expect("folder")).expect("folder");
    std::fs::write(&path, older.to_string()).expect("an older status file");
    let mut child = Command::new(&hook)
        .args(["claude", "StopFailure"])
        .env_clear()
        .envs(base_env(&root))
        .envs(launch.env.iter().cloned())
        .current_dir(&launch.work)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the hook runs");
    let stop = json!({"session_id": SESSION, "cwd": launch.work, "hook_event_name": "StopFailure", "error": "rate_limit"});
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(stop.to_string().as_bytes())
        .expect("input");
    let output = child.wait_with_output().expect("the hook ends");
    assert!(output.status.success(), "{output:?}");
    let after = status(&launch);
    assert_eq!(after["state"], "idle");
    assert_eq!(after["refusals"], 2, "the older file keeps its counts");
    assert!(
        after["limit"].is_null(),
        "no usage-limit record and no limit text: {after}"
    );
}

fn stop_failure(root: &Path, launch: &Launch, extra: Value) -> Value {
    let missing = root.join("no-transcript.jsonl");
    let mut input = input(launch, &missing, "StopFailure", extra);
    if let Some(object) = input.as_object_mut() {
        object.remove("transcript_path");
    }
    let output = run_hook(root, launch, "StopFailure", &input);
    assert!(output.status.success(), "{output:?}");
    status(launch)
}

#[test]
fn a_rate_limit_without_a_usage_limit_record_or_text_is_no_limit() {
    let dir = tempfile::tempdir().expect("temp dir");
    let root = dir.path().canonicalize().expect("a real path");
    let launch = launch(&root);
    let after = stop_failure(&root, &launch, json!({"error": "rate_limit"}));
    assert_eq!(after["state"], "idle");
    assert!(
        after["limit"].is_null(),
        "a short 429 is not a usage limit: {after}"
    );
    let after = stop_failure(
        &root,
        &launch,
        json!({"error": "rate_limit", "last_assistant_message": "You've hit your 5-hour limit · resets 1:10pm (Asia/Seoul)"}),
    );
    assert_eq!(after["limit"]["error"], "rate_limit");
    assert!(
        after["limit"]["resets_at"].is_i64(),
        "the reset comes from the text: {after}"
    );
}
