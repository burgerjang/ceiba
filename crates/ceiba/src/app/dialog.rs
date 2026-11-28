//! The dialogs, placed and colored as the prototype draws them: first screen, new session, hand off, rules, usage, add a login, find, topic, close and archive, screen settings, and the small ones.

use std::path::{Path, PathBuf};

use ceiba_core::Agent;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use unicode_width::UnicodeWidthStr;

use super::folders::{Picker, Row as TreeRow};
use super::model::{ago, RowState};
use super::settings::{Blink, Navigator, Notify, PaneStyle, Settings};
use super::theme::{
    bar, chips, fg, panel, plain, radio, seg, strong, Canvas, Seg, BLUE, DARK, DIM, GREEN,
    MATCH_FG, PANEL, PURPLE, RED, SELECTED, YELLOW,
};
use super::ui::{agent_color, state_color, Usage};
use super::{App, Sources};
use crate::hook::{read_flow, GOAL_RULE};
use ceiba_rules::event::Outcome;
use ceiba_rules::flow::{Choice, FlowState, GoalSaid, Kind, Proof, Record, Refused, Unplaced};

/// The field of the new-session form that has the focus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Agent,
    Account,
    Folder,
    Permission,
    Label,
    Branch,
    Prompt,
    Finish,
    Keep,
}

/// The limits of a session that keeps going: so many refused stops in one turn, within so many seconds.
pub const KEEP_GOING: (u32, u64) = (5, 2 * 60 * 60);

/// Where a new session starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Start {
    /// The folder that new sessions start in. `picked` keeps a folder picked before, so `→` can take it again.
    Home { picked: Option<PathBuf> },
    /// A folder picked in the folder tree, pasted, or the folder of the session handed off.
    Picked(PathBuf),
}

/// What a key on the new-session form asks the screen to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormEvent {
    /// Open the folder tree.
    PickFolder,
    /// The folder the session starts in changed.
    FolderChanged,
}

/// The new-session form; with `handoff_of` it is the hand-off form.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewSession {
    pub agent: Agent,
    pub account: usize,
    pub accounts: Vec<String>,
    pub permission: usize,
    pub permissions: Vec<String>,
    /// The folder that new sessions start in, as it was when the form opened.
    pub home: PathBuf,
    /// Where this session starts.
    pub start: Start,
    pub label: String,
    pub field: Field,
    pub handoff_of: Option<String>,
    pub rules: String,
    /// A branch to start the session on, in a git worktree of its own; empty for the folder as it is.
    pub branch: String,
    /// The first prompt of the session; empty for none.
    pub prompt: String,
    /// The finish condition: a command that must pass before the session ends; empty for none.
    pub finish: String,
    /// True when Ceiba makes the session go on until its proof is there, within `KEEP_GOING`.
    pub keep: bool,
    /// The login bound to the folder the form started in, for each CLI that has one.
    pub bound: Vec<(Agent, String)>,
}

impl NewSession {
    /// Reloads the accounts and the permission choices of the chosen CLI.
    pub fn reset_choices(&mut self, sources: &dyn Sources) {
        self.accounts = sources.accounts(self.agent);
        self.permissions = sources.permissions(self.agent);
        self.account = self
            .bound
            .iter()
            .find(|(agent, _)| *agent == self.agent)
            .and_then(|(_, login)| self.accounts.iter().position(|name| name == login))
            .unwrap_or(0);
        self.permission = 0;
    }

    fn order(&self) -> &'static [Field] {
        if self.handoff_of.is_some() {
            &[Field::Agent, Field::Account]
        } else {
            &[
                Field::Agent,
                Field::Account,
                Field::Folder,
                Field::Permission,
                Field::Label,
                Field::Branch,
                Field::Prompt,
                Field::Finish,
                Field::Keep,
            ]
        }
    }

    /// The folder the session starts in.
    pub fn folder(&self) -> PathBuf {
        match &self.start {
            Start::Home { .. } => self.home.clone(),
            Start::Picked(folder) => folder.clone(),
        }
    }

    /// `→` takes the folder picked before, or asks for the folder tree when none was picked; `←` takes the home.
    fn folder_key(&mut self, forward: bool) -> Option<FormEvent> {
        match (&self.start, forward) {
            (
                Start::Home {
                    picked: Some(folder),
                },
                true,
            ) => {
                self.start = Start::Picked(folder.clone());
                Some(FormEvent::FolderChanged)
            }
            (Start::Home { picked: None }, true) => Some(FormEvent::PickFolder),
            (Start::Picked(folder), false) => {
                self.start = Start::Home {
                    picked: Some(folder.clone()),
                };
                Some(FormEvent::FolderChanged)
            }
            _ => None,
        }
    }

    /// Moves the focus, picks a choice or edits a text field; enter is the caller's. Returns what the screen must do for the folder line.
    pub fn key(&mut self, key: KeyEvent, sources: &dyn Sources) -> Option<FormEvent> {
        let order = self.order();
        let at = order
            .iter()
            .position(|field| *field == self.field)
            .unwrap_or(0);
        let step = |index: usize, count: usize, forward: bool| match (count, forward) {
            (0, _) => 0,
            (_, true) => (index + 1) % count,
            (_, false) => (index + count - 1) % count,
        };
        match key.code {
            KeyCode::Tab | KeyCode::Down => self.field = order[(at + 1) % order.len()],
            KeyCode::BackTab | KeyCode::Up => {
                self.field = order[(at + order.len() - 1) % order.len()]
            }
            KeyCode::Left | KeyCode::Right => {
                let forward = key.code == KeyCode::Right;
                match self.field {
                    Field::Agent => {
                        self.agent = other(self.agent);
                        self.reset_choices(sources);
                    }
                    Field::Account => {
                        self.account = step(self.account, self.accounts.len(), forward)
                    }
                    Field::Permission => {
                        self.permission = step(self.permission, self.permissions.len(), forward)
                    }
                    Field::Folder => return self.folder_key(forward),
                    Field::Keep => self.keep = !self.keep,
                    Field::Label | Field::Branch | Field::Prompt | Field::Finish => {}
                }
            }
            _ => match self.field {
                Field::Folder if key.code == KeyCode::Char(' ') => {
                    return Some(FormEvent::PickFolder)
                }
                Field::Label => edit(&mut self.label, key),
                Field::Branch => edit(&mut self.branch, key),
                Field::Prompt => edit(&mut self.prompt, key),
                Field::Finish => edit(&mut self.finish, key),
                Field::Keep if key.code == KeyCode::Char(' ') => self.keep = !self.keep,
                _ => {}
            },
        }
        None
    }
}

/// The other CLI.
pub fn other(agent: Agent) -> Agent {
    match agent {
        Agent::Claude => Agent::Codex,
        Agent::Codex => Agent::Claude,
    }
}

/// The field of the add-a-login form that has the focus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddField {
    Cli,
    Name,
}

/// The add-a-login form: the CLI and the name; Ceiba makes a new home and opens the sign-in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddLogin {
    pub agent: Agent,
    pub name: String,
    pub field: AddField,
}

impl AddLogin {
    /// An empty form for `agent`.
    pub fn new(agent: Agent) -> Self {
        AddLogin {
            agent,
            name: String::new(),
            field: AddField::Cli,
        }
    }

    /// Moves the focus, picks the CLI or edits the name; enter and esc are the caller's.
    pub fn key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Tab | KeyCode::Down | KeyCode::BackTab | KeyCode::Up => {
                self.field = match self.field {
                    AddField::Cli => AddField::Name,
                    AddField::Name => AddField::Cli,
                }
            }
            KeyCode::Left | KeyCode::Right if self.field == AddField::Cli => {
                self.agent = other(self.agent)
            }
            _ if self.field == AddField::Name => edit(&mut self.name, key),
            _ => {}
        }
    }
}

/// What the usage dialog is doing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AccountStep {
    Browse,
    Add(AddLogin),
    Rename(String),
}

/// The usage and accounts dialog: the selected account and the step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountsView {
    pub selected: usize,
    pub step: AccountStep,
    pub checked: Option<(Agent, String, String)>,
    pub forget_armed: bool,
}

impl AccountsView {
    /// The dialog in its first state.
    pub fn new() -> Self {
        AccountsView {
            selected: 0,
            step: AccountStep::Browse,
            checked: None,
            forget_armed: false,
        }
    }
}

impl Default for AccountsView {
    fn default() -> Self {
        Self::new()
    }
}

/// The screen settings dialog: a draft of the settings and the row that has the focus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScreenView {
    pub draft: Settings,
    pub row: usize,
}

/// The rows of the screen settings dialog: the label, the choices and what the row sets.
const SCREEN_ROWS: [(&str, &[&str], &str); 5] = [
    (
        "Navigator",
        &["right", "left", "top"],
        "where the list of open panes stands",
    ),
    ("Pane", &["R3", "N2", "N1"], "rail, moving line or tint"),
    ("Motion", &["on", "off"], "spinner, moving line, seconds"),
    (
        "Blink",
        &["reverse", "fade", "none"],
        "how a request that waits for you blinks",
    ),
    (
        "Notify",
        &["bell", "system", "off"],
        "how Ceiba calls you when a session wants you",
    ),
];

impl ScreenView {
    /// The dialog over the current settings, with the focus on the first row.
    pub fn new(draft: Settings) -> Self {
        ScreenView { draft, row: 0 }
    }

    /// The chosen value of each row, as an index into its choices.
    pub fn chosen(&self) -> [usize; 5] {
        let draft = self.draft;
        [
            match draft.navigator {
                Navigator::Right => 0,
                Navigator::Left => 1,
                Navigator::Top => 2,
            },
            match draft.pane {
                PaneStyle::R3 => 0,
                PaneStyle::N2 => 1,
                PaneStyle::N1 => 2,
            },
            usize::from(!draft.motion),
            match draft.blink {
                Blink::Reverse => 0,
                Blink::Fade => 1,
                Blink::None => 2,
            },
            match draft.notify {
                Notify::Bell => 0,
                Notify::System => 1,
                Notify::Off => 2,
            },
        ]
    }

    fn set(&mut self, row: usize, choice: usize) {
        let draft = &mut self.draft;
        match row {
            0 => draft.navigator = [Navigator::Right, Navigator::Left, Navigator::Top][choice],
            1 => draft.pane = [PaneStyle::R3, PaneStyle::N2, PaneStyle::N1][choice],
            2 => draft.motion = choice == 0,
            3 => draft.blink = [Blink::Reverse, Blink::Fade, Blink::None][choice],
            _ => draft.notify = [Notify::Bell, Notify::System, Notify::Off][choice],
        }
    }

    /// `←` `→` change the choice of the row, `tab` `↓` and `shift-tab` `↑` move between rows.
    pub fn key(&mut self, key: KeyEvent) {
        let rows = SCREEN_ROWS.len();
        match super::keys::shortcut(key).code {
            KeyCode::Tab | KeyCode::Down | KeyCode::Char('j') => self.row = (self.row + 1) % rows,
            KeyCode::BackTab | KeyCode::Up | KeyCode::Char('k') => {
                self.row = (self.row + rows - 1) % rows
            }
            code @ (KeyCode::Left | KeyCode::Right | KeyCode::Char('h' | 'l')) => {
                let count = SCREEN_ROWS[self.row].1.len();
                let at = self.chosen()[self.row];
                let next = if matches!(code, KeyCode::Right | KeyCode::Char('l')) {
                    (at + 1) % count
                } else {
                    (at + count - 1) % count
                };
                self.set(self.row, next);
            }
            _ => {}
        }
    }
}

/// What the first screen shows: the CLIs found, the folder Ceiba started in and the folder under the cursor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Welcome {
    pub clis: Vec<(Agent, Option<String>)>,
    pub start: Option<std::path::PathBuf>,
    pub selected: usize,
}

/// The version line of `program`, or `None` when it is not on PATH.
pub fn cli_version(program: &str) -> Option<String> {
    let output = std::process::Command::new(program)
        .arg("--version")
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    text.lines()
        .next()
        .map(|line| line.trim().to_string())
        .filter(|line| !line.is_empty())
}

