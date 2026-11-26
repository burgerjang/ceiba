//! The hook link when something goes wrong: an unknown event passes quietly, `PreToolUse` fails closed, other events pass and mark the pane.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

const SESSION: &str = "0e5a3f0c-7d59-4b1e-9d53-3f6e2a1c9b10";

struct Pane {
    root: PathBuf,
    env: Vec<(String, String)>,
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

/// One pane prepared the way `ceiba run <cli>` prepares it.
fn pane(root: &Path, cli: &str) -> Pane {
    pane_with(root, cli, &[])
}

/// One pane whose rules come from `packs` alone when it names any.
fn pane_with(root: &Path, cli: &str, packs: &[&Path]) -> Pane {
    let work = root.join("work");
    std::fs::create_dir_all(&work).expect("work");
    std::fs::create_dir_all(root.join("home")).expect("home");
    let mut args = vec!["run".to_string(), cli.to_string()];
    for pack in packs {
        args.push("--pack".to_string());
        args.push(pack.to_string_lossy().into_owned());
    }
    args.push("--print-command".to_string());
    let output = Command::new(env!("CARGO_BIN_EXE_ceiba"))
        .args(&args)
        .env_clear()
        .envs(base_env(root))
        .current_dir(&work)
        .output()
        .expect("ceiba runs");
    assert!(output.status.success(), "{output:?}");
    let line = String::from_utf8_lossy(&output.stdout).into_owned();
    let env: Vec<(String, String)> = line
        .split_whitespace()
        .take_while(|word| word.starts_with("CEIBA_"))
        .filter_map(|word| word.split_once('='))
        .map(|(name, value)| (name.to_string(), value.trim_matches('\'').to_string()))
        .collect();
    let pane = env
        .iter()
        .find(|(name, _)| name == "CEIBA_PANE")
        .map(|(_, value)| value.clone())
        .expect("a pane");
    Pane {
        root: root.to_path_buf(),
        env,
        data: root.join("data"),
        pane,
        work,
    }
}

impl Pane {
    fn rules(&self) -> PathBuf {
        PathBuf::from(
            self.env
                .iter()
                .find(|(name, _)| name == "CEIBA_RULES")
                .map(|(_, value)| value.clone())
                .expect("rules"),
        )
    }

