//! An account's launch environment decides which login a CLI reads, checked against fake `claude` and `codex` CLIs.
#![expect(
    clippy::unwrap_used,
    reason = "the helpers of an integration test fail the test by panicking"
)]

use ceiba_agents::launch::{launch_env, signed_out};
use ceiba_core::accounts::Account;
use ceiba_core::Agent;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const RUN_LIMIT: Duration = Duration::from_secs(20);

/// A fake CLI that is signed in unless it is pointed at an empty home inside the fixture; an ambient key signs it in.
const FAKE_CLAUDE: &str = r#"#!/bin/sh
[ "$1 $2" = "auth status" ] || exit 64
if [ -n "${ANTHROPIC_API_KEY+x}${CLAUDE_CODE_OAUTH_TOKEN+x}" ]; then echo '{"loggedIn": true, "authMethod": "api_key"}'; exit 0; fi
case "${CLAUDE_CONFIG_DIR-}" in
  "$FIXTURE_ROOT"/*) [ -e "$CLAUDE_CONFIG_DIR/.fake-login" ] || { echo '{"loggedIn": false}'; exit 1; } ;;
esac
echo '{"loggedIn": true, "authMethod": "claude.ai"}'
"#;

const FAKE_CODEX: &str = r#"#!/bin/sh
[ "$1 $2" = "login status" ] || exit 64
if [ -n "${OPENAI_API_KEY+x}${CODEX_API_KEY+x}${CODEX_ACCESS_TOKEN+x}" ]; then echo "Logged in using an API key"; exit 0; fi
case "${CODEX_HOME-}" in
  "$FIXTURE_ROOT"/*) [ -e "$CODEX_HOME/.fake-login" ] || { echo "Not logged in" >&2; exit 1; } ;;
esac
echo "Logged in using ChatGPT"
"#;

fn whoami(agent: Agent) -> (&'static str, &'static [&'static str], &'static str) {
    match agent {
        Agent::Codex => (FAKE_CODEX, &["login", "status"], "not logged in"),
        Agent::Claude => (FAKE_CLAUDE, &["auth", "status"], "\"loggedin\": false"),
    }
}

fn fixture() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    let bin = root.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    for agent in [Agent::Claude, Agent::Codex] {
        let path = bin.join(agent.program());
        std::fs::write(&path, whoami(agent).0).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    root
}

/// Runs a command to completion, killing it if it outlives the limit.
fn run(mut command: Command) -> Option<String> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed() < RUN_LIMIT => {
                std::thread::sleep(Duration::from_millis(50));
            }
            _ => {
                let _ = child.kill();
                return None;
            }
        }
    }
    let out = child.wait_with_output().ok()?;
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    Some(text.to_lowercase())
}

/// The fake runs as `sh <script>`, because macOS checks a new executable slowly on its first exec.
fn account_command(root: &Path, agent: Agent, account: &Account) -> Command {
    let mut command = Command::new("/bin/sh");
    command
        .arg(root.join("bin").join(agent.program()))
        .args(whoami(agent).1)
        .env("FIXTURE_ROOT", root)
        .env("ANTHROPIC_API_KEY", "synthetic-ambient-key")
        .env("OPENAI_API_KEY", "synthetic-ambient-key");
    let env = launch_env(account);
    for (key, value) in env.set {
        command.env(key, value);
    }
    for key in env.unset {
        command.env_remove(key);
    }
    command
}

#[test]
fn inherited_codex_and_claude_select_the_native_default_without_moving_home() {
    let home = std::env::var_os("HOME").expect("test requires HOME");
    let env = launch_env(&Account::inherited(Agent::Codex));
    assert_eq!(
        env.set,
        vec![(
            "CODEX_HOME".to_string(),
            PathBuf::from(&home)
                .join(".codex")
                .to_string_lossy()
                .into_owned()
        )]
    );
    assert!(!env.unset.is_empty());
    assert!(!env.set.iter().any(|(key, _)| key == "HOME"));
    let claude = launch_env(&Account::inherited(Agent::Claude));
    assert!(claude.set.is_empty());
    for key in ["CLAUDE_CONFIG_DIR", "CLAUDE_SECURESTORAGE_CONFIG_DIR"] {
        assert!(claude.unset.iter().any(|name| name == key));
    }
}

#[test]
fn a_slot_environment_makes_each_cli_read_a_different_login() {
    let root = fixture();
    for agent in [Agent::Claude, Agent::Codex] {
        let marker = whoami(agent).2;
        let before = run(account_command(
            root.path(),
            agent,
            &Account::inherited(agent),
        ))
        .expect("the fake answers");
        assert!(
            !before.contains(marker),
            "{}: the machine's own login reads as signed out: {before}",
            agent.as_str()
        );

        let account = Account::isolated(root.path(), agent, "probe").unwrap();
        std::fs::create_dir_all(account.slot_path()).unwrap();
        let after = run(account_command(root.path(), agent, &account)).expect("the fake answers");
        assert!(
            after.contains(marker),
            "{}: an empty slot still reached a login, so the slot does not decide the account: {after}",
            agent.as_str()
        );

        std::fs::write(account.slot_path().join(".fake-login"), "").unwrap();
        let signed_in =
            run(account_command(root.path(), agent, &account)).expect("the fake answers");
        assert!(
            !signed_in.contains(marker),
            "{}: {signed_in}",
            agent.as_str()
        );
    }
}

/// Runs only as the child of the test below, with the fake CLIs first on PATH and HOME in the fixture.
#[test]
fn an_empty_home_fixture_child() {
    let Some(root) = std::env::var_os("CEIBA_ISOLATION_FIXTURE") else {
        return;
    };
    let root = PathBuf::from(root);
    for agent in [Agent::Claude, Agent::Codex] {
        assert_eq!(
            signed_out(&Account::inherited(agent), &root),
            Some(false),
            "{}: the machine's own login reads as unavailable",
            agent.as_str()
        );
        let empty = Account::isolated(&root, agent, "nothing").unwrap();
        std::fs::create_dir_all(empty.slot_path()).unwrap();
        assert_eq!(
            signed_out(&empty, &root),
            Some(true),
            "{}: an empty home is not reported as unavailable",
            agent.as_str()
        );
    }
}

/// The prompt turns an account off, so only an outright "no login" from the CLI may count as unavailable.
#[test]
fn an_empty_home_reads_as_unavailable_and_a_real_one_does_not() {
    let root = fixture();
    let home = root.path().join("home");
    std::fs::create_dir_all(home.join(".codex")).unwrap();
    std::fs::write(home.join(".codex/.fake-login"), "").unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap());
    child
        .args(["--exact", "an_empty_home_fixture_child", "--test-threads=1"])
        .env_clear()
        .env("HOME", &home)
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin", root.path().join("bin").display()),
        )
        .env("FIXTURE_ROOT", root.path())
        .env("CEIBA_ISOLATION_FIXTURE", root.path());
    let output = child.output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("1 passed"),
        "the fixture child did not run: {}",
        String::from_utf8_lossy(&output.stdout)
    );
}
