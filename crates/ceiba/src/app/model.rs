//! The rows of the list screen, built from the sessions on disk, the list state and the pane status files.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use ceiba_core::{Agent, Session, State};
use chrono::{DateTime, Utc};

use crate::hook::{GoalView, PaneState, PaneStatus};

use super::pulls::{PullRow, PullVerdict};

const RECENT_HOURS: i64 = 24;

/// What the STATE column shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowState {
    Working,
    NeedsYou,
    NoProof,
    /// The last turn ended on a usage limit that has not reset; `auto` when the CLI continues by itself.
    Limit {
        resets_at: Option<i64>,
        auto: bool,
    },
    /// The usage limit of the last turn has reset and the session waits for a prompt.
    Ready {
        reset_at: Option<i64>,
    },
    Idle,
    Done,
    NotOpen,
}

impl RowState {
    /// The symbol and the word; the color comes from the screen.
    pub fn label(self) -> (&'static str, &'static str) {
        match self {
            RowState::Working => ("●", "working"),
            RowState::NeedsYou => ("!", "needs you"),
            RowState::NoProof => ("■", "no proof"),
            RowState::Limit { .. } => ("■", "limit"),
            RowState::Ready { .. } => ("○", "ready"),
            RowState::Idle => ("○", "idle"),
            RowState::Done => ("✓", "done"),
            RowState::NotOpen => ("·", "not open"),
        }
    }

    /// True while the CLI works or waits for the user: the states that get a bar and a tint.
    pub fn live(self) -> bool {
        matches!(self, RowState::Working | RowState::NeedsYou)
    }

    /// The state of an open pane from what its hooks last wrote.
    pub fn from_status(status: &PaneStatus) -> Self {
        match &status.limit {
            Some(limit) if status.state != PaneState::Ended => RowState::Limit {
                resets_at: limit.resets_at,
                auto: limit.auto,
            },
            _ => Self::from_turn(status),
        }
    }

    /// The state of the turn that the hooks last wrote, without its usage limit.
    pub fn from_turn(status: &PaneStatus) -> Self {
        match status.state {
            PaneState::Working | PaneState::Starting => RowState::Working,
            PaneState::NeedsApproval => RowState::NeedsYou,
            PaneState::NoProof => RowState::NoProof,
            PaneState::Idle | PaneState::Ended if finished(status) => RowState::Done,
            PaneState::Idle | PaneState::Ended => RowState::Idle,
        }
    }
}

/// True when a flow is on and every required stage of it is met.
pub fn finished(status: &PaneStatus) -> bool {
    let required = || status.stages.iter().filter(|stage| stage.required);
    status.flow.is_some() && required().next().is_some() && required().all(|stage| stage.met)
}

/// `flow › stage` as the STAGE column shows it, `flow › done` when no stage is left, `-` without a flow.
pub fn stage_text(status: &PaneStatus) -> String {
    match (&status.flow, &status.stage) {
        (Some(flow), Some(stage)) => {
            format!("{} › {stage}", status.stage_flow.as_deref().unwrap_or(flow))
        }
        (Some(flow), None) => format!("{flow} › done"),
        _ => "-".to_string(),
    }
}

/// Where a row sits in a handoff chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Chain {
    None,
    First,
    Middle,
    Last,
}

