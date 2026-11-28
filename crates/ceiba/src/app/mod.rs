//! The screen: the list, the session tabs and the dialogs, and the keys that move between them.

use std::fmt::Write as _;
pub mod dialog;
pub mod folders;
pub mod keys;
pub mod model;
pub mod mouse;
pub mod pulls;
pub mod run;
pub mod settings;
pub mod sources;
pub mod theme;
pub mod ui;
pub mod usage_cache;
mod windows;
mod worktree;

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};

use ceiba_core::launch::Command;
use ceiba_core::{Agent, Session, State};
use chrono::{DateTime, Utc};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::hook::{read_flow, read_status, waive, PaneState, PaneStatus};
use crate::term::Pty;

use self::dialog::{
    AccountStep, AccountsView, AddLogin, Dialog, Field, FindView, FormEvent, Found, NewSession,
    ScreenView, Start, TopicChoice, Welcome,
};
use self::folders::{Picked, Picker};
use self::model::{ago, listing, Inputs, Line, Listing, PaneLine, Row, RowState, RulesMark};
use self::settings::{Notify, Settings};
use self::ui::{Look, PaneFrame, Tab, Usage};

/// The catch-up prompt; the user can rewrite it in `<data folder>/prompts/catchup.md`.
/// What Ceiba types into a session whose usage limit has reset, when the user asked for that.
pub const CONTINUE_PROMPT: &str = "Continue where you left off.";

pub const CATCHUP_PROMPT: &str = "I was away for a while. Tell me in short:\n1. What this project is.\n2. What I asked recently and what you did.\n3. What is left to do.";

/// A new session this Ceiba started whose id the CLI has not told yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Launched {
    pub pane: String,
    pub agent: Agent,
    pub cwd: PathBuf,
    pub after: DateTime<Utc>,
    pub permission: String,
    pub label: String,
}

/// What a new pane runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchRequest {
    pub agent: Agent,
    pub account: String,
    pub permission: String,
    pub cwd: PathBuf,
    pub resume: Option<String>,
    pub prompt: Option<String>,
    pub pane: String,
    /// The session this one verifies, as `<cli>:<session id>`; the launch gives it to the hooks as `CEIBA_VERIFIES`.
    pub verifies: Option<String>,
    /// The finish condition of the session; the launch gives it to the hooks as `CEIBA_FINISH`.
    pub finish: Option<String>,
    /// The tries and the seconds of a session that keeps going; the launch gives them to the hooks as `CEIBA_KEEP_GOING`.
    pub keep: Option<(u32, u64)>,
}

/// A verifier session that the screen started for a session that wants a pull request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verifier {
    /// The id of the session it verifies.
    pub source: String,
    /// The pane the verifier runs in.
    pub pane: String,
    /// True once the verifier pane reported that it works.
    pub worked: bool,
    /// True once the verifier ended its turn; the verdict then waits for the source pane to be free.
    pub ended: bool,
}

/// Where the screen gets sessions, accounts, usage and launch commands.
pub trait Sources {
    fn sessions(&mut self) -> Vec<Session>;
    /// Starts reading the sessions on another thread; false when this source reads them right away.
    fn scan_in_background(&mut self) -> bool {
        false
    }
    /// The sessions of a background scan that finished since the last call.
    fn poll_sessions(&mut self) -> Option<Vec<Session>> {
        None
    }
    fn usage(&mut self) -> Vec<Usage>;
    /// Asks for a new usage reading; returns what the screen says about it.
    fn refresh_usage(&mut self) -> String {
        "Usage is read again in the background.".to_string()
    }
    fn account_of(&self, session: &Session) -> String;
    fn accounts(&self, agent: Agent) -> Vec<String>;
    fn permissions(&self, agent: Agent) -> Vec<String>;
    fn command(&mut self, request: &LaunchRequest) -> io::Result<Command>;
    fn rules_summary(&self) -> String;
    /// The packs in merge order: name with version, and where each comes from.
    fn packs(&self) -> Vec<(String, String)> {
        Vec::new()
    }
    /// The names of the guards every new session gets.
    fn guard_names(&self) -> Vec<String> {
        Vec::new()
    }
    /// Renames, makes primary, turns off or on, or binds one login; returns what to tell the user.
    fn change_account(
        &mut self,
        agent: Agent,
        name: &str,
        change: AccountChange,
    ) -> io::Result<String>;
    /// Asks the CLI which login `name` holds; the answer comes from `poll_login_check`.
    fn check_login(&mut self, _agent: Agent, _name: &str) {}
    /// The answer of the last login check, once.
    fn poll_login_check(&mut self) -> Option<LoginCheck> {
        None
    }
    /// The open pull requests of `folder` when a new reading of them is there; they are read in the background.
    fn pulls(&mut self, _folder: Option<&Path>) -> Option<Vec<pulls::PullRow>> {
        None
    }
    /// Asks for the token counts of these transcripts; they are measured in the background.
    fn measure(&mut self, _files: Vec<PathBuf>) {}
    /// Puts token counts measured since the last call into `sessions`; returns true when there were any.
    fn take_measured(&mut self, _sessions: &mut [Session]) -> bool {
        false
    }
    /// Whether the token count of `session` was measured.
    fn is_measured(&self, _session: &Session) -> bool {
        true
    }
    /// The model and effort last read from the transcript of `session`, once it was measured.
    fn model_of(&self, _session: &Session) -> Option<ceiba_core::ModelInUse> {
        None
    }
    /// A short text that changes when a pack file changes; `None` when the source cannot tell.
    fn rules_stamp(&self) -> Option<String> {
        None
    }
    /// The name of the rules snapshot that a launch would get now; `None` when the source cannot tell.
    fn rules_now(&self) -> Option<String> {
        None
    }
    /// True when the binary on disk is not the one that runs.
    fn binary_replaced(&self) -> bool {
        false
    }
    /// The flows of the current rules, for a session that has no open pane.
    fn flows(&self) -> Option<ceiba_rules::flow::FlowSet> {
        None
    }
    /// The warning of the last launch when its packs have errors.
    fn take_rules_warning(&mut self) -> Option<String> {
        None
    }
    fn account_rows(&self) -> Vec<AccountRow>;
    /// Makes a new login home; an empty `name` takes the next free `<cli>-<n>`.
    fn add_account(&mut self, agent: Agent, name: &str) -> io::Result<String>;
    fn forget_account(&mut self, agent: Agent, name: &str) -> io::Result<PathBuf>;
    fn login_command(
        &mut self,
        agent: Agent,
        account: &str,
        cwd: &Path,
        pane: &str,
    ) -> io::Result<Command>;
}

/// One account as the usage dialog lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountRow {
    pub agent: Agent,
    pub name: String,
    pub home: String,
    pub machine_login: bool,
    pub disabled: bool,
    pub primary: bool,
    pub bound: Option<String>,
}

/// A change to one login from the usage dialog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AccountChange {
    Rename(String),
    MakePrimary,
    ToggleDisabled,
    Bind(String),
}

/// What a login check found: the fingerprint and the plan, or why it failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoginCheck {
    pub agent: Agent,
    pub name: String,
    pub result: Result<(String, String), String>,
}

/// One session that runs in a pane of this Ceiba.
pub struct OpenPane {
    pub pane: String,
    pub session_id: Option<String>,
    pub agent: Agent,
    pub title: String,
    /// The name the login had when the pane started; `App::account_of` gives the name of now.
    pub account: String,
    /// The folder of the login, which stays when the login gets another name; empty when the login was not known.
    pub login: String,
    pub permission: String,
    pub pty: Pty,
    pub status: Option<PaneStatus>,
    pub pending: Option<PendingInput>,
    pub turn: Option<crate::term::turn_status::TurnStatusReader>,
    pub started: std::time::Instant,
    /// When the pane started to work on its current turn.
    pub working_since: Option<std::time::Instant>,
    /// The request the pane waits on, and whether the user has looked at it in the pane.
    pub request: Option<(String, bool)>,
    /// The end of the Claude Code transcript, read for a usage limit that no hook reported.
    pub limits: crate::limit::ClaudeWatch,
    /// The state the screen showed at the last look.
    pub shown: Option<RowState>,
    /// The name of the rules snapshot the pane was started with, until its hooks report the one they read; `None` when the launch named none.
    pub rules: Option<String>,
    /// True when Ceiba types the continue prompt into the pane once its usage limit resets.
    pub go_on: bool,
}

impl OpenPane {
    fn new(
        pane: String,
        session_id: Option<String>,
        agent: Agent,
        title: String,
        account: String,
        permission: String,
        pty: Pty,
    ) -> Self {
        OpenPane {
            pane,
            session_id,
            agent,
            title,
            account,
            login: String::new(),
            permission,
            pty,
            status: None,
            pending: None,
            turn: None,
            started: std::time::Instant::now(),
            working_since: None,
            request: None,
            limits: crate::limit::ClaudeWatch::default(),
            shown: None,
            rules: None,
            go_on: false,
        }
    }
}

/// Input that waits until the pane is ready: a handoff or a context sync.
pub struct PendingInput {
    pub bytes: Vec<u8>,
    pub sync: Option<crate::sync::PeerSync>,
}

/// How many session folders the first screen offers besides the start folder and every folder.
const WELCOME_FOLDERS: usize = 5;

/// How long a pane runs before the screen says its hooks have not reported.
const HOOKS_EXPECTED: std::time::Duration = std::time::Duration::from_secs(30);

/// How long a pane without hooks gets before its pending input goes out.
const READY_WITHOUT_HOOKS: std::time::Duration = std::time::Duration::from_secs(8);

/// How long after the reset a limit that continues by itself waits for the CLI before it reads as ready.
const AUTO_GRACE: i64 = 15 * 60;

/// Which screen is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    List,
    Session,
}

/// The whole screen state.
pub struct App {
    pub home: PathBuf,
    /// The workspace the list shows; `None` shows every workspace.
    pub folder: Option<PathBuf>,
    /// The folder Ceiba started in; the list marks the sessions of other workspaces, and the pull requests come from it.
    pub started_in: Option<PathBuf>,
    pub sources: Box<dyn Sources>,
    pub state: State,
    pub sessions: Vec<Session>,
    pub usage: Vec<Usage>,
    pub listing: Listing,
    pub selected: usize,
    pub marked: Vec<String>,
    pub panes: Vec<OpenPane>,
    pub current: usize,
    pub mode: Mode,
    pub dialog: Option<Dialog>,
    pub multi: bool,
    pub zoomed: bool,
    pub query: String,
    pub show_archived: bool,
    pub notice: Option<String>,
    /// A notice of background work, such as the CLI update check, that waits until the notice on the screen is gone, so it does not hide the answer to a key.
    pub later_notice: Option<String>,
    /// Text that a key asked to copy; the event loop takes it and puts it on the clipboard, so the app itself runs no clipboard program.
    pub copied: Option<String>,
    pub quit: bool,
    pub size: (u16, u16),
    pub catchup_pending: Option<String>,
    /// What the screen has to tell the user outside its window: one line for each pane that started to need them.
    pub alerts: Vec<String>,
    /// The busy session that waits for a second `f` before it is opened again.
    pub reopen_pending: Option<String>,
    pub scanning: bool,
    pub launched: Vec<Launched>,
    /// The verifier sessions that run now, one for each session that waits for a verdict.
    pub verifiers: Vec<Verifier>,
    /// The open pull requests of the folder, in merge order.
    pub pulls: Vec<pulls::PullRow>,
    pub selection: Option<mouse::Selection>,
    /// The view settings of `settings.toml`.
    pub settings: Settings,
    /// When the screen started; the spinner, the moving rule and the blink count from it.
    pub clock: std::time::Instant,
    /// The flow of each closed session as its `flow.json` showed it, with the time the file changed.
    saved: HashMap<String, (std::time::SystemTime, Option<PaneStatus>)>,
    /// The flows of the rules for the stages of closed sessions, read when the list first needs them.
    flow_set: std::cell::OnceCell<Option<ceiba_rules::flow::FlowSet>>,
    /// The `rules_stamp` that `flow_set` was read under.
    flow_stamp: Option<String>,
    /// The name of the rules snapshot that a launch would get now.
    rules_now: Option<String>,
    /// True once the binary on disk is not the one that runs; this Ceiba then cannot tell which rules a hook builds.
    newer_binary: bool,
    /// The home folder of the user, where `~` points.
    user_home: PathBuf,
    /// The folder that new sessions start in and the folder tree starts from: `home` in `settings.toml`, else `user_home`.
    start_home: PathBuf,
    /// When the state file had changed at the last read or write of this window.
    state_seen: Option<std::time::SystemTime>,
    /// The sessions this window last said it holds, and when it said so.
    held_said: Option<(Vec<String>, std::time::Instant)>,
    /// The session another window holds that a second enter opens here too.
    twice: Option<String>,
    counter: u32,
}

/// What a list line is, so that the cursor finds it again after the list is rebuilt.
fn line_key(line: &Line) -> Option<String> {
    match line {
        Line::Session(row) if row.id.is_empty() => {
            row.pane_id.as_ref().map(|id| format!("pane {id}"))
        }
        Line::Session(row) => Some(format!("session {}", row.id)),
        Line::Topic { id, .. } => Some(format!("topic {id}")),
        Line::Pull(row) => Some(format!("pull {}", row.number)),
        Line::Divider(_) | Line::OpenPanes(_) | Line::Pulls { .. } => None,
    }
}

/// Types `text` into the CLI of a pane and submits it.
fn send_prompt(pty: &mut Pty, text: &str) -> bool {
    let mut bytes = text.as_bytes().to_vec();
    bytes.push(b'\r');
    if pty.bracketed_paste_enabled() {
        pty.paste_and_submit(&bytes)
    } else {
        pty.send(&bytes)
    }
}

/// What a change of state tells a user who looks elsewhere; `None` for a change that asks for no one.
pub fn alert_of(before: Option<RowState>, now: RowState) -> Option<&'static str> {
    let before = before?;
    match now {
        RowState::NeedsYou => Some("needs you"),
        RowState::NoProof => Some("stopped without proof"),
        RowState::Ready { .. } if matches!(before, RowState::Limit { .. }) => {
            Some("the limit has reset")
        }
        RowState::Idle | RowState::Done
            if matches!(before, RowState::Working | RowState::NeedsYou) =>
        {
            Some("finished its turn")
        }
        _ => None,
    }
}

