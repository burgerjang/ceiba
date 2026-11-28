//! Checks whether Claude Code and Codex have a newer release, without updating them.

use ceiba_core::session::Agent;
use serde::{Deserialize, Serialize};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

/// A cached result younger than this is used without running any command.
pub const FRESH_FOR: Duration = Duration::from_secs(600);
/// The whole time one check may take, the wait for the lock included.
pub const CHECK_BUDGET: Duration = Duration::from_secs(40);
const VERSION_BUDGET: Duration = Duration::from_secs(10);
const LATEST_BUDGET: Duration = Duration::from_secs(20);
const STOP_GRACE: Duration = Duration::from_secs(2);
const CAPTURE_LIMIT: u64 = 64 * 1024;
const VERSION_MAX: usize = 64;
const REASON_MAX: usize = 60;
const POLL_STEP: Duration = Duration::from_millis(25);
/// The CLIs a check covers, in the order a `Checker` reports them.
pub const COVERED: [Agent; 2] = [Agent::Claude, Agent::Codex];

/// The installed and the latest version of one CLI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliStatus {
    pub agent: Agent,
    pub installed: String,
    pub latest: String,
    pub update_available: bool,
    pub update_command: Vec<String>,
}

/// Why the check of one CLI did not finish, with the installed version when it was read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckError {
    pub agent: Agent,
    pub installed: Option<String>,
    pub reason: String,
}

/// The outcome of one check.
pub type Checked = Result<CliStatus, CheckError>;

/// The npm package that publishes the CLI's releases.
pub fn package(agent: Agent) -> &'static str {
    match agent {
        Agent::Claude => "@anthropic-ai/claude-code",
        Agent::Codex => "@openai/codex",
    }
}

/// The command that updates the CLI in place.
pub fn update_command(agent: Agent) -> Vec<String> {
    vec![agent.program().to_string(), "update".to_string()]
}

/// The status line for a result, or `None` when the CLI is current.
pub fn notice(checked: &Checked) -> Option<String> {
    match checked {
        Ok(status) if status.update_available => Some(format!(
            "{} {} → {} available: run `{}`",
            status.agent.program(),
            status.installed,
            status.latest,
            status.update_command.join(" ")
        )),
        Ok(_) => None,
        Err(error) => Some(format!(
            "{} update check failed ({})",
            error.agent.program(),
            error.reason
        )),
    }
}

/// Checks one CLI under `~/.ceiba/cli-update`, using the cached result while it is fresh.
pub fn check(agent: Agent) -> Checked {
    check_in(&root(), agent, &process_runner(), CHECK_BUDGET)
}

fn root() -> PathBuf {
    ceiba_core::private::data_root().join("cli-update")
}

/// Checks every covered CLI on one background thread.
pub struct Checker {
    result: Option<Receiver<Vec<Checked>>>,
}

impl Checker {
    /// Starts the thread; the first `poll` after it ends returns the results.
    pub fn start() -> io::Result<Self> {
        Self::start_in(root(), process_runner(), CHECK_BUDGET)
    }

    fn start_in(root: PathBuf, runner: Runner, budget: Duration) -> io::Result<Self> {
        let (tx, result) = mpsc::channel();
        thread::Builder::new()
            .name("cli-update".into())
            .spawn(move || {
                let all = COVERED
                    .iter()
                    .map(|agent| check_in(&root, *agent, &runner, budget))
                    .collect();
                let _ = tx.send(all);
            })?;
        Ok(Self {
            result: Some(result),
        })
    }

    /// The results once, when the thread has finished; `None` before and after that.
    pub fn poll(&mut self) -> Option<Vec<Checked>> {
        let all = match self.result.as_ref()?.try_recv() {
            Ok(all) => all,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => COVERED
                .iter()
                .map(|agent| {
                    Err(CheckError {
                        agent: *agent,
                        installed: None,
                        reason: "checker stopped".into(),
                    })
                })
                .collect(),
        };
        self.result = None;
        Some(all)
    }
}

/// How one child process ended.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Exit {
    Success,
    Failed(Option<i32>),
    TimedOut,
    NotRun(String),
}

/// The exit and the bounded output of one child process.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Ran {
    exit: Exit,
    output: String,
}

