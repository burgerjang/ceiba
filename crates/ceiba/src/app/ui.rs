//! Draws the list screen and the frame of every pane as the prototype draws them; the CLI draws the inside of a pane.

use std::collections::HashMap;
use std::path::Path;

use ceiba_core::{Agent, ModelInUse};
use ceiba_rules::flow::Proof;
use chrono::{DateTime, Local, TimeZone, Utc};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::Widget;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::model::{ago, measured_tokens, tokens, Chain, Line, Listing, Row, RowState, RulesMark};
use super::pulls::{Checks, PullRow, PullVerdict};
use super::settings::{Blink, Navigator, PaneStyle, Settings};
use super::theme::{
    bar, bar_color, chips, chips_fitting, fg, plain, seg, strong, width_of, Canvas, Seg, BLUE,
    BRIGHT, CHIP_IDLE, CYAN, DARK, DIM, GREEN, INK, ORANGE, PURPLE, RED, SELECTED, TINT_GREEN,
    TINT_YELLOW, TOP, VERSION, YELLOW,
};

/// One account line of the usage area.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Usage {
    pub agent: Option<Agent>,
    pub account: String,
    pub plan: String,
    pub five_hour: Option<f64>,
    pub week: Option<f64>,
    pub five_hour_resets: String,
    pub week_resets: String,
    pub five_hour_reset_at: Option<i64>,
    pub week_reset_at: Option<i64>,
    pub missing: Option<String>,
    /// The color of `missing`: yellow when the next reading may work, red when the user must act.
    pub missing_color: Option<Color>,
    /// The provider refused more use: the bars are full and the row says `blocked`.
    pub blocked: bool,
    /// Said after the bars when they come from an older reading.
    pub note: Option<String>,
}

/// `flow › stage` with the flow in purple and the stage in yellow, or green when the flow is done.
pub fn stage_segs(stage: &str) -> Vec<Seg> {
    match stage.split_once(" › ") {
        Some((flow, step)) => vec![
            seg(flow, fg(PURPLE)),
            seg(" › ", fg(DIM)),
            seg(step, fg(if step == "done" { GREEN } else { YELLOW })),
        ],
        None => vec![seg(stage, fg(PURPLE))],
    }
}

/// The color of a CLI name.
pub fn agent_color(agent: Agent) -> Color {
    match agent {
        Agent::Claude => ORANGE,
        Agent::Codex => CYAN,
    }
}

/// The color of a session state.
pub fn state_color(state: RowState) -> Color {
    match state {
        RowState::Working => GREEN,
        RowState::NeedsYou => YELLOW,
        RowState::NoProof | RowState::Limit { .. } => RED,
        RowState::Ready { .. } => GREEN,
        RowState::Done => BLUE,
        RowState::Idle | RowState::NotOpen => DIM,
    }
}

/// The spinner of a working pane: one frame every tenth of a second.
pub const SPINNER: [&str; 8] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧"];

/// How long the moving segment of the N2 rule is.
const SCAN_CELLS: i64 = 12;

/// How the screen draws at one moment: the view settings, the clock of the motion and the time.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    pub settings: Settings,
    /// Tenths of a second since the screen started.
    pub tick: u64,
    pub now: DateTime<Utc>,
}

impl Look {
    /// The default settings with motion off, for a screen drawn once.
    pub fn still(now: DateTime<Utc>) -> Self {
        Look {
            settings: Settings {
                motion: false,
                ..Settings::default()
            },
            tick: 0,
            now,
        }
    }

    /// The glyph of a working pane: a spinner frame, or `●` when motion is off.
    pub fn spinner(&self) -> &'static str {
        if self.settings.motion {
            SPINNER[(self.tick % SPINNER.len() as u64) as usize]
        } else {
            "●"
        }
    }

    /// True in the first half of every second, the reverse half of a blink.
    pub fn lit(&self) -> bool {
        self.tick % 10 < 5
    }

    /// How long a turn has run: `1m 12s`, or whole minutes when motion is off.
    pub fn elapsed(&self, time: std::time::Duration) -> String {
        let seconds = time.as_secs();
        let (hours, minutes, rest) = (seconds / 3600, seconds % 3600 / 60, seconds % 60);
        match (self.settings.motion, hours, minutes) {
            (_, 1.., _) => format!("{hours}h {minutes:02}m"),
            (true, 0, 0) => format!("{rest}s"),
            (true, 0, _) => format!("{minutes}m {rest:02}s"),
            (false, 0, _) => format!("{minutes}m"),
        }
    }

    /// The style of a `needs you` mark: steady reverse once seen or with motion off; `None` while a fading blink hides it.
    pub fn needs_style(&self, fresh: bool) -> Option<Style> {
        let reverse = Style::default()
            .fg(INK)
            .bg(YELLOW)
            .add_modifier(Modifier::BOLD);
        let normal = fg(YELLOW).add_modifier(Modifier::BOLD);
        if !fresh || !self.settings.motion {
            return Some(reverse);
        }
        match (self.settings.blink, self.lit()) {
            (Blink::None, _) | (Blink::Reverse, true) => Some(reverse),
            (Blink::Reverse, false) | (Blink::Fade, true) => Some(normal),
            (Blink::Fade, false) => None,
        }
    }

    /// A `needs you` mark as one piece; blank cells of the same width while it is hidden.
    pub fn needs_seg(&self, text: &str, fresh: bool) -> Seg {
        match self.needs_style(fresh) {
            Some(style) => seg(text, style),
            None => seg(" ".repeat(text.width()), plain()),
        }
    }
}

/// A reset time as the screen says it: `13:10` within a day, `Wed 13:10` later.
pub fn reset_clock(at: i64, now: DateTime<Utc>) -> String {
    match Local.timestamp_opt(at, 0).single() {
        Some(time) if at - now.timestamp() < 86_400 => time.format("%H:%M").to_string(),
        Some(time) => time.format("%a %H:%M").to_string(),
        None => String::new(),
    }
}

/// `resets 13:10` or `auto 13:10` after `limit`; empty when the reset time is unknown.
fn limit_when(resets_at: Option<i64>, auto: bool, now: DateTime<Utc>) -> String {
    match resets_at {
        Some(at) => format!(
            "{} {}",
            if auto { "auto" } else { "resets" },
            reset_clock(at, now)
        ),
        None if auto => "auto".to_string(),
        None => String::new(),
    }
}

/// `text` in exactly `width` screen cells: padded with spaces, or cut with `…`; a wide letter counts two cells.
pub fn fit(text: &str, width: usize) -> String {
    let cells = text.width();
    if cells <= width {
        return format!("{text}{}", " ".repeat(width - cells));
    }
    if width == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut used = 0;
    for c in text.chars() {
        let w = c.width().unwrap_or(0);
        if used + w > width - 1 {
            break;
        }
        out.push(c);
        used += w;
    }
    out.push('…');
    out.push_str(&" ".repeat(width - 1 - used));
    out
}

/// When a window resets, counted from `now`: `in 2h 10m`; the shortened label when the time is unknown.
pub fn reset_in(at: Option<i64>, label: &str, now: DateTime<Utc>) -> String {
    let Some(at) = at else {
        return if label.is_empty() {
            String::new()
        } else {
            format!("at {label}")
        };
    };
    let seconds = at - now.timestamp();
    if seconds <= 0 {
        return "now".to_string();
    }
    let (days, hours, minutes) = (
        seconds / 86_400,
        seconds % 86_400 / 3_600,
        seconds % 3_600 / 60,
    );
    match (days, hours) {
        (0, 0) => format!("in {minutes}m"),
        (0, _) => format!("in {hours}h {minutes:02}m"),
        _ => format!("in {days}d {hours}h"),
    }
}

/// When a window resets as a weekday and a clock time: `Mon 09:00`; the shortened label when the time is unknown.
pub fn reset_day(at: Option<i64>, label: &str) -> String {
    match at.and_then(|at| Local.timestamp_opt(at, 0).single()) {
        Some(time) => time.format("%a %H:%M").to_string(),
        None => label.to_string(),
    }
}

/// Where the columns of the list start and how many cells each takes with its gap; a width of 0 hides the column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Columns {
    pub title: u16,
    pub title_w: usize,
    pub workspace: u16,
    pub workspace_w: usize,
    pub stage: u16,
    pub stage_w: usize,
    pub account: u16,
    pub account_w: usize,
    pub state: u16,
    pub state_w: usize,
    pub tokens: u16,
    pub tokens_w: usize,
    pub last: u16,
}

/// The cells left of TITLE: the rail, the cursor, the pane number and the CLI.
const TITLE_X: u16 = 13;

/// The cells of LAST and the refusal count after it.
const LAST_CELLS: usize = 9;

/// The columns of the list for a screen width: TOKENS goes first, then ACCOUNT, then STAGE; WORKSPACE shows when `workspace` is set and the screen is wide enough.
pub fn columns(width: u16, workspace: bool) -> Columns {
    let w = width as usize;
    let workspace_w = if workspace && w >= 100 { 12 } else { 0 };
    let tokens_w = if w >= 110 { 13 } else { 0 };
    let account_w = match w {
        130.. => 16,
        95..=129 => 10,
        _ => 0,
    };
    let stage_w: usize = match w {
        120.. => 26,
        80..=119 => 20,
        _ => 0,
    };
    let stage_w = stage_w.saturating_sub(if workspace_w > 0 { 6 } else { 0 });
    let state_w = if w >= 90 { 23 } else { 18 };
    let fixed =
        TITLE_X as usize + 1 + workspace_w + stage_w + account_w + state_w + tokens_w + LAST_CELLS;
    let title_w = w.saturating_sub(fixed).max(10);
    let workspace_x = TITLE_X + title_w as u16 + 1;
    let stage = workspace_x + workspace_w as u16;
    let account = stage + stage_w as u16;
    let state = account + account_w as u16;
    let tokens = state + state_w as u16;
    Columns {
        title: TITLE_X,
        title_w,
        workspace: workspace_x,
        workspace_w,
        stage,
        stage_w,
        account,
        account_w,
        state,
        state_w,
        tokens,
        tokens_w,
        last: tokens + tokens_w as u16,
    }
}

/// What the list screen shows besides the rows.
pub struct ListView<'a> {
    pub listing: &'a Listing,
    pub selected: usize,
    pub marked: &'a [String],
    pub folder: &'a str,
    pub note: &'a str,
    pub usage: &'a [Usage],
    pub multi: bool,
    pub notice: Option<&'a str>,
    /// The open panes in the navigator's order; an open row takes its words from its tab.
    pub tabs: &'a [Tab],
    pub look: Look,
    /// The WORKSPACE cell of each folder while the list shows every workspace, and whether it lies outside the folder Ceiba started in.
    pub workspaces: Option<&'a HashMap<String, (String, bool)>>,
}

/// The WORKSPACE cell of each folder of the listing: the last name of the folder, or the last two names when two folders share the last one. The flag is true for a folder outside `started_in`.
pub fn workspace_labels(
    listing: &Listing,
    started_in: Option<&Path>,
) -> HashMap<String, (String, bool)> {
    let mut folders: Vec<&str> = listing
        .lines
        .iter()
        .filter_map(|line| match line {
            Line::Session(row) if !row.cwd.is_empty() => Some(row.cwd.as_str()),
            _ => None,
        })
        .collect();
    folders.sort_unstable();
    folders.dedup();
    let last = |folder: &str, names: usize| -> String {
        let parts: Vec<&str> = folder
            .rsplit('/')
            .filter(|part| !part.is_empty())
            .take(names)
            .collect();
        parts.into_iter().rev().collect::<Vec<_>>().join("/")
    };
    let mut seen: HashMap<String, usize> = HashMap::new();
    for folder in &folders {
        *seen.entry(last(folder, 1)).or_default() += 1;
    }
    folders
        .into_iter()
        .map(|folder| {
            let name = last(folder, 1);
            let label = if seen.get(&name).copied().unwrap_or(0) > 1 {
                last(folder, 2)
            } else {
                name
            };
            let outside = started_in.is_some_and(|started| !Path::new(folder).starts_with(started));
            (folder.to_string(), (label, outside))
        })
        .collect()
}

/// How many screen rows a line takes: an open pane takes two, one more when it has a goal line, and a blank row under it.
pub fn line_rows(line: &Line) -> usize {
    drawn_rows(line) + usize::from(matches!(line, Line::Session(row) if row.pane.is_some()))
}

/// The rows a line draws on, without the blank row under an open pane.
fn drawn_rows(line: &Line) -> usize {
    match line {
        Line::Session(row) if row.pane.is_some() => 2 + usize::from(row.goal.is_some()),
        _ => 1,
    }
}

/// The third row of an open pane: the goal the session told the user, cut to `room` cells, and the turn that said it.
fn goal_line(goal: &str, turn: u32, room: usize) -> Vec<Seg> {
    let head = "Goal ";
    let tail = format!("  · turn {turn}");
    let room = room.saturating_sub(head.width() + tail.width());
    let goal = if goal.width() > room {
        fit(goal, room).trim_end().to_string()
    } else {
        goal.to_string()
    };
    vec![seg(head, fg(BLUE)), seg(goal, plain()), seg(tail, fg(DIM))]
}

/// The index of the first line to draw so that every row of the selected line stays visible.
pub fn first_line(lines: &[Line], selected: usize, height: usize) -> usize {
    let Some(last) = lines.len().checked_sub(1) else {
        return 0;
    };
    let selected = selected.min(last);
    let mut used: usize =
        lines[..selected].iter().map(line_rows).sum::<usize>() + drawn_rows(&lines[selected]);
    let mut first = 0;
    while used > height && first < selected {
        used -= line_rows(&lines[first]);
        first += 1;
    }
    first
}

/// The line drawn `offset` rows under the first drawn line; `None` on the blank row under an open pane.
pub fn line_at(lines: &[Line], first: usize, offset: usize) -> Option<usize> {
    let mut top = 0;
    for (index, line) in lines.iter().enumerate().skip(first) {
        if offset < top + drawn_rows(line) {
            return Some(index);
        }
        top += line_rows(line);
        if offset < top {
            return None;
        }
    }
    None
}

/// The keys of the list, in the prototype's order; the help key stays when the line is cut.
pub const LIST_KEYS: [(&str, &str); 23] = [
    ("enter", "open"),
    ("v", "select"),
    ("n", "new"),
    ("/", "find"),
    ("p", "rules"),
    ("y", "evidence"),
    ("m", "repeated"),
    ("u", "accounts"),
    ("t", "topic"),
    ("h", "hand off"),
    ("x", "close and archive"),
    ("r", "measure"),
    ("e", "label"),
    ("i", "in progress"),
    ("c", "catch-up"),
    ("f", "new rules"),
    ("g", "go on"),
    ("s", "send prompt"),
    ("w", "workspace"),
    ("a", "archived"),
    ("o", "screen"),
    ("q", "quit"),
    ("?", "keys"),
];