/// What the screen says once another binary is installed.
const NEWER_BINARY: &str = "A newer Ceiba is installed. Open sessions take its rules at their next prompt. Start Ceiba again to open sessions with it.";

fn pane_name(counter: u32) -> String {
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    format!("pane-{stamp}-{}-{counter}", std::process::id())
}

impl App {
    /// A screen over the data folder `home`, showing the sessions under `folder` when one is given.
    pub fn new(
        home: PathBuf,
        folder: Option<PathBuf>,
        sources: Box<dyn Sources>,
        state: State,
    ) -> Self {
        let (settings, warning) = Settings::load(&home);
        let user_home = PathBuf::from(std::env::var("HOME").unwrap_or_default());
        let (start_home, home_warning) = settings::session_home(&home, &user_home);
        let mut app = App {
            home,
            folder,
            started_in: None,
            sources,
            state,
            sessions: Vec::new(),
            usage: Vec::new(),
            listing: Listing::default(),
            selected: 0,
            marked: Vec::new(),
            panes: Vec::new(),
            current: 0,
            mode: Mode::List,
            dialog: None,
            multi: false,
            zoomed: false,
            query: String::new(),
            show_archived: false,
            notice: None,
            later_notice: None,
            copied: None,
            quit: false,
            size: (120, 40),
            catchup_pending: None,
            alerts: Vec::new(),
            reopen_pending: None,
            scanning: false,
            launched: Vec::new(),
            verifiers: Vec::new(),
            pulls: Vec::new(),
            selection: None,
            settings,
            clock: std::time::Instant::now(),
            saved: HashMap::new(),
            flow_set: std::cell::OnceCell::new(),
            flow_stamp: None,
            rules_now: None,
            newer_binary: false,
            user_home,
            start_home,
            state_seen: State::stamp(),
            held_said: None,
            twice: None,
            counter: 0,
        };
        app.rescan();
        app.usage = app.sources.usage();
        app.notice = warning.or(home_warning);
        app
    }

    /// How the screen draws now: the settings and the clock of the motion.
    pub fn look(&self) -> Look {
        Look {
            settings: self.settings,
            tick: (self.clock.elapsed().as_millis() / 100) as u64,
            now: Utc::now(),
        }
    }

    /// A value that changes when something on the screen moves: the spinner, the blink or a clock.
    pub fn motion_key(&self) -> (u64, i64) {
        let look = self.look();
        let working = self
            .panes
            .iter()
            .any(|pane| pane.shown == Some(RowState::Working));
        let blinking = self.panes.iter().any(|pane| {
            pane.shown == Some(RowState::NeedsYou)
                && pane.request.as_ref().is_some_and(|(_, seen)| !seen)
        });
        let motion = self.settings.motion;
        let tick = match (motion, working, blinking) {
            (true, true, _) => look.tick,
            (true, false, true) => look.tick / 5,
            _ => 0,
        };
        let seconds = if working && motion {
            look.now.timestamp()
        } else {
            look.now.timestamp() / 60
        };
        (tick, seconds)
    }

    /// Follows each pane's state: when its turn began and whether the user has looked at its request; returns true when a state changed.
    pub fn track(&mut self) -> bool {
        let states: Vec<RowState> = self
            .panes
            .iter()
            .map(|pane| self.pane_state(pane))
            .collect();
        let titles: Vec<String> = self.panes.iter().map(|pane| self.title_of(pane)).collect();
        let watching = (self.mode == Mode::Session).then_some(self.current);
        let mut changed = false;
        let mut alerts = Vec::new();
        let mut went_on: Vec<String> = Vec::new();
        for (index, (pane, state)) in self.panes.iter_mut().zip(states).enumerate() {
            if state == RowState::Working {
                pane.working_since
                    .get_or_insert_with(std::time::Instant::now);
            } else {
                pane.working_since = None;
            }
            if state == RowState::NeedsYou {
                let key = pane
                    .status
                    .as_ref()
                    .filter(|status| status.state == crate::hook::PaneState::NeedsApproval)
                    .map_or_else(|| "screen".to_string(), |status| status.updated_at.clone());
                if pane.request.as_ref().is_none_or(|(known, _)| *known != key) {
                    pane.request = Some((key, false));
                }
                if watching == Some(index) {
                    if let Some((_, seen)) = pane.request.as_mut() {
                        *seen = true;
                    }
                }
            } else {
                pane.request = None;
            }
            let was_limited = matches!(pane.shown, Some(RowState::Limit { .. }));
            if pane.go_on && was_limited && !matches!(state, RowState::Limit { .. }) {
                pane.go_on = false;
                let prompt = ceiba_core::load_prompt("continue", CONTINUE_PROMPT);
                if matches!(state, RowState::Ready { .. }) && send_prompt(&mut pane.pty, &prompt) {
                    went_on.push(titles[index].clone());
                }
            }
            if pane.shown != Some(state) {
                if let Some(event) = alert_of(pane.shown, state).filter(|_| watching != Some(index))
                {
                    alerts.push(format!("{}: {event}", titles[index]));
                }
                pane.shown = Some(state);
                changed = true;
            }
        }
        if self.settings.notify != Notify::Off {
            self.alerts.extend(alerts);
        }
        if !went_on.is_empty() {
            self.notice = Some(format!(
                "The limit of {} has reset. Ceiba sent the continue prompt.",
                went_on.join(", ")
            ));
        }
        if changed {
            self.relist();
        }
        changed
    }

    /// The title of `pane` as the list shows its session: the label or the transcript title of the session, read now. A pane whose session the list does not know yet shows its label, else what it was started with.
    fn title_of(&self, pane: &OpenPane) -> String {
        let id = pane.session_id.as_deref();
        id.and_then(|id| self.session(id))
            .map(|session| model::session_title(&self.state, session))
            .or_else(|| {
                id.and_then(|id| self.state.label_for(id))
                    .map(str::to_string)
            })
            .unwrap_or_else(|| pane.title.clone())
    }

    /// The name the login of `pane` has now. A login that is gone, or one the pane did not know, keeps the name the pane was started with.
    pub(super) fn account_of(&self, pane: &OpenPane) -> String {
        if pane.login.is_empty() {
            return pane.account.clone();
        }
        self.sources
            .account_rows()
            .into_iter()
            .find(|row| row.agent == pane.agent && row.home == pane.login)
            .map_or_else(|| pane.account.clone(), |row| row.name)
    }

    /// The folder of the login `name`, which stays when the login gets another name; empty when there is no such login.
    fn login_home(&self, agent: Agent, name: &str) -> String {
        self.sources
            .account_rows()
            .into_iter()
            .find(|row| row.agent == agent && row.name == name)
            .map(|row| row.home)
            .unwrap_or_default()
    }

    /// Takes the state that another window saved since the last look; returns true when there was one.
    fn refresh_state(&mut self) -> bool {
        let stamp = State::stamp();
        if stamp == self.state_seen {
            return false;
        }
        self.state_seen = stamp;
        match State::read() {
            Ok(state) => {
                self.state = state;
                self.relist();
                true
            }
            Err(error) => {
                self.notice = Some(format!("cannot read the list state: {error}"));
                false
            }
        }
    }

    /// Says which sessions this window holds, when they changed or the last time is `windows::BEAT` ago.
    fn say_held(&mut self) {
        let mut sessions: Vec<String> = self
            .panes
            .iter()
            .filter_map(|pane| pane.session_id.clone())
            .collect();
        sessions.sort();
        sessions.dedup();
        let due = self
            .held_said
            .as_ref()
            .is_none_or(|(said, at)| *said != sessions || at.elapsed() >= windows::BEAT);
        if !due {
            return;
        }
        if let Err(error) = windows::publish(&self.home, &sessions) {
            self.notice = Some(format!(
                "cannot tell other Ceiba windows which sessions are open here: {error}"
            ));
        }
        self.held_said = Some((sessions, std::time::Instant::now()));
    }