/// Runs `argv` for at most the given time, capturing output through the given file.
type Runner = Arc<dyn Fn(&[String], Duration, &Path) -> Ran + Send + Sync>;

fn process_runner() -> Runner {
    Arc::new(run_process)
}

/// Drops terminal escapes and control characters, folds whitespace, and bounds the length.
fn tidy(text: &str, max: usize) -> String {
    let mut plain = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.next_if_eq(&'[').is_some() {
                while chars
                    .next_if(|n| !('\u{40}'..='\u{7e}').contains(n))
                    .is_some()
                {}
                chars.next();
            }
        } else if c.is_control() {
            plain.push(' ');
        } else {
            plain.push(c);
        }
    }
    let folded = plain.split_whitespace().collect::<Vec<_>>().join(" ");
    if folded.chars().count() <= max {
        return folded;
    }
    let mut cut: String = folded.chars().take(max.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

fn version_token(line: &str) -> Option<String> {
    line.split(|c: char| c.is_whitespace() || c == '/')
        .map(|word| word.trim_matches(|c: char| !c.is_alphanumeric()))
        .find(|word| word.contains('.') && word.chars().any(|c| c.is_ascii_digit()))
        .map(str::to_string)
}

/// The version token of a `--version` line, or the bounded line itself.
fn version_label(line: &str) -> String {
    let line = tidy(line, VERSION_MAX);
    version_token(&line).unwrap_or(line)
}

/// True when `latest` is newer than `installed`; labels that are not dotted numbers compare by text.
fn is_newer(installed: &str, latest: &str) -> bool {
    let parts = |label: &str| {
        label
            .split(['.', '-', '+'])
            .take(3)
            .map(str::parse::<u64>)
            .collect::<Result<Vec<_>, _>>()
            .ok()
            .filter(|parts| parts.len() == 3)
    };
    match (parts(installed), parts(latest)) {
        (Some(have), Some(want)) => want > have,
        _ => installed != latest,
    }
}

fn read_capped(path: &Path) -> String {
    let mut bytes = Vec::new();
    if let Ok(file) = std::fs::File::open(path) {
        let _ = file.take(CAPTURE_LIMIT).read_to_end(&mut bytes);
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// True once the child has exited, without collecting it, so its group ID stays reserved.
fn has_exited(pid: libc::pid_t) -> bool {
    // SAFETY: a zeroed siginfo_t is a valid value for waitid to fill in.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let flags = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
    let id = libc::id_t::try_from(pid).expect("a child's process ID is positive");
    // SAFETY: `info` outlives the call and `id` names this process's own child.
    let peeked = unsafe { libc::waitid(libc::P_PID, id, &raw mut info, flags) };
    // SAFETY: waitid filled `info`, or left it zeroed when the child still runs.
    peeked == 0 && unsafe { info.si_pid() } == pid
}

/// Asks the child's process group to stop, then kills what is left after the grace period.
fn stop_group(child: &mut std::process::Child) {
    let group = libc::pid_t::try_from(child.id()).expect("a process ID fits pid_t");
    // SAFETY: killpg only signals the group this child leads.
    unsafe { libc::killpg(group, libc::SIGTERM) };
    let deadline = Instant::now() + STOP_GRACE;
    while Instant::now() < deadline && !has_exited(group) {
        thread::sleep(POLL_STEP);
    }
    // SAFETY: the uncollected child keeps this group ID from naming another group.
    unsafe { libc::killpg(group, libc::SIGKILL) };
    let _ = child.kill();
    let _ = child.wait();
}

/// Runs a command in a session of its own, with no stdin and stdout and stderr in `capture`.
fn run_process(argv: &[String], timeout: Duration, capture: &Path) -> Ran {
    let not_run = |why: String| Ran {
        exit: Exit::NotRun(why),
        output: String::new(),
    };
    let Some((program, args)) = argv.split_first() else {
        return not_run("empty command".into());
    };
    let out = match ceiba_core::private::open_private(capture, false) {
        Ok(file) => file,
        Err(e) => return not_run(format!("capture file: {e}")),
    };
    let err = match out.try_clone() {
        Ok(file) => file,
        Err(e) => return not_run(format!("capture file: {e}")),
    };
    let mut command = std::process::Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::from(out))
        .stderr(Stdio::from(err));
    if let Some(dir) = capture.parent() {
        command.current_dir(dir);
    }
    let new_session = || {
        // SAFETY: setsid is async-signal-safe and takes no arguments.
        if unsafe { libc::setsid() } == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    };
    // SAFETY: the hook runs between fork and exec and calls only async-signal-safe functions.
    unsafe {
        command.pre_exec(new_session);
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) => {
            let _ = std::fs::remove_file(capture);
            return not_run(match e.kind() {
                io::ErrorKind::NotFound => "not found on PATH".into(),
                _ => e.to_string(),
            });
        }
    };
    let deadline = Instant::now() + timeout;
    let exit = loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break Exit::Success,
            Ok(Some(status)) => break Exit::Failed(status.code()),
            Ok(None) if Instant::now() >= deadline => {
                stop_group(&mut child);
                break Exit::TimedOut;
            }
            Ok(None) => thread::sleep(POLL_STEP),
            Err(e) => {
                stop_group(&mut child);
                break Exit::NotRun(e.to_string());
            }
        }
    };
    let output = read_capped(capture);
    let _ = std::fs::remove_file(capture);
    Ran { exit, output }
}