/// The find dialog: what was typed and the result under the cursor.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FindView {
    pub query: String,
    pub selected: usize,
}

/// One session the find dialog shows.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub id: String,
    pub agent: Agent,
    pub title: String,
    pub state: String,
    pub color: ratatui::style::Color,
    pub archived: bool,
}

/// One choice of the topic dialog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TopicChoice {
    Existing {
        id: String,
        name: String,
        sessions: usize,
    },
    None,
    New,
}

/// One open dialog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Dialog {
    New(NewSession),
    Rules(Option<String>),
    /// What a session did and what proves it; the session id, or `None` when no session is chosen.
    Evidence(Option<String>),
    Usage(AccountsView),
    Find(FindView),
    Label {
        id: String,
        text: String,
    },
    Topic {
        ids: Vec<String>,
        text: String,
        selected: usize,
        sync: bool,
    },
    TopicMenu {
        id: String,
        selected: usize,
        rename: Option<String>,
    },
    /// The workspace dialog: `text` filters the workspaces, or names a folder to open.
    Workspaces {
        text: String,
        selected: usize,
    },
    /// The folder tree of the new-session form; the form comes back when a folder is picked or the tree closes.
    Folders {
        form: Box<NewSession>,
        picker: Box<Picker>,
    },
    Links {
        links: Vec<String>,
        selected: usize,
    },
    /// The refusals of every session, counted by rule; `week` leaves out the ones older than seven days.
    Repeated {
        rows: Vec<Repeated>,
        week: bool,
        selected: usize,
    },
    /// The saved prompts, and the sessions the chosen one goes to.
    Prompts {
        names: Vec<String>,
        selected: usize,
        ids: Vec<String>,
    },
    Archive {
        id: String,
        title: String,
        restore: bool,
    },
    Help,
    Screen(ScreenView),
    Welcome(Welcome),
}

impl Dialog {
    /// Adds pasted text to the text field that has the focus.
    pub fn type_text(&mut self, text: &str) {
        let text = text.replace(['\n', '\r'], " ");
        match self {
            Dialog::Find(view) => view.query.push_str(&text),
            Dialog::Label { text: field, .. }
            | Dialog::Topic { text: field, .. }
            | Dialog::Workspaces { text: field, .. }
            | Dialog::TopicMenu {
                rename: Some(field),
                ..
            } => field.push_str(&text),
            Dialog::New(form) => match form.field {
                Field::Label => form.label.push_str(&text),
                Field::Branch => form.branch.push_str(&text),
                Field::Prompt => form.prompt.push_str(&text),
                Field::Finish => form.finish.push_str(&text),
                _ => {}
            },
            Dialog::Usage(AccountsView {
                step: AccountStep::Add(form),
                ..
            }) => {
                if form.field == AddField::Name {
                    form.name.push_str(&text)
                }
            }
            Dialog::Usage(AccountsView {
                step: AccountStep::Rename(name),
                ..
            }) => name.push_str(&text),
            _ => {}
        }
    }
}

/// Applies a typing key to a one-line text field.
pub fn edit(text: &mut String, key: KeyEvent) {
    match key.code {
        KeyCode::Backspace => {
            text.pop();
        }
        KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => text.clear(),
        KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => text.push(c),
        _ => {}
    }
}

/// The choices of the topic menu, in order.
pub const TOPIC_MENU: [&str; 4] = [
    "turn context sync on",
    "sync now",
    "rename",
    "remove the topic",
];

const HELP: [&str; 19] = [
    "list:     ↑↓ move · pageup/pagedown or [ ] page · → ← unfold and fold a topic",
    "          enter open · v select several, space mark, enter open all, esc cancel",
    "          n new · / find · p rules · y evidence · u accounts and usage · r measure tokens",
    "          t topic (on a topic header: its menu) · h hand off · e label · f new rules",
    "          i in progress · c catch-up · d working folder · x close and archive",
    "          m repeated refusals across sessions",
    "          g go on when the limit resets · s send a saved prompt",
    "          a archived · o screen settings · ctrl-r read usage now · ctrl-x back · q quit",
    "session:  every key goes to the CLI, except these:",
    "          ctrl-x list · tab / shift-tab / ctrl-w next pane",
    "          ctrl-q close pane · ctrl-z one pane or all panes · ctrl-y copy a link",
    "          shift-pageup / shift-pagedown scroll",
    "",
    "state:    ● working  ! needs you  ■ no proof  ■ limit  ○ ready  ○ idle  ✓ done",
    "          · not open. A working pane spins ⠋ while motion is on (o).",
    "",
    "Rules come from the packs. `ceiba pack explain` shows them.",
    "A guard refuses a tool call. A flow refuses the end of a turn",
    "until a test passed after the last edit. You can open the gate in rules.",
];

/// What a permission choice does, as the new-session form says it.
pub fn permission_note(agent: Agent, name: &str) -> &'static str {
    if ceiba_agents::launch::asks_nothing(agent, name) {
        return "never asks · guards are the only stop";
    }
    match name {
        "CLI default" => "asks the way your CLI is set up",
        "manual" => "asks before every tool",
        "acceptEdits" => "edits without asking",
        "auto" => "the CLI decides when to ask",
        "plan" => "reads and plans, no edits",
        "dontAsk" => "refuses what is not allowed, never asks",
        "read-only" => "reads only, asks to do more",
        "workspace-write" => "writes in the folder, asks outside it",
        _ => "",
    }
}

/// The packs part and the counts part of the rules summary.
fn split_rules(summary: &str) -> (String, String) {
    match summary.split_once(" · ") {
        Some((packs, rest)) => (packs.to_string(), rest.to_string()),
        None => (summary.to_string(), String::new()),
    }
}

/// A local clock time from an RFC 3339 stamp, or the stamp when it does not parse.
fn clock(at: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(at)
        .map(|time| {
            time.with_timezone(&chrono::Local)
                .format("%H:%M")
                .to_string()
        })
        .unwrap_or_else(|_| at.to_string())
}

/// A value cut to `width` cells, with `…` when it was cut.
fn clip(text: &str, width: usize) -> String {
    super::ui::fit(text, width).trim_end().to_string()
}

fn cursor(on: bool) -> Seg {
    seg(if on { "▌" } else { "" }, strong())
}

fn label_style(on: bool) -> Style {
    if on {
        fg(BLUE)
    } else {
        fg(DIM)
    }
}

fn usage_of<'a>(app: &'a App, agent: Agent, account: &str) -> Option<&'a Usage> {
    app.usage
        .iter()
        .find(|usage| usage.agent == Some(agent) && usage.account == account)
}

/// The five-hour bar of an account, or why there is none.
fn five_hour(usage: Option<&Usage>, plan: bool) -> Vec<Seg> {
    let Some(usage) = usage else {
        return vec![seg("usage not read yet", fg(DIM))];
    };
    if let Some(reason) = &usage.missing {
        return vec![seg(reason.clone(), fg(DIM))];
    }
    let mut out = Vec::new();
    if plan && !usage.plan.is_empty() {
        out.push(seg(format!("{} · 5h ", usage.plan), fg(DIM)));
    } else {
        out.push(seg("5h ", fg(DIM)));
    }
    match usage.five_hour {
        Some(percent) => {
            let (cells, color) = bar(10, percent);
            out.extend(cells);
            out.push(seg(format!(" {percent:.0}%"), fg(color)));
        }
        None => out.push(seg("not measured", fg(DIM))),
    }
    out
}

/// A text field that may stay empty: the end of what was typed, or `hint` while it is empty and has no focus.
fn optional(text: &str, hint: &str, focused: bool) -> Vec<Seg> {
    if text.is_empty() && !focused {
        return vec![seg(hint, fg(DIM))];
    }
    let typed: Vec<char> = text.chars().collect();
    let shown: String = typed[typed.len().saturating_sub(56)..].iter().collect();
    vec![seg(shown, strong()), cursor(focused)]
}

fn new_session(app: &App, form: &NewSession, buf: &mut Buffer, area: Rect) {
    let count = form.permissions.len().max(1) as u16;
    let h = count + 25;
    let spot = panel(buf, area, 80, h, "New session");
    let mut c = Canvas::new(buf, spot);
    c.bg = Some(PANEL);
    c.put(3, 2, "CLI", label_style(form.field == Field::Agent));
    let mut x = 18;
    for agent in [Agent::Claude, Agent::Codex] {
        x = c.segs(x, 2, &radio(agent.label(), form.agent == agent));
    }
    c.put(3, 4, "Account", label_style(form.field == Field::Account));
    let mut x = 18;
    if form.accounts.is_empty() {
        c.put(x, 4, "the login on this machine", fg(DIM));
    }
    for (index, name) in form.accounts.iter().enumerate() {
        x = c.segs(x, 4, &radio(name, index == form.account));
    }
    let account = form.accounts.get(form.account).cloned().unwrap_or_default();
    c.segs(18, 5, &five_hour(usage_of(app, form.agent, &account), true));
    let on_folder = form.field == Field::Folder;
    c.put(3, 7, "Folder", label_style(on_folder));
    c.segs(18, 7, &folder_line(form));
    if on_folder {
        c.put(
            18,
            8,
            "space opens the folder tree · ← → home or the folder picked",
            fg(DIM),
        );
    }
    c.put(
        3,
        9,
        "Permissions",
        label_style(form.field == Field::Permission),
    );
    for (index, name) in form.permissions.iter().enumerate() {
        let y = 9 + index as u16;
        c.segs(18, y, &radio(name, index == form.permission));
        let note = permission_note(form.agent, name);
        let color = if note.starts_with("never") {
            YELLOW
        } else {
            DIM
        };
        c.put(42, y, note, fg(color));
    }
    let y = 9 + count + 1;
    c.put(3, y, "Label", label_style(form.field == Field::Label));
    c.segs(
        18,
        y,
        &[
            seg(clip(&form.label, 56), strong()),
            cursor(form.field == Field::Label),
        ],
    );
    let on_branch = form.field == Field::Branch;
    c.put(3, y + 2, "Branch", label_style(on_branch));
    c.segs(
        18,
        y + 2,
        &optional(
            &form.branch,
            "none · a name starts the session in a git worktree",
            on_branch,
        ),
    );
    let on_prompt = form.field == Field::Prompt;
    c.put(3, y + 4, "Prompt", label_style(on_prompt));
    c.segs(
        18,
        y + 4,
        &optional(
            &form.prompt,
            "none · the first prompt of the session",
            on_prompt,
        ),
    );
    let on_finish = form.field == Field::Finish;
    c.put(3, y + 6, "Finish", label_style(on_finish));
    c.segs(
        18,
        y + 6,
        &optional(
            &form.finish,
            "none · a command that must pass before the session ends",
            on_finish,
        ),
    );
    let on_keep = form.field == Field::Keep;
    c.put(3, y + 8, "Keep going", label_style(on_keep));
    let (tries, seconds) = KEEP_GOING;
    c.segs(
        18,
        y + 8,
        &[
            seg(
                if form.keep { "[x] " } else { "[ ] " },
                fg(if form.keep { GREEN } else { DIM }),
            ),
            seg(
                "until the proof is there",
                if form.keep { strong() } else { plain() },
            ),
            seg(
                format!("   limit {tries} tries · {}h in one turn", seconds / 3600),
                fg(DIM),
            ),
        ],
    );
    let (packs, counts) = split_rules(&form.rules);
    c.put(3, y + 10, "Rules", fg(DIM));
    c.segs(
        18,
        y + 10,
        &[seg(packs, fg(PURPLE)), seg(format!("   {counts}"), fg(DIM))],
    );
    c.segs(
        3,
        y + 12,
        &chips(
            &[("enter", "start"), ("tab", "next field"), ("esc", "cancel")],
            3,
        ),
    );
}