    /// What the screen says about the rules of `pane`: the hooks of the pane report the folder they read, and whether only a new launch can load the rest.
    fn rules_mark(&self, pane: &OpenPane) -> RulesMark {
        let status = pane.status.as_ref();
        if status.is_some_and(|status| status.rules_reopen) {
            return RulesMark::Reopen;
        }
        let read_now = status
            .map(|status| status.rules.as_str())
            .filter(|rules| !rules.is_empty())
            .and_then(|rules| Path::new(rules).file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .or_else(|| pane.rules.clone());
        match (read_now, &self.rules_now) {
            (Some(read_now), Some(now)) if read_now != *now => RulesMark::Pending,
            _ => RulesMark::Now,
        }
    }

    /// The lines to tell the user outside the window since the last call.
    pub fn take_alerts(&mut self) -> Vec<String> {
        std::mem::take(&mut self.alerts)
    }

    /// The folder the list is about: the chosen one, or the folder Ceiba started in.
    pub fn scope_folder(&self) -> PathBuf {
        self.folder
            .clone()
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_default()
    }

    /// Asks Ceiba to type the continue prompt into the session under the cursor when its usage limit resets; a second press takes that back.
    fn go_on_after_limit(&mut self) {
        let Some(row) = self.selected_row().cloned() else {
            return;
        };
        let Some(index) = self
            .panes
            .iter()
            .position(|pane| pane.session_id.as_deref() == Some(row.id.as_str()))
        else {
            self.notice = Some("Only an open session can go on by itself.".to_string());
            return;
        };
        let state = self.pane_state(&self.panes[index]);
        let pane = &mut self.panes[index];
        let said = match state {
            _ if pane.go_on => {
                pane.go_on = false;
                format!("Ceiba will not continue {} by itself.", row.title)
            }
            RowState::Limit { auto: false, .. } => {
                pane.go_on = true;
                format!(
                    "When the limit of {} resets, Ceiba sends the continue prompt. Press g again to take that back.",
                    row.title
                )
            }
            RowState::Limit { auto: true, .. } => {
                "Claude Code continues this session by itself after the reset.".to_string()
            }
            _ => "This works on a session that a usage limit stopped.".to_string(),
        };
        self.notice = Some(said);
    }

    /// Opens the list of saved prompts for the marked sessions, or for the session under the cursor.
    fn pick_prompt(&mut self) {
        let ids: Vec<String> = if self.multi && !self.marked.is_empty() {
            self.marked.clone()
        } else {
            self.selected_row()
                .map(|row| row.id.clone())
                .into_iter()
                .collect()
        };
        if ids.is_empty() {
            return;
        }
        let names = ceiba_core::list_prompts();
        if names.is_empty() {
            self.notice = Some(format!(
                "No saved prompt. Put a `<name>.md` file in {}.",
                show_folder(Some(&ceiba_core::default_prompts_dir()))
            ));
            return;
        }
        self.dialog = Some(Dialog::Prompts {
            names,
            selected: 0,
            ids,
        });
    }

    /// Types the saved prompt `name` into each open session of `ids` that is not busy, and says how many got it.
    fn send_saved(&mut self, name: &str, ids: &[String]) {
        let prompt = ceiba_core::load_prompt(name, "");
        if prompt.trim().is_empty() {
            self.notice = Some(format!("The prompt `{name}` is empty."));
            return;
        }
        let (mut sent, mut busy, mut closed) = (0, 0, 0);
        for id in ids {
            let Some(index) = self
                .panes
                .iter()
                .position(|pane| pane.session_id.as_deref() == Some(id.as_str()))
            else {
                closed += 1;
                continue;
            };
            if self.pane_state(&self.panes[index]).live() {
                busy += 1;
            } else if send_prompt(&mut self.panes[index].pty, &prompt) {
                sent += 1;
            }
        }
        let mut said = format!(
            "Sent `{name}` to {sent} session{}.",
            if sent == 1 { "" } else { "s" }
        );
        if busy > 0 {
            let _ = write!(said, " {busy} busy, skipped.");
        }
        if closed > 0 {
            let _ = write!(said, " {closed} not open, skipped.");
        }
        self.notice = Some(said);
    }

    /// The usage reading of the login a pane runs on.
    fn usage_of(&self, pane: &OpenPane) -> Option<&Usage> {
        let account = self.account_of(pane);
        self.usage
            .iter()
            .find(|usage| usage.agent == Some(pane.agent) && usage.account == account)
    }

    /// The state that a tab and a row show for an open pane: the hooks, a usage limit from the transcript or the rollout, then the screen text.
    pub fn pane_state(&self, pane: &OpenPane) -> RowState {
        state_of(pane, self.usage_of(pane), Utc::now())
    }

    /// Saves the settings of the screen dialog and lays the panes out again when their place changed.
    fn apply_settings(&mut self, settings: Settings) {
        let moved =
            settings.navigator != self.settings.navigator || settings.pane != self.settings.pane;
        self.settings = settings;
        self.notice = Some(match settings.save(&self.home) {
            Ok(()) => format!(
                "Saved in {}.",
                show_folder(Some(&settings::path(&self.home)))
            ),
            Err(error) => format!("cannot save the settings: {error}"),
        });
        if moved {
            let (cols, rows) = self.size;
            self.resize(cols, rows);
        }
    }

    /// Opens the first screen: the CLIs found, the logins, the sessions, the rules and the folders to open.
    pub fn welcome(&mut self) {
        let clis = [Agent::Claude, Agent::Codex]
            .into_iter()
            .map(|agent| (agent, dialog::cli_version(agent.program())))
            .collect();
        self.dialog = Some(Dialog::Welcome(Welcome {
            clis,
            start: self.started_in.clone(),
            selected: 0,
        }));
    }

    /// The rows of the workspace dialog that match `text`: every workspace first, then each folder where an active session started, with the active sessions under it, most first; temporary folders go last.
    pub fn workspace_rows(&self, text: &str) -> Vec<WorkspaceRow> {
        let protected: HashSet<String> = self
            .panes
            .iter()
            .filter_map(|pane| pane.session_id.clone())
            .collect();
        let now = self.now();
        let active: Vec<&Session> = self
            .sessions
            .iter()
            .filter(|session| !session.is_subagent && !session.cwd.as_os_str().is_empty())
            .filter(|session| self.state.is_active_session(session, now, &protected))
            .collect();
        let mut rows: Vec<WorkspaceRow> = Vec::new();
        for session in &active {
            if rows
                .iter()
                .any(|row| row.folder.as_ref() == Some(&session.cwd))
            {
                continue;
            }
            let under: Vec<&&Session> = active
                .iter()
                .filter(|other| other.cwd.starts_with(&session.cwd))
                .collect();
            rows.push(WorkspaceRow {
                folder: Some(session.cwd.clone()),
                active: under.len(),
                last: under
                    .iter()
                    .filter_map(|other| model::last_human(&self.state, other))
                    .max(),
                temporary: temporary_folder(&session.cwd),
            });
        }
        rows.sort_by(|a, b| {
            a.temporary
                .cmp(&b.temporary)
                .then(b.active.cmp(&a.active))
                .then(b.last.cmp(&a.last))
        });
        let needle = text.trim().to_lowercase();
        if needle.is_empty() {
            rows.insert(
                0,
                WorkspaceRow {
                    folder: None,
                    active: active.len(),
                    last: None,
                    temporary: false,
                },
            );
            return rows;
        }
        rows.retain(|row| {
            show_folder(row.folder.as_deref())
                .to_lowercase()
                .contains(&needle)
        });
        rows
    }

    /// The folders the first screen offers: every workspace, the start folder, then the folders of the newest sessions.
    pub fn welcome_folders(&self, view: &Welcome) -> Vec<Option<PathBuf>> {
        let mut choices: Vec<Option<PathBuf>> = vec![None];
        if let Some(start) = &view.start {
            choices.push(Some(start.clone()));
        }
        let mut sessions: Vec<&Session> = self.sessions.iter().collect();
        sessions.sort_by_key(|session| std::cmp::Reverse(model::last_human(&self.state, session)));
        for session in sessions {
            let folder = Some(session.cwd.clone());
            if choices.len() >= WELCOME_FOLDERS + 2 {
                break;
            }
            if !session.cwd.as_os_str().is_empty() && !choices.contains(&folder) {
                choices.push(folder);
            }
        }
        choices
    }

    /// Reads the sessions and the usage again and rebuilds the list.
    pub fn rescan(&mut self) {
        if self.sources.scan_in_background() {
            self.scanning = true;
            return;
        }
        let sessions = self.sources.sessions();
        self.take_sessions(sessions);
    }

    /// Takes the sessions of a background scan when one finished; returns true when the list changed.
    pub fn poll_scan(&mut self) -> bool {
        if self.sources.take_measured(&mut self.sessions) {
            self.relist();
            return true;
        }
        let checked = self.poll_login_check();
        match self.sources.poll_sessions() {
            Some(sessions) => {
                self.scanning = false;
                self.take_sessions(sessions);
                true
            }
            None => checked,
        }
    }

    fn take_sessions(&mut self, sessions: Vec<Session>) {
        self.sessions = sessions;
        let stamp = self.sources.rules_stamp();
        if stamp != self.flow_stamp {
            self.flow_stamp = stamp;
            self.flow_set = std::cell::OnceCell::new();
            self.saved.clear();
            self.rules_now = self.sources.rules_now();
        }
        if !self.newer_binary && self.sources.binary_replaced() {
            self.newer_binary = true;
            self.notice = Some(NEWER_BINARY.to_string());
        }
        if self.newer_binary {
            self.rules_now = None;
        }
        let open: Vec<PathBuf> = self
            .panes
            .iter()
            .filter_map(|pane| pane.session_id.as_deref())
            .filter_map(|id| self.sessions.iter().find(|session| session.id == id))
            .map(|session| session.file.clone())
            .collect();
        self.sources.measure(open);
        if self.state.resolve_pending(&self.sessions) {
            let sessions = self.sessions.clone();
            if let Ok(state) = State::update(|state| {
                state.resolve_pending(&sessions);
            }) {
                self.state = state;
                self.state_seen = State::stamp();
            }
        }
        self.adopt();
        self.relist();
    }

    /// Ties sessions found on disk to the new sessions this Ceiba started, for CLIs whose hooks did not report.
    fn adopt(&mut self) {
        let known: HashSet<String> = self
            .panes
            .iter()
            .filter_map(|pane| pane.session_id.clone())
            .collect();
        let mut learned: Vec<(String, String)> = Vec::new();
        let mut bound: Vec<(String, Launched)> = Vec::new();
        let mut kept = Vec::new();
        for launched in std::mem::take(&mut self.launched) {
            let found = self.sessions.iter().find(|session| {
                session.agent == launched.agent
                    && session.cwd == launched.cwd
                    && session.started_at.is_some_and(|at| at >= launched.after)
                    && !known.contains(&session.id)
                    && !learned.iter().any(|(id, _)| *id == session.id)
            });
            match found {
                Some(session) => {
                    if let Some(pane) = self
                        .panes
                        .iter_mut()
                        .find(|pane| pane.pane == launched.pane && pane.session_id.is_none())
                    {
                        pane.session_id = Some(session.id.clone());
                    }
                    learned.push((session.id.clone(), launched.permission.clone()));
                    bound.push((session.id.clone(), launched));
                }
                None => kept.push(launched),
            }
        }
        self.launched = kept;
        learned.retain(|(_, permission)| permission != "CLI default");
        if !learned.is_empty() {
            self.change_state(move |state| {
                for (id, permission) in &learned {
                    state.set_permission(id, permission);
                }
            });
        }
        self.bind_labels(bound);
    }

    /// Gives each session the label of the pane that started it, and drops that queued label.
    fn bind_labels(&mut self, bound: Vec<(String, Launched)>) {
        let bound: Vec<(String, Launched)> = bound
            .into_iter()
            .filter(|(_, launched)| !launched.label.is_empty())
            .collect();
        if bound.is_empty() {
            return;
        }
        self.change_state(move |state| {
            for (id, launched) in &bound {
                if state.label_for(id).is_none() {
                    state.set_label(id, &launched.label);
                }
                state.remove_pending_label(launched.agent.as_str(), &launched.cwd, &launched.label);
            }
        });
    }

    /// Starts a verifier for each pane that waits for one, and tells a pane the verdict when its verifier ended.
    fn run_verifiers(&mut self) {
        let wanted: Vec<(String, Agent, PathBuf, String)> = self
            .panes
            .iter()
            .filter(|pane| {
                pane.status
                    .as_ref()
                    .is_some_and(|status| status.verify_wanted)
            })
            .filter_map(|pane| {
                let id = pane.session_id.clone()?;
                let cwd = PathBuf::from(&pane.status.as_ref()?.cwd);
                (!self.verifiers.iter().any(|verifier| verifier.source == id))
                    .then(|| (id, pane.agent, cwd, self.title_of(pane)))
            })
            .collect();
        for (id, agent, cwd, title) in wanted {
            self.start_verifier(&id, agent, cwd, &title);
        }
        for verifier in &mut self.verifiers {
            let state = self
                .panes
                .iter()
                .find(|pane| pane.pane == verifier.pane)
                .map(|pane| pane.status.as_ref().map(|status| status.state));
            // A verifier that ends within one look never shows as working, so a verdict in the flow state of the session also says that it ended.
            let judged = || {
                self.panes
                    .iter()
                    .find(|pane| pane.session_id.as_deref() == Some(verifier.source.as_str()))
                    .and_then(|pane| read_flow(&self.home, pane.agent, &verifier.source).ok())
                    .is_some_and(|state| state.verdict_now().is_some())
            };
            match state {
                None => verifier.ended = true,
                Some(Some(PaneState::Working | PaneState::NeedsApproval)) => verifier.worked = true,
                Some(Some(PaneState::Idle | PaneState::NoProof | PaneState::Ended)) => {
                    verifier.ended = verifier.worked || judged();
                }
                Some(_) => {}
            }
        }
        let ended: Vec<Verifier> = self
            .verifiers
            .iter()
            .filter(|verifier| verifier.ended)
            .cloned()
            .collect();
        for verifier in ended {
            let Some(index) = self
                .panes
                .iter()
                .position(|pane| pane.session_id.as_deref() == Some(verifier.source.as_str()))
            else {
                self.verifiers.retain(|kept| kept.source != verifier.source);
                continue;
            };
            if self.pane_state(&self.panes[index]).live() {
                continue;
            }
            let agent = self.panes[index].agent;
            let state = read_flow(&self.home, agent, &verifier.source).unwrap_or_default();
            let said = match state.verdict_now() {
                Some(verdict) if verdict.passed => format!(
                    "Ceiba: the verifier ({}) ran the proof of this session again and it passed: {}. Go on with the pull request.",
                    verdict.by,
                    verdict.commands.join(", ")
                ),
                Some(verdict) => format!(
                    "Ceiba: the verifier ({}) could not repeat the proof of this session: no command passed for {}. Find out why before you open the pull request.",
                    verdict.by,
                    verdict.missing.join(", ")
                ),
                None => "Ceiba: the verifier ended without a verdict. Tell the user.".to_string(),
            };
            send_prompt(&mut self.panes[index].pty, &said);
            self.verifiers.retain(|kept| kept.source != verifier.source);
        }
    }

    /// Starts a session of the other CLI in `cwd` that runs the proving commands of the session `id` again and changes no file.
    fn start_verifier(&mut self, id: &str, agent: Agent, cwd: PathBuf, title: &str) {
        let other = match agent {
            Agent::Claude => Agent::Codex,
            Agent::Codex => Agent::Claude,
        };
        let entry = |pane: &str| Verifier {
            source: id.to_string(),
            pane: pane.to_string(),
            worked: false,
            ended: false,
        };
        let Some(account) = self.sources.accounts(other).into_iter().next() else {
            self.notice = Some(format!(
                "No {} login, so nothing verifies {title}.",
                other.as_str()
            ));
            self.verifiers.push(Verifier {
                ended: true,
                ..entry("")
            });
            return;
        };
        let state = read_flow(&self.home, agent, id).unwrap_or_default();
        let commands: Vec<String> = state
            .proving_groups()
            .iter()
            .filter_map(|group| state.newest_of(group))
            .filter(|(_, passed)| *passed)
            .map(|(command, _)| format!("- {command}"))
            .collect();
        let asked = if commands.is_empty() {
            "Find the test command of this project and run it.".to_string()
        } else {
            format!("Run each of these commands:\n{}", commands.join("\n"))
        };
        let prompt = format!(
            "You verify the work of another session in this folder. Change no file. {asked}\nRun each command as the last command of its shell call, with no pipe after it. Then report each result in one line."
        );
        let request = LaunchRequest {
            agent: other,
            account,
            permission: "CLI default".to_string(),
            cwd,
            resume: None,
            prompt: Some(prompt),
            pane: String::new(),
            verifies: Some(format!("{}:{id}", agent.as_str())),
            finish: None,
            keep: None,
        };
        let (current, mode, zoomed) = (self.current, self.mode, self.zoomed);
        match self.launch(request, format!("verify · {title}")) {
            Ok(()) => {
                let pane = self.panes.last().map(|pane| pane.pane.clone());
                self.verifiers.push(entry(pane.as_deref().unwrap_or("")));
                self.current = current;
                self.mode = mode;
                self.zoomed = zoomed;
                let (cols, rows) = self.size;
                self.resize(cols, rows);
                self.notice = Some(format!("A {} session verifies {title}.", other.as_str()));
            }
            Err(error) => {
                self.notice = Some(format!("cannot start the verifier: {error}"));
                self.verifiers.push(Verifier {
                    ended: true,
                    ..entry("")
                });
            }
        }
    }

    /// Takes a new reading of the pull requests of the folder; true when the list changed.
    pub fn poll_pulls(&mut self) -> bool {
        let folder = self.folder.clone().or_else(|| self.started_in.clone());
        match self.sources.pulls(folder.as_deref()) {
            Some(rows) if rows != self.pulls => {
                self.pulls = rows;
                self.relist();
                true
            }
            _ => false,
        }
    }

    /// Takes in what the folder search of an open folder tree found; true when the tree must be drawn again.
    pub fn poll_folders(&mut self) -> bool {
        match &mut self.dialog {
            Some(Dialog::Folders { picker, .. }) => picker.poll(),
            _ => false,
        }
    }

    /// Reads the status file of every open pane.
    pub fn refresh_status(&mut self) -> bool {
        let mut changed = false;
        let mut learned: Vec<(String, String)> = Vec::new();
        let mut bound: Vec<(String, Launched)> = Vec::new();
        for pane in &mut self.panes {
            let Ok(status) = read_status(&self.home, &pane.pane) else {
                continue;
            };
            if status.session_id.is_empty() && status.rules_error.is_none() {
                continue;
            }
            if status.session_id.is_empty() {
                if pane.status.as_ref() != Some(&status) {
                    pane.status = Some(status);
                    changed = true;
                }
                continue;
            }
            if pane.status.as_ref() != Some(&status) {
                if pane.session_id.as_deref() != Some(status.session_id.as_str())
                    && pane.permission != "CLI default"
                {
                    learned.push((status.session_id.clone(), pane.permission.clone()));
                }
                pane.session_id = Some(status.session_id.clone());
                let name = pane.pane.clone();
                if let Some(at) = self
                    .launched
                    .iter()
                    .position(|launched| launched.pane == name)
                {
                    bound.push((status.session_id.clone(), self.launched.remove(at)));
                }
                pane.status = Some(status);
                changed = true;
            }
        }
        self.bind_labels(bound);
        for pane in &mut self.panes {
            let reported = pane
                .status
                .as_ref()
                .and_then(|status| status.transcript_path.clone())
                .map(PathBuf::from);
            let transcript = reported.clone().or_else(|| {
                let id = pane.session_id.as_deref()?;
                let session = self.sessions.iter().find(|session| session.id == id)?;
                Some(session.file.clone())
            });
            match (pane.agent, transcript, reported) {
                (Agent::Claude, Some(file), _) => changed |= pane.limits.poll(&file),
                (Agent::Codex, _, Some(file)) if pane.turn.is_none() => {
                    let since = Utc::now()
                        - chrono::Duration::from_std(pane.started.elapsed()).unwrap_or_default();
                    pane.turn = Some(
                        crate::term::turn_status::TurnStatusReader::new_from_start_since(
                            file, since,
                        ),
                    );
                }
                _ => {}
            }
            if let Some(turn) = pane.turn.as_mut() {
                changed |= turn.poll();
            }
        }
        self.run_verifiers();
        let mut delivered: Vec<crate::sync::PeerSync> = Vec::new();
        for pane in &mut self.panes {
            let ready = reported(pane).is_some()
                || (pane.started.elapsed() >= READY_WITHOUT_HOOKS
                    && !pane.pty.screen_status().busy);
            if !ready || pane.pending.is_none() {
                continue;
            }
            let Some(pending) = pane.pending.take() else {
                continue;
            };
            let sent = if pane.pty.bracketed_paste_enabled() {
                pane.pty.paste_and_submit(&pending.bytes)
            } else {
                pane.pty.send(&pending.bytes)
            };
            if sent {
                delivered.extend(pending.sync);
            }
        }
        if !delivered.is_empty() {
            self.change_state(move |state| {
                for sync in &delivered {
                    crate::sync::acknowledge(state, sync);
                }
            });
            self.notice = Some("Sent the new work of the linked sessions.".to_string());
        }
        if !learned.is_empty() {
            self.change_state(move |state| {
                for (id, permission) in &learned {
                    state.set_permission(id, permission);
                }
            });
        }
        let read = self.refresh_state();
        if changed && !read {
            self.relist();
        }
        self.say_held();
        changed || read
    }

    /// Rebuilds the list from what is already loaded; the cursor stays on the same session or topic.
    pub fn relist(&mut self) {
        let kept = self.listing.lines.get(self.selected).and_then(line_key);
        let statuses: HashMap<String, PaneStatus> = self
            .panes
            .iter()
            .filter_map(|pane| Some((pane.session_id.clone()?, pane.status.clone()?)))
            .collect();
        let now = Utc::now();
        let panes: Vec<PaneLine> = self
            .panes
            .iter()
            .map(|pane| PaneLine {
                session_id: pane.session_id.clone(),
                agent: pane.agent,
                title: self.title_of(pane),
                account: self.account_of(pane),
                state: self.pane_state(pane),
                since: now - chrono::Duration::from_std(pane.started.elapsed()).unwrap_or_default(),
                pane_id: pane.pane.clone(),
                rules_error: pane
                    .status
                    .as_ref()
                    .is_some_and(|status| status.rules_error.is_some()),
                rules: self.rules_mark(pane),
            })
            .collect();
        let flows = self.flow_set.get_or_init(|| self.sources.flows()).as_ref();
        let home = &self.home;
        let cache = std::cell::RefCell::new(std::mem::take(&mut self.saved));
        let saved = |session: &Session| -> Option<PaneStatus> {
            let flows = flows?;
            let file = crate::hook::session_dir(home, session.agent, &session.id).join("flow.json");
            let changed = std::fs::metadata(&file)
                .and_then(|meta| meta.modified())
                .ok()?;
            let mut cache = cache.borrow_mut();
            if let Some((at, status)) = cache.get(&session.id) {
                if *at == changed {
                    return status.clone();
                }
            }
            let status = crate::hook::read_flow(home, session.agent, &session.id)
                .ok()
                .map(|state| crate::hook::saved_status(flows, &state))
                .filter(|status| status.flow.is_some());
            cache.insert(session.id.clone(), (changed, status.clone()));
            status
        };
        let sources = &self.sources;
        let account = |session: &Session| sources.account_of(session);
        let measured = |session: &Session| sources.is_measured(session);
        let inputs = Inputs {
            state: &self.state,
            statuses: &statuses,
            panes: &panes,
            saved: &saved,
            account_of: &account,
            measured: &measured,
            folder: self.folder.as_deref(),
            show_archived: self.show_archived,
            query: &self.query,
            now,
            pulls: &self.pulls,
        };
        self.listing = listing(&self.sessions, &inputs);
        self.saved = cache.into_inner();
        let found = kept.and_then(|key| {
            self.listing
                .lines
                .iter()
                .position(|line| line_key(line).as_ref() == Some(&key))
        });
        let last = self.listing.lines.len().saturating_sub(1);
        self.selected = found.unwrap_or(self.selected).min(last);
        if self
            .listing
            .lines
            .get(self.selected)
            .is_some_and(|line| !line.selectable())
        {
            self.move_selection(1);
        }
    }

    /// Puts the cursor of the list on the row of the pane `index`.
    fn select_pane(&mut self, index: usize) {
        if let Some(at) = self
            .listing
            .lines
            .iter()
            .position(|line| matches!(line, Line::Session(row) if row.pane == Some(index)))
        {
            self.selected = at;
        }
    }

    /// Moves the cursor of the list by `step` rows, skipping dividers.
    pub fn step_selection(&mut self, step: isize) {
        self.move_selection(step);
    }

    /// Moves one page, stopping at the first or the last row.
    fn move_page(&mut self, step: isize) {
        let lines = &self.listing.lines;
        let Some(last) = lines.len().checked_sub(1) else {
            return;
        };
        let mut at = self.selected.saturating_add_signed(step).min(last);
        while !lines[at].selectable() {
            let back = if step > 0 {
                at.checked_sub(1)
            } else {
                Some(at + 1).filter(|&next| next <= last)
            };
            let Some(back) = back else {
                return;
            };
            at = back;
        }
        self.selected = at;
    }

    fn move_selection(&mut self, step: isize) {
        let lines = &self.listing.lines;
        let mut at = self.selected;
        loop {
            at = match at.checked_add_signed(step) {
                Some(next) if next < lines.len() => next,
                _ => return,
            };
            if lines[at].selectable() {
                self.selected = at;
                return;
            }
        }
    }

    /// The list row of the session `id`, when the list shows it.
    pub fn row(&self, id: &str) -> Option<&Row> {
        self.listing.lines.iter().find_map(|line| match line {
            Line::Session(row) if row.id == id => Some(row),
            _ => None,
        })
    }

    /// The sessions whose title, label, folder or id holds `query`, newest first, and how many sessions were searched.
    pub fn find_results(&self, query: &str) -> (Vec<Found>, usize) {
        let needle = query.trim().to_lowercase();
        let searched: Vec<&Session> = self
            .sessions
            .iter()
            .filter(|session| !session.is_subagent)
            .collect();
        let total = searched.len();
        if needle.is_empty() {
            return (Vec::new(), total);
        }
        let now = self.now();
        let mut found: Vec<(Option<DateTime<Utc>>, Found)> = searched
            .into_iter()
            .filter_map(|session| {
                let label = self.state.label_for(&session.id).unwrap_or("");
                let title = if label.is_empty() {
                    session.title.clone()
                } else {
                    label.to_string()
                };
                let haystack = format!(
                    "{}\n{}\n{}\n{}",
                    session.title,
                    label,
                    session.cwd.display(),
                    session.id
                )
                .to_lowercase();
                if !haystack.contains(&needle) {
                    return None;
                }
                let archived = self.state.is_session_archived(session);
                let open = self
                    .panes
                    .iter()
                    .find(|pane| pane.session_id.as_deref() == Some(session.id.as_str()));
                let state = open.map_or(RowState::NotOpen, |pane| self.pane_state(pane));
                let last = model::last_human(&self.state, session);
                let (words, color) = dialog::found_state(state, archived, &ago(last, now));
                Some((
                    last,
                    Found {
                        id: session.id.clone(),
                        agent: session.agent,
                        title,
                        state: words,
                        color,
                        archived,
                    },
                ))
            })
            .collect();
        found.sort_by_key(|(last, _)| std::cmp::Reverse(*last));
        (found.into_iter().map(|(_, found)| found).collect(), total)
    }

    /// The choices of the topic dialog: every topic by name, then no topic, then a new one.
    pub fn topic_choices(&self) -> Vec<TopicChoice> {
        let mut out: Vec<TopicChoice> = self
            .state
            .categories_by_name()
            .into_iter()
            .map(|(id, name)| TopicChoice::Existing {
                id: id.to_string(),
                name: name.to_string(),
                sessions: self.state.sessions_in_category(id).len(),
            })
            .collect();
        out.push(TopicChoice::None);
        out.push(TopicChoice::New);
        out
    }

    /// The session row under the cursor; an open pane whose session has no id yet is not one.
    pub fn selected_row(&self) -> Option<&Row> {
        match self.listing.lines.get(self.selected) {
            Some(Line::Session(row)) if !row.id.is_empty() => Some(row),
            _ => None,
        }
    }

    fn session(&self, id: &str) -> Option<&Session> {
        self.sessions.iter().find(|session| session.id == id)
    }

    fn change_state(&mut self, change: impl FnOnce(&mut State)) {
        match State::update(change) {
            Ok(state) => {
                self.state = state;
                self.state_seen = State::stamp();
            }
            Err(error) => self.notice = Some(format!("cannot save the list: {error}")),
        }
        self.relist();
    }

    /// Starts a pane for `request`.
    pub fn launch(&mut self, mut request: LaunchRequest, title: String) -> io::Result<()> {
        self.counter += 1;
        request.pane = pane_name(self.counter);
        let command = self.sources.command(&request)?;
        let rules = command
            .env
            .set
            .iter()
            .find(|(name, _)| name == "CEIBA_RULES")
            .and_then(|(_, dir)| Path::new(dir).file_name())
            .map(|name| name.to_string_lossy().into_owned());
        let (rows, cols) = self.pane_size();
        let pty = Pty::spawn(&command, &request.pane, rows, cols)
            .map_err(|error| io::Error::other(error.to_string()))?;
        if let Some(id) = &request.resume {
            let session = self.session(id).cloned();
            let id = id.clone();
            self.change_state(move |state| match &session {
                Some(session) => state.record_session_use(session, Utc::now()),
                None => state.record_use(&id, Utc::now()),
            });
        }
        let login = self.login_home(request.agent, &request.account);
        let mut pane = OpenPane::new(
            request.pane,
            request.resume.clone(),
            request.agent,
            title,
            request.account,
            request.permission,
            pty,
        );
        pane.login = login;
        pane.rules = rules;
        self.panes.push(pane);
        self.current = self.panes.len() - 1;
        self.mode = Mode::Session;
        self.zoomed = false;
        let (cols, rows) = self.size;
        self.resize(cols, rows);
        if let Some(warning) = self.sources.take_rules_warning() {
            self.notice = Some(warning);
        }
        self.say_held();
        Ok(())
    }

    fn open_row(&mut self, id: &str) {
        if let Some(index) = self
            .panes
            .iter()
            .position(|pane| pane.session_id.as_deref() == Some(id))
        {
            self.current = index;
            self.mode = Mode::Session;
            return;
        }
        let Some(session) = self.session(id).cloned() else {
            return;
        };
        let account = self.sources.account_of(&session);
        let title = model::session_title(&self.state, &session);
        if self.twice.as_deref() != Some(id) {
            if let Some(pid) = windows::elsewhere(&self.home).get(id) {
                self.twice = Some(id.to_string());
                self.notice = Some(format!(
                    "{title} is open in another Ceiba window (process {pid}). Work on it there, or press enter again to open it here too."
                ));
                return;
            }
        }
        self.twice = None;
        let request = LaunchRequest {
            agent: session.agent,
            account,
            permission: self
                .state
                .permission_for(id)
                .unwrap_or("CLI default")
                .to_string(),
            cwd: session.cwd.clone(),
            resume: Some(session.id.clone()),
            prompt: None,
            pane: String::new(),
            verifies: None,
            finish: None,
            keep: None,
        };
        let sync = crate::sync::thread_sync(&self.state, &self.sessions, &session)
            .or_else(|| crate::sync::category_sync(&self.state, &self.sessions, &session, false));
        if let Err(error) = self.launch(request, title) {
            self.notice = Some(format!("cannot open the session: {error}"));
            return;
        }
        if session.agent == Agent::Codex {
            if let Some(pane) = self.panes.last_mut() {
                pane.turn = Some(crate::term::turn_status::TurnStatusReader::new(
                    session.file,
                ));
            }
        }
        if let (Some(sync), Some(pane)) = (sync, self.panes.last_mut()) {
            pane.pending = Some(PendingInput {
                bytes: sync.input.clone(),
                sync: Some(sync),
            });
        }
    }

    /// The size a new pane gets: its place in the grid once it joins the open panes.
    pub fn pane_size(&self) -> (u16, u16) {
        let (cols, rows) = self.size;
        let count = self.panes.len() + 1;
        mouse::body_size(
            cols,
            rows,
            self.usage_rows(rows),
            count,
            count - 1,
            &self.settings,
        )
    }

    /// The rows the usage block takes under the panes of a screen `rows` high.
    pub fn usage_rows(&self, rows: u16) -> u16 {
        ui::session_usage_height(rows, self.usage.len())
    }

    /// Reads the usage again; when the number of accounts changed, the usage block under the panes changes height, so every pane is resized.
    pub fn read_usage(&mut self) {
        let before = self.usage.len();
        self.usage = self.sources.usage();
        if self.usage.len() != before {
            let (cols, rows) = self.size;
            self.resize(cols, rows);
        }
    }

    /// Resizes every pane to its place on the current screen; a zoomed pane takes the whole screen.
    pub fn resize(&mut self, cols: u16, rows: u16) {
        self.size = (cols, rows);
        let count = self.panes.len();
        let footer = self.usage_rows(rows);
        for (index, pane) in self.panes.iter_mut().enumerate() {
            let (rows, cols) = if self.zoomed && index == self.current {
                let body =
                    mouse::layout(cols, rows, footer, count, Some(index), &self.settings)[0].2;
                (body.height.max(3), body.width.max(10))
            } else {
                mouse::body_size(cols, rows, footer, count, index, &self.settings)
            };
            pane.pty.resize(rows, cols);
        }
    }

    /// The tabs of the session screen.
    pub fn tabs(&self) -> Vec<Tab> {
        self.panes
            .iter()
            .map(|pane| {
                let status = pane.status.as_ref();
                Tab {
                    title: self.title_of(pane),
                    state: self.pane_state(pane),
                    agent: pane.agent,
                    account: self.account_of(pane),
                    working: pane.working_since.map(|since| since.elapsed()),
                    fresh_request: pane.request.as_ref().is_some_and(|(_, seen)| !seen),
                    asking: status.and_then(|status| status.asking.clone()),
                    ended: status
                        .and_then(|status| DateTime::parse_from_rfc3339(&status.updated_at).ok())
                        .map(|at| at.with_timezone(&Utc)),
                    flow: status.and_then(|status| status.flow.clone()),
                    rules_error: status.is_some_and(|status| status.rules_error.is_some()),
                    doing: status.and_then(|status| status.doing.clone()),
                    verdict: status
                        .and_then(|status| status.verdict.as_ref())
                        .map(|verdict| (verdict.by.clone(), verdict.passed)),
                    keep: status
                        .and_then(|status| status.keep)
                        .map(|keep| (keep.used, keep.tries, keep.stopped)),
                    limit_kind: stopped_on_limit(pane)
                        .ok()
                        .flatten()
                        .and_then(|stopped| stopped.kind),
                    proof: status.and_then(|status| {
                        status
                            .stages
                            .iter()
                            .filter(|stage| stage.met)
                            .filter_map(|stage| Some((stage.name.clone(), stage.proof.clone()?)))
                            .max_by_key(|(_, proof)| proof.seq)
                    }),
                }
            })
            .collect()
    }

    /// The head and status lines of a pane.
    pub fn frame(&self, index: usize) -> Option<PaneFrame> {
        let pane = self.panes.get(index)?;
        let session = pane.session_id.as_deref().and_then(|id| self.session(id));
        let status = pane.status.as_ref();
        let usage = self.usage_of(pane).cloned().unwrap_or_else(|| Usage {
            missing: Some("usage not read yet".to_string()),
            ..Usage::default()
        });
        Some(PaneFrame {
            title: self.title_of(pane),
            state: self.pane_state(pane),
            agent: pane.agent,
            account: self.account_of(pane),
            permission: pane.permission.clone(),
            flow: status.and_then(|status| status.flow.clone()),
            stages: status
                .map(|status| {
                    status
                        .stages
                        .iter()
                        .map(|stage| (stage.name.clone(), stage.met))
                        .collect()
                })
                .unwrap_or_default(),
            refusals: status.map_or(0, |status| status.refusals),
            tokens: session.map_or(0, |session| session.tokens.fresh()),
            context: session.and_then(|session| session.context_pct),
            // Claude Code draws the model in its own status line, which Ceiba attaches.
            model: session
                .filter(|_| pane.agent == Agent::Codex)
                .and_then(|session| self.sources.model_of(session)),
            usage,
            rules_error: status.and_then(|status| status.rules_error.clone()),
            hooks_silent: status.is_none() && pane.started.elapsed() >= HOOKS_EXPECTED,
            rules: self.rules_mark(pane),
            go_on: pane.go_on,
            place: (index + 1, self.panes.len()),
            working: pane.working_since.map(|since| since.elapsed()),
            fresh_request: pane.request.as_ref().is_some_and(|(_, seen)| !seen),
        })
    }

    /// Keeps a notice of background work until the screen shows no notice.
    pub fn notice_later(&mut self, text: String) {
        self.later_notice = Some(text);
    }

    /// Shows the waiting notice of background work once no notice is on the screen; returns true when it did.
    pub fn show_later_notice(&mut self) -> bool {
        if self.notice.is_some() || self.later_notice.is_none() {
            return false;
        }
        self.notice = self.later_notice.take();
        true
    }

    /// Handles one key press.
    pub fn key(&mut self, key: KeyEvent) {
        self.notice = None;
        if self.dialog.is_some() {
            self.dialog_key(key);
            return;
        }
        match self.mode {
            Mode::List => self.list_key(key),
            Mode::Session => self.session_key(key),
        }
    }

    /// Sends pasted text to the pane or the open text field.
    pub fn paste(&mut self, text: &str) {
        let folder_line =
            matches!(&self.dialog, Some(Dialog::New(form)) if form.field == Field::Folder);
        if folder_line {
            if let Some(Dialog::New(mut form)) = self.dialog.take() {
                let folder = PathBuf::from(expand_home(text.trim()));
                if let Some(folder) = std::path::absolute(&folder)
                    .ok()
                    .filter(|folder| folder.is_dir())
                {
                    form.start = Start::Picked(folder);
                    self.bind_login(&mut form);
                } else {
                    self.notice = Some(format!("{} is not a folder", folder.display()));
                }
                self.dialog = Some(Dialog::New(form));
            }
            return;
        }
        if let Some(dialog) = &mut self.dialog {
            dialog.type_text(text);
            return;
        }
        if self.mode == Mode::Session {
            if let Some(pane) = self.panes.get_mut(self.current) {
                pane.pty.paste(text);
            }
        }
    }

    fn list_key(&mut self, key: KeyEvent) {
        let key = keys::shortcut(key);
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl {
            match key.code {
                KeyCode::Char('c') => self.quit = true,
                KeyCode::Char('x') if !self.panes.is_empty() => self.mode = Mode::Session,
                KeyCode::Char('r') => {
                    self.notice = Some(self.sources.refresh_usage());
                    self.read_usage();
                }
                _ => {}
            }
            return;
        }
        if self.multi
            && matches!(
                key.code,
                KeyCode::Char('n' | 'e' | 'h' | 'x' | 'i' | 'c' | 'f' | 'g')
            )
        {
            self.notice =
                Some("multi-select: finish with enter or cancel with esc first".to_string());
            return;
        }
        let page = self.list_page();
        match key.code {
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Up | KeyCode::Char('k') => self.move_selection(-1),
            KeyCode::Down | KeyCode::Char('j') => self.move_selection(1),
            KeyCode::PageUp | KeyCode::Char('[') => self.move_page(-page),
            KeyCode::PageDown | KeyCode::Char(']') => self.move_page(page),
            KeyCode::Right | KeyCode::Char('l') => self.step_into_topic(),
            KeyCode::Left => self.step_out_of_topic(),
            KeyCode::Esc if self.multi => {
                self.multi = false;
                self.marked.clear();
            }
            KeyCode::Esc => {
                if self.query.is_empty() && !self.show_archived {
                    self.folder = None;
                    self.selected = 0;
                }
                self.query.clear();
                self.show_archived = false;
                self.relist();
            }
            KeyCode::Char('v') => {
                self.multi = !self.multi;
                self.marked.clear();
            }
            KeyCode::Char(' ') if self.multi => {
                if let Some(id) = self.selected_row().map(|row| row.id.clone()) {
                    match self.marked.iter().position(|marked| *marked == id) {
                        Some(at) => {
                            self.marked.remove(at);
                        }
                        None => self.marked.push(id),
                    }
                }
            }
            KeyCode::Enter => {
                self.list_enter();
                self.multi = false;
            }
            KeyCode::Char('n') => self.dialog = Some(Dialog::New(self.new_session_form())),
            KeyCode::Char('/') => self.dialog = Some(Dialog::Find(FindView::default())),
            KeyCode::Char('r') => self.measure_selected(),
            KeyCode::Char('p') => self.open_rules(),
            KeyCode::Char('y') => {
                self.dialog = Some(Dialog::Evidence(
                    self.selected_row().map(|row| row.id.clone()),
                ));
            }
            KeyCode::Char('m') => {
                let since = Utc::now() - chrono::Duration::days(7);
                self.dialog = Some(Dialog::Repeated {
                    rows: dialog::repeated(&self.home, Some(since)),
                    week: true,
                    selected: 0,
                });
            }
            KeyCode::Char('u') => self.dialog = Some(Dialog::Usage(AccountsView::new())),
            KeyCode::Char('w' | 'd') => {
                self.dialog = Some(Dialog::Workspaces {
                    text: String::new(),
                    selected: 0,
                });
            }
            KeyCode::Char('a') => {
                self.show_archived = !self.show_archived;
                self.relist();
            }
            KeyCode::Char('e') => {
                if let Some(row) = self.selected_row() {
                    let label = self.state.label_for(&row.id).unwrap_or("").to_string();
                    self.dialog = Some(Dialog::Label {
                        id: row.id.clone(),
                        text: label,
                    });
                }
            }
            KeyCode::Char('t') => {
                if let Some(Line::Topic { id, .. }) = self.listing.lines.get(self.selected) {
                    self.dialog = Some(Dialog::TopicMenu {
                        id: id.clone(),
                        selected: 0,
                        rename: None,
                    });
                    return;
                }
                let ids: Vec<String> = if self.multi && !self.marked.is_empty() {
                    self.marked.clone()
                } else {
                    self.selected_row()
                        .map(|row| row.id.clone())
                        .into_iter()
                        .collect()
                };
                if let Some(first) = ids.first() {
                    let choices = self.topic_choices();
                    let current = self.state.category_of(first).map(str::to_string);
                    let selected = choices
                        .iter()
                        .position(|choice| match (choice, &current) {
                            (TopicChoice::Existing { id, .. }, Some(topic)) => id == topic,
                            (TopicChoice::None, None) => true,
                            _ => false,
                        })
                        .unwrap_or(0);
                    let sync = current
                        .as_deref()
                        .is_none_or(|topic| self.state.category_auto_sync(topic));
                    self.dialog = Some(Dialog::Topic {
                        ids,
                        text: String::new(),
                        selected,
                        sync,
                    });
                }
            }
            KeyCode::Char('i') => {
                if let Some(id) = self.selected_row().map(|row| row.id.clone()) {
                    let on = !self.state.is_in_progress(&id);
                    self.change_state(move |state| state.set_in_progress(&id, on));
                }
            }
            KeyCode::Char('x') => {
                if let Some(row) = self.selected_row() {
                    self.dialog = Some(Dialog::Archive {
                        id: row.id.clone(),
                        title: row.title.clone(),
                        restore: row.archived,
                    });
                }
            }
            KeyCode::Char('h') => {
                if let Some(row) = self.selected_row().cloned() {
                    let mut form = self.new_session_form();
                    form.handoff_of = Some(row.id.clone());
                    form.agent = match row.agent {
                        Agent::Claude => Agent::Codex,
                        Agent::Codex => Agent::Claude,
                    };
                    form.start = Start::Picked(PathBuf::from(&row.cwd));
                    form.bound = self.logins_bound_to(&form.folder());
                    form.label = format!("(handoff) {}", row.title);
                    form.reset_choices(self.sources.as_ref());
                    self.dialog = Some(Dialog::New(form));
                }
            }
            KeyCode::Char('c') => self.catch_up(),
            KeyCode::Char('f') => self.reopen(),
            KeyCode::Char('g') => self.go_on_after_limit(),
            KeyCode::Char('s') => self.pick_prompt(),
            KeyCode::Char('o') => {
                self.dialog = Some(Dialog::Screen(ScreenView::new(self.settings)));
            }
            KeyCode::Char('?') => self.dialog = Some(Dialog::Help),
            _ => {}
        }
    }

    /// Sends the new work of the other sessions of a topic to each of its open panes.
    fn sync_topic_now(&mut self, topic: &str) {
        let members = self.state.sessions_in_category(topic);
        let mut sent = 0;
        for index in 0..self.panes.len() {
            let Some(id) = self.panes[index].session_id.clone() else {
                continue;
            };
            if !members.contains(&id) {
                continue;
            }
            let Some(session) = self.session(&id).cloned() else {
                continue;
            };
            if let Some(sync) =
                crate::sync::category_sync(&self.state, &self.sessions, &session, true)
            {
                self.panes[index].pending = Some(PendingInput {
                    bytes: sync.input.clone(),
                    sync: Some(sync),
                });
                sent += 1;
            }
        }
        self.notice = Some(match sent {
            0 => "No open session of this topic has new work to receive.".to_string(),
            count => format!("Sending the new work of the topic to {count} open sessions."),
        });
    }

    /// How many lines one page of the list moves.
    fn list_page(&self) -> isize {
        let (_, rows) = self.size;
        let page = usize::from(rows)
            .saturating_sub(7 + self.usage.len())
            .max(1);
        isize::try_from(page).unwrap_or(isize::MAX)
    }

    /// Measures the tokens of the session under the cursor.
    fn measure_selected(&mut self) {
        let Some(row) = self.selected_row().cloned() else {
            return;
        };
        if let Some(file) = self.session(&row.id).map(|session| session.file.clone()) {
            self.sources.measure(vec![file]);
            self.notice = Some(format!("Measuring the tokens of {}…", row.title));
        }
    }

    /// `→` on a topic: unfold it, or step onto its first session when it is open.
    fn step_into_topic(&mut self) {
        if let Some(Line::Topic { id, collapsed, .. }) = self.listing.lines.get(self.selected) {
            if *collapsed {
                let id = id.clone();
                self.change_state(move |state| state.set_collapsed(&id, false));
            } else {
                self.move_selection(1);
            }
        }
    }

    /// `←` folds the topic the cursor is in and steps out to its header.
    fn step_out_of_topic(&mut self) {
        let header = self.listing.lines[..=self
            .selected
            .min(self.listing.lines.len().saturating_sub(1))]
            .iter()
            .rposition(|line| matches!(line, Line::Topic { .. }));
        let inside = match self.listing.lines.get(self.selected) {
            Some(Line::Topic { .. }) => true,
            Some(Line::Session(row)) => row.in_topic,
            _ => false,
        };
        if let (true, Some(at)) = (inside, header) {
            if let Some(Line::Topic { id, .. }) = self.listing.lines.get(at) {
                let id = id.clone();
                self.selected = at;
                self.change_state(move |state| state.set_collapsed(&id, true));
            }
        }
    }

    /// Sends the catch-up prompt to the open session under the cursor; a busy session needs a second press.
    fn catch_up(&mut self) {
        let Some(row) = self.selected_row().cloned() else {
            return;
        };
        let Some(index) = self
            .panes
            .iter()
            .position(|pane| pane.session_id.as_deref() == Some(row.id.as_str()))
        else {
            self.notice = Some(
                "Catch-up works on an open session. Press enter to open it first.".to_string(),
            );
            return;
        };
        let busy = self.pane_state(&self.panes[index]).live();
        if busy && self.catchup_pending.as_deref() != Some(row.id.as_str()) {
            self.catchup_pending = Some(row.id);
            self.notice =
                Some("The session is busy. Press c again to send the catch-up anyway.".to_string());
            return;
        }
        self.catchup_pending = None;
        let prompt = ceiba_core::load_prompt("catchup", CATCHUP_PROMPT);
        let sent = send_prompt(&mut self.panes[index].pty, &prompt);
        self.notice = Some(if sent {
            format!("Catch-up sent to {}.", row.title)
        } else {
            "cannot send the catch-up".to_string()
        });
    }

    /// Closes the open session under the cursor and opens it again, so that all of it runs on the rules of now; a busy session needs a second press.
    fn reopen(&mut self) {
        let Some(row) = self.selected_row().cloned() else {
            return;
        };
        let Some(index) = self
            .panes
            .iter()
            .position(|pane| pane.session_id.as_deref() == Some(row.id.as_str()))
        else {
            self.notice = Some(
                "Only an open session is opened again. A closed session gets the rules of now when you open it."
                    .to_string(),
            );
            return;
        };
        if self.newer_binary {
            self.notice = Some(NEWER_BINARY.to_string());
            return;
        }
        if self.rules_mark(&self.panes[index]) == RulesMark::Now {
            self.notice = Some("This session already has the rules of now.".to_string());
            return;
        }
        let busy = self.pane_state(&self.panes[index]).live();
        if busy && self.reopen_pending.as_deref() != Some(row.id.as_str()) {
            self.reopen_pending = Some(row.id.clone());
            self.notice = Some(
                "The session is busy. Press f again to end it and open it again on the rules of now."
                    .to_string(),
            );
            return;
        }
        self.reopen_pending = None;
        self.close_pane(index);
        self.open_row(&row.id);
    }

    fn list_enter(&mut self) {
        if let Some(Line::Topic { id, collapsed, .. }) = self.listing.lines.get(self.selected) {
            let (id, collapsed) = (id.clone(), *collapsed);
            self.change_state(move |state| state.set_collapsed(&id, !collapsed));
            return;
        }
        if let Some(Line::Pull(row)) = self.listing.lines.get(self.selected) {
            match row.session.clone() {
                Some(id) if self.session(&id).is_some() => self.open_row(&id),
                _ => {
                    self.notice = Some(format!(
                        "No session of this list made #{}; nothing to open.",
                        row.number
                    ));
                }
            }
            return;
        }
        if let Some(Line::Session(row)) = self.listing.lines.get(self.selected) {
            let pane = row.pane.filter(|index| *index < self.panes.len());
            if let (Some(index), true) = (pane, self.marked.is_empty()) {
                self.current = index;
                self.mode = Mode::Session;
                return;
            }
        }
        let ids: Vec<String> = if self.marked.is_empty() {
            self.selected_row()
                .map(|row| row.id.clone())
                .into_iter()
                .collect()
        } else {
            std::mem::take(&mut self.marked)
        };
        let mut opened: Vec<usize> = Vec::new();
        for id in &ids {
            self.open_row(id);
            if self.mode == Mode::Session && !opened.contains(&self.current) {
                opened.push(self.current);
            }
        }
        if opened.len() >= 2 {
            self.current = opened[0];
            self.zoomed = false;
            let (cols, rows) = self.size;
            self.resize(cols, rows);
        }
    }

    fn session_key(&mut self, key: KeyEvent) {
        let only_ctrl = key.modifiers.contains(KeyModifiers::CONTROL)
            && !key
                .modifiers
                .intersects(KeyModifiers::ALT | KeyModifiers::SUPER);
        if only_ctrl {
            match keys::shortcut(key).code {
                KeyCode::Char('x') => {
                    self.mode = Mode::List;
                    self.relist();
                    self.select_pane(self.current);
                    return;
                }
                KeyCode::Char('q') => {
                    self.close_pane(self.current);
                    return;
                }
                KeyCode::Char('z') => {
                    self.toggle_zoom();
                    return;
                }
                KeyCode::Char('w') => {
                    self.cycle(1);
                    return;
                }
                KeyCode::Char('y') => {
                    self.copy_links();
                    return;
                }
                _ => {}
            }
        }
        let plain = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER);
        if self.panes.len() >= 2 && plain {
            match key.code {
                KeyCode::Tab => {
                    self.cycle(1);
                    return;
                }
                KeyCode::BackTab => {
                    self.cycle(-1);
                    return;
                }
                _ => {}
            }
        }
        let Some(pane) = self.panes.get_mut(self.current) else {
            self.mode = Mode::List;
            return;
        };
        if key.code == KeyCode::PageUp && key.modifiers.contains(KeyModifiers::SHIFT) {
            pane.pty.scroll_by(10);
            return;
        }
        if key.code == KeyCode::PageDown && key.modifiers.contains(KeyModifiers::SHIFT) {
            pane.pty.scroll_by(-10);
            return;
        }
        if let Some(bytes) = keys::encode_terminal_key(key, pane.agent) {
            pane.pty.scroll_reset();
            for chunk in pane.pty.filtered_key_chunks(&bytes) {
                pane.pty.send(&chunk);
            }
        }
    }

