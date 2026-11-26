//! Live tests: start the interactive Codex screen through `ceiba run` in a pty and check that its hooks report.

use std::path::Path;
use std::time::{Duration, Instant};

use ceiba::hook::read_status;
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

fn run_codex(extra: &[&str]) -> (bool, bool, String) {
    let dir = tempfile::tempdir().expect("temp dir");
    let root = dir.path().canonicalize().expect("a real path");
    let home = root.join("home");
    let work = root.join("work");
    std::fs::create_dir_all(&work).expect("work folder");
    let pack = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/live-pack");
    let mut args = vec![
        "run".to_string(),
        "codex".to_string(),
        "--pack".to_string(),
        pack.to_string_lossy().into_owned(),
        "--".to_string(),
    ];
    args.extend(extra.iter().map(|arg| arg.to_string()));
    let mut set = vec![(
        "CEIBA_HOME".to_string(),
        home.to_string_lossy().into_owned(),
    )];
    if let Ok(codex_home) = std::env::var("CEIBA_LIVE_CODEX_HOME") {
        set.push(("CODEX_HOME".to_string(), codex_home));
    }
    let command = Command {
        program: env!("CARGO_BIN_EXE_ceiba").to_string(),
        args,
        cwd: work.clone(),
        env: LaunchEnv {
            set,
            unset: Vec::new(),
        },
    };
    let mut pty = Pty::spawn(&command, "live-tui", 40, 120).expect("the pty starts");
    let ready = wait(&pty, 40, |text| {
        text.contains('›') || text.to_lowercase().contains("trust")
    });
    if screen(&pty).to_lowercase().contains("trust") {
        pty.send(b"\r");
        std::thread::sleep(Duration::from_secs(2));
    }
    pty.send(b"Reply with only the word OK.");
    std::thread::sleep(Duration::from_millis(500));
    pty.send(b"\r");
    let started = Instant::now();
    let mut status = None;
    while started.elapsed() < Duration::from_secs(90) {
        let panes = std::fs::read_dir(home.join("run"))
            .map(|read| read.flatten().count())
            .unwrap_or(0);
        if panes > 0 {
            let pane = std::fs::read_dir(home.join("run"))
                .expect("run")
                .flatten()
                .next()
                .expect("pane");
            let found = read_status(&home, &pane.file_name().to_string_lossy()).expect("status");
            let stopped = matches!(found.state, ceiba::hook::PaneState::Idle);
            status = Some(found);
            if stopped {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    let text = screen(&pty).to_lowercase();
    let words = ["hook", "approve", "review", "trust", "untrusted"]
        .iter()
        .filter(|word| text.contains(*word))
        .map(|word| word.to_string())
        .collect::<Vec<_>>()
        .join(",");
    pty.kill();
    let state = status
        .as_ref()
        .map(|status| format!("{:?}", status.state))
        .unwrap_or_default();
    (
        ready,
        status.is_some(),
        format!("state={state} screen-words=[{words}]"),
    )
}

#[test]
#[ignore = "starts the interactive Codex screen and spends tokens; set CEIBA_LIVE_CODEX_HOME to pick the login"]
fn live_codex_screen_without_the_trust_flag() {
    let (ready, hooked, detail) = run_codex(&[]);
    println!("ready={ready} hooks-reported={hooked} {detail}");
}

#[test]
#[ignore = "starts the interactive Codex screen and spends tokens; set CEIBA_LIVE_CODEX_HOME to pick the login"]
fn live_codex_screen_with_the_trust_flag() {
    let (ready, hooked, detail) = run_codex(&["--dangerously-bypass-hook-trust"]);
    println!("ready={ready} hooks-reported={hooked} {detail}");
}

#[test]
#[ignore = "starts the interactive Claude Code screen in a pty; set CEIBA_DEBUG_CWD"]
fn live_claude_screen_stays_up() {
    let cwd = std::path::PathBuf::from(std::env::var("CEIBA_DEBUG_CWD").expect("CEIBA_DEBUG_CWD"));
    let command = Command {
        program: "claude".to_string(),
        args: serde_json::from_str(
            &std::env::var("CEIBA_DEBUG_ARGS").unwrap_or_else(|_| "[]".to_string()),
        )
        .expect("JSON list"),
        cwd,
        env: LaunchEnv {
            set: std::env::vars()
                .filter(|(name, _)| name.starts_with("CEIBA_") && !name.starts_with("CEIBA_DEBUG"))
                .collect(),
            unset: vec![
                "CLAUDE_CONFIG_DIR".to_string(),
                "CLAUDE_SECURESTORAGE_CONFIG_DIR".to_string(),
            ],
        },
    };
    let mut pty = Pty::spawn(&command, "debug-claude", 40, 120).expect("the pty starts");
    for second in [2, 5, 10] {
        std::thread::sleep(Duration::from_secs(if second == 2 { 2 } else { 4 }));
        let text = screen(&pty).to_lowercase();
        let words: Vec<&str> = [
            "trust",
            "do you",
            "error",
            "welcome",
            "login",
            "theme",
            "yes",
            "safety",
            "folder",
            "press enter",
            "›",
            ">",
        ]
        .into_iter()
        .filter(|word| text.contains(word))
        .collect();
        println!(
            "t={second}s alive={} words={words:?} chars={}",
            pty.is_alive(),
            text.trim().len()
        );
    }
    pty.kill();
}

#[test]
#[ignore = "starts interactive Claude Code in a new folder and answers its trust question with the given keys; set CEIBA_DEBUG_CWD and CEIBA_DEBUG_KEYS"]
fn live_claude_trust_answer() {
    let cwd = std::path::PathBuf::from(std::env::var("CEIBA_DEBUG_CWD").expect("CEIBA_DEBUG_CWD"));
    let command = Command {
        program: "claude".to_string(),
        args: serde_json::from_str(
            &std::env::var("CEIBA_DEBUG_ARGS").unwrap_or_else(|_| "[]".to_string()),
        )
        .expect("JSON list"),
        cwd,
        env: LaunchEnv {
            set: Vec::new(),
            unset: vec![
                "CLAUDE_CONFIG_DIR".to_string(),
                "CLAUDE_SECURESTORAGE_CONFIG_DIR".to_string(),
            ],
        },
    };
    let mut pty = Pty::spawn(&command, "debug-trust", 40, 120).expect("the pty starts");
    let asked = wait(&pty, 20, |text| text.contains("trust this folder"));
    let mode = pty
        .parser()
        .lock()
        .map(|parser| parser.screen().application_cursor())
        .unwrap_or(false);
    println!("asked={asked} application_cursor={mode}");
    let keys = std::env::var("CEIBA_DEBUG_KEYS")
        .expect("CEIBA_DEBUG_KEYS")
        .replace("ESC", "\x1b")
        .replace("CR", "\r");
    for chunk in keys.split('|') {
        pty.send(chunk.as_bytes());
        std::thread::sleep(Duration::from_millis(500));
        let selected = screen(&pty)
            .lines()
            .find(|line| line.contains('❯'))
            .unwrap_or("")
            .trim()
            .to_string();
        println!("sent {:?} -> selected line: {selected}", chunk);
    }
    std::thread::sleep(Duration::from_secs(3));
    println!("alive after answer: {}", pty.is_alive());
    pty.kill();
}

fn color(color: vt100::Color) -> serde_json::Value {
    match color {
        vt100::Color::Default => serde_json::Value::Null,
        vt100::Color::Idx(index) => serde_json::json!(index),
        vt100::Color::Rgb(r, g, b) => serde_json::json!(format!("#{r:02x}{g:02x}{b:02x}")),
    }
}

/// Saves every cell of the screen with its colors to `<CEIBA_SNAP_DIR>/<name>.json`.
fn snap(pty: &Pty, name: &str) {
    let Ok(dir) = std::env::var("CEIBA_SNAP_DIR") else {
        return;
    };
    let Ok(parser) = pty.parser().lock() else {
        return;
    };
    let screen = parser.screen();
    let (rows, cols) = screen.size();
    let mut lines = Vec::new();
    for row in 0..rows {
        let mut cells = Vec::new();
        for col in 0..cols {
            if let Some(cell) = screen.cell(row, col) {
                cells.push(serde_json::json!([
                    cell.contents(),
                    color(cell.fgcolor()),
                    color(cell.bgcolor()),
                    cell.bold(),
                    cell.inverse()
                ]));
            }
        }
        lines.push(cells);
    }
    let _ = std::fs::write(
        format!("{dir}/{name}.json"),
        serde_json::json!(lines).to_string(),
    );
    println!("snap {name}");
}

/// Runs `ceiba run <cli>` in a pty and follows the steps in `CEIBA_DRIVE`: `send:TEXT`, `key:enter|esc|down|up`, `wait:TEXT`, `sleep:SECONDS`, `dump`.
#[test]
#[ignore = "drives a real CLI screen; set CEIBA_DRIVE, CEIBA_DRIVE_ARGS (JSON), CEIBA_DEBUG_CWD and CEIBA_HOME"]
fn live_drive() {
    let cwd = std::path::PathBuf::from(std::env::var("CEIBA_DEBUG_CWD").expect("CEIBA_DEBUG_CWD"));
    let args: Vec<String> =
        serde_json::from_str(&std::env::var("CEIBA_DRIVE_ARGS").expect("CEIBA_DRIVE_ARGS"))
            .expect("JSON list");
    let mut set: Vec<(String, String)> = std::env::vars()
        .filter(|(name, _)| name == "CEIBA_HOME" || name == "CEIBA_HOOK_TRACE")
        .collect();
    if let Ok(home) = std::env::var("CEIBA_LIVE_CODEX_HOME") {
        set.push(("CODEX_HOME".to_string(), home));
    }
    let command = Command {
        program: std::env::var("CEIBA_DRIVE_BIN")
            .unwrap_or_else(|_| env!("CARGO_BIN_EXE_ceiba").to_string()),
        args,
        cwd,
        env: LaunchEnv {
            set,
            unset: vec!["CLAUDE_CONFIG_DIR".to_string()],
        },
    };
    let mut pty = Pty::spawn(&command, "drive", 40, 140).expect("the pty starts");
    for step in std::env::var("CEIBA_DRIVE")
        .expect("CEIBA_DRIVE")
        .split('|')
    {
        let (kind, value) = step.split_once(':').unwrap_or((step, ""));
        match kind {
            "send" => {
                pty.send(value.as_bytes());
                std::thread::sleep(Duration::from_millis(400));
            }
            "key" => {
                let bytes: &[u8] = match value {
                    "enter" => b"\r",
                    "esc" => b"\x1b",
                    "down" => b"\x1b[B",
                    "up" => b"\x1b[A",
                    "tab" => b"\t",
                    "right" => b"\x1b[C",
                    "left" => b"\x1b[D",
                    "ctrl-x" => b"\x18",
                    "ctrl-q" => b"\x11",
                    "ctrl-z" => b"\x1a",
                    "ctrl-w" => b"\x17",
                    "ctrl-y" => b"\x19",
                    "shift-tab" => b"\x1b[Z",
                    "backspace" => b"\x7f",
                    _ => b"",
                };
                pty.send(bytes);
                std::thread::sleep(Duration::from_millis(400));
            }
            "wait" => println!(
                "wait {value}: {}",
                wait(&pty, 90, |text| text.contains(value))
            ),
            "sleep" => std::thread::sleep(Duration::from_secs(value.parse().unwrap_or(1))),
            "snap" => snap(&pty, value),
            "cursor" => {
                if let Ok(parser) = pty.parser().lock() {
                    let screen = parser.screen();
                    println!(
                        "cursor {:?} hidden {}",
                        screen.cursor_position(),
                        screen.hide_cursor()
                    );
                }
            }
            "paste" => {
                pty.send(format!("\x1b[200~{value}\x1b[201~").as_bytes());
                std::thread::sleep(Duration::from_millis(400));
            }
            "dump" => {
                println!("--- screen");
                for line in screen(&pty)
                    .lines()
                    .filter(|line| !line.trim().is_empty() && !line.contains('@'))
                {
                    println!(
                        "| {}",
                        line.trim_end().chars().take(130).collect::<String>()
                    );
                }
            }
            _ => {}
        }
    }
    pty.kill();
}

#[test]
#[ignore = "reads the usage of the real registered accounts; prints labels, failure kinds and whether a percent exists"]
fn live_usage_rows() {
    let home = ceiba_core::private::data_root();
    let user_home = std::path::PathBuf::from(std::env::var("HOME").expect("HOME"));
    for account in ceiba_core::accounts::load_accounts(&home) {
        let rows = ceiba_agents::limits::account_quota_rows(&account, &user_home);
        let shape: Vec<String> = rows
            .iter()
            .map(|row| {
                format!(
                    "{} percent={} failure={:?} blocked={}",
                    row.label,
                    row.used_percent.is_some(),
                    row.failure,
                    row.blocked
                )
            })
            .collect();
        println!(
            "{} {} {}: {} rows {:?}",
            account.provider.as_str(),
            account.name,
            if account.is_inherited() {
                "machine login"
            } else {
                "own folder"
            },
            rows.len(),
            shape
        );
    }
}
