//! Flows: the proof a session must show before it ends, computed from the tool calls a hook saw.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::event::{excerpt, Outcome, Tool, ToolCall, MATCHED_CHARS};
use crate::glob;
use crate::path::Place;
use crate::shell::{self, Parsed, Simple};

const MAX_RECORDS: usize = 300;
const SUMMARY_CHARS: usize = 80;
/// How many entries of the choice trace a session keeps.
pub const TRACE_KEPT: usize = 50;
const READERS: [&str; 8] = ["cat", "head", "tail", "less", "more", "bat", "nl", "awk"];

/// Returns true when the command prints the files it names; `sed` counts only when it does not edit them.
fn reads_files(simple: &Simple) -> bool {
    READERS.contains(&simple.name())
        || (simple.name() == "sed" && !simple.has_flag("-i") && !simple.has_flag("--in-place"))
}

/// The kind of proof a stage asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Command,
    Edit,
    Read,
    Prompt,
}

/// Proof counts only when it comes after this point of the session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum After {
    #[serde(rename = "last-edit")]
    LastEdit,
    #[serde(rename = "flow-start")]
    FlowStart,
}

/// Proof counts only when it comes before this point of the session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Before {
    /// The first code edit after the flow started.
    #[serde(rename = "first-edit")]
    FirstEdit,
}

/// One piece of proof that a stage asks for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Want {
    pub kind: Kind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Outcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<After>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<Before>,
    /// Proof counts only when it comes after the first proof of this earlier stage of the same flow.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_stage: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub path_glob: Vec<String>,
}

impl Want {
    /// What is wrong with this proof; an empty list means it can be checked.
    pub fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        match self.kind {
            Kind::Command => {
                if self.group.is_none() {
                    out.push("a `command` proof needs a `group`".to_string());
                }
                if self.result == Some(Outcome::Unknown) {
                    out.push("`result` is `passed` or `failed`".to_string());
                }
                if !self.path_glob.is_empty() {
                    out.push("`path_glob` works on `edit` and `read` proofs".to_string());
                }
            }
            Kind::Edit | Kind::Read => {
                if self.group.is_some() || self.result.is_some() {
                    out.push("`group` and `result` work on `command` proofs".to_string());
                }
            }
            Kind::Prompt => {
                if self.group.is_some() || self.result.is_some() || !self.path_glob.is_empty() {
                    out.push("a `prompt` proof takes only `after` and `after_stage`".to_string());
                }
            }
        }
        out
    }

    /// The proof in words, for a refusal and for the rules screen.
    pub fn describe(&self) -> String {
        let when = match (&self.after_stage, self.after, self.before) {
            (Some(stage), _, _) => format!(" after the proof of stage `{stage}`"),
            (None, Some(After::LastEdit), _) => " after the last edit".to_string(),
            (None, Some(After::FlowStart), _) => " after the flow started".to_string(),
            (None, None, Some(_)) => " before the first code edit of the flow".to_string(),
            (None, None, None) => String::new(),
        };
        let scope = if self.path_glob.is_empty() {
            String::new()
        } else {
            format!(" that matches `{}`", self.path_glob.join("`, `"))
        };
        match self.kind {
            Kind::Command => {
                let result = match self.result {
                    Some(Outcome::Passed) => " that passed",
                    Some(Outcome::Failed) => " that failed",
                    _ => "",
                };
                let group = self.group.as_deref().unwrap_or("any");
                format!("a `{group}` command{result}{when}")
            }
            Kind::Edit => format!("a change to a file{scope}{when}"),
            Kind::Read => format!("a read of a file{scope}{when}"),
            Kind::Prompt => format!("an answer from the user{when}"),
        }
    }

    /// True when `record` is this proof; `floor` is the record number it must come after, `None` while the stage it waits for has no proof.
    fn accepts(
        &self,
        record: &Record,
        state: &FlowState,
        started: u64,
        floor: Option<u64>,
    ) -> bool {
        if record.kind != self.kind || floor.is_none_or(|floor| record.seq <= floor) {
            return false;
        }
        if let Some(group) = &self.group {
            if !record.groups.contains(group) {
                return false;
            }
        }
        if self.result.is_some_and(|result| record.outcome != result) {
            return false;
        }
        match self.after {
            Some(After::LastEdit) if record.seq <= state.last_edit_seq => return false,
            Some(After::FlowStart) if record.seq <= started => return false,
            _ => {}
        }
        let first = state.first_edit_after(started);
        if self.before.is_some() && first != 0 && record.seq >= first {
            return false;
        }
        if self.path_glob.is_empty() {
            return true;
        }
        match (self.kind, record.path.as_deref()) {
            (Kind::Read, Some(path)) => read_matches(&self.path_glob, path, record.rel.as_deref()),
            (_, Some(path)) => matches_inside(&self.path_glob, path),
            (_, None) => false,
        }
    }
}

/// Returns true when a read glob names a file: a glob that starts with `/` matches the full path, any other glob matches the path inside the session folder at any depth.
fn read_matches(patterns: &[String], absolute: &str, relative: Option<&str>) -> bool {
    patterns.iter().any(|pattern| {
        if pattern.starts_with('/') {
            glob::matches(pattern, absolute)
        } else {
            relative.is_some_and(|relative| {
                glob::matches(pattern, relative)
                    || relative
                        .match_indices('/')
                        .any(|(at, _)| glob::matches(pattern, &relative[at + 1..]))
            })
        }
    })
}

/// Returns true when a pattern matches `path` or the part of it after any `/`, so `docs/**` also finds `app/docs/a.md`.
fn matches_inside(patterns: &[String], path: &str) -> bool {
    glob::any(patterns, path)
        || path
            .match_indices('/')
            .any(|(at, _)| glob::any(patterns, &path[at + 1..]))
}

/// One step of a flow.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stage {
    pub name: String,
    #[serde(default)]
    pub required: bool,
    /// Until this stage is met, Ceiba refuses edits of files that are not documents.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hold_code: bool,
    #[serde(default)]
    pub evidence: Vec<Want>,
    /// The line of the `[[stage]]` header in the flow file; 0 when unknown. It is not a pack key.
    #[serde(skip)]
    pub line: usize,
}

/// The steps of one kind of task and the proof each step asks for.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Flow {
    #[serde(default)]
    pub name: String,
    #[serde(default, rename = "stage")]
    pub stages: Vec<Stage>,
    #[serde(default)]
    pub layer: String,
    /// The flow file inside its pack, such as `flows/bug-fix.toml`. It is not a pack key.
    #[serde(skip)]
    pub file: String,
}

/// Where a flow and its stages are defined; kept beside the flows in a snapshot, since a flow refuses keys it does not know.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FlowSource {
    pub file: String,
    /// The line of each `[[stage]]` header, in stage order.
    pub lines: Vec<usize>,
}

/// One row of the proof table of a pack: an edit of a file that matches `paths` asks for a command of `group` that passed after it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProofRule {
    /// Paths relative to the session folder, such as `*.tf`; a document never asks for proof.
    pub paths: Vec<String>,
    /// The command group that proves an edit of those files.
    pub group: String,
    /// The row holds only for sessions in this folder or under it; `~` is the home folder. Without it the row holds everywhere.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
}

/// The last edit of a file that a proof row covers.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProofEdit {
    pub seq: u64,
    pub path: String,
    pub at: String,
}

/// What an edited file inside the session folder is to the flows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileKind {
    /// A document: it asks for no test, and a design does not hold it.
    Doc,
    /// A code file: it asks for a test after it.
    Code,
    /// Any other file, such as HTML or a Makefile: it asks for no test, and a design holds it.
    Other,
}

/// One tool call that a hook saw and that can be proof.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub seq: u64,
    pub kind: Kind,
    pub summary: String,
    pub at: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<String>,
    #[serde(default)]
    pub outcome: Outcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// An edit of a document: it asks for no test, and a design does not hold it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub doc: bool,
    /// An edit of a file that is neither a document nor code; an edit record of an older Ceiba has none, and `doc` says what it is.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub other: bool,
    /// For a read inside the session folder: the path relative to that folder, which relative read globs match.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rel: Option<String>,
    /// For a command of a group: the last line it printed, at most `TAIL_CHARS` characters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tail: Option<String>,
    /// For a command of a group: the line that runs it again from the session folder, when that line is not the text of the summary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<String>,
}

/// How many characters of the last output line a command record keeps.
pub const TAIL_CHARS: usize = 120;

/// One refused tool call or refused stop of a session.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refused {
    pub rule: String,
    pub subject: String,
    pub at: String,
    /// The part of the call that decided it, or what proof was missing at a refused stop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched: Option<String>,
    /// Where the rule is defined: the pack, the file and line, and the rule name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// The stage that was open when the call or the stop was refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<String>,
}

/// A shell write whose target Ceiba could not place: the target names a variable that the line does not set to a plain value. Such a write is not counted as an edit.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Unplaced {
    /// The target as the command wrote it, at most `MATCHED_CHARS` characters.
    pub target: String,
    pub at: String,
}

/// One step of how the rules of a session were chosen: a flow that started or ended, or a playbook that was read.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Choice {
    /// `flow` when a flow started, `end` when a flow was turned off, `playbook` when the session read a playbook.
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flow: Option<String>,
    /// What started the flow: `prompt` (a playbook read after a prompt), `fallback_flow`, or `edit` (the first code edit). What ended it: `done` (its stages had proof at the start of a turn), `playbook` (a playbook read in a later turn) or `keep-going` (it waited for the user in a session that goes on without the user).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trigger: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub playbook: Option<String>,
    /// The start of the prompt of the turn, at most 80 characters.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// The edited file, for a flow that the first code edit started.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub turn: u32,
    pub at: String,
}

/// The code edit that a proof is checked against.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EditMark {
    pub path: String,
    pub at: String,
}

/// The record that proves a stage, as the rules screen shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Proof {
    pub seq: u64,
    pub kind: Kind,
    pub summary: String,
    pub at: String,
    #[serde(default)]
    pub outcome: Outcome,
    /// For a stage that wants proof after the last edit: true when the proof came after the last code edit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_edit: Option<bool>,
    /// For a stage that wants proof after the last edit: the last code edit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edit: Option<EditMark>,
}

/// An edit of a file that is not a document, which a stage holds back, with what decided it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hold {
    pub rule: String,
    pub message: String,
    pub stage: String,
    pub matched: String,
    pub source: String,
}

/// A code edit that ran before Ceiba could look for the goal line of its turn.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GoalPending {
    /// The id the CLI gave the tool call of the edit.
    pub call: String,
    /// The code file the call edited.
    pub file: String,
}

/// What another CLI found when it ran the proof of a session again; it holds while the session makes no later code edit.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Verdict {
    /// The CLI that verified, such as `codex`.
    pub by: String,
    pub at: String,
    /// True when a command of every proving group passed in the verifier session.
    pub passed: bool,
    /// The last code edit of the session when the verdict was made.
    pub edit_seq: u64,
    /// The commands that passed for the verifier.
    pub commands: Vec<String>,
    /// The proving groups for which no command passed for the verifier.
    pub missing: Vec<String>,
    /// The git branch of the folder when the verdict was made; empty outside a repository.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub branch: String,
    /// The commit of that branch when the verdict was made; a pull request with another commit has no verdict.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub head: String,
}

/// How long Ceiba makes a session go on when the end of its turn has no proof: so many refused stops in one turn, within so many seconds of the prompt.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct KeepGoing {
    pub tries: u32,
    pub seconds: u64,
}

/// The name of the command group and the proof stage of a finish condition.
pub const FINISH_GROUP: &str = "finish";

/// A goal line of one turn, as the rules screen lists it; it is no proof of a stage.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GoalSaid {
    pub text: String,
    pub turn: u32,
    pub at: String,
}

/// The newest time Ceiba asked a session for a goal line.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GoalAsked {
    pub turn: u32,
    pub at: String,
    /// True when Ceiba refused the first code edit; false when the edit ran and Ceiba asked after it.
    pub before_edit: bool,
}

/// How many goal lines of a session the flow state keeps.
pub const GOALS_KEPT: usize = 10;

/// What a session has shown so far; kept in one file for each session.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowState {
    /// The flow of the playbook read last; kept for state files written before flows stacked.
    #[serde(default)]
    pub flow: Option<String>,
    /// Every flow the session turned on, in order; all of them must be met.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub flows: Vec<String>,
    /// The record number at which each flow was turned on.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub flow_started: BTreeMap<String, u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_edit_path: Option<String>,
    #[serde(default)]
    pub started_at: Option<String>,
    #[serde(default)]
    pub last_edit_at: Option<String>,
    #[serde(default)]
    pub first_edit_seq: u64,
    #[serde(default)]
    pub last_edit_seq: u64,
    #[serde(default)]
    pub next_seq: u64,
    #[serde(default)]
    pub evidence: Vec<Record>,
    #[serde(default)]
    pub refused_this_turn: u32,
    #[serde(default)]
    pub waived: bool,
    #[serde(default)]
    pub no_proof: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refused: Vec<Refused>,
    /// How many turns the session started; the first turn is 1.
    #[serde(default, skip_serializing_if = "is_zero_turn")]
    pub turn: u32,
    /// The start of the prompt of the current turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// How the rules were chosen, newest last; only the newest 50 stay.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trace: Vec<Choice>,
    /// Why the gate stays closed until the user opens it: Ceiba found the state changed outside Ceiba.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held: Option<String>,
    /// The newest shell write whose target Ceiba could not place.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unplaced: Option<Unplaced>,
    /// How many code edits of this turn Ceiba looked for a goal line at; it is not `refused_this_turn`, which belongs to the gate.
    #[serde(default, skip_serializing_if = "is_zero_turn")]
    pub goal_checks_this_turn: u32,
    /// True when Ceiba found a goal line in this turn.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub goal_found_this_turn: bool,
    /// True when Ceiba asked for a goal line in this turn.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub goal_asked_this_turn: bool,
    /// The first code edit of this turn, while its goal check waits for the transcript to hold the call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_pending: Option<GoalPending>,
    /// The finish condition the user gave at the launch: a command that must pass after the last edit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish: Option<String>,
    /// Set when the user asked at the launch that the session goes on until its proof is there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_going: Option<KeepGoing>,
    /// When the current turn started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_at: Option<String>,
    /// The newest verdict of a verifier session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<Verdict>,
    /// The code edit for which the session waits for a verifier; the screen starts one when it sees this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_wanted: Option<u64>,
    /// True when Ceiba refused a pull request in this turn because no verifier had passed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub verify_asked_this_turn: bool,
    /// The last edit that each proof group waits for, by group name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub proof_edits: BTreeMap<String, ProofEdit>,
    /// The goal lines of the session, one for each turn that had one, newest last; only the newest `GOALS_KEPT` stay.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub goals: Vec<GoalSaid>,
    /// The newest time Ceiba asked for a goal line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_asked: Option<GoalAsked>,
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde's skip_serializing_if passes the field by reference"
)]
fn is_zero_turn(turn: &u32) -> bool {
    *turn == 0
}

impl FlowState {
    /// Keeps one step of the choice trace; the oldest step goes first, and the newest start of each flow always stays.
    pub fn note(&mut self, choice: Choice) {
        self.trace.push(choice);
        while self.trace.len() > TRACE_KEPT {
            let trace = &self.trace;
            let Some(oldest) = (0..trace.len()).find(|&at| {
                trace[at].kind != "flow"
                    || trace[at + 1..]
                        .iter()
                        .any(|later| later.kind == "flow" && later.flow == trace[at].flow)
            }) else {
                break;
            };
            self.trace.remove(oldest);
        }
    }