/// The folder line of the form: the home, then the folder picked in the tree, or `choose…` before one is picked.
fn folder_line(form: &NewSession) -> Vec<Seg> {
    let home = matches!(form.start, Start::Home { .. });
    let picked = match &form.start {
        Start::Home { picked } => picked.as_ref(),
        Start::Picked(folder) => Some(folder),
    };
    let home_text = tail(&super::show_folder(Some(&form.home)), 22);
    let used = "(•) home ".width() + home_text.width() + "   (•) ".width();
    let mut line = vec![
        seg(
            if home { "(•) " } else { "( ) " },
            fg(if home { BLUE } else { DIM }),
        ),
        seg("home ", if home { strong() } else { plain() }),
        seg(home_text, fg(DIM)),
        seg("   ", plain()),
    ];
    match picked {
        Some(folder) => {
            line.push(seg(
                if home { "( ) " } else { "(•) " },
                fg(if home { DIM } else { BLUE }),
            ));
            line.push(seg(
                tail(
                    &super::show_folder(Some(folder)),
                    58usize.saturating_sub(used).max(8),
                ),
                if home { plain() } else { strong() },
            ));
        }
        None => {
            line.push(seg("( ) ", fg(DIM)));
            line.push(seg("choose…", plain()));
        }
    }
    line
}

/// The end of `text` in at most `width` cells, with `…` in front when it was cut.
fn tail(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_string();
    }
    let mut kept: Vec<char> = Vec::new();
    let mut used = 1;
    for ch in text.chars().rev() {
        let cells = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + cells > width {
            break;
        }
        used += cells;
        kept.push(ch);
    }
    kept.reverse();
    format!("…{}", kept.into_iter().collect::<String>())
}

/// The first row the folder tree shows: the cursor stays near the middle once the rows do not fit.
fn first_row(cursor: usize, rows: usize, room: usize) -> usize {
    if rows <= room || room == 0 {
        return 0;
    }
    cursor.saturating_sub(room / 2).min(rows - room)
}

/// How long ago a folder was last used, as the recent rows say it.
fn used_ago(then: Option<chrono::DateTime<chrono::Utc>>) -> String {
    match ago(then, chrono::Utc::now()).as_str() {
        "now" => "now".to_string(),
        "-" => "never".to_string(),
        other => format!("{other} ago"),
    }
}

/// How many workspaces the workspace dialog shows at once.
const WORKSPACES_SHOWN: usize = 10;

/// The workspace dialog: every workspace, then each workspace with active sessions; the list shows only the one picked.
fn workspaces(app: &App, text: &str, selected: usize, buf: &mut Buffer, area: Rect) {
    let rows = app.workspace_rows(text);
    let shown = rows.len().clamp(1, WORKSPACES_SHOWN) as u16;
    let spot = panel(buf, area, 80, shown + 11, "Workspace");
    let mut c = Canvas::new(buf, spot);
    c.bg = Some(PANEL);
    c.segs(
        3,
        2,
        &[
            seg(format!("{:<46}", "workspace"), fg(DIM)),
            seg(format!("{:>6}", "active"), fg(DIM)),
            seg("   last", fg(DIM)),
        ],
    );
    if rows.is_empty() {
        c.put(
            3,
            3,
            "No workspace matches. Enter opens the folder you typed.",
            fg(DIM),
        );
    }
    let start = first_row(selected, rows.len(), WORKSPACES_SHOWN);
    for (offset, row) in rows.iter().enumerate().skip(start).take(WORKSPACES_SHOWN) {
        let y = 3 + (offset - start) as u16;
        let on = offset == selected;
        let bg = if on { SELECTED } else { PANEL };
        if on {
            c.fill(2, y, 76, 1, SELECTED);
        }
        let name = match &row.folder {
            Some(folder) => tail(&super::show_folder(Some(folder)), 42),
            None => "every workspace".to_string(),
        };
        let name_style = match (&row.folder, row.temporary) {
            (None, _) => fg(BLUE),
            (_, true) => fg(DIM),
            _ if on => strong(),
            _ => plain(),
        };
        let mut line = vec![
            seg(if on { "▸ " } else { "  " }, fg(BLUE).bg(bg)),
            seg(super::ui::fit(&name, 44), name_style.bg(bg)),
            seg(format!("{:>6}", row.active), plain().bg(bg)),
        ];
        if row.folder.is_some() {
            line.push(seg(format!("   {:<9}", used_ago(row.last)), fg(DIM).bg(bg)));
        }
        if row.folder.is_some() && row.folder == app.started_in {
            line.push(seg("started here", fg(YELLOW).bg(bg)));
        }
        c.segs(1, y, &line);
    }
    let y = 4 + shown;
    c.segs(
        3,
        y,
        &[
            seg("find  ", fg(BLUE)),
            seg(clip(text, 60), strong()),
            cursor(true),
        ],
    );
    c.put(
        3,
        y + 1,
        "Type to filter, or type a folder path to open it.",
        fg(DIM),
    );
    c.segs(
        3,
        y + 3,
        &chips(
            &[
                ("enter", "show only this"),
                ("↑↓", "move"),
                ("esc", "close"),
            ],
            2,
        ),
    );
}

/// One row of the folder tree; `on` is the row under the cursor.
fn tree_row(picker: &Picker, row: &TreeRow, on: bool) -> Vec<Seg> {
    let lit = |style: Style| if on { style.bg(SELECTED) } else { style };
    let name_style = if on { strong() } else { plain() };
    let marks = |folder: &Path, branch: Option<&String>| -> Vec<Seg> {
        let mut out = Vec::new();
        if let Some(branch) = branch {
            out.push(seg(format!("git · {branch}"), fg(GREEN)));
        }
        if folder == picker.home {
            out.push(seg(
                if out.is_empty() { "home" } else { "  home" },
                fg(BLUE),
            ));
        }
        out
    };
    match row {
        TreeRow::Heading => vec![seg("recent", fg(DIM))],
        TreeRow::Gap => Vec::new(),
        TreeRow::Recent(index) => {
            let Some(found) = picker.recent.get(*index) else {
                return Vec::new();
            };
            let path = tail(&super::show_folder(Some(&found.path)), 46);
            let count = match found.sessions {
                1 => "1 session".to_string(),
                count => format!("{count} sessions"),
            };
            vec![
                seg("   ", plain()),
                seg(format!("{path:<46}"), lit(name_style)),
                seg(format!("  {count} · {}", used_ago(found.last)), fg(DIM)),
            ]
        }
        TreeRow::Root => {
            let mut out = vec![seg(super::show_folder(Some(&picker.root)), lit(strong()))];
            let more = marks(&picker.root, None);
            if !more.is_empty() {
                out.push(seg("   ", plain()));
                out.extend(more);
            }
            out
        }
        TreeRow::Folder {
            path,
            name,
            guide,
            open,
            branch,
        } => {
            let mut out = vec![
                seg(guide.clone(), fg(DIM)),
                seg(if *open { "▾ " } else { "▸ " }, fg(DIM)),
                seg(name.clone(), lit(name_style)),
            ];
            let more = marks(path, branch.as_ref());
            if !more.is_empty() {
                let left = guide.width() + 2 + name.width();
                out.push(seg(
                    " ".repeat(48usize.saturating_sub(left).max(2)),
                    plain(),
                ));
                out.extend(more);
            }
            out
        }
        TreeRow::Found {
            path,
            name,
            guide,
            branch,
        } => {
            let mut out = vec![
                seg(guide.clone(), fg(DIM)),
                seg(name.clone(), lit(name_style)),
            ];
            let more = marks(path, branch.as_ref());
            if !more.is_empty() {
                let left = guide.width() + name.width();
                out.push(seg(
                    " ".repeat(48usize.saturating_sub(left).max(2)),
                    plain(),
                ));
                out.extend(more);
            }
            out
        }
        TreeRow::Note { guide, text } => {
            vec![seg(guide.clone(), fg(DIM)), seg(text.clone(), fg(DIM))]
        }
    }
}

/// The folder tree of the new-session form: the recent folders, then the tree from the home, one open folder at a time.
fn folder_tree(picker: &Picker, buf: &mut Buffer, area: Rect) {
    let rows = picker.rows();
    let wanted = rows.len() as u16 + 8;
    let spot = panel(buf, area, 92, wanted.max(14), "Folder of the new session");
    let h = spot.height;
    let mut c = Canvas::new(buf, spot);
    c.bg = Some(PANEL);
    let room = h.saturating_sub(8) as usize;
    let start = first_row(picker.cursor, rows.len(), room);
    for (offset, row) in rows.iter().enumerate().skip(start).take(room) {
        c.segs(
            3,
            2 + (offset - start) as u16,
            &tree_row(picker, row, offset == picker.cursor),
        );
    }
    if let Some((folder, text)) = &picker.filter {
        c.segs(
            3,
            h.saturating_sub(5),
            &[
                seg("filter  ", fg(BLUE)),
                seg(text.clone(), strong()),
                cursor(picker.typing),
                seg(
                    format!(
                        "   under {} · → shows it in the tree · esc clears",
                        tail(&super::show_folder(Some(folder)), 48)
                    ),
                    fg(DIM),
                ),
            ],
        );
    }
    c.segs(
        3,
        h.saturating_sub(3),
        &chips(
            &[
                ("↑↓", "move"),
                ("→", "open"),
                ("←", "close"),
                ("enter", "select"),
                ("/", "filter"),
                ("~", "set home"),
                ("esc", "back"),
            ],
            2,
        ),
    );
}

fn hand_off(app: &App, form: &NewSession, buf: &mut Buffer, area: Rect) {
    let spot = panel(buf, area, 82, 17, "Hand off");
    let mut c = Canvas::new(buf, spot);
    c.bg = Some(PANEL);
    let source = form
        .handoff_of
        .as_deref()
        .and_then(|id| app.sessions.iter().find(|session| session.id == id));
    let row = form.handoff_of.as_deref().and_then(|id| app.row(id));
    let title = row
        .map(|row| row.title.clone())
        .or_else(|| source.map(|session| session.title.clone()))
        .unwrap_or_default();
    c.put(3, 2, &clip(&title, 76), strong());
    if let Some(session) = source {
        let account = app.sources.account_of(session);
        let mut line = vec![
            seg(session.agent.as_str(), fg(agent_color(session.agent))),
            seg(format!(" · {account} · "), fg(DIM)),
        ];
        if let Some(row) = row {
            line.push(seg(state_words(row.state), fg(state_color(row.state))));
        }
        c.segs(3, 3, &line);
    }
    c.put(3, 5, "To", label_style(form.field == Field::Agent));
    let mut x = 16;
    for agent in [Agent::Claude, Agent::Codex] {
        x = c.segs(x, 5, &radio(agent.label(), form.agent == agent));
    }
    c.put(3, 7, "Account", label_style(form.field == Field::Account));
    let mut x = 16;
    for (index, name) in form.accounts.iter().enumerate() {
        x = c.segs(x, 7, &radio(name, index == form.account));
    }
    let account = form.accounts.get(form.account).cloned().unwrap_or_default();
    c.segs(x, 7, &five_hour(usage_of(app, form.agent, &account), false));
    c.put(3, 9, "Carries", fg(DIM));
    c.put(
        16,
        9,
        "the request and the last turns, as a note the new session reads",
        plain(),
    );
    let (packs, _) = split_rules(&form.rules);
    c.put(3, 10, "Rules", fg(DIM));
    c.segs(
        16,
        10,
        &[
            seg(packs, fg(PURPLE)),
            seg("  attach to the new session too", fg(DIM)),
        ],
    );
    c.put(
        3,
        12,
        "The new session shows under this one in the list.",
        fg(DIM),
    );
    c.segs(
        3,
        14,
        &chips(
            &[
                ("enter", "hand off"),
                ("tab", "next field"),
                ("esc", "cancel"),
            ],
            3,
        ),
    );
}