    /// Moves the focus to the next or the previous open pane.
    fn cycle(&mut self, step: isize) {
        let count = self.panes.len();
        if count >= 2 {
            let turn = step.unsigned_abs() % count;
            let next = if step >= 0 {
                (self.current + turn) % count
            } else {
                (self.current + count - turn) % count
            };
            self.switch(next);
        }
    }

    /// Shows the focused pane alone, or every pane again.
    fn toggle_zoom(&mut self) {
        if self.panes.is_empty() {
            return;
        }
        self.zoomed = !self.zoomed;
        let (cols, rows) = self.size;
        self.resize(cols, rows);
    }

    /// Copies the links on the focused pane's screen; several links open a picker.
    fn copy_links(&mut self) {
        let Some(pane) = self.panes.get(self.current) else {
            return;
        };
        let text = pane
            .pty
            .parser()
            .lock()
            .map(|parser| parser.screen().contents())
            .unwrap_or_default();
        let links = keys::links_in(&text);
        match links.as_slice() {
            [] => self.notice = Some("No link on this screen.".to_string()),
            [one] => {
                self.copied = Some(one.clone());
                self.notice = Some(format!("Copied {one}"));
            }
            _ => self.dialog = Some(Dialog::Links { links, selected: 0 }),
        }
    }