    /// Remembers the start of the prompt of this turn for the choice trace.
    pub fn prompted(&mut self, prompt: &str) {
        self.prompt = Some(excerpt(prompt, crate::event::PROMPT_CHARS));
    }

    /// The newest trace step that started `flow`.
    pub fn started_by(&self, flow: &str) -> Option<&Choice> {
        self.trace
            .iter()
            .rev()
            .find(|choice| choice.kind == "flow" && choice.flow.as_deref() == Some(flow))
    }

    /// The newest turn that started `flow` or read its playbook; 0 when the trace does not know.
    fn last_turn_of(&self, flow: &str) -> u32 {
        self.trace
            .iter()
            .rev()
            .find(|choice| {
                matches!(choice.kind.as_str(), "flow" | "playbook")
                    && choice.flow.as_deref() == Some(flow)
            })
            .map_or(0, |choice| choice.turn)
    }

    /// Starts a turn: the gate and the goal check may refuse one time again, the last turn's missing proof is history, and the answer is recorded.
    pub fn turn_started(&mut self, now: &str) {
        self.begin_turn(now, true);
    }

    /// Starts a turn that a prompt of Ceiba began, such as a verdict or a continue; it is no answer from the user.
    pub fn ceiba_turn_started(&mut self, now: &str) {
        self.begin_turn(now, false);
    }

    fn begin_turn(&mut self, now: &str, from_user: bool) {
        self.refused_this_turn = 0;
        self.goal_checks_this_turn = 0;
        self.goal_found_this_turn = false;
        self.goal_asked_this_turn = false;
        self.goal_pending = None;
        self.verify_asked_this_turn = false;
        self.turn_at = Some(now.to_string());
        self.no_proof = false;
        self.turn += 1;
        self.prompt = None;
        if from_user {
            self.push(
                Kind::Prompt,
                "a prompt from the user".to_string(),
                None,
                now,
            );
        }
        self.trim();
    }

    /// The flows the session turned on, oldest first.
    pub fn flow_names(&self) -> Vec<String> {
        if self.flows.is_empty() {
            return self.flow.iter().cloned().collect();
        }
        self.flows.clone()
    }

    fn turn_on(&mut self, flow: &str, now: &str) -> bool {
        let mut names = self.flow_names();
        if names.iter().any(|name| name == flow) {
            return false;
        }
        names.push(flow.to_string());
        self.flows = names;
        self.flow = Some(flow.to_string());
        let seq = self.take_seq();
        self.flow_started.insert(flow.to_string(), seq);
        if self.started_at.is_none() {
            self.started_at = Some(now.to_string());
        }
        true
    }

    /// Turns off every flow of `names`; a session that goes on without the user leaves the flows that wait for an answer.
    pub fn leave(&mut self, names: &[String]) {
        if names.is_empty() {
            return;
        }
        self.flows = self
            .flow_names()
            .into_iter()
            .filter(|name| !names.contains(name))
            .collect();
        self.flow = self.flows.last().cloned();
        for name in names {
            self.flow_started.remove(name);
        }
    }

    /// Turns off every flow of `names` and notes in the trace why each one ended.
    fn end(&mut self, names: &[String], trigger: &str, playbook: Option<&str>, now: &str) {
        self.leave(names);
        let turn = self.turn;
        for name in names {
            self.note(Choice {
                kind: "end".to_string(),
                flow: Some(name.clone()),
                trigger: Some(trigger.to_string()),
                playbook: playbook.map(str::to_string),
                turn,
                at: now.to_string(),
                ..Choice::default()
            });
        }
    }

    /// The verdict of a verifier, while no code edit came after it.
    pub fn verdict_now(&self) -> Option<&Verdict> {
        self.verdict
            .as_ref()
            .filter(|verdict| verdict.edit_seq == self.last_edit_seq)
    }

    /// The command groups that prove the edits of this session: `test` after a code edit, and the group of each proof row an edit met.
    pub fn proving_groups(&self) -> Vec<String> {
        let mut groups: Vec<String> = Vec::new();
        if self.last_edit_seq > 0 {
            groups.push("test".to_string());
        }
        groups.extend(self.proof_edits.keys().cloned());
        groups.dedup();
        groups
    }

    /// The newest command of `group` that this session ran, as the session folder can run it again, and whether it passed.
    pub fn newest_of(&self, group: &str) -> Option<(String, bool)> {
        let record = self.evidence.iter().rev().find(|record| {
            record.kind == Kind::Command && record.groups.iter().any(|name| name == group)
        })?;
        let text = record.run.clone().unwrap_or_else(|| {
            record
                .summary
                .rsplit_once(" · ")
                .map_or(record.summary.as_str(), |(text, _)| text)
                .to_string()
        });
        Some((text, record.outcome == Outcome::Passed))
    }

    /// Keeps the goal line of the current turn; a turn has one line, the newest it wrote.
    pub fn note_goal(&mut self, text: &str, now: &str) {
        let said = GoalSaid {
            text: text.to_string(),
            turn: self.turn,
            at: now.to_string(),
        };
        match self.goals.last_mut().filter(|last| last.turn == said.turn) {
            Some(last) => *last = said,
            None => self.goals.push(said),
        }
        let extra = self.goals.len().saturating_sub(GOALS_KEPT);
        self.goals.drain(..extra);
    }

    /// Keeps the last line of `output` on the command records that were added since the record number `since`.
    pub fn note_output(&mut self, since: u64, output: &str) {
        let Some(last) = output.lines().rev().find(|line| !line.trim().is_empty()) else {
            return;
        };
        let tail = excerpt(last, TAIL_CHARS);
        for record in self.evidence.iter_mut().rev() {
            if record.seq < since {
                break;
            }
            if record.kind == Kind::Command {
                record.tail = Some(tail.clone());
            }
        }
    }

    /// Keeps one refusal; only the newest `keep` stay.
    pub fn note_refusal(&mut self, refusal: Refused, keep: usize) {
        self.refused.push(refusal);
        let extra = self.refused.len().saturating_sub(keep);
        self.refused.drain(..extra);
    }

    /// Opens the gate of this session for good; only the user does this, from the rules screen.
    pub fn waive(&mut self) {
        self.waived = true;
        self.no_proof = false;
        self.held = None;
    }

    fn take_seq(&mut self) -> u64 {
        self.next_seq = self.next_seq.max(1);
        let seq = self.next_seq;
        self.next_seq += 1;
        seq
    }

    fn push(&mut self, kind: Kind, summary: String, path: Option<String>, now: &str) -> u64 {
        let seq = self.take_seq();
        let repeated = self
            .evidence
            .last_mut()
            .filter(|last| last.kind == kind && path.is_some() && last.path == path);
        match repeated {
            Some(last) => {
                last.seq = seq;
                last.at = now.to_string();
            }
            None => self.evidence.push(Record {
                seq,
                kind,
                summary,
                at: now.to_string(),
                groups: Vec::new(),
                outcome: Outcome::Unknown,
                path,
                doc: false,
                other: false,
                rel: None,
                tail: None,
                run: None,
            }),
        }
        seq
    }

    fn edited(&mut self, path: &str, kind: FileKind, now: &str) {
        let seq = self.push(Kind::Edit, path.to_string(), Some(path.to_string()), now);
        if let Some(record) = self.evidence.last_mut() {
            record.doc = kind == FileKind::Doc;
            record.other = kind == FileKind::Other;
        }
        if kind != FileKind::Code {
            return;
        }
        if self.first_edit_seq == 0 {
            self.first_edit_seq = seq;
        }
        self.last_edit_seq = seq;
        self.last_edit_at = Some(now.to_string());
        self.last_edit_path = Some(path.to_string());
    }

    /// The record number of the first code edit after record number `started`, 0 when none came; with `started` 0 it is the first code edit of the session.
    fn first_edit_after(&self, started: u64) -> u64 {
        if started == 0 {
            return self.first_edit_seq;
        }
        self.evidence
            .iter()
            .filter(|record| record.kind == Kind::Edit && !record.doc && !record.other)
            .map(|record| record.seq)
            .filter(|seq| *seq > started)
            .min()
            .unwrap_or(0)
    }

    fn trim(&mut self) {
        if self.evidence.len() > MAX_RECORDS {
            let extra = self.evidence.len() - MAX_RECORDS;
            self.evidence.drain(..extra);
        }
    }
}

/// How far one stage is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StageStatus {
    pub name: String,
    pub required: bool,
    pub met: bool,
    pub due: bool,
    pub missing: Vec<String>,
    /// The newest record that counts for this stage, once the stage is met.
    pub proof: Option<Proof>,
}

/// How far a session is in its flow.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Progress {
    pub flow: String,
    pub stages: Vec<StageStatus>,
}

impl Progress {
    /// The first stage that has no proof yet.
    pub fn current(&self) -> Option<&str> {
        self.stages
            .iter()
            .find(|stage| !stage.met)
            .map(|stage| stage.name.as_str())
    }
}

/// What the gate answers when a session wants to end its turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Gate {
    Open,
    Refuse(String),
    NoProof(Vec<String>),
}

impl Flow {
    /// What is wrong with this flow; an empty list means it can run.
    pub fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.stages.is_empty() {
            out.push("the flow has no `[[stage]]`".to_string());
        }
        for (index, stage) in self.stages.iter().enumerate() {
            if stage.name.trim().is_empty() {
                out.push(format!("stage {} has no `name`", index + 1));
            }
            if self.stages[..index]
                .iter()
                .any(|earlier| earlier.name == stage.name)
            {
                out.push(format!("two stages are named `{}`", stage.name));
            }
            if stage.evidence.is_empty() {
                out.push(format!(
                    "stage `{}` has no `evidence`; it can never be met",
                    stage.name
                ));
            }
            for want in &stage.evidence {
                for problem in want.problems() {
                    out.push(format!("stage `{}`: {problem}", stage.name));
                }
                if let Some(wanted) = &want.after_stage {
                    if !self.stages[..index]
                        .iter()
                        .any(|earlier| &earlier.name == wanted)
                    {
                        out.push(format!(
                            "stage `{}`: `after_stage` names `{wanted}`, which is not an earlier stage of this flow",
                            stage.name
                        ));
                    }
                }
            }
        }
        out
    }

    /// The newest record that counts as proof for each stage, in stage order.
    pub fn proof<'a>(&self, state: &'a FlowState) -> Vec<Option<&'a Record>> {
        let firsts = self.first_proofs(state);
        self.stages
            .iter()
            .map(|stage| {
                state
                    .evidence
                    .iter()
                    .filter(|record| self.counts(stage, record, state, &firsts))
                    .max_by_key(|record| record.seq)
            })
            .collect()
    }

    /// The record number of the first proof of each stage, in stage order; each stage sees the numbers of the stages before it.
    fn first_proofs(&self, state: &FlowState) -> Vec<Option<u64>> {
        let mut out: Vec<Option<u64>> = Vec::with_capacity(self.stages.len());
        for stage in &self.stages {
            let found = state
                .evidence
                .iter()
                .filter(|record| self.counts(stage, record, state, &out))
                .map(|record| record.seq)
                .min();
            out.push(found);
        }
        out
    }

    /// True when `record` is proof for `stage`, given the first proof of the stages before it.
    fn counts(
        &self,
        stage: &Stage,
        record: &Record,
        state: &FlowState,
        firsts: &[Option<u64>],
    ) -> bool {
        stage
            .evidence
            .iter()
            .any(|want| want.accepts(record, state, self.started(state), self.floor(want, firsts)))
    }

    /// The record number that proof for `want` must come after; `None` while the stage it waits for has no proof.
    fn floor(&self, want: &Want, firsts: &[Option<u64>]) -> Option<u64> {
        let Some(wanted) = &want.after_stage else {
            return Some(0);
        };
        let index = self.stages.iter().position(|stage| &stage.name == wanted)?;
        firsts.get(index).copied().flatten()
    }

    /// Computes every stage from the records; nothing the model says counts.
    pub fn progress(&self, state: &FlowState) -> Progress {
        let proofs = self.proof(state);
        let firsts = self.first_proofs(state);
        let stages = self
            .stages
            .iter()
            .zip(proofs)
            .map(|(stage, record)| {
                let floor = |want: &Want| self.floor(want, &firsts);
                let unmet: Vec<&Want> = stage
                    .evidence
                    .iter()
                    .filter(|want| {
                        !state.evidence.iter().any(|record| {
                            want.accepts(record, state, self.started(state), floor(want))
                        })
                    })
                    .collect();
                let met = unmet.is_empty();
                let waits_for_an_edit = state.last_edit_seq == 0
                    && unmet.iter().all(|want| want.after == Some(After::LastEdit));
                // Only the user can give an answer, so the end of a turn never waits for one.
                let waits_for_the_user = unmet.iter().all(|want| want.kind == Kind::Prompt);
                let after_last_edit = stage
                    .evidence
                    .iter()
                    .any(|want| want.after == Some(After::LastEdit));
                StageStatus {
                    name: stage.name.clone(),
                    required: stage.required,
                    met,
                    due: stage.required && !met && !waits_for_an_edit && !waits_for_the_user,
                    missing: unmet.iter().map(|want| want.describe()).collect(),
                    proof: record
                        .filter(|_| met)
                        .map(|record| proof_of(record, state, after_last_edit)),
                }
            })
            .collect();
        Progress {
            flow: self.name.clone(),
            stages,
        }
    }

    /// Where a stage of this flow is defined: the pack, the file and line, and the stage name.
    pub fn stage_source(&self, stage: &str) -> String {
        let line = self
            .stages
            .iter()
            .find(|found| found.name == stage)
            .map_or(0, |found| found.line);
        let place = match (self.file.is_empty(), line) {
            (true, _) => format!("flow `{}`", self.name),
            (false, 0) => self.file.clone(),
            (false, line) => format!("{}:{line}", self.file),
        };
        let layer = if self.layer.is_empty() {
            String::new()
        } else {
            format!("{} ", self.layer)
        };
        format!("{layer}{place} stage `{stage}`")
    }

    /// True when every stage has proof; a stage that wants proof after the last edit counts only when a code edit came after the flow started, since a test before any edit of the work proves nothing about it.
    pub fn done(&self, state: &FlowState) -> bool {
        let worked = state.last_edit_seq > self.started(state);
        self.stages
            .iter()
            .zip(self.progress(state).stages)
            .all(|(stage, status)| {
                let after_edit = stage
                    .evidence
                    .iter()
                    .any(|want| want.after == Some(After::LastEdit));
                status.met && (worked || !after_edit)
            })
    }

    /// True while a stage that only the user can meet has no proof: a stage that holds code edits or asks for an answer.
    pub fn waits_for_user(&self, state: &FlowState) -> bool {
        self.stages
            .iter()
            .zip(self.progress(state).stages)
            .any(|(stage, status)| {
                !status.met
                    && (stage.hold_code
                        || stage.evidence.iter().any(|want| want.kind == Kind::Prompt))
            })
    }

    /// The record number at which this flow was turned on; 0 when the state does not know.
    fn started(&self, state: &FlowState) -> u64 {
        state.flow_started.get(&self.name).copied().unwrap_or(0)
    }

    /// Decides whether the session may end its turn; one turn is refused one time only.
    pub fn gate(&self, state: &mut FlowState) -> Gate {
        gate(&[self], state)
    }

    /// Hints for commands that ran after the last edit with an exit status the hook could not read.
    fn hidden(&self, state: &FlowState) -> Vec<String> {
        let mut out = Vec::new();
        for want in self.stages.iter().flat_map(|stage| &stage.evidence) {
            let Some(group) = &want.group else {
                continue;
            };
            let seen = state.evidence.iter().rev().find(|record| {
                record.kind == Kind::Command
                    && record.groups.contains(group)
                    && record.outcome == Outcome::Unknown
                    && record.seq > state.last_edit_seq
            });
            if let Some(record) = seen {
                let command = record.summary.split(" · ").next().unwrap_or("");
                let hint = format!(
                    "Ceiba saw `{command}` but could not read its exit status. Run it as the last command of a call, with no pipe, `;` or `||` after it."
                );
                if !out.contains(&hint) {
                    out.push(hint);
                }
            }
        }
        out
    }
}