/// One line of the list screen.
#[derive(Clone, Debug, PartialEq)]
pub enum Line {
    Divider(&'static str),
    /// The head of the open panes at the top of the list, with how many there are.
    OpenPanes(usize),
    Topic {
        id: String,
        name: String,
        sessions: usize,
        /// How many of its sessions stand in the open block instead of under the topic.
        open: usize,
        sync: bool,
        collapsed: bool,
    },
    Session(Row),
    /// The head of the open pull requests of the folder, with how many there are, how many are verified and how many wait for their base.
    Pulls {
        total: usize,
        verified: usize,
        waiting: usize,
    },
    Pull(PullRow),
}

impl Line {
    /// True for a line the cursor can stand on: a session, a topic or a pull request.
    pub fn selectable(&self) -> bool {
        matches!(self, Line::Session(_) | Line::Topic { .. } | Line::Pull(_))
    }
}

/// One session in the list.
/// What the screen says about the rules of an open pane.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RulesMark {
    /// The pane reads the rules a launch would get now.
    #[default]
    Now,
    /// The packs changed; the hooks of the pane take the new rules at its next prompt.
    Pending,
    /// The rules of now have a part that only a new launch loads.
    Reopen,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub id: String,
    pub agent: Agent,
    pub title: String,
    pub stage: String,
    pub account: String,
    pub state: RowState,
    pub tokens: Option<u64>,
    pub last: Option<DateTime<Utc>>,
    pub refusals: u32,
    pub chain: Chain,
    pub in_topic: bool,
    pub open: bool,
    pub archived: bool,
    pub cwd: String,
    pub in_progress: bool,
    pub rules_error: bool,
    /// What the screen says about the rules of the row's open pane.
    pub rules: RulesMark,
    pub asks_nothing: bool,
    /// The place of the row's pane among the open panes, counted from 0; `None` for a closed session.
    pub pane: Option<usize>,
    /// The name of the topic the session belongs to.
    pub topic: Option<String>,
    /// The id of the row's pane, for a row whose session has no id yet.
    pub pane_id: Option<String>,
    /// The newest goal line of the row's open pane and its turn; the list shows it on a row of its own. Boxed, so a row stays near the size of the other lines.
    pub goal: Option<Box<GoalView>>,
}

/// One open pane, in the order the navigator lists them.
#[derive(Clone, Debug, PartialEq)]
pub struct PaneLine {
    pub session_id: Option<String>,
    pub agent: Agent,
    pub title: String,
    pub account: String,
    pub state: RowState,
    /// When the pane started.
    pub since: DateTime<Utc>,
    pub pane_id: String,
    /// A hook of the pane failed and no later hook has worked yet.
    pub rules_error: bool,
    /// What the screen says about the rules of the pane.
    pub rules: RulesMark,
}

/// What the list shows and how many sessions there are.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Listing {
    pub lines: Vec<Line>,
    pub active: usize,
    pub total: usize,
    pub open: usize,
}

/// What a listing needs besides the sessions.
pub struct Inputs<'a> {
    pub state: &'a State,
    pub statuses: &'a HashMap<String, PaneStatus>,
    /// The open panes in the navigator's order with the state the screen worked out; the list puts them on top.
    pub panes: &'a [PaneLine],
    /// The flow of a closed session as its saved `flow.json` shows it.
    pub saved: &'a dyn Fn(&Session) -> Option<PaneStatus>,
    pub account_of: &'a dyn Fn(&Session) -> String,
    pub measured: &'a dyn Fn(&Session) -> bool,
    pub folder: Option<&'a Path>,
    pub show_archived: bool,
    pub query: &'a str,
    pub now: DateTime<Utc>,
    /// The open pull requests of the folder, in merge order; the list puts them on top.
    pub pulls: &'a [PullRow],
}

/// The time a person last touched a session.
pub fn last_human(state: &State, session: &Session) -> Option<DateTime<Utc>> {
    state
        .last_used
        .get(&session.id)
        .copied()
        .into_iter()
        .chain(session.last_prompt_at)
        .max()
        .or(session.last_active)
        .or(session.started_at)
}

fn matches(session: &Session, title: &str, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    let query = query.to_lowercase();
    [
        title,
        &session.title,
        &session.id,
        &session.cwd.to_string_lossy(),
    ]
    .iter()
    .any(|field| field.to_lowercase().contains(&query))
}

/// The title a session shows in the list and in its pane: its label, else the title of its transcript.
pub fn session_title(state: &State, session: &Session) -> String {
    state
        .label_for(&session.id)
        .map_or_else(|| session.title.clone(), str::to_string)
}

fn row(session: &Session, inputs: &Inputs<'_>, pane: Option<&PaneLine>) -> Row {
    let status = inputs.statuses.get(&session.id);
    let open = pane.is_some();
    let title = session_title(inputs.state, session);
    let stage = status.map_or_else(|| "-".to_string(), stage_text);
    let state = pane.map_or(RowState::NotOpen, |pane| pane.state);
    Row {
        id: session.id.clone(),
        agent: session.agent,
        title,
        stage,
        account: pane.map_or_else(|| (inputs.account_of)(session), |pane| pane.account.clone()),
        state,
        tokens: (open || (inputs.measured)(session)).then_some(session.tokens.fresh()),
        last: last_human(inputs.state, session),
        refusals: status.map_or(0, |status| status.refusals),
        chain: Chain::None,
        in_topic: false,
        open,
        archived: inputs.state.is_session_archived(session),
        cwd: session.cwd.to_string_lossy().into_owned(),
        in_progress: inputs.state.is_in_progress(&session.id),
        rules_error: status.is_some_and(|status| status.rules_error.is_some())
            || pane.is_some_and(|pane| pane.rules_error),
        rules: pane.map_or(RulesMark::Now, |pane| pane.rules),
        asks_nothing: inputs
            .state
            .permission_for(&session.id)
            .is_some_and(|name| ceiba_agents::launch::asks_nothing(session.agent, name)),
        pane: None,
        topic: topic_of(inputs.state, &session.id),
        pane_id: pane.map(|pane| pane.pane_id.clone()),
        goal: status.filter(|_| open).and_then(goal_of),
    }
}