fn cache_path(root: &Path, agent: Agent) -> PathBuf {
    root.join(format!("{}.json", agent.program()))
}

/// The cached result while it is younger than `FRESH_FOR`.
fn fresh_cache(root: &Path, agent: Agent) -> Option<Checked> {
    let path = cache_path(root, agent);
    let modified = std::fs::metadata(&path).and_then(|m| m.modified()).ok()?;
    let age = SystemTime::now().duration_since(modified).ok()?;
    if age >= FRESH_FOR {
        return None;
    }
    let checked: Checked = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    let agent_of = |c: &Checked| match c {
        Ok(status) => status.agent,
        Err(error) => error.agent,
    };
    (agent_of(&checked) == agent).then_some(checked)
}

fn write_cache(root: &Path, agent: Agent, checked: &Checked) {
    if let Ok(bytes) = serde_json::to_vec(checked) {
        let _ = ceiba_core::private::write_atomic(&cache_path(root, agent), &bytes);
    }
}

/// Takes the exclusive lock for `program`, polling until `deadline`.
fn lock_until(root: &Path, program: &str, deadline: Instant) -> Result<std::fs::File, String> {
    let path = root.join(format!("{program}.lock"));
    let file = ceiba_core::private::open_private(&path, true)
        .map_err(|e| tidy(&format!("update lock unavailable: {e}"), REASON_MAX))?;
    loop {
        // SAFETY: the descriptor stays open for as long as `file` lives.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(file);
        }
        let error = io::Error::last_os_error();
        match error.kind() {
            io::ErrorKind::Interrupted => {}
            io::ErrorKind::WouldBlock if Instant::now() < deadline => thread::sleep(POLL_STEP),
            io::ErrorKind::WouldBlock => return Err("update lock busy".into()),
            _ => return Err(tidy(&format!("update lock failed: {error}"), REASON_MAX)),
        }
    }
}

fn failure_reason(ran: &Ran, timeout: Duration) -> String {
    let detail = ran
        .output
        .lines()
        .rev()
        .map(|line| tidy(line, REASON_MAX))
        .find(|line| !line.is_empty());
    let head = match &ran.exit {
        Exit::Failed(Some(code)) => format!("exit {code}"),
        Exit::Failed(None) => "stopped by a signal".to_string(),
        Exit::TimedOut => format!("timed out after {}s", timeout.as_secs()),
        Exit::NotRun(why) => return tidy(why, REASON_MAX),
        Exit::Success => return String::new(),
    };
    match detail {
        Some(detail) if !matches!(ran.exit, Exit::TimedOut) => format!("{head}: {detail}"),
        _ => head,
    }
}

/// Runs `argv` and returns its output, or a reason that names the command.
fn run_for_output(
    runner: &Runner,
    argv: &[String],
    timeout: Duration,
    capture: &Path,
) -> Result<String, String> {
    let ran = runner(argv, timeout, capture);
    match ran.exit {
        Exit::Success => Ok(ran.output),
        _ => Err(format!(
            "{}: {}",
            argv.join(" "),
            failure_reason(&ran, timeout)
        )),
    }
}