    fn switch(&mut self, index: usize) {
        if index < self.panes.len() && index != self.current {
            self.current = index;
            if self.zoomed {
                let (cols, rows) = self.size;
                self.resize(cols, rows);
            }
        }
    }

    /// Closes a pane; the session keeps its transcript and stays in the list.
    pub fn close_pane(&mut self, index: usize) {
        if index >= self.panes.len() {
            return;
        }
        let mut pane = self.panes.remove(index);
        pane.pty.kill();
        self.zoomed = false;
        self.current = self.current.min(self.panes.len().saturating_sub(1));
        if self.panes.is_empty() {
            self.mode = Mode::List;
        }
        let (cols, rows) = self.size;
        self.resize(cols, rows);
        self.relist();
    }

    /// Drops the panes whose program ended.
    pub fn reap(&mut self) -> bool {
        let ended: Vec<usize> = self
            .panes
            .iter_mut()
            .enumerate()
            .filter_map(|(index, pane)| (!pane.pty.is_alive()).then_some(index))
            .collect();
        for index in ended.iter().rev() {
            let pane = self.panes.remove(*index);
            self.notice = Some(format!("{} ended", self.title_of(&pane)));
        }
        if !ended.is_empty() {
            self.zoomed = false;
            let (cols, rows) = self.size;
            self.resize(cols, rows);
            self.current = self.current.min(self.panes.len().saturating_sub(1));
            if self.panes.is_empty() {
                self.mode = Mode::List;
            }
            self.relist();
        }
        !ended.is_empty()
    }