/// The keys of the list while several sessions are being selected.
pub const MULTI_KEYS: [(&str, &str); 4] = [
    ("space", "mark"),
    ("enter", "open all"),
    ("t", "topic for all"),
    ("esc", "cancel"),
];

/// The keys of the session screen.
pub const SESSION_KEYS: [(&str, &str); 6] = [
    ("ctrl-x", "list"),
    ("tab", "next pane"),
    ("ctrl-q", "close pane"),
    ("ctrl-z", "one pane"),
    ("ctrl-y", "copy link"),
    ("shift-pageup", "scroll"),
];

/// The `ceiba` mark at the left of the top line.
fn logo() -> Style {
    Style::default()
        .fg(DARK)
        .bg(GREEN)
        .add_modifier(Modifier::BOLD)
}

/// Draws a notice at the right end of the blank second line, where it covers neither the column names nor a pane head.
pub fn toast(buf: &mut Buffer, area: Rect, notice: &str) {
    let text = format!(" {notice} ");
    let width = (text.width() as u16).min(area.width.saturating_sub(2));
    let x = area.width.saturating_sub(width + 2);
    let spot = Rect::new(
        area.x + x,
        area.y + 1.min(area.height.saturating_sub(1)),
        width,
        1,
    );
    super::theme::cut_wide_at_left(buf, spot);
    let mut c = Canvas::new(buf, spot);
    c.put(0, 0, &fit(&text, width as usize), logo());
}

/// The cells the account name takes in a usage row; `teamname.co.kr` fits.
const ACCOUNT_CELLS: usize = 16;

/// The rows the usage block takes: a rule named `usage` and one row for each account; none without an account.
pub fn usage_height(accounts: usize) -> u16 {
    if accounts == 0 {
        0
    } else {
        accounts as u16 + 1
    }
}

/// The fewest screen rows that keep the usage block under the panes; a shorter screen gives the rows to the panes.
const SESSION_USAGE_MIN_ROWS: u16 = 16;

/// The rows the usage block takes under the panes of a screen `rows` high.
pub fn session_usage_height(rows: u16, accounts: usize) -> u16 {
    let height = usage_height(accounts);
    if rows >= height + SESSION_USAGE_MIN_ROWS {
        height
    } else {
        0
    }
}

/// Draws the usage block in `area`, the same in the list and under the panes: a rule named `usage`, then one row for each account.
pub fn usage_block(buf: &mut Buffer, area: Rect, usage: &[Usage], now: DateTime<Utc>) {
    if usage.is_empty() || area.height == 0 {
        return;
    }
    let w = area.width;
    let mut c = Canvas::new(buf, area);
    c.hline(0, 0, w, DIM);
    c.put(2, 0, " usage ", fg(DIM));
    for (index, usage) in usage.iter().enumerate() {
        c.segs(2, 1 + index as u16, &usage_row(usage, w, now));
    }
}

/// The usage footer row of one account.
fn usage_row(usage: &Usage, width: u16, now: DateTime<Utc>) -> Vec<Seg> {
    let name = usage.agent.map_or("", |agent| agent.as_str());
    let color = usage.agent.map_or(Color::Reset, agent_color);
    let mut out = vec![
        seg(fit(name, 8), fg(color)),
        seg(fit(&usage.account, ACCOUNT_CELLS), plain()),
        seg(fit(&usage.plan, 10), fg(DIM)),
    ];
    if let Some(reason) = &usage.missing {
        out.push(seg(reason.clone(), fg(usage.missing_color.unwrap_or(DIM))));
        return out;
    }
    let windows = [
        (
            "5h ",
            usage.five_hour,
            reset_in(usage.five_hour_reset_at, &usage.five_hour_resets, now),
            20,
        ),
        (
            "wk ",
            usage.week,
            reset_day(usage.week_reset_at, &usage.week_resets),
            0,
        ),
    ];
    for (index, (label, percent, reset, pad)) in windows.into_iter().enumerate() {
        if index == 1 && width < 90 {
            break;
        }
        out.push(seg(label, fg(DIM)));
        match percent {
            Some(percent) => {
                let (cells, color) = bar(10, percent);
                out.extend(cells);
                out.push(seg(format!(" {:<5}", format!("{percent:.0}%")), fg(color)));
            }
            None => out.push(seg(fit("not measured", 16), fg(DIM))),
        }
        let room = if index == 0 {
            width >= 110
        } else {
            width >= 126
        };
        let reset = if reset.is_empty() {
            String::new()
        } else {
            format!("resets {reset}")
        };
        if room && index == 0 {
            out.push(seg(fit(&reset, pad), fg(DIM)));
        } else if room {
            out.push(seg(reset, fg(DIM)));
        } else if index == 0 {
            out.push(seg("  ", plain()));
        }
    }
    if usage.blocked {
        out.push(seg("  blocked", fg(RED).add_modifier(Modifier::BOLD)));
    }
    if let Some(note) = &usage.note {
        out.push(seg(format!("  {note}"), fg(DIM)));
    }
    out
}

/// A tool call as the pane shows it: the tool in cyan, then what it runs.
fn call_segs(call: &str) -> Vec<Seg> {
    match call.split_once(' ') {
        Some((tool, rest)) => vec![seg(format!("{tool} "), fg(CYAN)), seg(rest, plain())],
        None => vec![seg(call, fg(CYAN))],
    }
}

/// The window a usage limit names, as the pane says it.
fn window_name(kind: Option<&str>) -> &'static str {
    match kind {
        Some("five_hour") => "5-hour",
        Some(kind) if kind.starts_with("seven_day") || kind.contains("week") => "weekly",
        _ => "usage",
    }
}

/// The STATE cell of a row in `room` cells: the pane's words for an open row, the saved result for a closed one.
fn state_cell(row: &Row, tab: Option<&Tab>, look: &Look, room: usize) -> Vec<Seg> {
    let bold = |color: Color| fg(color).add_modifier(Modifier::BOLD);
    let Some(tab) = tab else {
        return match row.state {
            RowState::Done => vec![seg("✓ done", fg(BLUE))],
            RowState::NoProof => vec![seg("■ no proof", fg(RED))],
            _ => vec![seg("·", fg(DIM))],
        };
    };
    let short = room < 22;
    let at_rest = matches!(
        tab.state,
        RowState::Done | RowState::Idle | RowState::NoProof
    );
    match &tab.verdict {
        Some((by, true)) if at_rest => return vec![seg(format!("✓ verified · {by}"), fg(BLUE))],
        Some((by, false)) if at_rest => {
            return vec![seg(format!("✗ not verified · {by}"), fg(RED))]
        }
        _ => {}
    }
    match tab.state {
        RowState::Working => {
            let mut out = vec![
                seg(look.spinner(), fg(GREEN)),
                seg(" working ", fg(GREEN)),
                seg(look.elapsed(tab.working.unwrap_or_default()), fg(GREEN)),
            ];
            if let Some((used, tries, _)) = tab.keep {
                out.push(seg(format!(" ↻ {used}/{tries}"), fg(YELLOW)));
            }
            out
        }
        RowState::NeedsYou => vec![look.needs_seg("! needs you", tab.fresh_request)],
        RowState::Limit { resets_at, auto } => {
            let when = limit_when(resets_at, auto, look.now);
            let when = match (short, resets_at) {
                (true, Some(at)) if !auto => reset_clock(at, look.now),
                _ => when,
            };
            let mut out = vec![seg("■", fg(RED)), seg(" limit", bold(RED))];
            if !when.is_empty() {
                out.push(seg(format!(" · {when}"), fg(DIM)));
            }
            out
        }
        RowState::Ready { reset_at } => {
            let mut out = vec![seg("○", fg(GREEN)), seg(" ready", bold(GREEN))];
            if let Some(at) = reset_at {
                let word = if short { "" } else { "reset " };
                out.push(seg(
                    format!(" · {word}{}", reset_clock(at, look.now)),
                    fg(DIM),
                ));
            }
            out
        }
        RowState::Done => {
            let when = match ago(tab.ended, look.now).as_str() {
                "-" => "✓ done".to_string(),
                "now" => "✓ done now".to_string(),
                then => format!("✓ done {then} ago"),
            };
            vec![seg(when, fg(BLUE))]
        }
        RowState::NoProof => match tab.keep {
            Some((used, tries, true)) => vec![
                seg("■ stopped", fg(RED)),
                seg(format!(" ↻ {used}/{tries}"), fg(YELLOW)),
            ],
            _ => vec![seg("■ no proof", fg(RED))],
        },
        RowState::Idle | RowState::NotOpen => vec![seg("○ idle", fg(DIM))],
    }
}

/// The second row of an open pane: what it does now or why it stopped, in the pane's words, and its topic.
fn doing_line(row: &Row, tab: &Tab, usage: &[Usage], look: &Look) -> Vec<Seg> {
    let mut out = Vec::new();
    if tab.rules_error {
        out.push(seg("rules error", fg(RED).add_modifier(Modifier::BOLD)));
        out.push(seg(" · ", fg(DIM)));
    }
    let cli = tab.agent.as_str();
    match tab.state {
        RowState::Working => match &tab.doing {
            Some(call) => out.extend(call_segs(call)),
            None => out.push(seg("no tool call yet in this turn", fg(DIM))),
        },
        RowState::NeedsYou => match &tab.asking {
            Some(asking) => {
                out.push(seg("asks ", fg(YELLOW)));
                out.extend(call_segs(tab.doing.as_deref().unwrap_or(asking)));
            }
            None => out.push(seg("waits for your answer on its screen", fg(YELLOW))),
        },
        RowState::Limit { resets_at, auto } => {
            let window = window_name(tab.limit_kind.as_deref());
            out.push(seg(format!("You've hit your {window} limit"), fg(RED)));
            let reading = usage
                .iter()
                .find(|usage| usage.agent == Some(tab.agent) && usage.account == tab.account);
            let used = reading.and_then(|usage| match window {
                "5-hour" => usage.five_hour,
                "weekly" => usage.week,
                _ => usage
                    .five_hour
                    .into_iter()
                    .chain(usage.week)
                    .reduce(f64::max),
            });
            if let Some(used) = used {
                out.push(seg(format!(" · {} at {used:.0}%", tab.account), fg(DIM)));
            }
            if let Some(at) = resets_at {
                let verb = if auto { "continues" } else { "resets" };
                out.push(seg(
                    format!(" · {verb} {}", reset_in(Some(at), "", look.now)),
                    fg(DIM),
                ));
            }
        }
        RowState::Ready { reset_at } => {
            let when = reset_at.map_or(String::new(), |at| {
                format!(" {}", reset_clock(at, look.now))
            });
            out.push(seg(format!("limit reset{when}"), fg(GREEN)));
            out.push(seg(" · type a prompt to go on", fg(DIM)));
        }
        RowState::Done => match &tab.proof {
            Some((stage, proof)) => {
                let (what, at, tail) = super::dialog::proof_words(proof);
                out.push(seg(format!("✓ {stage} "), fg(GREEN)));
                out.push(seg(what, plain()));
                out.push(seg(format!(" {at}"), fg(DIM)));
                if !tail.is_empty() {
                    out.push(seg(format!(" · {tail}"), fg(DIM)));
                }
            }
            None => {
                out.push(seg("the turn ended", fg(BLUE)));
                if let Some(flow) = &tab.flow {
                    out.push(seg(format!(" · {flow}"), fg(DIM)));
                }
            }
        },
        RowState::NoProof => {
            out.push(seg("stopped without proof", fg(RED)));
            out.push(seg(
                format!(" · {}", tab.flow.as_deref().unwrap_or(cli)),
                fg(DIM),
            ));
        }
        RowState::Idle | RowState::NotOpen => {
            out.push(seg("waits for a prompt", fg(DIM)));
        }
    }
    if let Some(topic) = &row.topic {
        out.push(seg(" · in ", fg(DIM)));
        out.push(seg(topic.clone(), fg(PURPLE)));
    }
    out
}

