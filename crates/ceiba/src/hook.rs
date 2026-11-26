//! What `ceiba hook` does for one event: instructions, guards, flows, and the status file of the pane.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use ceiba_agents::cli::cli;
use ceiba_agents::goal::{goal_before_call, goal_in, goal_of_turn, Lookup};
use ceiba_agents::hook::{decode, encode, handles, Reply};
use ceiba_core::private::{data_root, lock_exclusive_within, open_private, write_atomic};
use ceiba_core::Agent;
use ceiba_rules::event::{excerpt, MATCHED_CHARS, SUBJECT_CHARS};
use ceiba_rules::event::{Event, ToolCall, Verdict, What};
use ceiba_rules::flow::{
    Choice, FlowSet, FlowState, Gate, GoalAsked, GoalPending, KeepGoing, PlaybookRef, Proof,
    Refused,
};
use ceiba_rules::guard::{protect_home, Guards};
use ceiba_rules::path::Place;
use ceiba_rules::snapshot;
use serde::{Deserialize, Serialize};

use crate::pointer;

const REFUSALS_KEPT: usize = 20;
const LOG_LIMIT: u64 = 2 * 1024 * 1024;

/// How long a hook waits for the flow lock of its session; it stays well under the 30 s that Claude Code gives a Ceiba hook.
pub const LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// How long one `PreToolUse` may take in all, lock and judges together; under the 30 s the CLI gives a hook.
pub const PRE_TOOL_BUDGET: std::time::Duration = std::time::Duration::from_secs(20);

/// How long marking a pane waits for its status lock before it only writes the log line.
const STATUS_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// The rule name of a call the hook blocked because it could not check it.
pub const FAILED_RULE: &str = "ceiba-hook";

/// The rule name of a code edit that Ceiba refused because the turn had no goal line.
pub const GOAL_RULE: &str = "ceiba-goal";

/// What the refusal of `GOAL_RULE` tells the session to do.
pub const GOAL_MESSAGE: &str = "Ceiba: before the first code edit of a turn, tell the user the goal in your own words. Write one line that starts with Goal: and says what the user wants and what problem it solves. Then repeat this edit. Ceiba asks for this one time in a turn.";

/// What Ceiba says at a later tool call when a code edit ran before Ceiba could look for the goal line and the turn has none.
pub const GOAL_AFTER_MESSAGE: &str = "Ceiba: this turn edited code and did not tell the user the goal first. Tell the user the goal in your own words now. Write one line that starts with Goal: and says what the user wants and what problem it solves. Then repeat this call. Ceiba asks for this one time in a turn.";

/// What Ceiba says at the end of a turn that edited code and has no goal line.
pub const GOAL_STOP_MESSAGE: &str = "Ceiba: this turn edited code and did not tell the user the goal. Tell the user the goal in your own words now. Write one line that starts with Goal: and says what the user wants and what problem it solves. Then finish. Ceiba asks for this one time in a turn.";

/// The rule name of a pull request that Ceiba refused because no other CLI has run the proof again.
pub const VERIFY_RULE: &str = "ceiba-verify";

/// The rule name of an edit that a verifier session tried.
pub const VERIFIER_RULE: &str = "ceiba-verifier";

/// The command group that opens a pull request.
const PR_GROUP: &str = "pr";

/// What Ceiba says when a session opens a pull request before another CLI ran its proof again.
pub const VERIFY_MESSAGE: &str = "Ceiba: before a pull request, another CLI runs the proof of this session again. Ceiba starts that verifier session now, in this folder. Tell the user that the verifier runs, and end the turn. Ceiba tells you the verdict when it is there. If you repeat this command in this turn, it runs without a verdict. Ceiba asks for this one time in a turn.";

/// What Ceiba says to a verifier session that tries to edit a code file.
pub const VERIFIER_MESSAGE: &str = "Ceiba: this session only verifies. It changes no code file. Run the commands you were given and report each result.";

/// How many characters of a goal line the status of a pane keeps.
pub const GOAL_CHARS: usize = 200;

/// How many code edits of one turn look for a goal line: the first one, and the one that repeats a refused edit.
const GOAL_CHECKS: u32 = 2;

/// The input of a hook that failed; a later event clears the mark of the pane only when it read the same input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Input {
    /// The hook input from the CLI.
    Event,
    /// `CEIBA_RULES`, the folder of the rules snapshot.
    Rules,
    Guards,
    Flows,
    Router,
    /// The flow lock and `flow.json` of the session.
    Flow,
    /// A panic or a bug of Ceiba.
    Internal,
}

impl Input {
    fn as_str(self) -> &'static str {
        match self {
            Input::Event => "event",
            Input::Rules => "rules",
            Input::Guards => "guards",
            Input::Flows => "flows",
            Input::Router => "router",
            Input::Flow => "flow",
            Input::Internal => "internal",
        }
    }
}

/// Why a hook event failed, and which input it was reading.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub input: Input,
    pub message: String,
}

impl Failure {
    fn on(input: Input) -> impl Fn(io::Error) -> Failure {
        move |error| Failure {
            input,
            message: error.to_string(),
        }
    }
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        Failure {
            input: Input::Flow,
            message: error.to_string(),
        }
    }
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Failure {
            input: Input::Internal,
            message,
        }
    }
}

/// What one hook process knows from its environment.
#[derive(Clone, Debug)]
pub struct Context {
    pub home: PathBuf,
    pub pane: Option<String>,
    pub rules: PathBuf,
    pub agent: Agent,
    pub user_home: Option<String>,
    pub resume_of: Option<String>,
    /// The session this one verifies, from `CEIBA_VERIFIES`: a verifier changes no file and its commands make the verdict of that session.
    pub verifies: Option<(Agent, String)>,
    /// The finish condition of the launch, from `CEIBA_FINISH`: a command that must pass before the session ends.
    pub finish: Option<String>,
    /// How long the session goes on without proof, from `CEIBA_KEEP_GOING` as `<tries>:<seconds>`.
    pub keep: Option<KeepGoing>,
    pub now: String,
    /// How long to wait for the flow lock before the event fails.
    pub lock_wait: std::time::Duration,
    /// How long one `PreToolUse` may take in all.
    pub budget: std::time::Duration,
}

impl Context {
    /// Reads the variables that a launch by Ceiba gives to the session.
    pub fn from_env(agent: Agent) -> Self {
        let var = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
        let home = data_root();
        let pane = var("CEIBA_PANE");
        let launch = PathBuf::from(var("CEIBA_RULES").unwrap_or_default());
        Context {
            rules: pointer::current(&home, pane.as_deref(), launch),
            home,
            pane,
            agent,
            user_home: var("HOME"),
            resume_of: var("CEIBA_RESUME_OF"),
            verifies: var("CEIBA_VERIFIES").and_then(|value| verified_session(&value)),
            finish: var("CEIBA_FINISH"),
            keep: var("CEIBA_KEEP_GOING").and_then(|value| keep_going(&value)),
            now: now(),
            lock_wait: LOCK_WAIT,
            budget: PRE_TOOL_BUDGET,
        }
    }
}

/// The session that `CEIBA_VERIFIES` names, written as `<cli>:<session id>`.
pub fn verified_session(value: &str) -> Option<(Agent, String)> {
    let (cli, id) = value.split_once(':')?;
    let agent = ceiba_agents::hook::agent_named(cli)?;
    (!id.is_empty()).then(|| (agent, id.to_string()))
}

/// The limits that `CEIBA_KEEP_GOING` names, written as `<tries>:<seconds>`.
pub fn keep_going(value: &str) -> Option<KeepGoing> {
    let (tries, seconds) = value.split_once(':')?;
    let keep = KeepGoing {
        tries: tries.parse().ok()?,
        seconds: seconds.parse().ok()?,
    };
    (keep.tries > 0 && keep.seconds > 0).then_some(keep)
}

/// How many stops of this turn the gate refuses: the tries of a session that keeps going, while its time is not over; one for every other session.
fn gate_tries(state: &FlowState, now: &str) -> u32 {
    let Some(keep) = state.keep_going else {
        return 1;
    };
    let parse = |at: &str| chrono::DateTime::parse_from_rfc3339(at).ok();
    let spent = state
        .turn_at
        .as_deref()
        .and_then(parse)
        .zip(parse(now))
        .map(|(started, now)| (now - started).num_seconds());
    match spent {
        Some(spent) if spent >= keep.seconds as i64 => 1,
        _ => keep.tries,
    }
}

/// The local time as text, to the second.
pub fn now() -> String {
    chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, false)
}

/// What a session is doing, as the list and the tabs show it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PaneState {
    #[default]
    Starting,
    Working,
    Idle,
    NeedsApproval,
    NoProof,
    Ended,
}

/// One stage of the flow of a session, for the screen.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageView {
    pub name: String,
    pub required: bool,
    pub met: bool,
    /// The record that proves the stage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proof: Option<Proof>,
}

/// One refused tool call or one refused stop.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refusal {
    pub rule: String,
    pub subject: String,
    pub at: String,
    /// The part of the call that decided it, or the proof that was missing at a refused stop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched: Option<String>,
    /// Where the rule is defined: the pack, the file and line, and the rule name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// The stage that was open when the call or the stop was refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<String>,
}

/// The usage limit that ended the last turn; `state` stays `idle` beside it, so an older Ceiba still reads the file.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LimitStatus {
    /// The error of the failed stop, such as `rate_limit`.
    pub error: String,
    /// The window that is full, such as `five_hour`.
    pub kind: Option<String>,
    /// When the limit resets, in UNIX seconds.
    pub resets_at: Option<i64>,
    /// The CLI continues the task by itself after the reset.
    pub auto: bool,
    /// The CLI said it will not continue by itself.
    pub manual: bool,
    /// The CLI said the limit has reset and waits for the user.
    pub reset_seen: bool,
    pub at: String,
}

/// The goal that a session told the user in its own words, as its `Goal:` line said it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GoalView {
    /// The line without `Goal:`, at most `GOAL_CHARS` characters.
    pub text: String,
    /// The turn of the session that wrote the line; the first turn is 1.
    pub turn: u32,
}

/// How far a session that keeps going is in this turn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct KeepView {
    /// The stops of this turn that Ceiba refused.
    pub used: u32,
    pub tries: u32,
    /// True when the turn ended without proof: the tries or the time were used up.
    pub stopped: bool,
}

/// The verdict of a verifier session, as the list shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VerdictView {
    /// The CLI that ran the proof again.
    pub by: String,
    pub passed: bool,
    pub at: String,
}

/// The file `run/<pane>/status.json`: what the hooks of one pane last reported.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PaneStatus {
    pub pane: String,
    pub cli: String,
    pub session_id: String,
    pub cwd: String,
    pub transcript_path: Option<String>,
    pub state: PaneState,
    pub flow: Option<String>,
    pub stage: Option<String>,
    /// The flow that `stage` belongs to, when several flows are on.
    pub stage_flow: Option<String>,
    pub stages: Vec<StageView>,
    pub waived: bool,
    pub refusals: u32,
    pub refusal_log: Vec<Refusal>,
    pub rules: String,
    /// True when the rules of now have an agent that this session did not load; only a new launch loads it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub rules_reopen: bool,
    pub rules_error: Option<String>,
    /// Which input `rules_error` came from: `guards`, `flows`, `router`, `rules`, `flow`, `event` or `internal`.
    pub rules_error_input: Option<String>,
    pub started_at: String,
    pub updated_at: String,
    /// Set when the last turn ended on a usage limit.
    pub limit: Option<LimitStatus>,
    /// What the CLI asks the user to approve, such as `git push`.
    pub asking: Option<String>,
    /// How the rules of the session were chosen, newest last.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub trace: Vec<Choice>,
    /// The tool call the pane ran last in this turn, such as `Bash cargo test --all`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doing: Option<String>,
    /// The newest goal line of the session; it is shown to the user and is no proof of a stage.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub goal: Option<GoalView>,
    /// What a verifier found, while no code edit came after it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verdict: Option<VerdictView>,
    /// True while the session waits for a verifier that the screen starts.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub verify_wanted: bool,
    /// Set for a session that goes on until its proof is there.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keep: Option<KeepView>,
}

/// A tool call as the list shows it: the tool, then the first line of the command or the file name, cut to one short line.
pub fn doing_of(call: &ToolCall) -> Option<String> {
    let subject = match (&call.command, call.paths.first(), &call.url) {
        (Some(command), _, _) => command.lines().next().unwrap_or("").to_string(),
        (None, Some(path), _) => Path::new(path)
            .file_name()
            .map_or(path.clone(), |name| name.to_string_lossy().into_owned()),
        (None, None, Some(url)) => url.clone(),
        _ => String::new(),
    };
    let text = excerpt(&format!("{} {subject}", call.native), SUBJECT_CHARS);
    (!text.is_empty()).then_some(text)
}

/// A short name of what a call does: the first two words of a command, or the tool and the file name.
pub fn ask_subject(call: &ToolCall) -> Option<String> {
    if let Some(command) = &call.command {
        let words: Vec<&str> = command.split_whitespace().take(2).collect();
        return (!words.is_empty()).then(|| words.join(" "));
    }
    if let Some(path) = call.paths.first() {
        let name = Path::new(path)
            .file_name()
            .map_or(path.clone(), |name| name.to_string_lossy().into_owned());
        return Some(format!("{} {name}", call.native).trim().to_string());
    }
    (!call.native.is_empty()).then(|| call.native.clone())
}

/// The usage limit of a failed stop: the limit record at the end of the transcript, or a last message that names a limit; `None` for another rate limit.
fn limit_of(
    error: &str,
    message: Option<&str>,
    transcript: Option<&str>,
    now: &str,
) -> Option<LimitStatus> {
    let hit = transcript.and_then(|path| crate::limit::scan_claude_file(Path::new(path)).hit);
    let named = message.filter(|text| crate::limit::is_limit_text(text));
    if hit.is_none() && named.is_none() {
        return None;
    }
    let at = chrono::DateTime::parse_from_rfc3339(now)
        .map(|at| at.with_timezone(&chrono::Utc))
        .unwrap_or_else(|_| chrono::Utc::now());
    let from_text = named.and_then(|text| crate::limit::reset_from_text(text, at));
    Some(LimitStatus {
        error: error.to_string(),
        kind: hit.as_ref().and_then(|hit| hit.kind.clone()),
        resets_at: hit.as_ref().and_then(|hit| hit.resets_at).or(from_text),
        auto: hit.as_ref().is_some_and(|hit| hit.auto),
        manual: false,
        reset_seen: false,
        at: now.to_string(),
    })
}

/// The quota notices of Claude Code that change the state of a pane.
const QUOTA_NOTICES: [&str; 3] = [
    "quota_auto_resume_fired",
    "quota_auto_resume_stale",
    "quota_auto_resume_disabled",
];

fn safe(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    cleaned.trim_start_matches('.').to_string()
}

/// The folder that holds what Ceiba keeps for one session across resumes.
pub fn session_dir(home: &Path, agent: Agent, session_id: &str) -> PathBuf {
    home.join("sessions")
        .join(agent.as_str())
        .join(safe(session_id))
}

/// The status file of a pane.
pub fn status_path(home: &Path, pane: &str) -> PathBuf {
    home.join("run").join(safe(pane)).join("status.json")
}

fn read_json<T: serde::de::DeserializeOwned + Default>(path: &Path) -> io::Result<T> {
    let named = |error: &dyn std::fmt::Display| format!("cannot read {}: {error}", path.display());
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, named(&error))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(T::default()),
        Err(error) => Err(io::Error::new(error.kind(), named(&error))),
    }
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> io::Result<()> {
    write_atomic(path, &serde_json::to_vec_pretty(value)?)
}

/// Reads the status file of a pane; a missing file is an empty status.
pub fn read_status(home: &Path, pane: &str) -> io::Result<PaneStatus> {
    read_json(&status_path(home, pane))
}

/// The copy of the last flow state Ceiba wrote for a session, next to `flow.json`.
const GOOD_FILE: &str = "flow.good.json";

/// The last flow state Ceiba wrote and the digest of the `flow.json` bytes it wrote with it.
#[derive(Debug, Serialize, Deserialize)]
struct Good {
    digest: String,
    state: FlowState,
}

fn flow_digest(bytes: &[u8]) -> String {
    snapshot::digest([("flow.json", bytes)])
}

/// Writes the flow state of a session and its last good copy; the copy goes first.
fn write_flow(dir: &Path, state: &FlowState) -> io::Result<()> {
    let bytes = serde_json::to_vec_pretty(state)?;
    let good = Good {
        digest: flow_digest(&bytes),
        state: state.clone(),
    };
    write_atomic(&dir.join(GOOD_FILE), &serde_json::to_vec(&good)?)?;
    write_atomic(&dir.join("flow.json"), &bytes)
}