/// The proof record of a stage; a stage that wants proof after the last edit also says whether it came after the last code edit.
fn proof_of(record: &Record, state: &FlowState, after_last_edit: bool) -> Proof {
    let edited = after_last_edit && state.last_edit_seq > 0;
    Proof {
        seq: record.seq,
        kind: record.kind,
        summary: record.summary.clone(),
        at: record.at.clone(),
        outcome: record.outcome,
        after_edit: edited.then_some(record.seq > state.last_edit_seq),
        edit: edited.then(|| EditMark {
            path: state.last_edit_path.clone().unwrap_or_default(),
            at: state.last_edit_at.clone().unwrap_or_default(),
        }),
    }
}

/// Decides whether the session may end its turn under every flow it turned on.
pub fn gate(flows: &[&Flow], state: &mut FlowState) -> Gate {
    gate_with(flows, &[], state, 1)
}

/// Like `gate`, with the proof stages of the pack that are due beside the stages of the flows; it refuses up to `tries` stops in one turn.
fn gate_with(flows: &[&Flow], proofs: &[StageStatus], state: &mut FlowState, tries: u32) -> Gate {
    if state.waived {
        return Gate::Open;
    }
    if let Some(reason) = &state.held {
        if state.refused_this_turn >= tries.max(1) {
            state.no_proof = true;
            return Gate::NoProof(vec!["the flow state".to_string()]);
        }
        state.refused_this_turn += 1;
        return Gate::Refuse(format!(
            "Ceiba: {reason}. The gate of this session stays closed until the user opens it in the rules view (`p`, then `w`). Tell the user what happened, then stop."
        ));
    }
    if flows.is_empty() && proofs.is_empty() {
        return Gate::Open;
    }
    let mut lines = Vec::new();
    let mut due_names = Vec::new();
    for stage in proofs.iter().filter(|stage| stage.due) {
        lines.push(format!("Ceiba proof `{}`: no proof.", stage.name));
        for missing in &stage.missing {
            lines.push(format!("Needed: {missing}."));
        }
        due_names.push(stage.name.clone());
    }
    for flow in flows {
        for stage in flow
            .progress(state)
            .stages
            .into_iter()
            .filter(|stage| stage.due)
        {
            lines.push(format!(
                "Ceiba flow `{}`: stage `{}` has no proof.",
                flow.name, stage.name
            ));
            for missing in &stage.missing {
                lines.push(format!("Needed: {missing}."));
            }
            due_names.push(stage.name);
        }
    }
    if due_names.is_empty() {
        state.no_proof = false;
        return Gate::Open;
    }
    if state.refused_this_turn >= tries.max(1) {
        state.no_proof = true;
        return Gate::NoProof(due_names);
    }
    state.refused_this_turn += 1;
    if let (Some(path), Some(at)) = (&state.last_edit_path, &state.last_edit_at) {
        lines.push(format!("The last edit was `{path}` at {at}."));
    }
    for flow in flows {
        for hint in flow.hidden(state) {
            if !lines.contains(&hint) {
                lines.push(hint);
            }
        }
    }
    lines.push(
        "Do what is needed, then finish. If you cannot, tell the user what blocks you and then stop."
            .to_string(),
    );
    Gate::Refuse(lines.join("\n"))
}

/// A playbook file that turns a flow on when a session reads it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaybookRef {
    pub name: String,
    pub path: String,
    #[serde(default)]
    pub flow: Option<String>,
}

/// Everything a hook needs to run flows: the flows, the command groups and the playbooks.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowSet {
    #[serde(default)]
    pub flows: Vec<Flow>,
    #[serde(default)]
    pub groups: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub fallback_flow: Option<String>,
    #[serde(default)]
    pub playbooks: Vec<PlaybookRef>,
    /// Paths, relative to the session folder, of documents: an edit of one asks for no test, and a design does not hold it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub docs: Vec<String>,
    /// Paths of code files: only an edit of one asks for a test. Empty, as in a snapshot of an older Ceiba, counts every file that is not a document as code.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub code: Vec<String>,
    /// Where each flow is defined, by flow name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub sources: BTreeMap<String, FlowSource>,
    /// The proof table of the packs: which files ask for which command group after an edit.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub proofs: Vec<ProofRule>,
}

/// What one tool call changed in the state of a session.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Seen {
    pub flow_changed: bool,
    pub records: usize,
}

impl FlowSet {
    /// Notes where each flow is defined, for a snapshot.
    pub fn keep_sources(&mut self) {
        self.sources = self
            .flows
            .iter()
            .map(|flow| {
                let source = FlowSource {
                    file: flow.file.clone(),
                    lines: flow.stages.iter().map(|stage| stage.line).collect(),
                };
                (flow.name.clone(), source)
            })
            .collect();
    }

    /// Puts the noted sources back on the flows after a snapshot was read.
    pub fn apply_sources(&mut self) {
        for flow in &mut self.flows {
            let Some(source) = self.sources.get(&flow.name) else {
                continue;
            };
            flow.file = source.file.clone();
            if source.lines.len() == flow.stages.len() {
                for (stage, line) in flow.stages.iter_mut().zip(&source.lines) {
                    stage.line = *line;
                }
            }
        }
    }

    /// The flows of a session: every flow its playbooks turned on, else the fallback flow.
    pub fn active(&self, state: &FlowState) -> Vec<&Flow> {
        let on: Vec<&Flow> = self.known(&state.flow_names());
        if !on.is_empty() {
            return on;
        }
        self.known(&self.fallback_flow.iter().cloned().collect::<Vec<_>>())
    }

    /// The flows of this set that `names` names, in the order of `names`; a name that no pack has any more is left out.
    fn known(&self, names: &[String]) -> Vec<&Flow> {
        names
            .iter()
            .filter_map(|name| self.flows.iter().find(|flow| flow.name == *name))
            .collect()
    }

    /// Turns off the flows that wait for the user, in a session that goes on without the user, and notes each end. Returns the flows it turned off.
    pub fn end_waiting(&self, state: &mut FlowState, now: &str) -> Vec<String> {
        let on = state.flow_names();
        let names: Vec<String> = self
            .waiting_flows()
            .into_iter()
            .filter(|name| on.contains(name))
            .collect();
        state.end(&names, "keep-going", None, now);
        names
    }

    /// Decides whether the session may end its turn.
    pub fn gate(&self, state: &mut FlowState) -> Gate {
        self.gate_until(state, 1)
    }

    /// Like `gate`, and refuses up to `tries` stops in one turn before it lets the turn end without proof.
    pub fn gate_until(&self, state: &mut FlowState, tries: u32) -> Gate {
        let proofs = self.proof_stages(state);
        gate_with(&self.active(state), &proofs, state, tries)
    }

    /// Turns off, at the start of a turn, each flow that is done; a later read of its playbook turns it on again. Returns the flows it turned off.
    pub fn end_done(&self, state: &mut FlowState, now: &str) -> Vec<String> {
        let done: Vec<String> = state
            .flow_names()
            .into_iter()
            .filter(|name| {
                self.flows
                    .iter()
                    .find(|flow| flow.name == *name)
                    .is_some_and(|flow| flow.done(state))
            })
            .collect();
        state.end(&done, "done", None, now);
        done
    }

    /// Turns off, when a session reads a playbook, each flow that only earlier turns started or read the playbook of, since the read starts new work. The flow of that playbook stays, and so does a flow that waits for the user.
    fn end_earlier(
        &self,
        state: &mut FlowState,
        playbook: &str,
        keep: Option<&str>,
        now: &str,
    ) -> Vec<String> {
        let turn = state.turn;
        let earlier: Vec<String> = state
            .flow_names()
            .into_iter()
            .filter(|name| Some(name.as_str()) != keep)
            .filter(|name| state.last_turn_of(name) < turn)
            .filter(|name| {
                !self
                    .flows
                    .iter()
                    .find(|flow| flow.name == *name)
                    .is_some_and(|flow| flow.waits_for_user(state))
            })
            .collect();
        state.end(&earlier, "playbook", Some(playbook), now);
        earlier
    }

    /// Makes `command` the finish condition of the session: after an edit of any file that is not a document, the command must pass.
    pub fn with_finish(&mut self, command: &str) {
        self.groups
            .insert(FINISH_GROUP.to_string(), vec![command.to_string()]);
        self.proofs.push(ProofRule {
            paths: vec!["*".to_string()],
            group: FINISH_GROUP.to_string(),
            folder: None,
        });
    }

    /// The flows that wait for an answer from the user: a flow with a stage that holds edits or asks for a prompt.
    pub fn waiting_flows(&self) -> Vec<String> {
        self.flows
            .iter()
            .filter(|flow| {
                flow.stages.iter().any(|stage| {
                    stage.hold_code || stage.evidence.iter().any(|want| want.kind == Kind::Prompt)
                })
            })
            .map(|flow| flow.name.clone())
            .collect()
    }

    /// One stage for each proof group that an edit of this session asks for: met when a command of the group passed after the last such edit.
    pub fn proof_stages(&self, state: &FlowState) -> Vec<StageStatus> {
        state
            .proof_edits
            .iter()
            .map(|(group, edit)| {
                let record = state.evidence.iter().rev().find(|record| {
                    record.kind == Kind::Command
                        && record.outcome == Outcome::Passed
                        && record.seq > edit.seq
                        && record.groups.contains(group)
                });
                let entries: &[String] = self.groups.get(group).map_or(&[], Vec::as_slice);
                let such_as = match entries {
                    [] => String::new(),
                    [first, ..] => format!(", such as `{first}`"),
                };
                StageStatus {
                    name: group.clone(),
                    required: true,
                    met: record.is_some(),
                    due: record.is_none(),
                    missing: match record {
                        Some(_) => Vec::new(),
                        None => vec![format!(
                            "a `{group}` command that passed after the last edit of `{}`{such_as}",
                            edit.path
                        )],
                    },
                    proof: record.map(|record| proof_of(record, state, false)),
                }
            })
            .collect()
    }

    /// Notes an edit of `absolute` for every proof row that covers the file in the folder of `place`.
    fn note_proofs(&self, state: &mut FlowState, absolute: &str, place: &Place<'_>, now: &str) {
        let Some(relative) = inside(absolute, place) else {
            return;
        };
        let Some(seq) = state.evidence.last().map(|record| record.seq) else {
            return;
        };
        for rule in &self.proofs {
            let here = match &rule.folder {
                Some(folder) => {
                    let folder = place.absolute(folder);
                    let folder = folder.trim_end_matches('/');
                    let cwd = place.cwd.trim_end_matches('/');
                    cwd == folder
                        || cwd
                            .strip_prefix(folder)
                            .is_some_and(|rest| rest.starts_with('/'))
                }
                None => true,
            };
            if here && matches_inside(&rule.paths, relative) {
                let edit = ProofEdit {
                    seq,
                    path: absolute.to_string(),
                    at: now.to_string(),
                };
                state.proof_edits.insert(rule.group.clone(), edit);
            }
        }
    }

    /// The stages the gate waits for, with where each is defined: the reasons of a refused stop.
    pub fn due(&self, state: &FlowState) -> Vec<(StageStatus, String)> {
        let proofs = self
            .proof_stages(state)
            .into_iter()
            .filter(|stage| stage.due)
            .map(|stage| {
                let source = format!("flows/_commands.toml proof `{}`", stage.name);
                (stage, source)
            });
        let stages = self.active(state).into_iter().flat_map(|flow| {
            flow.progress(state)
                .stages
                .into_iter()
                .filter(|stage| stage.due)
                .map(move |stage| {
                    let source = flow.stage_source(&stage.name);
                    (stage, source)
                })
        });
        proofs.chain(stages).collect()
    }

    /// Notes in the trace that the fallback flow covers a session with no flow on; once for each session.
    pub fn note_fallback(
        &self,
        state: &mut FlowState,
        trigger: &str,
        path: Option<&str>,
        now: &str,
    ) {
        if !self.known(&state.flow_names()).is_empty() {
            return;
        }
        let Some(flow) = self
            .fallback_flow
            .as_ref()
            .filter(|name| self.flows.iter().any(|flow| flow.name == **name))
        else {
            return;
        };
        let ended = state.trace.iter().rposition(|choice| choice.kind == "end");
        let started = state
            .trace
            .iter()
            .rposition(|choice| choice.kind == "flow" && choice.flow.as_deref() == Some(flow));
        if started.is_some() && started > ended {
            return;
        }
        let prompt = (trigger == "fallback_flow")
            .then(|| state.prompt.clone())
            .flatten();
        let turn = state.turn;
        state.note(Choice {
            kind: "flow".to_string(),
            flow: Some(flow.clone()),
            trigger: Some(trigger.to_string()),
            prompt,
            path: path.map(str::to_string),
            turn,
            at: now.to_string(),
            ..Choice::default()
        });
    }

    /// What `path` is to the flows: `None` outside the session folder. A document wins over code, and an empty code list makes every other file code.
    fn file_kind(&self, path: &str, place: &Place<'_>) -> Option<FileKind> {
        let relative = inside(path, place)?;
        Some(if matches_inside(&self.docs, relative) {
            FileKind::Doc
        } else if self.code.is_empty() || matches_inside(&self.code, relative) {
            FileKind::Code
        } else {
            FileKind::Other
        })
    }

    /// Records a read of `path` when a stage wants it; returns how many records it added.
    fn read(&self, state: &mut FlowState, path: &str, place: &Place<'_>, now: &str) -> usize {
        let absolute = place.absolute(path);
        let relative = inside(&absolute, place).map(str::to_string);
        if !self.wants_read(&absolute, relative.as_deref()) {
            return 0;
        }
        state.push(Kind::Read, absolute.clone(), Some(absolute), now);
        if let Some(record) = state.evidence.last_mut() {
            record.rel = relative;
        }
        1
    }

    fn edit(&self, state: &mut FlowState, path: &str, place: &Place<'_>, now: &str) -> usize {
        let absolute = place.absolute(path);
        let kind = self.file_kind(&absolute, place);
        let records = self.record_edit(state, &absolute, kind, now);
        if records > 0 && kind != Some(FileKind::Doc) {
            self.note_proofs(state, &absolute, place, now);
        }
        records
    }

    /// Records a command that changes files it does not name, such as `patch`: inside the session folder it counts as code.
    fn edit_unnamed(
        &self,
        state: &mut FlowState,
        text: &str,
        place: &Place<'_>,
        now: &str,
    ) -> usize {
        let absolute = place.absolute(text);
        let kind = self.file_kind(&absolute, place).map(|_| FileKind::Code);
        self.record_edit(state, &absolute, kind, now)
    }

    fn record_edit(
        &self,
        state: &mut FlowState,
        absolute: &str,
        kind: Option<FileKind>,
        now: &str,
    ) -> usize {
        let Some(kind) = kind else {
            return 0;
        };
        if kind == FileKind::Code {
            self.note_fallback(state, "edit", Some(absolute), now);
        }
        state.edited(absolute, kind, now);
        1
    }

    /// The refusal for a call that edits a file that is not a document while a stage that holds such edits is not met.
    pub fn hold(
        &self,
        state: &FlowState,
        call: &ToolCall,
        place: &Place<'_>,
    ) -> Option<(String, String)> {
        self.hold_detail(state, call, place)
            .map(|hold| (hold.rule, hold.message))
    }