    fn hook(&self, cli: &str, event: &str, input: &[u8], rules: Option<&Path>) -> Output {
        let mut command = Command::new(self.data.join("bin/ceiba-hook"));
        command
            .args([cli, event])
            .env_clear()
            .envs(base_env(&self.root))
            .envs(self.env.iter().cloned())
            .current_dir(&self.work)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(rules) = rules {
            command.env("CEIBA_RULES", rules);
        }
        let mut child = command.spawn().expect("the hook runs");
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(input)
            .expect("input");
        let started = Instant::now();
        loop {
            if child.try_wait().expect("wait").is_some() {
                return child.wait_with_output().expect("output");
            }
            if started.elapsed() > Duration::from_secs(20) {
                let _ = child.kill();
                panic!("the hook did not end within 20 s");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn event(&self, event: &str, extra: Value) -> Vec<u8> {
        let mut value = json!({"session_id": SESSION, "cwd": self.work, "hook_event_name": event});
        if let (Some(object), Some(extra)) = (value.as_object_mut(), extra.as_object()) {
            object.extend(extra.clone());
        }
        value.to_string().into_bytes()
    }

    fn bash(&self, command: &str) -> Vec<u8> {
        self.event(
            "PreToolUse",
            json!({"tool_name": "Bash", "tool_input": {"command": command}}),
        )
    }

    fn status(&self) -> Value {
        let path = self.data.join("run").join(&self.pane).join("status.json");
        serde_json::from_slice(&std::fs::read(path).expect("status.json")).expect("JSON")
    }

    fn log_lines(&self) -> Vec<String> {
        std::fs::read_to_string(self.data.join("logs/hook.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn flow_file(&self, cli: &str) -> PathBuf {
        self.data
            .join("sessions")
            .join(cli)
            .join(SESSION)
            .join("flow.json")
    }
}

fn blocked(output: &Output) -> String {
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let reason = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        reason.starts_with("Ceiba could not check this call: ")
            && reason
                .trim_end()
                .ends_with("Fix the rules or restart the pane."),
        "{reason}"
    );
    assert_eq!(reason.trim_end().lines().count(), 1, "{reason}");
    reason
}

fn temp() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("temp dir");
    let root = dir.path().canonicalize().expect("a real path");
    (dir, root)
}

#[test]
fn an_unknown_event_passes_and_leaves_the_pane_unmarked_with_one_log_line() {
    let (_dir, root) = temp();
    let pane = pane(&root, "claude");
    let start = pane.hook(
        "claude",
        "SessionStart",
        &pane.event("SessionStart", json!({"source": "startup"})),
        None,
    );
    assert!(start.status.success(), "{start:?}");
    let output = pane.hook(
        "claude",
        "PostCompact",
        &pane.event("PostCompact", json!({})),
        None,
    );
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(
        output.stdout.is_empty() && output.stderr.is_empty(),
        "{output:?}"
    );
    assert!(pane.status()["rules_error"].is_null(), "{}", pane.status());
    let lines = pane.log_lines();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("PostCompact"), "{lines:?}");
}

#[test]
fn pre_tool_use_is_blocked_when_the_hook_cannot_check_the_call() {
    let (_dir, root) = temp();
    let pane = pane(&root, "claude");
    let missing = root.join("no-such-snapshot");
    let output = pane.hook("claude", "PreToolUse", &pane.bash("ls"), Some(&missing));
    blocked(&output);
    assert!(
        pane.status()["rules_error"].is_string(),
        "{}",
        pane.status()
    );
    let rules = pane.rules();
    let guards = rules.join("guards.json");
    let good = std::fs::read(&guards).expect("guards.json");
    std::fs::write(&guards, b"{ not json").expect("corrupt");
    blocked(&pane.hook("claude", "PreToolUse", &pane.bash("ls"), None));
    std::fs::write(&guards, good).expect("restore");
    let reason = blocked(&pane.hook("claude", "PreToolUse", b"{ this is not json", None));
    assert!(reason.contains("JSON"), "{reason}");
    let allowed = pane.hook("claude", "PreToolUse", &pane.bash("ls"), None);
    assert_eq!(allowed.status.code(), Some(0), "{allowed:?}");
    assert!(
        pane.status()["rules_error"].is_null(),
        "a good call clears the mark: {}",
        pane.status()
    );
    let refused = pane.hook("claude", "PreToolUse", &pane.bash("git push --force"), None);
    assert_eq!(refused.status.code(), Some(2), "a guard decides as before");
    assert!(String::from_utf8_lossy(&refused.stderr).starts_with("Ceiba guard `no-force-push`"));
}

#[test]
fn a_codex_pre_tool_use_is_blocked_the_way_a_guard_blocks_it() {
    let (_dir, root) = temp();
    let pane = pane(&root, "codex");
    let missing = root.join("no-such-snapshot");
    let output = pane.hook("codex", "PreToolUse", &pane.bash("ls"), Some(&missing));
    blocked(&output);
    let guard = pane.hook("codex", "PreToolUse", &pane.bash("git push --force"), None);
    assert_eq!(
        (guard.status.code(), guard.stdout.is_empty()),
        (output.status.code(), output.stdout.is_empty()),
        "the same answer form as a guard denial"
    );
}

#[test]
fn other_events_pass_mark_the_pane_and_the_next_good_event_clears_the_mark() {
    let (_dir, root) = temp();
    let pane = pane(&root, "claude");
    let rules = pane.rules();
    let flows = rules.join("flows.json");
    let good = std::fs::read(&flows).expect("flows.json");
    std::fs::write(&flows, b"{ not json").expect("corrupt");
    let post = pane.event(
        "PostToolUse",
        json!({"tool_name": "Bash", "tool_input": {"command": "cargo test"}}),
    );
    let output = pane.hook("claude", "PostToolUse", &post, None);
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let marked = pane.status();
    assert!(marked["rules_error"].is_string(), "{marked}");
    for event in ["Stop", "SessionStart", "UserPromptSubmit"] {
        let passed = pane.hook(
            "claude",
            event,
            &pane.event(event, json!({"source": "startup"})),
            None,
        );
        assert_eq!(passed.status.code(), Some(0), "{event}: {passed:?}");
    }
    std::fs::write(&flows, good).expect("restore");
    let output = pane.hook("claude", "PostToolUse", &post, None);
    assert!(output.status.success(), "{output:?}");
    assert!(pane.status()["rules_error"].is_null(), "{}", pane.status());
}

#[test]
fn a_flow_lock_held_past_the_wait_blocks_pre_tool_use() {
    let (_dir, root) = temp();
    let pane = pane(&root, "claude");
    let lock = pane.flow_file("claude").with_file_name("flow.lock");
    let held = ceiba_core::private::lock_exclusive(&lock).expect("the test holds the lock");
    let started = Instant::now();
    let output = pane.hook("claude", "PreToolUse", &pane.bash("ls"), None);
    let reason = blocked(&output);
    assert!(reason.contains("lock"), "{reason}");
    assert!(
        started.elapsed() < Duration::from_secs(15),
        "{:?}",
        started.elapsed()
    );
    drop(held);
}

fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("mode");
}

#[test]
fn an_exec_guard_that_fails_blocks_the_call_and_marks_the_pane() {
    let (_dir, root) = temp();
    let pack = root.join("judge-pack");
    std::fs::create_dir_all(pack.join("guards")).expect("pack");
    std::fs::write(
        pack.join("pack.toml"),
        "name = \"judge\"\nversion = \"1\"\n",
    )
    .expect("pack.toml");
    std::fs::write(
        pack.join("guards/judge.toml"),
        "[[guard]]\nname = \"judge\"\ntool = \"shell\"\nprogram = \"deploy\"\nexec = [\"/bin/sh\", \"-c\", \"echo judge crashed >&2; exit 1\"]\nreason = \"fallback\"\n",
    )
    .expect("guard");
    let pane = pane_with(&root, "claude", &[&pack]);
    let reason = blocked(&pane.hook("claude", "PreToolUse", &pane.bash("deploy now"), None));
    assert!(reason.contains("judge"), "{reason}");
    assert!(
        pane.status()["rules_error"].is_string(),
        "{}",
        pane.status()
    );
    let other = pane.hook("claude", "PreToolUse", &pane.bash("ls"), None);
    assert_eq!(
        other.status.code(),
        Some(0),
        "a call that no judge looks at passes: {other:?}"
    );
}

#[test]
fn a_status_file_that_cannot_be_written_does_not_block_an_allowed_call() {
    let (_dir, root) = temp();
    let pane = pane(&root, "claude");
    let start = pane.hook(
        "claude",
        "SessionStart",
        &pane.event("SessionStart", json!({"source": "startup"})),
        None,
    );
    assert!(start.status.success(), "{start:?}");
    let run = pane.data.join("run").join(&pane.pane);
    set_mode(&run, 0o500);
    let allowed = pane.hook("claude", "PreToolUse", &pane.bash("rm build.log"), None);
    let refused = pane.hook("claude", "PreToolUse", &pane.bash("git push --force"), None);
    set_mode(&run, 0o700);
    assert_eq!(allowed.status.code(), Some(0), "{allowed:?}");
    assert_eq!(
        refused.status.code(),
        Some(2),
        "a guard still refuses: {refused:?}"
    );
    assert!(
        String::from_utf8_lossy(&refused.stderr).starts_with("Ceiba guard `no-force-push`"),
        "{refused:?}"
    );
}

#[test]
fn a_broken_guard_file_stays_marked_until_a_call_reads_it_again() {
    let (_dir, root) = temp();
    let pane = pane(&root, "claude");
    let guards = pane.rules().join("guards.json");
    let good = std::fs::read(&guards).expect("guards.json");
    std::fs::write(&guards, b"{ not json").expect("corrupt");
    blocked(&pane.hook("claude", "PreToolUse", &pane.bash("ls"), None));
    for event in ["Stop", "UserPromptSubmit"] {
        let passed = pane.hook("claude", event, &pane.event(event, json!({})), None);
        assert_eq!(passed.status.code(), Some(0), "{event}: {passed:?}");
        assert!(
            pane.status()["rules_error"].is_string(),
            "{event} did not read the guards, so the mark stays: {}",
            pane.status()
        );
    }
    std::fs::write(&guards, good).expect("restore");
    let fixed = pane.hook("claude", "PreToolUse", &pane.bash("ls"), None);
    assert_eq!(fixed.status.code(), Some(0), "{fixed:?}");
    assert!(pane.status()["rules_error"].is_null(), "{}", pane.status());
}

#[test]
fn a_relative_rules_path_is_refused_instead_of_read_from_the_project() {
    let (_dir, root) = temp();
    let pane = pane(&root, "claude");
    let planted = pane.work.join("planted");
    std::fs::create_dir_all(&planted).expect("planted");
    for file in ["flows.json", "router.txt"] {
        std::fs::copy(pane.rules().join(file), planted.join(file)).expect("copy");
    }
    std::fs::write(planted.join("guards.json"), br#"{"guards":[]}"#).expect("no guards");
    let output = pane.hook(
        "claude",
        "PreToolUse",
        &pane.bash("git push --force"),
        Some(Path::new("planted")),
    );
    let reason = blocked(&output);
    assert!(reason.contains("CEIBA_RULES"), "{reason}");
    blocked(&pane.hook(
        "claude",
        "PreToolUse",
        &pane.bash("ls"),
        Some(Path::new("")),
    ));
}

#[test]
fn a_flow_file_that_does_not_parse_is_kept_aside_blocks_one_call_and_holds_the_gate() {
    let (_dir, root) = temp();
    let pane = pane(&root, "claude");
    let flow = pane.flow_file("claude");
    std::fs::create_dir_all(flow.parent().expect("folder")).expect("folder");
    std::fs::write(&flow, b"[1, 2").expect("corrupt flow");
    let reason = blocked(&pane.hook("claude", "PreToolUse", &pane.bash("ls"), None));
    assert!(reason.contains("flow.json.broken-"), "{reason}");
    let kept: Vec<String> = std::fs::read_dir(flow.parent().expect("folder"))
        .expect("folder")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("flow.json.broken-"))
        .collect();
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert_eq!(
        std::fs::read(flow.with_file_name(&kept[0])).expect("kept"),
        b"[1, 2"
    );
    let next = pane.hook("claude", "PreToolUse", &pane.bash("ls"), None);
    assert_eq!(next.status.code(), Some(0), "the next call works: {next:?}");
    let mark = pane.status()["rules_error"]
        .as_str()
        .unwrap_or("")
        .to_string();
    assert!(mark.contains("changed outside Ceiba"), "{}", pane.status());
    let stop = pane.hook("claude", "Stop", &pane.event("Stop", json!({})), None);
    assert_eq!(
        stop.status.code(),
        Some(2),
        "a new state does not open the gate: {stop:?}"
    );
    assert!(
        String::from_utf8_lossy(&stop.stderr).contains("rules view"),
        "{stop:?}"
    );
}

#[test]
fn an_unknown_cli_name_blocks_a_tool_call_and_lets_other_events_go_on() {
    let (_dir, root) = temp();
    let pane = pane(&root, "claude");
    let reason = blocked(&pane.hook("gemini", "PreToolUse", &pane.bash("ls"), None));
    assert!(reason.contains("gemini"), "{reason}");
    let stop = pane.hook("gemini", "Stop", &pane.event("Stop", json!({})), None);
    assert_eq!(stop.status.code(), Some(0), "{stop:?}");
}
