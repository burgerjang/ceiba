use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use ceiba_core::launch::{Command, LaunchEnv};
use ceiba_core::{Session, TokenUsage};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::backend::TestBackend;
use ratatui::Terminal;

use super::*;
use crate::hook::{status_path, PaneState, StageView};

static ENV: Mutex<()> = Mutex::new(());

struct Fake {
    sessions: Vec<Session>,
    flow_reads: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    launched: std::sync::Arc<Mutex<Vec<LaunchRequest>>>,
    accounts: Mutex<Vec<AccountRow>>,
    warning: Option<String>,
    checked: Option<crate::app::LoginCheck>,
    rules: std::sync::Arc<Mutex<Option<String>>>,
}

impl Fake {
    /// The name the machine login has now.
    fn first_login(&self) -> String {
        self.accounts
            .lock()
            .expect("lock")
            .first()
            .map_or_else(|| "work".to_string(), |row| row.name.clone())
    }
}

impl Sources for Fake {
    fn sessions(&mut self) -> Vec<Session> {
        self.sessions.clone()
    }
    fn usage(&mut self) -> Vec<Usage> {
        vec![Usage {
            agent: Some(Agent::Claude),
            account: self.first_login(),
            plan: "Team".to_string(),
            five_hour: Some(40.0),
            week: Some(10.0),
            ..Usage::default()
        }]
    }
    fn account_of(&self, _: &Session) -> String {
        self.first_login()
    }
    fn accounts(&self, _: Agent) -> Vec<String> {
        vec!["work".to_string(), "personal".to_string()]
    }
    fn permissions(&self, agent: Agent) -> Vec<String> {
        match agent {
            Agent::Claude => vec!["CLI default".to_string(), "plan".to_string()],
            Agent::Codex => vec![
                "CLI default".to_string(),
                "read-only".to_string(),
                "full access".to_string(),
            ],
        }
    }
    fn command(&mut self, request: &LaunchRequest) -> io::Result<Command> {
        self.launched.lock().expect("lock").push(request.clone());
        Ok(Command {
            program: "/bin/sh".to_string(),
            args: vec![
                "-c".to_string(),
                "printf 'PANE-READY\\n'; exec cat -v".to_string(),
            ],
            cwd: std::env::temp_dir(),
            env: LaunchEnv {
                set: self
                    .rules
                    .lock()
                    .expect("lock")
                    .iter()
                    .map(|name| ("CEIBA_RULES".to_string(), format!("/cache/rules/{name}")))
                    .collect(),
                ..LaunchEnv::default()
            },
        })
    }
    fn rules_stamp(&self) -> Option<String> {
        self.rules.lock().expect("lock").clone()
    }
    fn rules_now(&self) -> Option<String> {
        self.rules.lock().expect("lock").clone()
    }
    fn rules_summary(&self) -> String {
        "ceiba 0.0.1 · 7 guards · 4 flows".to_string()
    }
    fn change_account(
        &mut self,
        agent: Agent,
        name: &str,
        change: crate::app::AccountChange,
    ) -> io::Result<String> {
        let mut rows = self.accounts.lock().expect("lock");
        let row = rows
            .iter_mut()
            .find(|row| row.agent == agent && row.name == name)
            .ok_or_else(|| io::Error::other("no such login"))?;
        match change {
            crate::app::AccountChange::Rename(new) => row.name = new,
            crate::app::AccountChange::MakePrimary => row.primary = true,
            crate::app::AccountChange::ToggleDisabled => row.disabled = !row.disabled,
            crate::app::AccountChange::Bind(fingerprint) => row.bound = Some(fingerprint),
        }
        Ok("changed".to_string())
    }
    fn check_login(&mut self, agent: Agent, name: &str) {
        self.checked = Some(crate::app::LoginCheck {
            agent,
            name: name.to_string(),
            result: Ok(("fp-1".to_string(), "team".to_string())),
        });
    }
    fn poll_login_check(&mut self) -> Option<crate::app::LoginCheck> {
        self.checked.take()
    }
    fn take_rules_warning(&mut self) -> Option<String> {
        self.warning.take()
    }
    fn flows(&self) -> Option<ceiba_rules::flow::FlowSet> {
        self.flow_reads
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let rules = crate::cli::rules::rules_for(&[]).ok()?;
        Some(ceiba_rules::snapshot::flow_set(
            &rules,
            &PathBuf::from("/rules"),
        ))
    }
    fn account_rows(&self) -> Vec<AccountRow> {
        self.accounts.lock().expect("lock").clone()
    }
    fn add_account(&mut self, agent: Agent, name: &str) -> io::Result<String> {
        let name = match name {
            "" => format!("{}-2", agent.as_str()),
            name => name.to_string(),
        };
        self.accounts.lock().expect("lock").push(AccountRow {
            agent,
            name: name.clone(),
            home: format!("/h/{name}"),
            machine_login: false,
            disabled: false,
            primary: true,
            bound: None,
        });
        Ok(name)
    }
    fn forget_account(&mut self, agent: Agent, name: &str) -> io::Result<PathBuf> {
        let mut rows = self.accounts.lock().expect("lock");
        let at = rows
            .iter()
            .position(|row| row.agent == agent && row.name == name)
            .ok_or_else(|| io::Error::other("Unknown"))?;
        Ok(PathBuf::from(rows.remove(at).home))
    }
    fn login_command(
        &mut self,
        agent: Agent,
        account: &str,
        cwd: &Path,
        pane: &str,
    ) -> io::Result<Command> {
        let request = LaunchRequest {
            agent,
            account: account.to_string(),
            permission: "login".to_string(),
            cwd: cwd.to_path_buf(),
            resume: None,
            prompt: None,
            pane: pane.to_string(),
            verifies: None,
            finish: None,
            keep: None,
        };
        self.command(&request)
    }
}

struct Fixture {
    dir: tempfile::TempDir,
    _guard: MutexGuard<'static, ()>,
    app: App,
    launched: std::sync::Arc<Mutex<Vec<LaunchRequest>>>,
    flow_reads: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    rules: std::sync::Arc<Mutex<Option<String>>>,
}

fn session(id: &str, agent: Agent, hours: i64) -> Session {
    let at = Utc::now() - chrono::Duration::hours(hours);
    Session {
        id: id.to_string(),
        agent,
        cwd: std::env::temp_dir(),
        file: PathBuf::from(format!("/store/{id}.jsonl")),
        started_at: Some(at),
        last_active: Some(at),
        last_prompt_at: Some(at),
        tokens: TokenUsage {
            total: 12_000,
            ..TokenUsage::default()
        },
        title: format!("Title {id}"),
        archived: false,
        is_subagent: false,
        context_pct: None,
    }
}

fn fixture() -> Fixture {
    let guard = ENV
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let dir = tempfile::tempdir().expect("temp dir");
    std::env::set_var("CEIBA_STATE", dir.path().join("state.json"));
    std::env::set_var("CEIBA_HOME", dir.path().join("home"));
    let launched = std::sync::Arc::new(Mutex::new(Vec::new()));
    let flow_reads = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let rules = std::sync::Arc::new(Mutex::new(None));
    let fake = Fake {
        sessions: vec![
            session("a", Agent::Claude, 1),
            session("b", Agent::Codex, 2),
            session("c", Agent::Claude, 40),
        ],
        launched: Arc::clone(&launched),
        flow_reads: Arc::clone(&flow_reads),
        accounts: Mutex::new(vec![AccountRow {
            agent: Agent::Claude,
            name: "work".to_string(),
            home: "/machine/claude".to_string(),
            machine_login: true,
            disabled: false,
            primary: true,
            bound: None,
        }]),
        warning: None,
        checked: None,
        rules: Arc::clone(&rules),
    };
    let mut app = App::new(
        dir.path().join("home"),
        None,
        Box::new(fake),
        State::default(),
    );
    let user_home = dir.path().join("user");
    std::fs::create_dir_all(&user_home).expect("the home folder of the test");
    app.user_home = user_home.clone();
    app.start_home = user_home;
    Fixture {
        dir,
        _guard: guard,
        app,
        launched,
        flow_reads,
        rules,
    }
}

/// The top tab line and the N2 frame: the columns the screen had before the navigator.
fn classic(app: &mut App) {
    app.settings = Settings {
        navigator: crate::app::settings::Navigator::Top,
        pane: crate::app::settings::PaneStyle::N2,
        ..Settings::default()
    };
    let (cols, rows) = app.size;
    app.resize(cols, rows);
}

fn press(app: &mut App, code: KeyCode) {
    app.key(KeyEvent::new(code, KeyModifiers::NONE));
}

fn ctrl(app: &mut App, c: char) {
    app.key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL));
}

fn screen(app: &App) -> String {
    let mut terminal = Terminal::new(TestBackend::new(140, 30)).expect("terminal");
    terminal
        .draw(|frame| crate::app::run::draw(app, frame))
        .expect("draw");
    let buffer = terminal.backend().buffer();
    let mut out = String::new();
    for y in 0..buffer.area.height {
        for x in 0..buffer.area.width {
            out.push_str(buffer[(x, y)].symbol());
        }
        out.push('\n');
    }
    out
}