    /// The login bound to `folder`, for each CLI that has one.
    fn logins_bound_to(&self, folder: &Path) -> Vec<(Agent, String)> {
        [Agent::Claude, Agent::Codex]
            .into_iter()
            .filter_map(|agent| {
                self.state
                    .login_for(agent.as_str(), folder)
                    .map(|login| (agent, login.to_string()))
            })
            .collect()
    }

    /// Takes the login bound to the folder the form starts in, when that folder has one for the CLI of the form; otherwise the login stays.
    fn bind_login(&self, form: &mut NewSession) {
        form.bound = self.logins_bound_to(&form.folder());
        if let Some(index) = form
            .bound
            .iter()
            .find(|(agent, _)| *agent == form.agent)
            .and_then(|(_, login)| form.accounts.iter().position(|name| name == login))
        {
            form.account = index;
        }
    }

    /// The folder tree for `form`: it starts from the home, with the cursor on the folder the form starts in.
    fn picker_for(&self, form: &NewSession) -> Picker {
        let recent = folders::recent(
            self.sessions
                .iter()
                .map(|session| (session.cwd.clone(), model::last_human(&self.state, session))),
        );
        Picker::new(
            self.start_home.clone(),
            self.start_home.clone(),
            recent,
            &form.folder(),
        )
    }

    /// Applies a key to the folder tree. Returns the form when the tree closes, with the picked folder in it.
    fn picker_key(
        &mut self,
        form: &mut NewSession,
        picker: &mut Picker,
        key: KeyEvent,
    ) -> Option<NewSession> {
        match picker.key(key)? {
            Picked::Folder(folder) => {
                form.start = Start::Picked(folder);
                self.bind_login(form);
                Some(form.clone())
            }
            Picked::Back => Some(form.clone()),
            Picked::Home(folder) => {
                self.make_home(&folder);
                picker.home.clone_from(&self.start_home);
                form.home.clone_from(&self.start_home);
                self.bind_login(form);
                None
            }
        }
    }

    /// Makes `folder` the folder that new sessions start in. The folder that is the home already, or the home folder of the user, takes the home back to `~`.
    fn make_home(&mut self, folder: &Path) {
        let back = folder == self.start_home || folder == self.user_home;
        if back && self.start_home == self.user_home {
            self.notice = Some("New sessions start in ~ already.".to_string());
            return;
        }
        let kept = (!back).then_some(folder);
        if let Err(error) = settings::save_session_home(&self.home, kept, &self.user_home) {
            self.notice = Some(format!("cannot save where new sessions start: {error}"));
            return;
        }
        self.start_home = kept.map_or_else(|| self.user_home.clone(), Path::to_path_buf);
        self.notice = Some(match kept {
            Some(folder) => format!(
                "New sessions start in {} now, and the folder tree starts there. Press ~ on it again to go back to ~.",
                show_folder(Some(folder))
            ),
            None => "New sessions start in ~ again.".to_string(),
        });
    }

    fn new_session_form(&self) -> NewSession {
        let bound = self.logins_bound_to(&self.start_home);
        let mut form = NewSession {
            agent: Agent::Claude,
            account: 0,
            accounts: Vec::new(),
            permission: 0,
            permissions: Vec::new(),
            home: self.start_home.clone(),
            start: Start::Home { picked: None },
            label: String::new(),
            field: Field::Agent,
            handoff_of: None,
            rules: self.sources.rules_summary(),
            branch: String::new(),
            prompt: String::new(),
            finish: String::new(),
            keep: false,
            bound,
        };
        if let Some(folder) = &self.folder {
            form.start = Start::Picked(folder.clone());
        }
        form.reset_choices(self.sources.as_ref());
        form
    }

    fn open_rules(&mut self) {
        let target = match self.mode {
            Mode::Session => self
                .panes
                .get(self.current)
                .and_then(|pane| pane.session_id.clone()),
            Mode::List => self.selected_row().map(|row| row.id.clone()),
        };
        self.dialog = Some(Dialog::Rules(target));
    }

    /// The status of the session `id` when it runs in a pane here.
    pub fn status_of(&self, id: &str) -> Option<&PaneStatus> {
        self.panes
            .iter()
            .find(|pane| pane.session_id.as_deref() == Some(id))
            .and_then(|pane| pane.status.as_ref())
    }