impl ListView<'_> {
    /// The top line: the mark, the folder, how many sessions are active, and the navigator's counts at the right.
    fn top(&self, c: &mut Canvas, w: u16) {
        c.fill(0, 0, w, 1, TOP);
        c.bg = Some(TOP);
        let mut summary: Vec<Seg> = Vec::new();
        for row in counts(self.tabs, &self.look) {
            if !summary.is_empty() {
                summary.push(seg(" · ", fg(DIM)));
            }
            summary.extend(row);
        }
        if summary.is_empty() {
            let open = self.listing.open;
            summary = vec![
                seg(open.to_string(), fg(if open > 0 { BLUE } else { DIM })),
                seg(" open", fg(DIM)),
            ];
        }
        let active = format!("{} active of {}", self.listing.active, self.listing.total);
        let note = if self.note.is_empty() {
            0
        } else {
            self.note.width() + 4
        };
        let right = 4 + width_of(&summary) + 4 + "? keys".len() + 1;
        let room =
            (w as usize).saturating_sub(10 + VERSION.len() + 4 + active.width() + note + right);
        let x = c.put(1, 0, " ceiba ", logo());
        let x = c.put(x + 1, 0, VERSION, fg(DIM));
        let x = c.put(x + 1, 0, &tail(self.folder, room), strong());
        let count = self.listing.active;
        let mut x = c.segs(
            x + 4,
            0,
            &[
                seg(count.to_string(), fg(if count > 0 { GREEN } else { DIM })),
                seg(format!(" active of {}", self.listing.total), fg(DIM)),
            ],
        );
        if !self.note.is_empty() {
            x = c.put(x + 4, 0, self.note, fg(YELLOW));
        }
        let keys = c.right(w.saturating_sub(1), 0, &[seg("? keys", fg(DIM))]);
        let end = keys.saturating_sub(4);
        if end as usize >= x as usize + 2 + width_of(&summary) {
            c.right(end, 0, &summary);
        }
        c.bg = None;
    }

    /// The head of the open block: `open 3 panes`, a rule and the key back to the panes.
    /// One open pull request: its place in the merge order, its number and branch, what it is based on, its checks, its verdict and what comes next.
    fn pull(&self, c: &mut Canvas, y: u16, w: u16, row: &PullRow, chosen: bool, cols: &Columns) {
        if chosen {
            c.fill(0, y, w, 1, SELECTED);
            c.bg = Some(SELECTED);
            c.put(1, y, "▸", fg(BLUE));
        }
        c.put(3, y, &row.order.to_string(), fg(DIM));
        let number = format!("#{}", row.number);
        c.put(5, y, &number, fg(BLUE));
        let room = (cols.title as usize + cols.title_w).saturating_sub(cols.title as usize);
        c.put(cols.title, y, fit(&row.branch, room).trim_end(), plain());
        if cols.stage_w > 0 {
            let base = vec![seg("base ", fg(DIM)), seg(row.base.clone(), plain())];
            clip_segs(
                c,
                cols.stage,
                y,
                &base,
                cols.stage + cols.stage_w as u16 - 1,
            );
        }
        if cols.account_w > 0 {
            let (text, color) = match row.checks {
                Checks::Pass => ("checks pass", GREEN),
                Checks::Running => ("checks run", YELLOW),
                Checks::Fail => ("checks fail", RED),
                Checks::None => ("no checks", DIM),
            };
            c.put(
                cols.account,
                y,
                fit(text, cols.account_w - 1).trim_end(),
                fg(color),
            );
        }
        let verdict = match &row.verdict {
            PullVerdict::Verified(by) => seg(format!("✓ verified · {by}"), fg(BLUE)),
            PullVerdict::NotVerified(by) => seg(format!("✗ not verified · {by}"), fg(RED)),
            PullVerdict::Waiting(number) => seg(format!("waiting for #{number}"), fg(YELLOW)),
            PullVerdict::Cleared => seg("verdict cleared", fg(YELLOW)),
            PullVerdict::None => seg("·", fg(DIM)),
        };
        let end = clip_segs(
            c,
            cols.state,
            y,
            &[verdict],
            cols.state + cols.state_w as u16 - 1,
        );
        let next = vec![seg(row.next.clone(), fg(DIM))];
        clip_segs(
            c,
            end.max(cols.state + cols.state_w as u16),
            y,
            &next,
            w.saturating_sub(1),
        );
        c.bg = None;
    }

    fn open_head(&self, c: &mut Canvas, y: u16, w: u16, count: usize) {
        let x = c.put(1, y, "open", strong());
        let noun = if count == 1 { "pane" } else { "panes" };
        let x = c.put(x + 1, y, &format!("{count} {noun} "), fg(DIM));
        let keys = chips(&[("ctrl-x", "panes")], 0);
        let end = w.saturating_sub(width_of(&keys) as u16 + 1);
        if end < x + 2 {
            return;
        }
        let rule = end - x - 1;
        let working = self.tabs.iter().any(|tab| tab.state == RowState::Working);
        match (self.look.settings.pane, working, self.look.settings.motion) {
            (PaneStyle::N2, true, false) => c.hline(x, y, rule, GREEN),
            (PaneStyle::N2, true, true) => {
                c.hline(x, y, rule, DIM);
                let at = (self.look.tick as i64 * 2) % (rule as i64 + SCAN_CELLS) - SCAN_CELLS;
                let (from, to) = (at.max(0), (at + SCAN_CELLS).min(rule as i64));
                if to > from {
                    c.put(
                        x + from as u16,
                        y,
                        &"─".repeat((to - from) as usize),
                        fg(GREEN),
                    );
                }
            }
            _ => c.hline(x, y, rule, DIM),
        }
        c.segs(end, y, &keys);
    }

    /// Draws one session row at `y`; an open row takes a second row for what its pane does.
    fn session(&self, c: &mut Canvas, y: u16, w: u16, row: &Row, chosen: bool, cols: &Columns) {
        let tab = row.pane.and_then(|index| self.tabs.get(index));
        let goal = row.goal.as_ref().filter(|_| tab.is_some());
        let rows = match (tab, goal) {
            (Some(_), Some(_)) => 3,
            (Some(_), None) => 2,
            (None, _) => 1,
        };
        let style = self.look.settings.pane;
        let tint = match (style, tab.map(|tab| tab.state)) {
            (PaneStyle::N1, Some(RowState::Working)) => Some(TINT_GREEN),
            (PaneStyle::N1, Some(RowState::NeedsYou)) => Some(TINT_YELLOW),
            _ => None,
        };
        let bg = if chosen { Some(SELECTED) } else { tint };
        if let Some(bg) = bg {
            c.fill(0, y, w, rows, bg);
        }
        c.bg = bg;
        if let (PaneStyle::R3, Some(tab)) = (style, tab) {
            let rail = if tab.state.live() { "▌" } else { "│" };
            for k in 0..rows {
                c.put(0, y + k, rail, fg(state_color(tab.state)));
            }
        }
        let marked = self.marked.contains(&row.id);
        let pointer = match (chosen, marked) {
            (true, _) => ("▸", fg(BLUE)),
            (false, true) => ("*", fg(YELLOW)),
            _ => (" ", plain()),
        };
        c.put(1, y, pointer.0, pointer.1);
        if let Some(index) = row.pane {
            let number = (index + 1).to_string();
            c.put(3, y, &number, fg(if chosen { BLUE } else { DIM }));
        }
        c.put(5, y, row.agent.as_str(), fg(agent_color(row.agent)));
        let chain = match row.chain {
            Chain::None => "",
            Chain::First => "┌ ",
            Chain::Middle => "├ ",
            Chain::Last => "└ ",
        };
        let mut x = c.put(cols.title, y, chain, fg(DIM));
        if row.asks_nothing {
            x = c.put(x, y, "⚠ ", fg(RED));
        }
        if row.in_progress {
            x = c.put(x, y, "◆ ", fg(PURPLE));
        }
        let title_style = if row.open { strong() } else { plain() };
        let room = (cols.title as usize + cols.title_w).saturating_sub(x as usize);
        c.put(x, y, fit(&row.title, room).trim_end(), title_style);
        if let Some((label, outside)) = self
            .workspaces
            .filter(|_| cols.workspace_w > 0)
            .and_then(|labels| labels.get(&row.cwd))
        {
            let style = if *outside { fg(YELLOW) } else { plain() };
            c.put(
                cols.workspace,
                y,
                fit(label, cols.workspace_w - 1).trim_end(),
                style,
            );
        }
        if cols.stage_w > 0 {
            let segs = if row.rules_error {
                vec![seg("rules error", fg(RED))]
            } else if row.rules == RulesMark::Reopen {
                vec![seg("rules changed", fg(YELLOW))]
            } else if row.stage.is_empty() || row.stage == "-" {
                vec![seg("-", fg(DIM))]
            } else {
                stage_segs(&row.stage)
            };
            clip_segs(
                c,
                cols.stage,
                y,
                &segs,
                cols.stage + cols.stage_w as u16 - 1,
            );
        }
        if cols.account_w > 0 {
            let blocked = self.usage.iter().any(|usage| {
                usage.blocked && usage.agent == Some(row.agent) && usage.account == row.account
            });
            let style = if blocked { fg(RED) } else { plain() };
            c.put(
                cols.account,
                y,
                fit(&row.account, cols.account_w - 1).trim_end(),
                style,
            );
        }
        let room = cols.state_w - 1;
        let state = state_cell(row, tab, &self.look, room);
        clip_segs(c, cols.state, y, &state, cols.state + room as u16);
        if cols.tokens_w > 0 {
            let style = if row.tokens.is_some() {
                plain()
            } else {
                fg(DIM)
            };
            c.put(cols.tokens, y, &measured_tokens(row.tokens), style);
        }
        c.put(cols.last, y, &ago(row.last, self.look.now), fg(DIM));
        if row.refusals > 0 {
            c.put(cols.last + 5, y, &format!("g{}", row.refusals), fg(RED));
        }
        if let Some(tab) = tab {
            let line = doing_line(row, tab, self.usage, &self.look);
            clip_segs(c, cols.title + 2, y + 1, &line, w.saturating_sub(2));
        }
        if let Some(goal) = goal {
            let x = cols.title + 2;
            let line = goal_line(&goal.text, goal.turn, w.saturating_sub(2 + x) as usize);
            clip_segs(c, x, y + 2, &line, w.saturating_sub(2));
        }
        c.bg = None;
    }
}

impl Widget for &ListView<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        let w = area.width;
        let h = area.height;
        let cols = columns(w, self.workspaces.is_some());
        let usage_rows = usage_height(self.usage.len());
        let usage_y = h.saturating_sub(2 + usage_rows);
        let body = usage_y.saturating_sub(3);
        {
            let mut c = Canvas::new(buf, area);
            self.top(&mut c, w);
            c.put(3, 2, "#", fg(DIM));
            c.put(5, 2, "CLI", fg(DIM));
            c.put(cols.title, 2, "TITLE", fg(DIM));
            if cols.workspace_w > 0 {
                c.put(cols.workspace, 2, "WORKSPACE", fg(DIM));
            }
            if cols.stage_w > 0 {
                c.put(cols.stage, 2, "STAGE", fg(DIM));
            }
            if cols.account_w > 0 {
                c.put(cols.account, 2, "ACCOUNT", fg(DIM));
            }
            c.put(cols.state, 2, "STATE", fg(DIM));
            if cols.tokens_w > 0 {
                c.put(cols.tokens, 2, "TOKENS", fg(DIM));
            }
            c.put(cols.last, 2, "LAST", fg(DIM));
        }
        {
            let rows = Rect::new(area.x, area.y + 3.min(h), w, body);
            let mut c = Canvas::new(buf, rows);
            let lines = &self.listing.lines;
            let first = first_line(lines, self.selected, body as usize);
            let mut y = 0usize;
            for (index, line) in lines.iter().enumerate().skip(first) {
                if y >= body as usize {
                    break;
                }
                let at = y as u16;
                let chosen = index == self.selected;
                match line {
                    Line::Divider(name) => {
                        let end = c.put(1, at, name, fg(DIM));
                        c.hline(end + 1, at, w.saturating_sub(end + 2), DIM);
                    }
                    Line::OpenPanes(count) => self.open_head(&mut c, at, w, *count),
                    Line::Pulls {
                        total,
                        verified,
                        waiting,
                    } => {
                        let x = c.put(1, at, "pull requests", strong());
                        let x = c.put(x + 1, at, &format!("{total} "), fg(DIM));
                        let mut tail = format!(" {verified} verified");
                        if *waiting > 0 {
                            tail.push_str(&format!(" · {waiting} waiting"));
                        }
                        tail.push(' ');
                        let end = w.saturating_sub(tail.width() as u16 + 2);
                        if end > x {
                            c.hline(x, at, end - x, DIM);
                            c.put(end, at, &tail, fg(DIM));
                        }
                    }
                    Line::Pull(row) => self.pull(&mut c, at, w, row, chosen, &cols),
                    Line::Topic {
                        name,
                        sessions,
                        open,
                        sync,
                        collapsed,
                        ..
                    } => {
                        if chosen {
                            c.fill(0, at, w, 1, SELECTED);
                            c.bg = Some(SELECTED);
                        }
                        let arrow = if *collapsed { "▸ " } else { "▾ " };
                        let mut parts = vec![
                            seg(arrow, fg(DIM)),
                            seg(name.clone(), fg(PURPLE)),
                            seg(format!("  {sessions} sessions"), fg(DIM)),
                        ];
                        if *open > 0 {
                            parts.push(seg(format!(" · {open} open ↑"), fg(DIM)));
                        }
                        if *sync {
                            parts.push(seg(" · context sync on", fg(DIM)));
                        }
                        c.segs(1, at, &parts);
                        c.bg = None;
                    }
                    Line::Session(row) => self.session(&mut c, at, w, row, chosen, &cols),
                }
                y += line_rows(line);
            }
            if lines.is_empty() {
                c.put(3, 0, "No session here. Press n to start one.", fg(DIM));
            }
        }
        usage_block(
            buf,
            Rect::new(area.x, area.y + usage_y, w, usage_rows),
            self.usage,
            self.look.now,
        );
        let mut c = Canvas::new(buf, area);
        let keys_y = h.saturating_sub(1);
        if self.multi {
            let x = c.put(1, keys_y, "multi-select   ", fg(YELLOW));
            c.segs(
                x,
                keys_y,
                &chips_fitting(&MULTI_KEYS, w.saturating_sub(x) as usize),
            );
        } else {
            c.segs(
                1,
                keys_y,
                &chips_fitting(&LIST_KEYS, w.saturating_sub(2) as usize),
            );
        }
        if let Some(notice) = self.notice {
            toast(buf, area, notice);
        }
    }
}

/// One open pane as the tab line and the navigator show it.
#[derive(Clone, Debug, PartialEq)]
pub struct Tab {
    pub title: String,
    pub state: RowState,
    pub agent: Agent,
    pub account: String,
    /// How long the pane has worked on this turn.
    pub working: Option<std::time::Duration>,
    /// The `needs you` mark blinks: a request the user has not looked at yet.
    pub fresh_request: bool,
    /// What the CLI asks to approve, such as `git push`.
    pub asking: Option<String>,
    /// When the last turn ended, for `done 3m ago`.
    pub ended: Option<DateTime<Utc>>,
    pub flow: Option<String>,
    /// A hook of the pane failed and no later hook has worked yet.
    pub rules_error: bool,
    /// The tool call the pane ran last in this turn, such as `Bash cargo test --all`.
    pub doing: Option<String>,
    /// The window of the usage limit the pane stopped on, such as `five_hour`.
    pub limit_kind: Option<String>,
    /// The newest proof of a met stage, with the stage's name.
    pub proof: Option<(String, Proof)>,
    /// What a verifier found, with the CLI that verified: true when the proof passed again.
    pub verdict: Option<(String, bool)>,
    /// For a session that keeps going: the refused stops of this turn, the tries it has, and whether it stopped without proof.
    pub keep: Option<(u32, u32, bool)>,
}

impl Tab {
    /// A tab of a Claude Code pane with only a title and a state.
    pub fn new(title: &str, state: RowState) -> Self {
        Tab {
            title: title.to_string(),
            state,
            agent: Agent::Claude,
            account: String::new(),
            working: None,
            fresh_request: false,
            asking: None,
            ended: None,
            flow: None,
            rules_error: false,
            doing: None,
            limit_kind: None,
            proof: None,
            verdict: None,
            keep: None,
        }
    }

    /// The state glyph: the spinner while the pane works.
    fn glyph(&self, look: &Look) -> &'static str {
        match self.state {
            RowState::Working => look.spinner(),
            state => state.label().0,
        }
    }
}