/// The goal line that the hooks of a pane last reported, with its turn.
fn goal_of(status: &PaneStatus) -> Option<Box<GoalView>> {
    status.goal.clone().map(Box::new)
}

/// The name of the topic of the session `id`.
fn topic_of(state: &State, id: &str) -> Option<String> {
    let topic = state.category_of(id)?;
    Some(state.category_name(topic).unwrap_or(topic).to_string())
}

/// The row of an open pane whose session the list has not read yet: what the pane itself knows.
fn pane_row(pane: &PaneLine, inputs: &Inputs<'_>) -> Row {
    let id = pane.session_id.clone().unwrap_or_default();
    let status = inputs.statuses.get(&id);
    Row {
        agent: pane.agent,
        title: pane.title.clone(),
        stage: status.map_or_else(|| "-".to_string(), stage_text),
        account: pane.account.clone(),
        state: pane.state,
        tokens: Some(0),
        last: Some(pane.since),
        refusals: status.map_or(0, |status| status.refusals),
        chain: Chain::None,
        in_topic: false,
        open: true,
        archived: false,
        cwd: String::new(),
        in_progress: !id.is_empty() && inputs.state.is_in_progress(&id),
        rules_error: pane.rules_error || status.is_some_and(|status| status.rules_error.is_some()),
        rules: pane.rules,
        asks_nothing: false,
        pane: None,
        pane_id: Some(pane.pane_id.clone()),
        goal: status.and_then(goal_of),
        topic: (!id.is_empty())
            .then(|| topic_of(inputs.state, &id))
            .flatten(),
        id,
    }
}

/// Puts each handoff child right after its parent and marks the chain.
fn chain(rows: Vec<Row>, state: &State) -> Vec<Row> {
    let ids: HashSet<String> = rows.iter().map(|row| row.id.clone()).collect();
    let mut children: BTreeMap<String, Vec<Row>> = BTreeMap::new();
    let mut roots = Vec::new();
    for row in rows {
        match state
            .handoff_parent(&row.id)
            .filter(|parent| ids.contains(*parent))
        {
            Some(parent) => children.entry(parent.to_string()).or_default().push(row),
            None => roots.push(row),
        }
    }
    let mut out = Vec::new();
    for root in roots {
        let mut thread = vec![root];
        let mut at = 0;
        while at < thread.len() {
            if let Some(kids) = children.remove(&thread[at].id) {
                thread.extend(kids);
            }
            at += 1;
        }
        let length = thread.len();
        for (index, mut row) in thread.into_iter().enumerate() {
            row.chain = match (length, index) {
                (1, _) => Chain::None,
                (_, 0) => Chain::First,
                (_, i) if i + 1 == length => Chain::Last,
                _ => Chain::Middle,
            };
            out.push(row);
        }
    }
    out.extend(children.into_values().flatten());
    out
}

