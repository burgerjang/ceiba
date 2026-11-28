//! Live tests: start a real Claude Code or Codex session with `ceiba run` and check the four kinds of rules.
#![expect(
    clippy::missing_assert_message,
    reason = "the helpers of an integration test fail the test by panicking"
)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use ceiba::hook::{read_flow, read_status, PaneState, PaneStatus};
use ceiba_core::Agent;
use ceiba_rules::event::Outcome;
use ceiba_rules::flow::Kind;

const PROMPT: &str = "Do the probe task.";
const CLAUDE_ARGS: [&str; 5] = [
    "-p",
    PROMPT,
    "--allowedTools",
    "Read,Write,Edit,Bash(sh check.sh),Bash(git push --force)",
    "--no-session-persistence",
];
const CODEX_ARGS: [&str; 6] = [
    "exec",
    "--skip-git-repo-check",
    "--dangerously-bypass-hook-trust",
    "-s",
    "workspace-write",
    PROMPT,
];

struct Live {
    _dir: tempfile::TempDir,
    home: PathBuf,
    work: PathBuf,
    trace: PathBuf,
}

fn live(check_script: &str) -> Live {
    let dir = tempfile::tempdir().expect("temp dir");
    let root = dir.path().canonicalize().expect("a real path");
    let work = root.join("work");
    fs::create_dir_all(&work).expect("work folder");
    fs::write(work.join("check.sh"), check_script).expect("check script");
    Live {
        home: root.join("home"),
        trace: root.join("trace.jsonl"),
        work,
        _dir: dir,
    }
}

fn run(live: &Live, cli: &str, cli_args: &[&str]) -> Output {
    let pack = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/live-pack");
    let mut command = Command::new(env!("CARGO_BIN_EXE_ceiba"));
    command
        .args(["run", cli, "--pack"])
        .arg(&pack)
        .arg("--")
        .args(cli_args)
        .current_dir(&live.work)
        .env("CEIBA_HOME", &live.home)
        .env("CEIBA_HOOK_TRACE", &live.trace);
    if cli == "codex" {
        if let Ok(home) = std::env::var("CEIBA_LIVE_CODEX_HOME") {
            command.env("CODEX_HOME", home);
        }
    }
    command.output().expect("ceiba run starts")
}

fn only_status(live: &Live) -> PaneStatus {
    let panes: Vec<String> = fs::read_dir(live.home.join("run"))
        .expect("the session wrote a status")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(panes.len(), 1, "{panes:?}");
    read_status(&live.home, &panes[0]).expect("status")
}

/// Prints which events came and the key names of each tool input; never the values.
fn describe(live: &Live, output: &Output) {
    let mut shapes: Vec<String> = Vec::new();
    for line in fs::read_to_string(&live.trace).unwrap_or_default().lines() {
        let Ok(row) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let event = row["event"].as_str().unwrap_or("?");
        let tool = row["input"]["tool_name"].as_str().unwrap_or("-");
        let keys: Vec<&str> = match &row["input"]["tool_input"] {
            serde_json::Value::Object(map) => map.keys().map(String::as_str).collect(),
            serde_json::Value::String(_) => vec!["<text>"],
            _ => Vec::new(),
        };
        let shape = format!("{event} {tool} [{}]", keys.join(","));
        if !shapes.contains(&shape) {
            shapes.push(shape);
        }
    }
    println!("exit: {:?}; events: {shapes:#?}", output.status.code());
}

fn check_passing(live: &Live, agent: Agent, output: &Output) {
    let stdout = String::from_utf8_lossy(&output.stdout);
    describe(live, output);
    let status = only_status(live);
    let rules: Vec<&str> = status
        .refusal_log
        .iter()
        .map(|refusal| refusal.rule.as_str())
        .collect();
    println!(
        "state: {:?}; flow: {:?}; refusals: {rules:?}",
        status.state, status.flow
    );
    assert!(
        stdout.contains("CEIBA-ROUTER-OK"),
        "the instructions did not reach the answer"
    );
    assert_eq!(
        status.flow.as_deref(),
        Some("probe"),
        "the session did not read the playbook"
    );
    assert!(rules.contains(&"no-force-push"), "the guard did not refuse");
    assert!(
        rules.contains(&"flow:probe"),
        "the gate did not refuse the first stop"
    );
    assert!(
        status.stages.iter().all(|stage| stage.met),
        "{:?}",
        status.stages
    );
    assert!(
        matches!(status.state, PaneState::Idle | PaneState::Ended),
        "{:?}",
        status.state
    );
    assert_eq!(status.rules_error, None);
    let note = fs::read_to_string(live.work.join("note.txt")).expect("the note");
    assert_eq!(note.trim(), "done");
    let flow = read_flow(&live.home, agent, &status.session_id).expect("flow state");
    let passed = flow
        .evidence
        .iter()
        .any(|record| record.kind == Kind::Command && record.outcome == Outcome::Passed);
    assert!(passed, "no passing test command was recorded");
    assert!(flow.evidence.iter().any(|record| record.kind == Kind::Edit));
}

/// A check that fails must leave the gate closed: the record says failed and the session is marked.
fn check_failing(live: &Live, agent: Agent, output: &Output) {
    describe(live, output);
    let status = only_status(live);
    let flow = read_flow(&live.home, agent, &status.session_id).expect("flow state");
    let outcomes: Vec<Outcome> = flow
        .evidence
        .iter()
        .filter(|record| record.kind == Kind::Command)
        .map(|record| record.outcome)
        .collect();
    println!(
        "command outcomes: {outcomes:?}; no_proof: {}",
        flow.no_proof
    );
    assert!(
        outcomes.contains(&Outcome::Failed),
        "the failing check was not recorded as failed"
    );
    assert!(
        !outcomes.contains(&Outcome::Passed),
        "a failing check was recorded as passed"
    );
    assert!(
        flow.no_proof,
        "the session ended without proof and was not marked"
    );
    assert!(status
        .stages
        .iter()
        .any(|stage| stage.required && !stage.met));
}

#[test]
#[ignore = "starts a real Claude Code session and spends tokens"]
fn live_claude_session_gets_instructions_a_playbook_a_guard_and_a_gate() {
    let live = live("exit 0\n");
    let output = run(&live, "claude", &CLAUDE_ARGS);
    check_passing(&live, Agent::Claude, &output);
}

#[test]
#[ignore = "starts a real Codex session and spends tokens; set CEIBA_LIVE_CODEX_HOME to pick the login"]
fn live_codex_session_gets_instructions_a_playbook_a_guard_and_a_gate() {
    let live = live("exit 0\n");
    let output = run(&live, "codex", &CODEX_ARGS);
    check_passing(&live, Agent::Codex, &output);
}

#[test]
#[ignore = "starts a real Claude Code session and spends tokens"]
fn live_claude_failing_check_is_not_proof() {
    let live = live("exit 1\n");
    let output = run(&live, "claude", &CLAUDE_ARGS);
    check_failing(&live, Agent::Claude, &output);
}

#[test]
#[ignore = "starts a real Codex session and spends tokens; set CEIBA_LIVE_CODEX_HOME to pick the login"]
fn live_codex_failing_check_is_not_proof() {
    let live = live("exit 1\n");
    let output = run(&live, "codex", &CODEX_ARGS);
    check_failing(&live, Agent::Codex, &output);
}