/// One line for each state that some pane is in: `⠋ 1 running`, `! 1 needs you`, `■ 1 limit`.
pub fn counts(tabs: &[Tab], look: &Look) -> Vec<Vec<Seg>> {
    let count = |want: fn(&RowState) -> bool| tabs.iter().filter(|tab| want(&tab.state)).count();
    let working = count(|state| *state == RowState::Working);
    let needs = count(|state| *state == RowState::NeedsYou);
    let limit = count(|state| matches!(state, RowState::Limit { .. }));
    let fresh = tabs
        .iter()
        .any(|tab| tab.state == RowState::NeedsYou && tab.fresh_request);
    let mut rows = Vec::new();
    if working > 0 {
        rows.push(vec![
            seg(look.spinner(), fg(GREEN)),
            seg(format!(" {working} running"), fg(GREEN)),
        ]);
    }
    if needs > 0 {
        rows.push(vec![look.needs_seg(&format!("! {needs} needs you"), fresh)]);
    }
    if limit > 0 {
        rows.push(vec![seg(format!("■ {limit} limit"), fg(RED))]);
    }
    rows
}

/// Draws the top line of the session screen: the mark, one tab for each open pane, the counts and the way back to the list.
pub fn tab_line(
    buf: &mut Buffer,
    area: Rect,
    tabs: &[Tab],
    current: usize,
    hidden: usize,
    look: &Look,
) {
    let w = area.width;
    let mut c = Canvas::new(buf, Rect::new(area.x, area.y, w, 1));
    c.fill(0, 0, w, 1, TOP);
    let mut x = c.put(1, 0, " ceiba ", logo());
    x = c.put(x + 1, 0, VERSION, fg(DIM).bg(TOP)) + 1;
    let mut summary: Vec<Seg> = Vec::new();
    for row in counts(tabs, look) {
        if !summary.is_empty() {
            summary.push(seg(" · ", fg(DIM)));
        }
        summary.extend(row);
    }
    let summary_w = width_of(&summary);
    let right = if hidden > 0 { 32 } else { 14 } + summary_w + usize::from(summary_w > 0) * 2;
    let room = (w as usize).saturating_sub(x as usize + right) / tabs.len().max(1);
    let title_w = room.saturating_sub(7).min(22);
    for (index, tab) in tabs.iter().enumerate() {
        let on = index == current;
        let bg = if on { SELECTED } else { TOP };
        x = c.put(x, 0, &format!(" {} ", index + 1), fg(DIM).bg(bg));
        let glyph = tab.glyph(look);
        let mark = match look.needs_style(tab.fresh_request) {
            Some(style) if tab.state == RowState::NeedsYou && !on => seg(glyph, style),
            None if tab.state == RowState::NeedsYou && !on => seg(" ", plain().bg(bg)),
            _ => seg(glyph, fg(state_color(tab.state)).bg(bg)),
        };
        x = c.segs(x, 0, &[mark]);
        let title = if title_w >= 4 {
            format!(" {} ", fit(&tab.title, title_w).trim_end())
        } else {
            " ".to_string()
        };
        let style = if on { strong() } else { fg(DIM) };
        x = c.put(x, 0, &title, style.bg(bg)) + 1;
    }
    let end = c.right(w - 1, 0, &[seg("ctrl-x  list", fg(DIM).bg(TOP))]);
    let mut end = end.saturating_sub(2);
    if summary_w > 0 {
        let summary: Vec<Seg> = summary
            .into_iter()
            .map(|(text, style)| {
                (
                    text,
                    if style.bg.is_none() {
                        style.bg(TOP)
                    } else {
                        style
                    },
                )
            })
            .collect();
        end = c.right(end, 0, &summary).saturating_sub(2);
    }
    if hidden > 0 {
        c.right(
            end.saturating_sub(1),
            0,
            &[seg(
                format!("one pane · {hidden} hidden"),
                fg(ORANGE).bg(TOP),
            )],
        );
    }
}

/// How many columns the navigator takes beside the panes, without the rule between them.
pub const NAV_W: u16 = 28;

/// The narrowest screen that keeps the navigator beside the panes; a narrower one shows the top line.
pub const NAV_MIN_COLS: u16 = 100;

/// Where the pane list stands on a screen `cols` wide: the setting, or the top line on a narrow screen.
pub fn nav_place(setting: Navigator, cols: u16) -> Navigator {
    if setting != Navigator::Top && cols < NAV_MIN_COLS {
        Navigator::Top
    } else {
        setting
    }
}

/// The column of the navigator beside the panes, when it stands at a side.
pub fn nav_area(screen: Rect, nav: Navigator) -> Option<Rect> {
    let height = screen.height.saturating_sub(1);
    match nav {
        Navigator::Top => None,
        Navigator::Right => Some(Rect::new(
            screen.x + screen.width.saturating_sub(NAV_W),
            screen.y,
            NAV_W.min(screen.width),
            height,
        )),
        Navigator::Left => Some(Rect::new(
            screen.x,
            screen.y,
            NAV_W.min(screen.width),
            height,
        )),
    }
}

/// The second line of a pane in the navigator: what it does now.
fn nav_status(tab: &Tab, look: &Look) -> Vec<Seg> {
    let state = nav_state(tab, look);
    if !tab.rules_error {
        return state;
    }
    let mut out = vec![
        seg("rules error", fg(RED).add_modifier(Modifier::BOLD)),
        seg(" · ", fg(DIM)),
    ];
    out.extend(state);
    out
}

/// What the pane does now, for the second navigator row.
fn nav_state(tab: &Tab, look: &Look) -> Vec<Seg> {
    let cli = tab.agent.as_str();
    match tab.state {
        RowState::Working => vec![
            seg(format!("{cli} · "), fg(DIM)),
            seg("working ", fg(GREEN)),
            seg(look.elapsed(tab.working.unwrap_or_default()), fg(GREEN)),
        ],
        RowState::NeedsYou => vec![
            look.needs_seg("needs you", tab.fresh_request),
            seg(
                format!(" · {}", tab.asking.as_deref().unwrap_or(cli)),
                fg(DIM),
            ),
        ],
        RowState::Limit { resets_at, auto } => {
            let when = limit_when(resets_at, auto, look.now);
            vec![
                seg("limit", fg(RED).add_modifier(Modifier::BOLD)),
                seg(
                    if when.is_empty() {
                        format!(" · {cli}")
                    } else {
                        format!(" · {when}")
                    },
                    fg(DIM),
                ),
            ]
        }
        RowState::Ready { reset_at } => vec![
            seg("ready", fg(GREEN)),
            seg(
                match reset_at {
                    Some(at) => format!(" · reset {}", reset_clock(at, look.now)),
                    None => " · limit reset".to_string(),
                },
                fg(DIM),
            ),
        ],
        RowState::Done => {
            let when = match ago(tab.ended, look.now).as_str() {
                "-" => "done".to_string(),
                "now" => "done now".to_string(),
                then => format!("done {then} ago"),
            };
            let mut out = vec![seg(when, fg(BLUE))];
            if let Some(flow) = &tab.flow {
                out.push(seg(format!(" · {flow}"), fg(DIM)));
            }
            out
        }
        RowState::NoProof => vec![
            seg("no proof", fg(RED)),
            seg(
                format!(" · {}", tab.flow.as_deref().unwrap_or(cli)),
                fg(DIM),
            ),
        ],
        RowState::Idle | RowState::NotOpen => vec![
            seg("idle", fg(DIM)),
            seg(format!(" · {cli} · {}", tab.account), fg(DIM)),
        ],
    }
}

/// Draws the open-pane list as a column: two rows a pane, then the counts and the way back to the list.
pub fn navigator(
    buf: &mut Buffer,
    area: Rect,
    tabs: &[Tab],
    current: usize,
    hidden: usize,
    look: &Look,
) {
    let (w, h) = (area.width, area.height);
    if w < 10 || h < 6 {
        return;
    }
    let mut c = Canvas::new(buf, area);
    c.fill(0, 0, w, h, TOP);
    c.bg = Some(TOP);
    let x = c.put(1, 0, " ceiba ", logo());
    c.put(x + 1, 0, VERSION, fg(DIM));
    c.hline(0, 1, w, DIM);
    let rows = counts(tabs, look);
    let footer = rows.len() as u16 + u16::from(hidden > 0) + 2;
    let room = h.saturating_sub(2 + footer) as usize;
    let fits = (room + 1) / 3;
    let first = (current + 1).saturating_sub(fits.max(1));
    let shown = tabs.iter().enumerate().skip(first).take(fits);
    for (offset, (index, tab)) in shown.enumerate() {
        let y = 2 + offset as u16 * 3;
        let on = index == current;
        let bg = if on { SELECTED } else { TOP };
        c.fill(0, y, w, 2, bg);
        c.bg = Some(bg);
        let color = state_color(tab.state);
        if tab.state.live() {
            c.put(0, y, "▌", fg(color));
            c.put(0, y + 1, "▌", fg(color));
        }
        let mut cx = c.put(1, y, if on { "▸" } else { " " }, fg(BLUE));
        cx = c.put(
            cx,
            y,
            &format!("{} ", index + 1),
            fg(if on { BLUE } else { DIM }),
        );
        cx = c.put(cx, y, tab.glyph(look), fg(color));
        let room = (w as usize).saturating_sub(cx as usize + 2);
        let title = fit(&tab.title, room).trim_end().to_string();
        let style = if on || tab.state.live() {
            strong()
        } else {
            plain()
        };
        c.put(cx + 1, y, &title, style);
        clip_segs(&mut c, 5, y + 1, &nav_status(tab, look), w);
        c.bg = Some(TOP);
    }
    let rule = h - footer;
    let left = tabs.len().saturating_sub(first + fits);
    if left > 0 && rule > 2 {
        c.put(1, rule - 1, &format!("+{left} more"), fg(DIM));
    }
    c.hline(0, rule, w, DIM);
    let mut y = rule + 1;
    if hidden > 0 {
        c.put(1, y, &format!("one pane · {hidden} hidden"), fg(ORANGE));
        y += 1;
    }
    for row in &rows {
        c.segs(1, y, row);
        y += 1;
    }
    c.segs(1, h - 1, &chips(&[("ctrl-x", "list")], 0));
}

/// What the frame of one pane shows: the head line and the two lines under it.
#[derive(Clone, Debug, PartialEq)]
pub struct PaneFrame {
    pub title: String,
    pub state: RowState,
    pub agent: Agent,
    pub account: String,
    pub permission: String,
    pub flow: Option<String>,
    pub stages: Vec<(String, bool)>,
    pub refusals: u32,
    pub tokens: u64,
    pub context: Option<f64>,
    /// The model and effort of the CLI's latest turn; `None` until it has answered once.
    pub model: Option<ModelInUse>,
    pub usage: Usage,
    pub rules_error: Option<String>,
    /// True when the pane has run a while and none of its hooks has reported.
    pub hooks_silent: bool,
    /// What the screen says about the rules of the pane.
    pub rules: RulesMark,
    /// True when Ceiba types the continue prompt into the pane once its usage limit resets.
    pub go_on: bool,
    /// This pane's place among the open panes, counted from 1, and how many are open.
    pub place: (usize, usize),
    /// How long the pane has worked on this turn.
    pub working: Option<std::time::Duration>,
    /// The `needs you` mark blinks: a request the user has not looked at yet.
    pub fresh_request: bool,
}

/// The flow name and its stages: done ones green, the current one yellow, the rest dim.
fn flow_strip(frame: &PaneFrame) -> Vec<Seg> {
    let Some(flow) = &frame.flow else {
        return vec![seg("no playbook", fg(DIM))];
    };
    let mut out = vec![
        seg("flow ", fg(DIM)),
        seg(flow.clone(), fg(PURPLE)),
        seg("  ", plain()),
    ];
    let current = frame.stages.iter().position(|(_, met)| !met);
    for (index, (name, met)) in frame.stages.iter().enumerate() {
        let (mark, color) = if *met {
            ("✓", GREEN)
        } else if Some(index) == current {
            ("›", YELLOW)
        } else {
            ("·", DIM)
        };
        out.push(seg(format!("{mark} {name}"), fg(color)));
        out.push(seg("  ", plain()));
    }
    out
}

/// Puts the pieces from `x` and stops before `limit`, cutting the last one with `…`.
pub fn clip_segs(c: &mut Canvas, x: u16, y: u16, segs: &[Seg], limit: u16) -> u16 {
    let mut at = x;
    for (text, style) in segs {
        let room = limit.saturating_sub(at) as usize;
        if room == 0 {
            break;
        }
        let shown = if text.width() > room {
            fit(text, room).trim_end().to_string()
        } else {
            text.clone()
        };
        at = c.put(at, y, &shown, *style);
    }
    at
}

/// The background of the title chip of a pane in `state`.
fn chip_color(state: RowState) -> Color {
    match state {
        RowState::Idle | RowState::NotOpen => CHIP_IDLE,
        state => state_color(state),
    }
}

impl PaneFrame {
    /// Draws the frame of a pane in `area` in the pane style of `look`: the head line, the rule under it and the two status lines; the CLI fills the rest.
    pub fn draw(&self, buf: &mut Buffer, area: Rect, focused: bool, look: &Look) {
        if area.height < 5 || area.width < 12 {
            return;
        }
        match look.settings.pane {
            PaneStyle::R3 => {
                let color = state_color(self.state);
                let mut c = Canvas::new(buf, area);
                let rail = if self.state.live() { "▌" } else { "│" };
                for y in 0..area.height {
                    c.put(0, y, rail, fg(color));
                }
                let inner = Rect::new(area.x + 2, area.y, area.width - 2, area.height);
                self.draw_inner(buf, inner, focused, look);
            }
            PaneStyle::N2 | PaneStyle::N1 => self.draw_inner(buf, area, focused, look),
        }
        if look.settings.pane == PaneStyle::N1 {
            let tint = match self.state {
                RowState::Working => Some(TINT_GREEN),
                RowState::NeedsYou => Some(TINT_YELLOW),
                _ => None,
            };
            if let Some(tint) = tint {
                let body = Rect::new(area.x, area.y + 2, area.width, area.height - 2)
                    .intersection(buf.area);
                for y in body.top()..body.bottom() {
                    for x in body.left()..body.right() {
                        let cell = &mut buf[(x, y)];
                        if cell.bg == Color::Reset {
                            cell.set_bg(tint);
                        }
                    }
                }
            }
        }
    }