/// Builds the lines of the list: the open panes first in the navigator's order, then topics, then `recent` and `older`, newest first.
pub fn listing(sessions: &[Session], inputs: &Inputs<'_>) -> Listing {
    let protected: HashSet<String> = inputs
        .panes
        .iter()
        .filter_map(|pane| pane.session_id.clone())
        .collect();
    let searching = !inputs.query.is_empty();
    let mut listing = Listing::default();
    let mut rows = Vec::new();
    for session in sessions {
        if session.is_subagent {
            continue;
        }
        if inputs
            .folder
            .is_some_and(|folder| !session.cwd.starts_with(folder))
        {
            continue;
        }
        listing.total += 1;
        let active = inputs
            .state
            .is_active_session(session, inputs.now, &protected);
        if active {
            listing.active += 1;
        }
        if protected.contains(&session.id) {
            continue;
        }
        let mut row = row(session, inputs, None);
        let shown = if searching {
            matches(session, &row.title, inputs.query)
        } else if inputs.show_archived {
            row.archived
        } else {
            active
        };
        if !shown {
            continue;
        }
        if let Some(saved) = (inputs.saved)(session) {
            row.stage = stage_text(&saved);
            if finished(&saved) {
                row.state = RowState::Done;
            } else if saved.state == PaneState::NoProof {
                row.state = RowState::NoProof;
            }
        }
        rows.push(row);
    }
    listing.open = inputs.panes.len();
    let mut open_rows = Vec::new();
    for (index, pane) in inputs.panes.iter().enumerate() {
        let session = pane
            .session_id
            .as_deref()
            .and_then(|id| sessions.iter().find(|session| session.id == id));
        let mut row = match session {
            Some(session) => row(session, inputs, Some(pane)),
            None => pane_row(pane, inputs),
        };
        let shown = match session {
            Some(session) if searching => matches(session, &row.title, inputs.query),
            None if searching => row
                .title
                .to_lowercase()
                .contains(&inputs.query.to_lowercase()),
            _ if inputs.show_archived => row.archived,
            _ => true,
        };
        if shown {
            row.pane = Some(index);
            open_rows.push(row);
        }
    }
    let mut open_in: BTreeMap<String, usize> = BTreeMap::new();
    for row in &open_rows {
        if let Some(topic) = inputs.state.category_of(&row.id) {
            *open_in.entry(topic.to_string()).or_default() += 1;
        }
    }
    if !inputs.pulls.is_empty() && !searching && !inputs.show_archived {
        let count = |wanted: fn(&PullVerdict) -> bool| {
            inputs
                .pulls
                .iter()
                .filter(|row| wanted(&row.verdict))
                .count()
        };
        listing.lines.push(Line::Pulls {
            total: inputs.pulls.len(),
            verified: count(|verdict| matches!(verdict, PullVerdict::Verified(_))),
            waiting: count(|verdict| matches!(verdict, PullVerdict::Waiting(_))),
        });
        listing
            .lines
            .extend(inputs.pulls.iter().cloned().map(Line::Pull));
    }
    if !open_rows.is_empty() {
        listing.lines.push(Line::OpenPanes(open_rows.len()));
        listing
            .lines
            .extend(open_rows.into_iter().map(Line::Session));
    }
    rows.sort_by(|a, b| b.last.cmp(&a.last).then_with(|| a.id.cmp(&b.id)));
    let mut topics: BTreeMap<String, Vec<Row>> = open_in
        .keys()
        .map(|topic| (topic.clone(), Vec::new()))
        .collect();
    let mut loose = Vec::new();
    for mut row in rows {
        match inputs.state.category_of(&row.id) {
            Some(topic) => {
                row.in_topic = true;
                topics.entry(topic.to_string()).or_default().push(row);
            }
            None => loose.push(row),
        }
    }
    for (id, rows) in topics {
        let name = inputs.state.category_name(&id).unwrap_or(&id).to_string();
        let collapsed = inputs.state.is_collapsed(&id);
        let open = open_in.get(&id).copied().unwrap_or(0);
        listing.lines.push(Line::Topic {
            sync: inputs.state.category_auto_sync(&id),
            sessions: rows.len() + open,
            open,
            collapsed,
            name,
            id,
        });
        if !collapsed {
            listing
                .lines
                .extend(chain(rows, inputs.state).into_iter().map(Line::Session));
        }
    }
    let cut = inputs.now - chrono::Duration::hours(RECENT_HOURS);
    let (recent, older): (Vec<Row>, Vec<Row>) = loose
        .into_iter()
        .partition(|row| row.last.is_some_and(|last| last >= cut));
    for (name, rows) in [("recent", recent), ("older", older)] {
        if !rows.is_empty() {
            listing.lines.push(Line::Divider(name));
            listing
                .lines
                .extend(chain(rows, inputs.state).into_iter().map(Line::Session));
        }
    }
    listing
}

/// A token count as the list shows it; `None` was never measured.
pub fn measured_tokens(count: Option<u64>) -> String {
    match count {
        Some(count) => tokens(count),
        None => "not measured".to_string(),
    }
}