fn read_bytes(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(io::Error::new(
            error.kind(),
            format!("cannot read {}: {error}", path.display()),
        )),
    }
}

/// What reading the flow state of a session found.
struct Checked {
    state: FlowState,
    /// What changed outside Ceiba, when something did.
    outside: Option<String>,
    /// The bytes of `flow.json` when they are not the last state Ceiba wrote.
    stray: Option<Vec<u8>>,
    /// True when the folder has a last good copy.
    copied: bool,
}

/// Reads `flow.json` and checks it against the last copy Ceiba wrote: a file that is missing, broken or different gives the copy back and says so.
fn check_flow(dir: &Path) -> io::Result<Checked> {
    let bytes = read_bytes(&dir.join("flow.json"))?;
    let good = read_bytes(&dir.join(GOOD_FILE))?;
    let parsed = bytes.as_deref().map(serde_json::from_slice::<FlowState>);
    let checked = |state: FlowState, outside: Option<&str>, copied: bool| Checked {
        state,
        outside: outside.map(|what| format!("the flow state changed outside Ceiba ({what})")),
        stray: outside.and(bytes.clone()),
        copied,
    };
    let Some(good) = good else {
        return Ok(match parsed {
            None => checked(FlowState::default(), None, false),
            Some(Ok(state)) => checked(state, None, false),
            Some(Err(_)) => checked(
                FlowState::default(),
                Some("flow.json did not parse and there is no copy to restore"),
                false,
            ),
        });
    };
    let Ok(good) = serde_json::from_slice::<Good>(&good) else {
        let state = parsed.and_then(Result::ok).unwrap_or_default();
        return Ok(checked(
            state,
            Some("the copy of flow.json did not parse"),
            true,
        ));
    };
    let what = match (&bytes, &parsed) {
        (Some(bytes), Some(Ok(state))) if flow_digest(bytes) == good.digest => {
            return Ok(checked(state.clone(), None, true));
        }
        (None, _) => "flow.json was deleted",
        (_, Some(Err(_))) => "flow.json did not parse",
        _ => "flow.json was written by something else",
    };
    Ok(checked(good.state, Some(what), true))
}

/// Reads what a session has shown so far, as Ceiba last wrote it; a state changed outside Ceiba reads as the last copy, held closed.
pub fn read_flow(home: &Path, agent: Agent, session_id: &str) -> io::Result<FlowState> {
    let dir = session_dir(home, agent, session_id);
    let mut checked = check_flow(&dir)?;
    if checked.outside.is_some() {
        std::thread::sleep(std::time::Duration::from_millis(20));
        checked = check_flow(&dir)?;
    }
    let mut state = checked.state;
    if let Some(outside) = checked.outside {
        state.held = Some(outside);
    }
    Ok(state)
}

/// Opens the gate of a session for good; the rules screen calls this, a model cannot.
pub fn waive(home: &Path, agent: Agent, session_id: &str) -> io::Result<()> {
    let dir = session_dir(home, agent, session_id);
    let _lock = lock_exclusive_within(&dir.join("flow.lock"), LOCK_WAIT)?;
    let (mut state, _) = load_flow(&dir)?;
    state.waive();
    write_flow(&dir, &state)
}

/// The flow state for a hook: a state changed outside Ceiba is restored from the last copy and held closed, and the changed file is kept aside; returns what happened in one line.
fn load_flow(dir: &Path) -> io::Result<(FlowState, Option<String>)> {
    let checked = check_flow(dir)?;
    let Some(outside) = checked.outside else {
        if !checked.copied && dir.join("flow.json").is_file() {
            write_flow(dir, &checked.state)?;
        }
        return Ok((checked.state, None));
    };
    let mut state = checked.state;
    state.held = Some(outside.clone());
    let kept = match &checked.stray {
        Some(bytes) => {
            let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S%.3f");
            let name = if serde_json::from_slice::<FlowState>(bytes).is_ok() {
                format!("flow.json.outside-{stamp}")
            } else {
                format!("flow.json.broken-{stamp}")
            };
            let kept = dir.join(name);
            write_atomic(&kept, bytes)?;
            format!("; it kept that file as {}", kept.display())
        }
        None => String::new(),
    };
    write_flow(dir, &state)?;
    let restored = if checked.copied {
        "restored the last state it wrote"
    } else {
        "started a new state"
    };
    Ok((
        state,
        Some(format!(
            "{outside}; Ceiba {restored}{kept}, and the gate stays closed until you open it with p, w"
        )),
    ))
}

/// The folder of the rules snapshot; an empty or relative `CEIBA_RULES` would read rules from the project folder, so it is an error.
fn rules_dir(ctx: &Context) -> Result<&Path, Failure> {
    if ctx.rules.is_absolute() {
        return Ok(&ctx.rules);
    }
    Err(Failure {
        input: Input::Rules,
        message: format!(
            "CEIBA_RULES is not an absolute path (`{}`); the hook does not read rules from the project folder",
            ctx.rules.display()
        ),
    })
}

/// The link of the pane when its pointer follows the packs; the session text names rule files through it.
fn rules_link(ctx: &Context) -> Option<PathBuf> {
    let pane = ctx.pane.as_deref()?;
    pointer::read(&ctx.home, pane)?.now?;
    Some(pointer::link(&ctx.home, pane))
}

/// The flows of the snapshot `dir`, which also know each playbook by its path through `link`.
fn read_flows(dir: &Path, link: Option<&Path>) -> io::Result<FlowSet> {
    let mut set = snapshot::read_flows(dir)?;
    if let Some(link) = link {
        let through: Vec<PlaybookRef> = set
            .playbooks
            .iter()
            .filter_map(|playbook| {
                let inside = Path::new(&playbook.path).strip_prefix(dir).ok()?;
                Some(PlaybookRef {
                    path: link.join(inside).to_string_lossy().into_owned(),
                    ..playbook.clone()
                })
            })
            .collect();
        set.playbooks.extend(through);
    }
    Ok(set)
}

/// A goal line that Ceiba asks for: the code file that the turn edited and what to tell the session.
struct GoalAsk {
    file: String,
    message: &'static str,
}

/// Keeps the goal line that Ceiba found in this turn for the status of the pane.
fn keep_goal(ctx: &Context, state: &mut FlowState, status: &mut PaneStatus, text: &str) {
    let text = excerpt(text, GOAL_CHARS);
    state.goal_found_this_turn = true;
    state.goal_pending = None;
    state.note_goal(&text, &ctx.now);
    status.goal = Some(GoalView {
        text,
        turn: state.turn,
    });
}

/// Reads the transcript of the event with `look`; a transcript that cannot be read is logged and asks for nothing.
fn read_goal<T>(
    ctx: &Context,
    event: &Event,
    look: impl FnOnce(&Path) -> io::Result<T>,
) -> Option<T> {
    let found = match event.transcript_path.as_deref() {
        Some(path) => look(Path::new(path)),
        None => Err(io::Error::other("the hook input has no transcript path")),
    };
    found
        .map_err(|error| {
            log_line(
                ctx,
                event_label(&event.what),
                &format!("warning: the goal line of the turn was not checked: {error}"),
            );
        })
        .ok()
}

/// Looks for the goal line of the turn at a tool call and says when Ceiba asks for one. A CLI whose transcript holds the text before a call is asked at the first code edit. A CLI whose transcript trails its hooks runs that edit, and is asked at the first later call at which the transcript holds the edit.
fn goal_at_call(
    ctx: &Context,
    event: &Event,
    flows: &FlowSet,
    call: &ToolCall,
    place: &Place,
    state: &mut FlowState,
    status: &mut PaneStatus,
) -> Option<GoalAsk> {
    if state.waived || state.goal_found_this_turn {
        return None;
    }
    if let Some(pending) = state.goal_pending.clone() {
        let look = |path: &Path| goal_before_call(ctx.agent, path, &pending.call);
        match read_goal(ctx, event, look) {
            Some(Lookup::Found(text)) => keep_goal(ctx, state, status, &text),
            Some(Lookup::NotYet) => {}
            Some(Lookup::Missing) => {
                state.goal_pending = None;
                state.goal_asked_this_turn = true;
                return Some(GoalAsk {
                    file: pending.file,
                    message: GOAL_AFTER_MESSAGE,
                });
            }
            None => state.goal_pending = None,
        }
        return None;
    }
    if state.goal_checks_this_turn >= GOAL_CHECKS {
        return None;
    }
    let file = flows.code_edit(call, place)?;
    state.goal_checks_this_turn += 1;
    let found = read_goal(ctx, event, |path| goal_of_turn(ctx.agent, path))?;
    if let Some(text) = found {
        keep_goal(ctx, state, status, &text);
        return None;
    }
    if cli(ctx.agent).transcript_trails_hooks() {
        state.goal_checks_this_turn = GOAL_CHECKS;
        state.goal_pending = event.call_id.clone().map(|call| GoalPending { call, file });
        return None;
    }
    if state.goal_checks_this_turn > 1 {
        return None;
    }
    state.goal_asked_this_turn = true;
    Some(GoalAsk {
        file,
        message: GOAL_MESSAGE,
    })
}

/// Looks for the goal line at the end of a turn, in the transcript and in the last text of the assistant: keeps a line that came after Ceiba asked, and asks when a code edit still waits for its check.
fn goal_at_stop(
    ctx: &Context,
    event: &Event,
    state: &mut FlowState,
    status: &mut PaneStatus,
) -> Option<GoalAsk> {
    let waits = state.goal_pending.is_some() || state.goal_asked_this_turn;
    if state.waived || state.goal_found_this_turn || !waits {
        return None;
    }
    let found = match event.last_message.as_deref().and_then(goal_in) {
        Some(text) => Some(text),
        None => read_goal(ctx, event, |path| goal_of_turn(ctx.agent, path)).flatten(),
    };
    if let Some(text) = found {
        keep_goal(ctx, state, status, &text);
        return None;
    }
    let pending = state.goal_pending.take()?;
    state.goal_asked_this_turn = true;
    Some(GoalAsk {
        file: pending.file,
        message: GOAL_STOP_MESSAGE,
    })
}

/// The refusal that asks for the goal line, kept in the status and the flow state like any other refusal.
fn refuse_for_goal(
    ctx: &Context,
    status: &mut PaneStatus,
    state: &mut FlowState,
    ask: GoalAsk,
    subject: &str,
) -> Verdict {
    let stage = status.stage.clone();
    state.goal_asked = Some(GoalAsked {
        turn: state.turn,
        at: ctx.now.clone(),
        before_edit: ask.message == GOAL_MESSAGE,
    });
    refuse(
        status,
        state,
        Refused {
            rule: GOAL_RULE.to_string(),
            subject: subject.to_string(),
            at: ctx.now.clone(),
            matched: Some(excerpt(&ask.file, MATCHED_CHARS)),
            source: None,
            stage,
        },
    );
    Verdict::Refuse {
        rule: GOAL_RULE.to_string(),
        message: ask.message.to_string(),
    }
}

/// A pull request before a verifier passed: true when Ceiba refuses the call one time in this turn and asks the screen for a verifier.
fn verify_missing(flows: &FlowSet, call: &ToolCall, state: &mut FlowState) -> bool {
    let passed = state.verdict_now().is_some_and(|verdict| verdict.passed);
    if state.waived || passed || state.last_edit_seq == 0 || state.verify_asked_this_turn {
        return false;
    }
    if !flows
        .groups_of_call(call)
        .iter()
        .any(|group| group == PR_GROUP)
    {
        return false;
    }
    state.verify_asked_this_turn = true;
    if state.verdict_now().is_none() {
        state.verify_wanted = Some(state.last_edit_seq);
    }
    true
}

/// The branch and the commit of the repository at `cwd`; two empty texts outside a repository or without `git`.
fn git_head(cwd: &str) -> (String, String) {
    let ask = |args: &[&str]| {
        std::process::Command::new("git")
            .arg("-C")
            .arg(cwd)
            .args(args)
            .stderr(std::process::Stdio::null())
            .output()
            .ok()
            .filter(|done| done.status.success())
            .map(|done| String::from_utf8_lossy(&done.stdout).trim().to_string())
            .unwrap_or_default()
    };
    (
        ask(&["rev-parse", "--abbrev-ref", "HEAD"]),
        ask(&["rev-parse", "HEAD"]),
    )
}

/// True when Ceiba typed the prompt: a verdict of the verifier, or the continue or catch-up prompt as `folder` has it now.
fn from_ceiba(prompt: &str, folder: &Path) -> bool {
    let prompt = prompt.trim();
    if prompt.starts_with("Ceiba: ") {
        return true;
    }
    [
        ("continue", crate::app::CONTINUE_PROMPT),
        ("catchup", crate::app::CATCHUP_PROMPT),
    ]
    .iter()
    .any(|(name, default)| {
        let text = fs::read_to_string(folder.join(format!("{name}.md")))
            .unwrap_or_else(|_| default.to_string());
        text.trim() == prompt
    })
}

/// Writes the verdict of this verifier session into the flow state of the session it verifies: passed when a command of every proving group of that session passed here.
fn write_verdict(
    ctx: &Context,
    source: &(Agent, String),
    own: &FlowState,
    cwd: &str,
) -> io::Result<()> {
    let dir = session_dir(&ctx.home, source.0, &source.1);
    let _lock = lock_exclusive_within(&dir.join("flow.lock"), ctx.lock_wait)?;
    let (mut state, _) = load_flow(&dir)?;
    let mut commands = Vec::new();
    let mut missing = Vec::new();
    for group in state.proving_groups() {
        match own.newest_of(&group) {
            Some((command, true)) => commands.push(command),
            _ => missing.push(group),
        }
    }
    let (branch, head) = git_head(cwd);
    state.verdict = Some(ceiba_rules::flow::Verdict {
        by: ctx.agent.as_str().to_string(),
        at: ctx.now.clone(),
        passed: missing.is_empty() && !commands.is_empty(),
        edit_seq: state.last_edit_seq,
        commands,
        missing,
        branch,
        head,
    });
    state.verify_wanted = None;
    write_flow(&dir, &state)
}

/// The lock of the status file of a pane; the hook holds it while it reads and writes the file.
fn status_lock(home: &Path, pane: &str) -> PathBuf {
    status_path(home, pane).with_file_name("status.lock")
}

fn refuse(status: &mut PaneStatus, state: &mut FlowState, refused: Refused) {
    let refused = Refused {
        subject: excerpt(&refused.subject, SUBJECT_CHARS),
        ..refused
    };
    state.note_refusal(refused.clone(), REFUSALS_KEPT);
    status.refusals += 1;
    status.refusal_log.push(Refusal {
        rule: refused.rule,
        subject: refused.subject,
        at: refused.at,
        matched: refused.matched,
        source: refused.source,
        stage: refused.stage,
    });
    if status.refusal_log.len() > REFUSALS_KEPT {
        let extra = status.refusal_log.len() - REFUSALS_KEPT;
        status.refusal_log.drain(..extra);
    }
}

fn show_flow(status: &mut PaneStatus, flows: &FlowSet, state: &FlowState) {
    status.waived = state.waived;
    status.verdict = state.verdict_now().map(|verdict| VerdictView {
        by: verdict.by.clone(),
        passed: verdict.passed,
        at: verdict.at.clone(),
    });
    status.verify_wanted =
        status.verdict.is_none() && state.verify_wanted == Some(state.last_edit_seq);
    status.keep = state.keep_going.map(|keep| KeepView {
        used: state.refused_this_turn.min(keep.tries),
        tries: keep.tries,
        stopped: state.no_proof,
    });
    status.trace = state.trace.clone();
    let active = flows.active(state);
    let names: Vec<&str> = active.iter().map(|flow| flow.name.as_str()).collect();
    status.flow = (!active.is_empty()).then(|| names.join(" + "));
    status.stage_flow = None;
    status.stage = None;
    status.stages.clear();
    let mut waited_for = false;
    for flow in active {
        let progress = flow.progress(state);
        if status.stage.is_none() {
            status.stage = progress.current().map(str::to_string);
            if status.stage.is_some() {
                status.stage_flow = Some(flow.name.clone());
                waited_for = progress
                    .stages
                    .iter()
                    .find(|stage| !stage.met)
                    .is_some_and(|stage| stage.due);
            }
        }
        status
            .stages
            .extend(progress.stages.into_iter().map(|stage| StageView {
                name: stage.name,
                required: stage.required,
                met: stage.met,
                proof: stage.proof,
            }));
    }
    for stage in flows.proof_stages(state) {
        // A proof stage that the gate waits for shows before a flow stage that it does not wait for.
        if stage.due && !waited_for {
            status.stage = Some(stage.name.clone());
            status.stage_flow = None;
            waited_for = true;
        }
        status.stages.push(StageView {
            name: stage.name,
            required: stage.required,
            met: stage.met,
            proof: stage.proof,
        });
    }
}