    /// The right end of the head line: the state while the pane works, waits or stopped on a limit.
    fn head_state(&self, focused: bool, look: &Look) -> Option<Vec<Seg>> {
        let bold = |color: Color| fg(color).add_modifier(Modifier::BOLD);
        match self.state {
            RowState::Working => Some(vec![
                seg("working ", bold(GREEN)),
                seg(look.elapsed(self.working.unwrap_or_default()), bold(GREEN)),
            ]),
            RowState::NeedsYou if focused => Some(vec![seg("! needs you", bold(YELLOW))]),
            RowState::NeedsYou => Some(vec![look.needs_seg("! needs you", self.fresh_request)]),
            RowState::Limit { resets_at, auto } => {
                let when = limit_when(resets_at, auto, look.now);
                let text = if when.is_empty() {
                    "limit".to_string()
                } else {
                    format!("limit · {when}")
                };
                Some(vec![seg(text, bold(RED))])
            }
            RowState::Ready { reset_at } => Some(vec![
                seg("ready", bold(GREEN)),
                seg(
                    match reset_at {
                        Some(at) => format!(" · reset {}", reset_clock(at, look.now)),
                        None => " · limit reset".to_string(),
                    },
                    fg(DIM),
                ),
            ]),
            _ => None,
        }
    }

    /// The rule under the head line; the N2 style runs a bright segment along it while the pane works.
    fn rule(&self, c: &mut Canvas, w: u16, focused: bool, look: &Look) {
        let total = self.place.1;
        let n2 = look.settings.pane == PaneStyle::N2;
        if n2 && self.state == RowState::Working {
            if !look.settings.motion {
                c.hline(0, 1, w, GREEN);
                return;
            }
            c.hline(0, 1, w, DIM);
            let at = (look.tick as i64 * 2) % (w as i64 + SCAN_CELLS) - SCAN_CELLS;
            let (from, to) = (at.max(0), (at + SCAN_CELLS).min(w as i64));
            if to > from {
                c.put(from as u16, 1, &"─".repeat((to - from) as usize), fg(GREEN));
            }
            return;
        }
        let n2_color = match self.state {
            RowState::NeedsYou => Some(YELLOW),
            RowState::Limit { .. } => Some(RED),
            _ => None,
        };
        match (focused, total > 1, n2.then_some(n2_color).flatten()) {
            (true, true, _) => {
                c.put(
                    0,
                    1,
                    &"━".repeat(w as usize),
                    fg(BLUE).add_modifier(Modifier::BOLD),
                );
            }
            (true, false, _) => c.hline(0, 1, w, BLUE),
            (false, _, Some(color)) => c.hline(0, 1, w, color),
            (false, _, None) => c.hline(0, 1, w, DIM),
        }
    }

    fn draw_inner(&self, buf: &mut Buffer, area: Rect, focused: bool, look: &Look) {
        let now = look.now;
        let w = area.width;
        let h = area.height;
        if h < 5 || w < 10 {
            return;
        }
        let narrow = w < 80;
        let mut c = Canvas::new(buf, area);
        let symbol = match self.state {
            RowState::Working => look.spinner(),
            state => state.label().0,
        };
        let cli = self.agent.as_str();
        let model = self
            .model
            .as_ref()
            .map(|model| match (&model.effort, narrow) {
                (Some(effort), false) => format!(" {} {effort}", model.short_name()),
                _ => format!(" {}", model.short_name()),
            });
        let model = model.unwrap_or_default();
        let tail_text = if narrow {
            format!("{cli}{model} · {}", self.account)
        } else {
            format!("{cli}{model} · {} · {}", self.account, self.permission)
        };
        let tail_text = fit(
            &tail_text,
            (w as usize).saturating_sub(12).min(tail_text.width()),
        )
        .trim_end()
        .to_string();
        let state_tail = self.head_state(focused, look);
        let error_mark = "rules error  ";
        let mark_w = if self.rules_error.is_some() {
            error_mark.width()
        } else {
            0
        };
        let tail_w = state_tail
            .as_ref()
            .map_or(tail_text.width(), |segs| width_of(segs))
            + mark_w;
        let color = state_color(self.state);
        let (number, total) = self.place;
        let mut x = 0;
        if focused && total > 1 {
            x = c.put(x, 0, "▸", fg(BLUE).add_modifier(Modifier::BOLD));
        }
        x = c.put(x + 1, 0, symbol, fg(color));
        if total > 1 {
            let count_style = if focused {
                fg(BLUE).add_modifier(Modifier::BOLD)
            } else {
                fg(DIM)
            };
            x = c.put(x + 1, 0, &format!("{number}/{total}"), count_style);
        }
        let room = (w as usize).saturating_sub(tail_w + x as usize + 6);
        let title = fit(&self.title, room).trim_end().to_string();
        if total > 1 {
            let chip = chip_color(self.state);
            let text = if chip == CHIP_IDLE { BRIGHT } else { DARK };
            let style = Style::default()
                .fg(text)
                .bg(chip)
                .add_modifier(Modifier::BOLD);
            c.put(x + 1, 0, &format!(" {title} "), style);
        } else {
            c.put(x + 1, 0, &title, strong());
        }
        let start = match &state_tail {
            Some(segs) => c.right(w - 1, 0, segs),
            None => {
                let start = c.right(w - 1, 0, &[seg(tail_text.clone(), fg(DIM))]);
                if let Some(shown) = tail_text.strip_prefix(cli) {
                    let after = c.put(start, 0, cli, fg(agent_color(self.agent)));
                    let name = model.trim_start();
                    if !name.is_empty() && shown.starts_with(&model) {
                        c.put(after + 1, 0, name, fg(Color::Reset));
                    }
                }
                start
            }
        };
        if mark_w > 0 && start >= mark_w as u16 {
            c.put(
                start - mark_w as u16,
                0,
                error_mark,
                fg(RED).add_modifier(Modifier::BOLD),
            );
        }
        self.rule(&mut c, w, focused, look);
        let sy = h - 2;
        let load = format!(
            "ctx {} · {} tok",
            self.context
                .map_or("-".to_string(), |percent| format!("{percent:.0}%")),
            if self.tokens == 0 {
                "-".to_string()
            } else {
                tokens(self.tokens)
            }
        );
        let limit = w.saturating_sub(if narrow { 10 } else { 40 });
        let end = clip_segs(&mut c, 1, sy, &flow_strip(self), limit);
        let guard = if self.refusals > 0 {
            let text = if narrow {
                format!("guard {}", self.refusals)
            } else {
                format!("guard denied {}", self.refusals)
            };
            seg(text, fg(RED))
        } else {
            seg("guard 0", fg(DIM))
        };
        let mut warn = vec![seg("  ", plain()), guard];
        if let Some(error) = &self.rules_error {
            warn.push(seg(format!("  rules error: {error}"), fg(RED)));
        }
        if self.hooks_silent {
            let hint = match self.agent {
                Agent::Codex => "  rules not running · in Codex open /hooks and press t",
                Agent::Claude => "  rules not running: no hook has run",
            };
            warn.push(seg(hint, fg(YELLOW)));
        }
        match self.rules {
            RulesMark::Now => {}
            RulesMark::Pending => warn.push(seg(
                "  rules pending · they change at the next prompt",
                fg(DIM),
            )),
            RulesMark::Reopen => warn.push(seg(
                "  rules changed · f in the list opens it again",
                fg(YELLOW),
            )),
        }
        if self.go_on {
            warn.push(seg("  goes on when the limit resets", fg(DIM)));
        }
        let load_x = w.saturating_sub(load.width() as u16 + 1);
        clip_segs(
            &mut c,
            end,
            sy,
            &warn,
            if narrow {
                w - 1
            } else {
                load_x.saturating_sub(1)
            },
        );
        let mut line = vec![
            seg(self.agent.as_str(), fg(agent_color(self.agent))),
            seg(format!(" · {}  ", self.account), fg(DIM)),
        ];
        match &self.usage.missing {
            Some(reason) => line.push(seg(
                reason.clone(),
                fg(self.usage.missing_color.unwrap_or(DIM)),
            )),
            None => {
                let windows: &[(&str, Option<f64>)] = if narrow {
                    &[("5h ", self.usage.five_hour)]
                } else {
                    &[("5h ", self.usage.five_hour), ("  wk ", self.usage.week)]
                };
                for (label, percent) in windows {
                    line.push(seg(*label, fg(DIM)));
                    match percent {
                        Some(percent) => {
                            let (cells, color) = bar(10, *percent);
                            line.extend(cells);
                            line.push(seg(format!(" {percent:.0}%"), fg(color)));
                        }
                        None => line.push(seg("not measured", fg(DIM))),
                    }
                }
                if self.usage.blocked {
                    line.push(seg("  blocked", fg(RED).add_modifier(Modifier::BOLD)));
                }
            }
        }
        let right = if narrow {
            load.clone()
        } else {
            let reset = reset_in(
                self.usage.five_hour_reset_at,
                &self.usage.five_hour_resets,
                now,
            );
            if reset.is_empty() || self.usage.missing.is_some() {
                String::new()
            } else {
                format!("resets {reset}")
            }
        };
        let right_x = w.saturating_sub(right.width() as u16 + 1);
        clip_segs(&mut c, 1, sy + 1, &line, right_x.saturating_sub(1));
        if !narrow {
            let ctx_color = self.context.map_or(DIM, bar_color);
            let ctx = self
                .context
                .map_or("-".to_string(), |percent| format!("{percent:.0}%"));
            let rest = load
                .split_once(" · ")
                .map_or(String::new(), |(_, rest)| format!(" · {rest}"));
            c.right(
                w - 1,
                sy,
                &[
                    seg("ctx ", fg(DIM)),
                    seg(ctx, fg(ctx_color)),
                    seg(rest, fg(DIM)),
                ],
            );
        }
        if !right.is_empty() {
            c.right(w - 1, sy + 1, &[seg(right, fg(DIM))]);
        }
    }
}

/// Where the panes go on the session screen: below the tab line with a blank line on each side, or beside the navigator; above the `footer` rows of the usage block and the keys.
pub fn panes_area(screen: Rect, nav: Navigator, footer: u16) -> Rect {
    let side = (NAV_W + 1).min(screen.width);
    match nav {
        Navigator::Top => Rect::new(
            screen.x,
            screen.y + 2,
            screen.width,
            screen.height.saturating_sub(4 + footer),
        ),
        Navigator::Right => Rect::new(
            screen.x,
            screen.y,
            screen.width - side,
            screen.height.saturating_sub(1 + footer),
        ),
        Navigator::Left => Rect::new(
            screen.x + side,
            screen.y,
            screen.width - side,
            screen.height.saturating_sub(1 + footer),
        ),
    }
}

/// Where the usage block goes on the session screen: the `footer` rows right above the keys, as wide as the panes.
pub fn session_usage_area(screen: Rect, nav: Navigator, footer: u16) -> Rect {
    let panes = panes_area(screen, nav, footer);
    Rect::new(
        panes.x,
        screen.bottom().saturating_sub(1 + footer),
        panes.width,
        footer,
    )
}

/// The part of a pane's area the CLI draws in: below the head line and the rule, above the two status lines, right of the R3 rail.
pub fn pane_body(area: Rect, style: PaneStyle) -> Rect {
    let rail = if style == PaneStyle::R3 {
        2.min(area.width)
    } else {
        0
    };
    Rect::new(
        area.x + rail,
        area.y + 2,
        area.width - rail,
        area.height.saturating_sub(4),
    )
}

/// How many grid rows `count` panes take: up to three side by side, then two rows up to six, then near-square.
fn grid_rows(count: usize) -> usize {
    match count {
        0..=3 => 1,
        4..=6 => 2,
        _ => ((count as f64).sqrt().floor() as usize).max(1),
    }
}

/// The areas of `count` panes in a grid inside `area`: one column of rule between neighbors and one blank line between rows.
pub fn grid(area: Rect, count: usize) -> Vec<Rect> {
    if count == 0 {
        return Vec::new();
    }
    let rows = grid_rows(count);
    let base = count / rows;
    let extra = count % rows;
    let gaps = rows as u16 - 1;
    let band = area.height.saturating_sub(gaps) / rows as u16;
    let band_extra = area.height.saturating_sub(gaps) % rows as u16;
    let mut out = Vec::with_capacity(count);
    let mut y = area.y;
    for row in 0..rows {
        let height = band + u16::from((row as u16) < band_extra);
        let cols = base + usize::from(row < extra);
        let rules = cols as u16 - 1;
        let width = area.width.saturating_sub(rules) / cols as u16;
        let width_extra = area.width.saturating_sub(rules) % cols as u16;
        let mut x = area.x;
        for col in 0..cols {
            let cell = width + u16::from((col as u16) < width_extra);
            out.push(Rect::new(x, y, cell, height));
            x += cell + 1;
        }
        y += height + 1;
    }
    out
}

/// The cells of the vertical rules between the panes of one grid row.
pub fn grid_rules(rects: &[Rect]) -> Vec<Rect> {
    rects
        .windows(2)
        .filter(|pair| pair[0].y == pair[1].y)
        .map(|pair| Rect::new(pair[0].right(), pair[0].y, 1, pair[0].height))
        .collect()
}