    /// The same refusal as `hold`, with the stage, the refused file and where the stage is defined.
    pub fn hold_detail(
        &self,
        state: &FlowState,
        call: &ToolCall,
        place: &Place<'_>,
    ) -> Option<Hold> {
        let flows = self.active(state);
        let (flow, stage, source) = flows.iter().find_map(|flow| {
            let progress = flow.progress(state);
            flow.stages
                .iter()
                .zip(progress.stages)
                .find(|(stage, status)| stage.hold_code && !status.met)
                .map(|(stage, _)| {
                    (
                        flow.name.clone(),
                        stage.name.clone(),
                        flow.stage_source(&stage.name),
                    )
                })
        })?;
        let code = written_targets(call, place).into_iter().find(|target| {
            self.file_kind(&place.absolute(target), place)
                .is_some_and(|kind| kind != FileKind::Doc)
        })?;
        Some(Hold {
            rule: format!("flow:{flow}"),
            message: format!(
                "Ceiba flow `{flow}`: edits of files that are not documents wait for stage `{stage}`, an answer from the user to the design. Show the design, ask the user, and end the turn. Edits of documents are allowed. Refused: `{code}`."
            ),
            stage,
            matched: excerpt(&code, MATCHED_CHARS),
            source,
        })
    }

    /// The first code file that `call` edits, found the way `hold_detail` finds its file; `None` for a call that edits no code file inside the session folder.
    pub fn code_edit(&self, call: &ToolCall, place: &Place<'_>) -> Option<String> {
        written_targets(call, place)
            .into_iter()
            .map(|target| place.absolute(&target))
            .find(|target| self.file_kind(target, place) == Some(FileKind::Code))
    }

    /// The command groups of the commands of a shell call, such as `pr` for `gh pr create`.
    pub fn groups_of_call(&self, call: &ToolCall) -> Vec<String> {
        let (Tool::Shell, Some(line)) = (call.tool, call.command.as_deref()) else {
            return Vec::new();
        };
        let parsed = shell::parse(line);
        let mut groups: Vec<String> = parsed
            .commands
            .iter()
            .flat_map(|simple| self.groups_of(simple))
            .collect();
        groups.sort();
        groups.dedup();
        groups
    }

    /// The command groups that `simple` belongs to.
    pub fn groups_of(&self, simple: &Simple) -> Vec<String> {
        self.groups
            .iter()
            .filter(|(_, entries)| entries.iter().any(|entry| in_group(simple, entry)))
            .map(|(name, _)| name.clone())
            .collect()
    }

    fn wants_read(&self, path: &str, relative: Option<&str>) -> bool {
        self.flows
            .iter()
            .flat_map(|flow| &flow.stages)
            .flat_map(|stage| &stage.evidence)
            .any(|want| {
                want.kind == Kind::Read
                    && (want.path_glob.is_empty() || read_matches(&want.path_glob, path, relative))
            })
    }

    fn playbook_read(
        &self,
        call: &ToolCall,
        parsed: Option<&Parsed>,
        place: &Place<'_>,
    ) -> Option<&PlaybookRef> {
        let mut candidates: Vec<String> = Vec::new();
        if call.tool == Tool::Read {
            candidates.extend(call.paths.iter().map(|path| place.absolute(path)));
        }
        if let Some(parsed) = &parsed {
            for (simple, folder) in parsed.commands.iter().zip(parsed.folders(place)) {
                if !reads_files(simple) {
                    continue;
                }
                let here = Place {
                    cwd: &folder,
                    home: place.home,
                };
                for arg in simple
                    .positional()
                    .into_iter()
                    .chain(simple.inputs.iter().map(String::as_str))
                {
                    candidates.push(here.absolute(arg));
                }
            }
        }
        candidates.iter().rev().find_map(|candidate| {
            self.playbooks
                .iter()
                .find(|playbook| playbook.path == *candidate)
        })
    }

    /// Records what one finished tool call proves and switches the flow when the call read a playbook.
    pub fn observe(
        &self,
        state: &mut FlowState,
        call: &ToolCall,
        outcome: Outcome,
        place: &Place<'_>,
        now: &str,
    ) -> Seen {
        let parsed = match (call.tool, call.command.as_deref()) {
            (Tool::Shell, Some(line)) => Some(shell::parse(line)),
            _ => None,
        };
        let mut seen = Seen::default();
        if let Some(playbook) = self.playbook_read(call, parsed.as_ref(), place) {
            let (name, flow) = (playbook.name.clone(), playbook.flow.clone());
            let turn = state.turn;
            let repeated = state
                .trace
                .iter()
                .rev()
                .take_while(|choice| choice.turn == turn)
                .any(|choice| {
                    choice.kind == "playbook" && choice.playbook.as_deref() == Some(name.as_str())
                });
            if !repeated {
                state.note(Choice {
                    kind: "playbook".to_string(),
                    flow: flow.clone(),
                    playbook: Some(name.clone()),
                    turn,
                    at: now.to_string(),
                    ..Choice::default()
                });
                let ended = self.end_earlier(state, &name, flow.as_deref(), now);
                seen.flow_changed = !ended.is_empty();
            }
            if let Some(flow) = flow {
                let started = state.turn_on(&flow, now);
                seen.flow_changed |= started;
                if started {
                    let prompt = state.prompt.clone();
                    state.note(Choice {
                        kind: "flow".to_string(),
                        flow: Some(flow),
                        trigger: Some("prompt".to_string()),
                        playbook: Some(name),
                        prompt,
                        turn,
                        at: now.to_string(),
                        ..Choice::default()
                    });
                }
            }
        }
        match call.tool {
            Tool::Write | Tool::Edit => {
                for path in &call.paths {
                    seen.records += self.edit(state, path, place, now);
                }
            }
            Tool::Read => {
                for path in &call.paths {
                    seen.records += self.read(state, path, place, now);
                }
            }
            Tool::Shell => {
                if let Some(parsed) = &parsed {
                    seen.records += self.observe_shell(state, parsed, outcome, place, now);
                }
            }
            Tool::Web | Tool::Other => {}
        }
        state.trim();
        seen
    }

    fn observe_shell(
        &self,
        state: &mut FlowState,
        parsed: &Parsed,
        outcome: Outcome,
        place: &Place<'_>,
        now: &str,
    ) -> usize {
        let mut count = 0;
        for (simple, folder) in parsed.commands.iter().zip(parsed.folders(place)) {
            let here = Place {
                cwd: &folder,
                home: place.home,
            };
            for written in written_by(simple) {
                match written {
                    Written::File(target) => {
                        let target = parsed.expand(&target);
                        if names_a_variable(&target) {
                            state.unplaced = Some(Unplaced {
                                target: excerpt(&target, MATCHED_CHARS),
                                at: now.to_string(),
                            });
                            continue;
                        }
                        count += self.edit(state, &here.absolute(&target), place, now);
                    }
                    Written::Unnamed(text) => {
                        count += self.edit_unnamed(state, &here.absolute(&text), place, now);
                    }
                }
            }
            if !reads_files(simple) {
                continue;
            }
            let read = simple
                .positional()
                .into_iter()
                .chain(simple.inputs.iter().map(String::as_str));
            for arg in read {
                count += self.read(state, &here.absolute(arg), place, now);
            }
        }
        let statuses = match outcome {
            Outcome::Passed => parsed.statuses(true),
            Outcome::Failed => parsed.statuses(false),
            Outcome::Unknown => vec![None; parsed.commands.len()],
        };
        let folders = parsed.folders(place);
        for ((simple, status), folder) in parsed.commands.iter().zip(statuses).zip(&folders) {
            let groups = self.groups_of(simple);
            if groups.is_empty() {
                continue;
            }
            let (outcome, label) = match status {
                Some(true) => (Outcome::Passed, "passed"),
                Some(false) => (Outcome::Failed, "failed"),
                None => (Outcome::Unknown, "status hidden"),
            };
            let text: String = simple.text().chars().take(SUMMARY_CHARS).collect();
            let run = rerun(simple, folder, place);
            state.push(Kind::Command, format!("{text} · {label}"), None, now);
            if let Some(record) = state.evidence.last_mut() {
                record.groups = groups;
                record.outcome = outcome;
                record.run = (run != text).then_some(run);
            }
            count += 1;
        }
        count
    }
}

/// The line that runs `simple` again from the session folder: its words quoted for a shell, after a `cd` when it ran in another folder.
fn rerun(simple: &Simple, folder: &str, place: &Place<'_>) -> String {
    let words: Vec<String> = std::iter::once(&simple.program)
        .chain(&simple.args)
        .map(|word| shell_word(word))
        .collect();
    let command = words.join(" ");
    let folder = folder.trim_end_matches('/');
    if folder == place.cwd.trim_end_matches('/') {
        return command;
    }
    let target = inside(folder, place).unwrap_or(folder);
    format!("cd {} && {command}", shell_word(target))
}

/// `word` as one shell word: in single quotes when a space, a quote or an operator would split it, else as it is, so a glob or `~` still expands.
fn shell_word(word: &str) -> String {
    let splits = word.is_empty()
        || word
            .chars()
            .any(|c| c.is_whitespace() || "'\"\\;&|<>()`#".contains(c));
    if splits {
        format!("'{}'", word.replace('\'', "'\\''"))
    } else {
        word.to_string()
    }
}

/// The files that `call` writes: the paths of a write or an edit, and what the commands of a shell line write.
fn written_targets(call: &ToolCall, place: &Place<'_>) -> Vec<String> {
    let mut targets: Vec<String> = match call.tool {
        Tool::Write | Tool::Edit => call.paths.clone(),
        _ => Vec::new(),
    };
    if let (Tool::Shell, Some(line)) = (call.tool, call.command.as_deref()) {
        let parsed = shell::parse(line);
        for (simple, folder) in parsed.commands.iter().zip(parsed.folders(place)) {
            let here = Place {
                cwd: &folder,
                home: place.home,
            };
            targets.extend(
                written_by(simple)
                    .into_iter()
                    .filter_map(|written| match written {
                        Written::File(target) => {
                            let target = parsed.expand(&target);
                            (!names_a_variable(&target)).then(|| here.absolute(&target))
                        }
                        Written::Unnamed(text) => Some(here.absolute(&text)),
                    }),
            );
        }
    }
    targets
}

/// True when `target` still names a shell variable or a substitution after the values the line sets were put in. Ceiba cannot tell where such a path is.
fn names_a_variable(target: &str) -> bool {
    target.contains(['$', '`'])
}

/// The part of the absolute `path` inside the session folder, or `None` when the file is outside it.
fn inside<'a>(path: &'a str, place: &Place<'_>) -> Option<&'a str> {
    let cwd = place.cwd.trim_end_matches('/');
    path.strip_prefix(cwd)?.strip_prefix('/')
}

/// Returns true when `simple` is the command that `entry` names, such as `cargo test`.
fn in_group(simple: &Simple, entry: &str) -> bool {
    let mut words = entry.split_whitespace();
    let Some(program) = words.next() else {
        return false;
    };
    let rest: Vec<&str> = words.collect();
    if simple.name() != program.rsplit('/').next().unwrap_or(program) {
        return false;
    }
    if rest.is_empty() {
        return true;
    }
    let args: Vec<&str> = simple.args.iter().map(String::as_str).collect();
    // `xcodebuild` takes several actions in any order, such as `clean test`, and options with values before them.
    if simple.name() == "xcodebuild" {
        return rest.len() == 1 && simple.operands().contains(&rest[0]);
    }
    args.starts_with(&rest)
        || simple.positional().starts_with(&rest)
        || (rest.len() == 1 && simple.subcommand() == Some(rest[0]))
}

/// One thing a shell command writes.
enum Written {
    /// A file that the command names.
    File(String),
    /// Files that the command does not name, as with `patch`. The text of the command stands for them, in the folder the command runs in.
    Unnamed(String),
}

/// What a shell command writes: redirect targets and the targets of a few editing programs.
fn written_by(simple: &Simple) -> Vec<Written> {
    let mut out: Vec<Written> = simple
        .redirects
        .iter()
        .filter(|target| !target.starts_with("/dev/"))
        .cloned()
        .map(Written::File)
        .collect();
    match simple.name() {
        "tee" => out.extend(
            simple
                .positional()
                .iter()
                .map(|arg| Written::File(arg.to_string())),
        ),
        "sed" | "perl" if simple.has_flag("-i") => match edited_in_place(simple) {
            files if files.is_empty() => out.push(Written::Unnamed(simple.text())),
            files => out.extend(files.into_iter().map(Written::File)),
        },
        "cp" | "mv" => out.extend(copied_to(simple).into_iter().map(Written::File)),
        "patch" => out.push(Written::Unnamed(simple.text())),
        "git" if simple.subcommand() == Some("apply") => out.push(Written::Unnamed(simple.text())),
        _ => {}
    }
    out
}

/// The files that `sed -i` or `perl -i` edits: the operands after the script. It is empty when the line names no file, as under `xargs`.
fn edited_in_place(simple: &Simple) -> Vec<String> {
    let sed = simple.name() == "sed";
    let script_flags: &[&str] = if sed {
        &["-e", "--expression", "-f", "--file"]
    } else {
        &["-e", "-E"]
    };
    let mut script_given = false;
    let mut ended = false;
    let mut operands = Vec::new();
    let mut args = simple.args.iter().peekable();
    while let Some(arg) = args.next() {
        if ended || arg == "-" || !arg.starts_with('-') {
            operands.push(arg.clone());
        } else if arg == "--" {
            ended = true;
        } else if script_flags.contains(&arg.as_str()) {
            script_given = true;
            args.next();
        } else if arg.starts_with("--expression=") || arg.starts_with("--file=") {
            script_given = true;
        } else if sed && arg == "-i" {
            // The `sed` of macOS takes the backup suffix as the next word: `sed -i '' 's/a/b/' file`.
            if args
                .peek()
                .is_some_and(|next| next.is_empty() || next.starts_with('.'))
            {
                args.next();
            }
        }
    }
    if !script_given && !operands.is_empty() {
        operands.remove(0);
    }
    operands
}