/// The flow, the stage and the stages that a saved flow state shows under `flows`, for a session that no pane runs.
pub fn saved_status(flows: &FlowSet, state: &FlowState) -> PaneStatus {
    let mut status = PaneStatus::default();
    show_flow(&mut status, flows, state);
    if state.no_proof {
        status.state = PaneState::NoProof;
    }
    status
}

/// Applies one event to the rules and to the files of the session, and says what to answer.
pub fn handle(ctx: &Context, event: &Event) -> io::Result<Verdict> {
    handle_checked(ctx, event).map_err(|failure| io::Error::other(failure.message))
}

/// Like `handle`, and says which input failed when it fails.
pub fn handle_checked(ctx: &Context, event: &Event) -> Result<Verdict, Failure> {
    if let What::Notification { kind } = &event.what {
        if !QUOTA_NOTICES.contains(&kind.as_str()) {
            return Ok(Verdict::Continue);
        }
    }
    let deadline = std::time::Instant::now() + ctx.budget;
    let place = Place {
        cwd: &event.cwd,
        home: ctx.user_home.as_deref(),
    };
    let mut read = Vec::new();
    let denial = match &event.what {
        What::PreToolUse(call) => {
            let home = ctx.home.to_string_lossy();
            match protect_home(call, &place, &home) {
                Some(denial) => Some(denial),
                None => {
                    let rows = snapshot::read_guards(rules_dir(ctx)?)
                        .map_err(Failure::on(Input::Guards))?;
                    let found =
                        Guards::new(rows)
                            .check(call, &place, deadline)
                            .map_err(|message| Failure {
                                input: Input::Guards,
                                message,
                            })?;
                    read.push(Input::Guards);
                    found
                }
            }
        }
        _ => None,
    };
    let wait = ctx
        .lock_wait
        .min(deadline.saturating_duration_since(std::time::Instant::now()));
    let dir = session_dir(&ctx.home, ctx.agent, &event.session_id);
    let _lock = lock_exclusive_within(&dir.join("flow.lock"), wait)?;
    let _status_lock = match &ctx.pane {
        Some(pane) => {
            match ceiba_core::private::create_dir_private(&ctx.home.join("run"))
                .and_then(|()| lock_exclusive_within(&status_lock(&ctx.home, pane), wait))
            {
                Ok(lock) => Some(lock),
                Err(error) => {
                    log_line(
                        ctx,
                        event_label(&event.what),
                        &format!("warning: the status of the pane is not written: {error}"),
                    );
                    None
                }
            }
        }
        None => None,
    };
    let status_file = ctx
        .pane
        .as_ref()
        .filter(|_| _status_lock.is_some())
        .map(|pane| status_path(&ctx.home, pane));
    let flow_file = dir.join("flow.json");
    let mut status = status_file
        .as_deref()
        .and_then(|path| read_json::<PaneStatus>(path).ok())
        .unwrap_or_default();
    let unwritten = !flow_file.is_file() && !dir.join(GOOD_FILE).is_file();
    let (mut state, mut outside) = load_flow(&dir)?;
    let recorded = status.refusals > 0 || status.stages.iter().any(|stage| stage.proof.is_some());
    if unwritten && status.session_id == event.session_id && recorded {
        let what = "the flow state changed outside Ceiba (flow.json and its copy were deleted)";
        state.held = Some(what.to_string());
        outside = Some(format!(
            "{what}; Ceiba started a new state, and the gate stays closed until you open it with p, w"
        ));
    }
    read.push(Input::Flow);
    let before = state.clone();
    if state.finish.is_none() {
        state.finish = ctx.finish.clone();
    }
    if state.keep_going.is_none() {
        state.keep_going = ctx.keep;
    }
    let finish = state.finish.clone();
    status.pane = ctx.pane.clone().unwrap_or_default();
    status.cli = ctx.agent.as_str().to_string();
    if status.session_id != event.session_id {
        status.goal = None;
    }
    status.session_id = event.session_id.clone();
    status.cwd = event.cwd.clone();
    status.transcript_path = event.transcript_path.clone();
    status.rules = ctx.rules.to_string_lossy().into_owned();
    status.updated_at = ctx.now.clone();
    if status.started_at.is_empty() {
        status.started_at = ctx.now.clone();
    }
    if !matches!(event.what, What::Notification { .. }) {
        status.limit = None;
        status.asking = None;
    }
    let link = rules_link(ctx);
    let flows = |read: &mut Vec<Input>| -> Result<FlowSet, Failure> {
        let mut set =
            read_flows(rules_dir(ctx)?, link.as_deref()).map_err(Failure::on(Input::Flows))?;
        if let Some(command) = &finish {
            set.with_finish(command);
        }
        read.push(Input::Flows);
        Ok(set)
    };
    let verdict = match &event.what {
        What::SessionStart { source } => {
            let resumed = ctx
                .resume_of
                .as_deref()
                .filter(|old| *old != event.session_id && !flow_file.is_file());
            if let Some(old) = resumed {
                state = read_flow(&ctx.home, ctx.agent, old)?;
            }
            if source != "compact" {
                status.state = PaneState::Idle;
                status.doing = None;
            }
            show_flow(&mut status, &flows(&mut read)?, &state);
            let router =
                snapshot::read_router(rules_dir(ctx)?).map_err(Failure::on(Input::Router))?;
            read.push(Input::Router);
            let router = match &link {
                Some(link) => pointer::through_link(&router, rules_dir(ctx)?, link),
                None => router,
            };
            if router.trim().is_empty() {
                Verdict::Continue
            } else {
                Verdict::Say(router)
            }
        }
        What::UserPromptSubmit => {
            let prompts = ceiba_core::prompts::default_prompts_dir();
            if event
                .prompt
                .as_deref()
                .is_some_and(|prompt| from_ceiba(prompt, &prompts))
            {
                state.ceiba_turn_started(&ctx.now);
            } else {
                state.turn_started(&ctx.now);
            }
            if let Some(prompt) = &event.prompt {
                state.prompted(prompt);
            }
            status.state = PaneState::Working;
            status.doing = None;
            let mut set = flows(&mut read)?;
            set.end_done(&mut state, &ctx.now);
            let mut note = None;
            // Rules change between two pieces of work: while a proof is due, the pane keeps the rules that asked for it.
            let due = state.held.is_some() || !set.due(&state).is_empty();
            if let (Some(pane), false) = (&ctx.pane, due) {
                match pointer::renew(&ctx.home, pane, ctx.agent, rules_dir(ctx)?) {
                    Ok(Some(renewed)) => {
                        set = read_flows(&renewed.dir, link.as_deref())
                            .map_err(Failure::on(Input::Flows))?;
                        if let Some(command) = &finish {
                            set.with_finish(command);
                        }
                        status.rules = renewed.dir.to_string_lossy().into_owned();
                        status.rules_reopen = renewed.reopen;
                        note = Some(renewed.note);
                    }
                    Ok(None) => {}
                    Err(error) => log_line(
                        ctx,
                        event_label(&event.what),
                        &format!("warning: the rules of the pane were not renewed: {error}"),
                    ),
                }
            }
            set.note_fallback(&mut state, "fallback_flow", None, &ctx.now);
            show_flow(&mut status, &set, &state);
            match note {
                Some(note) => Verdict::Say(note),
                None => Verdict::Continue,
            }
        }
        What::PreToolUse(call) => {
            status.state = PaneState::Working;
            let set = match &denial {
                Some(_) => None,
                None => Some(flows(&mut read)?),
            };
            let held = set
                .as_ref()
                .and_then(|set| set.hold_detail(&state, call, &place));
            if std::time::Instant::now() > deadline {
                return Err(Failure {
                    input: Input::Guards,
                    message: format!(
                        "the check of this call took more than {} s",
                        ctx.budget.as_secs_f32()
                    ),
                });
            }
            match (held, denial) {
                (Some(hold), _) => {
                    status.doing = None;
                    refuse(
                        &mut status,
                        &mut state,
                        Refused {
                            rule: hold.rule.clone(),
                            subject: "edit of a file that is not a document".to_string(),
                            at: ctx.now.clone(),
                            matched: Some(hold.matched),
                            source: Some(hold.source),
                            stage: Some(hold.stage),
                        },
                    );
                    Verdict::Refuse {
                        rule: hold.rule,
                        message: hold.message,
                    }
                }
                (None, Some(denial)) => {
                    status.doing = None;
                    let stage = status.stage.clone();
                    refuse(
                        &mut status,
                        &mut state,
                        Refused {
                            rule: denial.guard.clone(),
                            subject: denial.subject.clone(),
                            at: ctx.now.clone(),
                            matched: denial.matched.clone(),
                            source: Some(denial.source.clone()),
                            stage,
                        },
                    );
                    Verdict::Refuse {
                        message: denial.message(),
                        rule: denial.guard,
                    }
                }
                (None, None)
                    if ctx.verifies.is_some()
                        && set
                            .as_ref()
                            .is_some_and(|set| set.code_edit(call, &place).is_some()) =>
                {
                    status.doing = None;
                    let stage = status.stage.clone();
                    refuse(
                        &mut status,
                        &mut state,
                        Refused {
                            rule: VERIFIER_RULE.to_string(),
                            subject: "code edit in a verifier session".to_string(),
                            at: ctx.now.clone(),
                            matched: None,
                            source: None,
                            stage,
                        },
                    );
                    Verdict::Refuse {
                        rule: VERIFIER_RULE.to_string(),
                        message: VERIFIER_MESSAGE.to_string(),
                    }
                }
                (None, None)
                    if set
                        .as_ref()
                        .is_some_and(|set| verify_missing(set, call, &mut state)) =>
                {
                    status.doing = None;
                    let stage = status.stage.clone();
                    let failed = state.verdict_now().map(|verdict| {
                        format!(
                            "Ceiba: the verifier ({}) could not repeat the proof of this session: no command passed for {}. Find out why before you open the pull request. If you repeat this command in this turn, it runs. Ceiba asks for this one time in a turn.",
                            verdict.by,
                            verdict.missing.join(", ")
                        )
                    });
                    refuse(
                        &mut status,
                        &mut state,
                        Refused {
                            rule: VERIFY_RULE.to_string(),
                            subject: "pull request before a verifier passed".to_string(),
                            at: ctx.now.clone(),
                            matched: None,
                            source: None,
                            stage,
                        },
                    );
                    if let Some(set) = &set {
                        show_flow(&mut status, set, &state);
                    }
                    Verdict::Refuse {
                        rule: VERIFY_RULE.to_string(),
                        message: failed.unwrap_or_else(|| VERIFY_MESSAGE.to_string()),
                    }
                }
                (None, None) => {
                    let ask = set.as_ref().and_then(|set| {
                        goal_at_call(ctx, event, set, call, &place, &mut state, &mut status)
                    });
                    match ask {
                        Some(ask) => {
                            status.doing = None;
                            let subject = if ask.message == GOAL_MESSAGE {
                                "first code edit of the turn"
                            } else {
                                "tool call after the first code edit of the turn"
                            };
                            refuse_for_goal(ctx, &mut status, &mut state, ask, subject)
                        }
                        None => {
                            status.doing = doing_of(call);
                            Verdict::Continue
                        }
                    }
                }
            }
        }
        What::PostToolUse { call, outcome } => {
            status.state = PaneState::Working;
            let set = flows(&mut read)?;
            let since = state.next_seq.max(1);
            set.observe(&mut state, call, *outcome, &place, &ctx.now);
            if let Some(output) = &event.output {
                state.note_output(since, output);
            }
            if state.keep_going.is_some() {
                set.end_waiting(&mut state, &ctx.now);
            }
            show_flow(&mut status, &set, &state);
            Verdict::Continue
        }
        What::PermissionRequest(call) => {
            status.state = PaneState::NeedsApproval;
            status.asking = ask_subject(call);
            if let Some(doing) = doing_of(call) {
                status.doing = Some(doing);
            }
            Verdict::Continue
        }
        What::StopFailure { error, message } => {
            status.state = PaneState::Idle;
            if error == "rate_limit" {
                status.limit = limit_of(
                    error,
                    message.as_deref(),
                    event.transcript_path.as_deref(),
                    &ctx.now,
                );
            }
            Verdict::Continue
        }
        What::Notification { kind } => {
            match kind.as_str() {
                "quota_auto_resume_fired" => {
                    status.state = PaneState::Working;
                    status.limit = None;
                }
                "quota_auto_resume_stale" => {
                    if let Some(limit) = status.limit.as_mut() {
                        limit.reset_seen = true;
                        limit.auto = false;
                    }
                }
                _ => {
                    if let Some(limit) = status.limit.as_mut() {
                        limit.auto = false;
                        limit.manual = true;
                    }
                }
            }
            Verdict::Continue
        }
        What::Stop => {
            let set = flows(&mut read)?;
            let names: Vec<String> = set
                .active(&state)
                .iter()
                .map(|flow| flow.name.clone())
                .collect();
            let due = set.due(&state);
            let held = state.held.clone().filter(|_| !state.waived);
            let asked = goal_at_stop(ctx, event, &mut state, &mut status);
            let gate = match &asked {
                Some(_) => Gate::Open,
                None => {
                    let tries = gate_tries(&state, &ctx.now);
                    set.gate_until(&mut state, tries)
                }
            };
            show_flow(&mut status, &set, &state);
            match (names.join("+"), gate, asked) {
                (_, _, Some(ask)) => {
                    status.state = PaneState::Working;
                    refuse_for_goal(ctx, &mut status, &mut state, ask, "end of turn")
                }
                (name, Gate::Refuse(message), None) => {
                    status.state = PaneState::Working;
                    let rule = match name.as_str() {
                        "" => "flow:proof".to_string(),
                        name => format!("flow:{name}"),
                    };
                    let missing: Vec<String> = due
                        .iter()
                        .map(|(stage, _)| format!("{}: {}", stage.name, stage.missing.join(", ")))
                        .collect();
                    refuse(
                        &mut status,
                        &mut state,
                        Refused {
                            rule: rule.clone(),
                            subject: "end of turn".to_string(),
                            at: ctx.now.clone(),
                            matched: held
                                .or_else(|| (!missing.is_empty()).then(|| missing.join("; ")))
                                .map(|text| excerpt(&text, MATCHED_CHARS)),
                            source: due.first().map(|(_, source)| source.clone()),
                            stage: due.first().map(|(stage, _)| stage.name.clone()),
                        },
                    );
                    Verdict::Refuse { rule, message }
                }
                (_, Gate::NoProof(_), None) => {
                    status.state = PaneState::NoProof;
                    Verdict::Continue
                }
                (_, Gate::Open, None) => {
                    status.state = PaneState::Idle;
                    Verdict::Continue
                }
            }
        }
        What::SessionEnd => {
            status.state = PaneState::Ended;
            Verdict::Continue
        }
    };
    if state != before {
        write_flow(&dir, &state)?;
    }
    if let (What::Stop, Some(source)) = (&event.what, &ctx.verifies) {
        if let Err(error) = write_verdict(ctx, source, &state, &event.cwd) {
            log_line(
                ctx,
                event_label(&event.what),
                &format!("error: the verdict was not written: {error}"),
            );
        }
    }
    let marked = status.rules_error_input.clone();
    let clears = match marked.as_deref() {
        None => true,
        Some("event" | "internal") => true,
        Some("rules") => read
            .iter()
            .any(|input| matches!(input, Input::Guards | Input::Flows | Input::Router)),
        Some(input) => read.iter().any(|done| done.as_str() == input),
    };
    if clears && outside.is_none() {
        status.rules_error = None;
        status.rules_error_input = None;
    }
    let held = state.held.as_ref().filter(|_| !state.waived);
    if let Some(text) = outside.clone().or_else(|| {
        held.map(|held| format!("{held}; the gate stays closed until you open it with p, w"))
    }) {
        status.rules_error = Some(text);
        status.rules_error_input = Some(Input::Flow.as_str().to_string());
    }
    if let Some(path) = &status_file {
        if let Err(error) = write_json(path, &status) {
            log_line(
                ctx,
                event_label(&event.what),
                &format!("warning: cannot write the status of the pane: {error}"),
            );
        }
    }
    if let Some(message) = outside {
        if matches!(event.what, What::PreToolUse(_)) && verdict == Verdict::Continue {
            return Err(Failure {
                input: Input::Flow,
                message,
            });
        }
        log_line(ctx, event_label(&event.what), &format!("error: {message}"));
    }
    Ok(verdict)
}

/// The event name for the log.
fn event_label(what: &What) -> &'static str {
    match what {
        What::SessionStart { .. } => "SessionStart",
        What::UserPromptSubmit => "UserPromptSubmit",
        What::PreToolUse(_) => "PreToolUse",
        What::PostToolUse { .. } => "PostToolUse",
        What::PermissionRequest(_) => "PermissionRequest",
        What::Stop => "Stop",
        What::StopFailure { .. } => "StopFailure",
        What::Notification { .. } => "Notification",
        What::SessionEnd => "SessionEnd",
    }
}