fn installed_version(
    runner: &Runner,
    agent: Agent,
    left: Duration,
    capture: &Path,
) -> Result<String, String> {
    let argv = [agent.program().to_string(), "--version".to_string()];
    let output = run_for_output(runner, &argv, left.min(VERSION_BUDGET), capture)?;
    output
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(version_label)
        .ok_or_else(|| format!("{}: no output", argv.join(" ")))
}

fn latest_version(
    runner: &Runner,
    agent: Agent,
    left: Duration,
    capture: &Path,
) -> Result<String, String> {
    let argv = ["npm", "view", package(agent), "version"].map(str::to_string);
    let output = run_for_output(runner, &argv, left.min(LATEST_BUDGET), capture)?;
    output
        .lines()
        .rev()
        .find_map(|line| version_token(&tidy(line, VERSION_MAX)))
        .ok_or_else(|| format!("{}: no version in the output", argv.join(" ")))
}

/// Runs one check under the shared lock, or returns the result another instance cached meanwhile.
fn check_in(root: &Path, agent: Agent, runner: &Runner, budget: Duration) -> Checked {
    let deadline = Instant::now() + budget;
    let left = || deadline.saturating_duration_since(Instant::now());
    let fail = |installed: Option<String>, reason: String| CheckError {
        agent,
        installed,
        reason,
    };
    let lock = lock_until(root, agent.program(), deadline).map_err(|why| fail(None, why))?;
    if let Some(cached) = fresh_cache(root, agent) {
        return cached;
    }
    let capture = root.join(format!("{}.out", agent.program()));
    let checked = installed_version(runner, agent, left(), &capture)
        .map_err(|why| fail(None, why))
        .and_then(
            |installed| match latest_version(runner, agent, left(), &capture) {
                Ok(latest) => Ok(CliStatus {
                    agent,
                    update_available: is_newer(&installed, &latest),
                    installed,
                    latest,
                    update_command: update_command(agent),
                }),
                Err(why) => Err(fail(Some(installed), why)),
            },
        );
    write_cache(root, agent, &checked);
    drop(lock);
    checked
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    struct Fake {
        dir: tempfile::TempDir,
        bin: PathBuf,
        calls: PathBuf,
    }

    impl Fake {
        fn new() -> Fake {
            let dir = tempfile::tempdir().unwrap();
            let bin = dir.path().join("bin");
            std::fs::create_dir_all(&bin).unwrap();
            let calls = dir.path().join("calls.log");
            Fake { dir, bin, calls }
        }

        fn root(&self) -> PathBuf {
            self.dir.path().join("cli-update")
        }

        fn script(&self, name: &str, body: &str) {
            let text = format!("echo \"{name} $*\" >> '{}'\n{body}\n", self.calls.display());
            std::fs::write(self.bin.join(name), text).unwrap();
        }

        fn cli(&self, agent: Agent, version_line: &str) {
            self.script(agent.program(), &format!("echo '{version_line}'"));
        }

        fn npm(&self, body: &str) {
            self.script("npm", body);
        }

        fn npm_latest(&self, claude: &str, codex: &str) {
            self.npm(&format!(
                "case \"$2\" in\n'{}') echo '{claude}';;\n'{}') echo '{codex}';;\n*) exit 1;;\nesac",
                package(Agent::Claude),
                package(Agent::Codex)
            ));
        }

        fn runner(&self) -> Runner {
            let bin = self.bin.clone();
            Arc::new(move |argv: &[String], timeout: Duration, capture: &Path| {
                let script = bin.join(&argv[0]);
                let mut shell = if script.is_file() {
                    vec!["/bin/sh".to_string()]
                } else {
                    Vec::new()
                };
                shell.push(script.to_string_lossy().into_owned());
                shell.extend(argv[1..].iter().cloned());
                run_process(&shell, timeout, capture)
            })
        }

        fn check(&self, agent: Agent) -> Checked {
            check_in(&self.root(), agent, &self.runner(), Duration::from_secs(10))
        }

        fn calls(&self) -> Vec<String> {
            std::fs::read_to_string(&self.calls)
                .unwrap_or_default()
                .lines()
                .map(str::to_string)
                .collect()
        }
    }

    fn age_cache(root: &Path, agent: Agent, age: Duration) {
        std::fs::File::options()
            .write(true)
            .open(cache_path(root, agent))
            .unwrap()
            .set_modified(SystemTime::now() - age)
            .unwrap();
    }

    fn hold_lock(root: &Path, agent: Agent) -> std::fs::File {
        let lock = ceiba_core::private::open_private(
            &root.join(format!("{}.lock", agent.program())),
            true,
        )
        .unwrap();
        // SAFETY: `lock` owns the descriptor for the whole call.
        assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) }, 0);
        lock
    }

    #[test]
    fn a_newer_release_reports_an_update_and_the_command_for_it() {
        let fake = Fake::new();
        fake.cli(Agent::Codex, "codex-cli 0.1.0");
        fake.npm_latest("2.1.303", "0.2.0");
        let status = fake.check(Agent::Codex).unwrap();
        assert_eq!(status.installed, "0.1.0");
        assert_eq!(status.latest, "0.2.0");
        assert!(status.update_available);
        assert_eq!(status.update_command, ["codex", "update"]);
        assert_eq!(
            notice(&Ok(status)).unwrap(),
            "codex 0.1.0 → 0.2.0 available: run `codex update`"
        );
    }

    #[test]
    fn the_same_version_is_current_and_leaves_no_notice() {
        let fake = Fake::new();
        fake.cli(Agent::Claude, "2.1.303 (Claude Code)");
        fake.npm_latest("2.1.303", "0.2.0");
        let checked = fake.check(Agent::Claude);
        let status = checked.clone().unwrap();
        assert!(!status.update_available);
        assert_eq!(notice(&checked), None);
    }

    #[test]
    fn an_installed_build_ahead_of_the_registry_is_not_an_update() {
        let fake = Fake::new();
        fake.cli(Agent::Claude, "2.10.0 (Claude Code)");
        fake.npm_latest("2.9.9", "0.2.0");
        assert!(!fake.check(Agent::Claude).unwrap().update_available);
    }

    #[test]
    fn the_exact_commands_run_in_order() {
        let fake = Fake::new();
        fake.cli(Agent::Claude, "2.1.0 (Claude Code)");
        fake.npm_latest("2.1.1", "0.2.0");
        fake.check(Agent::Claude).unwrap();
        assert_eq!(
            fake.calls(),
            [
                "claude --version",
                "npm view @anthropic-ai/claude-code version"
            ]
        );
    }

    #[test]
    fn npm_warnings_around_the_version_are_ignored() {
        let fake = Fake::new();
        fake.cli(Agent::Codex, "codex-cli 0.1.0");
        fake.npm("echo 'npm warn config ignoring' >&2\necho 0.3.0\necho 'npm notice done' >&2");
        assert_eq!(fake.check(Agent::Codex).unwrap().latest, "0.3.0");
    }

    #[test]
    fn a_missing_cli_names_the_failure_and_runs_nothing_else() {
        let fake = Fake::new();
        fake.npm_latest("2.1.0", "0.2.0");
        let error = fake.check(Agent::Codex).unwrap_err();
        assert_eq!(error.installed, None);
        assert!(
            error
                .reason
                .starts_with("codex --version: not found on PATH"),
            "{}",
            error.reason
        );
        assert!(fake.calls().is_empty());
        assert!(notice(&Err(error))
            .unwrap()
            .starts_with("codex update check failed (codex --version"));
    }

    #[test]
    fn a_failed_registry_lookup_keeps_the_installed_version_and_a_clean_reason() {
        let fake = Fake::new();
        fake.cli(Agent::Codex, "codex-cli 0.1.0");
        fake.npm(
            "echo first\nprintf '\\033[31mnpm error registry unreachable\\033[0m\\n' >&2\nexit 2",
        );
        let error = fake.check(Agent::Codex).unwrap_err();
        assert_eq!(error.installed.as_deref(), Some("0.1.0"));
        assert!(
            error
                .reason
                .starts_with("npm view @openai/codex version: exit 2: npm error registry"),
            "{}",
            error.reason
        );
        assert!(
            error.reason.chars().all(|c| !c.is_control()),
            "{}",
            error.reason
        );
    }

    #[test]
    fn a_registry_lookup_that_hangs_times_out_within_the_budget() {
        let fake = Fake::new();
        fake.cli(Agent::Codex, "codex-cli 0.1.0");
        fake.npm("sleep 30");
        let started = Instant::now();
        let error = check_in(
            &fake.root(),
            Agent::Codex,
            &fake.runner(),
            Duration::from_secs(1),
        )
        .unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(6));
        assert!(error.reason.contains("timed out"), "{}", error.reason);
    }

    #[test]
    fn a_fresh_cache_skips_every_command() {
        let fake = Fake::new();
        fake.cli(Agent::Codex, "codex-cli 0.1.0");
        fake.npm_latest("2.1.0", "0.2.0");
        let first = fake.check(Agent::Codex);
        age_cache(&fake.root(), Agent::Codex, Duration::from_secs(60));
        fake.cli(Agent::Codex, "codex-cli 0.2.0");
        assert_eq!(fake.check(Agent::Codex), first);
        assert_eq!(fake.calls().len(), 2);
    }

    #[test]
    fn an_old_cache_runs_the_check_again_and_refreshes_it() {
        let fake = Fake::new();
        fake.cli(Agent::Codex, "codex-cli 0.1.0");
        fake.npm_latest("2.1.0", "0.2.0");
        fake.check(Agent::Codex).unwrap();
        age_cache(&fake.root(), Agent::Codex, Duration::from_secs(11 * 60));
        fake.cli(Agent::Codex, "codex-cli 0.2.0");
        let again = fake.check(Agent::Codex).unwrap();
        assert_eq!(again.installed, "0.2.0");
        assert!(!again.update_available);
        assert_eq!(fake.calls().len(), 4);
    }

    #[test]
    fn a_failed_check_is_cached_for_the_same_ten_minutes() {
        let fake = Fake::new();
        let first = fake.check(Agent::Claude);
        assert!(first.is_err());
        fake.cli(Agent::Claude, "2.1.0 (Claude Code)");
        assert_eq!(fake.check(Agent::Claude), first);
    }

    #[test]
    fn the_cache_of_one_cli_never_answers_for_the_other() {
        let fake = Fake::new();
        fake.cli(Agent::Codex, "codex-cli 0.1.0");
        fake.cli(Agent::Claude, "2.1.0 (Claude Code)");
        fake.npm_latest("2.1.0", "0.2.0");
        fake.check(Agent::Codex).unwrap();
        std::fs::copy(
            cache_path(&fake.root(), Agent::Codex),
            cache_path(&fake.root(), Agent::Claude),
        )
        .unwrap();
        assert_eq!(fake.check(Agent::Claude).unwrap().agent, Agent::Claude);
    }

    #[test]
    fn a_root_that_cannot_be_written_fails_the_check_without_running_it() {
        let fake = Fake::new();
        fake.cli(Agent::Codex, "codex-cli 0.1.0");
        std::fs::write(fake.root(), "a file, not a directory").unwrap();
        let error = fake.check(Agent::Codex).unwrap_err();
        assert!(error.reason.contains("lock"), "{}", error.reason);
        assert!(fake.calls().is_empty());
    }

    #[test]
    fn a_check_waiting_for_the_lock_uses_the_result_the_other_instance_cached() {
        let fake = Fake::new();
        fake.cli(Agent::Codex, "codex-cli 0.1.0");
        fake.npm_latest("2.1.0", "0.2.0");
        let root = fake.root();
        let lock = hold_lock(&root, Agent::Codex);
        let (job_root, runner) = (root.clone(), fake.runner());
        let job = thread::spawn(move || {
            check_in(&job_root, Agent::Codex, &runner, Duration::from_secs(5))
        });
        thread::sleep(Duration::from_millis(150));
        assert!(!job.is_finished(), "must wait for the other instance");
        let other: Checked = Err(CheckError {
            agent: Agent::Codex,
            installed: None,
            reason: "written by the other instance".into(),
        });
        write_cache(&root, Agent::Codex, &other);
        drop(lock);
        assert_eq!(job.join().unwrap(), other);
        assert!(fake.calls().is_empty());
    }

    #[test]
    fn a_lock_that_stays_busy_fails_within_the_budget_and_caches_nothing() {
        let fake = Fake::new();
        fake.cli(Agent::Codex, "codex-cli 0.1.0");
        let root = fake.root();
        let _lock = hold_lock(&root, Agent::Codex);
        let started = Instant::now();
        let error = check_in(
            &root,
            Agent::Codex,
            &fake.runner(),
            Duration::from_millis(200),
        )
        .unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(3));
        assert_eq!(error.reason, "update lock busy");
        assert!(fake.calls().is_empty());
        assert!(!cache_path(&root, Agent::Codex).exists());
    }

    #[test]
    fn the_check_writes_owner_only_files() {
        let fake = Fake::new();
        fake.cli(Agent::Claude, "2.1.0 (Claude Code)");
        fake.npm_latest("2.1.0", "0.2.0");
        fake.check(Agent::Claude).unwrap();
        for name in ["claude.lock", "claude.json"] {
            let mode = std::fs::metadata(fake.root().join(name))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600, "{name}");
        }
        assert!(
            !fake.root().join("claude.out").exists(),
            "capture file removed"
        );
    }

    #[test]
    fn the_checker_reports_both_clis_once_in_order() {
        let fake = Fake::new();
        fake.cli(Agent::Claude, "2.1.0 (Claude Code)");
        fake.cli(Agent::Codex, "codex-cli 0.2.0");
        fake.npm_latest("2.2.0", "0.2.0");
        let mut checker =
            Checker::start_in(fake.root(), fake.runner(), Duration::from_secs(10)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        let all = loop {
            if let Some(all) = checker.poll() {
                break all;
            }
            assert!(Instant::now() < deadline, "checker never finished");
            thread::sleep(Duration::from_millis(10));
        };
        let agents: Vec<_> = all.iter().map(|c| c.as_ref().unwrap().agent).collect();
        assert_eq!(agents, COVERED);
        assert!(all[0].as_ref().unwrap().update_available);
        assert!(!all[1].as_ref().unwrap().update_available);
        assert_eq!(checker.poll(), None, "results arrive once");
    }

    #[test]
    fn a_checker_whose_thread_dies_reports_a_failure_for_each_cli() {
        let runner: Runner =
            Arc::new(|_: &[String], _: Duration, _: &Path| -> Ran { panic!("runner stopped") });
        let dir = tempfile::tempdir().unwrap();
        let mut checker = Checker::start_in(
            dir.path().join("cli-update"),
            runner,
            Duration::from_secs(5),
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let all = loop {
            if let Some(all) = checker.poll() {
                break all;
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(all.len(), 2);
        assert!(all
            .iter()
            .all(|c| c.as_ref().unwrap_err().reason == "checker stopped"));
    }

    fn run_script(dir: &Path, body: &str, timeout: Duration) -> Ran {
        let script = dir.join("tool");
        std::fs::write(&script, format!("{body}\n")).unwrap();
        let argv = [
            "/bin/sh".to_string(),
            script.to_string_lossy().into_owned(),
            "--version".to_string(),
        ];
        run_process(&argv, timeout, &dir.join("capture.out"))
    }

    fn wait_for_pid(file: &Path) -> i32 {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(pid) = std::fs::read_to_string(file)
                .ok()
                .and_then(|text| text.trim().parse().ok())
            {
                return pid;
            }
            assert!(
                Instant::now() < deadline,
                "the script never reported its pid"
            );
            thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn the_process_runner_reports_success_with_captured_output() {
        let dir = tempfile::tempdir().unwrap();
        let ran = run_script(
            dir.path(),
            "echo \"ran $1\"; echo noise >&2; exit 0",
            Duration::from_secs(5),
        );
        assert_eq!(ran.exit, Exit::Success);
        assert!(ran.output.contains("ran --version") && ran.output.contains("noise"));
        assert!(
            !dir.path().join("capture.out").exists(),
            "capture file removed"
        );
    }

    #[test]
    fn the_process_runner_reports_a_non_zero_exit() {
        let dir = tempfile::tempdir().unwrap();
        let ran = run_script(dir.path(), "echo oops >&2; exit 3", Duration::from_secs(5));
        assert_eq!(ran.exit, Exit::Failed(Some(3)));
        assert!(ran.output.contains("oops"));
    }

    #[test]
    fn the_process_runner_gives_the_child_a_null_stdin_and_bounds_its_output() {
        let dir = tempfile::tempdir().unwrap();
        let ran = run_script(
            dir.path(),
            "if read line; then exit 9; fi\nhead -c 300000 /dev/zero | tr '\\0' x",
            Duration::from_secs(10),
        );
        assert_eq!(ran.exit, Exit::Success);
        assert_eq!(ran.output.len(), 64 * 1024);
    }

    #[test]
    fn the_process_runner_reports_a_program_that_cannot_start() {
        let dir = tempfile::tempdir().unwrap();
        let ran = run_process(
            &["/nonexistent/ceiba-fixture-tool".to_string()],
            Duration::from_secs(1),
            &dir.path().join("capture.out"),
        );
        assert_eq!(ran.exit, Exit::NotRun("not found on PATH".into()));
    }

    #[test]
    fn the_process_runner_finds_an_executable_by_its_path() {
        let dir = tempfile::tempdir().unwrap();
        let tool = dir.path().join("tool");
        std::fs::write(&tool, "#!/bin/sh\necho 'codex-cli 0.9.1'\n").unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        let ran = run_process(
            &[tool.to_string_lossy().into_owned(), "--version".into()],
            Duration::from_secs(10),
            &dir.path().join("capture.out"),
        );
        assert_eq!(ran.exit, Exit::Success);
        assert_eq!(version_label(ran.output.trim()), "0.9.1");
    }

    #[test]
    fn the_process_runner_starts_the_child_in_a_session_of_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("tool.pid");
        let body = format!("echo $$ > '{}'\nsleep 1", pid_file.display());
        let path = dir.path().to_path_buf();
        let run = thread::spawn(move || run_script(&path, &body, Duration::from_secs(10)));
        let pid = wait_for_pid(&pid_file);
        // SAFETY: getsid only reads the session of the given process.
        let session = unsafe { libc::getsid(pid) };
        assert_eq!(session, pid, "no terminal to read or draw on");
        assert_eq!(run.join().unwrap().exit, Exit::Success);
    }

    #[test]
    fn a_timed_out_child_is_asked_to_stop_before_it_is_killed() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("stopped");
        let body = format!(
            "trap 'echo stopped > \"{}\"; exit 0' TERM\nwhile :; do sleep 0.05; done",
            marker.display()
        );
        let ran = run_script(dir.path(), &body, Duration::from_secs(1));
        assert_eq!(ran.exit, Exit::TimedOut);
        assert!(marker.exists(), "the child had the chance to stop cleanly");
    }

    #[test]
    fn a_timed_out_process_runner_kills_the_whole_process_group() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("grandchild.pid");
        let body = format!("sleep 30 &\necho $! > '{}'\nwait", pid_file.display());
        let started = Instant::now();
        let ran = run_script(dir.path(), &body, Duration::from_secs(1));
        assert_eq!(ran.exit, Exit::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(6));
        let pid = wait_for_pid(&pid_file);
        let deadline = Instant::now() + Duration::from_secs(5);
        // SAFETY: signal 0 only checks that the process exists.
        while unsafe { libc::kill(pid, 0) } == 0 {
            assert!(Instant::now() < deadline, "grandchild {pid} survived");
            thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn version_lines_reduce_to_the_version_token() {
        for (line, label) in [
            ("codex-cli 0.170.0", "0.170.0"),
            ("2.1.303 (Claude Code)", "2.1.303"),
            ("codex/14.0.1", "14.0.1"),
            ("nightly", "nightly"),
        ] {
            assert_eq!(version_label(line), label, "{line}");
        }
    }

    #[test]
    fn newer_compares_numbers_and_falls_back_to_text() {
        for (installed, latest, newer) in [
            ("2.1.9", "2.1.10", true),
            ("2.1.10", "2.1.9", false),
            ("0.2.0", "0.2.0", false),
            ("0.2.0-alpha.1", "0.2.1", true),
            ("nightly", "0.2.0", true),
            ("nightly", "nightly", false),
        ] {
            assert_eq!(is_newer(installed, latest), newer, "{installed} {latest}");
        }
    }

    #[test]
    fn tidy_drops_escapes_and_bounds_the_length() {
        assert_eq!(tidy("\u{1b}[1;31mred\u{1b}[0m\ttext\n", 20), "red text");
        assert_eq!(tidy(&"x".repeat(30), 5), "xxxx…");
    }
}