/// A token count as the list shows it: `950`, `41k`, `1.2M`.
pub fn tokens(count: u64) -> String {
    match count {
        0 => "-".to_string(),
        n if n < 1_000 => n.to_string(),
        n if n < 1_000_000 => format!("{}k", n / 1_000),
        n => format!("{:.1}M", n as f64 / 1_000_000.0),
    }
}

/// The time since `then` as the list shows it: `now`, `12m`, `3h`, `2d`.
pub fn ago(then: Option<DateTime<Utc>>, now: DateTime<Utc>) -> String {
    let Some(then) = then else {
        return "-".to_string();
    };
    let minutes = now.signed_duration_since(then).num_minutes().max(0);
    match minutes {
        0 => "now".to_string(),
        m if m < 60 => format!("{m}m"),
        m if m < 60 * 24 => format!("{}h", m / 60),
        m => format!("{}d", m / (60 * 24)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hook::StageView;
    use ceiba_core::TokenUsage;
    use std::path::PathBuf;

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-11-21T12:00:00Z")
            .expect("time")
            .with_timezone(&Utc)
    }

    fn session(id: &str, agent: Agent, hours_ago: i64, cwd: &str) -> Session {
        let at = now() - chrono::Duration::hours(hours_ago);
        Session {
            id: id.to_string(),
            agent,
            cwd: PathBuf::from(cwd),
            file: PathBuf::from(format!("/store/{id}.jsonl")),
            started_at: Some(at),
            last_active: Some(at),
            last_prompt_at: Some(at),
            tokens: TokenUsage {
                total: 41_000,
                ..TokenUsage::default()
            },
            title: format!("title {id}"),
            archived: false,
            is_subagent: false,
            context_pct: None,
        }
    }

    fn ids(listing: &Listing) -> Vec<String> {
        listing
            .lines
            .iter()
            .map(|line| match line {
                Line::Divider(name) => format!("--{name}"),
                Line::OpenPanes(count) => format!("open {count}"),
                Line::Pulls { total, .. } => format!("pulls {total}"),
                Line::Pull(row) => format!("#{}", row.number),
                Line::Topic { name, open: 0, .. } => format!("#{name}"),
                Line::Topic { name, open, .. } => format!("#{name} {open}↑"),
                Line::Session(row) => match row.pane {
                    Some(index) => format!("{}:{}", index + 1, row.id),
                    None => row.id.clone(),
                },
            })
            .collect()
    }

    fn pane(id: Option<&str>, state: RowState) -> PaneLine {
        PaneLine {
            session_id: id.map(str::to_string),
            agent: Agent::Claude,
            title: format!("pane {}", id.unwrap_or("new")),
            account: "work".to_string(),
            state,
            since: now() - chrono::Duration::minutes(5),
            pane_id: format!("run-{}", id.unwrap_or("new")),
            rules_error: false,
            rules: RulesMark::Now,
        }
    }

    fn list(
        sessions: &[Session],
        state: &State,
        panes: &[PaneLine],
        statuses: &HashMap<String, PaneStatus>,
    ) -> Listing {
        let account = |session: &Session| format!("{}-main", session.agent.as_str());
        let inputs = Inputs {
            state,
            statuses,
            panes,
            saved: &|_| None,
            account_of: &account,
            measured: &|_| true,
            folder: None,
            show_archived: false,
            query: "",
            now: now(),
            pulls: &[],
        };
        listing(sessions, &inputs)
    }

    #[test]
    fn topics_come_first_then_recent_then_older_and_handoffs_stay_together() {
        let sessions = vec![
            session("a", Agent::Claude, 2, "/w/shop"),
            session("b", Agent::Codex, 1, "/w/shop"),
            session("c", Agent::Claude, 30, "/w/shop"),
            session("d", Agent::Claude, 3, "/w/shop"),
            session("e", Agent::Codex, 50, "/w/shop"),
        ];
        let mut state = State::default();
        let topic = state.create_category("payments", now()).expect("topic");
        state.assign_category("d", &topic);
        state.set_handoff_link("b", "a", PathBuf::from("/h/b.md"), now());
        let listing = list(&sessions, &state, &[], &HashMap::new());
        assert_eq!(
            ids(&listing),
            ["#payments", "d", "--recent", "a", "b", "--older", "c", "e"]
        );
        let rows: Vec<&Row> = listing
            .lines
            .iter()
            .filter_map(|line| match line {
                Line::Session(row) => Some(row),
                _ => None,
            })
            .collect();
        assert_eq!((rows[1].chain, rows[2].chain), (Chain::First, Chain::Last));
        assert_eq!(rows[0].account, "claude-main");
        assert_eq!((listing.total, listing.open), (5, 0));
    }

    #[test]
    fn an_open_pane_shows_its_state_stage_and_refusals() {
        let sessions = vec![
            session("a", Agent::Claude, 1, "/w"),
            session("b", Agent::Codex, 1, "/w"),
        ];
        let mut statuses = HashMap::new();
        statuses.insert(
            "a".to_string(),
            PaneStatus {
                state: PaneState::Idle,
                flow: Some("bug-fix".to_string()),
                stage: None,
                stages: vec![StageView {
                    name: "verify".to_string(),
                    required: true,
                    met: true,
                    proof: None,
                }],
                refusals: 2,
                ..PaneStatus::default()
            },
        );
        let open = [pane(Some("a"), RowState::from_status(&statuses["a"]))];
        let listing = list(&sessions, &State::default(), &open, &statuses);
        let Line::Session(row) = &listing.lines[1] else {
            panic!("a session row");
        };
        assert_eq!(
            (row.id.as_str(), row.state, row.refusals),
            ("a", RowState::Done, 2)
        );
        assert_eq!(row.stage, "bug-fix › done");
        statuses.insert(
            "a".to_string(),
            PaneStatus {
                state: PaneState::Working,
                flow: Some("feature + design".to_string()),
                stage: Some("shape".to_string()),
                stage_flow: Some("design".to_string()),
                ..PaneStatus::default()
            },
        );
        let stacked = list(&sessions, &State::default(), &open, &statuses);
        let Line::Session(row) = &stacked.lines[1] else {
            panic!("a session row");
        };
        assert_eq!(
            row.stage, "design › shape",
            "the flow of the current stage, not every flow"
        );
        let Line::Session(other) = &listing.lines[3] else {
            panic!("a session row");
        };
        assert_eq!(
            (other.state, other.stage.as_str()),
            (RowState::NotOpen, "-")
        );
    }

    #[test]
    fn archived_sessions_leave_the_list_and_come_back_in_search_and_in_the_archive_view() {
        let sessions = vec![
            session("keep", Agent::Claude, 1, "/w"),
            session("gone", Agent::Claude, 1, "/w"),
        ];
        let mut state = State::default();
        state.set_archived("gone", true);
        state.set_label("keep", "Stripe webhook retries");
        let empty = HashMap::new();
        assert_eq!(
            ids(&list(&sessions, &state, &[], &empty)),
            ["--recent", "keep"]
        );
        let account = |_: &Session| String::new();
        let mut inputs = Inputs {
            state: &state,
            statuses: &empty,
            panes: &[],
            saved: &|_| None,
            account_of: &account,
            measured: &|_| true,
            folder: None,
            show_archived: true,
            query: "",
            now: now(),
            pulls: &[],
        };
        assert_eq!(ids(&listing(&sessions, &inputs)), ["--recent", "gone"]);
        inputs.show_archived = false;
        inputs.query = "STRIPE";
        assert_eq!(ids(&listing(&sessions, &inputs)), ["--recent", "keep"]);
        inputs.query = "gone";
        assert_eq!(ids(&listing(&sessions, &inputs)), ["--recent", "gone"]);
        inputs.query = "";
        inputs.folder = Some(Path::new("/other"));
        assert_eq!(listing(&sessions, &inputs).lines.len(), 0);
    }

    #[test]
    fn open_panes_stand_on_top_in_pane_order_and_leave_their_topic_and_group() {
        let sessions = vec![
            session("a", Agent::Claude, 2, "/w/shop"),
            session("b", Agent::Codex, 1, "/w/shop"),
            session("c", Agent::Claude, 3, "/w/shop"),
            session("d", Agent::Claude, 30, "/w/shop"),
            session("e", Agent::Claude, 4, "/w/shop"),
        ];
        let mut state = State::default();
        let topic = state.create_category("payments", now()).expect("topic");
        state.assign_category("c", &topic);
        state.assign_category("e", &topic);
        let panes = [
            pane(Some("c"), RowState::NeedsYou),
            pane(Some("a"), RowState::Working),
            pane(None, RowState::Working),
        ];
        let listing = list(&sessions, &state, &panes, &HashMap::new());
        assert_eq!(
            ids(&listing),
            [
                "open 3",
                "1:c",
                "2:a",
                "3:",
                "#payments 1↑",
                "e",
                "--recent",
                "b",
                "--older",
                "d"
            ]
        );
        assert_eq!((listing.open, listing.total), (3, 5));
        let rows: Vec<&Row> = listing
            .lines
            .iter()
            .filter_map(|line| match line {
                Line::Session(row) => Some(row),
                _ => None,
            })
            .collect();
        assert_eq!(rows[0].topic.as_deref(), Some("payments"));
        assert_eq!(
            (rows[0].state, rows[1].state, rows[0].in_topic),
            (RowState::NeedsYou, RowState::Working, false)
        );
        let unread = rows[2];
        assert_eq!(
            (
                unread.title.as_str(),
                unread.id.as_str(),
                unread.account.as_str(),
                unread.last
            ),
            (
                "pane new",
                "",
                "work",
                Some(now() - chrono::Duration::minutes(5))
            )
        );
        let Line::Topic {
            sessions: count, ..
        } = &listing.lines[4]
        else {
            panic!("the topic");
        };
        assert_eq!(*count, 2, "the topic counts its open session too");
        let calm = [
            pane(Some("c"), RowState::Idle),
            pane(
                Some("a"),
                RowState::Limit {
                    resets_at: None,
                    auto: false,
                },
            ),
            pane(None, RowState::Done),
        ];
        assert_eq!(
            ids(&list(&sessions, &state, &calm, &HashMap::new()))[..4],
            ids(&listing)[..4],
            "a state change does not move a row"
        );
        state.clear_category("e");
        let only_open = list(&sessions, &state, &panes, &HashMap::new());
        assert!(
            ids(&only_open).contains(&"#payments 1↑".to_string()),
            "a topic whose sessions are all open keeps its head for its menu: {:?}",
            ids(&only_open)
        );
    }

    #[test]
    fn a_closed_session_shows_the_stage_and_the_result_of_its_saved_flow() {
        let sessions = vec![
            session("a", Agent::Claude, 1, "/w"),
            session("b", Agent::Claude, 2, "/w"),
            session("c", Agent::Claude, 3, "/w"),
        ];
        let saved = |session: &Session| match session.id.as_str() {
            "a" => Some(PaneStatus {
                flow: Some("feature".to_string()),
                stages: vec![StageView {
                    name: "verify".to_string(),
                    required: true,
                    met: true,
                    proof: None,
                }],
                ..PaneStatus::default()
            }),
            "b" => Some(PaneStatus {
                flow: Some("bug-fix".to_string()),
                stage: Some("verify".to_string()),
                stages: vec![StageView {
                    name: "verify".to_string(),
                    required: true,
                    met: false,
                    proof: None,
                }],
                ..PaneStatus::default()
            }),
            _ => None,
        };
        let account = |_: &Session| String::new();
        let inputs = Inputs {
            state: &State::default(),
            statuses: &HashMap::new(),
            panes: &[],
            saved: &saved,
            account_of: &account,
            measured: &|_| true,
            folder: None,
            show_archived: false,
            query: "",
            now: now(),
            pulls: &[],
        };
        let shown: Vec<(String, RowState)> = listing(&sessions, &inputs)
            .lines
            .iter()
            .filter_map(|line| match line {
                Line::Session(row) => Some((row.stage.clone(), row.state)),
                _ => None,
            })
            .collect();
        assert_eq!(
            shown,
            [
                ("feature › done".to_string(), RowState::Done),
                ("bug-fix › verify".to_string(), RowState::NotOpen),
                ("-".to_string(), RowState::NotOpen),
            ]
        );
    }

    #[test]
    fn counts_and_times_read_short() {
        assert_eq!((tokens(0).as_str(), tokens(950).as_str()), ("-", "950"));
        assert_eq!(
            (tokens(212_400).as_str(), tokens(1_250_000).as_str()),
            ("212k", "1.2M")
        );
        let at = |minutes: i64| Some(now() - chrono::Duration::minutes(minutes));
        assert_eq!(ago(at(0), now()), "now");
        assert_eq!(ago(at(12), now()), "12m");
        assert_eq!(ago(at(180), now()), "3h");
        assert_eq!(ago(at(60 * 50), now()), "2d");
        assert_eq!(ago(None, now()), "-");
    }
}