/// The files that `cp` or `mv` writes: the last operand, or each source inside it when it is a folder.
fn copied_to(simple: &Simple) -> Vec<String> {
    let mut folder: Option<String> = None;
    let mut ended = false;
    let mut operands: Vec<String> = Vec::new();
    let mut args = simple.args.iter();
    while let Some(arg) = args.next() {
        if ended || arg == "-" || !arg.starts_with('-') {
            operands.push(arg.clone());
        } else if arg == "--" {
            ended = true;
        } else if arg == "-t" || arg == "--target-directory" {
            folder = args.next().cloned();
        } else if let Some(value) = arg.strip_prefix("--target-directory=") {
            folder = Some(value.to_string());
        }
    }
    let base = |path: &str| {
        path.trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or(path)
            .to_string()
    };
    let inside = |folder: &str, sources: &[String]| -> Vec<String> {
        sources
            .iter()
            .map(|source| format!("{}/{}", folder.trim_end_matches('/'), base(source)))
            .collect()
    };
    if let Some(folder) = folder {
        return inside(&folder, &operands);
    }
    let Some(target) = operands.pop() else {
        return Vec::new();
    };
    if operands.is_empty() {
        return Vec::new();
    }
    let named_like_a_folder =
        !base(&target).contains('.') && operands.iter().all(|source| base(source).contains('.'));
    if target.ends_with('/') || operands.len() > 1 || named_like_a_folder {
        inside(&target, &operands)
    } else {
        vec![target]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLACE: Place<'_> = Place {
        cwd: "/work/app",
        home: Some("/home/jane"),
    };
    const PLAYBOOK: &str = "/home/jane/.ceiba/cache/rules/ab12/playbooks/bug-fix.md";

    fn set() -> FlowSet {
        let flow: Flow = toml::from_str(
            r#"
            name = "bug-fix"

            [[stage]]
            name = "reproduce"
            evidence = [{ kind = "command", group = "test", result = "failed" }]

            [[stage]]
            name = "fix"
            evidence = [{ kind = "edit" }]

            [[stage]]
            name = "verify"
            required = true
            evidence = [{ kind = "command", group = "test", result = "passed", after = "last-edit" }]
            "#,
        )
        .expect("the flow text parses");
        assert_eq!(flow.problems(), Vec::<String>::new());
        let refactor: Flow = toml::from_str(
            r#"
            name = "refactor"

            [[stage]]
            name = "baseline"
            evidence = [{ kind = "command", group = "test", result = "passed", before = "first-edit" }]

            [[stage]]
            name = "verify"
            required = true
            evidence = [{ kind = "command", group = "test", result = "passed", after = "last-edit" }]
            "#,
        )
        .expect("the flow text parses");
        let design: Flow = toml::from_str(
            r#"
            name = "design"

            [[stage]]
            name = "shape"
            evidence = [{ kind = "edit", path_glob = ["docs/**", "*.md"] }]

            [[stage]]
            name = "agreed"
            required = true
            hold_code = true
            evidence = [{ kind = "prompt", after = "flow-start" }]
            "#,
        )
        .expect("the flow text parses");
        assert_eq!(design.problems(), Vec::<String>::new());
        FlowSet {
            flows: vec![flow, refactor, design],
            groups: BTreeMap::from([(
                "test".to_string(),
                vec![
                    "cargo test".to_string(),
                    "pytest".to_string(),
                    "python -m pytest".to_string(),
                    "make test".to_string(),
                ],
            )]),
            fallback_flow: None,
            sources: BTreeMap::new(),
            proofs: Vec::new(),
            docs: vec!["docs/**".to_string(), "*.md".to_string()],
            code: Vec::new(),
            playbooks: vec![
                PlaybookRef {
                    name: "bug-fix".to_string(),
                    path: PLAYBOOK.to_string(),
                    flow: Some("bug-fix".to_string()),
                },
                PlaybookRef {
                    name: "investigate".to_string(),
                    path: PLAYBOOK.replace("bug-fix", "investigate"),
                    flow: None,
                },
                PlaybookRef {
                    name: "refactor".to_string(),
                    path: PLAYBOOK.replace("bug-fix", "refactor"),
                    flow: Some("refactor".to_string()),
                },
                PlaybookRef {
                    name: "design".to_string(),
                    path: PLAYBOOK.replace("bug-fix", "design"),
                    flow: Some("design".to_string()),
                },
            ],
        }
    }

    fn shell(set: &FlowSet, state: &mut FlowState, command: &str, outcome: Outcome) -> Seen {
        set.observe(state, &ToolCall::shell(command), outcome, &PLACE, "t")
    }

    fn stages(set: &FlowSet, state: &FlowState) -> Vec<(String, bool, bool)> {
        let flow = set.active(state).first().copied().expect("a flow is on");
        flow.progress(state)
            .stages
            .into_iter()
            .map(|stage| (stage.name, stage.met, stage.due))
            .collect()
    }

    #[test]
    fn a_test_before_the_last_edit_is_not_the_verify_proof_and_one_after_it_is() {
        let set = set();
        let mut state = FlowState::default();
        read(&set, &mut state, "bug-fix");
        let at = |state: &mut FlowState, path: &str, now: &str| {
            set.observe(
                state,
                &ToolCall::file(Tool::Edit, path),
                Outcome::Passed,
                &PLACE,
                now,
            );
        };
        at(&mut state, "src/a.rs", "09:10");
        set.observe(
            &mut state,
            &ToolCall::shell("cargo test --all"),
            Outcome::Passed,
            &PLACE,
            "09:11",
        );
        at(&mut state, "src/b.rs", "09:12");
        let flow = set.active(&state)[0];
        let verify = |state: &FlowState| {
            flow.progress(state)
                .stages
                .into_iter()
                .find(|stage| stage.name == "verify")
                .expect("verify")
        };
        let before = verify(&state);
        assert!(!before.met);
        assert_eq!(before.proof, None, "the test ran before the last edit");
        let gate_before = set.gate(&mut state.clone());
        set.observe(
            &mut state,
            &ToolCall::shell("cargo test --all"),
            Outcome::Passed,
            &PLACE,
            "09:13",
        );
        let after = verify(&state);
        assert!(after.met);
        let proof = after.proof.expect("the run after the last edit proves it");
        assert_eq!(proof.kind, Kind::Command);
        assert_eq!(proof.summary, "cargo test --all · passed");
        assert_eq!(
            (proof.at.as_str(), proof.outcome),
            ("09:13", Outcome::Passed)
        );
        assert_eq!(proof.after_edit, Some(true));
        assert_eq!(
            proof.edit,
            Some(EditMark {
                path: "/work/app/src/b.rs".to_string(),
                at: "09:12".to_string()
            })
        );
        assert!(
            matches!(gate_before, Gate::Refuse(_)),
            "the gate decides as before"
        );
        let fix = flow
            .progress(&state)
            .stages
            .into_iter()
            .find(|stage| stage.name == "fix")
            .and_then(|stage| stage.proof)
            .expect("the edit proves fix");
        assert_eq!(
            (fix.after_edit, fix.edit),
            (None, None),
            "fix asks for no test"
        );
    }

    #[test]
    fn a_partly_met_stage_shows_no_proof_and_keeps_what_it_needs() {
        let mut set = set();
        let docs: Flow = toml::from_str(
            "name = \"documented\"\n[[stage]]\nname = \"verify\"\nrequired = true\nevidence = [{ kind = \"read\", path_glob = [\"**/docs/**\"] }, { kind = \"command\", group = \"test\", result = \"passed\", after = \"last-edit\" }]\n",
        )
        .expect("parses");
        set.flows = vec![docs];
        set.fallback_flow = Some("documented".to_string());
        let mut state = FlowState::default();
        set.observe(
            &mut state,
            &ToolCall::file(Tool::Read, "docs/x.md"),
            Outcome::Passed,
            &PLACE,
            "09:04",
        );
        set.observe(
            &mut state,
            &ToolCall::file(Tool::Edit, "src/b.rs"),
            Outcome::Passed,
            &PLACE,
            "09:05",
        );
        let stage = set.active(&state)[0].progress(&state).stages.remove(0);
        assert!(!stage.met);
        assert_eq!(stage.proof, None, "an unmet stage shows no proof");
        assert_eq!(
            stage.missing,
            ["a `test` command that passed after the last edit"]
        );
    }

    #[test]
    fn the_flow_start_stays_in_the_trace_after_many_playbook_reads() {
        let set = set();
        let mut state = FlowState::default();
        state.turn_started("09:00");
        read(&set, &mut state, "bug-fix");
        for turn in 0..60 {
            state.turn_started(&format!("{turn}"));
            read(&set, &mut state, "investigate");
        }
        assert!(state.trace.len() <= TRACE_KEPT + 1, "{}", state.trace.len());
        let started = state
            .started_by("bug-fix")
            .expect("the start of the flow is kept");
        assert_eq!(started.turn, 1);
    }

    #[test]
    fn the_trace_says_how_each_flow_started_and_which_playbook_each_turn_read() {
        let mut set = set();
        let fallback: Flow = toml::from_str(
            "name = \"edit-check\"\n[[stage]]\nname = \"verify\"\nrequired = true\nevidence = [{ kind = \"command\", group = \"test\", result = \"passed\", after = \"last-edit\" }]\n",
        )
        .expect("parses");
        set.flows.push(fallback);
        set.fallback_flow = Some("edit-check".to_string());
        let mut state = FlowState::default();
        state.turn_started("09:00");
        state.prompted(&format!("Fix the failing\nlogin test {}", "x".repeat(100)));
        set.note_fallback(&mut state, "fallback_flow", None, "09:00");
        set.note_fallback(&mut state, "fallback_flow", None, "09:00");
        let first = &state.trace[0];
        assert_eq!(state.trace.len(), 1, "the fallback is noted once");
        assert_eq!(first.kind, "flow");
        assert_eq!(first.flow.as_deref(), Some("edit-check"));
        assert_eq!(first.trigger.as_deref(), Some("fallback_flow"));
        assert_eq!(first.turn, 1);
        let prompt = first.prompt.clone().expect("the prompt excerpt");
        assert!(
            prompt.starts_with("Fix the failing login test "),
            "{prompt}"
        );
        assert_eq!(prompt.chars().count(), crate::event::PROMPT_CHARS);
        state.turn_started("09:05");
        state.prompted("Push the refund branch.");
        read(&set, &mut state, "bug-fix");
        read(&set, &mut state, "bug-fix");
        let kinds: Vec<(&str, Option<&str>, u32)> = state
            .trace
            .iter()
            .map(|choice| (choice.kind.as_str(), choice.trigger.as_deref(), choice.turn))
            .collect();
        assert_eq!(
            kinds,
            [
                ("flow", Some("fallback_flow"), 1),
                ("playbook", None, 2),
                ("flow", Some("prompt"), 2)
            ],
            "one read of a playbook a turn and one start of its flow"
        );
        let started = state.started_by("bug-fix").expect("bug-fix started");
        assert_eq!(started.playbook.as_deref(), Some("bug-fix"));
        assert_eq!(started.prompt.as_deref(), Some("Push the refund branch."));
        let mut edited = FlowState::default();
        set.observe(
            &mut edited,
            &ToolCall::file(Tool::Edit, "src/a.rs"),
            Outcome::Passed,
            &PLACE,
            "09:20",
        );
        let by_edit = edited
            .started_by("edit-check")
            .expect("the first code edit");
        assert_eq!(by_edit.trigger.as_deref(), Some("edit"));
        assert_eq!(by_edit.path.as_deref(), Some("/work/app/src/a.rs"));
        for turn in 0..60 {
            edited.turn_started(&format!("{turn}"));
            read(&set, &mut edited, "investigate");
        }
        assert_eq!(edited.trace.len(), TRACE_KEPT);
        let text = serde_json::to_string(&state).expect("json");
        let back: FlowState = serde_json::from_str(&text).expect("round trip");
        assert_eq!(back, state);
    }

    #[test]
    fn each_stage_names_the_newest_record_that_proved_it() {
        let set = set();
        let mut state = FlowState::default();
        set.observe(
            &mut state,
            &ToolCall::file(Tool::Read, PLAYBOOK),
            Outcome::Passed,
            &PLACE,
            "t",
        );
        shell(&set, &mut state, "cargo test login", Outcome::Failed);
        set.observe(
            &mut state,
            &ToolCall::file(Tool::Edit, "src/a.rs"),
            Outcome::Passed,
            &PLACE,
            "t",
        );
        let flow = set.active(&state).first().copied().expect("a flow is on");
        let proof = flow.proof(&state);
        assert_eq!(proof.len(), 3);
        assert!(proof[0].is_some_and(|record| record.summary.contains("cargo test login")));
        assert!(proof[1].is_some_and(|record| record.kind == Kind::Edit));
        assert!(proof[2].is_none());
    }

    #[test]
    fn a_session_without_a_playbook_has_no_flow_and_no_gate() {
        let set = set();
        let mut state = FlowState::default();
        set.observe(
            &mut state,
            &ToolCall::file(Tool::Edit, "src/a.rs"),
            Outcome::Passed,
            &PLACE,
            "t",
        );
        assert!(set.active(&state).is_empty());
        assert_eq!(state.last_edit_seq, 1);
    }

    #[test]
    fn reading_a_playbook_turns_its_flow_on_with_a_tool_or_a_shell_command() {
        let set = set();
        let mut state = FlowState::default();
        let seen = set.observe(
            &mut state,
            &ToolCall::file(Tool::Read, PLAYBOOK),
            Outcome::Passed,
            &PLACE,
            "t1",
        );
        assert!(seen.flow_changed);
        assert_eq!(state.flow.as_deref(), Some("bug-fix"));
        assert_eq!(state.started_at.as_deref(), Some("t1"));
        let mut state = FlowState::default();
        let command = format!("head -n 40 {PLAYBOOK}");
        assert!(shell(&set, &mut state, &command, Outcome::Passed).flow_changed);
        assert_eq!(
            set.active(&state).first().map(|flow| flow.name.as_str()),
            Some("bug-fix")
        );
        let other = PLAYBOOK.replace("bug-fix", "investigate");
        assert!(!shell(&set, &mut state, &format!("cat {other}"), Outcome::Passed).flow_changed);
        assert_eq!(
            state.flow_names(),
            ["bug-fix"],
            "a playbook without a flow keeps the flows on"
        );
    }

    #[test]
    fn stages_come_from_what_the_hook_saw() {
        let set = set();
        let mut state = FlowState {
            flow: Some("bug-fix".to_string()),
            ..FlowState::default()
        };
        let flow = set
            .active(&state)
            .first()
            .copied()
            .expect("a flow is on")
            .clone();
        assert_eq!(flow.progress(&state).current(), Some("reproduce"));
        shell(&set, &mut state, "cargo test login", Outcome::Failed);
        assert_eq!(flow.progress(&state).current(), Some("fix"));
        assert_eq!(flow.gate(&mut state), Gate::Open);
        set.observe(
            &mut state,
            &ToolCall::file(Tool::Edit, "src/auth.rs"),
            Outcome::Passed,
            &PLACE,
            "t",
        );
        assert_eq!(
            stages(&set, &state),
            [
                ("reproduce".to_string(), true, false),
                ("fix".to_string(), true, false),
                ("verify".to_string(), false, true),
            ]
        );
        shell(
            &set,
            &mut state,
            "cd /work/app && cargo test",
            Outcome::Passed,
        );
        assert_eq!(flow.progress(&state).current(), None);
        assert_eq!(flow.gate(&mut state), Gate::Open);
        set.observe(
            &mut state,
            &ToolCall::file(Tool::Write, "src/auth.rs"),
            Outcome::Passed,
            &PLACE,
            "t",
        );
        assert_eq!(flow.progress(&state).current(), Some("verify"));
    }

    #[test]
    fn the_gate_refuses_one_time_in_a_turn_and_then_marks_no_proof() {
        let set = set();
        let mut state = FlowState {
            flow: Some("bug-fix".to_string()),
            ..FlowState::default()
        };
        let flow = set
            .active(&state)
            .first()
            .copied()
            .expect("a flow is on")
            .clone();
        set.observe(
            &mut state,
            &ToolCall::file(Tool::Edit, "src/auth.rs"),
            Outcome::Passed,
            &PLACE,
            "t",
        );
        let Gate::Refuse(message) = flow.gate(&mut state) else {
            panic!("the first stop of the turn is refused");
        };
        assert!(message.contains("stage `verify` has no proof"), "{message}");
        assert!(
            message.contains("a `test` command that passed after the last edit"),
            "{message}"
        );
        assert_eq!(
            flow.gate(&mut state),
            Gate::NoProof(vec!["verify".to_string()])
        );
        assert!(state.no_proof);
        state.turn_started("t");
        assert!(matches!(flow.gate(&mut state), Gate::Refuse(_)));
        shell(&set, &mut state, "cargo test", Outcome::Passed);
        assert_eq!(flow.gate(&mut state), Gate::Open);
        assert!(!state.no_proof);
    }

    #[test]
    fn swift_and_xcode_test_runs_are_in_the_test_group() {
        let mut set = set();
        set.groups.insert(
            "test".to_string(),
            vec!["swift test".to_string(), "xcodebuild test".to_string()],
        );
        let groups = |line: &str| set.groups_of(&crate::shell::parse(line).commands[0]);
        for line in [
            "swift test",
            "swift test --parallel --filter LinkCoreTests",
            "xcodebuild test -scheme LinkShelf",
            "xcodebuild -scheme LinkShelf -destination 'platform=iOS Simulator,name=iPhone 16' test",
            "xcodebuild -project App.xcodeproj -scheme App clean test",
            "/usr/bin/xcodebuild -workspace App.xcworkspace -scheme test-app test",
        ] {
            assert_eq!(groups(line), ["test"], "{line}");
        }
        for line in [
            "swift build",
            "xcodebuild -scheme test build",
            "xcodebuild -only-testing test build",
            "xcodebuild build-for-testing -scheme App",
        ] {
            assert!(groups(line).is_empty(), "{line}");
        }
    }

    #[test]
    fn a_hidden_exit_status_is_not_proof_and_the_refusal_says_so() {
        let set = set();
        let mut state = FlowState {
            flow: Some("bug-fix".to_string()),
            ..FlowState::default()
        };
        let flow = set
            .active(&state)
            .first()
            .copied()
            .expect("a flow is on")
            .clone();
        set.observe(
            &mut state,
            &ToolCall::file(Tool::Edit, "src/auth.rs"),
            Outcome::Passed,
            &PLACE,
            "t",
        );
        shell(
            &set,
            &mut state,
            "cargo test 2>&1 | tail -20",
            Outcome::Passed,
        );
        let Gate::Refuse(message) = flow.gate(&mut state) else {
            panic!("a piped test is not proof");
        };
        assert!(
            message.contains("Ceiba saw `cargo test` but could not read its exit status"),
            "{message}"
        );
        state.turn_started("t");
        shell(
            &set,
            &mut state,
            "set -o pipefail; cargo test 2>&1 | tail -20",
            Outcome::Passed,
        );
        assert_eq!(flow.gate(&mut state), Gate::Open);
    }

    #[test]
    fn a_shell_command_that_writes_a_file_is_an_edit() {
        let set = set();
        let mut state = FlowState {
            flow: Some("bug-fix".to_string()),
            ..FlowState::default()
        };
        let flow = set
            .active(&state)
            .first()
            .copied()
            .expect("a flow is on")
            .clone();
        shell(&set, &mut state, "cargo test", Outcome::Passed);
        assert_eq!(state.last_edit_seq, 0);
        shell(
            &set,
            &mut state,
            "sed -i '' 's/a/b/' src/auth.rs",
            Outcome::Passed,
        );
        assert_eq!(state.last_edit_at.as_deref(), Some("t"));
        assert!(matches!(flow.gate(&mut state), Gate::Refuse(_)));
        state.turn_started("t");
        shell(&set, &mut state, "cargo test > /dev/null", Outcome::Passed);
        assert_eq!(flow.gate(&mut state), Gate::Open);
        shell(&set, &mut state, "echo note > notes.txt", Outcome::Passed);
        assert!(flow.progress(&state).stages[2].due);
    }

    #[test]
    fn copies_moves_and_in_place_edits_name_the_files_they_write() {
        let targets = |line: &str| written_targets(&ToolCall::shell(line), &PLACE);
        assert_eq!(
            targets("sed -i '' 's/a/b/' src/auth.rs"),
            ["/work/app/src/auth.rs"]
        );
        assert_eq!(
            targets("sed -i 's/a/b/g' src/a.rs src/b.rs"),
            ["/work/app/src/a.rs", "/work/app/src/b.rs"]
        );
        assert_eq!(
            targets("sed -i -e 's/a/b/' src/a.rs"),
            ["/work/app/src/a.rs"]
        );
        assert_eq!(
            targets("perl -pi -e 's/a/b/' src/a.rs src/b.rs"),
            ["/work/app/src/a.rs", "/work/app/src/b.rs"]
        );
        assert_eq!(
            targets("cp old.py tools/new.py"),
            ["/work/app/tools/new.py"]
        );
        assert_eq!(targets("mv src/a.rs src/b.rs"), ["/work/app/src/b.rs"]);
        assert_eq!(
            targets("cp a.py b.py tools"),
            ["/work/app/tools/a.py", "/work/app/tools/b.py"]
        );
        assert_eq!(
            targets("cp /t/02-graph.html docs/assets/retry/"),
            ["/work/app/docs/assets/retry/02-graph.html"]
        );
        assert_eq!(targets("mv -t lib a.rs"), ["/work/app/lib/a.rs"]);
        assert_eq!(targets("cp a.rs"), Vec::<String>::new());
        let mut state = FlowState::default();
        let set = set();
        shell(
            &set,
            &mut state,
            "rg -l old_name src | xargs sed -i 's/old_name/new_name/g'",
            Outcome::Passed,
        );
        assert!(
            state.last_edit_seq > 0,
            "an in-place edit of files from xargs is a code edit"
        );
        assert!(
            state
                .evidence
                .iter()
                .all(|record| !record.summary.contains("/work/app/s/old_name")),
            "the script of sed is no path: {:?}",
            state.evidence
        );
        let mut state = FlowState::default();
        shell(&set, &mut state, "mv src/a.rs src/b.rs", Outcome::Passed);
        assert_eq!(state.last_edit_path.as_deref(), Some("/work/app/src/b.rs"));
    }

    #[test]
    fn a_baseline_counts_only_before_the_first_edit() {
        let set = set();
        let mut state = FlowState {
            flow: Some("refactor".to_string()),
            ..FlowState::default()
        };
        set.observe(
            &mut state,
            &ToolCall::file(Tool::Edit, "src/a.rs"),
            Outcome::Passed,
            &PLACE,
            "t",
        );
        shell(&set, &mut state, "make -j8 test", Outcome::Passed);
        assert_eq!(
            stages(&set, &state),
            [
                ("baseline".to_string(), false, false),
                ("verify".to_string(), true, false),
            ]
        );
        let mut state = FlowState {
            flow: Some("refactor".to_string()),
            ..FlowState::default()
        };
        shell(&set, &mut state, "python -m pytest tests", Outcome::Passed);
        set.observe(
            &mut state,
            &ToolCall::file(Tool::Edit, "src/a.rs"),
            Outcome::Passed,
            &PLACE,
            "t",
        );
        assert_eq!(
            stages(&set, &state),
            [
                ("baseline".to_string(), true, false),
                ("verify".to_string(), false, true),
            ]
        );
    }

    #[test]
    fn a_refactor_baseline_counts_before_the_first_edit_of_the_flow_after_an_earlier_edit() {
        let set = set();
        let refactor = set
            .flows
            .iter()
            .find(|flow| flow.name == "refactor")
            .expect("refactor");
        let edit = |state: &mut FlowState| {
            set.observe(
                state,
                &ToolCall::file(Tool::Edit, "src/a.rs"),
                Outcome::Passed,
                &PLACE,
                "t",
            );
        };
        let mut state = FlowState::default();
        edit(&mut state);
        state.turn_started("t");
        read(&set, &mut state, "refactor");
        shell(&set, &mut state, "cargo test", Outcome::Passed);
        edit(&mut state);
        assert!(
            refactor.progress(&state).stages[0].met,
            "the edit of an earlier turn is not the first edit of the refactor"
        );
        let mut late = FlowState::default();
        edit(&mut late);
        late.turn_started("t");
        read(&set, &mut late, "refactor");
        edit(&mut late);
        shell(&set, &mut late, "cargo test", Outcome::Passed);
        assert!(
            !refactor.progress(&late).stages[0].met,
            "a test after the first edit of the refactor is no baseline"
        );
    }

    #[test]
    fn a_proof_command_keeps_the_line_that_runs_it_again_from_the_session_folder() {
        let set = set();
        let newest = |line: &str| {
            let mut state = FlowState::default();
            shell(&set, &mut state, line, Outcome::Passed);
            state.newest_of("test").expect("a test ran")
        };
        assert_eq!(
            newest("cargo test --all"),
            ("cargo test --all".to_string(), true)
        );
        assert_eq!(
            newest("cd web && make test"),
            ("cd web && make test".to_string(), true)
        );
        assert_eq!(
            newest("cd '/work/app/my app' && pytest -k 'slow and not db'"),
            (
                "cd 'my app' && pytest -k 'slow and not db'".to_string(),
                true
            )
        );
        assert_eq!(
            newest("cd /elsewhere && make test"),
            ("cd /elsewhere && make test".to_string(), true)
        );
        let long = format!("pytest {}", "tests/unit/test_cart.py ".repeat(5).trim_end());
        assert!(long.chars().count() > SUMMARY_CHARS);
        assert_eq!(newest(&long), (long.clone(), true), "the line is not cut");
        let mut state = FlowState::default();
        shell(&set, &mut state, "cd web && make test", Outcome::Passed);
        assert_eq!(
            state.evidence[0].summary, "make test · passed",
            "the list shows the command"
        );
    }

    #[test]
    fn the_user_opens_the_gate_and_the_fallback_flow_covers_other_sessions() {
        let mut set = set();
        let mut state = FlowState::default();
        set.observe(
            &mut state,
            &ToolCall::file(Tool::Edit, "src/a.rs"),
            Outcome::Passed,
            &PLACE,
            "t",
        );
        assert!(set.active(&state).is_empty());
        set.fallback_flow = Some("bug-fix".to_string());
        let flow = set
            .active(&state)
            .first()
            .copied()
            .expect("the fallback flow is on")
            .clone();
        assert!(matches!(flow.gate(&mut state), Gate::Refuse(_)));
        state.waive();
        assert_eq!(flow.gate(&mut state), Gate::Open);
    }

    #[test]
    fn the_state_survives_a_round_trip_and_stays_small() {
        let set = set();
        let mut state = FlowState::default();
        for index in 0..400 {
            let path = format!("src/file{index}.rs");
            set.observe(
                &mut state,
                &ToolCall::file(Tool::Edit, &path),
                Outcome::Passed,
                &PLACE,
                "t",
            );
        }
        for _ in 0..5 {
            set.observe(
                &mut state,
                &ToolCall::file(Tool::Edit, "src/same.rs"),
                Outcome::Passed,
                &PLACE,
                "t",
            );
        }
        assert_eq!(state.evidence.len(), MAX_RECORDS);
        assert_eq!(state.last_edit_seq, 405);
        assert_eq!(state.first_edit_seq, 1);
        let text = serde_json::to_string(&state).expect("the state serializes");
        let back: FlowState = serde_json::from_str(&text).expect("the state parses");
        assert_eq!(back, state);
        let empty: FlowState = serde_json::from_str("{}").expect("an empty file parses");
        assert_eq!(empty, FlowState::default());
    }

    #[test]
    fn a_flow_with_a_problem_says_why() {
        let flow: Flow = toml::from_str(
            r#"
            name = "broken"

            [[stage]]
            name = "a"
            evidence = [{ kind = "command" }]

            [[stage]]
            name = "a"

            [[stage]]
            name = "b"
            evidence = [{ kind = "edit", group = "test" }]
            "#,
        )
        .expect("the flow text parses");
        let problems = flow.problems().join(" | ");
        assert!(problems.contains("needs a `group`"), "{problems}");
        assert!(problems.contains("two stages are named `a`"), "{problems}");
        assert!(problems.contains("has no `evidence`"), "{problems}");
        assert!(problems.contains("work on `command` proofs"), "{problems}");
        let empty: Flow = toml::from_str("name = \"empty\"").expect("the flow text parses");
        assert!(empty.problems()[0].contains("no `[[stage]]`"));
    }

    fn edit(set: &FlowSet, state: &mut FlowState, path: &str) {
        set.observe(
            state,
            &ToolCall::file(Tool::Edit, path),
            Outcome::Passed,
            &PLACE,
            "t",
        );
    }

    fn read(set: &FlowSet, state: &mut FlowState, name: &str) {
        let path = PLAYBOOK.replace("bug-fix", name);
        set.observe(
            state,
            &ToolCall::file(Tool::Read, &path),
            Outcome::Passed,
            &PLACE,
            "t",
        );
    }

    /// A flow whose last stage wants a read that `globs` names; with `any`, a first stage wants any read.
    fn reads(globs: &[&str], any: bool) -> FlowSet {
        let globs: Vec<String> = globs.iter().map(|glob| format!("\"{glob}\"")).collect();
        let first = if any {
            "[[stage]]\nname = \"any\"\nevidence = [{ kind = \"read\" }]\n"
        } else {
            ""
        };
        let flow: Flow = toml::from_str(&format!(
            "name = \"reading\"\n{first}[[stage]]\nname = \"docs\"\nrequired = true\nevidence = [{{ kind = \"read\", path_glob = [{}] }}]\n",
            globs.join(", ")
        ))
        .expect("parses");
        FlowSet {
            flows: vec![flow],
            fallback_flow: Some("reading".to_string()),
            ..FlowSet::default()
        }
    }

    fn docs_met(set: &FlowSet, path: &str) -> bool {
        let mut state = FlowState::default();
        set.observe(
            &mut state,
            &ToolCall::file(Tool::Read, path),
            Outcome::Passed,
            &PLACE,
            "t",
        );
        let stages = set.active(&state)[0].progress(&state).stages;
        stages.last().is_some_and(|stage| stage.met)
    }

    #[test]
    fn a_relative_read_glob_matches_files_of_the_project_at_any_depth() {
        let set = reads(&["docs/**"], false);
        assert!(
            docs_met(&set, "docs/guide.md"),
            "a read inside the project meets the stage"
        );
        assert!(docs_met(&set, "/work/app/docs/guide.md"));
        assert!(
            docs_met(&set, "/work/app/web/docs/a.md"),
            "at any depth of the project"
        );
        assert!(!docs_met(&set, "src/main.rs"));
    }

    #[test]
    fn an_absolute_read_glob_still_matches_the_full_path() {
        let set = reads(&["/work/app/docs/**"], false);
        assert!(docs_met(&set, "docs/guide.md"));
        assert!(docs_met(&set, "/work/app/docs/guide.md"));
        let outside = reads(&["/srv/specs/**"], false);
        assert!(
            docs_met(&outside, "/srv/specs/api.md"),
            "an absolute glob reaches outside the project"
        );
    }

    #[test]
    fn a_read_outside_the_project_does_not_match_a_relative_glob() {
        let set = reads(&["docs/**"], true);
        assert!(!docs_met(&set, "/other/docs/guide.md"));
        assert!(!docs_met(&set, "/home/jane/docs/notes.md"));
        assert!(!docs_met(&set, "../docs/guide.md"));
    }

    #[test]
    fn a_second_playbook_adds_its_flow_and_both_must_be_met() {
        let set = set();
        let mut state = FlowState::default();
        read(&set, &mut state, "bug-fix");
        read(&set, &mut state, "refactor");
        let names: Vec<&str> = set
            .active(&state)
            .iter()
            .map(|flow| flow.name.as_str())
            .collect();
        assert_eq!(names, ["bug-fix", "refactor"]);
        edit(&set, &mut state, "src/a.rs");
        let Gate::Refuse(message) = set.gate(&mut state) else {
            panic!("an edit without a test is refused");
        };
        assert!(
            message.contains("flow `bug-fix`: stage `verify`"),
            "{message}"
        );
        assert!(
            message.contains("flow `refactor`: stage `verify`"),
            "{message}"
        );
        state.turn_started("t");
        shell(&set, &mut state, "cargo test", Outcome::Passed);
        assert_eq!(set.gate(&mut state), Gate::Open);
    }

    /// The test set with the fallback flow `edit-check` of the built-in pack.
    fn with_fallback() -> FlowSet {
        let mut set = set();
        let fallback: Flow = toml::from_str(
            "name = \"edit-check\"\n[[stage]]\nname = \"verify\"\nrequired = true\nevidence = [{ kind = \"command\", group = \"test\", result = \"passed\", after = \"last-edit\" }]\n",
        )
        .expect("parses");
        set.flows.push(fallback);
        set.fallback_flow = Some("edit-check".to_string());
        set
    }

    #[test]
    fn a_flow_with_proof_ends_at_the_next_turn_and_a_new_read_starts_it_again() {
        let set = with_fallback();
        let mut state = FlowState::default();
        state.turn_started("t");
        read(&set, &mut state, "bug-fix");
        shell(&set, &mut state, "cargo test login", Outcome::Failed);
        edit(&set, &mut state, "src/a.rs");
        state.turn_started("t");
        assert_eq!(
            set.end_done(&mut state, "t"),
            Vec::<String>::new(),
            "a stage that is due keeps its flow"
        );
        shell(&set, &mut state, "cargo test", Outcome::Passed);
        state.turn_started("t");
        assert_eq!(set.end_done(&mut state, "t"), ["bug-fix"]);
        assert!(state.flow_names().is_empty() && state.flow_started.is_empty());
        let ended = state.trace.last().expect("the end of the flow");
        assert_eq!(
            (
                ended.kind.as_str(),
                ended.trigger.as_deref(),
                ended.flow.as_deref(),
                ended.turn
            ),
            ("end", Some("done"), Some("bug-fix"), 3)
        );
        let names: Vec<&str> = set
            .active(&state)
            .iter()
            .map(|flow| flow.name.as_str())
            .collect();
        assert_eq!(names, ["edit-check"]);
        set.note_fallback(&mut state, "fallback_flow", None, "t");
        assert_eq!(
            state.started_by("edit-check").map(|choice| choice.turn),
            Some(3),
            "the fallback is noted again after a flow ended"
        );
        read(&set, &mut state, "bug-fix");
        assert_eq!(state.flow_names(), ["bug-fix"]);
        assert_eq!(
            state.started_by("bug-fix").map(|choice| choice.turn),
            Some(3)
        );
        edit(&set, &mut state, "src/b.rs");
        assert!(matches!(set.gate(&mut state), Gate::Refuse(_)));
    }

    #[test]
    fn a_flow_whose_tests_passed_before_its_first_edit_stays_on() {
        let set = set();
        let mut state = FlowState::default();
        state.turn_started("t");
        read(&set, &mut state, "refactor");
        shell(&set, &mut state, "cargo test", Outcome::Passed);
        let refactor = set
            .flows
            .iter()
            .find(|flow| flow.name == "refactor")
            .expect("refactor");
        assert!(refactor
            .progress(&state)
            .stages
            .iter()
            .all(|stage| stage.met));
        state.turn_started("t");
        assert_eq!(
            set.end_done(&mut state, "t"),
            Vec::<String>::new(),
            "the work has not started"
        );
        edit(&set, &mut state, "src/a.rs");
        shell(&set, &mut state, "cargo test", Outcome::Passed);
        state.turn_started("t");
        assert_eq!(set.end_done(&mut state, "t"), ["refactor"]);
    }

    #[test]
    fn a_playbook_read_again_keeps_its_flow_whatever_the_order_of_the_reads() {
        let set = set();
        for order in [["bug-fix", "refactor"], ["refactor", "bug-fix"]] {
            let mut state = FlowState::default();
            state.turn_started("t");
            read(&set, &mut state, "bug-fix");
            state.turn_started("t");
            for name in order {
                read(&set, &mut state, name);
            }
            assert_eq!(state.flow_names().len(), 2, "{order:?}: {:?}", state.flows);
        }
    }

    #[test]
    fn flows_that_end_and_start_again_keep_the_trace_small() {
        let set = set();
        let mut state = FlowState::default();
        for turn in 0..200 {
            state.turn_started("t");
            let name = if turn % 2 == 0 { "bug-fix" } else { "refactor" };
            read(&set, &mut state, name);
        }
        assert_eq!(state.trace.len(), TRACE_KEPT);
        let last = state.trace.last().expect("the newest step");
        assert_eq!(
            (last.kind.as_str(), last.flow.as_deref(), last.turn),
            ("flow", Some("refactor"), 200)
        );
        assert!(state
            .trace
            .iter()
            .any(|choice| choice.kind == "end" && choice.turn == 200));
        assert_eq!(
            state.started_by("bug-fix").map(|choice| choice.turn),
            Some(199)
        );
    }

    #[test]
    fn a_design_stays_on_until_the_user_answers_and_ends_at_the_turn_of_the_answer() {
        let set = set();
        let mut state = FlowState::default();
        state.turn_started("t");
        read(&set, &mut state, "design");
        edit(&set, &mut state, "docs/design.md");
        let design = set
            .flows
            .iter()
            .find(|flow| flow.name == "design")
            .expect("design");
        assert!(design.waits_for_user(&state) && !design.done(&state));
        assert_eq!(set.end_done(&mut state, "t"), Vec::<String>::new());
        let code = ToolCall::file(Tool::Write, "src/app.rs");
        assert!(set.hold(&state, &code, &PLACE).is_some());
        state.turn_started("t");
        assert!(!design.waits_for_user(&state) && design.done(&state));
        assert_eq!(set.end_done(&mut state, "t"), ["design"]);
        assert_eq!(set.hold(&state, &code, &PLACE), None);
    }

    #[test]
    fn a_flow_name_that_no_pack_has_leaves_the_fallback_on() {
        let set = with_fallback();
        let mut state = FlowState::default();
        state.turn_started("t");
        state.flows = vec!["ghost".to_string()];
        let names: Vec<&str> = set
            .active(&state)
            .iter()
            .map(|flow| flow.name.as_str())
            .collect();
        assert_eq!(names, ["edit-check"]);
        set.note_fallback(&mut state, "fallback_flow", None, "t");
        assert_eq!(
            state.started_by("edit-check").map(|choice| choice.turn),
            Some(1)
        );
    }

    #[test]
    fn a_session_that_goes_on_without_the_user_ends_a_waiting_flow_one_time_and_notes_it() {
        let set = set();
        let mut state = FlowState::default();
        state.turn_started("t");
        read(&set, &mut state, "bug-fix");
        read(&set, &mut state, "design");
        assert_eq!(set.end_waiting(&mut state, "t"), ["design"]);
        assert_eq!(state.flow_names(), ["bug-fix"]);
        let ended = state.trace.last().expect("the end of design");
        assert_eq!(
            (
                ended.kind.as_str(),
                ended.flow.as_deref(),
                ended.trigger.as_deref()
            ),
            ("end", Some("design"), Some("keep-going"))
        );
        let steps = state.trace.len();
        assert_eq!(set.end_waiting(&mut state, "t"), Vec::<String>::new());
        assert_eq!(state.trace.len(), steps);
    }

    #[test]
    fn a_proof_after_a_stage_waits_for_the_first_proof_of_that_stage() {
        let flow: Flow = toml::from_str(
            "name = \"x\"\n[[stage]]\nname = \"figure\"\nevidence = [{ kind = \"edit\" }]\n[[stage]]\nname = \"agreed\"\nevidence = [{ kind = \"prompt\", after_stage = \"figure\" }]\n",
        )
        .expect("parses");
        assert_eq!(flow.problems(), Vec::<String>::new());
        let mut state = FlowState::default();
        state.turn_started("t");
        let met = |state: &FlowState| -> Vec<bool> {
            flow.progress(state)
                .stages
                .iter()
                .map(|stage| stage.met)
                .collect()
        };
        assert_eq!(met(&state), [false, false], "an answer before the figure");
        let set = FlowSet {
            flows: vec![flow.clone()],
            ..set()
        };
        edit(&set, &mut state, "src/a.rs");
        assert_eq!(met(&state), [true, false]);
        state.ceiba_turn_started("t");
        assert_eq!(met(&state), [true, false], "a prompt of Ceiba");
        state.turn_started("t");
        assert_eq!(met(&state), [true, true]);
        edit(&set, &mut state, "src/b.rs");
        assert_eq!(met(&state), [true, true], "a later edit keeps the answer");
        assert!(flow.progress(&state).stages[1].missing.is_empty());
        let wrong: Flow = toml::from_str(
            "name = \"y\"\n[[stage]]\nname = \"agreed\"\nevidence = [{ kind = \"prompt\", after_stage = \"figure\" }]\n[[stage]]\nname = \"figure\"\nevidence = [{ kind = \"edit\" }]\n",
        )
        .expect("parses");
        assert_eq!(
            wrong.problems(),
            ["stage `agreed`: `after_stage` names `figure`, which is not an earlier stage of this flow"]
        );
    }

    #[test]
    fn a_playbook_read_in_a_later_turn_ends_the_flows_of_earlier_turns() {
        let set = with_fallback();
        let mut state = FlowState::default();
        state.turn_started("t");
        read(&set, &mut state, "bug-fix");
        read(&set, &mut state, "refactor");
        assert_eq!(
            state.flow_names(),
            ["bug-fix", "refactor"],
            "the playbooks of one turn all apply"
        );
        state.turn_started("t");
        read(&set, &mut state, "refactor");
        assert_eq!(
            state.flow_names(),
            ["refactor"],
            "the flow of the playbook read again stays"
        );
        let ended = state
            .trace
            .iter()
            .rev()
            .find(|choice| choice.kind == "end")
            .expect("the end of bug-fix");
        assert_eq!(
            (
                ended.flow.as_deref(),
                ended.trigger.as_deref(),
                ended.playbook.as_deref(),
                ended.turn
            ),
            (Some("bug-fix"), Some("playbook"), Some("refactor"), 2)
        );
        edit(&set, &mut state, "src/a.rs");
        state.turn_started("t");
        read(&set, &mut state, "investigate");
        assert!(state.flow_names().is_empty(), "{:?}", state.flows);
        let Gate::Refuse(message) = set.gate(&mut state) else {
            panic!("the edit of an earlier turn still asks for a test");
        };
        assert!(
            message.contains("flow `edit-check`: stage `verify`"),
            "{message}"
        );
    }

    #[test]
    fn a_state_file_from_before_flows_stacked_still_names_its_flow() {
        let old: FlowState =
            serde_json::from_str(r#"{"flow":"bug-fix"}"#).expect("old state parses");
        assert_eq!(old.flow_names(), ["bug-fix"]);
        assert_eq!(set().active(&old).len(), 1);
    }

    #[test]
    fn only_a_command_that_reads_a_playbook_turns_its_flow_on() {
        let set = set();
        let mut state = FlowState::default();
        assert!(
            !shell(
                &set,
                &mut state,
                &format!("ls -l {PLAYBOOK}"),
                Outcome::Passed
            )
            .flow_changed
        );
        assert!(
            !shell(
                &set,
                &mut state,
                &format!("wc -l {PLAYBOOK}"),
                Outcome::Passed
            )
            .flow_changed
        );
        assert!(
            shell(
                &set,
                &mut state,
                &format!("cat {PLAYBOOK}"),
                Outcome::Passed
            )
            .flow_changed
        );
    }

    #[test]
    fn sed_turns_a_flow_on_when_it_prints_the_playbook_and_not_when_it_edits_it() {
        let set = set();
        let mut edited = FlowState::default();
        let line = format!("sed -i '' 's/a/b/' {PLAYBOOK}");
        assert!(!shell(&set, &mut edited, &line, Outcome::Passed).flow_changed);
        let mut printed = FlowState::default();
        let line = format!("sed -n '1,200p' {PLAYBOOK}");
        assert!(shell(&set, &mut printed, &line, Outcome::Passed).flow_changed);
        let mut awked = FlowState::default();
        let line = format!("awk 'NR <= 200' {PLAYBOOK}");
        assert!(shell(&set, &mut awked, &line, Outcome::Passed).flow_changed);
    }

    #[test]
    fn only_code_inside_the_session_folder_asks_for_a_test() {
        let set = set();
        let mut state = FlowState::default();
        read(&set, &mut state, "bug-fix");
        edit(&set, &mut state, "docs/design.md");
        edit(&set, &mut state, "README.md");
        shell(
            &set,
            &mut state,
            "echo x > /tmp/scratch.json",
            Outcome::Passed,
        );
        shell(
            &set,
            &mut state,
            "printf x > \"$HOME/sim/inbox.json\"",
            Outcome::Passed,
        );
        assert_eq!(
            state.last_edit_seq, 0,
            "documents and outside files are not code edits"
        );
        assert_eq!(set.gate(&mut state), Gate::Open);
        assert!(
            state
                .evidence
                .iter()
                .any(|record| record.doc
                    && record.path.as_deref() == Some("/work/app/docs/design.md"))
        );
        assert!(!state.evidence.iter().any(|record| record
            .path
            .as_deref()
            .is_some_and(|path| path.starts_with("/tmp"))));
        edit(&set, &mut state, "src/a.rs");
        assert!(matches!(set.gate(&mut state), Gate::Refuse(_)));
    }

    #[test]
    fn the_refusal_names_the_last_code_edit() {
        let set = set();
        let mut state = FlowState::default();
        read(&set, &mut state, "bug-fix");
        set.observe(
            &mut state,
            &ToolCall::file(Tool::Edit, "src/a.rs"),
            Outcome::Passed,
            &PLACE,
            "2026-11-23T21:04:18+09:00",
        );
        edit(&set, &mut state, "docs/notes.md");
        let Gate::Refuse(message) = set.gate(&mut state) else {
            panic!("an edit without a test is refused");
        };
        assert!(
            message
                .contains("The last edit was `/work/app/src/a.rs` at 2026-11-23T21:04:18+09:00."),
            "{message}"
        );
    }

    #[test]
    fn a_new_turn_clears_the_missing_proof_of_the_last_turn() {
        let set = set();
        let mut state = FlowState::default();
        read(&set, &mut state, "bug-fix");
        edit(&set, &mut state, "src/a.rs");
        assert!(matches!(set.gate(&mut state), Gate::Refuse(_)));
        assert!(matches!(set.gate(&mut state), Gate::NoProof(_)));
        assert!(state.no_proof);
        state.turn_started("t");
        assert!(!state.no_proof);
    }

    #[test]
    fn a_design_holds_code_edits_until_the_user_answers() {
        let set = set();
        let mut state = FlowState::default();
        state.turn_started("t");
        read(&set, &mut state, "design");
        let code = ToolCall::file(Tool::Write, "src/app.rs");
        let doc = ToolCall::file(Tool::Write, "docs/design.md");
        let (rule, message) = set
            .hold(&state, &code, &PLACE)
            .expect("code waits for the answer");
        assert_eq!(rule, "flow:design");
        assert!(
            message.contains("stage `agreed`") && message.contains("src/app.rs"),
            "{message}"
        );
        assert_eq!(set.hold(&state, &doc, &PLACE), None);
        assert!(set
            .hold(&state, &ToolCall::shell("echo x > src/app.rs"), &PLACE)
            .is_some());
        assert_eq!(
            set.hold(&state, &ToolCall::shell("cargo test"), &PLACE),
            None
        );
        edit(&set, &mut state, "docs/design.md");
        assert_eq!(
            set.gate(&mut state),
            Gate::Open,
            "the end of a turn never waits for the user"
        );
        state.turn_started("t");
        assert_eq!(set.hold(&state, &code, &PLACE), None);
        let design = set.active(&state)[0].progress(&state);
        assert!(design.stages.iter().all(|stage| stage.met), "{design:?}");
    }

    #[test]
    fn a_variable_set_on_the_same_line_tells_where_a_file_is_written() {
        let set = set();
        let mut state = FlowState::default();
        read(&set, &mut state, "design");
        let line =
            "S=/private/tmp/scratch; sed -n p docs/a.html > $S/wf.js && node --check $S/wf.js";
        assert_eq!(
            set.hold(&state, &ToolCall::shell(line), &PLACE),
            None,
            "a scratch file outside the folder is not code"
        );
        shell(&set, &mut state, line, Outcome::Passed);
        assert_eq!(state.last_edit_seq, 0);
        let inside = "D=src; echo x > ${D}/app.rs";
        assert!(set.hold(&state, &ToolCall::shell(inside), &PLACE).is_some());
        assert_eq!(
            set.hold(&state, &ToolCall::shell("echo x > $UNKNOWN/app.rs"), &PLACE),
            None,
            "Ceiba cannot place a path with an unknown variable, so it holds nothing"
        );
    }

    #[test]
    fn a_write_after_cd_is_judged_in_the_folder_the_line_moved_to() {
        let set = set();
        let mut state = FlowState::default();
        read(&set, &mut state, "design");
        let outside = "cd /private/tmp/x && echo a > out.html";
        assert_eq!(set.hold(&state, &ToolCall::shell(outside), &PLACE), None);
        shell(&set, &mut state, outside, Outcome::Passed);
        assert_eq!(
            state.last_edit_seq, 0,
            "a file outside the session folder is not a code edit"
        );
        let unsure = "cd /private/tmp/x; echo a > out.html";
        assert!(
            set.hold(&state, &ToolCall::shell(unsure), &PLACE).is_some(),
            "after `;` the cd may have failed"
        );
        let inside = "cd src && echo a > lib.rs";
        assert!(set.hold(&state, &ToolCall::shell(inside), &PLACE).is_some());
        shell(&set, &mut state, inside, Outcome::Passed);
        assert_eq!(
            state.last_edit_path.as_deref(),
            Some("/work/app/src/lib.rs")
        );
    }

    #[test]
    fn a_write_to_a_path_that_names_an_unset_variable_is_noted_and_is_not_an_edit() {
        let set = set();
        let mut state = FlowState::default();
        read(&set, &mut state, "design");
        for line in [
            "T=$(mktemp -d) && echo x > $T/v6-b.html",
            "echo x > $dp_log_tmp/main.tf",
            "tee \"${OUT}/a.rs\" < a.rs",
        ] {
            assert_eq!(
                set.hold(&state, &ToolCall::shell(line), &PLACE),
                None,
                "{line}"
            );
            shell(&set, &mut state, line, Outcome::Passed);
            assert_eq!(state.last_edit_seq, 0, "{line}");
        }
        assert_eq!(
            state
                .unplaced
                .as_ref()
                .map(|unplaced| unplaced.target.as_str()),
            Some("${OUT}/a.rs")
        );
        // A variable that the line sets to a plain value is placed, and its write is an edit.
        let known = "T=src; echo x > $T/lib.rs";
        assert!(set.hold(&state, &ToolCall::shell(known), &PLACE).is_some());
        shell(&set, &mut state, known, Outcome::Passed);
        assert_eq!(
            state.last_edit_path.as_deref(),
            Some("/work/app/src/lib.rs")
        );
        // A patch changes files that it does not name, so a variable in its input changes nothing.
        let patch = "patch -p1 < $TMPDIR/x.diff";
        assert!(set.hold(&state, &ToolCall::shell(patch), &PLACE).is_some());
        let before = state.last_edit_seq;
        shell(&set, &mut state, patch, Outcome::Passed);
        assert!(state.last_edit_seq > before);
    }

    /// The flows of `set()`, the fallback flow `edit-check`, and `code` as the list of code files.
    fn checked(code: &[&str]) -> FlowSet {
        let check: Flow = toml::from_str(
            r#"
            name = "edit-check"

            [[stage]]
            name = "verify"
            required = true
            evidence = [{ kind = "command", group = "test", result = "passed", after = "last-edit" }]
            "#,
        )
        .expect("the flow text parses");
        let mut set = set();
        set.flows.push(check);
        set.fallback_flow = Some("edit-check".to_string());
        set.code = code.iter().map(ToString::to_string).collect();
        set
    }

    /// True when an edit started a flow, as the fallback flow does at the first code edit.
    fn started_by_an_edit(state: &FlowState) -> bool {
        state
            .trace
            .iter()
            .any(|choice| choice.trigger.as_deref() == Some("edit"))
    }

    #[test]
    fn a_file_that_is_neither_a_document_nor_code_asks_for_no_test() {
        let set = checked(&["*.py"]);
        let mut state = FlowState::default();
        edit(&set, &mut state, "page.html");
        assert_eq!(state.last_edit_seq, 0);
        assert_eq!(set.gate(&mut state), Gate::Open);
        assert!(!started_by_an_edit(&state));
        assert!(
            state.evidence.iter().any(|record| record.kind == Kind::Edit
                && record.other
                && !record.doc
                && record.path.as_deref() == Some("/work/app/page.html")),
            "the edit is recorded as another file: {:?}",
            state.evidence
        );
    }

    #[test]
    fn a_file_of_the_code_list_asks_for_a_test() {
        let set = checked(&["*.py"]);
        let mut state = FlowState::default();
        edit(&set, &mut state, "app.py");
        assert!(started_by_an_edit(&state));
        assert!(matches!(set.gate(&mut state), Gate::Refuse(_)));
        state.turn_started("t");
        shell(&set, &mut state, "pytest", Outcome::Passed);
        assert_eq!(set.gate(&mut state), Gate::Open);
    }

    #[test]
    fn an_edit_of_another_file_after_a_passing_test_keeps_the_gate_open() {
        let set = checked(&["*.py"]);
        let mut state = FlowState::default();
        edit(&set, &mut state, "app.py");
        shell(&set, &mut state, "pytest", Outcome::Passed);
        edit(&set, &mut state, "page.html");
        assert_eq!(state.last_edit_path.as_deref(), Some("/work/app/app.py"));
        assert_eq!(set.gate(&mut state), Gate::Open);
    }

    #[test]
    fn a_file_that_both_lists_name_is_a_document() {
        let set = checked(&["*.py"]);
        let mut state = FlowState::default();
        edit(&set, &mut state, "docs/example.py");
        assert_eq!(state.last_edit_seq, 0);
        assert!(state
            .evidence
            .iter()
            .any(|record| record.doc && !record.other));
        assert_eq!(set.gate(&mut state), Gate::Open);
    }

    #[test]
    fn an_empty_code_list_counts_every_file_that_is_not_a_document_as_code() {
        let set = checked(&[]);
        let mut state = FlowState::default();
        edit(&set, &mut state, "page.html");
        assert!(state.last_edit_seq > 0);
        assert!(started_by_an_edit(&state));
        assert!(matches!(set.gate(&mut state), Gate::Refuse(_)));
    }

    #[test]
    fn a_design_holds_every_file_that_is_not_a_document_whatever_the_code_list_says() {
        let set = checked(&["*.py"]);
        let mut state = FlowState::default();
        read(&set, &mut state, "design");
        for path in ["site/index.html", "Makefile", "app.py"] {
            let hold = set.hold(&state, &ToolCall::file(Tool::Write, path), &PLACE);
            assert!(
                hold.as_ref()
                    .is_some_and(|(_, message)| message
                        .contains("edits of files that are not documents wait")),
                "{path}: {hold:?}"
            );
        }
        assert_eq!(
            set.hold(
                &state,
                &ToolCall::file(Tool::Write, "docs/design.md"),
                &PLACE
            ),
            None
        );
        assert_eq!(
            set.hold(
                &state,
                &ToolCall::file(Tool::Write, "/tmp/page.html"),
                &PLACE
            ),
            None,
            "a file outside the session folder"
        );
    }

    #[test]
    fn a_command_that_changes_files_it_does_not_name_counts_as_code() {
        let set = checked(&["*.py"]);
        for line in ["patch -p1 < fix.diff", "git apply x.patch"] {
            let mut state = FlowState::default();
            shell(&set, &mut state, line, Outcome::Passed);
            assert!(state.last_edit_seq > 0, "{line}");
            assert!(matches!(set.gate(&mut state), Gate::Refuse(_)), "{line}");
        }
    }

    #[test]
    fn a_document_folder_counts_at_any_depth_of_the_session_folder() {
        let set = set();
        let mut state = FlowState::default();
        read(&set, &mut state, "design");
        let nested = ToolCall::file(Tool::Write, "LinkShelf/docs/ux-wireframes.html");
        assert_eq!(
            set.hold(&state, &nested, &PLACE),
            None,
            "a nested docs folder holds documents"
        );
        assert!(set
            .hold(
                &state,
                &ToolCall::file(Tool::Write, "LinkShelf/src/docs.rs"),
                &PLACE
            )
            .is_some());
        edit(&set, &mut state, "LinkShelf/docs/ux-wireframes.html");
        assert_eq!(state.last_edit_seq, 0);
        let design = set.active(&state)[0].progress(&state);
        assert!(
            design.stages[0].met,
            "the shape stage counts the nested document: {design:?}"
        );
    }

    fn proving() -> FlowSet {
        let row = |paths: &str, group: &str, folder: Option<&str>| ProofRule {
            paths: vec![paths.to_string()],
            group: group.to_string(),
            folder: folder.map(str::to_string),
        };
        let mut set = set();
        set.code = vec!["*.rs".to_string()];
        set.groups.insert(
            "terraform".to_string(),
            vec![
                "terraform fmt".to_string(),
                "terraform validate".to_string(),
            ],
        );
        set.groups
            .insert("capture".to_string(), vec!["shot".to_string()]);
        set.groups
            .insert("other".to_string(), vec!["other".to_string()]);
        set.proofs = vec![
            row("*.tf", "terraform", None),
            row("*.html", "capture", Some("/work")),
            row("*.html", "other", Some("~/else")),
        ];
        set
    }

    #[test]
    fn an_edit_of_a_file_in_the_proof_table_asks_for_a_command_of_its_group() {
        let set = proving();
        let mut state = FlowState::default();
        let run = |state: &mut FlowState, call: ToolCall, outcome: Outcome| {
            set.observe(state, &call, outcome, &PLACE, "t");
        };
        assert_eq!(set.gate(&mut state), Gate::Open);
        run(
            &mut state,
            ToolCall::file(Tool::Edit, "infra/main.tf"),
            Outcome::Passed,
        );
        let Gate::Refuse(message) = set.gate(&mut state) else {
            panic!("an edit of a Terraform file ends the turn without proof");
        };
        assert!(
            message.contains("Ceiba proof `terraform`: no proof.")
                && message.contains("a `terraform` command that passed after the last edit of `/work/app/infra/main.tf`, such as `terraform fmt`"),
            "{message}"
        );
        let due = set.due(&state);
        assert_eq!(
            (due[0].0.name.as_str(), due[0].1.as_str()),
            ("terraform", "flows/_commands.toml proof `terraform`")
        );
        state.turn_started("t");
        run(
            &mut state,
            ToolCall::shell("terraform fmt -check"),
            Outcome::Failed,
        );
        assert!(matches!(set.gate(&mut state), Gate::Refuse(_)));
        state.turn_started("t");
        run(
            &mut state,
            ToolCall::shell("terraform -chdir=infra validate"),
            Outcome::Passed,
        );
        assert_eq!(set.gate(&mut state), Gate::Open);
        let stages = set.proof_stages(&state);
        assert!(stages[0].met && stages[0].proof.is_some());
        run(
            &mut state,
            ToolCall::file(Tool::Edit, "infra/main.tf"),
            Outcome::Passed,
        );
        assert!(
            matches!(set.gate(&mut state), Gate::Refuse(_)),
            "a later edit asks again"
        );
    }

    #[test]
    fn a_proof_row_holds_in_its_folder_and_never_for_a_document() {
        let set = proving();
        let mut state = FlowState::default();
        for path in [
            "docs/report.html",
            "README.md",
            "/elsewhere/page.html",
            "src/lib.txt",
        ] {
            set.observe(
                &mut state,
                &ToolCall::file(Tool::Write, path),
                Outcome::Passed,
                &PLACE,
                "t",
            );
        }
        assert!(state.proof_edits.is_empty(), "{:?}", state.proof_edits);
        set.observe(
            &mut state,
            &ToolCall::shell("echo x > page.html"),
            Outcome::Passed,
            &PLACE,
            "t",
        );
        let groups: Vec<&str> = state.proof_edits.keys().map(String::as_str).collect();
        assert_eq!(
            groups,
            ["capture"],
            "the row of another folder does not hold here"
        );
        let Gate::Refuse(message) = set.gate(&mut state) else {
            panic!("the page has no capture");
        };
        assert!(message.contains("a `capture` command"), "{message}");
        assert_eq!(state.refused_this_turn, 1);
        assert!(matches!(set.gate(&mut state), Gate::NoProof(_)));
        let older: FlowState =
            serde_json::from_str(r#"{"flow":"bug-fix","turn":2}"#).expect("reads");
        assert!(older.proof_edits.is_empty());
    }

    #[test]
    fn a_finish_condition_is_a_proof_of_every_file_that_is_not_a_document() {
        let mut set = proving();
        set.with_finish("make check");
        let mut state = FlowState::default();
        let run = |state: &mut FlowState, call: ToolCall, outcome: Outcome| {
            set.observe(state, &call, outcome, &PLACE, "t");
        };
        run(
            &mut state,
            ToolCall::file(Tool::Write, "docs/notes.md"),
            Outcome::Passed,
        );
        assert_eq!(
            set.gate(&mut state),
            Gate::Open,
            "a document asks for nothing"
        );
        run(
            &mut state,
            ToolCall::file(Tool::Write, "web/deep/page.css"),
            Outcome::Passed,
        );
        let Gate::Refuse(message) = set.gate(&mut state) else {
            panic!("the finish condition has not passed");
        };
        assert!(
            message.contains("a `finish` command that passed after the last edit of `/work/app/web/deep/page.css`, such as `make check`"),
            "{message}"
        );
        state.turn_started("t");
        run(&mut state, ToolCall::shell("make build"), Outcome::Passed);
        assert!(
            matches!(set.gate(&mut state), Gate::Refuse(_)),
            "another target is not the condition"
        );
        state.turn_started("t");
        run(&mut state, ToolCall::shell("make check"), Outcome::Passed);
        assert_eq!(set.gate(&mut state), Gate::Open);
    }

    #[test]
    fn a_session_that_keeps_going_is_refused_up_to_its_tries_in_one_turn() {
        let set = set();
        let mut state = FlowState::default();
        set.observe(
            &mut state,
            &ToolCall::file(Tool::Read, PLAYBOOK),
            Outcome::Passed,
            &PLACE,
            "t",
        );
        set.observe(
            &mut state,
            &ToolCall::file(Tool::Edit, "src/lib.rs"),
            Outcome::Passed,
            &PLACE,
            "t",
        );
        for _ in 0..3 {
            assert!(matches!(set.gate_until(&mut state, 3), Gate::Refuse(_)));
        }
        assert!(matches!(set.gate_until(&mut state, 3), Gate::NoProof(_)));
        assert_eq!(state.refused_this_turn, 3);
        state.turn_started("2026-11-25T10:00:00+09:00");
        assert_eq!(state.turn_at.as_deref(), Some("2026-11-25T10:00:00+09:00"));
        assert!(
            matches!(set.gate_until(&mut state, 0), Gate::Refuse(_)),
            "at least one refusal"
        );
        assert!(matches!(set.gate_until(&mut state, 0), Gate::NoProof(_)));
        assert_eq!(set.waiting_flows(), ["design"]);
        let mut both = FlowState {
            flows: vec!["design".to_string(), "bug-fix".to_string()],
            flow: Some("bug-fix".to_string()),
            ..FlowState::default()
        };
        both.leave(&set.waiting_flows());
        assert_eq!(
            (both.flows.clone(), both.flow.as_deref()),
            (vec!["bug-fix".to_string()], Some("bug-fix"))
        );
    }
}