/// The rows of the rules dialog for one session, worked out before drawing.
pub(crate) struct RulesView {
    title: String,
    playbook: Option<(String, String)>,
    flow: Option<String>,
    /// How each active flow started, one line each.
    started: Vec<String>,
    stages: Vec<(String, char, Option<Proof>, String)>,
    pub(crate) gate: (String, ratatui::style::Color, String),
    /// Every refusal of the session, oldest first.
    refused: Vec<Refused>,
    /// The goal lines of the session, one for each turn, newest first.
    goals: Vec<GoalSaid>,
    /// Whether Ceiba asked for a goal line, and when and why it asked last.
    goal_check: (String, ratatui::style::Color, String),
    /// What a verifier found, while no code edit came after it.
    verdict: Option<ceiba_rules::flow::Verdict>,
    /// The newest shell write that was not counted as an edit, because Ceiba could not tell where its target is.
    unplaced: Option<Unplaced>,
    /// The error of the last hook of the open pane, until a later hook works.
    hook_error: Option<String>,
    session: Vec<Seg>,
}

/// How many refused calls the rules dialog lists with what decided them.
const REFUSALS_SHOWN: usize = 3;

/// How many goal lines the rules dialog lists, newest first.
const GOALS_SHOWN: usize = 3;

/// The `Goal check` row: how often Ceiba asked the session for a goal line, and when and why it asked last.
fn goal_check(state: &FlowState) -> (String, ratatui::style::Color, String) {
    let asks = state
        .refused
        .iter()
        .filter(|refusal| refusal.rule == GOAL_RULE)
        .count();
    let Some(asked) = &state.goal_asked else {
        return ("has not asked".to_string(), DIM, String::new());
    };
    let times = match asks {
        0 | 1 => "once".to_string(),
        count => format!("{count} times"),
    };
    let why = if asked.before_edit {
        "had no Goal line before the first code edit"
    } else {
        "edited code and had no Goal line"
    };
    (
        format!("asked {times}"),
        YELLOW,
        format!("  {} · turn {} {why}", clock(&asked.at), asked.turn),
    )
}

/// How a flow started, in words: the turn, the trigger, the prompt and the time.
fn started_line(choice: &Choice) -> String {
    let mut parts = vec![format!("turn {}", choice.turn)];
    match choice.trigger.as_deref() {
        Some("fallback_flow") => parts.push("the fallback flow of the packs".to_string()),
        Some("edit") => parts.push(format!(
            "the first code edit {}",
            choice
                .path
                .as_deref()
                .map(|path| path.rsplit('/').next().unwrap_or(path))
                .unwrap_or("")
        )),
        _ => {}
    }
    parts.push(clock(&choice.at));
    if let Some(playbook) = &choice.playbook {
        parts.push(format!("playbook {playbook}"));
    }
    if let Some(prompt) = &choice.prompt {
        parts.push(format!("prompt \"{prompt}\""));
    }
    format!("started {}", parts.join(" · "))
}

/// The proof of a stage in words: what ran or changed, when, and how it ended.
pub(crate) fn proof_words(proof: &Proof) -> (String, String, String) {
    let file = |path: &str| path.rsplit('/').next().unwrap_or(path).to_string();
    let what = match proof.kind {
        Kind::Command => proof
            .summary
            .split(" · ")
            .next()
            .unwrap_or(&proof.summary)
            .to_string(),
        Kind::Edit => format!("edit {}", file(&proof.summary)),
        Kind::Read => format!("read {}", file(&proof.summary)),
        Kind::Prompt => "an answer from the user".to_string(),
    };
    let result = match proof.outcome {
        ceiba_rules::event::Outcome::Passed => "passed",
        ceiba_rules::event::Outcome::Failed => "failed",
        ceiba_rules::event::Outcome::Unknown => "",
    };
    let edit = match (&proof.after_edit, &proof.edit) {
        (Some(true), _) => "after the last edit".to_string(),
        (Some(false), Some(edit)) => format!(
            "before the last edit {} {}",
            file(&edit.path),
            clock(&edit.at)
        ),
        _ => String::new(),
    };
    let tail = [result, edit.as_str()]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(", ");
    (what, clock(&proof.at), tail)
}