/// Decodes the hook input of one event, applies it, and encodes the answer for the CLI.
pub fn run(ctx: &Context, event_name: &str, stdin: &[u8]) -> Result<Reply, String> {
    run_checked(ctx, event_name, stdin).map_err(|failure| failure.message)
}

/// Like `run`, and says which input failed when it fails.
fn run_checked(ctx: &Context, event_name: &str, stdin: &[u8]) -> Result<Reply, Failure> {
    let event = decode(ctx.agent, event_name, stdin).map_err(|message| Failure {
        input: Input::Event,
        message,
    })?;
    Ok(encode(&handle_checked(ctx, &event)?))
}

std::thread_local! {
    /// Where the last panic of this thread happened, as the panic hook of `ceiba hook` notes it.
    static PANIC_AT: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// A panic hook that prints nothing and keeps where the panic happened, for `guarded`.
pub fn quiet_panics() {
    std::panic::set_hook(Box::new(|info| {
        let at = info
            .location()
            .map(|location| format!("{}:{}", location.file(), location.line()));
        PANIC_AT.with(|cell| *cell.borrow_mut() = at);
    }));
}

/// The text of a panic: its message and, when the panic hook noted it, where it happened.
fn panic_text(payload: &(dyn std::any::Any + Send)) -> String {
    let message = payload
        .downcast_ref::<&str>()
        .map(|text| text.to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "a panic without a message".to_string());
    let at = PANIC_AT.with(|cell| cell.borrow_mut().take());
    match at {
        Some(at) => format!("internal error: {message} at {at}"),
        None => format!("internal error: {message}"),
    }
}

/// Runs `work` and turns a panic into an error that says what panicked.
pub fn guarded<T, E: From<String>>(work: impl FnOnce() -> Result<T, E>) -> Result<T, E> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)) {
        Ok(result) => result,
        Err(payload) => Err(E::from(panic_text(payload.as_ref()))),
    }
}

/// The answer that blocks a tool call the hook could not check.
pub fn cannot_check(message: &str) -> Reply {
    encode(&Verdict::Refuse {
        rule: FAILED_RULE.to_string(),
        message: format!(
            "Ceiba could not check this call: {message}. Fix the rules or restart the pane."
        ),
    })
}

/// Runs the whole of one hook call: a panic anywhere blocks `PreToolUse` and lets every other event go on, without touching any file.
pub fn shielded(event_name: &str, body: impl FnOnce() -> Reply) -> Reply {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(body)) {
        Ok(reply) => reply,
        Err(payload) if event_name == "PreToolUse" => {
            let text = panic_text(payload.as_ref());
            cannot_check(text.lines().next().unwrap_or("internal error"))
        }
        Err(_) => Reply::default(),
    }
}

/// The answer to a hook that failed: `PreToolUse` blocks the call the way a guard does, every other event lets the CLI go on.
pub fn failed(ctx: &Context, event_name: &str, message: &str) -> Reply {
    failed_on(
        ctx,
        event_name,
        &Failure {
            input: Input::Internal,
            message: message.to_string(),
        },
        None,
    )
}

/// Like `failed`, and marks the pane with the input that failed and, when the input named it, the session.
fn failed_on(ctx: &Context, event_name: &str, failure: &Failure, session: Option<&str>) -> Reply {
    let message = failure
        .message
        .lines()
        .next()
        .unwrap_or("")
        .trim_end_matches('.');
    mark(ctx, event_name, Some(failure.input), message, session);
    if event_name != "PreToolUse" {
        return Reply::default();
    }
    cannot_check(message)
}

/// Answers one hook call: an event Ceiba does not handle is skipped and logged, and a failure or a panic follows `failed`.
pub fn answer(ctx: &Context, event_name: &str, stdin: &[u8]) -> Reply {
    if !handles(event_name) {
        log_line(
            ctx,
            event_name,
            &format!("skipped: `{event_name}` is not an event that Ceiba handles"),
        );
        return Reply::default();
    }
    match guarded(|| run_checked(ctx, event_name, stdin)) {
        Ok(reply) => reply,
        Err(failure) => {
            let session = serde_json::from_slice::<serde_json::Value>(stdin)
                .ok()
                .and_then(|input| input.get("session_id")?.as_str().map(str::to_string))
                .filter(|id| !id.is_empty());
            failed_on(ctx, event_name, &failure, session.as_deref())
        }
    }
}

/// Appends the raw input of one event to the file that `CEIBA_HOOK_TRACE` names; off unless the user sets it.
pub fn trace(path: &Path, cli: &str, event_name: &str, stdin: &[u8]) {
    let input = serde_json::from_slice::<serde_json::Value>(stdin)
        .unwrap_or_else(|_| serde_json::Value::String(String::from_utf8_lossy(stdin).into_owned()));
    let line = serde_json::json!({ "cli": cli, "event": event_name, "input": input });
    if let Ok(mut file) = open_private(path, true) {
        let _ = writeln!(file, "{line}");
    }
}

/// Writes one line to `logs/hook.log`, keeping the log under its size limit.
fn log_line(ctx: &Context, event_name: &str, text: &str) {
    let path = ctx.home.join("logs").join("hook.log");
    if fs::metadata(&path).is_ok_and(|meta| meta.len() > LOG_LIMIT) {
        let _ = fs::rename(&path, path.with_extension("log.1"));
    }
    if let Ok(mut file) = open_private(&path, true) {
        let cli = ctx.agent.as_str();
        let _ = writeln!(file, "{} {cli} {event_name} {text}", ctx.now);
    }
}

/// Writes one line to `logs/hook.log` and marks the pane with the error until a later event reads the same input.
pub fn log_error(ctx: &Context, event_name: &str, message: &str) {
    mark(ctx, event_name, None, message, None);
}