    fn dialog_key(&mut self, key: KeyEvent) {
        let Some(mut dialog) = self.dialog.take() else {
            return;
        };
        if key.code == KeyCode::Esc && !matches!(dialog, Dialog::Folders { .. }) {
            if let Dialog::Usage(view) = &mut dialog {
                if view.step != AccountStep::Browse {
                    view.step = AccountStep::Browse;
                    self.dialog = Some(dialog);
                }
            }
            return;
        }
        match &mut dialog {
            Dialog::Find(view) => match key.code {
                KeyCode::Up => view.selected = view.selected.saturating_sub(1),
                KeyCode::Down => {
                    let (results, _) = self.find_results(&view.query);
                    let last = results.len().min(dialog::FIND_SHOWN).saturating_sub(1);
                    view.selected = (view.selected + 1).min(last);
                }
                KeyCode::Enter => {
                    let (results, _) = self.find_results(&view.query);
                    if let Some(found) = results.get(view.selected).cloned() {
                        if found.archived {
                            let session = self.session(&found.id).cloned();
                            let id = found.id.clone();
                            self.change_state(move |state| match &session {
                                Some(session) => state.set_session_archived(session, false),
                                None => state.set_archived(&id, false),
                            });
                        }
                        self.open_row(&found.id);
                    }
                    return;
                }
                _ => {
                    dialog::edit(&mut view.query, key);
                    view.selected = 0;
                }
            },
            Dialog::Label { id, text } => {
                if key.code == KeyCode::Enter {
                    let (id, text) = (id.clone(), text.trim().to_string());
                    self.change_state(move |state| state.set_label(&id, &text));
                    return;
                }
                dialog::edit(text, key);
            }
            Dialog::Topic {
                ids,
                text,
                selected,
                sync,
            } => {
                let choices = self.topic_choices();
                let last = choices.len().saturating_sub(1);
                let on_new = matches!(choices.get(*selected), Some(TopicChoice::New));
                match key.code {
                    KeyCode::Up => *selected = selected.saturating_sub(1),
                    KeyCode::Down => *selected = (*selected + 1).min(last),
                    KeyCode::Char(' ') if !on_new || text.is_empty() => *sync = !*sync,
                    KeyCode::Enter => {
                        let name = match choices.get(*selected) {
                            Some(TopicChoice::Existing { name, .. }) => name.clone(),
                            Some(TopicChoice::New) => text.trim().to_string(),
                            _ => String::new(),
                        };
                        if on_new && name.is_empty() {
                            self.notice = Some("Type a name for the new topic.".to_string());
                            self.dialog = Some(dialog);
                            return;
                        }
                        let (ids, on) = (ids.clone(), *sync);
                        self.change_state(move |state| {
                            for id in &ids {
                                assign_topic(state, id, &name);
                            }
                            if let Some(topic) = ids.first().and_then(|id| state.category_of(id)) {
                                let topic = topic.to_string();
                                state.set_category_auto_sync(&topic, on);
                            }
                        });
                        self.multi = false;
                        self.marked.clear();
                        return;
                    }
                    _ if on_new => dialog::edit(text, key),
                    KeyCode::Char(_) | KeyCode::Backspace => {
                        if let Some(new) = choices
                            .iter()
                            .position(|choice| *choice == TopicChoice::New)
                        {
                            *selected = new;
                        }
                        dialog::edit(text, key);
                    }
                    _ => {}
                }
            }
            Dialog::TopicMenu {
                id,
                selected,
                rename,
            } => {
                if let Some(text) = rename {
                    if key.code == KeyCode::Enter {
                        let (id, name) = (id.clone(), text.trim().to_string());
                        self.change_state(move |state| {
                            state.rename_category(&id, &name);
                        });
                        return;
                    }
                    dialog::edit(text, key);
                } else {
                    match keys::shortcut(key).code {
                        KeyCode::Up | KeyCode::Char('k') => *selected = selected.saturating_sub(1),
                        KeyCode::Down | KeyCode::Char('j') => {
                            *selected = (*selected + 1).min(dialog::TOPIC_MENU.len() - 1);
                        }
                        KeyCode::Char('q') => return,
                        KeyCode::Enter | KeyCode::Char(' ') => {
                            let id = id.clone();
                            match *selected {
                                0 => {
                                    let on = !self.state.category_auto_sync(&id);
                                    self.change_state(move |state| {
                                        state.set_category_auto_sync(&id, on);
                                    });
                                    self.notice = Some(format!(
                                        "Context sync is {} for this topic.",
                                        if on { "on" } else { "off" }
                                    ));
                                    return;
                                }
                                1 => {
                                    self.sync_topic_now(&id);
                                    return;
                                }
                                2 => {
                                    let name =
                                        self.state.category_name(&id).unwrap_or("").to_string();
                                    *rename = Some(name);
                                }
                                _ => {
                                    self.change_state(move |state| {
                                        state.remove_category(&id);
                                    });
                                    self.notice = Some(
                                        "Removed the topic. Its sessions stay in the list."
                                            .to_string(),
                                    );
                                    return;
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            Dialog::Workspaces { text, selected } => match key.code {
                KeyCode::Up => *selected = selected.saturating_sub(1),
                KeyCode::Down => {
                    let last = self.workspace_rows(text).len().saturating_sub(1);
                    *selected = (*selected + 1).min(last);
                }
                KeyCode::Enter => {
                    let rows = self.workspace_rows(text);
                    let typed = text.trim();
                    let path = PathBuf::from(expand_home(typed));
                    let a_path = typed.starts_with('/') || typed.starts_with('~');
                    let chosen = match rows.get(*selected) {
                        _ if a_path && path.is_dir() => Some(Some(path)),
                        Some(row) => Some(row.folder.clone()),
                        None if typed.is_empty() => Some(None),
                        None => None,
                    };
                    match chosen {
                        Some(folder) => {
                            self.folder = folder;
                            self.selected = 0;
                            self.relist();
                            return;
                        }
                        None => {
                            self.notice = Some(format!("the folder {typed} does not exist"));
                        }
                    }
                }
                _ => {
                    dialog::edit(text, key);
                    *selected = 0;
                }
            },
            Dialog::Prompts {
                names,
                selected,
                ids,
            } => match keys::shortcut(key).code {
                KeyCode::Up | KeyCode::Char('k') => *selected = selected.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') => {
                    *selected = (*selected + 1).min(names.len().saturating_sub(1));
                }
                KeyCode::Enter => {
                    if let Some(name) = names.get(*selected) {
                        let (name, ids) = (name.clone(), ids.clone());
                        self.send_saved(&name, &ids);
                    }
                    return;
                }
                _ => {}
            },
            Dialog::Repeated {
                rows,
                week,
                selected,
            } => match keys::shortcut(key).code {
                KeyCode::Up | KeyCode::Char('k') => *selected = selected.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') => {
                    *selected = (*selected + 1).min(rows.len().saturating_sub(1));
                }
                KeyCode::Char('w') => {
                    *week = !*week;
                    let since = week.then(|| Utc::now() - chrono::Duration::days(7));
                    *rows = dialog::repeated(&self.home, since);
                    *selected = 0;
                }
                KeyCode::Enter => {
                    let newest = rows.get(*selected).and_then(|row| row.sessions.first());
                    let at = newest.and_then(|id| {
                        self.listing
                            .lines
                            .iter()
                            .position(|line| matches!(line, Line::Session(row) if row.id == *id))
                    });
                    match at {
                        Some(at) => self.selected = at,
                        None => {
                            self.notice = Some("That session is not in this list.".to_string());
                        }
                    }
                    return;
                }
                _ => {}
            },
            Dialog::Links { links, selected } => match keys::shortcut(key).code {
                KeyCode::Up | KeyCode::Char('k') => *selected = selected.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') => {
                    *selected = (*selected + 1).min(links.len().saturating_sub(1));
                }
                KeyCode::Enter => {
                    if let Some(link) = links.get(*selected) {
                        self.copied = Some(link.clone());
                        self.notice = Some(format!("Copied {link}"));
                    }
                    return;
                }
                KeyCode::Char('a') => {
                    self.copied = Some(links.join("\n"));
                    self.notice = Some(format!("Copied {} links", links.len()));
                    return;
                }
                _ => {}
            },
            Dialog::Archive { id, restore, .. } => {
                if key.code == KeyCode::Enter || keys::shortcut(key).code == KeyCode::Char('y') {
                    let (id, archive) = (id.clone(), !*restore);
                    if let Some(index) = self
                        .panes
                        .iter()
                        .position(|pane| pane.session_id.as_deref() == Some(&id))
                    {
                        self.close_pane(index);
                    }
                    let session = self.session(&id).cloned();
                    self.change_state(move |state| match &session {
                        Some(session) => state.set_session_archived(session, archive),
                        None => state.set_archived(&id, archive),
                    });
                    self.notice = Some(if archive {
                        "Archived 1 session. Find it with / or a.".to_string()
                    } else {
                        "Restored 1 session.".to_string()
                    });
                    return;
                }
                if keys::shortcut(key).code == KeyCode::Char('n') {
                    return;
                }
            }
            Dialog::Rules(target) => {
                if keys::shortcut(key).code == KeyCode::Char('e') {
                    let folder = self.home.join("pack");
                    let opener = if cfg!(target_os = "macos") {
                        "open"
                    } else {
                        "xdg-open"
                    };
                    self.notice = Some(
                        match std::process::Command::new(opener).arg(&folder).spawn() {
                            Ok(_) => format!("Opened {}", show_folder(Some(&folder))),
                            Err(error) => format!("cannot open {}: {error}", folder.display()),
                        },
                    );
                }
                if keys::shortcut(key).code == KeyCode::Char('w') {
                    if let Some(id) = target.clone() {
                        let agent = self.session(&id).map(|session| session.agent).or_else(|| {
                            self.panes
                                .iter()
                                .find(|pane| pane.session_id.as_deref() == Some(id.as_str()))
                                .map(|pane| pane.agent)
                        });
                        if let Some(agent) = agent {
                            self.notice = Some(match waive(&self.home, agent, &id) {
                                Ok(()) => "The gate of this session is open.".to_string(),
                                Err(error) => format!("cannot open the gate: {error}"),
                            });
                        }
                    }
                    return;
                }
            }
            Dialog::Evidence(target) => {
                if keys::shortcut(key).code == KeyCode::Char('p') {
                    let target = target.clone();
                    self.dialog = Some(Dialog::Rules(target));
                    return;
                }
            }
            Dialog::Usage(view) => {
                if self.accounts_key(view, key) {
                    return;
                }
            }
            Dialog::Help => return,
            Dialog::Screen(view) => {
                if key.code == KeyCode::Enter {
                    let chosen = view.draft;
                    self.apply_settings(chosen);
                    return;
                }
                view.key(key);
            }
            Dialog::Welcome(view) => match keys::shortcut(key).code {
                KeyCode::Up | KeyCode::Char('k') => view.selected = view.selected.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') => {
                    let last = self.welcome_folders(view).len().saturating_sub(1);
                    view.selected = (view.selected + 1).min(last);
                }
                KeyCode::Enter => {
                    if let Some(choice) = self.welcome_folders(view).get(view.selected) {
                        self.folder.clone_from(choice);
                        self.relist();
                    }
                    return;
                }
                KeyCode::Char('a') => {
                    self.folder = None;
                    self.relist();
                    return;
                }
                KeyCode::Char('q') => {
                    self.quit = true;
                    return;
                }
                _ => {}
            },
            Dialog::Folders { form, picker } => {
                if let Some(back) = self.picker_key(form, picker, key) {
                    self.dialog = Some(Dialog::New(back));
                    return;
                }
            }
            Dialog::New(form) => {
                if key.code == KeyCode::Enter {
                    let form = form.clone();
                    self.start_new(form);
                    return;
                }
                match form.key(key, self.sources.as_ref()) {
                    Some(FormEvent::PickFolder) => {
                        let picker = self.picker_for(form);
                        self.dialog = Some(Dialog::Folders {
                            form: Box::new(form.clone()),
                            picker: Box::new(picker),
                        });
                        return;
                    }
                    Some(FormEvent::FolderChanged) => self.bind_login(form),
                    None => {}
                }
            }
        }
        self.dialog = Some(dialog);
    }

    /// Applies one change to the selected login and says how it went.
    /// Changes the login under the cursor and says what happened; returns true when the change was made.
    fn change_selected(
        &mut self,
        view: &AccountsView,
        rows: &[AccountRow],
        change: AccountChange,
    ) -> bool {
        let Some(row) = rows.get(view.selected) else {
            return false;
        };
        let changed = self.sources.change_account(row.agent, &row.name, change);
        let done = changed.is_ok();
        self.notice = Some(match changed {
            Ok(message) => message,
            Err(error) => format!("cannot change the login: {error}"),
        });
        self.read_usage();
        done
    }

    /// Takes the answer of a login check into the open usage dialog.
    pub fn poll_login_check(&mut self) -> bool {
        let Some(check) = self.sources.poll_login_check() else {
            return false;
        };
        let bound = self
            .sources
            .account_rows()
            .into_iter()
            .find(|row| row.agent == check.agent && row.name == check.name)
            .and_then(|row| row.bound);
        self.notice = Some(match &check.result {
            Ok((fingerprint, plan)) => match bound {
                Some(bound) if bound == *fingerprint => {
                    format!("`{}` holds the bound login ({plan}).", check.name)
                }
                Some(_) => format!(
                    "`{}` holds another login ({plan}) than the bound one. Press v again to bind this one.",
                    check.name
                ),
                None => format!("`{}` holds a {plan} login. Press v again to bind it.", check.name),
            },
            Err(error) => format!("cannot check the login of `{}`: {error}", check.name),
        });
        if let (Ok((fingerprint, _)), Some(Dialog::Usage(view))) = (&check.result, &mut self.dialog)
        {
            view.checked = Some((check.agent, check.name.clone(), fingerprint.clone()));
        }
        true
    }

    /// Handles a key of the usage dialog; returns true when the dialog closes.
    fn accounts_key(&mut self, view: &mut AccountsView, key: KeyEvent) -> bool {
        let rows = self.sources.account_rows();
        if key.modifiers.contains(KeyModifiers::CONTROL)
            && keys::shortcut(key).code == KeyCode::Char('r')
        {
            self.notice = Some(self.sources.refresh_usage());
            self.read_usage();
            return false;
        }
        match &mut view.step {
            AccountStep::Browse => match keys::shortcut(key).code {
                code if code != KeyCode::Char('x') && view.forget_armed => {
                    view.forget_armed = false;
                    self.notice = Some("Forgetting is called off.".to_string());
                }
                KeyCode::Char('q') => return true,
                KeyCode::Up | KeyCode::Char('k') => view.selected = view.selected.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') => {
                    view.selected = (view.selected + 1).min(rows.len().saturating_sub(1));
                }
                KeyCode::Char('a') => {
                    let agent = rows
                        .get(view.selected)
                        .map_or(Agent::Claude, |row| row.agent);
                    view.step = AccountStep::Add(AddLogin::new(agent));
                }
                KeyCode::Char('x')
                    if rows
                        .get(view.selected)
                        .is_some_and(|row| !row.machine_login) =>
                {
                    let row = &rows[view.selected];
                    if view.forget_armed {
                        view.forget_armed = false;
                        let forgotten = self.sources.forget_account(row.agent, &row.name);
                        if forgotten.is_ok() {
                            self.change_state(|state| {
                                state.move_folder_logins(row.agent.as_str(), &row.name, None);
                            });
                        }
                        self.notice = Some(match forgotten {
                            Ok(folder) => format!(
                                "Forgot `{}`. Its folder stays at {}.",
                                row.name,
                                folder.display()
                            ),
                            Err(error) => format!("cannot forget the login: {error}"),
                        });
                        view.selected = view.selected.saturating_sub(1);
                    } else {
                        view.forget_armed = true;
                        self.notice = Some(format!(
                            "Press x again to forget `{}`. Its folder stays on disk.",
                            row.name
                        ));
                    }
                }
                KeyCode::Char('x') => {
                    self.notice =
                        Some("The login on this machine cannot be forgotten.".to_string());
                }
                KeyCode::Enter => {
                    if let Some(row) = rows.get(view.selected) {
                        if row.disabled {
                            self.notice =
                                Some("This login is off; turn it on with d first.".to_string());
                        } else {
                            let mut form = self.new_session_form();
                            form.agent = row.agent;
                            form.reset_choices(self.sources.as_ref());
                            form.account = form
                                .accounts
                                .iter()
                                .position(|name| *name == row.name)
                                .unwrap_or(0);
                            form.field = Field::Label;
                            self.dialog = Some(Dialog::New(form));
                            return true;
                        }
                    }
                }
                KeyCode::Char('r') => {
                    if let Some(row) = rows.get(view.selected) {
                        view.step = AccountStep::Rename(row.name.clone());
                    }
                }
                KeyCode::Char('f') => {
                    if let Some(row) = rows.get(view.selected) {
                        let folder = self.scope_folder();
                        let (agent, name) = (row.agent, row.name.clone());
                        let mut bound = false;
                        self.change_state(|state| {
                            bound = state.toggle_folder_login(agent.as_str(), &folder, &name);
                        });
                        let place = show_folder(Some(&folder));
                        self.notice = Some(if bound {
                            format!(
                                "New {} sessions in {place} start on `{name}`.",
                                agent.as_str()
                            )
                        } else {
                            format!("{place} has no login of its own any more.")
                        });
                    }
                }
                KeyCode::Char('w') => {
                    self.change_selected(view, &rows, AccountChange::MakePrimary);
                }
                KeyCode::Char('d') => {
                    self.change_selected(view, &rows, AccountChange::ToggleDisabled);
                }
                KeyCode::Char('v') => {
                    if let Some(row) = rows.get(view.selected) {
                        let checked = view
                            .checked
                            .take()
                            .filter(|(agent, name, _)| *agent == row.agent && *name == row.name);
                        if let Some((_, _, fingerprint)) = checked {
                            self.change_selected(view, &rows, AccountChange::Bind(fingerprint));
                        } else {
                            self.sources.check_login(row.agent, &row.name);
                            self.notice = Some(format!("Checking the login of `{}`…", row.name));
                        }
                    }
                }
                KeyCode::Char('l') => {
                    if let Some(row) = rows.get(view.selected) {
                        self.log_in(row.agent, &row.name);
                        return true;
                    }
                }
                _ => {}
            },
            AccountStep::Add(form) => match key.code {
                KeyCode::Enter => {
                    let agent = form.agent;
                    match self.sources.add_account(agent, form.name.trim()) {
                        Ok(name) => {
                            self.log_in(agent, &name);
                            return true;
                        }
                        Err(error) => self.notice = Some(format!("cannot make the login: {error}")),
                    }
                }
                _ => form.key(key),
            },
            AccountStep::Rename(name) => match key.code {
                KeyCode::Enter => {
                    let new = name.trim().to_string();
                    view.step = AccountStep::Browse;
                    let renamed =
                        self.change_selected(view, &rows, AccountChange::Rename(new.clone()));
                    if let Some(row) = rows.get(view.selected).filter(|_| renamed) {
                        let said = self.notice.take();
                        self.change_state(|state| {
                            state.move_folder_logins(row.agent.as_str(), &row.name, Some(&new));
                        });
                        self.notice = self.notice.take().or(said);
                    }
                }
                _ => dialog::edit(name, key),
            },
        }
        false
    }

    /// Opens a pane that logs in to `account` and then starts a session there.
    fn log_in(&mut self, agent: Agent, account: &str) {
        self.counter += 1;
        let pane = pane_name(self.counter);
        let cwd = self
            .folder
            .clone()
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_default();
        let started = self
            .sources
            .login_command(agent, account, &cwd, &pane)
            .and_then(|command| {
                let (rows, cols) = self.pane_size();
                Pty::spawn(&command, &pane, rows, cols)
                    .map_err(|error| io::Error::other(error.to_string()))
            });
        match started {
            Ok(pty) => {
                let mut pane = OpenPane::new(
                    pane,
                    None,
                    agent,
                    format!("log in · {account}"),
                    account.to_string(),
                    "CLI default".to_string(),
                    pty,
                );
                pane.login = self.login_home(agent, account);
                self.panes.push(pane);
                self.current = self.panes.len() - 1;
                self.mode = Mode::Session;
                self.zoomed = false;
                let (cols, rows) = self.size;
                self.resize(cols, rows);
            }
            Err(error) => self.notice = Some(format!("cannot start the login: {error}")),
        }
    }

    fn start_new(&mut self, form: NewSession) {
        let account = form.accounts.get(form.account).cloned().unwrap_or_default();
        let permission = form
            .permissions
            .get(form.permission)
            .cloned()
            .unwrap_or_else(|| "CLI default".to_string());
        let cwd = form.folder();
        if !cwd.is_dir() {
            self.notice = Some(format!("the folder {} does not exist", cwd.display()));
            self.dialog = Some(Dialog::New(form));
            return;
        }
        let branch = form.branch.trim().to_string();
        let cwd = if branch.is_empty() || form.handoff_of.is_some() {
            cwd
        } else {
            match worktree::add(&cwd, &branch) {
                Ok(tree) => tree,
                Err(error) => {
                    self.notice = Some(format!("cannot make the worktree: {error}"));
                    self.dialog = Some(Dialog::New(form));
                    return;
                }
            }
        };
        let label = form.label.trim().to_string();
        let prepared = match form
            .handoff_of
            .as_ref()
            .and_then(|parent| self.session(parent).cloned())
        {
            Some(source) => match crate::handoff::prepare_initial_input(&source, form.agent) {
                Ok(prepared) => Some(prepared),
                Err(error) => {
                    self.notice = Some(format!("cannot prepare the handoff: {error}"));
                    return;
                }
            },
            None => None,
        };
        let prompt = Some(form.prompt.trim().to_string())
            .filter(|prompt| !prompt.is_empty() && form.handoff_of.is_none());
        let finish = Some(form.finish.trim().to_string())
            .filter(|finish| !finish.is_empty() && form.handoff_of.is_none());
        let keep = (form.keep && form.handoff_of.is_none()).then_some(dialog::KEEP_GOING);
        let request = LaunchRequest {
            agent: form.agent,
            account,
            permission,
            cwd: cwd.clone(),
            resume: None,
            prompt,
            pane: String::new(),
            verifies: None,
            finish,
            keep,
        };
        let title = if label.is_empty() {
            "new session".to_string()
        } else {
            label.clone()
        };
        let agent = form.agent;
        if let Err(error) = self.launch(request, title) {
            self.notice = Some(format!("cannot start the session: {error}"));
            return;
        }
        let now = Utc::now() - chrono::Duration::seconds(2);
        if let Some(pane) = self.panes.last() {
            self.launched.push(Launched {
                pane: pane.pane.clone(),
                agent,
                cwd: cwd.clone(),
                after: now,
                permission: pane.permission.clone(),
                label: label.clone(),
            });
        }
        let handoff = form.handoff_of;
        let artifact = prepared
            .as_ref()
            .map(|prepared| prepared.artifact.clone())
            .unwrap_or_default();
        if let (Some(prepared), Some(pane)) = (prepared, self.panes.last_mut()) {
            pane.pending = Some(PendingInput {
                bytes: prepared.input,
                sync: None,
            });
        }
        self.change_state(move |state| {
            if !label.is_empty() {
                state.add_pending_label(agent.as_str(), cwd.clone(), now, &label);
            }
            if let Some(parent) = &handoff {
                state.add_pending_handoff(
                    parent,
                    agent.as_str(),
                    cwd.clone(),
                    now,
                    artifact.clone(),
                );
            }
        });
    }

    /// The time used for the list.
    pub fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
}

/// Why a pane stopped on a usage limit: what the hooks, the transcript or the rollout say about it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stopped {
    pub resets_at: Option<i64>,
    pub auto: bool,
    pub kind: Option<String>,
    pub reset_seen: bool,
}