fn wait_for(app: &App, index: usize, text: &str) -> bool {
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(5) {
        if let Ok(parser) = app.panes[index].pty.parser().lock() {
            if parser.screen().contents().contains(text) {
                return true;
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

/// What the pane at `index` shows now, with its size, for the message of a failed wait.
fn pane_screen(app: &App, index: usize) -> String {
    match app.panes[index].pty.parser().lock() {
        Ok(parser) => format!(
            "pane {:?}:\n{}",
            parser.screen().size(),
            parser.screen().contents()
        ),
        Err(_) => "the pane parser is poisoned".to_string(),
    }
}

#[test]
fn the_list_opens_a_session_in_a_pane_and_keys_reach_it() {
    let mut f = fixture();
    let app = &mut f.app;
    classic(app);
    assert_eq!(app.mode, Mode::List);
    assert!(screen(app).contains("Title a"), "{}", screen(app));
    assert_eq!(app.selected_row().map(|row| row.id.as_str()), Some("a"));
    press(app, KeyCode::Enter);
    assert_eq!((app.mode, app.panes.len()), (Mode::Session, 1));
    assert_eq!(
        f.launched.lock().expect("lock")[0].resume.as_deref(),
        Some("a")
    );
    assert!(wait_for(app, 0, "PANE-READY"));
    for c in "hello".chars() {
        press(app, KeyCode::Char(c));
    }
    press(app, KeyCode::Enter);
    assert!(wait_for(app, 0, "hello"));
    let shown = screen(app);
    assert!(
        shown.contains(" 1 ")
            && shown.contains("Title a")
            && shown.contains("claude · work · CLI default"),
        "{shown}"
    );
    assert!(
        shown.contains("no playbook") && shown.contains("5h ━"),
        "{shown}"
    );
    ctrl(app, 'x');
    assert_eq!(app.mode, Mode::List);
    press(app, KeyCode::Enter);
    assert_eq!(app.panes.len(), 1, "an open session is not opened twice");
}

#[test]
fn the_hook_status_of_a_pane_shows_in_the_tab_the_row_and_the_frame() {
    let mut f = fixture();
    let app = &mut f.app;
    press(app, KeyCode::Enter);
    let pane = app.panes[0].pane.clone();
    let status = PaneStatus {
        pane: pane.clone(),
        session_id: "a".to_string(),
        state: PaneState::NoProof,
        started_at: Utc::now().to_rfc3339(),
        flow: Some("bug-fix".to_string()),
        stage: Some("verify".to_string()),
        stages: vec![StageView {
            name: "verify".to_string(),
            required: true,
            met: false,
            proof: None,
        }],
        refusals: 2,
        ..PaneStatus::default()
    };
    let path = status_path(&app.home, &pane);
    std::fs::create_dir_all(path.parent().expect("folder")).expect("folder");
    std::fs::write(&path, serde_json::to_vec(&status).expect("json")).expect("status");
    assert!(app.refresh_status());
    assert_eq!(app.tabs()[0].state, RowState::NoProof);
    let shown = screen(app);
    assert!(
        shown.contains("flow bug-fix") && shown.contains("guard denied 2"),
        "{shown}"
    );
    ctrl(app, 'x');
    let row = app.listing.lines.iter().find_map(|line| match line {
        Line::Session(row) if row.id == "a" => Some(row.clone()),
        _ => None,
    });
    let row = row.expect("the row is there");
    assert_eq!(
        (row.state, row.stage.as_str(), row.refusals),
        (RowState::NoProof, "bug-fix › verify", 2)
    );
    press(app, KeyCode::Char('p'));
    let shown = screen(app);
    assert!(
        shown.contains("Rules · ")
            && shown.contains("› verify")
            && shown.contains("denied 0")
            && shown.contains("waive the gate"),
        "{shown}"
    );
}

#[test]
fn a_new_session_takes_the_cli_account_permission_and_label_from_the_form() {
    let mut f = fixture();
    let app = &mut f.app;
    press(app, KeyCode::Char('n'));
    assert!(screen(app).contains("New session"));
    press(app, KeyCode::Right);
    press(app, KeyCode::Tab);
    press(app, KeyCode::Right);
    press(app, KeyCode::Tab);
    press(app, KeyCode::Tab);
    press(app, KeyCode::Right);
    press(app, KeyCode::Tab);
    for c in "deploy".chars() {
        press(app, KeyCode::Char(c));
    }
    press(app, KeyCode::Enter);
    let request = f.launched.lock().expect("lock")[0].clone();
    assert_eq!(
        (
            request.agent,
            request.account.as_str(),
            request.permission.as_str()
        ),
        (Agent::Codex, "personal", "read-only")
    );
    assert_eq!(request.resume, None);
    assert_eq!(app.panes[0].title, "deploy");
    assert_eq!(app.state.pending_labels.len(), 1);
}

#[test]
fn a_launch_with_pack_errors_says_so() {
    let mut f = fixture();
    let app = &mut f.app;
    let broken = Fake {
        sessions: vec![session("a", Agent::Claude, 1)],
        launched: Arc::clone(&f.launched),
        flow_reads: std::sync::Arc::default(),
        accounts: Mutex::new(Vec::new()),
        warning: Some("the packs have errors; run `ceiba pack check` to see them".to_string()),
        checked: None,
        rules: std::sync::Arc::default(),
    };
    app.sources = Box::new(broken);
    press(app, KeyCode::Enter);
    assert_eq!(app.panes.len(), 1);
    assert!(
        app.notice
            .as_deref()
            .is_some_and(|notice| notice.contains("ceiba pack check")),
        "{:?}",
        app.notice
    );
}

#[test]
fn shortcuts_work_with_a_korean_input_source_and_text_fields_keep_the_jamo() {
    let mut f = fixture();
    let app = &mut f.app;
    press(app, KeyCode::Char('ㅜ'));
    assert!(screen(app).contains("New session"), "{}", screen(app));
    press(app, KeyCode::Esc);
    press(app, KeyCode::Char('ㄷ'));
    for c in "ㅎㅏ".chars() {
        press(app, KeyCode::Char(c));
    }
    press(app, KeyCode::Enter);
    assert_eq!(app.state.label_for("a"), Some("ㅎㅏ"));
    press(app, KeyCode::Char('ㅌ'));
    press(app, KeyCode::Char('ㅛ'));
    assert!(app
        .state
        .is_session_archived(&session("a", Agent::Claude, 1)));
    press(app, KeyCode::Enter);
    ctrl(app, 'ㅌ');
    assert_eq!(app.mode, Mode::List);
}

#[test]
fn a_session_that_asks_for_nothing_is_marked_in_the_form_and_the_list() {
    let mut f = fixture();
    let app = &mut f.app;
    press(app, KeyCode::Char('n'));
    press(app, KeyCode::Right);
    for _ in 0..3 {
        press(app, KeyCode::Tab);
    }
    press(app, KeyCode::Right);
    press(app, KeyCode::Right);
    let shown = screen(app);
    let picked = shown
        .lines()
        .find(|line| line.contains("(•) full access"))
        .unwrap_or("");
    assert!(
        picked.contains("never asks · guards are the only stop"),
        "{shown}"
    );
    let other = shown
        .lines()
        .find(|line| line.contains("( ) read-only"))
        .unwrap_or("");
    assert!(other.contains("reads only, asks to do more"), "{shown}");
    press(app, KeyCode::Esc);
    app.change_state(|state| state.set_permission("b", "full access"));
    app.relist();
    let shown = screen(app);
    let b = shown
        .lines()
        .find(|line| line.contains("Title b"))
        .expect("row b");
    let a = shown
        .lines()
        .find(|line| line.contains("Title a"))
        .expect("row a");
    assert!(b.contains("⚠ Title b") && !a.contains('⚠'), "{shown}");
}

#[test]
fn the_list_takes_its_keys() {
    let mut f = fixture();
    let app = &mut f.app;
    app.resize(140, 30);
    press(app, KeyCode::Char('v'));
    press(app, KeyCode::Char(' '));
    press(app, KeyCode::Down);
    press(app, KeyCode::Char(' '));
    press(app, KeyCode::Char('t'));
    for c in "payments".chars() {
        press(app, KeyCode::Char(c));
    }
    press(app, KeyCode::Enter);
    let topic = app
        .state
        .category_of("a")
        .expect("a has a topic")
        .to_string();
    assert_eq!(app.state.category_of("b"), Some(topic.as_str()));
    assert!(!app.multi && app.marked.is_empty());
    app.selected = 0;
    assert!(matches!(app.listing.lines[0], Line::Topic { .. }));
    press(app, KeyCode::Left);
    assert!(app.state.is_collapsed(&topic));
    press(app, KeyCode::Right);
    assert!(!app.state.is_collapsed(&topic));
    press(app, KeyCode::Right);
    assert_eq!(app.selected, 1);
    press(app, KeyCode::Left);
    assert_eq!(app.selected, 0);
    assert!(app.state.is_collapsed(&topic));
    press(app, KeyCode::Char('l'));
    press(app, KeyCode::Char('t'));
    assert!(screen(app).contains("Topic `payments`"), "{}", screen(app));
    let sync = app.state.category_auto_sync(&topic);
    press(app, KeyCode::Enter);
    assert_eq!(app.state.category_auto_sync(&topic), !sync);
    press(app, KeyCode::Char('t'));
    press(app, KeyCode::Down);
    press(app, KeyCode::Down);
    press(app, KeyCode::Enter);
    for _ in 0.."payments".len() {
        press(app, KeyCode::Backspace);
    }
    for c in "billing".chars() {
        press(app, KeyCode::Char(c));
    }
    press(app, KeyCode::Enter);
    assert_eq!(app.state.category_name(&topic), Some("billing"));
    press(app, KeyCode::Char('t'));
    for _ in 0..3 {
        press(app, KeyCode::Down);
    }
    press(app, KeyCode::Enter);
    assert_eq!(app.state.category_of("a"), None);
    app.selected = 0;
    press(app, KeyCode::PageDown);
    assert_eq!(app.selected_row().map(|row| row.id.as_str()), Some("c"));
    press(app, KeyCode::Char('['));
    assert_eq!(app.selected_row().map(|row| row.id.as_str()), Some("a"));
    press(app, KeyCode::Char('r'));
    assert!(app
        .notice
        .as_deref()
        .is_some_and(|n| n.starts_with("Measuring the tokens of Title a")));
    ctrl(app, 'r');
    assert!(app
        .notice
        .as_deref()
        .is_some_and(|n| n.contains("Usage is read again")));
    press(app, KeyCode::Char('d'));
    for c in "/no/such/folder".chars() {
        press(app, KeyCode::Char(c));
    }
    press(app, KeyCode::Enter);
    assert!(app
        .notice
        .as_deref()
        .is_some_and(|n| n.contains("does not exist")));
    assert!(matches!(app.dialog, Some(Dialog::Workspaces { .. })));
    for _ in 0.."/no/such/folder".len() {
        press(app, KeyCode::Backspace);
    }
    app.paste(&std::env::temp_dir().to_string_lossy());
    press(app, KeyCode::Enter);
    assert_eq!(app.folder, Some(std::env::temp_dir()));
    press(app, KeyCode::Enter);
    assert_eq!(app.mode, Mode::Session);
    ctrl(app, 'x');
    assert_eq!(app.mode, Mode::List);
    ctrl(app, 'x');
    assert_eq!(app.mode, Mode::Session);
}

#[test]
fn the_link_picker_copies_one_or_every_link() {
    let mut f = fixture();
    let app = &mut f.app;
    app.dialog = Some(Dialog::Links {
        links: vec![
            "https://a.example".to_string(),
            "https://b.example".to_string(),
        ],
        selected: 0,
    });
    assert!(screen(app).contains("Copy a link"));
    press(app, KeyCode::Down);
    press(app, KeyCode::Enter);
    assert_eq!(app.notice.as_deref(), Some("Copied https://b.example"));
    assert_eq!(app.copied.take().as_deref(), Some("https://b.example"));
    app.dialog = Some(Dialog::Links {
        links: vec![
            "https://a.example".to_string(),
            "https://b.example".to_string(),
        ],
        selected: 0,
    });
    press(app, KeyCode::Char('a'));
    assert_eq!(app.notice.as_deref(), Some("Copied 2 links"));
    assert_eq!(
        app.copied.take().as_deref(),
        Some("https://a.example\nhttps://b.example")
    );
}

#[test]
fn a_label_given_in_the_list_shows_in_the_open_pane_of_that_session() {
    let mut f = fixture();
    let app = &mut f.app;
    press(app, KeyCode::Enter);
    assert!(wait_for(app, 0, "PANE-READY"));
    let before = screen(app);
    assert!(!before.contains("Stripe refunds"), "{before}");
    ctrl(app, 'x');
    press(app, KeyCode::Char('e'));
    for c in "Stripe refunds".chars() {
        press(app, KeyCode::Char(c));
    }
    press(app, KeyCode::Enter);
    assert!(
        screen(app).contains("Stripe refunds"),
        "the list shows the label: {}",
        screen(app)
    );
    press(app, KeyCode::Enter);
    assert_eq!(app.mode, Mode::Session);
    let shown = screen(app);
    assert!(
        shown.contains("Stripe refunds"),
        "the pane shows the label: {shown}"
    );
}

#[test]
fn a_session_that_another_window_holds_opens_only_after_a_second_enter() {
    let mut f = fixture();
    let app = &mut f.app;
    let windows = app.home.join("windows");
    std::fs::create_dir_all(&windows).expect("folder");
    // Process 1 always runs, and it is not this test.
    std::fs::write(windows.join("1.json"), r#"{"pid":1,"sessions":["a"]}"#)
        .expect("the file of the other window");
    // A window that is gone holds nothing.
    std::fs::write(
        windows.join("999999999.json"),
        r#"{"pid":999999999,"sessions":["b"]}"#,
    )
    .expect("the file of a dead window");
    press(app, KeyCode::Enter);
    assert_eq!((app.mode, app.panes.len()), (Mode::List, 0));
    assert!(
        app.notice
            .as_deref()
            .is_some_and(|notice| notice.contains("another Ceiba window")),
        "{:?}",
        app.notice
    );
    press(app, KeyCode::Enter);
    assert_eq!((app.mode, app.panes.len()), (Mode::Session, 1));
    ctrl(app, 'x');
    press(app, KeyCode::Down);
    press(app, KeyCode::Enter);
    assert_eq!(app.panes.len(), 2, "{:?}", app.notice);
}

#[test]
fn a_window_says_which_sessions_it_holds_and_stops_when_it_closes_them() {
    let mut f = fixture();
    let app = &mut f.app;
    let file = app
        .home
        .join("windows")
        .join(format!("{}.json", std::process::id()));
    press(app, KeyCode::Enter);
    assert!(wait_for(app, 0, "PANE-READY"));
    let held = std::fs::read_to_string(&file).expect("the window publishes what it holds");
    assert!(held.contains("\"a\""), "{held}");
    app.close_pane(0);
    app.refresh_status();
    let held = std::fs::read_to_string(&file).expect("the file stays while the window runs");
    assert!(!held.contains("\"a\""), "{held}");
}

#[test]
fn a_new_name_of_a_login_shows_in_its_open_pane_and_keeps_the_usage() {
    let mut f = fixture();
    let app = &mut f.app;
    press(app, KeyCode::Enter);
    assert!(wait_for(app, 0, "PANE-READY"));
    let before = screen(app);
    assert!(
        before.contains("claude · work") && before.contains("40%"),
        "{before}"
    );
    ctrl(app, 'x');
    press(app, KeyCode::Char('u'));
    press(app, KeyCode::Char('r'));
    for _ in 0.."work".len() {
        press(app, KeyCode::Backspace);
    }
    for c in "main".chars() {
        press(app, KeyCode::Char(c));
    }
    press(app, KeyCode::Enter);
    press(app, KeyCode::Esc);
    let list = screen(app);
    let row = list
        .lines()
        .find(|line| line.contains("Title a"))
        .unwrap_or_default();
    assert!(row.contains("main") && !row.contains("work"), "{list}");
    press(app, KeyCode::Enter);
    assert_eq!(app.mode, Mode::Session);
    let shown = screen(app);
    assert!(
        shown.contains("claude · main") && !shown.contains("claude · work"),
        "{shown}"
    );
    assert!(
        shown.contains("40%") && !shown.contains("usage not read yet"),
        "{shown}"
    );
}

#[test]
fn a_label_that_another_window_saved_shows_at_the_next_look() {
    let mut f = fixture();
    let app = &mut f.app;
    assert!(!screen(app).contains("Refunds"));
    ceiba_core::State::update(|state| state.set_label("a", "Refunds"))
        .expect("another window saves a label");
    app.refresh_status();
    assert!(screen(app).contains("Refunds"), "{}", screen(app));
    assert_eq!(app.state.label_for("a"), Some("Refunds"));
}

/// Folders under the home of the test: two to pick, and three the tree hides.
fn home_tree(app: &App) -> PathBuf {
    let home = app.start_home.clone();
    for folder in ["work/shop", "side", ".cache", "node_modules", "target"] {
        std::fs::create_dir_all(home.join(folder)).expect("folder");
    }
    home
}

#[test]
fn a_new_session_starts_in_the_home_unless_a_folder_is_picked_in_the_tree() {
    let mut f = fixture();
    let app = &mut f.app;
    let home = home_tree(app);
    press(app, KeyCode::Char('n'));
    let Some(Dialog::New(form)) = &app.dialog else {
        panic!("n opens the form");
    };
    assert_eq!(form.folder(), home);
    assert!(screen(app).contains("(•) home"), "{}", screen(app));
    press(app, KeyCode::Tab);
    press(app, KeyCode::Tab);
    assert!(
        screen(app).contains("space opens the folder tree"),
        "{}",
        screen(app)
    );
    press(app, KeyCode::Char(' '));
    assert!(
        matches!(app.dialog, Some(Dialog::Folders { .. })),
        "{:?}",
        app.dialog
    );
    let shown = screen(app);
    for hidden in [".cache", "node_modules", "target"] {
        assert!(!shown.contains(hidden), "{hidden} shows in\n{shown}");
    }
    assert!(shown.contains("side") && shown.contains("work"), "{shown}");
    let hints = shown
        .lines()
        .find(|line| line.contains("enter  select"))
        .unwrap_or_default();
    let back = hints.find("esc  back").map(|at| &hints[at..]);
    assert!(
        back.is_some_and(|rest| rest.contains('│')),
        "the key hints end inside the panel: {hints}"
    );
    press(app, KeyCode::Down);
    press(app, KeyCode::Down);
    press(app, KeyCode::Right);
    press(app, KeyCode::Right);
    assert!(screen(app).contains("shop"), "{}", screen(app));
    press(app, KeyCode::Enter);
    let Some(Dialog::New(form)) = &app.dialog else {
        panic!("enter goes back to the form: {:?}", app.dialog);
    };
    assert_eq!(form.folder(), home.join("work/shop"));
    assert!(screen(app).contains("/work/shop"), "{}", screen(app));
    press(app, KeyCode::Left);
    assert!(matches!(&app.dialog, Some(Dialog::New(form)) if form.folder() == home));
    press(app, KeyCode::Right);
    assert!(
        matches!(&app.dialog, Some(Dialog::New(form)) if form.folder() == home.join("work/shop"))
    );
    press(app, KeyCode::Enter);
    let launched = f.launched.lock().expect("lock");
    assert_eq!(launched.len(), 1);
    assert_eq!(launched[0].cwd, home.join("work/shop"));
}

#[test]
fn esc_in_the_tree_goes_back_to_the_form_without_a_folder() {
    let mut f = fixture();
    let app = &mut f.app;
    let home = home_tree(app);
    press(app, KeyCode::Char('n'));
    press(app, KeyCode::Tab);
    press(app, KeyCode::Tab);
    press(app, KeyCode::Right);
    assert!(matches!(app.dialog, Some(Dialog::Folders { .. })));
    press(app, KeyCode::Esc);
    assert!(
        matches!(&app.dialog, Some(Dialog::New(form)) if form.folder() == home),
        "{:?}",
        app.dialog
    );
}

#[test]
fn tilde_in_the_tree_makes_the_folder_the_home_and_a_second_tilde_takes_it_back() {
    let mut f = fixture();
    let app = &mut f.app;
    let home = home_tree(app);
    press(app, KeyCode::Char('n'));
    press(app, KeyCode::Tab);
    press(app, KeyCode::Tab);
    press(app, KeyCode::Char(' '));
    press(app, KeyCode::Down);
    press(app, KeyCode::Down);
    press(app, KeyCode::Char('~'));
    assert_eq!(app.start_home, home.join("work"));
    let saved = std::fs::read_to_string(settings::path(&app.home)).expect("settings.toml");
    assert!(saved.contains("home = "), "{saved}");
    assert!(
        app.notice
            .as_deref()
            .is_some_and(|notice| notice.contains("again")),
        "{:?}",
        app.notice
    );
    press(app, KeyCode::Esc);
    assert!(
        matches!(&app.dialog, Some(Dialog::New(form)) if form.folder() == home.join("work")),
        "the form starts in the new home: {:?}",
        app.dialog
    );
    press(app, KeyCode::Esc);
    press(app, KeyCode::Char('n'));
    assert!(matches!(&app.dialog, Some(Dialog::New(form)) if form.folder() == home.join("work")));
    press(app, KeyCode::Tab);
    press(app, KeyCode::Tab);
    press(app, KeyCode::Char(' '));
    press(app, KeyCode::Char('~'));
    assert_eq!(app.start_home, home, "~ on the home takes it back");
    let saved = std::fs::read_to_string(settings::path(&app.home)).expect("settings.toml");
    assert!(!saved.contains("home = "), "{saved}");
}

#[test]
fn the_login_bound_to_the_picked_folder_is_chosen() {
    let mut f = fixture();
    let app = &mut f.app;
    let home = home_tree(app);
    app.state
        .toggle_folder_login("claude", &home.join("side"), "personal");
    press(app, KeyCode::Char('n'));
    assert!(
        matches!(&app.dialog, Some(Dialog::New(form)) if form.accounts[form.account] == "work")
    );
    press(app, KeyCode::Tab);
    press(app, KeyCode::Tab);
    press(app, KeyCode::Char(' '));
    press(app, KeyCode::Down);
    press(app, KeyCode::Enter);
    let Some(Dialog::New(form)) = &app.dialog else {
        panic!("{:?}", app.dialog);
    };
    assert_eq!(form.folder(), home.join("side"));
    assert_eq!(form.accounts[form.account], "personal");
}

#[test]
fn a_folder_pasted_on_the_folder_line_is_picked() {
    let mut f = fixture();
    let app = &mut f.app;
    let home = home_tree(app);
    press(app, KeyCode::Char('n'));
    press(app, KeyCode::Tab);
    press(app, KeyCode::Tab);
    app.paste(&home.join("side").to_string_lossy());
    assert!(matches!(&app.dialog, Some(Dialog::New(form)) if form.folder() == home.join("side")));
    // A relative path names a folder of the folder Ceiba runs in; the form keeps it whole.
    app.paste("src");
    let Some(Dialog::New(form)) = &app.dialog else {
        panic!("{:?}", app.dialog);
    };
    assert!(
        form.folder().is_absolute() && form.folder().ends_with("src"),
        "{:?}",
        form.folder()
    );
    app.paste(&home.join("side").to_string_lossy());
    app.paste("/no/such/folder");
    assert!(
        app.notice
            .as_deref()
            .is_some_and(|notice| notice.contains("not a folder")),
        "{:?}",
        app.notice
    );
    assert!(matches!(&app.dialog, Some(Dialog::New(form)) if form.folder() == home.join("side")));
}

#[test]
fn a_hand_off_takes_the_login_bound_to_the_folder_of_its_session() {
    let mut f = fixture();
    let app = &mut f.app;
    let folder = app.session("a").expect("session a").cwd.clone();
    app.state.toggle_folder_login("codex", &folder, "personal");
    // The home of the test lies inside that folder; a login of its own tells the two apart.
    let home = app.start_home.clone();
    assert!(home.starts_with(&folder), "{home:?} {folder:?}");
    app.state.toggle_folder_login("codex", &home, "work");
    press(app, KeyCode::Char('h'));
    let Some(Dialog::New(form)) = &app.dialog else {
        panic!("h opens the hand-off form: {:?}", app.dialog);
    };
    assert_eq!(form.folder(), folder);
    assert_eq!(form.accounts[form.account], "personal");
}

#[test]
fn label_topic_archive_and_find_change_the_list() {
    let mut f = fixture();
    let app = &mut f.app;
    press(app, KeyCode::Char('e'));
    for c in "Stripe".chars() {
        press(app, KeyCode::Char(c));
    }
    press(app, KeyCode::Enter);
    assert_eq!(app.state.label_for("a"), Some("Stripe"));
    press(app, KeyCode::Char('t'));
    for c in "payments".chars() {
        press(app, KeyCode::Char(c));
    }
    press(app, KeyCode::Enter);
    assert!(matches!(&app.listing.lines[0], Line::Topic { name, .. } if name == "payments"));
    app.selected = 1;
    press(app, KeyCode::Char('x'));
    press(app, KeyCode::Char('y'));
    assert!(app
        .state
        .is_session_archived(&session("a", Agent::Claude, 1)));
    assert!(app
        .notice
        .as_deref()
        .is_some_and(|notice| notice.starts_with("Archived 1 session")));
    assert!(!app
        .listing
        .lines
        .iter()
        .any(|line| matches!(line, Line::Session(row) if row.id == "a")));
    press(app, KeyCode::Char('/'));
    for c in "strip".chars() {
        press(app, KeyCode::Char(c));
    }
    let (found, _) = app.find_results("strip");
    assert!(
        found
            .iter()
            .any(|found| found.id == "a" && found.archived && found.state.starts_with("archived")),
        "{found:?}"
    );
    assert!(screen(app).contains("archived · "), "{}", screen(app));
    press(app, KeyCode::Esc);
    assert!(app.dialog.is_none());
    let saved = State::load_from(&f.dir.path().join("state.json"));
    assert_eq!(saved.label_for("a"), Some("Stripe"));
}

#[test]
fn a_notice_of_background_work_waits_until_the_answer_to_a_key_is_gone() {
    let mut f = fixture();
    let app = &mut f.app;
    app.notice = Some("Archived 1 session".to_string());
    app.notice_later("claude update check failed (claude --version: exit 2)".to_string());
    assert!(!app.show_later_notice());
    assert_eq!(app.notice.as_deref(), Some("Archived 1 session"));
    press(app, KeyCode::Down);
    assert!(app.show_later_notice());
    assert_eq!(
        app.notice.as_deref(),
        Some("claude update check failed (claude --version: exit 2)")
    );
    assert!(!app.show_later_notice(), "it shows one time");
}

#[test]
fn two_marked_sessions_open_side_by_side_and_close_one_by_one() {
    let mut f = fixture();
    let app = &mut f.app;
    app.resize(140, 30);
    assert_eq!(
        mouse::body_size(140, 30, app.usage_rows(30), 2, 1, &app.settings),
        (23, 53),
        "one account takes a rule and a row of usage under the panes"
    );
    classic(app);
    press(app, KeyCode::Char(' '));
    assert!(app.marked.is_empty(), "space marks only in multi-select");
    press(app, KeyCode::Char('v'));
    press(app, KeyCode::Char(' '));
    press(app, KeyCode::Down);
    press(app, KeyCode::Char(' '));
    press(app, KeyCode::Char('x'));
    assert!(
        app.dialog.is_none()
            && app
                .notice
                .as_deref()
                .is_some_and(|n| n.contains("multi-select"))
    );
    press(app, KeyCode::Enter);
    assert!(!app.multi);
    assert_eq!((app.panes.len(), app.zoomed), (2, false));
    assert_eq!(
        mouse::body_size(140, 30, app.usage_rows(30), 2, 1, &app.settings),
        (20, 69)
    );
    press(app, KeyCode::Tab);
    assert_eq!(app.current, 1);
    app.key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT));
    assert_eq!(app.current, 0);
    ctrl(app, 'w');
    assert_eq!(app.current, 1);
    ctrl(app, 'z');
    assert!(app.zoomed);
    assert_eq!(mouse::pane_areas(app).len(), 1);
    assert!(
        screen(app).contains("one pane · 1 hidden"),
        "{}",
        screen(app)
    );
    ctrl(app, 'z');
    assert!(!app.zoomed);
    let shown = screen(app);
    let lines: Vec<&str> = shown.lines().collect();
    assert!(
        lines[3].starts_with("────") && lines[3].chars().nth(70) == Some('│'),
        "{shown}"
    );
    assert!(lines[10].chars().nth(70) == Some('│'), "{shown}");
    ctrl(app, 'q');
    assert_eq!(
        (app.panes.len(), app.zoomed, app.mode),
        (1, false, Mode::Session)
    );
    let single = screen(app);
    let line = single.lines().nth(3).unwrap_or("");
    assert!(line.starts_with("────") && !line.contains("│"), "{single}");
    press(app, KeyCode::Tab);
    assert_eq!(app.panes.len(), 1, "one pane sends tab to the CLI");
    ctrl(app, 'q');
    assert_eq!((app.panes.len(), app.mode), (0, Mode::List));
}

#[test]
fn a_handoff_starts_the_other_cli_with_a_note_and_links_the_sessions() {
    let mut f = fixture();
    let transcript = f.dir.path().join("a.jsonl");
    std::fs::write(
        &transcript,
        "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"fix the login\"}}\n",
    )
    .expect("transcript");
    let app = &mut f.app;
    if let Some(session) = app.sessions.iter_mut().find(|session| session.id == "a") {
        session.file = transcript;
    }
    press(app, KeyCode::Char('h'));
    let Some(Dialog::New(form)) = &app.dialog else {
        panic!("a handoff opens the form");
    };
    assert_eq!(
        (form.agent, form.handoff_of.as_deref()),
        (Agent::Codex, Some("a"))
    );
    for _ in 0..4 {
        press(app, KeyCode::Tab);
    }
    press(app, KeyCode::Enter);
    assert!(app.notice.is_none(), "{:?}", app.notice);
    let request = f.launched.lock().expect("lock")[0].clone();
    assert_eq!((request.agent, request.prompt), (Agent::Codex, None));
    let pending = app.panes[0]
        .pending
        .as_ref()
        .expect("the handoff waits for the pane");
    assert!(String::from_utf8_lossy(&pending.bytes).starts_with("Ceiba handoff from "));
    assert_eq!(app.state.pending_handoffs.len(), 1);
    assert!(app.state.pending_handoffs[0].artifact.is_file());
    app.panes[0].started -= Duration::from_secs(10);
    app.refresh_status();
    assert!(app.panes[0].pending.is_none());
    // The note is taller than the pane, so its first line scrolls away; its last line, the transcript, stays.
    assert!(
        wait_for(app, 0, "fix the login"),
        "the note did not reach the pane; {}",
        pane_screen(app, 0)
    );
}

#[test]
fn arrow_keys_reach_the_pane_with_their_escape_byte() {
    let mut f = fixture();
    let app = &mut f.app;
    press(app, KeyCode::Enter);
    assert!(wait_for(app, 0, "PANE-READY"));
    press(app, KeyCode::Down);
    press(app, KeyCode::Char('z'));
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(2) {
        for pane in &mut app.panes {
            if let Some(bytes) = pane.pty.pending_key_due() {
                pane.pty.send(&bytes);
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    press(app, KeyCode::Enter);
    let text = app.panes[0]
        .pty
        .parser()
        .lock()
        .expect("parser")
        .screen()
        .contents();
    let line = text
        .lines()
        .find(|line| line.contains('z'))
        .unwrap_or("")
        .to_string();
    assert!(line.contains("^[[Bz"), "the pane got {line:?}");
}

#[test]
fn a_chosen_permission_is_kept_for_the_resume_of_that_session() {
    let mut f = fixture();
    let app = &mut f.app;
    app.state.set_permission("a", "plan");
    press(app, KeyCode::Enter);
    let request = f.launched.lock().expect("lock")[0].clone();
    assert_eq!(
        (request.resume.as_deref(), request.permission.as_str()),
        (Some("a"), "plan")
    );
    assert_eq!(app.panes[0].permission, "plan");
}

#[test]
fn the_usage_dialog_adds_registers_logs_in_and_forgets_accounts() {
    let mut f = fixture();
    let app = &mut f.app;
    press(app, KeyCode::Char('u'));
    let shown = screen(app);
    assert!(shown.contains("the login on this machine"));
    assert!(
        !shown.contains("SESSION")
            && !shown.contains("LAST PROMPT")
            && shown.contains("ACCOUNT               PLAN")
            && shown.contains(" a  add a login")
            && shown.contains(" r  rename"),
        "{shown}"
    );
    press(app, KeyCode::Char('x'));
    assert!(app
        .notice
        .as_deref()
        .is_some_and(|notice| notice.contains("cannot be forgotten")));
    press(app, KeyCode::Char('a'));
    assert!(screen(app).contains("Add a login"), "{}", screen(app));
    press(app, KeyCode::Esc);
    assert!(
        matches!(&app.dialog, Some(Dialog::Usage(view)) if view.step == AccountStep::Browse),
        "esc goes back to the usage dialog"
    );
    press(app, KeyCode::Char('a'));
    let shown = screen(app);
    assert!(
        !shown.contains("a folder that exists") && shown.contains("Home"),
        "{shown}"
    );
    press(app, KeyCode::Esc);
    app.sources
        .add_account(Agent::Claude, "old")
        .expect("added");
    assert_eq!(app.sources.account_rows().len(), 2);
    press(app, KeyCode::Char('j'));
    press(app, KeyCode::Char('x'));
    assert!(app
        .notice
        .as_deref()
        .is_some_and(|n| n.contains("Press x again")));
    assert_eq!(app.sources.account_rows().len(), 2);
    press(app, KeyCode::Char('x'));
    assert!(app
        .notice
        .as_deref()
        .is_some_and(|notice| notice.contains("stays at")));
    assert_eq!(app.sources.account_rows().len(), 1);
    press(app, KeyCode::Char('a'));
    press(app, KeyCode::Right);
    press(app, KeyCode::Tab);
    for c in "night".chars() {
        press(app, KeyCode::Char(c));
    }
    assert!(screen(app).contains("night▌"), "{}", screen(app));
    press(app, KeyCode::Enter);
    assert_eq!((app.mode, app.panes.len()), (Mode::Session, 1));
    assert_eq!(app.panes[0].title, "log in · night");
    assert_eq!(f.launched.lock().expect("lock")[0].permission, "login");
}

#[test]
fn the_usage_dialog_renames_turns_off_checks_binds_and_starts_on_a_login() {
    let mut f = fixture();
    let app = &mut f.app;
    press(app, KeyCode::Char('u'));
    press(app, KeyCode::Char('r'));
    for _ in 0.."work".len() {
        press(app, KeyCode::Backspace);
    }
    for c in "main".chars() {
        press(app, KeyCode::Char(c));
    }
    press(app, KeyCode::Enter);
    assert_eq!(app.sources.account_rows()[0].name, "main");
    press(app, KeyCode::Char('d'));
    assert!(app.sources.account_rows()[0].disabled);
    assert!(screen(app).contains("· off"), "{}", screen(app));
    press(app, KeyCode::Enter);
    assert!(app
        .notice
        .as_deref()
        .is_some_and(|notice| notice.contains("turn it on with d")));
    press(app, KeyCode::Char('d'));
    press(app, KeyCode::Char('v'));
    assert!(app.poll_scan());
    assert!(
        app.notice
            .as_deref()
            .is_some_and(|notice| notice.contains("Press v again to bind")),
        "{:?}",
        app.notice
    );
    press(app, KeyCode::Char('v'));
    assert_eq!(app.sources.account_rows()[0].bound.as_deref(), Some("fp-1"));
    assert!(screen(app).contains("· bound"), "{}", screen(app));
    press(app, KeyCode::Enter);
    let Some(Dialog::New(form)) = &app.dialog else {
        panic!("enter opens a new session on the login");
    };
    assert_eq!((form.agent, form.field), (Agent::Claude, Field::Label));
}

#[test]
fn a_pane_that_starts_to_need_the_user_raises_one_alert_unless_the_user_watches_it() {
    let mut f = fixture();
    let app = &mut f.app;
    press(app, KeyCode::Enter);
    assert!(wait_for(app, 0, "PANE-READY"));
    ctrl(app, 'x');
    let see = |app: &mut App, state: PaneState| {
        write_status(app, 0, &hook_status(app, 0, "a", state, Utc::now()));
        app.refresh_status();
        app.track();
        app.take_alerts()
    };
    assert!(see(app, PaneState::Working).is_empty());
    assert_eq!(see(app, PaneState::NeedsApproval), ["Title a: needs you"]);
    assert!(see(app, PaneState::NeedsApproval).is_empty());
    assert!(see(app, PaneState::Working).is_empty());
    assert_eq!(see(app, PaneState::Idle), ["Title a: finished its turn"]);
    ctrl(app, 'x');
    assert_eq!(app.mode, Mode::Session);
    assert!(see(app, PaneState::Working).is_empty());
    assert!(
        see(app, PaneState::NeedsApproval).is_empty(),
        "the user looks at this pane"
    );
    ctrl(app, 'x');
    app.settings.notify = crate::app::settings::Notify::Off;
    assert!(see(app, PaneState::Working).is_empty());
    assert!(see(app, PaneState::Idle).is_empty());
}

#[test]
fn the_new_session_form_takes_the_login_of_its_folder_and_a_first_prompt() {
    let mut f = fixture();
    let app = &mut f.app;
    let folder = app.start_home.clone();
    app.state.toggle_folder_login("claude", &folder, "personal");
    press(app, KeyCode::Char('n'));
    let Some(Dialog::New(form)) = &app.dialog else {
        panic!("n opens the form");
    };
    assert_eq!(form.accounts[form.account], "personal");
    for _ in 0..6 {
        press(app, KeyCode::Tab);
    }
    app.paste("Fix the login test.\nShow the diff.");
    assert!(
        screen(app).contains("Fix the login test. Show the diff."),
        "{}",
        screen(app)
    );
    press(app, KeyCode::Enter);
    let launched = f.launched.lock().expect("lock");
    assert_eq!(launched.len(), 1);
    assert_eq!(
        (launched[0].account.as_str(), launched[0].prompt.as_deref()),
        ("personal", Some("Fix the login test. Show the diff."))
    );
}

#[test]
fn the_new_session_form_takes_a_finish_condition_and_keeps_the_session_going() {
    let mut f = fixture();
    let app = &mut f.app;
    press(app, KeyCode::Char('n'));
    let shown = screen(app);
    for part in [
        "Finish         none · a command that must pass before the session ends",
        "Keep going     [ ] until the proof is there   limit 5 tries · 2h in one turn",
    ] {
        assert!(shown.contains(part), "missing `{part}` in\n{shown}");
    }
    for _ in 0..7 {
        press(app, KeyCode::Tab);
    }
    app.paste("make check");
    press(app, KeyCode::Tab);
    press(app, KeyCode::Char(' '));
    let shown = screen(app);
    assert!(shown.contains("Finish         make check"), "{shown}");
    assert!(
        shown.contains("Keep going     [x] until the proof is there"),
        "{shown}"
    );
    press(app, KeyCode::Enter);
    {
        let launched = f.launched.lock().expect("lock");
        assert_eq!(launched.len(), 1);
        assert_eq!(launched[0].finish.as_deref(), Some("make check"));
        assert_eq!(launched[0].keep, Some((5, 7200)));
    }
    assert!(wait_for(app, 0, "PANE-READY"));
    ctrl(app, 'x');
    press(app, KeyCode::Char('n'));
    press(app, KeyCode::Enter);
    let launched = f.launched.lock().expect("lock");
    assert_eq!(
        (launched[1].finish.clone(), launched[1].keep),
        (None, None),
        "an empty form asks for neither"
    );
}

#[test]
fn a_branch_in_the_form_starts_the_session_in_a_worktree_of_its_own() {
    let mut f = fixture();
    let repo = tempfile::tempdir().expect("temp dir");
    let root = repo.path().canonicalize().expect("a real path");
    for args in [
        vec!["init", "-q", "-b", "main"],
        vec![
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "first",
        ],
    ] {
        let done = std::process::Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(&args)
            .output()
            .expect("git runs");
        assert!(done.status.success(), "{done:?}");
    }
    let app = &mut f.app;
    let fill = |app: &mut App| {
        press(app, KeyCode::Char('n'));
        if let Some(Dialog::New(form)) = app.dialog.as_mut() {
            form.start = dialog::Start::Picked(root.clone());
            form.branch = "feat-a".to_string();
        }
        press(app, KeyCode::Enter);
    };
    fill(app);
    let started: Vec<PathBuf> = f
        .launched
        .lock()
        .expect("lock")
        .iter()
        .map(|request| request.cwd.clone())
        .collect();
    assert_eq!(started, [root.join(".worktree/feat-a")]);
    assert!(started[0].join(".git").exists());
    ctrl(app, 'x');
    fill(app);
    assert!(
        app.notice
            .as_deref()
            .is_some_and(|notice| notice.contains("already there")),
        "{:?}",
        app.notice
    );
    assert!(matches!(app.dialog, Some(Dialog::New(_))));
    assert_eq!(f.launched.lock().expect("lock").len(), 1);
}

#[test]
fn g_makes_ceiba_type_the_continue_prompt_when_the_limit_of_a_session_resets() {
    let mut f = fixture();
    let dir = tempfile::tempdir().expect("temp dir");
    std::env::set_var("CEIBA_PROMPTS_DIR", dir.path());
    let app = &mut f.app;
    press(app, KeyCode::Enter);
    assert!(wait_for(app, 0, "PANE-READY"));
    ctrl(app, 'x');
    press(app, KeyCode::Char('g'));
    assert!(!app.panes[0].go_on, "{:?}", app.notice);
    let now = Utc::now();
    let mut status = hook_status(app, 0, "a", PaneState::Idle, now);
    status.limit = Some(crate::hook::LimitStatus {
        error: "rate_limit".to_string(),
        kind: Some("five_hour".to_string()),
        resets_at: Some(now.timestamp() + 3600),
        at: now.to_rfc3339(),
        ..crate::hook::LimitStatus::default()
    });
    write_status(app, 0, &status);
    app.refresh_status();
    app.track();
    press(app, KeyCode::Char('g'));
    assert!(app.panes[0].go_on, "{:?}", app.notice);
    assert!(
        screen(app).contains("Ceiba sends the continue prompt"),
        "{}",
        screen(app)
    );
    if let Some(limit) = status.limit.as_mut() {
        limit.resets_at = Some(now.timestamp() - 60);
    }
    write_status(app, 0, &status);
    app.refresh_status();
    app.track();
    assert!(!app.panes[0].go_on);
    assert!(wait_for(app, 0, "Continue where you left off."));
    assert!(
        app.notice
            .as_deref()
            .is_some_and(|notice| notice.contains("has reset")),
        "{:?}",
        app.notice
    );
    std::env::remove_var("CEIBA_PROMPTS_DIR");
}

#[test]
fn s_sends_a_saved_prompt_to_the_open_session_under_the_cursor() {
    let mut f = fixture();
    let dir = tempfile::tempdir().expect("temp dir");
    std::env::set_var("CEIBA_PROMPTS_DIR", dir.path());
    let app = &mut f.app;
    press(app, KeyCode::Char('s'));
    assert!(
        app.notice
            .as_deref()
            .is_some_and(|notice| notice.starts_with("No saved prompt")),
        "{:?}",
        app.notice
    );
    std::fs::write(dir.path().join("review.md"), "Review the last change.\n").expect("prompt");
    press(app, KeyCode::Enter);
    assert!(wait_for(app, 0, "PANE-READY"));
    ctrl(app, 'x');
    press(app, KeyCode::Char('s'));
    assert!(
        matches!(&app.dialog, Some(Dialog::Prompts { names, ids, .. }) if names == &["review"] && ids == &["a"]),
        "{:?}",
        app.dialog
    );
    assert!(
        screen(app).contains("Send a saved prompt"),
        "{}",
        screen(app)
    );
    press(app, KeyCode::Enter);
    assert!(app.dialog.is_none());
    assert_eq!(app.notice.as_deref(), Some("Sent `review` to 1 session."));
    assert!(wait_for(app, 0, "Review the last change."));
    std::env::remove_var("CEIBA_PROMPTS_DIR");
}

#[test]
fn f_in_the_accounts_dialog_binds_the_login_to_the_folder_and_a_second_f_takes_it_off() {
    let mut f = fixture();
    let app = &mut f.app;
    let folder = app.scope_folder();
    press(app, KeyCode::Char('u'));
    press(app, KeyCode::Char('f'));
    assert_eq!(app.state.login_for("claude", &folder), Some("work"));
    assert!(
        screen(app).contains("new sessions in this folder"),
        "{}",
        screen(app)
    );
    press(app, KeyCode::Char('f'));
    assert_eq!(app.state.login_for("claude", &folder), None);
}

#[test]
fn the_folder_of_a_login_follows_its_rename_and_goes_when_the_login_is_forgotten() {
    let mut f = fixture();
    let app = &mut f.app;
    let folder = app.scope_folder();
    app.sources
        .add_account(Agent::Claude, "old")
        .expect("added");
    press(app, KeyCode::Char('u'));
    press(app, KeyCode::Char('j'));
    press(app, KeyCode::Char('f'));
    assert_eq!(app.state.login_for("claude", &folder), Some("old"));
    press(app, KeyCode::Char('r'));
    for _ in 0.."old".len() {
        press(app, KeyCode::Backspace);
    }
    for c in "side".chars() {
        press(app, KeyCode::Char(c));
    }
    press(app, KeyCode::Enter);
    assert_eq!(app.sources.account_rows()[1].name, "side");
    assert_eq!(app.state.login_for("claude", &folder), Some("side"));
    press(app, KeyCode::Char('x'));
    press(app, KeyCode::Char('x'));
    assert_eq!(app.sources.account_rows().len(), 1);
    assert_eq!(app.state.login_for("claude", &folder), None);
}

#[test]
fn catch_up_sends_the_prompt_to_an_open_session_only() {
    let mut f = fixture();
    let dir = tempfile::tempdir().expect("temp dir");
    std::env::set_var("CEIBA_PROMPTS_DIR", dir.path());
    let app = &mut f.app;
    press(app, KeyCode::Char('c'));
    assert!(app
        .notice
        .as_deref()
        .is_some_and(|notice| notice.contains("open session")));
    press(app, KeyCode::Enter);
    assert!(wait_for(app, 0, "PANE-READY"));
    ctrl(app, 'x');
    press(app, KeyCode::Char('c'));
    assert!(
        app.notice
            .as_deref()
            .is_some_and(|notice| notice.starts_with("Catch-up sent")),
        "{:?}",
        app.notice
    );
    assert!(wait_for(app, 0, "I was away for a while"));
    assert!(dir.path().join("catchup.md").is_file());
    std::env::remove_var("CEIBA_PROMPTS_DIR");
}

#[test]
fn a_pane_on_older_rules_says_that_they_are_pending_and_f_opens_it_again_at_once() {
    let mut f = fixture();
    *f.rules.lock().expect("lock") = Some("aaaa".to_string());
    let app = &mut f.app;
    app.rescan();
    press(app, KeyCode::Enter);
    assert!(wait_for(app, 0, "PANE-READY"));
    assert!(!screen(app).contains("rules pending"), "{}", screen(app));
    *f.rules.lock().expect("lock") = Some("bbbb".to_string());
    app.rescan();
    assert!(
        screen(app).contains("rules pending · they change at the next prompt"),
        "{}",
        screen(app)
    );
    ctrl(app, 'x');
    assert!(!screen(app).contains("rules changed"), "{}", screen(app));
    press(app, KeyCode::Char('f'));
    assert_eq!((app.panes.len(), app.mode), (1, Mode::Session));
    assert!(wait_for(app, 0, "PANE-READY"));
    let resumed: Vec<Option<String>> = f
        .launched
        .lock()
        .expect("lock")
        .iter()
        .map(|request| request.resume.clone())
        .collect();
    assert_eq!(resumed, [Some("a".to_string()), Some("a".to_string())]);
    assert!(!screen(app).contains("rules pending"), "{}", screen(app));
    ctrl(app, 'x');
    press(app, KeyCode::Char('f'));
    assert!(
        app.notice
            .as_deref()
            .is_some_and(|notice| notice.contains("already")),
        "{:?}",
        app.notice
    );
    assert_eq!(f.launched.lock().expect("lock").len(), 2);
}

#[test]
fn a_pane_whose_hooks_ask_for_a_new_launch_shows_rules_changed_and_f_opens_it_again() {
    let mut f = fixture();
    let app = &mut f.app;
    press(app, KeyCode::Enter);
    assert!(wait_for(app, 0, "PANE-READY"));
    let status = PaneStatus {
        rules_reopen: true,
        ..hook_status(app, 0, "a", PaneState::Idle, Utc::now())
    };
    write_status(app, 0, &status);
    app.refresh_status();
    assert!(
        screen(app).contains("rules changed · f in the list opens it again"),
        "{}",
        screen(app)
    );
    ctrl(app, 'x');
    assert!(screen(app).contains("rules changed"), "{}", screen(app));
    press(app, KeyCode::Char('f'));
    assert_eq!(f.launched.lock().expect("lock").len(), 2);
    assert!(wait_for(app, 0, "PANE-READY"));
    assert!(!screen(app).contains("rules changed"), "{}", screen(app));
}

#[test]
fn the_rules_of_a_closed_session_come_from_its_flow_file() {
    use ceiba_rules::flow::{FlowState, Kind, Record};
    let mut f = fixture();
    let app = &mut f.app;
    let mut flow = FlowState {
        flow: Some("bug-fix".to_string()),
        evidence: vec![Record {
            seq: 1,
            kind: Kind::Read,
            summary: "read the playbook".to_string(),
            at: "2026-11-22T10:00:00".to_string(),
            groups: Vec::new(),
            outcome: ceiba_rules::event::Outcome::default(),
            path: Some("/rules/playbooks/bug-fix.md".to_string()),
            doc: false,
            other: false,
            rel: None,
            tail: None,
            run: None,
        }],
        ..FlowState::default()
    };
    flow.note_refusal(
        ceiba_rules::flow::Refused {
            rule: "no-force-push".to_string(),
            subject: "git push --force".to_string(),
            at: "2026-11-22T10:01:00".to_string(),
            ..Default::default()
        },
        20,
    );
    let dir = crate::hook::session_dir(&app.home, Agent::Claude, "a");
    std::fs::create_dir_all(&dir).expect("folder");
    std::fs::write(
        dir.join("flow.json"),
        serde_json::to_vec(&flow).expect("json"),
    )
    .expect("flow");
    press(app, KeyCode::Char('p'));
    let shown = screen(app);
    for part in [
        "Playbook   bug-fix   read at",
        "› reproduce",
        "· verify",
        "bug-fix",
        "Gate       has not refused",
        "Goal check has not asked",
        "Guards     denied 1   no-force-push   git push --force",
    ] {
        assert!(shown.contains(part), "missing `{part}` in\n{shown}");
    }
    assert!(!shown.contains("Goal       "), "{shown}");
    press(app, KeyCode::Esc);
    flow.turn = 1;
    flow.note_goal("stop retries after a failed payment", "2026-11-22T10:02:00");
    flow.turn = 2;
    flow.note_goal("an older line of turn 2", "2026-11-22T10:03:00");
    flow.note_goal("limit payment retries to 3", "2026-11-22T10:04:00");
    flow.note_refusal(
        ceiba_rules::flow::Refused {
            rule: crate::hook::GOAL_RULE.to_string(),
            subject: "first code edit of the turn".to_string(),
            at: "2026-11-22T10:42:00".to_string(),
            ..Default::default()
        },
        20,
    );
    flow.goal_asked = Some(ceiba_rules::flow::GoalAsked {
        turn: 1,
        at: "2026-11-22T10:42:00".to_string(),
        before_edit: true,
    });
    std::fs::write(
        dir.join("flow.json"),
        serde_json::to_vec(&flow).expect("json"),
    )
    .expect("flow");
    press(app, KeyCode::Char('p'));
    let shown = screen(app);
    for part in [
        "Goal       turn 2 · limit payment retries to 3",
        "           turn 1 · stop retries after a failed payment",
        "Goal check asked once  2026-11-22T10:42:00 · turn 1 had no Goal line before the first code edit",
        "Guards     denied 1   no-force-push   git push --force",
    ] {
        assert!(shown.contains(part), "missing `{part}` in\n{shown}");
    }
    assert!(
        !shown.contains("an older line") && !shown.contains("ceiba-goal"),
        "{shown}"
    );
    let goal = shown.find("Goal       turn 2").expect("the goal rows");
    let gate = shown.find("Gate       ").expect("the gate row");
    let check = shown.find("Goal check").expect("the goal check row");
    assert!(goal < gate && gate < check, "{shown}");
}

#[test]
fn a_pane_that_wants_a_verifier_gets_one_of_the_other_cli_and_hears_the_verdict() {
    use crate::hook::{status_path, PaneState, PaneStatus, VerdictView};
    use ceiba_rules::event::Outcome;
    use ceiba_rules::flow::{FlowState, Kind, Record, Verdict};
    let mut f = fixture();
    let app = &mut f.app;
    press(app, KeyCode::Enter);
    assert!(wait_for(app, 0, "PANE-READY"));
    let home = app.home.clone();
    let write_status = |pane: &str, status: &PaneStatus| {
        let path = status_path(&home, pane);
        std::fs::create_dir_all(path.parent().expect("folder")).expect("folder");
        std::fs::write(path, serde_json::to_vec(status).expect("json")).expect("status");
    };
    let command = Record {
        seq: 3,
        kind: Kind::Command,
        summary: "cargo test --all · passed".to_string(),
        at: "10:57".to_string(),
        groups: vec!["test".to_string()],
        outcome: Outcome::Passed,
        path: None,
        doc: false,
        other: false,
        rel: None,
        tail: None,
        run: None,
    };
    let mut flow = FlowState {
        evidence: vec![command],
        first_edit_seq: 2,
        last_edit_seq: 2,
        verify_wanted: Some(2),
        ..FlowState::default()
    };
    let dir = crate::hook::session_dir(&home, Agent::Claude, "a");
    std::fs::create_dir_all(&dir).expect("folder");
    let write_flow = |flow: &FlowState| {
        std::fs::write(
            dir.join("flow.json"),
            serde_json::to_vec(flow).expect("json"),
        )
        .expect("flow");
    };
    write_flow(&flow);
    let source = app.panes[0].pane.clone();
    let mut status = PaneStatus {
        session_id: "a".to_string(),
        cli: "claude".to_string(),
        cwd: std::env::temp_dir().to_string_lossy().into_owned(),
        state: PaneState::Idle,
        verify_wanted: true,
        ..PaneStatus::default()
    };
    write_status(&source, &status);
    app.refresh_status();
    let request = f
        .launched
        .lock()
        .expect("lock")
        .last()
        .cloned()
        .expect("a launch");
    assert_eq!(request.agent, Agent::Codex);
    assert_eq!(request.verifies.as_deref(), Some("claude:a"));
    let prompt = request.prompt.expect("a prompt");
    assert!(
        prompt.contains("Change no file.") && prompt.contains("- cargo test --all"),
        "{prompt}"
    );
    assert_eq!(
        (app.panes.len(), app.current, app.verifiers.len()),
        (2, 0, 1)
    );
    assert!(
        app.notice
            .as_deref()
            .is_some_and(|notice| notice.contains("verifies")),
        "{:?}",
        app.notice
    );
    app.refresh_status();
    assert_eq!(app.panes.len(), 2, "one verifier for one wish");
    let verifier = app.panes[1].pane.clone();
    let working = PaneStatus {
        session_id: "v".to_string(),
        cli: "codex".to_string(),
        state: PaneState::Working,
        ..PaneStatus::default()
    };
    write_status(
        &verifier,
        &PaneStatus {
            state: PaneState::Idle,
            ..working.clone()
        },
    );
    app.refresh_status();
    assert!(
        !app.verifiers[0].worked && !app.verifiers[0].ended,
        "a verifier that waits for its first turn has not ended"
    );
    flow.verify_wanted = None;
    flow.verdict = Some(Verdict {
        by: "codex".to_string(),
        at: "10:59".to_string(),
        passed: true,
        edit_seq: 2,
        commands: vec!["cargo test --all".to_string()],
        missing: Vec::new(),
        ..Verdict::default()
    });
    write_flow(&flow);
    status.verify_wanted = false;
    status.verdict = Some(VerdictView {
        by: "codex".to_string(),
        passed: true,
        at: "10:59".to_string(),
    });
    write_status(&source, &status);
    write_status(
        &verifier,
        &PaneStatus {
            state: PaneState::Idle,
            ..working
        },
    );
    app.refresh_status();
    assert!(app.verifiers.is_empty());
    assert!(wait_for(
        app,
        0,
        "the verifier (codex) ran the proof of this session again and it passed: cargo test --all"
    ));
    ctrl(app, 'x');
    let shown = screen(app);
    assert!(shown.contains("✓ verified · codex"), "{shown}");
    press(app, KeyCode::Char('p'));
    let shown = screen(app);
    assert!(
        shown.contains("Verifier   ✓ codex · passed again  10:59 · cargo test --all"),
        "{shown}"
    );
}

#[test]
fn the_pull_requests_of_the_folder_stand_on_top_in_merge_order_with_their_verdicts() {
    use super::pulls::{Checks, PullRow, PullVerdict};
    let mut f = fixture();
    let app = &mut f.app;
    let row = |order: usize,
               number: u64,
               branch: &str,
               base: &str,
               verdict: PullVerdict,
               checks: Checks,
               next: &str,
               session: Option<&str>| PullRow {
        order,
        number,
        branch: branch.to_string(),
        base: base.to_string(),
        verdict,
        checks,
        next: next.to_string(),
        session: session.map(str::to_string),
    };
    let by = || "codex".to_string();
    app.pulls = vec![
        row(
            1,
            412,
            "retry-limit",
            "main",
            PullVerdict::Verified(by()),
            Checks::Pass,
            "ready to merge",
            Some("a"),
        ),
        row(
            2,
            413,
            "retry-metrics",
            "#412",
            PullVerdict::Cleared,
            Checks::Pass,
            "the branch changed · verdict cleared",
            None,
        ),
        row(
            3,
            414,
            "retry-dashboard",
            "#413",
            PullVerdict::Waiting(413),
            Checks::Running,
            "",
            None,
        ),
        row(
            4,
            415,
            "refund-export",
            "main",
            PullVerdict::NotVerified(by()),
            Checks::Fail,
            "checks fail",
            None,
        ),
    ];
    app.relist();
    let shown = screen(app);
    let rows: Vec<&str> = shown.lines().collect();
    let head = rows
        .iter()
        .position(|row| row.contains("pull requests 4"))
        .expect("the head");
    assert!(rows[head].contains("1 verified · 1 waiting"), "{shown}");
    for (offset, parts) in [
        (
            1,
            [
                "1 #412",
                "retry-limit",
                "base main",
                "checks pass",
                "✓ verified · codex",
                "ready to merge",
            ],
        ),
        (
            2,
            [
                "2 #413",
                "retry-metrics",
                "base #412",
                "checks pass",
                "verdict cleared",
                "the branch changed",
            ],
        ),
        (
            3,
            [
                "3 #414",
                "retry-dashboard",
                "base #413",
                "checks run",
                "waiting for #413",
                "",
            ],
        ),
        (
            4,
            [
                "4 #415",
                "refund-export",
                "base main",
                "checks fail",
                "✗ not verified · codex",
                "checks fail",
            ],
        ),
    ] {
        for part in parts {
            assert!(
                rows[head + offset].contains(part),
                "missing `{part}` in row {offset}\n{shown}"
            );
        }
    }
    assert!(
        rows[head + 5].contains("recent"),
        "the sessions follow\n{shown}"
    );
    app.selected = app
        .listing
        .lines
        .iter()
        .position(|line| matches!(line, Line::Pull(row) if row.number == 413))
        .expect("the pull request line");
    press(app, KeyCode::Enter);
    assert!(
        app.notice
            .as_deref()
            .is_some_and(|notice| notice.contains("#413")),
        "{:?}",
        app.notice
    );
    app.selected -= 1;
    press(app, KeyCode::Enter);
    assert!(
        wait_for(app, 0, "PANE-READY"),
        "enter on a pull request opens the session that made it"
    );
    assert_eq!(app.panes[0].session_id.as_deref(), Some("a"));
}

#[test]
fn m_counts_the_refusals_of_every_session_by_rule() {
    use ceiba_rules::flow::{FlowState, Refused};
    let mut f = fixture();
    let app = &mut f.app;
    let ago = |hours: i64| (Utc::now() - chrono::Duration::hours(hours)).to_rfc3339();
    let put = |agent: Agent, id: &str, refusals: &[(&str, &str, i64)]| {
        let mut flow = FlowState::default();
        for (rule, subject, hours) in refusals {
            flow.note_refusal(
                Refused {
                    rule: rule.to_string(),
                    subject: subject.to_string(),
                    at: ago(*hours),
                    ..Default::default()
                },
                20,
            );
        }
        let dir = crate::hook::session_dir(&app.home, agent, id);
        std::fs::create_dir_all(&dir).expect("folder");
        std::fs::write(
            dir.join("flow.json"),
            serde_json::to_vec(&flow).expect("json"),
        )
        .expect("flow");
    };
    put(
        Agent::Claude,
        "a",
        &[
            ("unjudged-shell", "for p in a b; do $p x; done", 30),
            ("unjudged-shell", "$TOOL --version", 5),
            ("no-force-push", "git push --force", 24 * 10),
        ],
    );
    put(
        Agent::Codex,
        "b",
        &[
            ("unjudged-shell", "$CMD run", 2),
            ("flow:bug-fix", "end of turn", 3),
        ],
    );
    press(app, KeyCode::Char('m'));
    let shown = screen(app);
    for part in [
        "Repeated refusals · the last 7 days",
        "3×     unjudged-shell",
        "$CMD run",
        "1×     flow:bug-fix",
        "The same refusal 2 times or more is a candidate for an automatic check",
    ] {
        assert!(shown.contains(part), "missing `{part}` in\n{shown}");
    }
    assert!(
        !shown.contains("no-force-push"),
        "an older refusal is left out\n{shown}"
    );
    let Some(Dialog::Repeated { rows, .. }) = &app.dialog else {
        panic!("m opens the dialog");
    };
    assert_eq!(
        (rows[0].times, rows[0].sessions.clone()),
        (3, vec!["b".to_string(), "a".to_string()])
    );
    press(app, KeyCode::Char('w'));
    let shown = screen(app);
    assert!(
        shown.contains("Repeated refusals · all sessions")
            && shown.contains("1×     no-force-push"),
        "{shown}"
    );
    press(app, KeyCode::Enter);
    assert!(app.dialog.is_none());
    assert_eq!(
        app.selected_row().map(|row| row.id.clone()).as_deref(),
        Some("b"),
        "the cursor goes to the newest session of the rule"
    );
}

#[test]
fn y_shows_what_a_session_did_and_what_proves_it() {
    use ceiba_rules::event::Outcome;
    use ceiba_rules::flow::{FlowState, Kind, Record, Refused};
    let mut f = fixture();
    let app = &mut f.app;
    let record = |seq: u64, kind: Kind, summary: &str, at: &str, outcome: Outcome| Record {
        seq,
        kind,
        summary: summary.to_string(),
        at: at.to_string(),
        groups: if kind == Kind::Command {
            vec!["test".to_string()]
        } else {
            Vec::new()
        },
        outcome,
        path: (kind == Kind::Edit).then(|| summary.to_string()),
        doc: Path::new(summary)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("md")),
        other: false,
        rel: None,
        tail: (outcome == Outcome::Passed)
            .then(|| "test result: ok. 214 passed; 0 failed".to_string()),
        run: None,
    };
    let mut flow = FlowState {
        evidence: vec![
            record(
                1,
                Kind::Prompt,
                "a prompt from the user",
                "10:30",
                Outcome::Unknown,
            ),
            record(
                2,
                Kind::Command,
                "cargo test retry · failed",
                "10:31",
                Outcome::Failed,
            ),
            record(
                3,
                Kind::Edit,
                "/w/app/src/billing/retry.rs",
                "10:40",
                Outcome::Unknown,
            ),
            record(
                4,
                Kind::Edit,
                "/w/app/tests/retry_test.rs",
                "10:45",
                Outcome::Unknown,
            ),
            record(
                5,
                Kind::Edit,
                "/w/app/src/billing/retry.rs",
                "10:52",
                Outcome::Unknown,
            ),
            record(6, Kind::Edit, "/w/app/README.md", "10:53", Outcome::Unknown),
            record(
                7,
                Kind::Command,
                "cargo test --all · passed",
                "10:57",
                Outcome::Passed,
            ),
        ],
        first_edit_seq: 3,
        last_edit_seq: 5,
        ..FlowState::default()
    };
    flow.note_refusal(
        Refused {
            rule: "no-force-push".to_string(),
            subject: "git push --force".to_string(),
            at: "10:35".to_string(),
            ..Default::default()
        },
        20,
    );
    let dir = crate::hook::session_dir(&app.home, Agent::Claude, "a");
    std::fs::create_dir_all(&dir).expect("folder");
    std::fs::write(
        dir.join("flow.json"),
        serde_json::to_vec(&flow).expect("json"),
    )
    .expect("flow");
    press(app, KeyCode::Char('y'));
    let shown = screen(app);
    for part in [
        "Evidence · Title a",
        "Did        edited app/README.md   1 edit · last 10:53 · a document",
        "           edited billing/retry.rs   2 edits · last 10:52",
        "           edited tests/retry_test.rs   1 edit · last 10:45",
        "Passed     ✓ cargo test --all   10:57 · after the last edit",
        "! a test file was edited in the turn of this pass: tests/retry_test.rs",
        "Output     test result: ok. 214 passed; 0 failed",
        "Refused    1   no-force-push   git push --force   10:35",
        "p  rules",
    ] {
        assert!(shown.contains(part), "missing `{part}` in\n{shown}");
    }
    assert!(!shown.contains("the newest run failed"), "{shown}");
    press(app, KeyCode::Char('p'));
    assert!(screen(app).contains("Rules · Title a"));
    press(app, KeyCode::Esc);
    flow.evidence.push(record(
        8,
        Kind::Command,
        "cargo test --all · failed",
        "11:02",
        Outcome::Failed,
    ));
    std::fs::write(
        dir.join("flow.json"),
        serde_json::to_vec(&flow).expect("json"),
    )
    .expect("flow");
    press(app, KeyCode::Char('y'));
    let shown = screen(app);
    assert!(
        shown.contains("✗ cargo test --all   11:02 · after the last edit · the newest run failed"),
        "{shown}"
    );
    press(app, KeyCode::Esc);
    assert!(app.dialog.is_none());
}

#[test]
fn the_gate_of_a_codex_session_says_no_live_run_checked_it() {
    use ceiba_rules::flow::FlowState;
    let mut f = fixture();
    let app = &mut f.app;
    let flow = FlowState {
        flow: Some("bug-fix".to_string()),
        ..FlowState::default()
    };
    for (agent, id) in [(Agent::Codex, "b"), (Agent::Claude, "a")] {
        let dir = crate::hook::session_dir(&app.home, agent, id);
        std::fs::create_dir_all(&dir).expect("folder");
        std::fs::write(
            dir.join("flow.json"),
            serde_json::to_vec(&flow).expect("json"),
        )
        .expect("flow");
    }
    let codex = super::dialog::rules_view(app, "b");
    assert!(
        codex.gate.2.ends_with("not checked on Codex"),
        "{:?}",
        codex.gate
    );
    let claude = super::dialog::rules_view(app, "a");
    assert!(!claude.gate.2.contains("Codex"), "{:?}", claude.gate);
}

#[test]
fn the_first_screen_opens_the_folder_the_user_chooses() {
    let mut f = fixture();
    let app = &mut f.app;
    app.started_in = Some(PathBuf::from("/w/start"));
    app.welcome();
    let shown = screen(app);
    assert!(
        shown.contains("▸ everything")
            && shown.contains("/w/start")
            && shown.contains("Found on this machine"),
        "{shown}"
    );
    press(app, KeyCode::Down);
    press(app, KeyCode::Down);
    press(app, KeyCode::Down);
    press(app, KeyCode::Enter);
    assert!(app.dialog.is_none());
    assert_eq!(app.folder, Some(std::env::temp_dir()));
    app.welcome();
    press(app, KeyCode::Down);
    press(app, KeyCode::Enter);
    assert_eq!(app.folder, Some(PathBuf::from("/w/start")));
    app.welcome();
    press(app, KeyCode::Enter);
    assert_eq!(
        app.folder, None,
        "enter on the first row shows every workspace"
    );
}

#[test]
fn the_first_screen_shows_what_ceiba_found_and_q_quits() {
    let mut f = fixture();
    let app = &mut f.app;
    app.welcome();
    let shown = screen(app);
    assert!(
        shown.contains("sessions and rules for your AI CLIs")
            && shown.contains("Found on this machine")
            && shown.contains("claude")
            && shown.contains("Usage right now")
            && !shown.contains("MindPlayer"),
        "{shown}"
    );
    press(app, KeyCode::Char('i'));
    assert!(app.notice.is_none() && app.dialog.is_some());
    press(app, KeyCode::Char('q'));
    assert!(app.quit);
}

#[test]
fn opening_a_session_of_a_topic_sends_the_new_work_of_its_peers_once() {
    let mut f = fixture();
    let peer = f.dir.path().join("b.jsonl");
    std::fs::write(&peer, "{\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"PEER-WORK-CHARLIE\"}]}}\n").expect("transcript");
    let app = &mut f.app;
    if let Some(session) = app.sessions.iter_mut().find(|session| session.id == "b") {
        session.file = peer;
    }
    app.change_state(|state| {
        super::assign_topic(state, "a", "payments");
        super::assign_topic(state, "b", "payments");
    });
    let index = app
        .listing
        .lines
        .iter()
        .position(|line| matches!(line, Line::Session(row) if row.id == "a"))
        .expect("row a");
    app.selected = index;
    press(app, KeyCode::Enter);
    let pending = app.panes[0]
        .pending
        .as_ref()
        .expect("the sync waits for the pane");
    let text = String::from_utf8_lossy(&pending.bytes).to_string();
    assert!(
        text.contains("payments") && text.contains("PEER-WORK-CHARLIE"),
        "{text}"
    );
    app.panes[0].started -= Duration::from_secs(10);
    app.refresh_status();
    assert!(wait_for(app, 0, "PEER-WORK-CHARLIE"));
    assert!(app.state.sync_mark("a", "b") > 0);
    ctrl(app, 'q');
    press(app, KeyCode::Enter);
    assert!(app.panes[0].pending.is_none(), "nothing new, nothing sent");
}

#[test]
fn the_topic_dialog_turns_context_sync_off_and_on() {
    let mut f = fixture();
    let app = &mut f.app;
    press(app, KeyCode::Char('t'));
    for c in "payments".chars() {
        press(app, KeyCode::Char(c));
    }
    press(app, KeyCode::Enter);
    let topic = app.state.category_of("a").expect("in a topic").to_string();
    assert!(app.state.category_auto_sync(&topic));
    app.selected = 1;
    press(app, KeyCode::Char('t'));
    assert!(screen(app).contains("(•) payments"), "{}", screen(app));
    press(app, KeyCode::Char(' '));
    assert!(screen(app).contains("[ ] keep the sessions of this topic in sync"));
    press(app, KeyCode::Enter);
    assert!(!app.state.category_auto_sync(&topic));
}

#[test]
fn the_mouse_picks_rows_scrolls_panes_and_copies_a_dragged_selection() {
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    let mut f = fixture();
    let app = &mut f.app;
    app.resize(140, 30);
    classic(app);
    let at = |kind, column, row| MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::NONE,
    };
    app.mouse(at(MouseEventKind::ScrollDown, 10, 5));
    assert_eq!(app.selected_row().map(|row| row.id.as_str()), Some("b"));
    app.mouse(at(MouseEventKind::Down(MouseButton::Left), 10, 4));
    assert_eq!(app.selected_row().map(|row| row.id.as_str()), Some("a"));
    press(app, KeyCode::Enter);
    assert!(wait_for(app, 0, "PANE-READY"));
    app.mouse(at(MouseEventKind::Down(MouseButton::Left), 0, 4));
    app.mouse(at(MouseEventKind::Drag(MouseButton::Left), 9, 4));
    let copied = app.mouse(at(MouseEventKind::Up(MouseButton::Left), 9, 4));
    assert_eq!(copied.as_deref(), Some("PANE-READY"));
    assert!(app
        .notice
        .as_deref()
        .is_some_and(|notice| notice.starts_with("Copied 10")));
}

/// The top-left corner of the dialog whose top edge carries `title`, or of the untitled box when `title` is empty.
fn dialog_corner(shown: &str, title: &str) -> (usize, usize) {
    let edge = if title.is_empty() {
        "╭──".to_string()
    } else {
        format!("╭─ {title} ")
    };
    shown
        .lines()
        .enumerate()
        .find_map(|(y, line)| line.find(&edge).map(|at| (line[..at].chars().count(), y)))
        .unwrap_or_else(|| panic!("no dialog `{title}` in\n{shown}"))
}

/// The text at column `x` of line `y`.
fn text_at(shown: &str, x: usize, y: usize) -> String {
    shown
        .lines()
        .nth(y)
        .map(|line| line.chars().skip(x).collect())
        .unwrap_or_default()
}

/// Every dialog puts its parts where the prototype (`docs/report/assets/ceiba-ui-options/prototype.html`) puts them.
#[test]
fn every_dialog_puts_its_parts_where_the_prototype_does() {
    let mut f = fixture();
    let app = &mut f.app;
    let check = |app: &App, title: &str, parts: &[(usize, usize, &str)]| {
        let shown = screen(app);
        let (x, y) = dialog_corner(&shown, title);
        for (dx, dy, want) in parts {
            let got = text_at(&shown, x + dx, y + dy);
            assert!(
                got.starts_with(want),
                "`{title}` wants `{want}` at ({dx}, {dy}) and has `{got}`\n{shown}"
            );
        }
    };
    press(app, KeyCode::Char('n'));
    check(
        app,
        "New session",
        &[
            (3, 2, "CLI"),
            (18, 2, "(•) Claude Code   ( ) Codex"),
            (3, 4, "Account"),
            (18, 4, "(•) work"),
            (3, 7, "Folder"),
            (3, 9, "Permissions"),
            (18, 9, "(•) CLI default"),
            (42, 9, "asks the way your CLI is set up"),
        ],
    );
    press(app, KeyCode::Esc);
    press(app, KeyCode::Char('p'));
    check(
        app,
        "Rules · Title a",
        &[(3, 2, "Packs"), (3, 4, "Playbook"), (3, 6, "Flow")],
    );
    press(app, KeyCode::Esc);
    press(app, KeyCode::Char('u'));
    check(
        app,
        "Accounts and usage",
        &[(
            3,
            2,
            "ACCOUNT               PLAN       5 HOURS                        WEEK",
        )],
    );
    press(app, KeyCode::Char('a'));
    check(
        app,
        "Add a login",
        &[
            (3, 2, "CLI"),
            (16, 2, "(•) Claude Code"),
            (3, 4, "Name"),
            (3, 6, "Home"),
            (3, 8, "Ceiba opens a pane for the sign-in."),
        ],
    );
    press(app, KeyCode::Esc);
    press(app, KeyCode::Esc);
    press(app, KeyCode::Char('/'));
    press(app, KeyCode::Char('t'));
    check(app, "Find", &[(2, 2, "╭"), (4, 3, "/ t"), (3, 6, "▸ ")]);
    press(app, KeyCode::Esc);
    press(app, KeyCode::Char('t'));
    check(
        app,
        "Topic",
        &[
            (3, 2, "Title a"),
            (3, 5, "(•) no topic"),
            (3, 6, "( ) new topic"),
        ],
    );
    press(app, KeyCode::Esc);
    press(app, KeyCode::Char('h'));
    check(
        app,
        "Hand off",
        &[
            (3, 2, "Title a"),
            (3, 5, "To"),
            (16, 5, "( ) Claude Code   (•) Codex"),
            (3, 7, "Account"),
            (3, 9, "Carries"),
            (3, 10, "Rules"),
        ],
    );
    press(app, KeyCode::Esc);
    press(app, KeyCode::Char('x'));
    check(
        app,
        "Close and archive",
        &[
            (3, 2, "Title a"),
            (3, 5, "The pane closes and the session leaves this list."),
        ],
    );
    press(app, KeyCode::Esc);
    app.welcome();
    check(
        app,
        "",
        &[
            (34, 2, " ceiba "),
            (4, 5, "Found on this machine"),
            (4, 10, "Open"),
        ],
    );
}

fn pane_size(app: &App, index: usize) -> (u16, u16) {
    app.panes[index]
        .pty
        .parser()
        .lock()
        .map(|parser| parser.screen().size())
        .unwrap_or_default()
}

fn write_status(app: &App, index: usize, status: &PaneStatus) {
    let path = status_path(&app.home, &app.panes[index].pane);
    std::fs::create_dir_all(path.parent().expect("folder")).expect("folder");
    std::fs::write(&path, serde_json::to_vec(status).expect("json")).expect("status");
}

fn hook_status(
    app: &App,
    index: usize,
    id: &str,
    state: PaneState,
    at: DateTime<Utc>,
) -> PaneStatus {
    PaneStatus {
        pane: app.panes[index].pane.clone(),
        cli: app.panes[index].agent.as_str().to_string(),
        session_id: id.to_string(),
        state,
        started_at: at.to_rfc3339(),
        updated_at: at.to_rfc3339(),
        ..PaneStatus::default()
    }
}

#[test]
fn the_navigator_stands_right_by_default_and_o_moves_it_and_saves_the_choice() {
    let mut f = fixture();
    let app = &mut f.app;
    app.resize(140, 30);
    press(app, KeyCode::Enter);
    assert!(wait_for(app, 0, "PANE-READY"));
    let shown = screen(app);
    let lines: Vec<&str> = shown.lines().collect();
    assert!(
        lines[0].ends_with("│  ceiba  v0.0.1             "),
        "{shown}"
    );
    assert!(lines[2].contains("│ ▸1 ○ Title a"), "{shown}");
    assert!(lines[3].contains("idle · claude · work"), "{shown}");
    assert!(
        lines[28].ends_with("│  ctrl-x  list              "),
        "{shown}"
    );
    assert!(
        lines[29].starts_with("  ctrl-x  list    tab  next pane"),
        "{shown}"
    );
    assert_eq!(
        pane_size(app, 0),
        (23, 109),
        "the pane sits beside the navigator, above the usage block"
    );
    assert!(lines[27].starts_with("── usage ──"), "{shown}");
    assert!(lines[28].starts_with("  claude  work"), "{shown}");
    ctrl(app, 'x');
    press(app, KeyCode::Char('o'));
    let dialog = screen(app);
    for part in [
        "Screen",
        "Navigator",
        "(•) right",
        "( ) left",
        "(•) R3",
        "(•) on",
        "(•) reverse",
        "Saved in",
    ] {
        assert!(dialog.contains(part), "missing {part}\n{dialog}");
    }
    press(app, KeyCode::Right);
    press(app, KeyCode::Tab);
    press(app, KeyCode::Right);
    assert!(screen(app).contains("(•) left") && screen(app).contains("(•) N2"));
    press(app, KeyCode::Enter);
    assert!(app.dialog.is_none());
    assert_eq!(
        app.settings.navigator,
        crate::app::settings::Navigator::Left
    );
    let saved = std::fs::read_to_string(crate::app::settings::path(&app.home)).expect("saved");
    assert!(
        saved.contains("navigator = \"left\"") && saved.contains("pane = \"n2\""),
        "{saved}"
    );
    assert_eq!(
        pane_size(app, 0),
        (23, 111),
        "the pane got its new size once"
    );
    ctrl(app, 'x');
    let left = screen(app);
    assert!(
        left.lines()
            .nth(2)
            .unwrap_or("")
            .starts_with(" ▸1 ○ Title a"),
        "{left}"
    );
    press(app, KeyCode::Esc);
    ctrl(app, 'x');
    press(app, KeyCode::Char('o'));
    press(app, KeyCode::Right);
    press(app, KeyCode::Esc);
    assert_eq!(
        app.settings.navigator,
        crate::app::settings::Navigator::Left,
        "esc keeps the saved choice"
    );
}

#[test]
fn a_request_blinks_until_the_user_looks_at_its_pane_and_a_new_one_blinks_again() {
    let mut f = fixture();
    let app = &mut f.app;
    app.resize(140, 30);
    press(app, KeyCode::Char('v'));
    press(app, KeyCode::Char(' '));
    press(app, KeyCode::Down);
    press(app, KeyCode::Char(' '));
    press(app, KeyCode::Enter);
    assert_eq!((app.panes.len(), app.current), (2, 0));
    let asked = Utc::now();
    let mut status = hook_status(app, 1, "b", PaneState::NeedsApproval, asked);
    status.asking = Some("git push".to_string());
    write_status(app, 1, &status);
    app.refresh_status();
    app.track();
    let tabs = app.tabs();
    assert_eq!(tabs[1].state, RowState::NeedsYou);
    assert!(tabs[1].fresh_request, "pane 2 has not been looked at");
    let shown = screen(app);
    assert!(
        shown.contains("needs you · git push") && shown.contains("! 1 needs you"),
        "{shown}"
    );
    press(app, KeyCode::Tab);
    app.track();
    assert!(
        !app.tabs()[1].fresh_request,
        "looking at the pane stops the blink"
    );
    press(app, KeyCode::Tab);
    app.track();
    assert!(!app.tabs()[1].fresh_request, "a seen request stays still");
    let mut again = hook_status(
        app,
        1,
        "b",
        PaneState::NeedsApproval,
        asked + chrono::Duration::seconds(5),
    );
    again.asking = Some("git push".to_string());
    write_status(app, 1, &again);
    app.refresh_status();
    app.track();
    assert!(app.tabs()[1].fresh_request, "a new request blinks again");
}

#[test]
fn a_working_pane_counts_its_time_and_the_screen_moves_only_while_something_moves() {
    let mut f = fixture();
    let app = &mut f.app;
    press(app, KeyCode::Enter);
    let started = Utc::now();
    write_status(
        app,
        0,
        &hook_status(app, 0, "a", PaneState::Working, started),
    );
    app.refresh_status();
    app.track();
    app.panes[0].working_since = Some(
        std::time::Instant::now()
            .checked_sub(Duration::from_secs(72))
            .unwrap(),
    );
    let shown = screen(app);
    assert!(shown.contains("working 1m 12s"), "{shown}");
    assert!(shown.contains("claude · working 1m 12s"), "{shown}");
    assert!(shown.contains(" 1 running"), "{shown}");
    let first = app.motion_key();
    std::thread::sleep(Duration::from_millis(120));
    assert_ne!(
        app.motion_key(),
        first,
        "the spinner moves a tenth of a second later"
    );
    app.settings.motion = false;
    let shown = screen(app);
    assert!(
        shown.contains("working 1m ") && !shown.contains("1m 12s") && shown.contains(" ● Title a"),
        "{shown}"
    );
    assert!(shown.contains("● 1 running"), "{shown}");
    let still = app.motion_key();
    std::thread::sleep(Duration::from_millis(120));
    assert_eq!(
        app.motion_key(),
        still,
        "with motion off nothing moves between minutes"
    );
}

#[test]
fn a_limit_in_the_status_file_shows_its_reset_and_turns_ready_after_it() {
    let mut f = fixture();
    let app = &mut f.app;
    press(app, KeyCode::Enter);
    let now = Utc::now();
    let mut status = hook_status(app, 0, "a", PaneState::Idle, now);
    status.limit = Some(crate::hook::LimitStatus {
        error: "rate_limit".to_string(),
        kind: Some("five_hour".to_string()),
        resets_at: Some(now.timestamp() + 3600),
        at: now.to_rfc3339(),
        ..crate::hook::LimitStatus::default()
    });
    write_status(app, 0, &status);
    app.refresh_status();
    let state = app.tabs()[0].state;
    assert_eq!(
        state,
        RowState::Limit {
            resets_at: Some(now.timestamp() + 3600),
            auto: false
        }
    );
    let shown = screen(app);
    let clock = ui::reset_clock(now.timestamp() + 3600, now);
    assert!(
        shown.contains(&format!("limit · resets {clock}")),
        "{shown}"
    );
    assert!(shown.contains("■ 1 limit"), "{shown}");
    ctrl(app, 'x');
    assert_eq!(
        app.row("a").map(|row| row.state),
        Some(state),
        "the list shows the same state"
    );
    if let Some(limit) = status.limit.as_mut() {
        limit.resets_at = Some(now.timestamp() - 60);
    }
    write_status(app, 0, &status);
    app.refresh_status();
    assert_eq!(
        app.tabs()[0].state,
        RowState::Ready {
            reset_at: Some(now.timestamp() - 60)
        }
    );
}

#[test]
fn a_limit_that_no_hook_reported_comes_from_the_end_of_the_transcript() {
    let mut f = fixture();
    let app = &mut f.app;
    press(app, KeyCode::Enter);
    let before = Utc::now();
    let transcript = f.dir.path().join("claude.jsonl");
    let mut status = hook_status(app, 0, "a", PaneState::Working, before);
    status.transcript_path = Some(transcript.to_string_lossy().into_owned());
    write_status(app, 0, &status);
    let at = (before + chrono::Duration::seconds(2))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let reset = before.timestamp() + 7200;
    let text = include_str!("../../../ceiba-agents/tests/fixtures/limit/claude_limit.jsonl")
        .replace("2026-11-23T23:46:29.008Z", &at)
        .replace("2026-11-23T23:46:29.011Z", &at)
        .replace("1795493400", &reset.to_string());
    std::fs::write(&transcript, &text).expect("transcript");
    app.refresh_status();
    assert_eq!(
        app.tabs()[0].state,
        RowState::Limit {
            resets_at: Some(reset),
            auto: true
        }
    );
    assert!(screen(app).contains("limit · auto "), "{}", screen(app));
    let resumed = format!(
        "{text}{{\"type\":\"system\",\"subtype\":\"informational\",\"isSidechain\":false,\"timestamp\":\"{at}\",\"content\":\"Usage limit reset · Continuing automatically\"}}\n"
    );
    std::fs::write(&transcript, resumed).expect("transcript");
    app.refresh_status();
    assert_eq!(
        app.tabs()[0].state,
        RowState::Working,
        "the auto-continue notice resumes the pane"
    );
    let queued = format!(
        "{text}{{\"type\":\"user\",\"isSidechain\":false,\"promptSource\":\"system\",\"queueTranscriptOnly\":true,\"timestamp\":\"{at}\",\"message\":{{\"role\":\"user\",\"content\":\"a background task finished\"}}}}\n"
    );
    let second = f.dir.path().join("claude-queued.jsonl");
    std::fs::write(&second, queued).expect("transcript");
    let mut later = hook_status(
        app,
        0,
        "a",
        PaneState::Working,
        Utc::now() + chrono::Duration::seconds(3),
    );
    later.transcript_path = Some(second.to_string_lossy().into_owned());
    write_status(app, 0, &later);
    app.refresh_status();
    assert_eq!(
        app.tabs()[0].state,
        RowState::Limit {
            resets_at: Some(reset),
            auto: true
        },
        "a queued prompt that fired UserPromptSubmit does not end the limit"
    );
    write_status(
        app,
        0,
        &hook_status(
            app,
            0,
            "a",
            PaneState::Idle,
            Utc::now() + chrono::Duration::seconds(5),
        ),
    );
    std::fs::write(&transcript, &text).expect("transcript");
    app.refresh_status();
    assert_eq!(
        app.tabs()[0].state,
        RowState::Idle,
        "a later hook event wins over an older limit"
    );
}

#[test]
fn the_reset_time_moves_to_ready_unless_the_usage_still_shows_the_window_full() {
    let now = 1_795_493_400;
    let stopped = Stopped {
        resets_at: Some(now - 10),
        auto: false,
        kind: Some("five_hour".to_string()),
        reset_seen: false,
    };
    assert_eq!(
        limit_state(&stopped, None, now),
        RowState::Ready {
            reset_at: Some(now - 10)
        }
    );
    let ahead = Stopped {
        resets_at: Some(now + 10),
        ..stopped.clone()
    };
    assert_eq!(
        limit_state(&ahead, None, now),
        RowState::Limit {
            resets_at: Some(now + 10),
            auto: false
        }
    );
    let full = Usage {
        five_hour: Some(100.0),
        five_hour_reset_at: Some(now + 3600),
        ..Usage::default()
    };
    assert_eq!(
        limit_state(&stopped, Some(&full), now),
        RowState::Limit {
            resets_at: Some(now + 3600),
            auto: false
        },
        "a fresh reading at 100% keeps the limit"
    );
    let stale = Usage {
        five_hour_reset_at: Some(now - 10),
        ..full.clone()
    };
    assert_eq!(
        limit_state(&stopped, Some(&stale), now),
        RowState::Ready {
            reset_at: Some(now - 10)
        }
    );
    let week = Usage {
        week: Some(100.0),
        week_reset_at: Some(now + 50),
        ..Usage::default()
    };
    assert_eq!(
        limit_state(&stopped, Some(&week), now),
        RowState::Ready {
            reset_at: Some(now - 10)
        },
        "a full week does not hold a five-hour limit"
    );
    let auto = Stopped {
        auto: true,
        ..stopped.clone()
    };
    assert_eq!(
        limit_state(&auto, None, now),
        RowState::Limit {
            resets_at: Some(now - 10),
            auto: true
        }
    );
    assert_eq!(
        limit_state(&auto, None, now + AUTO_GRACE),
        RowState::Ready {
            reset_at: Some(now - 10)
        }
    );
    let unknown = Stopped {
        resets_at: None,
        kind: None,
        ..stopped
    };
    assert_eq!(
        limit_state(&unknown, None, now),
        RowState::Limit {
            resets_at: None,
            auto: false
        }
    );
    assert_eq!(
        limit_state(&unknown, Some(&full), now),
        RowState::Limit {
            resets_at: Some(now + 3600),
            auto: false
        },
        "the usage reading gives the reset that the record lacks"
    );
    let seen = Stopped {
        reset_seen: true,
        ..ahead
    };
    assert_eq!(
        limit_state(&seen, None, now),
        RowState::Ready {
            reset_at: Some(now + 10)
        }
    );
}

#[test]
fn an_auto_continue_after_a_reported_limit_stays_working_while_the_cli_answers() {
    let mut f = fixture();
    let app = &mut f.app;
    press(app, KeyCode::Enter);
    let now = Utc::now();
    let transcript = f.dir.path().join("resumed.jsonl");
    let mut status = hook_status(app, 0, "a", PaneState::Idle, now);
    status.transcript_path = Some(transcript.to_string_lossy().into_owned());
    status.limit = Some(crate::hook::LimitStatus {
        error: "rate_limit".to_string(),
        kind: Some("five_hour".to_string()),
        resets_at: Some(now.timestamp() - 30),
        auto: true,
        at: now.to_rfc3339_opts(chrono::SecondsFormat::Secs, false),
        ..crate::hook::LimitStatus::default()
    });
    write_status(app, 0, &status);
    let stamp = |seconds: i64| {
        (now + chrono::Duration::seconds(seconds))
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
    };
    let text = include_str!("../../../ceiba-agents/tests/fixtures/limit/claude_auto_resumed.jsonl")
        .replace("2026-11-23T23:46:29.008Z", &stamp(1))
        .replace("2026-11-23T23:46:29.011Z", &stamp(1))
        .replace("2026-11-24T04:12:31.000Z", &stamp(2));
    std::fs::write(&transcript, &text).expect("transcript");
    app.refresh_status();
    assert_eq!(app.tabs()[0].state, RowState::Working, "the resume notice");
    let answering = format!(
        "{text}{{\"type\":\"assistant\",\"isSidechain\":false,\"timestamp\":\"{}\",\"message\":{{\"role\":\"assistant\",\"model\":\"claude-opus-5-5\",\"content\":[{{\"type\":\"text\",\"text\":\"Going on with the tests.\"}}]}}}}\n",
        stamp(3)
    );
    std::fs::write(&transcript, answering).expect("transcript");
    app.refresh_status();
    assert_eq!(
        app.tabs()[0].state,
        RowState::Working,
        "the answer after the resume keeps the pane working"
    );
}

/// A session that read the bug-fix playbook, failed a test, edited, passed the test, and was refused twice.
fn traced_flow() -> ceiba_rules::flow::FlowState {
    use ceiba_rules::event::Outcome;
    use ceiba_rules::flow::{Choice, FlowState, Kind, Record, Refused};
    let record = |seq: u64, kind: Kind, summary: &str, at: &str, outcome: Outcome| Record {
        seq,
        kind,
        summary: summary.to_string(),
        at: at.to_string(),
        groups: if kind == Kind::Command {
            vec!["test".to_string()]
        } else {
            Vec::new()
        },
        outcome,
        path: (kind == Kind::Edit).then(|| summary.to_string()),
        doc: false,
        other: false,
        rel: None,
        tail: None,
        run: None,
    };
    FlowState {
        flow: Some("bug-fix".to_string()),
        flows: vec!["bug-fix".to_string()],
        flow_started: [("bug-fix".to_string(), 1)].into_iter().collect(),
        evidence: vec![
            record(
                2,
                Kind::Command,
                "cargo test login · failed",
                "2026-11-24T09:10:00+09:00",
                Outcome::Failed,
            ),
            record(
                3,
                Kind::Edit,
                "/w/app/src/session.rs",
                "2026-11-24T09:11:00+09:00",
                Outcome::Unknown,
            ),
            record(
                4,
                Kind::Command,
                "cargo test --all · passed",
                "2026-11-24T09:12:00+09:00",
                Outcome::Passed,
            ),
        ],
        first_edit_seq: 3,
        last_edit_seq: 3,
        last_edit_path: Some("/w/app/src/session.rs".to_string()),
        last_edit_at: Some("2026-11-24T09:11:00+09:00".to_string()),
        next_seq: 5,
        turn: 2,
        trace: vec![Choice {
            kind: "flow".to_string(),
            flow: Some("bug-fix".to_string()),
            trigger: Some("prompt".to_string()),
            playbook: Some("bug-fix".to_string()),
            prompt: Some("The login test fails on CI. Find the cause and fix it.".to_string()),
            turn: 2,
            at: "2026-11-24T09:09:00+09:00".to_string(),
            ..Choice::default()
        }],
        refused: vec![
            Refused {
                rule: "flow:bug-fix".to_string(),
                subject: "end of turn".to_string(),
                at: "2026-11-24T09:11:30+09:00".to_string(),
                matched: Some(
                    "verify: a `test` command that passed after the last edit".to_string(),
                ),
                source: Some("ceiba flows/bug-fix.toml:11 stage `verify`".to_string()),
                stage: Some("verify".to_string()),
            },
            Refused {
                rule: "no-write-outside".to_string(),
                subject: "npx vite build > ../out.html".to_string(),
                at: "2026-11-24T09:13:00+09:00".to_string(),
                matched: Some("> ../out.html".to_string()),
                source: Some(
                    "linkshelf guards/outside.toml:2 guard `no-write-outside`".to_string(),
                ),
                stage: None,
            },
        ],
        ..FlowState::default()
    }
}

fn screen_at(app: &App, cols: u16, rows: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(cols, rows)).expect("terminal");
    terminal
        .draw(|frame| crate::app::run::draw(app, frame))
        .expect("draw");
    let buffer = terminal.backend().buffer();
    let mut out = String::new();
    for y in 0..buffer.area.height {
        for x in 0..buffer.area.width {
            out.push_str(buffer[(x, y)].symbol());
        }
        out.push('\n');
    }
    out
}

#[test]
fn the_rules_view_names_a_write_that_ceiba_could_not_place() {
    let mut f = fixture();
    let app = &mut f.app;
    let dir = crate::hook::session_dir(&app.home, Agent::Claude, "a");
    std::fs::create_dir_all(&dir).expect("folder");
    let mut flow = traced_flow();
    std::fs::write(
        dir.join("flow.json"),
        serde_json::to_vec(&flow).expect("json"),
    )
    .expect("flow");
    press(app, KeyCode::Char('p'));
    assert!(!screen_at(app, 140, 40).contains("Unplaced"));
    press(app, KeyCode::Esc);
    flow.unplaced = Some(ceiba_rules::flow::Unplaced {
        target: "$T/v6-b.html".to_string(),
        at: "2026-07-24T09:15:00+09:00".to_string(),
    });
    std::fs::write(
        dir.join("flow.json"),
        serde_json::to_vec(&flow).expect("json"),
    )
    .expect("flow");
    press(app, KeyCode::Char('p'));
    let shown = screen_at(app, 140, 40);
    assert!(
        shown.contains("Unplaced   $T/v6-b.html") && shown.contains("not counted as an edit"),
        "{shown}"
    );
}

#[test]
fn the_rules_view_says_how_the_flow_started_what_proved_each_stage_and_why_calls_were_refused() {
    let mut f = fixture();
    let app = &mut f.app;
    let dir = crate::hook::session_dir(&app.home, Agent::Claude, "a");
    std::fs::create_dir_all(&dir).expect("folder");
    std::fs::write(
        dir.join("flow.json"),
        serde_json::to_vec(&traced_flow()).expect("json"),
    )
    .expect("flow");
    press(app, KeyCode::Char('p'));
    let shown = screen_at(app, 140, 40);
    for part in [
        "Flow       started turn 2 · ",
        " · playbook bug-fix · prompt \"The login test fails on CI.",
        "✓ reproduce  cargo test login",
        "✓ fix        edit session.rs",
        "✓ verify     cargo test --all",
        "  passed, after the last edit",
        "Gate       refused the end of the turn once",
        "  needed verify: a `test` command that passed after the last edit",
        "  from ceiba flows/bug-fix.toml:11 stage `verify`",
        "Guards     denied 1   no-write-outside   npx vite build > ../out.html",
        "  matched > ../out.html",
        "  from linkshelf guards/outside.toml:2 guard `no-write-outside`",
    ] {
        assert!(shown.contains(part), "missing `{part}` in\n{shown}");
    }
    for (cols, rows) in [(60, 24), (30, 12), (14, 6)] {
        let narrow = screen_at(app, cols, rows);
        assert!(
            narrow
                .lines()
                .all(|line| line.chars().count() == cols as usize),
            "{narrow}"
        );
    }
    assert!(screen_at(app, 60, 40).contains("Rules ·"));
    if let Ok(path) = std::env::var("CEIBA_RULES_DUMP") {
        std::fs::write(path, format!("{shown}\n{}", screen_at(app, 60, 24))).expect("dump");
    }
}

#[test]
fn a_wide_stage_name_keeps_the_columns_of_the_rules_view() {
    use unicode_width::UnicodeWidthStr;
    let row = super::dialog::stage_row("검증", '›', None, "a test");
    assert_eq!(row[1].0.width(), 11, "{:?}", row[1].0);
    let plain = super::dialog::stage_row("verify", '›', None, "a test");
    assert_eq!(plain[1].0.width(), 11);
}

#[test]
fn the_rules_view_keeps_its_keys_on_a_short_terminal() {
    let mut f = fixture();
    let app = &mut f.app;
    let dir = crate::hook::session_dir(&app.home, Agent::Claude, "a");
    std::fs::create_dir_all(&dir).expect("folder");
    std::fs::write(
        dir.join("flow.json"),
        serde_json::to_vec(&traced_flow()).expect("json"),
    )
    .expect("flow");
    press(app, KeyCode::Char('p'));
    for rows in [20, 14, 9] {
        let shown = screen_at(app, 140, rows);
        assert!(shown.contains("waive the gate"), "{rows} rows\n{shown}");
    }
    assert!(
        screen_at(app, 140, 20).contains("more lines"),
        "the cut says so"
    );
    let _ = screen_at(app, 140, 5);
}

#[test]
fn the_rules_view_shows_the_error_of_the_last_hook_of_the_pane() {
    let mut f = fixture();
    let app = &mut f.app;
    press(app, KeyCode::Enter);
    let mut status = hook_status(app, 0, "a", PaneState::Working, Utc::now());
    status.rules_error = Some("cannot read /rules/guards.json: key must be a string".to_string());
    write_status(app, 0, &status);
    app.refresh_status();
    ctrl(app, 'x');
    press(app, KeyCode::Char('p'));
    let shown = screen_at(app, 140, 40);
    assert!(
        shown.contains("Hook       error: cannot read /rules/guards.json: key must be a string"),
        "{shown}"
    );
    press(app, KeyCode::Esc);
    ctrl(app, 'x');
    let session = screen_at(app, 140, 40);
    assert!(session.contains("rules error · claude"), "{session}");
    status.rules_error = None;
    write_status(app, 0, &status);
    app.refresh_status();
    assert!(
        !screen_at(app, 140, 40).contains("rules error"),
        "the next good hook clears it"
    );
}

#[test]
fn the_list_moves_with_a_working_pane_when_motion_is_on_and_stays_still_when_it_is_off() {
    let mut f = fixture();
    let app = &mut f.app;
    press(app, KeyCode::Enter);
    write_status(
        app,
        0,
        &hook_status(app, 0, "a", PaneState::Working, Utc::now()),
    );
    app.refresh_status();
    app.track();
    ctrl(app, 'x');
    assert_eq!(app.mode, Mode::List);
    assert!(app.settings.motion, "motion is on by default");
    let first = app.motion_key();
    std::thread::sleep(Duration::from_millis(120));
    assert_ne!(app.motion_key(), first, "the list spinner moves");
    let shown = screen(app);
    assert!(
        crate::app::ui::SPINNER
            .iter()
            .any(|frame| shown.contains(&format!("{frame} working "))),
        "{shown}"
    );
    app.settings.motion = false;
    let still = app.motion_key();
    std::thread::sleep(Duration::from_millis(120));
    assert_eq!(app.motion_key(), still, "motion off: the list is still");
    assert!(screen(app).contains("● working "), "{}", screen(app));
}

#[test]
fn open_panes_stand_on_top_and_ctrl_x_puts_the_cursor_on_the_pane_it_left() {
    let mut f = fixture();
    let app = &mut f.app;
    app.resize(140, 30);
    press(app, KeyCode::Char('v'));
    press(app, KeyCode::Down);
    press(app, KeyCode::Char(' '));
    press(app, KeyCode::Down);
    press(app, KeyCode::Down);
    press(app, KeyCode::Char(' '));
    press(app, KeyCode::Enter);
    assert_eq!(app.panes.len(), 2);
    let ids: Vec<Option<String>> = app
        .panes
        .iter()
        .map(|pane| pane.session_id.clone())
        .collect();
    press(app, KeyCode::Tab);
    press(app, KeyCode::Tab);
    assert_eq!(
        app.current, 0,
        "the cursor of the list was on pane 2 before it opened"
    );
    ctrl(app, 'x');
    assert_eq!(app.listing.lines[0], Line::OpenPanes(2));
    let order: Vec<(Option<usize>, String)> = app.listing.lines[1..3]
        .iter()
        .map(|line| match line {
            Line::Session(row) => (row.pane, row.id.clone()),
            other => panic!("an open row, not {other:?}"),
        })
        .collect();
    assert_eq!(
        order,
        [
            (Some(0), ids[0].clone().unwrap_or_default()),
            (Some(1), ids[1].clone().unwrap_or_default())
        ]
    );
    assert_eq!(
        app.selected, 1,
        "the cursor stands on pane 1, the pane it left"
    );
    let shown = screen(app);
    let lines: Vec<&str> = shown.lines().collect();
    assert!(lines[3].starts_with(" open 2 panes ─"), "{shown}");
    assert!(
        lines[5].starts_with("│              waits for a prompt"),
        "{shown}"
    );
    assert_eq!(lines[6].trim(), "", "{shown}");
    write_status(
        app,
        0,
        &hook_status(
            app,
            0,
            ids[0].as_deref().unwrap_or(""),
            PaneState::NeedsApproval,
            Utc::now(),
        ),
    );
    app.refresh_status();
    app.track();
    assert_eq!(
        app.selected, 1,
        "a state change moves neither the rows nor the cursor"
    );
    assert!(matches!(&app.listing.lines[1], Line::Session(row) if row.pane == Some(0)));
    press(app, KeyCode::Down);
    press(app, KeyCode::Enter);
    assert_eq!((app.mode, app.current), (Mode::Session, 1));
}

#[test]
fn a_new_pane_stands_in_the_open_block_before_its_session_file_is_read() {
    let mut f = fixture();
    let app = &mut f.app;
    app.resize(140, 30);
    press(app, KeyCode::Char('n'));
    press(app, KeyCode::Tab);
    press(app, KeyCode::Tab);
    press(app, KeyCode::Tab);
    press(app, KeyCode::Tab);
    for c in "expired session test".chars() {
        press(app, KeyCode::Char(c));
    }
    press(app, KeyCode::Enter);
    assert_eq!(
        (app.panes.len(), app.panes[0].session_id.clone()),
        (1, None)
    );
    ctrl(app, 'x');
    let Some(Line::Session(row)) = app.listing.lines.get(1) else {
        panic!("the open row: {:?}", app.listing.lines);
    };
    assert_eq!(
        (row.pane, row.title.as_str(), row.id.as_str()),
        (Some(0), "expired session test", "")
    );
    assert_eq!(app.selected, 1);
    assert!(
        app.selected_row().is_none(),
        "keys that need a session id skip it"
    );
    let shown = screen(app);
    assert!(shown.contains("1 claude  expired session test"), "{shown}");
    assert!(!shown.contains("No session here"), "{shown}");
    press(app, KeyCode::Char('e'));
    assert!(app.dialog.is_none(), "no label for a session without an id");
    press(app, KeyCode::Enter);
    assert_eq!((app.mode, app.current), (Mode::Session, 0));
}

#[test]
fn a_closed_session_shows_the_stage_its_flow_file_saved() {
    let mut f = fixture();
    let app = &mut f.app;
    let dir = crate::hook::session_dir(&app.home, Agent::Claude, "a");
    std::fs::create_dir_all(&dir).expect("folder");
    std::fs::write(
        dir.join("flow.json"),
        serde_json::to_vec(&traced_flow()).expect("json"),
    )
    .expect("flow");
    app.rescan();
    let row = app.row("a").expect("row a").clone();
    assert!(
        row.stage.starts_with("bug-fix › "),
        "the saved flow, not `-`: {}",
        row.stage
    );
    assert_eq!(app.row("b").expect("row b").stage, "-");
    assert!(screen(app).contains("bug-fix › "), "{}", screen(app));
}

#[test]
fn a_request_seen_in_its_pane_stops_blinking_on_the_list() {
    let mut f = fixture();
    let app = &mut f.app;
    app.resize(140, 30);
    press(app, KeyCode::Char('v'));
    press(app, KeyCode::Char(' '));
    press(app, KeyCode::Down);
    press(app, KeyCode::Char(' '));
    press(app, KeyCode::Enter);
    let id = app.panes[1].session_id.clone().unwrap_or_default();
    let mut status = hook_status(app, 1, &id, PaneState::NeedsApproval, Utc::now());
    status.asking = Some("git push".to_string());
    status.doing = Some("Bash git push origin refund-retry".to_string());
    write_status(app, 1, &status);
    app.refresh_status();
    app.track();
    ctrl(app, 'x');
    app.track();
    assert!(
        app.tabs()[1].fresh_request,
        "the list cursor does not count as seen"
    );
    let shown = screen(app);
    assert!(
        shown.contains("asks Bash git push origin refund-retry"),
        "{shown}"
    );
    press(app, KeyCode::Down);
    press(app, KeyCode::Down);
    press(app, KeyCode::Down);
    app.track();
    assert!(app.tabs()[1].fresh_request);
    app.current = 1;
    app.mode = Mode::Session;
    app.track();
    ctrl(app, 'x');
    app.track();
    assert!(
        !app.tabs()[1].fresh_request,
        "seen in its pane: steady on the list too"
    );
}

/// Starts a new session from `n` with `label` and goes back to the list.
fn new_pane(app: &mut App, label: &str) {
    press(app, KeyCode::Char('n'));
    for _ in 0..4 {
        press(app, KeyCode::Tab);
    }
    for c in label.chars() {
        press(app, KeyCode::Char(c));
    }
    press(app, KeyCode::Enter);
    ctrl(app, 'x');
}

#[test]
fn a_status_that_only_marks_a_rules_error_shows_on_its_pane() {
    let mut f = fixture();
    let app = &mut f.app;
    new_pane(app, "first");
    assert!(wait_for(app, 0, "PANE-READY"));
    let marked = PaneStatus {
        rules_error: Some("CEIBA_RULES is not an absolute path".to_string()),
        rules_error_input: Some("rules".to_string()),
        updated_at: Utc::now().to_rfc3339(),
        ..PaneStatus::default()
    };
    write_status(app, 0, &marked);
    app.refresh_status();
    let tab = &app.tabs()[0];
    assert!(
        tab.rules_error,
        "a status without a session still marks the pane"
    );
    assert_ne!(
        tab.state,
        RowState::Working,
        "a mark alone does not say the pane works"
    );
    write_status(
        app,
        0,
        &PaneStatus {
            session_id: "s-new".to_string(),
            ..marked
        },
    );
    app.refresh_status();
    assert_eq!(app.panes[0].session_id.as_deref(), Some("s-new"));
    assert!(app.tabs()[0].rules_error);
    assert_ne!(app.tabs()[0].state, RowState::Working);
}

#[test]
fn a_rescan_keeps_the_read_flow_files_and_the_flows_of_the_packs() {
    let mut f = fixture();
    let app = &mut f.app;
    let dir = crate::hook::session_dir(&app.home, Agent::Claude, "a");
    std::fs::create_dir_all(&dir).expect("folder");
    std::fs::write(
        dir.join("flow.json"),
        serde_json::to_vec(&traced_flow()).expect("json"),
    )
    .expect("flow");
    app.relist();
    let stage = |app: &App| app.row("a").expect("row a").stage.clone();
    assert!(stage(app).starts_with("bug-fix › "), "{}", stage(app));
    let file = dir.join("flow.json");
    let changed = std::fs::metadata(&file)
        .and_then(|meta| meta.modified())
        .expect("mtime");
    std::fs::write(&file, b"{}").expect("same time, new text");
    std::fs::File::options()
        .write(true)
        .open(&file)
        .and_then(|file| file.set_modified(changed))
        .expect("keep the time");
    let reads = || f.flow_reads.load(std::sync::atomic::Ordering::SeqCst);
    let before = reads();
    app.rescan();
    app.rescan();
    assert!(
        stage(app).starts_with("bug-fix › "),
        "a file whose time did not change is not read again: {}",
        stage(app)
    );
    assert_eq!(
        reads(),
        before,
        "the packs did not change, so their flows are not read again"
    );
}

#[test]
fn an_open_row_takes_the_account_of_its_pane_and_a_closed_one_its_last_result() {
    let mut f = fixture();
    let app = &mut f.app;
    let dir = crate::hook::session_dir(&app.home, Agent::Claude, "c");
    std::fs::create_dir_all(&dir).expect("folder");
    let mut stopped = traced_flow();
    stopped.evidence.truncate(2);
    stopped.no_proof = true;
    std::fs::write(
        dir.join("flow.json"),
        serde_json::to_vec(&stopped).expect("json"),
    )
    .expect("flow");
    app.sources
        .add_account(Agent::Claude, "personal")
        .expect("a second login");
    press(app, KeyCode::Enter);
    app.panes[0].account = "personal".to_string();
    app.panes[0].login = "/h/personal".to_string();
    ctrl(app, 'x');
    let open = app
        .listing
        .lines
        .iter()
        .find_map(|line| match line {
            Line::Session(row) if row.pane == Some(0) => Some(row.clone()),
            _ => None,
        })
        .expect("the open row");
    assert_eq!(open.account, "personal");
    assert_eq!(app.row("c").expect("row c").state, RowState::NoProof);
    let shown = screen(app);
    assert!(
        shown
            .lines()
            .any(|line| line.contains("Title c") && line.contains("■ no proof")),
        "{shown}"
    );
}

#[test]
fn the_cursor_stays_on_a_pane_without_a_session_when_an_earlier_pane_closes() {
    let mut f = fixture();
    let app = &mut f.app;
    app.resize(140, 40);
    for label in ["alpha", "bravo", "charlie"] {
        new_pane(app, label);
    }
    press(app, KeyCode::Up);
    let title = |app: &App| match app.listing.lines.get(app.selected) {
        Some(Line::Session(row)) => row.title.clone(),
        other => format!("{other:?}"),
    };
    assert_eq!(title(app), "bravo");
    app.close_pane(0);
    assert_eq!(title(app), "bravo", "the cursor follows its pane");
}

/// Sessions of the fixture moved to three workspaces: `a` and `b` under the folder Ceiba started in, `c` in another one.
fn in_workspaces(app: &mut App) -> (PathBuf, PathBuf) {
    let started = PathBuf::from("/w/shop");
    let other = PathBuf::from("/w/infra");
    for session in &mut app.sessions {
        session.cwd = match session.id.as_str() {
            "a" => started.clone(),
            "b" => started.join("api"),
            _ => other.clone(),
        };
    }
    app.started_in = Some(started.clone());
    app.relist();
    (started, other)
}

#[test]
fn the_list_shows_every_workspace_and_marks_the_workspace_of_each_session() {
    let mut f = fixture();
    let app = &mut f.app;
    let (_, other) = in_workspaces(app);
    let shown = screen(app);
    assert!(
        shown.contains("all workspaces · started in /w/shop") && shown.contains("WORKSPACE"),
        "{shown}"
    );
    for (title, workspace) in [
        ("Title a", "shop"),
        ("Title b", "api"),
        ("Title c", "infra"),
    ] {
        let line = shown
            .lines()
            .find(|line| line.contains(title))
            .unwrap_or_else(|| panic!("{title} is not on the list\n{shown}"));
        assert!(line.contains(workspace), "{line}");
    }
    let labels = super::ui::workspace_labels(&app.listing, app.started_in.as_deref());
    assert_eq!(
        labels.get(&other.to_string_lossy().into_owned()),
        Some(&("infra".to_string(), true)),
        "a workspace outside the start folder is marked"
    );
    assert_eq!(labels.get("/w/shop/api").map(|label| label.1), Some(false));
}

#[test]
fn w_shows_one_workspace_enter_opens_its_session_and_esc_shows_every_workspace_again() {
    let mut f = fixture();
    let app = &mut f.app;
    let (started, other) = in_workspaces(app);
    press(app, KeyCode::Char('w'));
    let rows = app.workspace_rows("");
    let names: Vec<(Option<PathBuf>, usize)> = rows
        .iter()
        .map(|row| (row.folder.clone(), row.active))
        .collect();
    assert_eq!(
        names,
        [
            (None, 3),
            (Some(started.clone()), 2),
            (Some(started.join("api")), 1),
            (Some(other.clone()), 1),
        ],
        "every workspace first, then the workspaces with the most active sessions under them"
    );
    let shown = screen(app);
    assert!(
        shown.contains("every workspace") && shown.contains("started here"),
        "{shown}"
    );
    for c in "infra".chars() {
        press(app, KeyCode::Char(c));
    }
    assert_eq!(app.workspace_rows("infra").len(), 1);
    press(app, KeyCode::Enter);
    assert!(app.dialog.is_none());
    assert_eq!(app.folder, Some(other.clone()));
    let shown = screen(app);
    assert!(
        shown.contains("workspace /w/infra")
            && shown.contains("Title c")
            && !shown.contains("Title a")
            && !shown.contains("WORKSPACE"),
        "{shown}"
    );
    press(app, KeyCode::Char('n'));
    assert!(
        matches!(&app.dialog, Some(Dialog::New(form)) if form.folder() == other),
        "a new session starts in the workspace shown"
    );
    press(app, KeyCode::Esc);
    press(app, KeyCode::Enter);
    assert_eq!(
        app.mode,
        Mode::Session,
        "enter opens the session of the workspace"
    );
    ctrl(app, 'x');
    app.mode = Mode::List;
    press(app, KeyCode::Esc);
    assert_eq!(app.folder, None, "esc shows every workspace again");
    assert!(screen(app).contains("Title a"));
    press(app, KeyCode::Char('d'));
    assert!(
        matches!(app.dialog, Some(Dialog::Workspaces { .. })),
        "d opens the same dialog"
    );
}
