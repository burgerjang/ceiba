//! Live test: open the real screen in a pty, start a Claude Code session from the new-session dialog, and see its hooks report.

use std::time::{Duration, Instant};

use ceiba::hook::{read_status, PaneState};
use ceiba::term::Pty;
use ceiba_core::launch::{Command, LaunchEnv};

fn screen(pty: &Pty) -> String {
    pty.parser()
        .lock()
        .map(|parser| parser.screen().contents())
        .unwrap_or_default()
}

fn wait(pty: &Pty, seconds: u64, done: impl Fn(&str) -> bool) -> bool {
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(seconds) {
        if done(&screen(pty)) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    false
}

fn send(pty: &mut Pty, text: &str) {
    pty.send(text.as_bytes());
    std::thread::sleep(Duration::from_millis(300));
}

#[test]
#[ignore = "opens the real screen over the real session stores and starts a Claude Code session that spends tokens"]
fn live_screen_lists_sessions_and_starts_a_session_with_rules() {
    let dir = tempfile::tempdir().expect("temp dir");
    let root = match std::env::var_os("CEIBA_LIVE_ROOT") {
        Some(root) => std::path::PathBuf::from(root),
        None => dir.path().canonicalize().expect("a real path"),
    };
    let home = root.join("home");
    let work = root.join("work");
    std::fs::create_dir_all(&work).expect("work folder");
    let command = Command {
        program: env!("CARGO_BIN_EXE_ceiba").to_string(),
        args: vec!["--all".to_string()],
        cwd: work.clone(),
        env: LaunchEnv {
            set: vec![
                (
                    "CEIBA_HOME".to_string(),
                    home.to_string_lossy().into_owned(),
                ),
                (
                    "CEIBA_STATE".to_string(),
                    home.join("state.json").to_string_lossy().into_owned(),
                ),
                (
                    "CEIBA_KEY_TRACE".to_string(),
                    root.join("keys.log").to_string_lossy().into_owned(),
                ),
            ],
            unset: Vec::new(),
        },
    };
    let mut pty = Pty::spawn(&command, "live-screen", 45, 150).expect("the pty starts");
    assert!(
        wait(&pty, 60, |text| text.contains("active of")),
        "the list did not appear"
    );
    let text = screen(&pty);
    let header = text
        .lines()
        .find(|line| line.contains("active of"))
        .unwrap_or("")
        .trim()
        .to_string();
    let claude_rows = text
        .lines()
        .filter(|line| line.contains(" claude "))
        .count();
    let codex_rows = text.lines().filter(|line| line.contains(" codex ")).count();
    println!("header: {header}; claude rows on screen: {claude_rows}; codex rows on screen: {codex_rows}");
    println!(
        "usage area: {}; keys line: {}",
        text.contains(" usage "),
        text.contains("enter  open")
    );
    let filled = wait(&pty, 60, |text| !text.contains("reading usage"));
    let text = screen(&pty);
    let bars = text.lines().filter(|line| line.contains("5h ━")).count();
    let missing = text
        .lines()
        .filter(|line| line.contains("not measured") || line.contains("no usage reported"))
        .count();
    println!(
        "usage read: {filled}; accounts with a 5h bar: {bars}; accounts without a value: {missing}"
    );
    if screen(&pty).contains("sessions and rules for your AI CLIs") {
        send(&mut pty, "\r");
    }
    send(&mut pty, "n");
    assert!(
        wait(&pty, 5, |text| text.contains("New session")),
        "the dialog did not open"
    );
    send(&mut pty, "\t\t");
    send(&mut pty, "\x15");
    send(&mut pty, &work.to_string_lossy());
    send(&mut pty, "\t\t");
    send(&mut pty, "live check");
    send(&mut pty, "\r");
    let started = wait(&pty, 30, |text| {
        text.contains("claude ·") && !text.contains("New session")
    });
    println!("session screen shown: {started}");
    let first = screen(&pty);
    println!(
        "folder error: {}; dialog still open: {}",
        first.contains("does not exist"),
        first.contains("New session")
    );
    let asked = wait(&pty, 15, |text| text.to_lowercase().contains("trust"));
    println!("folder trust question: {asked}");
    std::thread::sleep(Duration::from_secs(2));
    if asked {
        let pick = |pty: &Pty| {
            screen(pty)
                .lines()
                .find(|line| line.contains('❯'))
                .unwrap_or("")
                .trim()
                .to_string()
        };
        println!("before: {}", pick(&pty));
        send(
            &mut pty,
            &std::env::var("CEIBA_LIVE_DOWN").unwrap_or_else(|_| "\x1b[B".to_string()),
        );
        std::thread::sleep(Duration::from_millis(500));
        println!("after down: {}", pick(&pty));
        send(&mut pty, "\r");
    }
    std::thread::sleep(Duration::from_secs(6));
    println!(
        "still in a session: {}",
        !screen(&pty).contains("active of")
    );
    send(&mut pty, "Reply with only the word OK.");
    send(&mut pty, "\r");
    let begun = Instant::now();
    let mut seen = None;
    while begun.elapsed() < Duration::from_secs(120) {
        let pane = std::fs::read_dir(home.join("run"))
            .ok()
            .and_then(|mut read| read.next())
            .and_then(Result::ok);
        if let Some(pane) = pane {
            let status = read_status(&home, &pane.file_name().to_string_lossy()).expect("status");
            let done = status.state == PaneState::Idle && !status.session_id.is_empty();
            seen = Some(status);
            if done {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    let text = screen(&pty).to_lowercase();
    let words: Vec<&str> = [
        "trust",
        "do you",
        "error",
        "welcome",
        "plugin",
        "ended",
        "login",
        "safety",
        "yes, proceed",
        "ok",
    ]
    .into_iter()
    .filter(|word| text.contains(word))
    .collect();
    println!(
        "screen words: {words:?}; run folder exists: {}",
        home.join("run").exists()
    );
    let status = seen.expect("the session hooks wrote a status");
    println!(
        "hook status: state={:?} cli={} rules_error={:?}",
        status.state, status.cli, status.rules_error
    );
    let tab = screen(&pty)
        .lines()
        .next()
        .unwrap_or("")
        .contains("live check");
    println!("tab shows the label: {tab}");
    send(&mut pty, "\x11");
    send(&mut pty, "q");
    assert_eq!(status.state, PaneState::Idle);
    assert_eq!(status.rules_error, None);
    pty.kill();
}

#[test]
#[ignore = "prints the command a new Claude Code session gets; set CEIBA_HOME and CEIBA_DEBUG_CWD"]
fn print_new_session_command() {
    use ceiba::app::sources::DiskSources;
    use ceiba::app::{LaunchRequest, Sources};
    let home = ceiba_core::private::data_root();
    let cwd = std::path::PathBuf::from(std::env::var("CEIBA_DEBUG_CWD").expect("CEIBA_DEBUG_CWD"));
    let mut sources = DiskSources::new(
        home,
        std::path::PathBuf::from(env!("CARGO_BIN_EXE_ceiba")),
        Vec::new(),
    );
    let request = LaunchRequest {
        agent: ceiba_core::Agent::Claude,
        account: String::new(),
        permission: "CLI default".to_string(),
        cwd,
        resume: None,
        prompt: None,
        pane: "debug".to_string(),
        verifies: None,
        finish: None,
        keep: None,
    };
    let command = sources.command(&request).expect("a command");
    println!("program={} args={:?}", command.program, command.args);
    println!(
        "set={:?} unset={:?}",
        command
            .env
            .set
            .iter()
            .map(|(name, _)| name)
            .collect::<Vec<_>>(),
        command.env.unset
    );
}