/// The time of the last hook event of a pane.
fn reported_at(status: &PaneStatus) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(&status.updated_at)
        .ok()
        .map(|at| at.with_timezone(&Utc))
}

/// The status of a pane as its hooks wrote it; a file that only marks a failed hook says nothing about the turn.
fn reported(pane: &OpenPane) -> Option<&PaneStatus> {
    pane.status
        .as_ref()
        .filter(|status| !status.started_at.is_empty())
}

/// The usage limit a pane stopped on, or `Err(())` when the CLI said it continues after the reset.
fn stopped_on_limit(pane: &OpenPane) -> Result<Option<Stopped>, ()> {
    let status = reported(pane);
    let reported = status.and_then(reported_at);
    let newer = |at: DateTime<Utc>| reported.is_none_or(|reported| at > reported);
    let working = status.is_none_or(|status| {
        matches!(
            status.state,
            crate::hook::PaneState::Working | crate::hook::PaneState::Starting
        )
    });
    let scan = pane.limits.scan();
    if let Some(limit) = status.and_then(|status| status.limit.as_ref()) {
        let since = DateTime::parse_from_rfc3339(&limit.at)
            .ok()
            .map(|at| at.with_timezone(&Utc));
        if scan
            .resumed
            .is_some_and(|resumed| since.is_none_or(|since| resumed > since))
        {
            return Err(());
        }
        let hit = scan.hit.as_ref();
        return Ok(Some(Stopped {
            resets_at: limit.resets_at.or(hit.and_then(|hit| hit.resets_at)),
            auto: !limit.manual && (limit.auto || hit.is_some_and(|hit| hit.auto)),
            kind: limit.kind.clone().or(hit.and_then(|hit| hit.kind.clone())),
            reset_seen: limit.reset_seen || hit.is_some_and(|hit| hit.reset_seen),
        }));
    }
    let opened =
        Utc::now() - chrono::Duration::from_std(pane.started.elapsed()).unwrap_or_default();
    let claude = scan.hit.as_ref().filter(|hit| working && hit.at >= opened);
    let codex = pane
        .turn
        .as_ref()
        .and_then(|turn| turn.limit())
        .filter(|hit| working && newer(hit.at) && hit.at >= opened);
    Ok(claude.or(codex).map(|hit| Stopped {
        resets_at: hit.resets_at,
        auto: hit.auto,
        kind: hit.kind.clone(),
        reset_seen: hit.reset_seen,
    }))
}

/// The reset of the window `kind` names when the usage reading still shows it full and its reset is ahead.
fn full_until(usage: &Usage, kind: Option<&str>, now: i64) -> Option<i64> {
    let five = (usage.five_hour, usage.five_hour_reset_at);
    let week = (usage.week, usage.week_reset_at);
    let windows = match kind {
        Some("five_hour") => vec![five],
        Some(kind) if kind.starts_with("seven_day") || kind.contains("week") => vec![week],
        _ => vec![five, week],
    };
    windows
        .into_iter()
        .filter(|(used, _)| usage.blocked || used.is_some_and(|used| used >= 100.0))
        .filter_map(|(_, at)| at.filter(|at| *at > now))
        .max()
}

/// What a pane that stopped on a usage limit shows at `now`: limited until the reset, then ready; a full usage reading keeps it limited.
pub fn limit_state(stopped: &Stopped, usage: Option<&Usage>, now: i64) -> RowState {
    let full = usage.and_then(|usage| full_until(usage, stopped.kind.as_deref(), now));
    let resets = stopped.resets_at.or(full);
    if stopped.reset_seen {
        return RowState::Ready { reset_at: resets };
    }
    match resets {
        Some(at) if now >= at => match full {
            Some(until) => RowState::Limit {
                resets_at: Some(until),
                auto: stopped.auto,
            },
            None if stopped.auto && now < at + AUTO_GRACE => RowState::Limit {
                resets_at: Some(at),
                auto: true,
            },
            None => RowState::Ready { reset_at: Some(at) },
        },
        resets => RowState::Limit {
            resets_at: resets,
            auto: stopped.auto,
        },
    }
}

/// The state of a pane at `now`: a usage limit first, then the hooks, the Codex rollout and the screen text.
pub fn state_of(pane: &OpenPane, usage: Option<&Usage>, now: DateTime<Utc>) -> RowState {
    match stopped_on_limit(pane) {
        Ok(Some(stopped)) => return limit_state(&stopped, usage, now.timestamp()),
        Err(()) => return RowState::Working,
        Ok(None) => {}
    }
    if let Some(status) = reported(pane) {
        RowState::from_turn(status)
    } else {
        use crate::term::turn_status::TurnStatus;
        match pane.turn.as_ref().and_then(|reader| reader.status()) {
            Some(TurnStatus::Working) => return RowState::Working,
            Some(TurnStatus::Completed | TurnStatus::Idle) => return RowState::Idle,
            Some(TurnStatus::Limited) | None => {}
        }
        let screen = pane.pty.screen_status();
        if screen.blocked {
            RowState::NeedsYou
        } else if screen.busy {
            RowState::Working
        } else if screen.limited {
            RowState::Limit {
                resets_at: None,
                auto: false,
            }
        } else {
            RowState::Idle
        }
    }
}

/// Puts a session in the topic `name`, creating the topic; an empty name takes it out.
pub fn assign_topic(state: &mut State, id: &str, name: &str) {
    if name.is_empty() {
        state.clear_category(id);
        return;
    }
    let existing = state
        .categories_by_name()
        .into_iter()
        .find(|(_, topic)| *topic == name)
        .map(|(topic_id, _)| topic_id.to_string());
    let topic = existing.or_else(|| state.create_category(name, Utc::now()));
    if let Some(topic) = topic {
        state.assign_category(id, &topic);
    }
}

/// Expands a leading `~` to the home folder.
pub fn expand_home(path: &str) -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    ceiba_rules::path::expand(path, "~", &home).unwrap_or_else(|| path.to_string())
}

/// One row of the workspace dialog; `folder` is `None` for every workspace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceRow {
    pub folder: Option<PathBuf>,
    pub active: usize,
    pub last: Option<DateTime<Utc>>,
    pub temporary: bool,
}

/// True for a folder under the temporary folder of the system, where tests and scratch sessions start.
pub fn temporary_folder(folder: &Path) -> bool {
    let system = std::env::temp_dir();
    let system = system.canonicalize().unwrap_or(system);
    ["/tmp", "/private/tmp", "/private/var/folders"]
        .iter()
        .map(Path::new)
        .chain(std::iter::once(system.as_path()))
        .any(|root| folder.starts_with(root))
}

/// The folder name as the top line shows it, with `~` for the home folder.
pub fn show_folder(folder: Option<&Path>) -> String {
    let Some(folder) = folder else {
        return "all workspaces".to_string();
    };
    let home = std::env::var("HOME").unwrap_or_default();
    let text = folder.to_string_lossy();
    match text.strip_prefix(&home) {
        Some(rest) if !home.is_empty() => format!("~{rest}"),
        _ => text.into_owned(),
    }
}

#[cfg(test)]
mod tests;