/// Logs the error and marks the pane under its status lock; when another hook holds the lock past a short wait, only the log line is written.
fn mark(
    ctx: &Context,
    event_name: &str,
    input: Option<Input>,
    message: &str,
    session: Option<&str>,
) {
    log_line(ctx, event_name, &format!("error: {message}"));
    let Some(pane) = &ctx.pane else {
        return;
    };
    let wait = ctx.lock_wait.min(STATUS_LOCK_WAIT);
    let Ok(_lock) = lock_exclusive_within(&status_lock(&ctx.home, pane), wait) else {
        log_line(
            ctx,
            event_name,
            "warning: the status of the pane is busy, so it is not marked",
        );
        return;
    };
    if let Ok(mut status) = read_status(&ctx.home, pane) {
        if let (true, Some(session)) = (status.session_id.is_empty(), session) {
            status.session_id = session.to_string();
            status.cli = ctx.agent.as_str().to_string();
            status.pane = pane.clone();
        }
        status.rules_error = Some(message.to_string());
        status.rules_error_input = input.map(|input| input.as_str().to_string());
        status.updated_at = ctx.now.clone();
        let _ = write_json(&status_path(&ctx.home, pane), &status);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ceiba_rules::event::{Outcome, Tool, ToolCall};
    use ceiba_rules::layers::load;
    use std::time::Duration;

    struct Fixture {
        _dir: tempfile::TempDir,
        ctx: Context,
        playbook: String,
    }

    fn put(root: &Path, file: &str, text: &str) {
        let path = root.join(file);
        fs::create_dir_all(path.parent().expect("the file has a folder")).expect("folder");
        fs::write(path, text).expect("file");
    }

    fn fixture(agent: Agent) -> Fixture {
        fixture_with(agent, &[])
    }

    /// The fixture, with `files` added to its pack or put in place of its files.
    fn fixture_with(agent: Agent, files: &[(&str, &str)]) -> Fixture {
        let dir = tempfile::tempdir().expect("temp dir");
        let pack = dir.path().join("pack");
        put(&pack, "pack.toml", "name = \"test\"\n");
        put(&pack, "router.md", "ROUTER-TEXT\n");
        put(
            &pack,
            "playbooks/bug-fix.md",
            "---\nwhen: A bug.\nflow: bug-fix\n---\n# Fix\n",
        );
        put(&pack, "guards/git.toml", "[[guard]]\nname = \"no-force-push\"\ntool = \"shell\"\nprogram = \"git\"\nsubcommand = \"push\"\nflags_any = [\"--force\"]\nreason = \"Ask the user.\"\n");
        put(&pack, "flows/bug-fix.toml", "[[stage]]\nname = \"fix\"\nevidence = [{ kind = \"edit\" }]\n\n[[stage]]\nname = \"verify\"\nrequired = true\nevidence = [{ kind = \"command\", group = \"test\", result = \"passed\", after = \"last-edit\" }]\n");
        put(
            &pack,
            "flows/_commands.toml",
            "[group]\ntest = [\"cargo test\"]\n",
        );
        for (file, text) in files {
            put(&pack, file, text);
        }
        let home = dir.path().join("home");
        let built = snapshot::build(&load(&[pack]), &home.join("cache/rules")).expect("snapshot");
        let playbook = built.dir.join("playbooks/bug-fix.md");
        let ctx = Context {
            home,
            pane: Some("run-1".to_string()),
            rules: built.dir,
            agent,
            user_home: Some("/home/jane".to_string()),
            resume_of: None,
            verifies: None,
            finish: None,
            keep: None,
            now: "2026-11-21T10:00:00+09:00".to_string(),
            lock_wait: Duration::from_millis(300),
            budget: PRE_TOOL_BUDGET,
        };
        Fixture {
            _dir: dir,
            ctx,
            playbook: playbook.to_string_lossy().into_owned(),
        }
    }

    fn event(what: What) -> Event {
        Event {
            session_id: "session-1".to_string(),
            cwd: "/work/app".to_string(),
            transcript_path: None,
            what,
            prompt: None,
            call_id: None,
            last_message: None,
            output: None,
        }
    }

    fn post(call: ToolCall) -> What {
        What::PostToolUse {
            call,
            outcome: Outcome::Passed,
        }
    }

    fn status(fixture: &Fixture) -> PaneStatus {
        read_status(&fixture.ctx.home, "run-1").expect("status")
    }

    #[test]
    fn a_session_start_gives_the_router_and_writes_the_status_of_the_pane() {
        let f = fixture(Agent::Claude);
        let start = What::SessionStart {
            source: "startup".to_string(),
        };
        let Verdict::Say(text) = handle(&f.ctx, &event(start)).expect("handled") else {
            panic!("the router is the answer to a session start");
        };
        assert!(text.starts_with("ROUTER-TEXT\n"), "{text}");
        assert!(text.contains(&f.playbook), "{text}");
        let status = status(&f);
        assert_eq!(status.state, PaneState::Idle);
        assert_eq!(
            (status.cli.as_str(), status.session_id.as_str()),
            ("claude", "session-1")
        );
        assert_eq!(status.started_at, f.ctx.now);
        assert_eq!(status.flow, None);
    }

    #[test]
    fn a_guard_refuses_a_call_and_the_status_counts_it() {
        let f = fixture(Agent::Codex);
        let allowed = What::PreToolUse(ToolCall::shell("git push origin main"));
        assert_eq!(
            handle(&f.ctx, &event(allowed)).expect("handled"),
            Verdict::Continue
        );
        let refused = What::PreToolUse(ToolCall::shell("git push --force"));
        let Verdict::Refuse { rule, message } = handle(&f.ctx, &event(refused)).expect("handled")
        else {
            panic!("the guard refuses a force push");
        };
        assert_eq!(rule, "no-force-push");
        assert!(message.contains("git push --force") && message.contains("Ask the user."));
        let home_file = f.ctx.home.join("state.json");
        let inside = What::PreToolUse(ToolCall::file(Tool::Write, &home_file.to_string_lossy()));
        let Verdict::Refuse { rule, .. } = handle(&f.ctx, &event(inside)).expect("handled") else {
            panic!("the data folder is protected");
        };
        assert_eq!(rule, "ceiba-home");
        let status = status(&f);
        assert_eq!(status.refusals, 2);
        assert_eq!(status.refusal_log[0].rule, "no-force-push");
        assert_eq!(status.state, PaneState::Working);
        let kept = read_flow(&f.ctx.home, Agent::Codex, "session-1").expect("flow");
        let rules: Vec<&str> = kept
            .refused
            .iter()
            .map(|refusal| refusal.rule.as_str())
            .collect();
        assert_eq!(rules, ["no-force-push", "ceiba-home"]);
    }

    /// Makes the pane of the fixture follow its pack, as a launch does; returns the link of the pane.
    fn follow(f: &Fixture) -> PathBuf {
        let pack = f._dir.path().join("pack");
        let kept = pointer::Pointer {
            pid: std::process::id(),
            rules: f.ctx.rules.clone(),
            now: Some(f.ctx.rules.clone()),
            stamp: Some(pointer::stamp(&f.ctx.home, std::slice::from_ref(&pack))),
            packs: vec![pack],
            reopen: false,
        };
        pointer::write(&f.ctx.home, "run-1", &kept).expect("pointer");
        pointer::point(&f.ctx.home, "run-1", &f.ctx.rules).expect("link");
        pointer::link(&f.ctx.home, "run-1")
    }

    #[test]
    fn a_prompt_after_a_pack_change_moves_the_pane_to_the_rules_of_now_and_says_so() {
        let f = fixture(Agent::Claude);
        let link = follow(&f);
        let run = |ctx: &Context, what: What| handle(ctx, &event(what)).expect("handled");
        assert_eq!(run(&f.ctx, What::UserPromptSubmit), Verdict::Continue);
        put(&f._dir.path().join("pack"), "guards/git.toml", "[[guard]]\nname = \"no-rebase\"\ntool = \"shell\"\nprogram = \"git\"\nsubcommand = \"rebase\"\nreason = \"Ask the user.\"\n");
        let Verdict::Say(note) = run(&f.ctx, What::UserPromptSubmit) else {
            panic!("the session is told that its rules changed");
        };
        assert!(note.contains("Changed: guards."), "{note}");
        let now = pointer::current(&f.ctx.home, Some("run-1"), f.ctx.rules.clone());
        assert_ne!(now, f.ctx.rules);
        assert_eq!(status(&f).rules, now.to_string_lossy());
        assert_eq!(fs::read_link(&link).expect("link"), now);
        let later = Context {
            rules: now,
            ..f.ctx.clone()
        };
        let rebase = What::PreToolUse(ToolCall::shell("git rebase main"));
        assert!(matches!(run(&later, rebase), Verdict::Refuse { .. }));
        let push = What::PreToolUse(ToolCall::shell("git push --force"));
        assert_eq!(run(&later, push), Verdict::Continue);
    }

    #[test]
    fn a_pane_with_a_proof_still_due_keeps_its_rules_until_the_proof_is_there() {
        let f = fixture(Agent::Claude);
        follow(&f);
        let run = |what: What| handle(&f.ctx, &event(what)).expect("handled");
        run(What::UserPromptSubmit);
        run(post(ToolCall::file(Tool::Read, &f.playbook)));
        run(post(ToolCall::file(Tool::Edit, "src/lib.rs")));
        put(&f._dir.path().join("pack"), "router.md", "ROUTER-TWO\n");
        assert_eq!(run(What::UserPromptSubmit), Verdict::Continue);
        assert_eq!(status(&f).rules, f.ctx.rules.to_string_lossy());
        run(post(ToolCall::shell("cargo test")));
        let Verdict::Say(note) = run(What::UserPromptSubmit) else {
            panic!("the proof is there, so the pane takes the rules of now");
        };
        assert!(note.contains("ROUTER-TWO"), "{note}");
    }

    #[test]
    fn the_session_text_names_files_through_the_link_and_a_read_through_it_turns_the_flow_on() {
        let f = fixture(Agent::Codex);
        let link = follow(&f);
        let start = What::SessionStart {
            source: "startup".to_string(),
        };
        let Verdict::Say(text) = handle(&f.ctx, &event(start)).expect("handled") else {
            panic!("the router is the answer to a session start");
        };
        let through = link
            .join("playbooks/bug-fix.md")
            .to_string_lossy()
            .into_owned();
        assert!(text.contains(&through), "{text}");
        assert!(!text.contains(&f.playbook), "{text}");
        handle(&f.ctx, &event(What::UserPromptSubmit)).expect("handled");
        handle(&f.ctx, &event(post(ToolCall::file(Tool::Read, &through)))).expect("handled");
        assert_eq!(status(&f).flow.as_deref(), Some("bug-fix"));
    }

    #[test]
    fn a_flow_turns_on_refuses_one_stop_and_opens_after_a_passing_test() {
        let f = fixture(Agent::Claude);
        let run = |what: What| handle(&f.ctx, &event(what)).expect("handled");
        run(What::UserPromptSubmit);
        assert_eq!(run(What::Stop), Verdict::Continue);
        run(post(ToolCall::file(Tool::Read, &f.playbook)));
        assert_eq!(status(&f).flow.as_deref(), Some("bug-fix"));
        assert_eq!(status(&f).stage.as_deref(), Some("fix"));
        assert_eq!(run(What::Stop), Verdict::Continue);
        run(post(ToolCall::file(Tool::Edit, "src/lib.rs")));
        assert_eq!(status(&f).stage.as_deref(), Some("verify"));
        let Verdict::Refuse { rule, message } = run(What::Stop) else {
            panic!("an edit without a test cannot end the turn");
        };
        assert_eq!(rule, "flow:bug-fix");
        assert!(message.contains("stage `verify` has no proof"), "{message}");
        assert_eq!(status(&f).state, PaneState::Working);
        assert_eq!(run(What::Stop), Verdict::Continue);
        assert_eq!(status(&f).state, PaneState::NoProof);
        run(What::UserPromptSubmit);
        run(post(ToolCall::shell("cargo test")));
        assert_eq!(run(What::Stop), Verdict::Continue);
        let status = status(&f);
        assert_eq!(status.state, PaneState::Idle);
        assert_eq!(status.stage, None);
        assert!(status.stages.iter().all(|stage| stage.met));
        assert_eq!(status.refusals, 1);
    }

    #[test]
    fn the_user_can_open_the_gate_and_a_resume_keeps_the_proof() {
        let f = fixture(Agent::Claude);
        let run = |ctx: &Context, id: &str, what: What| {
            let mut event = event(what);
            event.session_id = id.to_string();
            handle(ctx, &event).expect("handled")
        };
        run(&f.ctx, "old", post(ToolCall::file(Tool::Read, &f.playbook)));
        run(
            &f.ctx,
            "old",
            post(ToolCall::file(Tool::Edit, "src/lib.rs")),
        );
        let mut resumed = f.ctx.clone();
        resumed.resume_of = Some("old".to_string());
        let start = What::SessionStart {
            source: "resume".to_string(),
        };
        run(&resumed, "new", start);
        let state = read_flow(&f.ctx.home, Agent::Claude, "new").expect("flow");
        assert_eq!(state.flow.as_deref(), Some("bug-fix"));
        assert!(
            state.last_edit_seq > 0,
            "the edit of the old session is kept"
        );
        assert!(matches!(
            run(&resumed, "new", What::Stop),
            Verdict::Refuse { .. }
        ));
        waive(&f.ctx.home, Agent::Claude, "new").expect("waived");
        run(&resumed, "new", What::UserPromptSubmit);
        assert_eq!(run(&resumed, "new", What::Stop), Verdict::Continue);
        assert!(status(&f).waived);
    }

    #[test]
    fn a_hook_that_cannot_read_its_rules_says_so_and_blocks_the_call() {
        let mut f = fixture(Agent::Claude);
        handle(&f.ctx, &event(What::UserPromptSubmit)).expect("handled");
        f.ctx.rules = f.ctx.home.join("cache/rules/missing");
        let input = br#"{"session_id":"session-1","cwd":"/work/app","tool_name":"Bash","tool_input":{"command":"git push --force"}}"#;
        let error = run(&f.ctx, "PreToolUse", input).expect_err("the rules are gone");
        log_error(&f.ctx, "PreToolUse", &error);
        let log = fs::read_to_string(f.ctx.home.join("logs/hook.log")).expect("log");
        assert!(log.contains("claude PreToolUse error:"), "{log}");
        assert!(status(&f).rules_error.is_some());
        let inside = format!(
            r#"{{"session_id":"session-1","cwd":"/work/app","tool_name":"Write","tool_input":{{"file_path":"{}/state.json"}}}}"#,
            f.ctx.home.display()
        );
        let reply =
            run(&f.ctx, "PreToolUse", inside.as_bytes()).expect("the home guard needs no rules");
        assert_eq!(reply.code, 2);
        let blocked = answer(&f.ctx, "PreToolUse", input);
        assert_eq!(blocked.code, 2);
        assert!(
            blocked.stderr.contains("cache/rules/missing"),
            "the reason names the missing file: {}",
            blocked.stderr
        );
    }

    /// The status file as a Ceiba build from before the limit state reads it.
    #[derive(Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum OlderState {
        Starting,
        Working,
        Idle,
        NeedsApproval,
        NoProof,
        Ended,
    }

    #[derive(Deserialize)]
    struct OlderStatus {
        state: OlderState,
        session_id: String,
        refusals: u32,
    }

    fn transcript(f: &Fixture, text: &str) -> String {
        let path = f.ctx.home.join("transcript.jsonl");
        fs::create_dir_all(&f.ctx.home).expect("home");
        fs::write(&path, text).expect("transcript");
        path.to_string_lossy().into_owned()
    }

    #[test]
    fn a_stop_on_the_usage_limit_ends_the_turn_with_the_reset_of_the_transcript() {
        let f = fixture(Agent::Claude);
        let path = transcript(
            &f,
            include_str!("../tests/fixtures/limit/claude_limit.jsonl"),
        );
        handle(&f.ctx, &event(What::UserPromptSubmit)).expect("handled");
        let mut failed = event(What::StopFailure {
            error: "rate_limit".to_string(),
            message: None,
        });
        failed.transcript_path = Some(path);
        assert_eq!(handle(&f.ctx, &failed).expect("handled"), Verdict::Continue);
        let status = status(&f);
        assert_eq!(status.state, PaneState::Idle);
        let limit = status.limit.clone().expect("a limit");
        assert_eq!(limit.resets_at, Some(1_795_493_400));
        assert_eq!(limit.kind.as_deref(), Some("five_hour"));
        assert!(limit.auto && !limit.manual && !limit.reset_seen);
        let bytes = fs::read(status_path(&f.ctx.home, "run-1")).expect("file");
        let older: OlderStatus = serde_json::from_slice(&bytes).expect("an older build reads it");
        assert!(matches!(older.state, OlderState::Idle));
        assert_eq!(
            (older.session_id.as_str(), older.refusals),
            ("session-1", 0)
        );
        let other = event(What::StopFailure {
            error: "server_error".to_string(),
            message: None,
        });
        handle(&f.ctx, &other).expect("handled");
        assert_eq!(
            (self::status(&f).state, self::status(&f).limit),
            (PaneState::Idle, None)
        );
    }

    /// A failed stop whose last message names the usage limit, with no transcript.
    fn limited() -> What {
        What::StopFailure {
            error: "rate_limit".to_string(),
            message: Some("You've hit your 5-hour limit · resets 1:10pm (Asia/Seoul)".to_string()),
        }
    }

    #[test]
    fn a_rate_limit_counts_as_a_usage_limit_only_when_the_record_or_the_text_says_so() {
        let f = fixture(Agent::Claude);
        let run = |what: What| handle(&f.ctx, &event(what)).expect("handled");
        run(What::StopFailure {
            error: "rate_limit".to_string(),
            message: Some("Request rate limited. Try again.".to_string()),
        });
        assert_eq!(
            (status(&f).state, status(&f).limit),
            (PaneState::Idle, None)
        );
        run(limited());
        let limit = status(&f).limit.expect("the text names the limit");
        let at = chrono::DateTime::parse_from_rfc3339(&f.ctx.now).expect("now");
        let resets = limit.resets_at.expect("a reset from the text");
        assert!(
            resets > at.timestamp() && resets - at.timestamp() < 86_400,
            "{resets}"
        );
    }

    #[test]
    fn quota_notices_resume_reset_or_stop_the_auto_continue_and_others_change_nothing() {
        let f = fixture(Agent::Claude);
        let run = |what: What| handle(&f.ctx, &event(what)).expect("handled");
        let notice = |kind: &str| What::Notification {
            kind: kind.to_string(),
        };
        run(limited());
        assert!(status(&f).limit.is_some());
        let before = fs::read(status_path(&f.ctx.home, "run-1")).expect("file");
        run(notice("permission_prompt"));
        assert_eq!(
            fs::read(status_path(&f.ctx.home, "run-1")).expect("file"),
            before,
            "a notice that changes no state leaves the file as it was"
        );
        run(notice("quota_auto_resume_disabled"));
        let limit = status(&f).limit.expect("limit");
        assert!(limit.manual && !limit.auto);
        run(notice("quota_auto_resume_stale"));
        assert!(status(&f).limit.expect("limit").reset_seen);
        run(notice("quota_auto_resume_fired"));
        assert_eq!(
            (status(&f).state, status(&f).limit),
            (PaneState::Working, None)
        );
        run(limited());
        run(What::UserPromptSubmit);
        assert_eq!(
            (status(&f).state, status(&f).limit),
            (PaneState::Working, None)
        );
    }

    #[test]
    fn a_permission_request_names_what_it_asks_and_the_next_event_clears_it() {
        let f = fixture(Agent::Claude);
        let run = |what: What| handle(&f.ctx, &event(what)).expect("handled");
        run(What::PermissionRequest(ToolCall::shell(
            "git push origin refund-retry",
        )));
        assert_eq!(status(&f).asking.as_deref(), Some("git push"));
        run(post(ToolCall::shell("git push origin refund-retry")));
        assert_eq!(status(&f).asking, None);
        let edit = ToolCall {
            native: "Edit".to_string(),
            ..ToolCall::file(Tool::Edit, "/work/app/src/session.rs")
        };
        assert_eq!(ask_subject(&edit).as_deref(), Some("Edit session.rs"));
        assert_eq!(ask_subject(&ToolCall::default()), None);
    }

    #[test]
    fn the_status_keeps_the_call_the_pane_runs_until_the_next_prompt() {
        let f = fixture(Agent::Claude);
        let run = |what: What| handle(&f.ctx, &event(what)).expect("handled");
        let bash = |command: &str| ToolCall {
            native: "Bash".to_string(),
            ..ToolCall::shell(command)
        };
        run(What::UserPromptSubmit);
        assert_eq!(status(&f).doing, None);
        run(What::PreToolUse(bash("cargo test --all\necho done")));
        assert_eq!(status(&f).doing.as_deref(), Some("Bash cargo test --all"));
        run(post(bash("cargo test --all")));
        assert_eq!(
            status(&f).doing.as_deref(),
            Some("Bash cargo test --all"),
            "the last call stays while the turn goes on"
        );
        run(What::PreToolUse(bash("git push --force origin main")));
        assert_eq!(
            status(&f).doing,
            None,
            "a refused call is not what the pane runs, and the older call is over"
        );
        run(What::PermissionRequest(bash(
            "git push origin refund-retry",
        )));
        assert_eq!(
            status(&f).doing.as_deref(),
            Some("Bash git push origin refund-retry")
        );
        run(What::UserPromptSubmit);
        assert_eq!(status(&f).doing, None);
        let edit = ToolCall {
            native: "Edit".to_string(),
            ..ToolCall::file(Tool::Edit, "/work/app/src/refund.rs")
        };
        assert_eq!(doing_of(&edit).as_deref(), Some("Edit refund.rs"));
        assert_eq!(doing_of(&ToolCall::default()), None);
        let long = bash(&"x".repeat(400));
        let cut = doing_of(&long).expect("a call");
        assert_eq!(cut.chars().count(), SUBJECT_CHARS);
        assert!(cut.ends_with('…'), "{cut}");
        assert_eq!(
            doing_of(&bash("cargo\ttest\r --all")).as_deref(),
            Some("Bash cargo test --all")
        );
    }

    /// A session that turned on bug-fix and edited a file: its Stop is refused until a test passes.
    fn edited(f: &Fixture) {
        let run = |what: What| handle(&f.ctx, &event(what)).expect("handled");
        run(What::UserPromptSubmit);
        run(post(ToolCall::file(Tool::Read, &f.playbook)));
        run(post(ToolCall::file(Tool::Edit, "src/lib.rs")));
    }

    fn flow_dir(f: &Fixture) -> PathBuf {
        session_dir(&f.ctx.home, f.ctx.agent, "session-1")
    }

    #[test]
    fn a_flow_file_changed_outside_ceiba_is_restored_and_the_gate_stays_closed() {
        for (case, change) in [
            ("hand-written waive", Some(&br#"{"waived":true}"#[..])),
            ("broken", Some(&b"{ broken"[..])),
            ("deleted", None),
        ] {
            let f = fixture(Agent::Claude);
            edited(&f);
            let flow = flow_dir(&f).join("flow.json");
            match change {
                Some(bytes) => fs::write(&flow, bytes).expect("changed"),
                None => fs::remove_file(&flow).expect("deleted"),
            }
            let shown = read_flow(&f.ctx.home, Agent::Claude, "session-1").expect("flow");
            assert!(
                shown.held.is_some() && !shown.waived && shown.last_edit_seq > 0,
                "{case}: the rules view and the list read the last copy, held"
            );
            let error = handle_checked(&f.ctx, &event(What::PreToolUse(ToolCall::shell("ls"))))
                .expect_err(case);
            assert!(
                error.message.contains("changed outside Ceiba")
                    && error.message.contains("restored"),
                "{case}: {}",
                error.message
            );
            let restored = read_flow(&f.ctx.home, Agent::Claude, "session-1").expect("flow");
            assert!(
                !restored.waived && restored.last_edit_seq > 0,
                "{case}: the last state Ceiba wrote, with its edit"
            );
            let run = |what: What| handle(&f.ctx, &event(what)).expect("handled");
            assert_eq!(
                run(What::PreToolUse(ToolCall::shell("ls"))),
                Verdict::Continue,
                "{case}: the next call works"
            );
            assert!(
                status(&f)
                    .rules_error
                    .is_some_and(|error| error.contains("changed outside Ceiba")),
                "{case}: the pane keeps the mark"
            );
            let Verdict::Refuse { message, .. } = run(What::Stop) else {
                panic!("{case}: the gate stays closed");
            };
            assert!(message.contains("rules view"), "{case}: {message}");
            run(What::UserPromptSubmit);
            run(post(ToolCall::shell("cargo test")));
            assert!(
                matches!(run(What::Stop), Verdict::Refuse { .. }),
                "{case}: proof does not open a gate held for an outside change"
            );
            waive(&f.ctx.home, Agent::Claude, "session-1").expect("the user opens it");
            run(What::UserPromptSubmit);
            assert_eq!(run(What::Stop), Verdict::Continue, "{case}");
            assert_eq!(
                status(&f).rules_error,
                None,
                "{case}: waived, the mark goes"
            );
        }
    }

    #[test]
    fn a_stop_right_after_an_outside_change_is_refused_too() {
        let f = fixture(Agent::Claude);
        edited(&f);
        fs::write(flow_dir(&f).join("flow.json"), br#"{"waived":true}"#).expect("changed");
        let input = br#"{"session_id":"session-1","cwd":"/work/app","hook_event_name":"Stop"}"#;
        let reply = answer(&f.ctx, "Stop", input);
        assert_eq!(reply.code, 2, "the end of the turn is refused: {reply:?}");
        assert!(reply.stderr.contains("rules view"), "{}", reply.stderr);
        assert!(status(&f)
            .rules_error
            .is_some_and(|error| error.contains("changed outside Ceiba")));
        let log = fs::read_to_string(f.ctx.home.join("logs/hook.log")).expect("log");
        assert!(log.contains("changed outside Ceiba"), "{log}");
    }

    #[test]
    fn a_broken_flow_file_without_a_copy_starts_over_with_the_gate_closed() {
        let f = fixture(Agent::Claude);
        let dir = flow_dir(&f);
        fs::create_dir_all(&dir).expect("folder");
        fs::write(dir.join("flow.json"), b"[1, 2").expect("corrupt");
        let run = |what: What| handle(&f.ctx, &event(what)).expect("handled");
        assert_eq!(
            run(What::UserPromptSubmit),
            Verdict::Continue,
            "the prompt goes on"
        );
        assert!(status(&f)
            .rules_error
            .is_some_and(|error| error.contains("no copy to restore")));
        assert!(
            matches!(run(What::Stop), Verdict::Refuse { .. }),
            "a new state does not open the gate"
        );
    }

    #[test]
    fn a_flow_file_from_before_the_copy_reads_as_it_is() {
        let f = fixture(Agent::Claude);
        let dir = flow_dir(&f);
        fs::create_dir_all(&dir).expect("folder");
        let older = FlowState {
            waived: true,
            ..FlowState::default()
        };
        fs::write(
            dir.join("flow.json"),
            serde_json::to_vec(&older).expect("json"),
        )
        .expect("older");
        let run = |what: What| handle(&f.ctx, &event(what)).expect("handled");
        run(What::UserPromptSubmit);
        assert!(
            read_flow(&f.ctx.home, Agent::Claude, "session-1")
                .expect("flow")
                .waived
        );
        assert_eq!(status(&f).rules_error, None);
        assert_eq!(run(What::Stop), Verdict::Continue);
        fs::write(dir.join("flow.json"), b"{}").expect("changed after the copy");
        run(What::UserPromptSubmit);
        assert!(
            status(&f)
                .rules_error
                .is_some_and(|error| error.contains("changed outside Ceiba")),
            "now it has a copy"
        );
        assert!(
            read_flow(&f.ctx.home, Agent::Claude, "session-1")
                .expect("flow")
                .waived
        );
    }

    #[test]
    fn a_status_folder_that_cannot_be_made_is_logged_and_the_call_goes_on() {
        let f = fixture(Agent::Claude);
        fs::create_dir_all(&f.ctx.home).expect("home");
        fs::write(f.ctx.home.join("run"), b"not a folder").expect("blocker");
        let verdict = handle(&f.ctx, &event(What::PreToolUse(ToolCall::shell("ls"))));
        assert_eq!(verdict.expect("handled"), Verdict::Continue);
        let log = fs::read_to_string(f.ctx.home.join("logs/hook.log")).expect("log");
        assert!(log.contains("status of the pane"), "{log}");
        let refused = handle(
            &f.ctx,
            &event(What::PreToolUse(ToolCall::shell("git push --force"))),
        );
        assert!(
            matches!(refused, Ok(Verdict::Refuse { .. })),
            "the guards still run"
        );
    }

    #[test]
    fn a_busy_status_lock_is_logged_and_the_call_goes_on() {
        let f = fixture(Agent::Claude);
        handle(&f.ctx, &event(What::UserPromptSubmit)).expect("handled");
        let held = lock_exclusive_within(&status_lock(&f.ctx.home, "run-1"), Duration::ZERO)
            .expect("lock");
        let verdict = handle(&f.ctx, &event(What::PreToolUse(ToolCall::shell("ls"))));
        assert_eq!(verdict.expect("handled"), Verdict::Continue);
        drop(held);
    }

    #[test]
    fn parallel_calls_of_one_session_do_not_wait_for_each_other_s_judge() {
        let dir = tempfile::tempdir().expect("temp dir");
        let pack = dir.path().join("pack");
        put(&pack, "pack.toml", "name = \"slow\"\n");
        put(
            &pack,
            "guards/slow.toml",
            "[[guard]]\nname = \"slow\"\ntool = \"shell\"\nprogram = \"deploy\"\nexec = [\"/bin/sh\", \"-c\", \"sleep 1; exit 0\"]\nreason = \"x\"\n",
        );
        let home = dir.path().join("home");
        let built = snapshot::build(&load(&[pack]), &home.join("cache/rules")).expect("snapshot");
        let ctx = Context {
            home,
            pane: Some("run-1".to_string()),
            rules: built.dir,
            agent: Agent::Claude,
            user_home: None,
            resume_of: None,
            verifies: None,
            finish: None,
            keep: None,
            now: "2026-11-21T10:00:00+09:00".to_string(),
            lock_wait: Duration::from_millis(300),
            budget: PRE_TOOL_BUDGET,
        };
        let call = Event {
            cwd: dir.path().to_string_lossy().into_owned(),
            ..event(What::PreToolUse(ToolCall::shell("deploy now")))
        };
        let results: Vec<Result<Verdict, Failure>> = std::thread::scope(|scope| {
            let calls: Vec<_> = (0..5)
                .map(|_| scope.spawn(|| handle_checked(&ctx, &call)))
                .collect();
            calls
                .into_iter()
                .map(|call| call.join().expect("thread"))
                .collect()
        });
        for result in results {
            assert_eq!(
                result.map_err(|failure| failure.message),
                Ok(Verdict::Continue)
            );
        }
    }

    #[test]
    fn a_first_event_that_fails_marks_the_status_with_its_session() {
        let mut f = fixture(Agent::Claude);
        f.ctx.rules = PathBuf::from("relative/rules");
        let input = br#"{"session_id":"session-1","cwd":"/work/app","tool_name":"Bash","tool_input":{"command":"ls"}}"#;
        let reply = answer(&f.ctx, "PreToolUse", input);
        assert_eq!(reply.code, 2);
        let status = status(&f);
        assert_eq!(
            (status.session_id.as_str(), status.cli.as_str()),
            ("session-1", "claude")
        );
        assert!(status
            .rules_error
            .is_some_and(|error| error.contains("CEIBA_RULES")));
    }

    #[test]
    fn a_status_file_from_an_older_build_reads_without_the_new_fields() {
        let older = br#"{"pane":"run-1","cli":"claude","session_id":"s","state":"working","refusals":3,"updated_at":"2026-11-24T08:48:41+09:00"}"#;
        let status: PaneStatus = serde_json::from_slice(older).expect("reads");
        assert_eq!(status.state, PaneState::Working);
        assert_eq!(
            (status.limit, status.asking, status.refusals),
            (None, None, 3)
        );
        assert_eq!(status.doing, None);
        assert_eq!(status.goal, None);
    }

    #[test]
    fn a_flow_file_from_an_older_build_reads_without_the_goal_fields() {
        let older = br#"{"flow":"bug-fix","refused_this_turn":1,"turn":4,"next_seq":9}"#;
        let state: FlowState = serde_json::from_slice(older).expect("reads");
        assert_eq!((state.turn, state.refused_this_turn), (4, 1));
        assert_eq!(
            (state.goal_checks_this_turn, state.goal_found_this_turn),
            (0, false)
        );
        assert_eq!(
            (state.goal_asked_this_turn, state.goal_pending.clone()),
            (false, None)
        );
        assert_eq!((state.goals.len(), state.goal_asked.clone()), (0, None));
        let written = serde_json::to_string(&state).expect("writes");
        assert!(!written.contains("goal"), "{written}");
    }

    const PROMPT_LINE: &str = r#"{"isSidechain":false,"type":"user","message":{"role":"user","content":"Fix the total."},"uuid":"u1"}"#;
    const GOAL_LINE: &str = r#"{"isSidechain":false,"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"I read the cart code.\n\nGoal: the total of an empty cart is 0 and no crash."}]},"uuid":"a1"}"#;
    const EDIT_LINE: &str = r#"{"isSidechain":false,"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_1","name":"Write","input":{"file_path":"/work/app/app.py"}}]},"uuid":"a2"}"#;
    const CODEX_START: &str =
        r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"t1"}}"#;
    const CODEX_GOAL: &str = r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Goal: the total of an empty cart is 0 and no crash."}]}}"#;
    const GOAL_TEXT: &str = "the total of an empty cart is 0 and no crash.";

    /// A fixture whose pack names code and documents and has the design flow, as the built-in pack does.
    fn goal_fixture(agent: Agent) -> Fixture {
        fixture_with(
            agent,
            &[
                ("flows/_commands.toml", "[group]\ntest = [\"cargo test\"]\n\n[paths]\ndocs = [\"docs/**\", \"*.md\"]\ncode = [\"*.py\", \"*.rs\"]\n"),
                ("flows/design.toml", "[[stage]]\nname = \"agreed\"\nrequired = true\nhold_code = true\nevidence = [{ kind = \"prompt\", after = \"flow-start\" }]\n"),
                ("playbooks/design.md", "---\nwhen: A design.\nflow: design\n---\n# Design\n"),
            ],
        )
    }

    /// Writes the transcript of the fixture session and returns an event of that session that names it; a tool event is the call `toolu_1`.
    fn said(f: &Fixture, lines: &[&str], what: What) -> Event {
        let path = f._dir.path().join("transcript.jsonl");
        fs::write(&path, lines.join("\n") + "\n").expect("transcript");
        Event {
            transcript_path: Some(path.to_string_lossy().into_owned()),
            call_id: Some("toolu_1".to_string()),
            ..event(what)
        }
    }

    /// Runs one event of the fixture session against a transcript with `lines`.
    fn step(f: &Fixture, lines: &[&str], what: What) -> Verdict {
        handle(&f.ctx, &said(f, lines, what)).expect("handled")
    }

    /// Ends the turn of the fixture session with `last` as the last text of the assistant.
    fn stop(f: &Fixture, lines: &[&str], last: &str) -> Verdict {
        let mut event = said(f, lines, What::Stop);
        event.last_message = Some(last.to_string());
        handle(&f.ctx, &event).expect("handled")
    }

    fn write_of(path: &str) -> What {
        What::PreToolUse(ToolCall::file(Tool::Write, path))
    }

    fn shell_of(line: &str) -> What {
        What::PreToolUse(ToolCall::shell(line))
    }

    fn flow_of(f: &Fixture) -> FlowState {
        read_flow(&f.ctx.home, f.ctx.agent, "session-1").expect("flow")
    }

    fn asks_for_goal(verdict: &Verdict, text: &str) -> bool {
        matches!(verdict, Verdict::Refuse { rule, message } if rule == GOAL_RULE && message == text)
    }

    #[test]
    fn the_first_code_edit_of_a_turn_without_a_goal_line_is_refused_one_time() {
        let f = goal_fixture(Agent::Codex);
        handle(&f.ctx, &event(What::UserPromptSubmit)).expect("handled");
        let first = step(&f, &[CODEX_START], write_of("app.py"));
        assert!(asks_for_goal(&first, GOAL_MESSAGE) && GOAL_MESSAGE.contains("Goal:"));
        let shown = status(&f);
        let refusal = shown.refusal_log.last().expect("the refusal");
        assert_eq!((shown.refusals, refusal.rule.as_str()), (1, GOAL_RULE));
        assert_eq!(refusal.matched.as_deref(), Some("/work/app/app.py"));
        assert_eq!((shown.goal, shown.doing), (None, None));
        assert_eq!(
            step(&f, &[CODEX_START], write_of("app.py")),
            Verdict::Continue
        );
        assert_eq!(
            step(&f, &[CODEX_START], write_of("lib.rs")),
            Verdict::Continue
        );
        assert_eq!(flow_of(&f).refused_this_turn, 0);
        let asked = flow_of(&f).goal_asked.expect("the ask");
        assert_eq!((asked.turn, asked.before_edit), (1, true));
        handle(&f.ctx, &event(What::UserPromptSubmit)).expect("handled");
        let next = step(&f, &[CODEX_START], shell_of("echo x > app.py"));
        assert!(asks_for_goal(&next, GOAL_MESSAGE));
        assert_eq!(status(&f).refusals, 2);
    }

    #[test]
    fn a_turn_with_a_goal_line_edits_code_at_once_and_the_status_keeps_the_line() {
        for agent in [Agent::Claude, Agent::Codex] {
            let f = goal_fixture(agent);
            let lines = match agent {
                Agent::Claude => [PROMPT_LINE, GOAL_LINE],
                Agent::Codex => [CODEX_START, CODEX_GOAL],
            };
            handle(&f.ctx, &event(What::UserPromptSubmit)).expect("handled");
            handle(&f.ctx, &event(What::UserPromptSubmit)).expect("handled");
            assert_eq!(
                step(&f, &lines, write_of("app.py")),
                Verdict::Continue,
                "{agent:?}"
            );
            let shown = status(&f);
            let goal = shown.goal.expect("the goal line");
            assert_eq!((goal.text.as_str(), goal.turn), (GOAL_TEXT, 2));
            assert_eq!(shown.refusals, 0);
            let kept = flow_of(&f);
            assert!(kept.goal_found_this_turn && kept.goal_pending.is_none());
            assert!(kept
                .evidence
                .iter()
                .all(|record| !record.summary.contains("Goal")));
            fs::remove_file(f._dir.path().join("transcript.jsonl")).expect("removed");
            let mut later = event(write_of("lib.rs"));
            later.transcript_path = Some(
                f._dir
                    .path()
                    .join("transcript.jsonl")
                    .to_string_lossy()
                    .into_owned(),
            );
            assert_eq!(handle(&f.ctx, &later).expect("handled"), Verdict::Continue);
            assert_eq!(
                handle(&f.ctx, &event(What::Stop)).expect("handled"),
                Verdict::Continue
            );
            assert!(
                !f.ctx.home.join("logs/hook.log").exists(),
                "the transcript is not read again"
            );
        }
    }

    #[test]
    fn a_goal_line_written_after_the_refusal_reaches_the_status_and_a_long_one_is_cut() {
        let f = goal_fixture(Agent::Codex);
        handle(&f.ctx, &event(What::UserPromptSubmit)).expect("handled");
        assert!(asks_for_goal(
            &step(&f, &[CODEX_START], write_of("app.py")),
            GOAL_MESSAGE
        ));
        let long = CODEX_GOAL.replace(
            &format!("Goal: {GOAL_TEXT}"),
            &format!("**Goal:** {}", "목표".repeat(150)),
        );
        assert_eq!(
            step(&f, &[CODEX_START, &long], write_of("app.py")),
            Verdict::Continue
        );
        let goal = status(&f).goal.expect("the goal line");
        assert_eq!((goal.text.chars().count(), goal.turn), (GOAL_CHARS, 1));
        assert!(goal.text.starts_with("목표") && goal.text.ends_with('…'));
        handle(&f.ctx, &event(What::UserPromptSubmit)).expect("handled");
        assert_eq!(
            status(&f).goal.map(|goal| goal.turn),
            Some(1),
            "the goal of the turn before stays with its turn"
        );
        let asked = goal_fixture(Agent::Codex);
        handle(&asked.ctx, &event(What::UserPromptSubmit)).expect("handled");
        assert!(asks_for_goal(
            &step(&asked, &[CODEX_START], write_of("app.py")),
            GOAL_MESSAGE
        ));
        assert_eq!(
            stop(
                &asked,
                &[CODEX_START],
                &format!("Goal: {GOAL_TEXT}\n\nDone.")
            ),
            Verdict::Continue
        );
        assert_eq!(
            status(&asked).goal.map(|goal| goal.text),
            Some(GOAL_TEXT.to_string())
        );
    }

    #[test]
    fn a_document_another_file_and_a_file_outside_the_session_folder_need_no_goal_line() {
        for agent in [Agent::Claude, Agent::Codex] {
            let f = goal_fixture(agent);
            handle(&f.ctx, &event(What::UserPromptSubmit)).expect("handled");
            let calls = [
                write_of("page.html"),
                write_of("docs/design.md"),
                write_of("/elsewhere/app.py"),
                shell_of("echo x > notes.md"),
                shell_of("cargo test"),
            ];
            for call in calls {
                assert_eq!(
                    step(&f, &[CODEX_START, PROMPT_LINE], call.clone()),
                    Verdict::Continue,
                    "{call:?}"
                );
            }
            let kept = flow_of(&f);
            assert_eq!((kept.goal_checks_this_turn, kept.goal_pending), (0, None));
            assert_eq!(
                stop(&f, &[CODEX_START, PROMPT_LINE], "Done."),
                Verdict::Continue
            );
            assert_eq!(status(&f).refusals, 0);
        }
    }

    #[test]
    fn the_gate_still_refuses_one_time_after_the_goal_check_refused() {
        let f = goal_fixture(Agent::Codex);
        handle(&f.ctx, &event(What::UserPromptSubmit)).expect("handled");
        handle(
            &f.ctx,
            &event(post(ToolCall::file(Tool::Read, &f.playbook))),
        )
        .expect("handled");
        assert!(asks_for_goal(
            &step(&f, &[CODEX_START], write_of("app.py")),
            GOAL_MESSAGE
        ));
        handle(&f.ctx, &event(post(ToolCall::file(Tool::Write, "app.py")))).expect("handled");
        let ended = stop(&f, &[CODEX_START], "Done.");
        assert!(matches!(ended, Verdict::Refuse { rule, .. } if rule == "flow:bug-fix"));
        assert_eq!(stop(&f, &[CODEX_START], "Done."), Verdict::Continue);
        assert_eq!(status(&f).state, PaneState::NoProof);
    }

    #[test]
    fn a_design_that_waits_for_the_user_refuses_before_the_goal_check() {
        for agent in [Agent::Claude, Agent::Codex] {
            let f = goal_fixture(agent);
            handle(&f.ctx, &event(What::UserPromptSubmit)).expect("handled");
            let design = f.playbook.replace("bug-fix.md", "design.md");
            handle(&f.ctx, &event(post(ToolCall::file(Tool::Read, &design)))).expect("handled");
            let held = step(&f, &[CODEX_START, PROMPT_LINE], write_of("app.py"));
            let Verdict::Refuse { rule, message } = held else {
                panic!("the design holds the edit");
            };
            assert_eq!(rule, "flow:design");
            assert!(message.contains("wait for stage `agreed`"), "{message}");
            let denied = step(
                &f,
                &[CODEX_START, PROMPT_LINE],
                shell_of("git push --force > app.py"),
            );
            assert!(matches!(denied, Verdict::Refuse { rule, .. } if rule == "no-force-push"));
            let kept = flow_of(&f);
            assert_eq!((kept.goal_checks_this_turn, kept.goal_pending), (0, None));
        }
    }

    #[test]
    fn a_waived_session_and_a_transcript_that_cannot_be_read_are_not_refused() {
        for agent in [Agent::Claude, Agent::Codex] {
            let f = goal_fixture(agent);
            handle(&f.ctx, &event(What::UserPromptSubmit)).expect("handled");
            let mut missing = event(write_of("app.py"));
            missing.transcript_path = Some("/nonexistent/ceiba/transcript.jsonl".to_string());
            missing.call_id = Some("toolu_1".to_string());
            assert_eq!(
                handle(&f.ctx, &missing).expect("handled"),
                Verdict::Continue
            );
            assert_eq!(
                handle(&f.ctx, &event(write_of("app.py"))).expect("handled"),
                Verdict::Continue
            );
            assert_eq!(
                handle(&f.ctx, &event(What::Stop)).expect("handled"),
                Verdict::Continue
            );
            let log = fs::read_to_string(f.ctx.home.join("logs/hook.log")).expect("the log");
            assert_eq!(
                log.matches("the goal line of the turn was not checked")
                    .count(),
                2,
                "{log}"
            );
            assert!(
                log.contains("the hook input has no transcript path"),
                "{log}"
            );
            assert_eq!(status(&f).refusals, 0);
            handle(&f.ctx, &event(What::UserPromptSubmit)).expect("handled");
            waive(&f.ctx.home, agent, "session-1").expect("the user opens the gate");
            let lines = [CODEX_START, PROMPT_LINE, EDIT_LINE];
            assert_eq!(step(&f, &lines, write_of("app.py")), Verdict::Continue);
            assert_eq!(step(&f, &lines, shell_of("cargo test")), Verdict::Continue);
            assert_eq!(stop(&f, &lines, "Done."), Verdict::Continue);
            let kept = flow_of(&f);
            assert_eq!((kept.goal_checks_this_turn, kept.goal_pending), (0, None));
        }
    }

    #[test]
    fn a_pull_request_waits_for_a_verifier_whose_commands_make_the_verdict() {
        let commands = "[group]\ntest = [\"cargo test\"]\npr = [\"gh pr create\"]\n";
        let f = fixture_with(Agent::Claude, &[("flows/_commands.toml", commands)]);
        let run = |what: What| handle(&f.ctx, &event(what)).expect("handled");
        let open_pr = || What::PreToolUse(ToolCall::shell("gh pr create --fill"));
        run(What::UserPromptSubmit);
        assert_eq!(
            run(open_pr()),
            Verdict::Continue,
            "no code edit, no verifier"
        );
        run(post(ToolCall::file(Tool::Edit, "src/lib.rs")));
        run(post(ToolCall::shell("cargo test --all")));
        let asked = run(open_pr());
        assert!(
            matches!(&asked, Verdict::Refuse { rule, message } if rule == VERIFY_RULE && message == VERIFY_MESSAGE)
        );
        assert!(status(&f).verify_wanted);
        assert_eq!(run(open_pr()), Verdict::Continue, "one refusal in a turn");

        let verifier = Context {
            pane: Some("run-2".to_string()),
            agent: Agent::Codex,
            verifies: verified_session("claude:session-1"),
            ..f.ctx.clone()
        };
        let verify = |what: What| {
            let event = Event {
                session_id: "verifier-1".to_string(),
                ..event(what)
            };
            handle(&verifier, &event).expect("handled")
        };
        verify(What::UserPromptSubmit);
        let edit = verify(What::PreToolUse(ToolCall::file(Tool::Write, "src/lib.rs")));
        assert!(matches!(edit, Verdict::Refuse { rule, .. } if rule == VERIFIER_RULE));
        assert_eq!(verify(What::Stop), Verdict::Continue);
        let failed = read_flow(&f.ctx.home, Agent::Claude, "session-1").expect("flow");
        let verdict = failed.verdict.expect("a verdict");
        assert_eq!(
            (verdict.passed, verdict.missing, failed.verify_wanted),
            (false, vec!["test".to_string()], None)
        );
        run(What::UserPromptSubmit);
        let shown = status(&f);
        assert_eq!(
            shown.verdict.map(|verdict| (verdict.by, verdict.passed)),
            Some(("codex".to_string(), false))
        );
        assert!(!shown.verify_wanted);
        let Verdict::Refuse { message, .. } = run(open_pr()) else {
            panic!("a failed verdict refuses the pull request one time");
        };
        assert!(
            message.contains("the verifier (codex) could not repeat the proof")
                && message.contains("test"),
            "{message}"
        );

        verify(What::UserPromptSubmit);
        verify(post(ToolCall::shell("cargo test --all")));
        verify(What::Stop);
        run(What::UserPromptSubmit);
        let shown = status(&f);
        assert_eq!(shown.verdict.map(|verdict| verdict.passed), Some(true));
        let kept = read_flow(&f.ctx.home, Agent::Claude, "session-1").expect("flow");
        assert_eq!(
            kept.verdict.expect("a verdict").commands,
            ["cargo test --all"]
        );
        assert_eq!(
            run(open_pr()),
            Verdict::Continue,
            "verified, so the pull request opens"
        );

        run(post(ToolCall::file(Tool::Edit, "src/lib.rs")));
        assert_eq!(status(&f).verdict, None, "a later edit ends the verdict");
        assert!(matches!(run(open_pr()), Verdict::Refuse { rule, .. } if rule == VERIFY_RULE));
        assert!(status(&f).verify_wanted);
        assert_eq!(verified_session("codex:"), None);
        assert_eq!(verified_session("other:abc"), None);
    }

    #[test]
    fn a_finish_condition_and_keep_going_of_the_launch_hold_for_the_session() {
        let base = fixture(Agent::Claude);
        let ctx = Context {
            finish: Some("make check".to_string()),
            keep: keep_going("3:600"),
            ..base.ctx.clone()
        };
        let at = |now: &str, what: What| {
            let ctx = Context {
                now: now.to_string(),
                ..ctx.clone()
            };
            handle(&ctx, &event(what)).expect("handled")
        };
        let start = "2026-11-21T10:00:00+09:00";
        at(start, What::UserPromptSubmit);
        at(start, post(ToolCall::file(Tool::Write, "page.html")));
        let shown = status(&base);
        assert_eq!(shown.stage.as_deref(), Some("finish"));
        assert_eq!(
            shown.keep,
            Some(KeepView {
                used: 0,
                tries: 3,
                stopped: false
            })
        );
        for used in 1..=3 {
            let Verdict::Refuse { message, .. } = at(start, What::Stop) else {
                panic!("stop {used} is refused");
            };
            assert!(message.contains("such as `make check`"), "{message}");
            assert_eq!(status(&base).keep.map(|keep| keep.used), Some(used));
        }
        assert_eq!(
            at(start, What::Stop),
            Verdict::Continue,
            "the tries are used up"
        );
        let shown = status(&base);
        assert_eq!(shown.state, PaneState::NoProof);
        assert_eq!(
            shown.keep,
            Some(KeepView {
                used: 3,
                tries: 3,
                stopped: true
            })
        );

        at(start, What::UserPromptSubmit);
        let late = "2026-11-21T10:10:00+09:00";
        assert!(matches!(at(late, What::Stop), Verdict::Refuse { .. }));
        assert_eq!(
            at(late, What::Stop),
            Verdict::Continue,
            "after its time a turn is refused one time"
        );

        at(late, What::UserPromptSubmit);
        at(late, post(ToolCall::shell("make check")));
        assert_eq!(at(late, What::Stop), Verdict::Continue);
        assert_eq!(status(&base).state, PaneState::Idle);
        let kept = read_flow(&base.ctx.home, Agent::Claude, "session-1").expect("flow");
        assert_eq!(kept.finish.as_deref(), Some("make check"));
        let resumed = handle(&base.ctx, &event(What::UserPromptSubmit));
        assert!(resumed.is_ok());
        handle(
            &base.ctx,
            &event(post(ToolCall::file(Tool::Write, "page.html"))),
        )
        .expect("handled");
        assert_eq!(
            status(&base).stage.as_deref(),
            Some("finish"),
            "a pane without the variables keeps the condition of the session"
        );
        assert_eq!(keep_going("0:10"), None);
        assert_eq!(keep_going("five"), None);
    }

    #[test]
    fn a_session_that_keeps_going_leaves_a_flow_that_waits_for_the_user() {
        let base = goal_fixture(Agent::Codex);
        let ctx = Context {
            keep: keep_going("5:7200"),
            ..base.ctx.clone()
        };
        let design = base.playbook.replace("bug-fix.md", "design.md");
        handle(&ctx, &event(What::UserPromptSubmit)).expect("handled");
        handle(&ctx, &event(post(ToolCall::file(Tool::Read, &design)))).expect("handled");
        assert_eq!(status(&base).flow, None);
        let edit = step(&base, &[CODEX_START, CODEX_GOAL], write_of("app.py"));
        assert_eq!(edit, Verdict::Continue, "no design holds the edit");
        let plain = goal_fixture(Agent::Codex);
        let design = plain.playbook.replace("bug-fix.md", "design.md");
        handle(&plain.ctx, &event(What::UserPromptSubmit)).expect("handled");
        handle(
            &plain.ctx,
            &event(post(ToolCall::file(Tool::Read, &design))),
        )
        .expect("handled");
        assert_eq!(status(&plain).flow.as_deref(), Some("design"));
    }

    #[test]
    fn a_proof_stage_the_gate_waits_for_shows_before_a_flow_stage_it_does_not_wait_for() {
        let commands = "[group]\ntest = [\"cargo test\"]\nterraform = [\"terraform fmt\"]\n\n[paths]\ncode = [\"*.rs\"]\n\n[[proof]]\npaths = [\"*.tf\"]\ngroup = \"terraform\"\n";
        let f = fixture_with(
            Agent::Claude,
            &[
                (
                    "pack.toml",
                    "name = \"test\"\nfallback_flow = \"bug-fix\"\n",
                ),
                ("flows/_commands.toml", commands),
            ],
        );
        let run = |what: What| handle(&f.ctx, &event(what)).expect("handled");
        run(What::UserPromptSubmit);
        run(post(ToolCall::file(Tool::Write, "main.tf")));
        let shown = status(&f);
        assert_eq!(
            (
                shown.flow.as_deref(),
                shown.stage.as_deref(),
                shown.stage_flow
            ),
            (Some("bug-fix"), Some("terraform"), None)
        );
        run(post(ToolCall::file(Tool::Edit, "src/lib.rs")));
        let shown = status(&f);
        assert_eq!(
            (shown.stage.as_deref(), shown.stage_flow.as_deref()),
            (Some("verify"), Some("bug-fix")),
            "a flow stage the gate waits for keeps its place"
        );
    }

    #[test]
    fn a_command_of_a_group_keeps_the_last_line_it_printed() {
        let f = fixture(Agent::Claude);
        handle(&f.ctx, &event(What::UserPromptSubmit)).expect("handled");
        let mut test = event(post(ToolCall::shell("cargo test --all")));
        test.output = Some(format!(
            "running 3 tests\ntest result: ok. 3 passed; {}\n\n",
            "0 failed; ".repeat(30)
        ));
        handle(&f.ctx, &test).expect("handled");
        let mut other = event(post(ToolCall::shell("ls")));
        other.output = Some("Cargo.toml".to_string());
        handle(&f.ctx, &other).expect("handled");
        let kept = read_flow(&f.ctx.home, Agent::Claude, "session-1").expect("flow");
        let command = kept
            .evidence
            .iter()
            .find(|record| record.kind == ceiba_rules::flow::Kind::Command)
            .expect("the test command");
        let tail = command.tail.as_deref().expect("its last line");
        assert!(
            tail.starts_with("test result: ok. 3 passed;") && tail.ends_with('…'),
            "{tail}"
        );
        assert_eq!(tail.chars().count(), ceiba_rules::flow::TAIL_CHARS);
        assert_eq!(
            kept.evidence
                .iter()
                .filter(|record| record.tail.is_some())
                .count(),
            1
        );
    }

    #[test]
    fn a_file_of_the_proof_table_is_a_stage_of_the_pane_until_its_command_passes() {
        let commands = "[group]\ntest = [\"cargo test\"]\nterraform = [\"terraform fmt\"]\n\n[paths]\ncode = [\"*.rs\"]\n\n[[proof]]\npaths = [\"*.tf\"]\ngroup = \"terraform\"\n";
        let f = fixture_with(Agent::Claude, &[("flows/_commands.toml", commands)]);
        let run = |what: What| handle(&f.ctx, &event(what)).expect("handled");
        run(What::UserPromptSubmit);
        assert_eq!(run(write_of("infra/main.tf")), Verdict::Continue);
        run(post(ToolCall::file(Tool::Write, "infra/main.tf")));
        let shown = status(&f);
        assert_eq!(
            (shown.flow, shown.stage.as_deref()),
            (None, Some("terraform"))
        );
        assert_eq!(
            shown
                .stages
                .iter()
                .map(|stage| (stage.name.as_str(), stage.required, stage.met))
                .collect::<Vec<_>>(),
            [("terraform", true, false)]
        );
        let Verdict::Refuse { rule, message } = run(What::Stop) else {
            panic!("the Terraform file has no proof");
        };
        assert_eq!(rule, "flow:proof");
        assert!(
            message.contains("a `terraform` command that passed after the last edit"),
            "{message}"
        );
        let refusal = status(&f).refusal_log.last().cloned().expect("the refusal");
        assert_eq!(
            refusal.source.as_deref(),
            Some("flows/_commands.toml proof `terraform`")
        );
        assert_eq!(refusal.stage.as_deref(), Some("terraform"));
        run(post(ToolCall::shell("terraform fmt -check")));
        assert_eq!(run(What::Stop), Verdict::Continue);
        let shown = status(&f);
        assert_eq!((shown.state, shown.stage), (PaneState::Idle, None));
        assert!(shown.stages[0].met && shown.stages[0].proof.is_some());
    }

    #[test]
    fn claude_code_runs_the_first_code_edit_and_is_asked_once_the_transcript_holds_it() {
        let f = goal_fixture(Agent::Claude);
        handle(&f.ctx, &event(What::UserPromptSubmit)).expect("handled");
        assert_eq!(
            step(&f, &[PROMPT_LINE], write_of("app.py")),
            Verdict::Continue
        );
        let pending = flow_of(&f)
            .goal_pending
            .expect("the edit waits for its check");
        assert_eq!(
            (pending.call.as_str(), pending.file.as_str()),
            ("toolu_1", "/work/app/app.py")
        );
        assert_eq!(
            step(&f, &[PROMPT_LINE], shell_of("cargo test")),
            Verdict::Continue
        );
        assert_eq!(status(&f).refusals, 0);
        let lines = [PROMPT_LINE, EDIT_LINE];
        let asked = step(&f, &lines, shell_of("cargo test"));
        assert!(asks_for_goal(&asked, GOAL_AFTER_MESSAGE) && GOAL_AFTER_MESSAGE.contains("Goal:"));
        let shown = status(&f);
        let refusal = shown.refusal_log.last().expect("the refusal");
        assert_eq!(refusal.matched.as_deref(), Some("/work/app/app.py"));
        assert_eq!((shown.refusals, shown.goal), (1, None));
        assert_eq!(step(&f, &lines, shell_of("cargo test")), Verdict::Continue);
        assert_eq!(step(&f, &lines, write_of("lib.rs")), Verdict::Continue);
        assert_eq!(stop(&f, &lines, "Done."), Verdict::Continue);
        assert_eq!(
            stop(&f, &lines, &format!("Goal: {GOAL_TEXT}")),
            Verdict::Continue
        );
        let shown = status(&f);
        assert_eq!(
            shown.goal.map(|goal| (goal.text, goal.turn)),
            Some((GOAL_TEXT.to_string(), 1))
        );
        assert_eq!((shown.refusals, flow_of(&f).refused_this_turn), (1, 0));
        let kept = flow_of(&f);
        let asked = kept.goal_asked.expect("the ask");
        assert_eq!((asked.turn, asked.before_edit), (1, false));
        let said: Vec<(&str, u32)> = kept
            .goals
            .iter()
            .map(|goal| (goal.text.as_str(), goal.turn))
            .collect();
        assert_eq!(said, [(GOAL_TEXT, 1)]);
        handle(&f.ctx, &event(What::UserPromptSubmit)).expect("handled");
        assert_eq!(
            step(&f, &[PROMPT_LINE], write_of("app.py")),
            Verdict::Continue
        );
        assert!(asks_for_goal(
            &step(&f, &lines, shell_of("ls")),
            GOAL_AFTER_MESSAGE
        ));
    }

    #[test]
    fn claude_code_is_not_asked_when_the_goal_line_reaches_the_transcript_after_the_edit() {
        let f = goal_fixture(Agent::Claude);
        handle(&f.ctx, &event(What::UserPromptSubmit)).expect("handled");
        assert_eq!(
            step(&f, &[PROMPT_LINE], write_of("app.py")),
            Verdict::Continue
        );
        let lines = [PROMPT_LINE, GOAL_LINE, EDIT_LINE];
        assert_eq!(step(&f, &lines, shell_of("cargo test")), Verdict::Continue);
        let shown = status(&f);
        assert_eq!(
            shown.goal.map(|goal| goal.text),
            Some(GOAL_TEXT.to_string())
        );
        assert_eq!((shown.refusals, flow_of(&f).goal_pending), (0, None));
        let last = goal_fixture(Agent::Claude);
        handle(&last.ctx, &event(What::UserPromptSubmit)).expect("handled");
        assert_eq!(
            step(&last, &[PROMPT_LINE], write_of("app.py")),
            Verdict::Continue
        );
        let ended = stop(
            &last,
            &[PROMPT_LINE],
            &format!("Fixed.\n\nGoal: {GOAL_TEXT}"),
        );
        assert_eq!(ended, Verdict::Continue);
        assert_eq!(
            status(&last).goal.map(|goal| goal.text),
            Some(GOAL_TEXT.to_string())
        );
    }

    #[test]
    fn claude_code_is_asked_at_the_end_of_a_turn_that_edited_code_without_a_goal_line() {
        let f = goal_fixture(Agent::Claude);
        handle(&f.ctx, &event(What::UserPromptSubmit)).expect("handled");
        handle(
            &f.ctx,
            &event(post(ToolCall::file(Tool::Read, &f.playbook))),
        )
        .expect("handled");
        assert_eq!(
            step(&f, &[PROMPT_LINE], write_of("app.py")),
            Verdict::Continue
        );
        handle(&f.ctx, &event(post(ToolCall::file(Tool::Write, "app.py")))).expect("handled");
        let lines = [PROMPT_LINE, EDIT_LINE];
        let asked = stop(&f, &lines, "Fixed.");
        assert!(asks_for_goal(&asked, GOAL_STOP_MESSAGE) && GOAL_STOP_MESSAGE.contains("Goal:"));
        let shown = status(&f);
        assert_eq!((shown.state, shown.refusals), (PaneState::Working, 1));
        assert_eq!(
            shown
                .refusal_log
                .last()
                .map(|refusal| refusal.subject.clone()),
            Some("end of turn".to_string())
        );
        assert_eq!(flow_of(&f).refused_this_turn, 0);
        let gate = stop(&f, &lines, &format!("Goal: {GOAL_TEXT}"));
        assert!(matches!(gate, Verdict::Refuse { rule, .. } if rule == "flow:bug-fix"));
        assert_eq!(
            status(&f).goal.map(|goal| goal.text),
            Some(GOAL_TEXT.to_string())
        );
        assert_eq!(stop(&f, &lines, "No test here."), Verdict::Continue);
        assert_eq!(status(&f).state, PaneState::NoProof);
    }

    #[test]
    fn a_prompt_ends_a_flow_whose_stages_have_proof() {
        let f = fixture(Agent::Claude);
        let run = |what: What| handle(&f.ctx, &event(what)).expect("handled");
        run(What::UserPromptSubmit);
        run(post(ToolCall::file(Tool::Read, &f.playbook)));
        run(post(ToolCall::file(Tool::Edit, "src/lib.rs")));
        run(What::UserPromptSubmit);
        assert_eq!(
            flow_of(&f).flow_names(),
            ["bug-fix"],
            "an edit without a test keeps the flow"
        );
        run(post(ToolCall::shell("cargo test")));
        assert_eq!(run(What::Stop), Verdict::Continue);
        run(What::UserPromptSubmit);
        let state = flow_of(&f);
        assert!(state.flow_names().is_empty(), "{:?}", state.flows);
        assert_eq!(status(&f).flow, None);
    }

    #[test]
    fn each_refusal_and_each_proof_records_what_decided_it() {
        let f = fixture(Agent::Claude);
        let run = |what: What| handle(&f.ctx, &event(what)).expect("handled");
        let mut prompt = event(What::UserPromptSubmit);
        prompt.prompt = Some("The login test fails on CI.\nFind the cause.".to_string());
        handle(&f.ctx, &prompt).expect("handled");
        run(post(ToolCall::file(Tool::Read, &f.playbook)));
        let started = status(&f).trace.last().cloned().expect("the flow start");
        assert_eq!(
            (
                started.kind.as_str(),
                started.trigger.as_deref(),
                started.turn
            ),
            ("flow", Some("prompt"), 1)
        );
        assert_eq!(
            started.prompt.as_deref(),
            Some("The login test fails on CI. Find the cause.")
        );
        assert_eq!(started.playbook.as_deref(), Some("bug-fix"));
        run(post(ToolCall::file(Tool::Edit, "src/lib.rs")));
        assert!(matches!(run(What::Stop), Verdict::Refuse { .. }));
        let gate = status(&f)
            .refusal_log
            .last()
            .cloned()
            .expect("the gate refusal");
        assert_eq!(gate.rule, "flow:bug-fix");
        assert_eq!(gate.stage.as_deref(), Some("verify"));
        assert_eq!(
            gate.matched.as_deref(),
            Some("verify: a `test` command that passed after the last edit")
        );
        assert_eq!(
            gate.source.as_deref(),
            Some("test flows/bug-fix.toml:5 stage `verify`")
        );
        let refused = What::PreToolUse(ToolCall::shell("cd app && git push --force origin main"));
        assert!(matches!(run(refused), Verdict::Refuse { .. }));
        let guard = status(&f)
            .refusal_log
            .last()
            .cloned()
            .expect("the guard refusal");
        assert_eq!(
            guard.matched.as_deref(),
            Some("git push --force origin main")
        );
        assert_eq!(
            guard.source.as_deref(),
            Some("test guards/git.toml:1 guard `no-force-push`")
        );
        assert_eq!(guard.stage.as_deref(), Some("verify"));
        let kept = read_flow(&f.ctx.home, Agent::Claude, "session-1").expect("flow");
        assert_eq!(
            kept.refused.last().and_then(|r| r.matched.clone()),
            guard.matched
        );
        run(post(ToolCall::shell("cargo test")));
        let verify = status(&f)
            .stages
            .into_iter()
            .find(|stage| stage.name == "verify")
            .expect("verify");
        let proof = verify.proof.expect("the passing test proves verify");
        assert_eq!(proof.summary, "cargo test · passed");
        assert_eq!(proof.after_edit, Some(true));
        assert_eq!(
            proof.edit.map(|edit| edit.path),
            Some("/work/app/src/lib.rs".to_string())
        );
    }

    #[test]
    fn older_status_and_flow_files_read_and_the_new_fields_round_trip() {
        let older = br#"{"pane":"run-1","session_id":"s","state":"working","stages":[{"name":"verify","required":true,"met":false}],"refusals":1,"refusal_log":[{"rule":"no-force-push","subject":"git push --force","at":"2026-11-24T09:00:00+09:00"}]}"#;
        let status: PaneStatus = serde_json::from_slice(older).expect("an older status reads");
        assert_eq!(status.stages[0].proof, None);
        assert_eq!(status.refusal_log[0].matched, None);
        assert!(status.trace.is_empty());
        let flow = br#"{"flow":"bug-fix","evidence":[],"refused":[{"rule":"no-force-push","subject":"git push --force","at":"t"}]}"#;
        let state: FlowState = serde_json::from_slice(flow).expect("an older flow file reads");
        assert_eq!((state.turn, state.refused[0].source.clone()), (0, None));
        let f = fixture(Agent::Claude);
        let run = |what: What| handle(&f.ctx, &event(what)).expect("handled");
        run(What::UserPromptSubmit);
        run(post(ToolCall::file(Tool::Read, &f.playbook)));
        run(post(ToolCall::file(Tool::Edit, "src/lib.rs")));
        run(post(ToolCall::shell("cargo test")));
        run(What::PreToolUse(ToolCall::shell("git push --force")));
        let written = fs::read(status_path(&f.ctx.home, "run-1")).expect("file");
        let newer: PaneStatus = serde_json::from_slice(&written).expect("reads");
        assert!(newer.stages.iter().any(|stage| stage.proof.is_some()));
        assert!(newer.refusal_log[0].source.is_some() && !newer.trace.is_empty());
        let again: PaneStatus =
            serde_json::from_str(&serde_json::to_string(&newer).expect("json")).expect("reads");
        assert_eq!(again, newer);
        let older: OlderStatus = serde_json::from_slice(&written).expect("an older build reads it");
        assert_eq!(older.refusals, 1);
    }

    #[test]
    fn a_huge_refused_command_is_stored_cut_and_the_model_still_gets_all_of_it() {
        let f = fixture(Agent::Claude);
        let body = "line of a heredoc\n".repeat(60_000);
        let command = format!("git push --force <<'EOF'\n{body}EOF");
        let Verdict::Refuse { message, .. } =
            handle(&f.ctx, &event(What::PreToolUse(ToolCall::shell(&command)))).expect("handled")
        else {
            panic!("the guard refuses a force push");
        };
        assert!(
            message.len() > body.len(),
            "the answer to the model names the whole call"
        );
        let logged = status(&f).refusal_log.last().cloned().expect("refusal");
        assert!(
            logged.subject.chars().count() <= ceiba_rules::event::SUBJECT_CHARS,
            "{}",
            logged.subject.len()
        );
        let kept = read_flow(&f.ctx.home, Agent::Claude, "session-1").expect("flow");
        assert!(kept.refused[0].subject.chars().count() <= ceiba_rules::event::SUBJECT_CHARS);
        let size = fs::metadata(status_path(&f.ctx.home, "run-1"))
            .expect("file")
            .len();
        assert!(size < 8 * 1024, "status.json stays small: {size}");
    }

    #[test]
    fn a_panic_blocks_pre_tool_use_and_lets_other_events_go_on() {
        let f = fixture(Agent::Claude);
        handle(&f.ctx, &event(What::UserPromptSubmit)).expect("handled");
        let panicked = guarded(|| -> Result<Reply, String> { panic!("boom in a rule") })
            .expect_err("a panic is an error");
        assert!(
            panicked.starts_with("internal error: boom in a rule"),
            "{panicked}"
        );
        let blocked = failed(&f.ctx, "PreToolUse", &panicked);
        assert_eq!(blocked.code, 2);
        assert!(
            blocked
                .stderr
                .starts_with("Ceiba could not check this call: internal error: boom in a rule"),
            "{}",
            blocked.stderr
        );
        assert!(blocked
            .stderr
            .ends_with("Fix the rules or restart the pane."));
        assert!(status(&f).rules_error.is_some());
        for event in ["PostToolUse", "Stop", "SessionStart", "Notification"] {
            assert_eq!(
                failed(&f.ctx, event, &panicked),
                Reply::default(),
                "{event}"
            );
        }
        assert_eq!(
            guarded(|| Ok::<u8, String>(7)),
            Ok(7),
            "work that does not panic keeps its result"
        );
    }

    #[test]
    fn a_flow_lock_held_past_the_wait_blocks_pre_tool_use_and_only_it() {
        let f = fixture(Agent::Claude);
        let lock = session_dir(&f.ctx.home, Agent::Claude, "s").join("flow.lock");
        let held = ceiba_core::private::lock_exclusive(&lock).expect("held");
        let input = br#"{"session_id":"s","cwd":"/work/app","tool_name":"Bash","tool_input":{"command":"ls"}}"#;
        let started = std::time::Instant::now();
        let reply = answer(&f.ctx, "PreToolUse", input);
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(reply.code, 2);
        assert!(
            reply.stderr.contains("flow.lock for more than 0.3 s"),
            "{}",
            reply.stderr
        );
        let post = br#"{"session_id":"s","cwd":"/work/app","tool_name":"Bash","tool_input":{"command":"ls"}}"#;
        assert_eq!(answer(&f.ctx, "PostToolUse", post), Reply::default());
        drop(held);
        assert_eq!(answer(&f.ctx, "PreToolUse", input).code, 0);
    }

    #[test]
    fn an_unknown_event_is_skipped_with_one_log_line_and_no_mark() {
        let f = fixture(Agent::Claude);
        handle(&f.ctx, &event(What::UserPromptSubmit)).expect("handled");
        let reply = answer(&f.ctx, "PostCompact", br#"{"session_id":"session-1"}"#);
        assert_eq!(reply, Reply::default());
        assert_eq!(status(&f).rules_error, None);
        let log = fs::read_to_string(f.ctx.home.join("logs/hook.log")).expect("log");
        assert_eq!(log.lines().count(), 1, "{log}");
        assert!(log.contains("claude PostCompact skipped"), "{log}");
    }

    #[test]
    fn marking_the_pane_waits_for_the_status_lock_and_then_only_logs() {
        let f = fixture(Agent::Claude);
        handle(&f.ctx, &event(What::UserPromptSubmit)).expect("handled");
        let before = fs::read(status_path(&f.ctx.home, "run-1")).expect("status");
        let lock = status_path(&f.ctx.home, "run-1").with_file_name("status.lock");
        let held = ceiba_core::private::lock_exclusive(&lock).expect("held");
        let started = std::time::Instant::now();
        log_error(&f.ctx, "PostToolUse", "cannot read the rules");
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(
            fs::read(status_path(&f.ctx.home, "run-1")).expect("status"),
            before,
            "the status is not rewritten while another hook holds it"
        );
        let log = fs::read_to_string(f.ctx.home.join("logs/hook.log")).expect("log");
        assert!(log.contains("cannot read the rules"), "{log}");
        drop(held);
        log_error(&f.ctx, "PostToolUse", "cannot read the rules");
        assert!(status(&f).rules_error.is_some());
    }

    #[test]
    fn the_gate_can_be_waived_when_the_flow_file_does_not_parse() {
        let f = fixture(Agent::Claude);
        let dir = session_dir(&f.ctx.home, Agent::Claude, "session-1");
        fs::create_dir_all(&dir).expect("folder");
        fs::write(dir.join("flow.json"), b"{ broken").expect("corrupt");
        waive(&f.ctx.home, Agent::Claude, "session-1").expect("the gate opens");
        assert!(
            read_flow(&f.ctx.home, Agent::Claude, "session-1")
                .expect("flow")
                .waived
        );
        let kept = fs::read_dir(&dir)
            .expect("folder")
            .flatten()
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("flow.json.broken-")
            })
            .count();
        assert_eq!(kept, 1);
    }

    #[test]
    fn a_panic_outside_the_handler_still_blocks_pre_tool_use_and_passes_the_rest() {
        let blocked = shielded("PreToolUse", || panic!("the environment could not be read"));
        assert_eq!(blocked.code, 2);
        assert!(
            blocked.stderr.starts_with(
                "Ceiba could not check this call: internal error: the environment could not be read"
            ),
            "{}",
            blocked.stderr
        );
        assert_eq!(blocked.stderr.lines().count(), 1, "{}", blocked.stderr);
        for event in ["PostToolUse", "Stop", "statusline"] {
            assert_eq!(
                shielded(event, || panic!("boom")),
                Reply::default(),
                "{event}"
            );
        }
        let fine = Reply {
            stdout: "ok".to_string(),
            ..Reply::default()
        };
        assert_eq!(shielded("PreToolUse", || fine.clone()), fine);
    }

    #[test]
    fn a_whole_event_goes_from_json_to_an_exit_code() {
        let f = fixture(Agent::Claude);
        let input = br#"{"session_id":"s","cwd":"/work/app","hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":"cd x && git push --force"}}"#;
        let reply = run(&f.ctx, "PreToolUse", input).expect("handled");
        assert_eq!(reply.code, 2);
        assert!(
            reply
                .stderr
                .starts_with("Ceiba guard `no-force-push` blocked this call:"),
            "{}",
            reply.stderr
        );
        let start = br#"{"session_id":"s","cwd":"/work/app","source":"startup"}"#;
        let reply = run(&f.ctx, "SessionStart", start).expect("handled");
        assert_eq!(reply.code, 0);
        assert!(reply.stdout.starts_with("ROUTER-TEXT"));
        assert!(run(&f.ctx, "Stop", b"{").is_err());
    }

    #[test]
    fn a_verdict_a_continue_and_a_catch_up_are_prompts_of_ceiba_and_not_answers_of_the_user() {
        let dir = tempfile::tempdir().expect("temp dir");
        let verdict = "Ceiba: the verifier (codex) ran the proof of this session again and it passed: cargo test. Go on with the pull request.";
        assert!(from_ceiba(verdict, dir.path()));
        assert!(from_ceiba(
            &format!("{}\n", crate::app::CONTINUE_PROMPT),
            dir.path()
        ));
        assert!(from_ceiba(crate::app::CATCHUP_PROMPT, dir.path()));
        assert!(!from_ceiba("Looks good, go ahead.", dir.path()));
        fs::write(dir.path().join("continue.md"), "Keep going.\n").expect("write");
        assert!(from_ceiba("Keep going.", dir.path()));
        assert!(!from_ceiba(crate::app::CONTINUE_PROMPT, dir.path()));
    }
}