pub(crate) fn rules_view(app: &App, id: &str) -> RulesView {
    let session = app.sessions.iter().find(|session| session.id == id);
    let pane = app
        .panes
        .iter()
        .find(|pane| pane.session_id.as_deref() == Some(id));
    let agent = session
        .map(|session| session.agent)
        .or(pane.map(|pane| pane.agent));
    let state = agent
        .and_then(|agent| read_flow(&app.home, agent, id).ok())
        .unwrap_or_default();
    let title = app
        .row(id)
        .map(|row| row.title.clone())
        .or_else(|| pane.map(|pane| pane.title.clone()))
        .or_else(|| session.map(|session| session.title.clone()))
        .unwrap_or_else(|| id.to_string());
    let playbook = state.evidence.iter().rev().find_map(|record| {
        let path = record.path.as_deref()?;
        path.contains("/playbooks/").then(|| {
            let name = path
                .rsplit('/')
                .next()
                .unwrap_or(path)
                .trim_end_matches(".md")
                .to_string();
            (name, clock(&record.at))
        })
    });
    let flows = app.sources.flows();
    let active: Vec<ceiba_rules::flow::Flow> = flows
        .as_ref()
        .map(|flows| flows.active(&state).into_iter().cloned().collect())
        .unwrap_or_default();
    let many = active.len() > 1;
    let mut stages = Vec::new();
    for flow in &active {
        let progress = flow.progress(&state);
        let current = progress.current().map(str::to_string);
        for stage in &progress.stages {
            let mark = if stage.met {
                '✓'
            } else if current.as_deref() == Some(stage.name.as_str()) {
                '›'
            } else {
                '·'
            };
            let name = if many {
                format!("{} {}", flow.name, stage.name)
            } else {
                stage.name.clone()
            };
            stages.push((name, mark, stage.proof.clone(), stage.missing.join(", ")));
        }
    }
    let status = app.status_of(id);
    if stages.is_empty() {
        if let Some(status) = status.filter(|status| status.flow.is_some()) {
            let current = status.stages.iter().position(|stage| !stage.met);
            for (index, stage) in status.stages.iter().enumerate() {
                let mark = if stage.met {
                    '✓'
                } else if Some(index) == current {
                    '›'
                } else {
                    '·'
                };
                stages.push((stage.name.clone(), mark, stage.proof.clone(), String::new()));
            }
        }
    }
    let trace: &[Choice] = if state.trace.is_empty() {
        status.map_or(&[], |status| status.trace.as_slice())
    } else {
        &state.trace
    };
    let playbook = playbook.or_else(|| {
        trace.iter().rev().find_map(|choice| {
            let name = choice
                .playbook
                .clone()
                .filter(|_| choice.kind == "playbook")?;
            Some((name, clock(&choice.at)))
        })
    });
    let flow_names: Vec<String> = if active.is_empty() {
        status
            .and_then(|status| status.flow.clone())
            .map(|names| names.split(" + ").map(str::to_string).collect())
            .unwrap_or_default()
    } else {
        active.iter().map(|flow| flow.name.clone()).collect()
    };
    let started = flow_names
        .iter()
        .map(|name| {
            let line = trace
                .iter()
                .rev()
                .find(|choice| choice.kind == "flow" && choice.flow.as_deref() == Some(name))
                .map_or_else(
                    || "started before Ceiba recorded it".to_string(),
                    started_line,
                );
            if flow_names.len() > 1 {
                format!("{name} {line}")
            } else {
                line
            }
        })
        .collect();
    let gate_refusals: Vec<&Refused> = state
        .refused
        .iter()
        .filter(|refusal| refusal.rule.starts_with("flow:"))
        .collect();
    let current = stages
        .iter()
        .find(|(_, mark, _, _)| *mark == '›')
        .map(|(name, ..)| name.clone());
    let gate = if state.waived {
        ("open: you opened it".to_string(), GREEN, String::new())
    } else if let Some(held) = &state.held {
        (
            format!("closed until you press w: {held}"),
            RED,
            String::new(),
        )
    } else if state.no_proof {
        (
            "closed: the session ended without proof".to_string(),
            RED,
            String::new(),
        )
    } else if let Some(last) = gate_refusals.last() {
        let times = match gate_refusals.len() {
            1 => "once".to_string(),
            count => format!("{count} times"),
        };
        let open = current
            .map(|name| format!(" · {name} was open"))
            .unwrap_or_default();
        (
            format!("refused the end of the turn {times}"),
            YELLOW,
            format!("  {}{open}", clock(&last.at)),
        )
    } else if !active.is_empty() {
        ("has not refused".to_string(), DIM, String::new())
    } else {
        (
            "no flow yet: a session gets one when it reads a playbook".to_string(),
            DIM,
            String::new(),
        )
    };
    // No live run has shown that Codex goes on with the turn after a refused stop.
    let gate = match (agent, state.waived) {
        (Some(Agent::Codex), false) => {
            (gate.0, gate.1, format!("{} · not checked on Codex", gate.2))
        }
        _ => gate,
    };
    let refused = if state.refused.is_empty() {
        status
            .map(|status| {
                status
                    .refusal_log
                    .iter()
                    .map(|refusal| Refused {
                        rule: refusal.rule.clone(),
                        subject: refusal.subject.clone(),
                        at: refusal.at.clone(),
                        matched: refusal.matched.clone(),
                        source: refusal.source.clone(),
                        stage: refusal.stage.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default()
    } else {
        state.refused.clone()
    };
    let mut line = Vec::new();
    if let Some(agent) = agent {
        line.push(seg(agent.as_str(), fg(agent_color(agent))));
        let account = session
            .map(|session| app.sources.account_of(session))
            .or(pane.map(|pane| app.account_of(pane)))
            .unwrap_or_default();
        let permission = pane
            .map(|pane| pane.permission.clone())
            .or_else(|| app.state.permission_for(id).map(str::to_string))
            .unwrap_or_else(|| "CLI default".to_string());
        let mut rest = format!(" · {account} · {permission}");
        if let Some(session) = session {
            rest.push_str(&format!(
                " · {} tok",
                super::model::tokens(session.tokens.fresh())
            ));
            if let Some(percent) = session.context_pct {
                rest.push_str(&format!(" · ctx {percent:.0}%"));
            }
        }
        line.push(seg(rest, fg(DIM)));
    }
    RulesView {
        title,
        playbook,
        flow: (!active.is_empty())
            .then(|| {
                active
                    .iter()
                    .map(|flow| flow.name.as_str())
                    .collect::<Vec<_>>()
                    .join(" + ")
            })
            .or_else(|| status.and_then(|status| status.flow.clone())),
        started,
        stages,
        gate,
        refused,
        goals: state
            .goals
            .iter()
            .rev()
            .take(GOALS_SHOWN)
            .cloned()
            .collect(),
        goal_check: goal_check(&state),
        verdict: state.verdict_now().cloned(),
        unplaced: state.unplaced.clone(),
        hook_error: status.and_then(|status| status.rules_error.clone()),
        session: line,
    }
}

/// What decided a refusal, in two lines: the matched part with the stage that was open, then where the rule is defined.
fn why_lines(refusal: &Refused) -> Vec<Vec<Seg>> {
    let mut out = Vec::new();
    let mut first = Vec::new();
    if let Some(matched) = &refusal.matched {
        let word = if refusal.rule.starts_with("flow:") && refusal.subject == "end of turn" {
            "needed"
        } else {
            "matched"
        };
        first.push(seg(format!("  {word} "), fg(DIM)));
        first.push(seg(matched.clone(), fg(YELLOW)));
    }
    let named = |stage: &str| {
        refusal
            .source
            .as_deref()
            .is_some_and(|source| source.ends_with(&format!("stage `{stage}`")))
    };
    if let Some(stage) = refusal.stage.as_deref().filter(|stage| !named(stage)) {
        first.push(seg(format!(" · stage {stage} was open"), fg(DIM)));
    }
    if !first.is_empty() {
        out.push(first);
    }
    if let Some(source) = &refusal.source {
        out.push(vec![seg(format!("  from {source}"), fg(DIM))]);
    }
    out
}

/// One stage of the rules dialog: its mark, its name, and its proof or what it needs.
pub(crate) fn stage_row(name: &str, mark: char, proof: Option<&Proof>, missing: &str) -> Vec<Seg> {
    let color = match mark {
        '✓' => GREEN,
        '›' => YELLOW,
        _ => DIM,
    };
    let mut line = vec![
        seg(format!("{mark} "), fg(color)),
        seg(
            format!("{name}{}", " ".repeat(11usize.saturating_sub(name.width()))),
            strong(),
        ),
    ];
    match proof {
        Some(proof) => {
            let (what, at, tail) = proof_words(proof);
            line.push(seg(super::ui::fit(&what, 26), plain()));
            line.push(seg(format!("  {at}  "), fg(DIM)));
            line.push(seg(tail, fg(DIM)));
        }
        None if missing.is_empty() => {}
        None => line.push(seg(format!("needs {missing}"), fg(DIM))),
    }
    line
}

/// One row of the rules dialog: a label in the first column, the pieces after it, and pieces that end at the right edge.
type RulesRow = (&'static str, Vec<Seg>, Vec<Seg>);

/// The refusals of one rule across sessions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Repeated {
    pub rule: String,
    pub times: usize,
    /// What the newest of them refused.
    pub subject: String,
    /// The sessions that were refused, the one with the newest refusal first.
    pub sessions: Vec<String>,
    /// When the newest of them happened.
    pub last: String,
}

/// How many rules the repeated dialog lists.
const REPEATED_SHOWN: usize = 14;

/// Counts the refusals in the flow state of every session under `home` by rule, most repeated first; `since` leaves out older refusals.
pub fn repeated(home: &Path, since: Option<chrono::DateTime<chrono::Utc>>) -> Vec<Repeated> {
    let mut found: Vec<(String, Refused)> = Vec::new();
    for agent in [Agent::Claude, Agent::Codex] {
        let Ok(entries) = std::fs::read_dir(home.join("sessions").join(agent.as_str())) else {
            continue;
        };
        for entry in entries.flatten() {
            let id = entry.file_name().to_string_lossy().into_owned();
            let Ok(state) = read_flow(home, agent, &id) else {
                continue;
            };
            found.extend(
                state
                    .refused
                    .into_iter()
                    .map(|refusal| (id.clone(), refusal)),
            );
        }
    }
    let when = |at: &str| {
        chrono::DateTime::parse_from_rfc3339(at)
            .ok()
            .map(|at| at.with_timezone(&chrono::Utc))
    };
    if let Some(since) = since {
        found.retain(|(_, refusal)| when(&refusal.at).is_some_and(|at| at >= since));
    }
    found.sort_by(|a, b| when(&b.1.at).cmp(&when(&a.1.at)).then(b.1.at.cmp(&a.1.at)));
    let mut rows: Vec<Repeated> = Vec::new();
    for (id, refusal) in found {
        match rows.iter_mut().find(|row| row.rule == refusal.rule) {
            Some(row) => {
                row.times += 1;
                if !row.sessions.contains(&id) {
                    row.sessions.push(id);
                }
            }
            None => rows.push(Repeated {
                rule: refusal.rule,
                times: 1,
                subject: refusal.subject,
                sessions: vec![id],
                last: refusal.at,
            }),
        }
    }
    rows.sort_by_key(|row| std::cmp::Reverse(row.times));
    rows
}

/// The lines of the repeated dialog: one for each rule, with the cursor on `selected`.
fn repeated_lines(rows: &[Repeated], selected: usize) -> Vec<Vec<Seg>> {
    let mut lines = vec![vec![seg(
        format!(
            "  {:<7}{:<28}{:<44}{:<10}{}",
            "times", "rule", "what was refused last", "sessions", "last"
        ),
        fg(DIM),
    )]];
    if rows.is_empty() {
        lines.push(vec![seg("  no refusal recorded", fg(DIM))]);
    }
    for (index, row) in rows.iter().take(REPEATED_SHOWN).enumerate() {
        let color = match row.times {
            1 => DIM,
            2 => YELLOW,
            _ => RED,
        };
        let chosen = index == selected;
        lines.push(vec![
            seg(if chosen { "▸ " } else { "  " }, fg(BLUE)),
            seg(format!("{:<7}", format!("{}×", row.times)), fg(color)),
            seg(
                super::ui::fit(&row.rule, 27) + " ",
                if chosen { strong() } else { plain() },
            ),
            seg(super::ui::fit(&row.subject, 43) + " ", fg(DIM)),
            seg(format!("{:<10}", row.sessions.len()), plain()),
            seg(clock(&row.last), fg(DIM)),
        ]);
    }
    if rows.len() > REPEATED_SHOWN {
        let more = format!("  and {} more rules", rows.len() - REPEATED_SHOWN);
        lines.push(vec![seg(more, fg(DIM))]);
    }
    lines.push(Vec::new());
    lines.push(vec![seg(
        "  The same refusal 2 times or more is a candidate for an automatic check: a guard, a lint or a test command.",
        fg(DIM),
    )]);
    lines
}

/// How many edited files and how many passed commands the evidence dialog lists.
const EVIDENCE_SHOWN: usize = 4;

/// True when `path` names a test file by the common conventions.
fn is_test_file(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.starts_with("test_")
        || ["_test.", ".test.", "_spec.", ".spec."]
            .iter()
            .any(|mark| name.contains(mark))
        || ["/tests/", "/test/", "/spec/", "/__tests__/"]
            .iter()
            .any(|folder| path.contains(folder))
}

/// The last two parts of a path, which name a file well enough on one line.
fn short_path(path: &str) -> String {
    let parts: Vec<&str> = path.rsplit('/').take(2).collect();
    parts.into_iter().rev().collect::<Vec<_>>().join("/")
}

/// The rows of the evidence dialog for the session `id`: what it edited, which commands passed, the end of the output, and what was refused.
pub(crate) fn evidence_rows(state: &FlowState) -> Vec<RulesRow> {
    let mut rows: Vec<RulesRow> = Vec::new();
    let blank = || ("", Vec::new(), Vec::new());
    let mut files: Vec<(&str, usize, &Record)> = Vec::new();
    for record in state
        .evidence
        .iter()
        .filter(|record| record.kind == Kind::Edit)
    {
        let path = record.path.as_deref().unwrap_or(&record.summary);
        match files.iter_mut().find(|(known, ..)| *known == path) {
            Some(found) => *found = (path, found.1 + 1, record),
            None => files.push((path, 1, record)),
        }
    }
    files.sort_by_key(|(_, _, record)| std::cmp::Reverse(record.seq));
    if files.is_empty() {
        rows.push(("Did", vec![seg("no edit recorded", fg(DIM))], Vec::new()));
    }
    for (index, (path, times, record)) in files.iter().take(EVIDENCE_SHOWN).enumerate() {
        let kind = match (record.doc, record.other) {
            (true, _) => " · a document",
            (false, true) => " · asks for no test",
            (false, false) => "",
        };
        let times = match times {
            1 => "1 edit".to_string(),
            times => format!("{times} edits"),
        };
        rows.push((
            if index == 0 { "Did" } else { "" },
            vec![
                seg("edited ", fg(DIM)),
                seg(short_path(path), strong()),
                seg(
                    format!("   {times} · last {}{kind}", clock(&record.at)),
                    fg(DIM),
                ),
            ],
            Vec::new(),
        ));
    }
    if files.len() > EVIDENCE_SHOWN {
        let more = format!("and {} more files", files.len() - EVIDENCE_SHOWN);
        rows.push(("", vec![seg(more, fg(DIM))], Vec::new()));
    }
    rows.push(blank());
    let commands: Vec<&Record> = state
        .evidence
        .iter()
        .filter(|record| record.kind == Kind::Command)
        .collect();
    let command_text = |record: &Record| {
        let text = record
            .summary
            .rsplit_once(" · ")
            .map_or(record.summary.as_str(), |(text, _)| text);
        clip(text, 48)
    };
    let when = |record: &Record| {
        let edit = match state.last_edit_seq {
            0 => "",
            last if record.seq > last => " · after the last edit",
            _ => " · before the last edit",
        };
        format!("   {}{edit}", clock(&record.at))
    };
    let passed: Vec<&&Record> = commands
        .iter()
        .rev()
        .filter(|record| record.outcome == Outcome::Passed)
        .take(EVIDENCE_SHOWN)
        .collect();
    if passed.is_empty() {
        rows.push((
            "Passed",
            vec![seg("no command passed yet", fg(DIM))],
            Vec::new(),
        ));
    }
    for (index, record) in passed.iter().enumerate() {
        rows.push((
            if index == 0 { "Passed" } else { "" },
            vec![
                seg("✓ ", fg(GREEN)),
                seg(command_text(record), strong()),
                seg(when(record), fg(DIM)),
            ],
            Vec::new(),
        ));
    }
    let newest = commands.last().copied();
    if let Some(failed) = newest.filter(|record| record.outcome == Outcome::Failed) {
        rows.push((
            "",
            vec![
                seg("✗ ", fg(RED)),
                seg(command_text(failed), strong()),
                seg(format!("{} · the newest run failed", when(failed)), fg(RED)),
            ],
            Vec::new(),
        ));
    }
    let proof = passed.first().copied().copied();
    if let Some(proof) = proof {
        let turn_start = state
            .evidence
            .iter()
            .rev()
            .find(|record| record.kind == Kind::Prompt && record.seq < proof.seq)
            .map_or(0, |record| record.seq);
        let tests: Vec<String> = state
            .evidence
            .iter()
            .filter(|record| {
                record.kind == Kind::Edit && record.seq > turn_start && record.seq < proof.seq
            })
            .filter_map(|record| record.path.as_deref())
            .filter(|path| is_test_file(path))
            .map(short_path)
            .collect();
        if let Some(name) = tests.last() {
            let text = format!("! a test file was edited in the turn of this pass: {name}");
            rows.push(("", vec![seg(text, fg(YELLOW))], Vec::new()));
        }
        if let Some(tail) = &proof.tail {
            rows.push(blank());
            rows.push(("Output", vec![seg(tail.clone(), plain())], Vec::new()));
        }
    }
    rows.push(blank());
    match state.refused.last() {
        Some(last) => rows.push((
            "Refused",
            vec![
                seg(state.refused.len().to_string(), fg(RED)),
                seg(format!("   {}", last.rule), strong()),
                seg(format!("   {}", clip(&last.subject, 40)), fg(DIM)),
                seg(format!("   {}", clock(&last.at)), fg(DIM)),
            ],
            Vec::new(),
        )),
        None => rows.push(("Refused", vec![seg("0", fg(DIM))], Vec::new())),
    }
    rows
}

fn evidence(app: &App, target: Option<&String>, buf: &mut Buffer, area: Rect) {
    let Some(id) = target else {
        let spot = panel(buf, area, 84, 7, "Evidence");
        let mut c = Canvas::new(buf, spot);
        c.bg = Some(PANEL);
        c.put(
            3,
            2,
            "Pick a session to see what it did and what proves it.",
            fg(DIM),
        );
        c.segs(3, 4, &chips(&[("esc", "close")], 3));
        return;
    };
    let view = rules_view(app, id);
    let agent = app
        .sessions
        .iter()
        .find(|session| session.id == *id)
        .map(|session| session.agent)
        .or_else(|| {
            app.panes
                .iter()
                .find(|pane| pane.session_id.as_deref() == Some(id.as_str()))
                .map(|pane| pane.agent)
        });
    let state = agent
        .and_then(|agent| read_flow(&app.home, agent, id).ok())
        .unwrap_or_default();
    let mut rows = evidence_rows(&state);
    let height = (rows.len() as u16 + 6).min(area.height);
    let room = height.saturating_sub(6) as usize;
    rows.truncate(room);
    let width = area.width.saturating_sub(4).clamp(84, 110);
    let title = format!("Evidence · {}", clip(&view.title, 60));
    let spot = panel(buf, area, width, height, &title);
    let mut c = Canvas::new(buf, spot);
    c.bg = Some(PANEL);
    let edge = spot.width.saturating_sub(4).max(15);
    for (index, (label, line, _)) in rows.iter().enumerate() {
        let y = 2 + index as u16;
        if !label.is_empty() {
            c.put(3, y, label, fg(DIM));
        }
        super::ui::clip_segs(&mut c, 14, y, line, edge);
    }
    c.segs(
        3,
        spot.height.saturating_sub(3),
        &chips(&[("p", "rules"), ("esc", "close")], 3),
    );
}

fn rules(app: &App, target: Option<&String>, buf: &mut Buffer, area: Rect) {
    let (packs, counts) = split_rules(&app.sources.rules_summary());
    let Some(id) = target else {
        let spot = panel(buf, area, 84, 9, "Rules");
        let mut c = Canvas::new(buf, spot);
        c.bg = Some(PANEL);
        c.put(3, 2, "Packs", fg(DIM));
        c.segs(
            14,
            2,
            &[seg(packs, fg(PURPLE)), seg(format!("   {counts}"), fg(DIM))],
        );
        c.put(
            3,
            4,
            "Pick a session to see its flow and refusals.",
            fg(DIM),
        );
        c.segs(3, 6, &chips(&[("esc", "close")], 3));
        return;
    };
    let view = rules_view(app, id);
    let mut rows: Vec<RulesRow> = Vec::new();
    let blank = || ("", Vec::new(), Vec::new());
    let mut pack_line = Vec::new();
    for (index, pack) in app.sources.packs().iter().enumerate() {
        if index > 0 {
            pack_line.push(seg("   +   ", fg(DIM)));
        }
        pack_line.push(seg(pack.0.clone(), fg(PURPLE)));
        pack_line.push(seg(format!("  {}", pack.1), fg(DIM)));
    }
    if pack_line.is_empty() {
        pack_line.push(seg(packs, fg(PURPLE)));
    }
    rows.push(("Packs", pack_line, Vec::new()));
    rows.push(blank());
    rows.push((
        "Playbook",
        match &view.playbook {
            Some((name, at)) => vec![
                seg(name.clone(), strong()),
                seg(format!("   read at {at} · the flow started then"), fg(DIM)),
            ],
            None => vec![seg("none read yet", fg(DIM))],
        },
        Vec::new(),
    ));
    rows.push(blank());
    let flow_name: Vec<Seg> = view
        .flow
        .iter()
        .map(|flow| seg(flow.clone(), fg(PURPLE)))
        .collect();
    if view.stages.is_empty() && view.started.is_empty() {
        rows.push((
            "Flow",
            vec![seg("none: no playbook read yet", fg(DIM))],
            flow_name,
        ));
    } else {
        let mut first = true;
        for line in &view.started {
            let right = if first { flow_name.clone() } else { Vec::new() };
            rows.push((
                if first { "Flow" } else { "" },
                vec![seg(line.clone(), fg(DIM))],
                right,
            ));
            first = false;
        }
        for (name, mark, proof, missing) in &view.stages {
            let line = stage_row(name, *mark, proof.as_ref(), missing);
            let right = if first { flow_name.clone() } else { Vec::new() };
            rows.push((if first { "Flow" } else { "" }, line, right));
            first = false;
        }
    }
    rows.push(blank());
    for (index, goal) in view.goals.iter().enumerate() {
        rows.push((
            if index == 0 { "Goal" } else { "" },
            vec![
                seg(format!("turn {} · ", goal.turn), fg(DIM)),
                seg(clip(&goal.text, 64), plain()),
            ],
            Vec::new(),
        ));
    }
    let (gate, color, tail) = &view.gate;
    rows.push((
        "Gate",
        vec![seg(gate.clone(), fg(*color)), seg(tail.clone(), fg(DIM))],
        Vec::new(),
    ));
    if let Some(refusal) = view
        .refused
        .iter()
        .rev()
        .find(|refusal| refusal.rule.starts_with("flow:"))
    {
        for why in why_lines(refusal) {
            rows.push(("", why, Vec::new()));
        }
    }
    if let Some(verdict) = &view.verdict {
        let (mark, color, word) = if verdict.passed {
            ("✓ ", GREEN, "passed again")
        } else {
            ("✗ ", RED, "not repeated")
        };
        let what = if verdict.passed {
            verdict.commands.join(", ")
        } else {
            format!("no command passed for {}", verdict.missing.join(", "))
        };
        rows.push((
            "Verifier",
            vec![
                seg(mark, fg(color)),
                seg(format!("{} · {word}", verdict.by), fg(color)),
                seg(
                    format!("  {} · {}", clock(&verdict.at), clip(&what, 60)),
                    fg(DIM),
                ),
            ],
            Vec::new(),
        ));
    }
    let (check, color, tail) = &view.goal_check;
    rows.push((
        "Goal check",
        vec![seg(check.clone(), fg(*color)), seg(tail.clone(), fg(DIM))],
        Vec::new(),
    ));
    if let Some(unplaced) = &view.unplaced {
        rows.push((
            "Unplaced",
            vec![
                seg(clip(&unplaced.target, 48), strong()),
                seg(
                    format!(
                        "   {} · its path names a variable, so it is not counted as an edit",
                        clock(&unplaced.at)
                    ),
                    fg(DIM),
                ),
            ],
            Vec::new(),
        ));
    }
    rows.push(blank());
    let denied: Vec<&Refused> = view
        .refused
        .iter()
        .filter(|refusal| !refusal.rule.starts_with("flow:") && refusal.rule != GOAL_RULE)
        .collect();
    match denied.last() {
        Some(last) => {
            rows.push((
                "Guards",
                vec![
                    seg(format!("denied {}", denied.len()), fg(RED)),
                    seg(format!("   {}", last.rule), strong()),
                    seg(format!("   {}", clip(&last.subject, 40)), fg(DIM)),
                    seg(format!("   {}", clock(&last.at)), fg(DIM)),
                ],
                Vec::new(),
            ));
            for (index, refusal) in denied.iter().rev().take(REFUSALS_SHOWN).enumerate() {
                if index > 0 {
                    rows.push((
                        "",
                        vec![
                            seg(format!("         {}", refusal.rule), strong()),
                            seg(format!("   {}", clip(&refusal.subject, 40)), fg(DIM)),
                            seg(format!("   {}", clock(&refusal.at)), fg(DIM)),
                        ],
                        Vec::new(),
                    ));
                }
                for why in why_lines(refusal) {
                    rows.push(("", why, Vec::new()));
                }
            }
        }
        None => rows.push(("Guards", vec![seg("denied 0", fg(DIM))], Vec::new())),
    }
    let names = app.sources.guard_names();
    rows.push((
        "",
        vec![
            seg(format!("active {}", names.len()), fg(DIM)),
            seg(format!("   {}", clip(&names.join(" · "), 56)), fg(DIM)),
        ],
        Vec::new(),
    ));
    rows.push(blank());
    if let Some(error) = &view.hook_error {
        rows.push((
            "Hook",
            vec![seg(format!("error: {error}"), fg(RED))],
            Vec::new(),
        ));
        rows.push((
            "",
            vec![seg(
                "~/.ceiba/logs/hook.log lists every failure · the next hook that works clears this",
                fg(DIM),
            )],
            Vec::new(),
        ));
        rows.push(blank());
    }
    rows.push(("Session", view.session.clone(), Vec::new()));
    let height = (rows.len() as u16 + 8).min(area.height);
    let room = height.saturating_sub(8) as usize;
    if rows.len() > room {
        let kept = room.saturating_sub(1);
        let hidden = rows.len() - kept;
        rows.truncate(kept);
        if room > 0 {
            rows.push((
                "",
                vec![seg(
                    format!("… {hidden} more lines; make the window taller to see them"),
                    fg(DIM),
                )],
                Vec::new(),
            ));
        }
    }
    let width = area.width.saturating_sub(4).clamp(84, 120);
    let spot = panel(
        buf,
        area,
        width,
        height,
        &format!("Rules · {}", clip(&view.title, 60)),
    );
    let mut c = Canvas::new(buf, spot);
    c.bg = Some(PANEL);
    let edge = spot.width.saturating_sub(4).max(15);
    for (index, (label, line, right)) in rows.iter().enumerate() {
        let y = 2 + index as u16;
        if !label.is_empty() {
            c.put(3, y, label, fg(DIM));
        }
        let right_w = super::theme::width_of(right) as u16;
        let limit = if right.is_empty() {
            edge
        } else {
            edge.saturating_sub(right_w + 2).max(15)
        };
        super::ui::clip_segs(&mut c, 14, y, line, limit);
        if !right.is_empty() && edge > right_w + 15 {
            c.right(edge, y, right);
        }
    }
    if spot.height >= 8 {
        c.put(
            3,
            spot.height - 5,
            &clip(
                "The gate can be waived for this session. Only you can do it, not the model.",
                spot.width.saturating_sub(5) as usize,
            ),
            fg(DIM),
        );
    }
    c.segs(
        3,
        spot.height.saturating_sub(3),
        &chips(
            &[
                ("w", "waive the gate"),
                ("e", "open the pack folder"),
                ("esc", "close"),
            ],
            3,
        ),
    );
}

fn usage(app: &App, view: &AccountsView, buf: &mut Buffer, area: Rect) {
    if let AccountStep::Add(form) = &view.step {
        add_login(app, form, buf, area);
        return;
    }
    let rows = app.sources.account_rows();
    let count = rows.len().max(1) as u16;
    let note_y = 3 + count + 1;
    let hints_y = note_y + 3;
    let spot = panel(buf, area, 98, hints_y + 5, "Accounts and usage");
    let mut c = Canvas::new(buf, spot);
    c.bg = Some(PANEL);
    c.put(
        3,
        2,
        &format!("{:<22}{:<11}{:<31}WEEK", "ACCOUNT", "PLAN", "5 HOURS"),
        fg(DIM),
    );
    if rows.is_empty() {
        c.put(3, 3, "No account is registered.", fg(DIM));
    }
    let now = app.now();
    for (index, row) in rows.iter().enumerate() {
        let y = 3 + index as u16;
        if index == view.selected {
            c.fill(2, y, 94, 1, SELECTED);
        }
        let bg = if index == view.selected {
            SELECTED
        } else {
            PANEL
        };
        let name_style = if row.disabled { fg(DIM) } else { strong() };
        let usage = usage_of(app, row.agent, &row.name);
        let plan = usage.map(|usage| usage.plan.clone()).unwrap_or_default();
        let mut line = vec![
            seg(
                format!("{:<8}", row.agent.as_str()),
                fg(agent_color(row.agent)),
            ),
            seg(super::ui::fit(&row.name, 14), name_style),
            seg(super::ui::fit(&plan, 11), fg(DIM)),
        ];
        match usage {
            Some(usage) if usage.missing.is_none() => {
                for (window, (percent, reset)) in [
                    (
                        usage.five_hour,
                        super::ui::reset_in(usage.five_hour_reset_at, &usage.five_hour_resets, now),
                    ),
                    (
                        usage.week,
                        super::ui::reset_day(usage.week_reset_at, &usage.week_resets),
                    ),
                ]
                .into_iter()
                .enumerate()
                {
                    match percent {
                        Some(percent) => {
                            let (cells, color) = bar(12, percent);
                            line.extend(cells);
                            line.push(seg(format!(" {:<5}", format!("{percent:.0}%")), fg(color)));
                        }
                        None => line.push(seg(format!("{:<18}", "not measured"), fg(DIM))),
                    }
                    let reset = if window == 0 {
                        format!("{reset:<13}")
                    } else {
                        reset
                    };
                    line.push(seg(reset, fg(DIM)));
                }
            }
            Some(usage) => line.push(seg(usage.missing.clone().unwrap_or_default(), fg(DIM))),
            None => line.push(seg("not read yet", fg(DIM))),
        }
        let mut canvas_line = line;
        for piece in &mut canvas_line {
            piece.1 = piece.1.bg(bg);
        }
        c.segs(3, y, &canvas_line);
    }
    match &view.step {
        AccountStep::Rename(name) => {
            c.segs(
                3,
                note_y,
                &[
                    seg("new name  ", fg(BLUE)),
                    seg(name.clone(), strong()),
                    cursor(true),
                    seg(
                        "    enter rename · esc back · the folder does not move",
                        fg(DIM),
                    ),
                ],
            );
        }
        _ => {
            c.put(
                3,
                note_y,
                "A number that is missing shows the reason, never 0%.",
                fg(DIM),
            );
        }
    }
    if let Some(row) = rows.get(view.selected) {
        let place = if row.machine_login {
            "the login on this machine".to_string()
        } else {
            row.home.clone()
        };
        let mut marks = Vec::new();
        if row.primary && !row.disabled {
            marks.push("primary");
        }
        if row.disabled {
            marks.push("off");
        }
        if row.bound.is_some() {
            marks.push("bound");
        }
        if app.state.login_for(row.agent.as_str(), &app.scope_folder()) == Some(row.name.as_str()) {
            marks.push("new sessions in this folder");
        }
        let marks = if marks.is_empty() {
            String::new()
        } else {
            format!(" · {}", marks.join(" · "))
        };
        c.segs(
            3,
            note_y + 1,
            &[
                seg(format!("{} {}: ", row.agent.as_str(), row.name), fg(DIM)),
                seg(clip(&format!("{place}{marks}"), 80), fg(DIM)),
            ],
        );
    }
    let forget = if view.forget_armed { "x again" } else { "x x" };
    c.segs(
        3,
        hints_y,
        &chips(
            &[
                ("a", "add a login"),
                ("r", "rename"),
                ("w", "primary"),
                ("d", "off/on"),
                ("f", "for this folder"),
            ],
            3,
        ),
    );
    c.segs(
        3,
        hints_y + 1,
        &chips(
            &[
                ("enter", "new session on it"),
                ("v", "check"),
                ("l", "log in again"),
                (forget, "forget"),
            ],
            3,
        ),
    );
    c.segs(
        3,
        hints_y + 2,
        &chips(&[("ctrl-r", "refresh limits"), ("esc", "close")], 3),
    );
}

fn add_login(app: &App, form: &AddLogin, buf: &mut Buffer, area: Rect) {
    let spot = panel(buf, area, 82, 14, "Add a login");
    let mut c = Canvas::new(buf, spot);
    c.bg = Some(PANEL);
    c.put(3, 2, "CLI", label_style(form.field == AddField::Cli));
    let mut x = 16;
    for agent in [Agent::Claude, Agent::Codex] {
        x = c.segs(x, 2, &radio(agent.label(), form.agent == agent));
    }
    c.put(3, 4, "Name", label_style(form.field == AddField::Name));
    let typing = form.field == AddField::Name;
    if form.name.is_empty() {
        c.segs(
            16,
            4,
            &[
                cursor(typing),
                seg(
                    format!(
                        "empty takes {}-2, {}-3 …",
                        form.agent.as_str(),
                        form.agent.as_str()
                    ),
                    fg(DIM),
                ),
            ],
        );
    } else {
        c.segs(16, 4, &[seg(form.name.clone(), strong()), cursor(typing)]);
    }
    let name = if form.name.is_empty() {
        format!("{}-2", form.agent.as_str())
    } else {
        form.name.clone()
    };
    let path = ceiba_core::accounts::Account::isolated(&app.home, form.agent, &name)
        .map(|account| super::show_folder(Some(&account.slot_path())))
        .unwrap_or_default();
    c.put(3, 6, "Home", fg(DIM));
    c.put(16, 6, &clip(&path, 62), fg(DIM));
    c.put(
        3,
        8,
        "Ceiba opens a pane for the sign-in. The CLI writes the login into that home.",
        plain(),
    );
    c.put(
        3,
        9,
        "Nothing is copied between logins. Removing a login keeps its folder.",
        fg(DIM),
    );
    c.segs(
        3,
        11,
        &chips(
            &[
                ("enter", "open the sign-in"),
                ("tab", "next field"),
                ("esc", "back"),
            ],
            3,
        ),
    );
}

fn find(app: &App, view: &FindView, buf: &mut Buffer, area: Rect) {
    let (results, total) = app.find_results(&view.query);
    let shown = results.len().min(FIND_SHOWN);
    let rows = shown.max(3) as u16;
    let note_y = 6 + rows * 2;
    let spot = panel(buf, area, 80, note_y + 5, "Find");
    let mut c = Canvas::new(buf, spot);
    c.bg = Some(PANEL);
    c.boxed(Rect::new(2, 2, 76, 3), BLUE, "", PANEL);
    c.segs(
        4,
        3,
        &[
            seg("/ ", fg(BLUE)),
            seg(clip(&view.query, 56), strong()),
            cursor(true),
        ],
    );
    let matched = if view.query.trim().is_empty() {
        format!("{total} sessions")
    } else {
        format!("{} of {total}", results.len())
    };
    c.right(76, 3, &[seg(matched, fg(DIM))]);
    if view.query.trim().is_empty() {
        c.put(
            3,
            6,
            "Type a word of the title, the label, the folder or the id.",
            fg(DIM),
        );
    } else if results.is_empty() {
        c.put(3, 6, "Nothing matches.", fg(DIM));
    }
    let needle = view.query.trim().to_lowercase();
    for (index, found) in results.iter().take(FIND_SHOWN).enumerate() {
        let y = 6 + index as u16 * 2;
        let on = index == view.selected;
        let bg = if on { SELECTED } else { PANEL };
        if on {
            c.fill(2, y, 76, 1, SELECTED);
        }
        let room = 76usize.saturating_sub(12 + found.state.width() + 2);
        let title = clip(&found.title, room);
        let mut line = vec![
            seg(if on { "▸ " } else { "  " }, fg(BLUE).bg(bg)),
            seg(
                format!("{:<8}", found.agent.as_str()),
                fg(agent_color(found.agent)).bg(bg),
            ),
        ];
        let lower = title.to_lowercase();
        match lower
            .find(&needle)
            .filter(|_| !needle.is_empty() && lower.len() == title.len())
        {
            Some(at) => {
                let end = at + needle.len();
                line.push(seg(&title[..at], strong().bg(bg)));
                line.push(seg(
                    &title[at..end],
                    Style::default()
                        .fg(MATCH_FG)
                        .bg(YELLOW)
                        .add_modifier(Modifier::BOLD),
                ));
                line.push(seg(&title[end..], strong().bg(bg)));
            }
            None => line.push(seg(title, strong().bg(bg))),
        }
        c.segs(3, y, &line);
        c.right(77, y, &[seg(found.state.clone(), fg(found.color).bg(bg))]);
    }
    c.put(
        3,
        note_y,
        "Looks at the title, the label, the folder and the id. Archived sessions too.",
        fg(DIM),
    );
    c.segs(
        3,
        note_y + 2,
        &chips(&[("enter", "open"), ("↑↓", "move"), ("esc", "close")], 3),
    );
}

/// How many results the find dialog shows.
pub const FIND_SHOWN: usize = 5;

fn topic(
    app: &App,
    ids: &[String],
    text: &str,
    selected: usize,
    sync: bool,
    buf: &mut Buffer,
    area: Rect,
) {
    let choices = app.topic_choices();
    let count = choices.len() as u16;
    let check_y = 5 + count + 1;
    let hints_y = check_y + 3;
    let spot = panel(buf, area, 72, hints_y + 3, "Topic");
    let mut c = Canvas::new(buf, spot);
    c.bg = Some(PANEL);
    match ids {
        [one] => {
            let row = app.row(one);
            let title = row.map(|row| row.title.clone()).unwrap_or_default();
            c.put(3, 2, &clip(&title, 66), strong());
            if let Some(row) = row {
                c.segs(
                    3,
                    3,
                    &[
                        seg(row.agent.as_str(), fg(agent_color(row.agent))),
                        seg(format!(" · {}", row.account), fg(DIM)),
                    ],
                );
            }
        }
        many => {
            c.put(3, 2, &format!("{} sessions", many.len()), strong());
            c.put(3, 3, "the marked sessions", fg(DIM));
        }
    }
    for (index, choice) in choices.iter().enumerate() {
        let y = 5 + index as u16;
        let on = index == selected;
        let bg = if on { SELECTED } else { PANEL };
        if on {
            c.fill(2, y, 68, 1, SELECTED);
        }
        let mut line = vec![seg(
            if on { "(•) " } else { "( ) " },
            fg(if on { BLUE } else { DIM }).bg(bg),
        )];
        let name_style = if on { strong() } else { plain() }.bg(bg);
        match choice {
            TopicChoice::Existing { name, sessions, .. } => {
                line.push(seg(super::ui::fit(name, 18), name_style));
                line.push(seg(format!("{sessions} sessions"), fg(DIM).bg(bg)));
            }
            TopicChoice::None => line.push(seg("no topic", name_style)),
            TopicChoice::New => {
                line.push(seg("new topic", name_style));
                line.push(seg("  ", plain().bg(bg)));
                if text.is_empty() {
                    line.push(cursor(on));
                    line.push(seg("type a name", fg(DIM).bg(bg)));
                } else {
                    line.push(seg(text.to_string(), strong().bg(bg)));
                    line.push(cursor(on));
                }
            }
        }
        c.segs(3, y, &line);
    }
    c.segs(
        3,
        check_y,
        &[
            seg(
                if sync { "[x] " } else { "[ ] " },
                fg(if sync { GREEN } else { DIM }),
            ),
            seg("keep the sessions of this topic in sync", plain()),
        ],
    );
    c.put(
        7,
        check_y + 1,
        "Opening one pulls in what the others did since the last sync.",
        fg(DIM),
    );
    c.segs(
        3,
        hints_y,
        &chips(
            &[
                ("enter", "apply"),
                ("space", "sync on or off"),
                ("esc", "cancel"),
            ],
            3,
        ),
    );
}

fn archive(app: &App, id: &str, title: &str, restore: bool, buf: &mut Buffer, area: Rect) {
    let heading = if restore {
        "Restore"
    } else {
        "Close and archive"
    };
    let spot = panel(buf, area, 76, 11, heading);
    let mut c = Canvas::new(buf, spot);
    c.bg = Some(PANEL);
    c.put(3, 2, &clip(title, 70), strong());
    let row = app.row(id);
    if let Some(row) = row {
        let mut line = vec![
            seg(row.agent.as_str(), fg(agent_color(row.agent))),
            seg(format!(" · {} · ", row.account), fg(DIM)),
            seg(state_words(row.state), fg(state_color(row.state))),
        ];
        if !row.stage.is_empty() && row.stage != "-" {
            line.push(seg(format!(" · {}", row.stage), fg(PURPLE)));
        }
        c.segs(3, 3, &line);
    }
    let program = row.map_or("CLI", |row| row.agent.label());
    if restore {
        c.put(3, 5, "The session comes back to this list.", plain());
    } else {
        c.put(
            3,
            5,
            "The pane closes and the session leaves this list.",
            plain(),
        );
    }
    c.put(
        3,
        6,
        &format!("The transcript stays in the {program} folder. Ceiba deletes nothing."),
        fg(DIM),
    );
    let items: &[(&str, &str)] = if restore {
        &[("enter", "restore"), ("esc", "cancel")]
    } else {
        &[("enter", "close and archive"), ("esc", "keep it open")]
    };
    c.segs(3, 8, &chips(items, 3));
}

fn welcome(app: &App, view: &Welcome, buf: &mut Buffer, area: Rect) {
    let folders = app.welcome_folders(view);
    let reading = app.scanning && app.sessions.is_empty();
    let open_rows = folders.len() as u16;
    let open_y = 10;
    let usage_y = open_y + 1 + open_rows + 1;
    let accounts = app.sources.account_rows();
    let hints_y = usage_y + 1 + accounts.len().max(1) as u16 + 1;
    let spot = panel(buf, area, 76, hints_y + 3, "");
    let mut c = Canvas::new(buf, spot);
    c.bg = Some(PANEL);
    c.put(
        34,
        2,
        " ceiba ",
        Style::default()
            .fg(DARK)
            .bg(GREEN)
            .add_modifier(Modifier::BOLD),
    );
    c.put(42, 2, super::theme::VERSION, fg(DIM));
    c.put(20, 3, "sessions and rules for your AI CLIs", fg(DIM));
    c.put(4, 5, "Found on this machine", strong());
    for (index, (agent, version)) in view.clis.iter().enumerate() {
        let y = 6 + index as u16;
        let logins = accounts.iter().filter(|row| row.agent == *agent).count();
        let logins = match (version, logins) {
            (None, _) => "not found".to_string(),
            (_, 1) => "1 login".to_string(),
            (_, count) => format!("{count} logins"),
        };
        let here = app
            .sessions
            .iter()
            .filter(|session| session.agent == *agent && !session.archived)
            .filter(|session| match &view.start {
                Some(start) => session.cwd.starts_with(start),
                None => true,
            })
            .count();
        let place = if reading {
            "reading sessions…".to_string()
        } else if view.start.is_some() {
            format!("{here} sessions in this folder")
        } else {
            format!("{here} sessions")
        };
        let logins_style = if version.is_none() { fg(RED) } else { plain() };
        c.segs(
            6,
            y,
            &[
                seg(format!("{:<9}", agent.as_str()), fg(agent_color(*agent))),
                seg(format!("{logins:<12}"), logins_style),
                seg(place, fg(DIM)),
            ],
        );
    }
    let (packs, counts) = split_rules(&app.sources.rules_summary());
    c.segs(
        6,
        8,
        &[
            seg(format!("{:<9}", "rules"), fg(PURPLE)),
            seg(super::ui::fit(&packs, 12), plain()),
            seg(counts, fg(DIM)),
        ],
    );
    c.put(4, open_y, "Open", strong());
    let now = app.now();
    for (index, folder) in folders.iter().enumerate() {
        let y = open_y + 1 + index as u16;
        let on = index == view.selected;
        let (name, note) = match folder {
            Some(path) => {
                let count = app
                    .sessions
                    .iter()
                    .filter(|session| !session.archived && session.cwd == *path)
                    .count();
                let note = if reading {
                    "reading sessions…".to_string()
                } else if Some(path) == view.start.as_ref() {
                    format!("this folder · {count} sessions")
                } else {
                    let last = app
                        .sessions
                        .iter()
                        .filter(|session| session.cwd == *path)
                        .filter_map(|session| session.last_active)
                        .max();
                    format!("opened {} ago · {count} sessions", ago(last, now))
                };
                (super::show_folder(Some(path)), note)
            }
            None => (
                "everything".to_string(),
                if reading {
                    "all folders".to_string()
                } else {
                    format!(
                        "all folders · {} sessions",
                        app.sessions
                            .iter()
                            .filter(|session| !session.archived)
                            .count()
                    )
                },
            ),
        };
        if on {
            c.fill(4, y, 68, 1, SELECTED);
            c.segs(
                5,
                y,
                &[
                    seg("▸ ", fg(BLUE).bg(SELECTED)),
                    seg(super::ui::fit(&name, 29), strong().bg(SELECTED)),
                    seg(format!(" {note}"), fg(DIM).bg(SELECTED)),
                ],
            );
        } else {
            c.segs(
                7,
                y,
                &[
                    seg(super::ui::fit(&name, 29), plain()),
                    seg(format!(" {note}"), fg(DIM)),
                ],
            );
        }
    }
    c.put(4, usage_y, "Usage right now", strong());
    for (index, row) in accounts.iter().enumerate() {
        let y = usage_y + 1 + index as u16;
        let mut line = vec![
            seg(
                format!("{:<8}", row.agent.as_str()),
                fg(agent_color(row.agent)),
            ),
            seg(super::ui::fit(&row.name, 10), plain()),
        ];
        match usage_of(app, row.agent, &row.name) {
            Some(usage) if usage.missing.is_none() => {
                for (label, percent, pad) in [("5h ", usage.five_hour, 6), ("wk ", usage.week, 0)] {
                    line.push(seg(label, fg(DIM)));
                    match percent {
                        Some(percent) => {
                            let (cells, color) = bar(10, percent);
                            line.extend(cells);
                            line.push(seg(
                                format!(" {:<pad$}", format!("{percent:.0}%")),
                                fg(color),
                            ));
                        }
                        None => line.push(seg("not measured  ", fg(DIM))),
                    }
                }
            }
            Some(usage) => line.push(seg(usage.missing.clone().unwrap_or_default(), fg(DIM))),
            None => line.push(seg("reading usage…", fg(DIM))),
        }
        c.segs(6, y, &line);
    }
    c.segs(
        4,
        hints_y,
        &chips(&[("enter", "open"), ("↑↓", "move"), ("q", "quit")], 3),
    );
}

fn small(
    buf: &mut Buffer,
    area: Rect,
    w: u16,
    title: &str,
    lines: &[Vec<Seg>],
    hints: &[(&str, &str)],
) {
    let h = lines.len() as u16 + 6;
    let spot = panel(buf, area, w, h, title);
    let mut c = Canvas::new(buf, spot);
    c.bg = Some(PANEL);
    for (index, line) in lines.iter().enumerate() {
        c.segs(3, 2 + index as u16, line);
    }
    c.segs(3, h - 3, &chips(hints, 3));
}

fn picked(on: bool, text: &str) -> Vec<Seg> {
    if on {
        vec![
            seg("▸ ", fg(BLUE).bg(SELECTED)),
            seg(text.to_string(), strong().bg(SELECTED)),
        ]
    } else {
        vec![seg("  ", plain()), seg(text.to_string(), plain())]
    }
}

/// Draws the open dialog over the screen.
pub fn draw(app: &App, dialog: &Dialog, area: Rect, buf: &mut Buffer) {
    match dialog {
        Dialog::New(form) if form.handoff_of.is_some() => hand_off(app, form, buf, area),
        Dialog::New(form) => new_session(app, form, buf, area),
        Dialog::Folders { picker, .. } => folder_tree(picker, buf, area),
        Dialog::Rules(target) => rules(app, target.as_ref(), buf, area),
        Dialog::Evidence(target) => evidence(app, target.as_ref(), buf, area),
        Dialog::Usage(view) => usage(app, view, buf, area),
        Dialog::Find(view) => find(app, view, buf, area),
        Dialog::Topic {
            ids,
            text,
            selected,
            sync,
        } => topic(app, ids, text, *selected, *sync, buf, area),
        Dialog::Archive { id, title, restore } => archive(app, id, title, *restore, buf, area),
        Dialog::Welcome(view) => welcome(app, view, buf, area),
        Dialog::Label { text, .. } => small(
            buf,
            area,
            64,
            "Label",
            &[vec![seg(text.clone(), strong()), cursor(true)]],
            &[("enter", "save"), ("esc", "cancel")],
        ),
        Dialog::Workspaces { text, selected } => workspaces(app, text, *selected, buf, area),
        Dialog::Prompts {
            names,
            selected,
            ids,
        } => {
            let lines: Vec<Vec<Seg>> = names
                .iter()
                .take(16)
                .enumerate()
                .map(|(index, name)| picked(index == *selected, name))
                .collect();
            let title = match ids.len() {
                1 => "Send a saved prompt".to_string(),
                count => format!("Send a saved prompt to {count} sessions"),
            };
            small(
                buf,
                area,
                64,
                &title,
                &lines,
                &[("enter", "send"), ("esc", "close")],
            );
        }
        Dialog::Repeated {
            rows,
            week,
            selected,
        } => {
            let title = if *week {
                "Repeated refusals · the last 7 days"
            } else {
                "Repeated refusals · all sessions"
            };
            let other = if *week { "all" } else { "the last 7 days" };
            small(
                buf,
                area,
                112,
                title,
                &repeated_lines(rows, *selected),
                &[
                    ("enter", "its newest session"),
                    ("w", other),
                    ("esc", "close"),
                ],
            );
        }
        Dialog::Links { links, selected } => {
            let lines: Vec<Vec<Seg>> = links
                .iter()
                .take(16)
                .enumerate()
                .map(|(index, link)| picked(index == *selected, &clip(link, 90)))
                .collect();
            small(
                buf,
                area,
                100,
                "Copy a link",
                &lines,
                &[("enter", "copy"), ("a", "copy all"), ("esc", "close")],
            );
        }
        Dialog::TopicMenu {
            id,
            selected,
            rename,
        } => {
            let name = app.state.category_name(id).unwrap_or(id).to_string();
            match rename {
                Some(text) => small(
                    buf,
                    area,
                    64,
                    &format!("Topic `{name}`"),
                    &[vec![
                        seg("new name  ", fg(BLUE)),
                        seg(text.clone(), strong()),
                        cursor(true),
                    ]],
                    &[("enter", "save"), ("esc", "cancel")],
                ),
                None => {
                    let lines: Vec<Vec<Seg>> = TOPIC_MENU
                        .iter()
                        .enumerate()
                        .map(|(index, item)| {
                            let item = match (index, app.state.category_auto_sync(id)) {
                                (0, true) => "turn context sync off",
                                (0, false) => "turn context sync on",
                                _ => item,
                            };
                            picked(index == *selected, item)
                        })
                        .collect();
                    small(
                        buf,
                        area,
                        64,
                        &format!("Topic `{name}`"),
                        &lines,
                        &[("enter", "do it"), ("↑↓", "choose"), ("esc", "close")],
                    );
                }
            }
        }
        Dialog::Help => {
            let lines: Vec<Vec<Seg>> = HELP.iter().map(|line| vec![seg(*line, plain())]).collect();
            small(buf, area, 92, "Keys", &lines, &[("esc", "close")]);
        }
        Dialog::Screen(view) => screen(app, view, buf, area),
    }
}

/// The screen settings dialog: one row of radio choices for each setting, and where they are saved.
fn screen(app: &App, view: &ScreenView, buf: &mut Buffer, area: Rect) {
    let h = SCREEN_ROWS.len() as u16 * 3 + 7;
    let spot = panel(buf, area, 64, h, "Screen");
    let mut c = Canvas::new(buf, spot);
    c.bg = Some(PANEL);
    let chosen = view.chosen();
    for (index, (label, choices, note)) in SCREEN_ROWS.iter().enumerate() {
        let y = 2 + index as u16 * 3;
        c.put(3, y, label, label_style(index == view.row));
        let mut x = 16;
        for (at, choice) in choices.iter().enumerate() {
            x = c.segs(x, y, &radio(choice, at == chosen[index]));
        }
        c.put(16, y + 1, note, fg(DIM));
    }
    let saved = super::show_folder(Some(&super::settings::path(&app.home)));
    let y = 2 + SCREEN_ROWS.len() as u16 * 3;
    c.put(3, y, &clip(&format!("Saved in {saved}."), 58), fg(DIM));
    c.segs(
        3,
        y + 2,
        &chips(
            &[
                ("←→", "choose"),
                ("tab", "next"),
                ("enter", "save"),
                ("esc", "close"),
            ],
            3,
        ),
    );
}

/// The state of a session after a ` · ` separator: the symbol and the word, or only the word for a session that is not open.
fn state_words(state: RowState) -> String {
    let (symbol, word) = state.label();
    if state == RowState::NotOpen {
        word.to_string()
    } else {
        format!("{symbol} {word}")
    }
}

/// The state words of a found session.
pub fn found_state(state: RowState, archived: bool, last: &str) -> (String, ratatui::style::Color) {
    if archived {
        return (format!("archived · {last}"), DIM);
    }
    match state {
        RowState::NotOpen => (format!("not open · {last}"), DIM),
        state => {
            let (symbol, word) = state.label();
            (format!("{symbol} {word}"), state_color(state))
        }
    }
}