/// The end of `text` in at most `width` characters, with `…` in front when it was cut.
fn tail(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_string();
    }
    let room = width.saturating_sub(1);
    let mut kept = Vec::new();
    let mut used = 0;
    for c in text.chars().rev() {
        let w = c.width().unwrap_or(0);
        if used + w > room {
            break;
        }
        kept.push(c);
        used += w;
    }
    format!("…{}", kept.into_iter().rev().collect::<String>())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::model::{Listing, Row};
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    #[test]
    fn a_long_folder_is_cut_from_the_front() {
        assert_eq!(tail("~/src/shop", 20), "~/src/shop");
        assert_eq!(tail("/a/very/long/folder/shop", 10), "…lder/shop");
        assert_eq!(fit("한글제목", 6), "한글… ");
        assert_eq!(fit("한글", 6), "한글  ");
        assert_eq!(fit("한글", 6).width(), 6);
        assert_eq!(tail("~/작업/폴더", 7), "…/폴더");
    }

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-11-21T12:00:00Z")
            .expect("time")
            .with_timezone(&Utc)
    }

    /// The N2 style with motion off: the frame keeps today's columns.
    fn n2() -> Look {
        Look {
            settings: Settings {
                pane: PaneStyle::N2,
                motion: false,
                ..Settings::default()
            },
            tick: 0,
            now: now(),
        }
    }

    fn row(id: &str, state: RowState) -> Row {
        Row {
            id: id.to_string(),
            agent: Agent::Claude,
            title: format!("Stripe webhook retries {id}"),
            stage: "feature › verify".to_string(),
            account: "work".to_string(),
            state,
            tokens: Some(212_000),
            last: Some(now() - chrono::Duration::hours(3)),
            refusals: 1,
            chain: Chain::None,
            in_topic: false,
            open: false,
            archived: false,
            cwd: "/w/shop".to_string(),
            in_progress: false,
            rules_error: false,
            rules: RulesMark::Now,
            asks_nothing: false,
            pane: None,
            topic: None,
            pane_id: None,
            goal: None,
        }
    }

    fn text(buffer: &Buffer) -> String {
        let mut out = String::new();
        for y in 0..buffer.area.height {
            for x in 0..buffer.area.width {
                out.push_str(buffer[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    fn draw(width: u16, view: &ListView) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, 20)).expect("terminal");
        terminal
            .draw(|frame| frame.render_widget(view, frame.area()))
            .expect("draw");
        text(terminal.backend().buffer())
    }

    fn usage() -> Usage {
        Usage {
            agent: Some(Agent::Claude),
            account: "work".to_string(),
            plan: "Team".to_string(),
            five_hour: Some(62.0),
            week: Some(31.0),
            five_hour_reset_at: Some(now().timestamp() + 2 * 3600 + 600),
            week_resets: "Mon 09:00".to_string(),
            ..Usage::default()
        }
    }

    #[test]
    fn the_list_screen_shows_rows_dividers_usage_and_keys() {
        let listing = Listing {
            lines: vec![
                Line::Divider("recent"),
                Line::Session(row("a", RowState::NotOpen)),
            ],
            active: 6,
            total: 62,
            open: 0,
        };
        let usage = [usage()];
        let view = ListView {
            listing: &listing,
            selected: 1,
            marked: &[],
            folder: "~/src/shop",
            note: "",
            usage: &usage,
            multi: false,
            notice: Some("Archived 1 session"),
            tabs: &[],
            look: Look::still(now()),
            workspaces: None,
        };
        let wide = draw(130, &view);
        let head = format!(" ceiba  {VERSION} ~/src/shop    6 active of 62 ");
        for part in [
            head.as_str(),
            "0 open    ? keys ",
            "   # CLI     TITLE",
            " recent ─",
            " ▸   claude  Stripe webhook retries a ",
            "feature › verify",
            "work            ·      ",
            "212k",
            "3h   g1",
            "── usage ─",
            "5h ━━━━━━━━━━ 62%  resets in 2h 10m",
            "wk ━━━━━━━━━━ 31%  resets Mon 09:00",
            " Archived 1 session ",
            " enter  open   ",
            " ?  keys",
        ] {
            assert!(wide.contains(part), "missing `{part}` in\n{wide}");
        }
        let lines: Vec<&str> = wide.lines().collect();
        assert!(lines[1].contains("Archived 1 session"), "{}", lines[1]);
        let quiet = ListView {
            notice: None,
            ..view
        };
        for (width, tokens, account, stage) in [
            (110, true, true, true),
            (105, false, true, true),
            (90, false, false, true),
            (75, false, false, false),
        ] {
            let shown = draw(width, &quiet);
            assert_eq!(
                (
                    shown.contains("TOKENS"),
                    shown.contains("ACCOUNT"),
                    shown.contains("STAGE")
                ),
                (tokens, account, stage),
                "{width}\n{shown}"
            );
            assert!(shown.contains("STATE") && shown.contains("LAST"), "{shown}");
        }
        let narrow = draw(60, &quiet);
        assert!(narrow.contains("Stripe webhook"), "{narrow}");
        assert!(
            !narrow.contains("212k") && !narrow.contains("feature ›"),
            "{narrow}"
        );
        assert!(
            narrow.contains("5h ━") && !narrow.contains("wk ━"),
            "{narrow}"
        );
    }

    #[test]
    fn a_row_in_progress_has_a_purple_diamond_and_a_rules_error_shows_in_the_stage() {
        let mut marked = row("a", RowState::Working);
        marked.in_progress = true;
        marked.rules_error = true;
        let listing = Listing {
            lines: vec![
                Line::Session(marked),
                Line::Session(row("b", RowState::Idle)),
            ],
            active: 2,
            total: 2,
            open: 1,
        };
        let view = ListView {
            listing: &listing,
            selected: 1,
            marked: &[],
            folder: "~/src/shop",
            note: "",
            usage: &[],
            multi: false,
            notice: None,
            tabs: &[],
            look: Look::still(now()),
            workspaces: None,
        };
        let shown = draw(130, &view);
        let a = shown
            .lines()
            .find(|line| line.contains("retries a"))
            .expect("row a");
        let b = shown
            .lines()
            .find(|line| line.contains("retries b"))
            .expect("row b");
        assert!(
            a.starts_with("     claude  ◆ Stripe webhook retries a")
                && a.contains("rules error")
                && !a.contains("feature ›"),
            "the first cell stays for the R3 rail: {a}"
        );
        assert!(b.starts_with(" ▸") && b.contains("feature › verify"), "{b}");
        let mut buf = Buffer::empty(Rect::new(0, 0, 130, 20));
        view.render(buf.area, &mut buf);
        let diamond = styles_of(&buf, "◆ Stripe");
        assert_eq!(
            diamond[0].fg,
            Some(PURPLE),
            "in progress is not the yellow of needs you"
        );
    }

    /// The scene of the design at 10:45: pane 1 on a limit, pane 2 working, pane 3 waiting for the user; two closed sessions.
    fn scene() -> (Listing, Vec<Tab>, Vec<Usage>) {
        let open = |index: usize, id: &str, agent: Agent, title: &str, account: &str| {
            let mut row = row(id, RowState::Idle);
            row.pane = Some(index);
            row.open = true;
            row.agent = agent;
            row.title = title.to_string();
            row.account = account.to_string();
            row
        };
        let limit = RowState::Limit {
            resets_at: Some(now().timestamp() + 2 * 3600 + 25 * 60),
            auto: false,
        };
        let mut fix = open(
            0,
            "fix",
            Agent::Claude,
            "Fix the failing login test",
            "work",
        );
        fix.state = limit;
        fix.stage = "bug-fix › verify".to_string();
        let mut deploy = open(1, "dep", Agent::Codex, "Deploy review", "work");
        deploy.state = RowState::Working;
        let mut refund = open(2, "ref", Agent::Claude, "Refund flow", "personal");
        refund.state = RowState::NeedsYou;
        refund.stage = "open-pr › pr".to_string();
        refund.topic = Some("payments".to_string());
        let mut stripe = row("str", RowState::Done);
        stripe.title = "Stripe webhook retries".to_string();
        stripe.stage = "feature › done".to_string();
        stripe.in_topic = true;
        let mut headers = row("add", RowState::NotOpen);
        headers.agent = Agent::Codex;
        headers.title = "Add rate limit headers".to_string();
        headers.stage = "-".to_string();
        headers.in_progress = true;
        let listing = Listing {
            lines: vec![
                Line::OpenPanes(3),
                Line::Session(fix),
                Line::Session(deploy),
                Line::Session(refund),
                Line::Topic {
                    id: "t1".to_string(),
                    name: "payments".to_string(),
                    sessions: 2,
                    open: 1,
                    sync: true,
                    collapsed: false,
                },
                Line::Session(stripe),
                Line::Divider("recent"),
                Line::Session(headers),
            ],
            active: 9,
            total: 61,
            open: 3,
        };
        let tab = |title: &str, state: RowState, agent: Agent, account: &str| Tab {
            agent,
            account: account.to_string(),
            ..Tab::new(title, state)
        };
        let tabs = vec![
            Tab {
                limit_kind: Some("five_hour".to_string()),
                ..tab("Fix the failing login test", limit, Agent::Claude, "work")
            },
            Tab {
                working: Some(std::time::Duration::from_secs(72)),
                doing: Some("Bash cargo test --all".to_string()),
                ..tab("Deploy review", RowState::Working, Agent::Codex, "work")
            },
            Tab {
                fresh_request: true,
                asking: Some("git push".to_string()),
                doing: Some("Bash git push origin refund-retry".to_string()),
                ..tab("Refund flow", RowState::NeedsYou, Agent::Claude, "personal")
            },
        ];
        let usage = vec![
            Usage {
                five_hour: Some(100.0),
                blocked: true,
                ..usage()
            },
            Usage {
                agent: Some(Agent::Codex),
                five_hour: Some(18.0),
                ..usage()
            },
        ];
        (listing, tabs, usage)
    }

    fn moving(pane: PaneStyle, tick: u64) -> Look {
        Look {
            settings: Settings {
                pane,
                ..Settings::default()
            },
            tick,
            now: now(),
        }
    }

    fn list_view<'a>(
        listing: &'a Listing,
        tabs: &'a [Tab],
        usage: &'a [Usage],
        selected: usize,
        look: Look,
    ) -> ListView<'a> {
        ListView {
            listing,
            selected,
            marked: &[],
            folder: "~/src/shop",
            note: "",
            usage,
            multi: false,
            notice: None,
            tabs,
            look,
            workspaces: None,
        }
    }

    fn render(width: u16, height: u16, view: &ListView) -> Buffer {
        let mut buf = Buffer::empty(Rect::new(0, 0, width, height));
        view.render(buf.area, &mut buf);
        buf
    }

    #[test]
    fn open_panes_stand_on_top_in_two_rows_with_a_blank_row_between() {
        let (listing, tabs, usage) = scene();
        let view = list_view(&listing, &tabs, &usage, 2, moving(PaneStyle::R3, 0));
        let buf = render(112, 36, &view);
        let shown = text(&buf);
        let lines: Vec<&str> = shown.lines().collect();
        let resets = reset_clock(now().timestamp() + 2 * 3600 + 25 * 60, now());
        assert!(lines[0].contains("    9 active of 61 "), "{}", lines[0]);
        assert!(
            lines[0].ends_with("⠋ 1 running · ! 1 needs you · ■ 1 limit    ? keys "),
            "the navigator's counts: {}",
            lines[0]
        );
        assert!(lines[2].starts_with("   # CLI     TITLE"), "{}", lines[2]);
        assert!(
            lines[3].starts_with(" open 3 panes ───") && lines[3].ends_with(" ctrl-x  panes "),
            "{}",
            lines[3]
        );
        assert!(
            lines[4].starts_with("│  1 claude  Fix the failing login"),
            "{}",
            lines[4]
        );
        assert!(
            lines[4].contains(&format!("■ limit · resets {resets}")),
            "{}",
            lines[4]
        );
        assert!(
            lines[5].starts_with(&format!(
                "│{}You've hit your 5-hour limit · work at 100% · resets in 2h 25m",
                " ".repeat(14)
            )),
            "{}",
            lines[5]
        );
        assert_eq!(lines[6].trim(), "", "a blank row between panes");
        assert!(
            lines[7].starts_with("▌▸ 2 codex   Deploy review"),
            "{}",
            lines[7]
        );
        assert!(lines[7].contains("⠋ working 1m 12s"), "{}", lines[7]);
        assert!(
            lines[8].starts_with(&format!("▌{}Bash cargo test --all", " ".repeat(14))),
            "{}",
            lines[8]
        );
        assert_eq!(lines[9].trim(), "");
        assert!(
            lines[10].starts_with("▌  3 claude  Refund flow"),
            "{}",
            lines[10]
        );
        assert!(lines[10].contains("! needs you"), "{}", lines[10]);
        assert!(
            lines[11].contains("asks Bash git push origin refund-retry · in payments"),
            "{}",
            lines[11]
        );
        assert_eq!(lines[12].trim(), "");
        assert!(
            lines[13].starts_with(" ▾ payments  2 sessions · 1 open ↑ · context sync on"),
            "{}",
            lines[13]
        );
        assert!(
            lines[14].starts_with("     claude  Stripe webhook retries")
                && lines[14].contains("feature › done")
                && lines[14].contains("✓ done"),
            "a closed session shows its saved stage and result: {}",
            lines[14]
        );
        assert!(lines[15].starts_with(" recent ─"), "{}", lines[15]);
        assert!(
            lines[16].starts_with("     codex   ◆ Add rate limit head")
                && lines[16].contains(" · "),
            "{}",
            lines[16]
        );
        let rail = |y: u16| (buf[(0, y)].symbol().to_string(), buf[(0, y)].fg);
        assert_eq!(rail(4), ("│".to_string(), RED));
        assert_eq!(rail(5), ("│".to_string(), RED));
        assert_eq!(rail(7), ("▌".to_string(), GREEN));
        assert_eq!(rail(8), ("▌".to_string(), GREEN));
        assert_eq!(rail(10), ("▌".to_string(), YELLOW));
        assert_eq!(rail(6).0, " ", "the gap has no rail");
        let account = columns(112, false).account;
        assert_eq!(buf[(account, 4)].fg, RED, "the blocked account is red");
        assert_eq!(
            buf[(account, 7)].fg,
            Color::Reset,
            "codex work is not blocked"
        );
        assert_eq!(
            (buf[(40, 7)].bg, buf[(40, 8)].bg, buf[(40, 9)].bg),
            (SELECTED, SELECTED, Color::Reset),
            "the cursor covers both rows of the pane and not the gap"
        );
        assert_eq!(styles_of(&buf, "payments  2")[0].fg, Some(PURPLE));
    }

    #[test]
    fn the_state_column_and_the_second_row_use_the_pane_words() {
        let (listing, mut tabs, usage) = scene();
        let reset = now().timestamp() - 60;
        tabs[0].state = RowState::Ready {
            reset_at: Some(reset),
        };
        tabs[1].state = RowState::Done;
        tabs[1].ended = Some(now() - chrono::Duration::minutes(3));
        tabs[1].proof = Some((
            "verify".to_string(),
            Proof {
                seq: 4,
                kind: ceiba_rules::flow::Kind::Command,
                summary: "cargo test --all".to_string(),
                at: "2026-11-21T10:57:00Z".to_string(),
                outcome: ceiba_rules::event::Outcome::Passed,
                after_edit: Some(true),
                edit: None,
            },
        ));
        tabs[2].state = RowState::Idle;
        tabs[2].rules_error = true;
        let shown = text(&render(
            112,
            36,
            &list_view(&listing, &tabs, &usage, 6, moving(PaneStyle::R3, 0)),
        ));
        let lines: Vec<&str> = shown.lines().collect();
        let clock = reset_clock(reset, now());
        assert!(
            lines[4].contains(&format!("○ ready · reset {clock}")),
            "{}",
            lines[4]
        );
        assert!(
            lines[5].contains(&format!("limit reset {clock} · type a prompt to go on")),
            "{}",
            lines[5]
        );
        assert!(lines[7].contains("✓ done 3m ago"), "{}", lines[7]);
        assert!(
            lines[8].contains("✓ verify cargo test --all ")
                && lines[8].contains("passed, after the last edit"),
            "{}",
            lines[8]
        );
        assert!(lines[10].contains("○ idle"), "{}", lines[10]);
        assert!(
            lines[11].contains("rules error · waits for a prompt · in payments"),
            "{}",
            lines[11]
        );
        assert!(
            lines[0].ends_with("3 open    ? keys "),
            "nothing needs the user: {}",
            lines[0]
        );
    }

    #[test]
    fn a_request_seen_only_on_the_screen_does_not_name_an_older_call() {
        let (listing, mut tabs, usage) = scene();
        tabs[2].asking = None;
        tabs[2].doing = Some("Bash cargo build".to_string());
        let shown = text(&render(
            112,
            36,
            &list_view(&listing, &tabs, &usage, 6, moving(PaneStyle::R3, 0)),
        ));
        let lines: Vec<&str> = shown.lines().collect();
        assert!(
            !lines[11].contains("cargo build") && lines[11].contains("waits for your answer"),
            "{}",
            lines[11]
        );
    }

    #[test]
    fn a_new_request_blinks_in_the_row_and_the_count_and_a_seen_one_stays_reverse() {
        let (listing, mut tabs, usage) = scene();
        let at = |tabs: &[Tab], look: Look, text: &str| {
            let buf = render(112, 36, &list_view(&listing, tabs, &usage, 6, look));
            styles_of(&buf, text)[0]
        };
        let reverse = (Some(INK), Some(YELLOW));
        let colors = |style: Style| (style.fg, style.bg);
        assert_eq!(
            colors(at(&tabs, moving(PaneStyle::R3, 0), "! needs you")),
            reverse
        );
        assert_eq!(
            colors(at(&tabs, moving(PaneStyle::R3, 5), "! needs you")),
            (Some(YELLOW), Some(Color::Reset)),
            "the second half of the second"
        );
        assert_eq!(
            colors(at(&tabs, moving(PaneStyle::R3, 5), "! 1 needs you")),
            (Some(YELLOW), Some(TOP))
        );
        let still = Look {
            settings: Settings {
                motion: false,
                ..Settings::default()
            },
            ..moving(PaneStyle::R3, 5)
        };
        assert_eq!(
            colors(at(&tabs, still, "! needs you")),
            reverse,
            "motion off"
        );
        tabs[2].fresh_request = false;
        for tick in [0, 5] {
            assert_eq!(
                colors(at(&tabs, moving(PaneStyle::R3, tick), "! needs you")),
                reverse,
                "seen in its pane: steady"
            );
        }
    }

    #[test]
    fn motion_off_draws_the_list_still() {
        let (listing, tabs, usage) = scene();
        let still = |tick: u64, pane: PaneStyle| Look {
            settings: Settings {
                pane,
                motion: false,
                ..Settings::default()
            },
            tick,
            now: now(),
        };
        for pane in [PaneStyle::R3, PaneStyle::N1, PaneStyle::N2] {
            let first = render(
                112,
                36,
                &list_view(&listing, &tabs, &usage, 2, still(0, pane)),
            );
            let later = render(
                112,
                36,
                &list_view(&listing, &tabs, &usage, 2, still(7, pane)),
            );
            assert_eq!(first, later, "{pane:?}");
            let shown = text(&first);
            assert!(
                shown.contains("● working 1m ") && shown.contains("● 1 running"),
                "{shown}"
            );
        }
        let n2 = render(
            112,
            36,
            &list_view(&listing, &tabs, &usage, 2, still(0, PaneStyle::N2)),
        );
        assert_eq!(
            styles_of(&n2, "───")[0].fg,
            Some(GREEN),
            "the open rule stays green"
        );
        let moving_n2 = |tick| {
            render(
                112,
                36,
                &list_view(&listing, &tabs, &usage, 2, moving(PaneStyle::N2, tick)),
            )
        };
        assert_ne!(
            moving_n2(0),
            moving_n2(7),
            "with motion the spinner and the rule move"
        );
    }

    #[test]
    fn the_pane_style_reaches_the_open_rows() {
        let (listing, tabs, usage) = scene();
        let draw_in = |pane| {
            render(
                112,
                36,
                &list_view(&listing, &tabs, &usage, 6, moving(pane, 0)),
            )
        };
        let n1 = draw_in(PaneStyle::N1);
        assert_eq!(n1[(0, 7)].symbol(), " ", "no rail in N1");
        assert_eq!((n1[(40, 7)].bg, n1[(40, 8)].bg), (TINT_GREEN, TINT_GREEN));
        assert_eq!(
            (n1[(40, 10)].bg, n1[(40, 11)].bg),
            (TINT_YELLOW, TINT_YELLOW)
        );
        assert_eq!(n1[(40, 4)].bg, Color::Reset, "a limit gets no tint");
        assert_eq!(n1[(40, 9)].bg, Color::Reset, "the gap gets no tint");
        let n2 = draw_in(PaneStyle::N2);
        assert_eq!(n2[(0, 7)].symbol(), " ", "no rail in N2");
        assert_eq!(n2[(40, 7)].bg, Color::Reset);
        let selected_n1 = render(
            112,
            36,
            &list_view(&listing, &tabs, &usage, 2, moving(PaneStyle::N1, 0)),
        );
        assert_eq!(
            selected_n1[(40, 7)].bg,
            SELECTED,
            "the cursor covers the tint"
        );
    }

    #[test]
    fn a_pane_that_keeps_going_shows_its_tries_and_a_verified_pane_says_who_verified() {
        let (listing, mut tabs, usage) = scene();
        tabs[1].keep = Some((2, 5, false));
        tabs[2].state = RowState::NoProof;
        tabs[2].keep = Some((5, 5, true));
        let draw = |tabs: &[Tab]| {
            text(&render(
                112,
                36,
                &list_view(&listing, tabs, &usage, 0, moving(PaneStyle::R3, 0)),
            ))
        };
        let shown = draw(&tabs);
        assert!(shown.contains("working 1m 12s ↻ 2/5"), "{shown}");
        assert!(shown.contains("■ stopped ↻ 5/5"), "{shown}");
        tabs[2].keep = None;
        assert!(draw(&tabs).contains("■ no proof"));
        tabs[2].state = RowState::Done;
        tabs[2].verdict = Some(("codex".to_string(), true));
        assert!(draw(&tabs).contains("✓ verified · codex"));
        tabs[2].verdict = Some(("codex".to_string(), false));
        assert!(draw(&tabs).contains("✗ not verified · codex"));
        tabs[2].state = RowState::Working;
        assert!(
            !draw(&tabs).contains("not verified"),
            "a working pane shows its work"
        );
    }

    #[test]
    fn an_open_pane_with_a_goal_shows_it_on_a_third_row() {
        let (mut listing, tabs, usage) = scene();
        let plain_rows: Vec<String> = text(&render(
            112,
            36,
            &list_view(&listing, &tabs, &usage, 2, moving(PaneStyle::R3, 0)),
        ))
        .lines()
        .map(str::to_string)
        .collect();
        let Line::Session(deploy) = &mut listing.lines[2] else {
            panic!("the second open pane");
        };
        deploy.goal = Some(Box::new(crate::hook::GoalView {
            text: "limit payment retries to 3".to_string(),
            turn: 2,
        }));
        let buffer = render(
            112,
            36,
            &list_view(&listing, &tabs, &usage, 2, moving(PaneStyle::R3, 0)),
        );
        let shown = text(&buffer);
        let rows: Vec<&str> = shown.lines().collect();
        let at = rows
            .iter()
            .position(|row| row.contains("Goal "))
            .expect("the goal row");
        assert!(rows[at - 2].contains("Deploy review"), "{shown}");
        let squeezed: String = rows[at].split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            squeezed.ends_with("Goal limit payment retries to 3 · turn 2"),
            "{shown}"
        );
        let column = |row: &str| row.find(|c: char| c != ' ' && c != '▌' && c != '│');
        assert_eq!(column(rows[at]), column(rows[at - 1]), "{shown}");
        let y = at as u16;
        assert_eq!(
            (buffer[(40, y - 2)].bg, buffer[(40, y)].bg),
            (SELECTED, SELECTED),
            "the cursor covers the goal row"
        );
        assert_eq!(
            buffer[(0, y)].symbol(),
            buffer[(0, y - 1)].symbol(),
            "the rail runs down to the goal row"
        );
        assert_eq!(rows[at + 1].trim(), "", "one blank row under the pane");
        assert!(rows[at + 2].contains("Refund flow"), "{shown}");
        assert_eq!(
            plain_rows[at].trim(),
            "",
            "a pane without a goal keeps two rows"
        );
        assert!(plain_rows[at + 1].contains("Refund flow"));
        assert_eq!(
            (line_rows(&listing.lines[1]), line_rows(&listing.lines[2])),
            (3, 4)
        );
        assert_eq!(line_at(&listing.lines, 2, 2), Some(2));
        assert_eq!(line_at(&listing.lines, 2, 3), None);
        assert_eq!(line_at(&listing.lines, 2, 4), Some(3));
        let Line::Session(deploy) = &mut listing.lines[2] else {
            panic!("the second open pane");
        };
        deploy.goal = Some(Box::new(crate::hook::GoalView {
            text: "목표".repeat(100),
            turn: 12,
        }));
        let narrow = text(&render(
            112,
            36,
            &list_view(&listing, &tabs, &usage, 2, moving(PaneStyle::R3, 0)),
        ));
        let long = narrow
            .lines()
            .find(|row| row.contains("Goal "))
            .expect("the goal row");
        assert!(long.trim_end().ends_with("…  · turn 12"), "{narrow}");
    }

    #[test]
    fn a_narrow_or_tiny_list_drops_columns_and_never_panics() {
        let (listing, tabs, usage) = scene();
        for width in [0, 1, 3, 10, 20, 40, 60, 80, 90, 100, 112, 140, 200] {
            for height in [0, 1, 2, 3, 5, 8, 12, 36] {
                for selected in [0, 2, 7, 40] {
                    let view =
                        list_view(&listing, &tabs, &usage, selected, moving(PaneStyle::R3, 3));
                    render(width, height, &view);
                }
            }
        }
        let narrow = text(&render(
            60,
            30,
            &list_view(&listing, &tabs, &usage, 2, moving(PaneStyle::R3, 0)),
        ));
        let lines: Vec<&str> = narrow.lines().collect();
        assert!(
            !narrow.contains("STAGE") && !narrow.contains("ACCOUNT"),
            "{narrow}"
        );
        assert!(
            lines[7].contains("Deploy review") && lines[7].contains("working 1m 12s"),
            "{narrow}"
        );
        assert!(lines[8].contains("Bash cargo test --all"), "{narrow}");
        assert!(lines[4].contains("■ limit · "), "{narrow}");
        let short = text(&render(
            112,
            12,
            &list_view(&listing, &tabs, &usage, 7, moving(PaneStyle::R3, 0)),
        ));
        assert!(
            short.contains("◆ Add rate limit"),
            "the cursor's row stays on screen:\n{short}"
        );
    }

    #[test]
    fn the_version_of_the_build_stands_next_to_the_logo() {
        let listing = Listing::default();
        let view = ListView {
            listing: &listing,
            selected: 0,
            marked: &[],
            folder: "~/src/shop",
            note: "",
            usage: &[],
            multi: false,
            notice: None,
            tabs: &[],
            look: Look::still(now()),
            workspaces: None,
        };
        let area = Rect::new(0, 0, 120, 10);
        let mut buf = Buffer::empty(area);
        view.render(area, &mut buf);
        let head = text(&buf).lines().next().unwrap_or("").to_string();
        assert!(
            head.starts_with(&format!("  ceiba  {VERSION} ~/src/shop")),
            "{head}"
        );
        assert_eq!(VERSION, concat!("v", env!("CARGO_PKG_VERSION")));
        let mut buf = Buffer::empty(Rect::new(0, 0, 120, 1));
        let tabs = [Tab::new("Fix the failing login", RowState::Working)];
        tab_line(&mut buf, Rect::new(0, 0, 120, 1), &tabs, 0, 0, &n2());
        assert!(
            text(&buf).starts_with(&format!("  ceiba  {VERSION}")),
            "{}",
            text(&buf)
        );
    }

    #[test]
    fn a_blocked_row_says_so_in_red_after_a_full_bar() {
        let spent = Usage {
            week: Some(100.0),
            blocked: true,
            ..usage()
        };
        let segs = usage_row(&spent, 140, now());
        let text: String = segs.iter().map(|seg| seg.0.as_str()).collect();
        assert!(
            text.contains("100%") && text.ends_with("  blocked"),
            "{text}"
        );
        assert_eq!(segs.last().map(|seg| seg.1.fg), Some(Some(RED)));
    }

    #[test]
    fn the_stage_shows_the_flow_in_purple_and_the_stage_by_its_state() {
        let colors = |stage: &str| {
            stage_segs(stage)
                .iter()
                .map(|seg| seg.1.fg)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            colors("design › shape"),
            [Some(PURPLE), Some(DIM), Some(YELLOW)]
        );
        assert_eq!(
            colors("bug-fix › done"),
            [Some(PURPLE), Some(DIM), Some(GREEN)]
        );
    }

    #[test]
    fn a_kept_reading_says_when_it_was_read_after_its_bars() {
        let kept = Usage {
            note: Some("read 19:55 · rate limited".to_string()),
            ..usage()
        };
        let text: String = usage_row(&kept, 140, now())
            .iter()
            .map(|seg| seg.0.as_str())
            .collect();
        assert!(text.contains("62%"), "{text}");
        assert!(text.ends_with("  read 19:55 · rate limited"), "{text}");
    }

    #[test]
    fn usage_rows_line_up_whether_a_value_is_there_or_not() {
        let measured = usage();
        let partly = Usage {
            agent: Some(Agent::Codex),
            account: "teamname.co.kr".to_string(),
            plan: String::new(),
            five_hour: None,
            week: Some(8.0),
            week_resets: "Thu 13:52".to_string(),
            ..Usage::default()
        };
        let listing = Listing::default();
        let usages = [measured, partly];
        let view = ListView {
            listing: &listing,
            selected: 0,
            marked: &[],
            folder: "~/src/shop",
            note: "",
            usage: &usages,
            multi: false,
            notice: None,
            tabs: &[],
            look: Look::still(now()),
            workspaces: None,
        };
        let shown = draw(130, &view);
        let column = |word: &str| -> Vec<usize> {
            shown
                .lines()
                .filter(|line| line.contains(" wk "))
                .map(|line| line[..line.find(word).expect("word")].chars().count())
                .collect()
        };
        let wk = column(" wk ");
        assert_eq!(wk.len(), 2, "{shown}");
        assert_eq!(wk[0], wk[1], "{shown}");
        assert!(shown.contains("teamname.co.kr"), "{shown}");
    }

    #[test]
    fn a_reset_reads_as_a_wait_or_a_weekday() {
        let at = now().timestamp() + 3 * 3600 + 5 * 60;
        assert_eq!(reset_in(Some(at), "", now()), "in 3h 05m");
        assert_eq!(reset_in(Some(now().timestamp() + 600), "", now()), "in 10m");
        assert_eq!(reset_in(None, "14:10", now()), "at 14:10");
        assert_eq!(reset_day(None, "11-24"), "11-24");
        assert_eq!(reset_day(Some(at), "").len(), "Sat 15:05".len());
    }

    fn frame() -> PaneFrame {
        PaneFrame {
            title: "Fix the failing login test".to_string(),
            state: RowState::Done,
            agent: Agent::Claude,
            account: "work".to_string(),
            permission: "CLI default".to_string(),
            flow: Some("bug-fix".to_string()),
            stages: vec![
                ("reproduce".to_string(), true),
                ("fix".to_string(), false),
                ("verify".to_string(), false),
            ],
            refusals: 1,
            tokens: 41_000,
            context: Some(29.0),
            model: None,
            usage: usage(),
            rules_error: None,
            hooks_silent: false,
            rules: RulesMark::Now,
            go_on: false,
            place: (1, 1),
            working: None,
            fresh_request: false,
        }
    }

    #[test]
    fn a_failed_hook_shows_rules_error_in_the_head_and_the_navigator() {
        let broken = PaneFrame {
            rules_error: Some("cannot read guards.json".to_string()),
            ..frame()
        };
        let head = pane_text(112, &broken)[0].clone();
        assert!(
            head.trim_end()
                .ends_with("rules error  claude · work · CLI default"),
            "{head}"
        );
        assert!(!pane_text(112, &frame())[0].contains("rules error"));
        let mut tab = Tab::new("Deploy review", RowState::Working);
        tab.rules_error = true;
        let area = Rect::new(0, 0, NAV_W, 12);
        let mut buf = Buffer::empty(area);
        navigator(&mut buf, area, &[tab], 0, 0, &n2());
        let shown = text(&buf);
        assert!(shown.contains("rules error · claude"), "{shown}");
        let red = (0..NAV_W)
            .find(|x| buf[(*x, 3)].symbol() == "r")
            .map(|x| buf[(x, 3)].fg);
        assert_eq!(red, Some(RED), "{shown}");
    }

    #[test]
    fn a_ready_pane_says_when_the_limit_reset() {
        let at = now().timestamp() - 600;
        let ready = PaneFrame {
            state: RowState::Ready { reset_at: Some(at) },
            ..frame()
        };
        let head = pane_text(112, &ready)[0].clone();
        let clock = reset_clock(at, now());
        assert!(
            head.trim_end().ends_with(&format!("ready · reset {clock}")),
            "{head}"
        );
        let unknown = PaneFrame {
            state: RowState::Ready { reset_at: None },
            ..frame()
        };
        assert!(pane_text(112, &unknown)[0]
            .trim_end()
            .ends_with("ready · limit reset"));
    }

    fn pane_text(width: u16, frame: &PaneFrame) -> Vec<String> {
        let area = Rect::new(0, 0, width, 8);
        let mut buf = Buffer::empty(area);
        frame.draw(&mut buf, area, true, &n2());
        text(&buf).lines().map(str::to_string).collect()
    }

    #[test]
    fn a_pane_shows_its_head_its_flow_its_guard_and_its_usage() {
        let lines = pane_text(112, &frame());
        assert!(
            lines[0].starts_with(" ✓ Fix the failing login test"),
            "{}",
            lines[0]
        );
        assert!(
            lines[0].trim_end().ends_with("claude · work · CLI default"),
            "{}",
            lines[0]
        );
        assert!(lines[1].starts_with("────"));
        assert!(
            lines[6].starts_with(" flow bug-fix  ✓ reproduce  › fix  · verify    guard denied 1"),
            "{}",
            lines[6]
        );
        assert!(
            lines[6].trim_end().ends_with("ctx 29% · 41k tok"),
            "{}",
            lines[6]
        );
        assert!(
            lines[7].starts_with(" claude · work  5h ━━━━━━━━━━ 62%  wk ━━━━━━━━━━ 31%"),
            "{}",
            lines[7]
        );
        assert!(
            lines[7].trim_end().ends_with("resets in 2h 10m"),
            "{}",
            lines[7]
        );
        let narrow = pane_text(60, &frame());
        assert!(
            narrow[0].trim_end().ends_with("claude · work"),
            "{}",
            narrow[0]
        );
        assert!(narrow[6].contains("guard 1"), "{}", narrow[6]);
        assert!(
            narrow[7].contains("5h ━") && !narrow[7].contains("wk"),
            "{}",
            narrow[7]
        );
        assert!(
            narrow[7].trim_end().ends_with("ctx 29% · 41k tok"),
            "{}",
            narrow[7]
        );
        let mut area_buf = Buffer::empty(Rect::new(0, 0, 112, 8));
        let shared = PaneFrame {
            place: (2, 3),
            ..frame()
        };
        shared.draw(&mut area_buf, Rect::new(0, 0, 112, 8), true, &n2());
        let focused = text(&area_buf);
        assert!(
            focused.starts_with("▸ ✓ 2/3  Fix the failing login test "),
            "{focused}"
        );
        assert!(
            focused.lines().nth(1).unwrap_or("").starts_with("━━━━"),
            "{focused}"
        );
        let mut other_buf = Buffer::empty(Rect::new(0, 0, 112, 8));
        shared.draw(&mut other_buf, Rect::new(0, 0, 112, 8), false, &n2());
        let other = text(&other_buf);
        assert!(other.starts_with(" ✓ 2/3  Fix the failing"), "{other}");
        assert!(
            other.lines().nth(1).unwrap_or("").starts_with("────"),
            "{other}"
        );
        let silent = PaneFrame {
            agent: Agent::Codex,
            hooks_silent: true,
            refusals: 0,
            ..frame()
        };
        assert!(pane_text(140, &silent)[6].contains("guard 0  rules not running"));
    }

    /// The styles of the cells of the first place where `text` stands on the screen.
    fn styles_of(buf: &Buffer, text: &str) -> Vec<Style> {
        let want: Vec<String> = text.chars().map(String::from).collect();
        let n = want.len() as u16;
        for y in 0..buf.area.height {
            for x in 0..buf.area.width.saturating_sub(n - 1) {
                if (0..n).all(|k| buf[(x + k, y)].symbol() == want[k as usize]) {
                    return (0..n).map(|k| buf[(x + k, y)].style()).collect();
                }
            }
        }
        panic!(
            "`{text}` is not on the screen:\n{}",
            super::tests::text(buf)
        );
    }

    fn style_at(buf: &Buffer, x: u16, text: &str) -> Vec<Style> {
        (x..x + text.width() as u16)
            .map(|at| buf[(at, 0)].style())
            .collect()
    }

    #[test]
    fn the_pane_head_names_the_model_and_effort_after_the_cli() {
        let with_model = PaneFrame {
            model: Some(ModelInUse {
                model: "claude-opus-5-5".to_string(),
                effort: Some("medium".to_string()),
            }),
            ..frame()
        };
        let wide = pane_text(112, &with_model);
        assert!(
            wide[0]
                .trim_end()
                .ends_with("claude opus-5.5 medium · work · CLI default"),
            "{}",
            wide[0]
        );
        let narrow = pane_text(60, &with_model);
        assert!(
            narrow[0].trim_end().ends_with("claude opus-5.5 · work"),
            "{}",
            narrow[0]
        );
        let codex = PaneFrame {
            agent: Agent::Codex,
            account: "teamname.co.kr".to_string(),
            model: Some(ModelInUse {
                model: "gpt-5.6-luna".to_string(),
                effort: Some("medium".to_string()),
            }),
            ..frame()
        };
        assert!(pane_text(112, &codex)[0]
            .trim_end()
            .ends_with("codex gpt-5.6-luna medium · teamname.co.kr · CLI default"));
        let unknown = pane_text(112, &frame());
        assert!(
            unknown[0]
                .trim_end()
                .ends_with(" claude · work · CLI default"),
            "{}",
            unknown[0]
        );
        let area = Rect::new(0, 0, 112, 8);
        let mut buf = Buffer::empty(area);
        with_model.draw(&mut buf, area, true, &n2());
        let head = text(&buf).lines().next().unwrap_or("").to_string();
        let start = head[..head.find("claude opus").expect("cli")].width() as u16;
        let cli = style_at(&buf, start, "claude");
        let model = style_at(&buf, start + 7, "opus-5.5 medium");
        let rest = style_at(&buf, start + 22, " · work");
        assert!(cli
            .iter()
            .all(|style| style.fg == Some(agent_color(Agent::Claude))));
        assert!(model.iter().all(|style| style.fg == Some(Color::Reset)));
        assert!(rest.iter().all(|style| style.fg == Some(DIM)));
    }

    #[test]
    fn the_tab_line_numbers_every_pane_and_says_when_some_are_hidden() {
        let tabs = [
            Tab::new("Fix the failing login", RowState::Done),
            Tab::new("Deploy review", RowState::NeedsYou),
        ];
        let area = Rect::new(0, 0, 112, 1);
        let mut buf = Buffer::empty(area);
        tab_line(&mut buf, area, &tabs, 0, 0, &n2());
        let line = text(&buf);
        assert!(
            line.starts_with(&format!(
                "  ceiba  {VERSION}  1 ✓ Fix the failing login   2 ! Deploy review "
            )),
            "{line}"
        );
        assert!(line.trim_end().ends_with("ctrl-x  list"), "{line}");
        let mut buf = Buffer::empty(area);
        tab_line(&mut buf, area, &tabs, 1, 1, &n2());
        assert!(text(&buf).contains("one pane · 1 hidden"));
    }

    #[test]
    fn panes_lay_out_in_a_grid() {
        let area = Rect::new(0, 2, 112, 32);
        assert_eq!(grid(area, 1), vec![Rect::new(0, 2, 112, 32)]);
        let two = grid(area, 2);
        assert_eq!(two, vec![Rect::new(0, 2, 56, 32), Rect::new(57, 2, 55, 32)]);
        assert_eq!(grid_rules(&two), vec![Rect::new(56, 2, 1, 32)]);
        let three = grid(area, 3);
        assert_eq!(three.len(), 3);
        assert!(three.iter().all(|rect| rect.y == 2 && rect.height == 32));
        let four = grid(area, 4);
        assert_eq!(
            four.iter()
                .map(|rect| (rect.y, rect.height))
                .collect::<Vec<_>>(),
            vec![(2, 16), (2, 16), (19, 15), (19, 15)]
        );
        let five = grid(area, 5);
        assert_eq!(five.iter().filter(|rect| rect.y == 2).count(), 3);
        assert_eq!(grid(area, 9).len(), 9);
        assert_eq!(
            pane_body(Rect::new(0, 2, 56, 32), PaneStyle::N2),
            Rect::new(0, 4, 56, 28)
        );
        assert_eq!(
            pane_body(Rect::new(0, 2, 56, 32), PaneStyle::R3),
            Rect::new(2, 4, 54, 28)
        );
        let screen = Rect::new(0, 0, 140, 40);
        assert_eq!(
            panes_area(screen, Navigator::Top, 0),
            Rect::new(0, 2, 140, 36)
        );
        assert_eq!(
            panes_area(screen, Navigator::Right, 0),
            Rect::new(0, 0, 111, 39)
        );
        assert_eq!(
            panes_area(screen, Navigator::Left, 0),
            Rect::new(29, 0, 111, 39)
        );
        assert_eq!(
            panes_area(screen, Navigator::Top, 3),
            Rect::new(0, 2, 140, 33)
        );
        assert_eq!(
            session_usage_area(screen, Navigator::Top, 3),
            Rect::new(0, 36, 140, 3),
            "a blank line stays between the panes and the usage block"
        );
        assert_eq!(
            panes_area(screen, Navigator::Right, 3),
            Rect::new(0, 0, 111, 36)
        );
        assert_eq!(
            session_usage_area(screen, Navigator::Right, 3),
            Rect::new(0, 36, 111, 3)
        );
        assert_eq!(session_usage_height(40, 2), 3);
        assert_eq!(
            session_usage_height(18, 2),
            0,
            "a short screen keeps its rows for the panes"
        );
        assert_eq!(session_usage_height(40, 0), 0);
        assert_eq!(
            nav_area(screen, Navigator::Right),
            Some(Rect::new(112, 0, 28, 39))
        );
        assert_eq!(nav_place(Navigator::Left, 99), Navigator::Top);
        assert_eq!(nav_place(Navigator::Left, 100), Navigator::Left);
    }

    #[test]
    fn the_selected_line_stays_on_screen_with_every_row_of_an_open_pane() {
        let flat: Vec<Line> = (0..20)
            .map(|i| Line::Session(row(&i.to_string(), RowState::NotOpen)))
            .collect();
        assert_eq!(first_line(&flat, 0, 10), 0);
        assert_eq!(first_line(&flat, 12, 10), 3);
        assert_eq!(first_line(&flat, 9, 10), 0);
        assert_eq!(first_line(&[], 4, 10), 0);
        let open = |index: usize| {
            let mut row = row(&format!("p{index}"), RowState::Working);
            row.pane = Some(index);
            Line::Session(row)
        };
        let lines = vec![
            Line::OpenPanes(3),
            open(0),
            open(1),
            open(2),
            Line::Divider("recent"),
            Line::Session(row("a", RowState::NotOpen)),
        ];
        assert_eq!(first_line(&lines, 3, 9), 0, "1 + 3 + 3 + 2 rows fit in 9");
        assert_eq!(
            first_line(&lines, 3, 8),
            1,
            "the head goes before the pane is cut"
        );
        assert_eq!(first_line(&lines, 5, 4), 4);
        assert_eq!(
            (0..13)
                .map(|offset| line_at(&lines, 0, offset))
                .collect::<Vec<_>>(),
            [
                Some(0),
                Some(1),
                Some(1),
                None,
                Some(2),
                Some(2),
                None,
                Some(3),
                Some(3),
                None,
                Some(4),
                Some(5),
                None
            ]
        );
        assert_eq!(line_at(&lines, 2, 0), Some(2));
    }
}
