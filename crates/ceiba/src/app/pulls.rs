//! The open pull requests of a folder, in the order they can merge, each with the verdict of the session that made it.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};

use ceiba_core::Agent;
use serde_json::Value;

use crate::hook::read_flow;

/// How often the pull requests of the folder are read again.
const READ_EVERY: Duration = Duration::from_secs(60);

/// How the checks of a pull request stand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Checks {
    /// The pull request has no check.
    None,
    Running,
    Pass,
    Fail,
}

/// What Ceiba knows about the proof of a pull request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PullVerdict {
    /// No verifier ran for the branch.
    None,
    /// The named CLI ran the proof again on this commit and it passed.
    Verified(String),
    /// The named CLI could not repeat the proof on this commit.
    NotVerified(String),
    /// A verifier ran on another commit of the branch, so its verdict does not hold.
    Cleared,
    /// The pull request it is based on, by number, is not verified.
    Waiting(u64),
}

/// A pull request as `gh pr list` gives it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pull {
    pub number: u64,
    pub branch: String,
    pub base: String,
    pub head: String,
    pub checks: Checks,
}

/// The verdict of a session with the branch and the commit it was made on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchVerdict {
    pub branch: String,
    pub head: String,
    pub by: String,
    pub passed: bool,
    pub session: String,
}

/// One pull request as the list shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRow {
    /// Its place in the merge order, counted from 1.
    pub order: usize,
    pub number: u64,
    pub branch: String,
    /// What it is based on: a branch, or `#412` for another open pull request.
    pub base: String,
    pub verdict: PullVerdict,
    pub checks: Checks,
    /// What comes next for it, such as `ready to merge`.
    pub next: String,
    /// The session whose verdict the row shows.
    pub session: Option<String>,
}

/// The state of the checks in the `statusCheckRollup` of a pull request: a failure wins, then a check that still runs.
fn checks_of(rollup: &Value) -> Checks {
    let Some(checks) = rollup.as_array().filter(|checks| !checks.is_empty()) else {
        return Checks::None;
    };
    let text = |check: &Value, key: &str| {
        check
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let failed = |check: &Value| {
        let end = text(check, "conclusion");
        let state = text(check, "state");
        matches!(
            end.as_str(),
            "FAILURE" | "TIMED_OUT" | "CANCELLED" | "ACTION_REQUIRED" | "STARTUP_FAILURE"
        ) || matches!(state.as_str(), "FAILURE" | "ERROR")
    };
    let running = |check: &Value| {
        let status = text(check, "status");
        let state = text(check, "state");
        (!status.is_empty() && status != "COMPLETED")
            || matches!(state.as_str(), "PENDING" | "EXPECTED")
    };
    if checks.iter().any(failed) {
        Checks::Fail
    } else if checks.iter().any(running) {
        Checks::Running
    } else {
        Checks::Pass
    }
}

/// Reads the answer of `gh pr list --json number,headRefName,baseRefName,headRefOid,statusCheckRollup`; text that is not that JSON gives no pull request.
pub fn parse_pulls(json: &str) -> Vec<Pull> {
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(json) else {
        return Vec::new();
    };
    let text = |item: &Value, key: &str| {
        item.get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    items
        .iter()
        .filter_map(|item| {
            Some(Pull {
                number: item.get("number")?.as_u64()?,
                branch: text(item, "headRefName"),
                base: text(item, "baseRefName"),
                head: text(item, "headRefOid"),
                checks: checks_of(item.get("statusCheckRollup").unwrap_or(&Value::Null)),
            })
        })
        .collect()
}

/// Puts the pull requests in merge order, a pull request right after the one it is based on, and gives each its verdict.
pub fn pull_rows(pulls: &[Pull], verdicts: &[BranchVerdict]) -> Vec<PullRow> {
    let parent = |pull: &Pull| {
        pulls
            .iter()
            .find(|other| other.number != pull.number && other.branch == pull.base)
    };
    let own = |pull: &Pull| -> (PullVerdict, Option<String>) {
        let on_branch: Vec<&BranchVerdict> = verdicts
            .iter()
            .filter(|verdict| !verdict.branch.is_empty() && verdict.branch == pull.branch)
            .collect();
        match on_branch.iter().find(|verdict| verdict.head == pull.head) {
            Some(verdict) if verdict.passed => (
                PullVerdict::Verified(verdict.by.clone()),
                Some(verdict.session.clone()),
            ),
            Some(verdict) => (
                PullVerdict::NotVerified(verdict.by.clone()),
                Some(verdict.session.clone()),
            ),
            None => match on_branch.first() {
                Some(verdict) => (PullVerdict::Cleared, Some(verdict.session.clone())),
                None => (PullVerdict::None, None),
            },
        }
    };
    let mut ordered: Vec<&Pull> = Vec::new();
    let mut roots: Vec<&Pull> = pulls.iter().filter(|pull| parent(pull).is_none()).collect();
    roots.sort_by_key(|pull| pull.number);
    let mut stack: Vec<&Pull> = roots.into_iter().rev().collect();
    while let Some(pull) = stack.pop() {
        if ordered.iter().any(|placed| placed.number == pull.number) {
            continue;
        }
        ordered.push(pull);
        let mut children: Vec<&Pull> = pulls
            .iter()
            .filter(|other| other.number != pull.number && other.base == pull.branch)
            .collect();
        children.sort_by_key(|pull| std::cmp::Reverse(pull.number));
        stack.extend(children);
    }
    for pull in pulls {
        if !ordered.iter().any(|placed| placed.number == pull.number) {
            ordered.push(pull);
        }
    }
    ordered
        .iter()
        .enumerate()
        .map(|(index, pull)| {
            let (mine, session) = own(pull);
            let below = parent(pull);
            let below_verified =
                below.is_none_or(|below| matches!(own(below).0, PullVerdict::Verified(_)));
            let verdict = match below {
                Some(below) if !below_verified => PullVerdict::Waiting(below.number),
                _ => mine,
            };
            let next = match (&verdict, below, pull.checks) {
                (PullVerdict::Cleared, _, _) => "the branch changed · verdict cleared".to_string(),
                (_, _, Checks::Fail) => "checks fail".to_string(),
                (PullVerdict::Verified(_), Some(below), _) => format!("after #{}", below.number),
                (PullVerdict::Verified(_), None, Checks::Pass | Checks::None) => {
                    "ready to merge".to_string()
                }
                (PullVerdict::Verified(_), None, _) => "checks run".to_string(),
                (PullVerdict::None, _, _) => "not verified yet".to_string(),
                _ => String::new(),
            };
            PullRow {
                order: index + 1,
                number: pull.number,
                branch: pull.branch.clone(),
                base: below.map_or(pull.base.clone(), |below| format!("#{}", below.number)),
                verdict,
                checks: pull.checks,
                next,
                session,
            }
        })
        .collect()
}

/// The verdicts that name a branch, from the flow state of every session under `home`.
pub fn branch_verdicts(home: &Path) -> Vec<BranchVerdict> {
    let mut out = Vec::new();
    for agent in [Agent::Claude, Agent::Codex] {
        let Ok(entries) = std::fs::read_dir(home.join("sessions").join(agent.as_str())) else {
            continue;
        };
        for entry in entries.flatten() {
            let session = entry.file_name().to_string_lossy().into_owned();
            let Ok(state) = read_flow(home, agent, &session) else {
                continue;
            };
            if let Some(verdict) = state.verdict.filter(|verdict| !verdict.branch.is_empty()) {
                out.push(BranchVerdict {
                    branch: verdict.branch,
                    head: verdict.head,
                    by: verdict.by,
                    passed: verdict.passed,
                    session,
                });
            }
        }
    }
    out
}

/// Asks `gh` for the open pull requests of the user in `folder` and gives them their verdicts; no rows when `gh` cannot answer.
pub fn read(folder: &Path, home: &Path) -> Vec<PullRow> {
    let done = std::process::Command::new("gh")
        .args([
            "pr",
            "list",
            "--state",
            "open",
            "--author",
            "@me",
            "--limit",
            "50",
            "--json",
            "number,headRefName,baseRefName,headRefOid,statusCheckRollup",
        ])
        .current_dir(folder)
        .env("GH_PROMPT_DISABLED", "1")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output();
    let Ok(done) = done else {
        return Vec::new();
    };
    if !done.status.success() {
        return Vec::new();
    }
    let pulls = parse_pulls(&String::from_utf8_lossy(&done.stdout));
    if pulls.is_empty() {
        return Vec::new();
    }
    pull_rows(&pulls, &branch_verdicts(home))
}

/// Reads the pull requests of one folder on another thread, again every `READ_EVERY`.
#[derive(Default)]
pub struct PullReader {
    folder: Option<PathBuf>,
    started: Option<Instant>,
    waiting: Option<Receiver<Vec<PullRow>>>,
}

impl PullReader {
    /// The rows of a read that finished since the last call; it starts a read when the folder changed or the last one is old.
    pub fn poll(&mut self, folder: Option<&Path>, home: &Path) -> Option<Vec<PullRow>> {
        if self.folder.as_deref() != folder {
            self.folder = folder.map(Path::to_path_buf);
            self.started = None;
            self.waiting = None;
            if folder.is_none() {
                return Some(Vec::new());
            }
        }
        let folder = folder?;
        let due = self
            .started
            .is_none_or(|started| started.elapsed() >= READ_EVERY);
        if due && self.waiting.is_none() {
            let (send, receive) = channel();
            let (folder, home) = (folder.to_path_buf(), home.to_path_buf());
            std::thread::spawn(move || {
                let _ = send.send(read(&folder, &home));
            });
            self.started = Some(Instant::now());
            self.waiting = Some(receive);
        }
        let rows = self.waiting.as_ref()?.try_recv().ok()?;
        self.waiting = None;
        Some(rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ANSWER: &str = r#"[
      {"number":415,"headRefName":"refund-export","baseRefName":"main","headRefOid":"e5","statusCheckRollup":[{"__typename":"CheckRun","status":"COMPLETED","conclusion":"SUCCESS"}]},
      {"number":414,"headRefName":"retry-dashboard","baseRefName":"retry-metrics","headRefOid":"d4","statusCheckRollup":[{"__typename":"CheckRun","status":"IN_PROGRESS","conclusion":""}]},
      {"number":413,"headRefName":"retry-metrics","baseRefName":"retry-limit","headRefOid":"c3","statusCheckRollup":[{"__typename":"StatusContext","state":"SUCCESS"}]},
      {"number":412,"headRefName":"retry-limit","baseRefName":"main","headRefOid":"b2","statusCheckRollup":[]},
      {"number":416,"headRefName":"broken","baseRefName":"main","headRefOid":"f6","statusCheckRollup":[{"__typename":"CheckRun","status":"COMPLETED","conclusion":"FAILURE"},{"__typename":"CheckRun","status":"QUEUED"}]}
    ]"#;

    fn verdict(branch: &str, head: &str, passed: bool) -> BranchVerdict {
        BranchVerdict {
            branch: branch.to_string(),
            head: head.to_string(),
            by: "codex".to_string(),
            passed,
            session: format!("s-{branch}"),
        }
    }

    #[test]
    fn the_answer_of_gh_gives_each_pull_request_its_branches_commit_and_checks() {
        let pulls = parse_pulls(ANSWER);
        let checks: Vec<(u64, Checks)> = pulls
            .iter()
            .map(|pull| (pull.number, pull.checks))
            .collect();
        assert_eq!(
            checks,
            [
                (415, Checks::Pass),
                (414, Checks::Running),
                (413, Checks::Pass),
                (412, Checks::None),
                (416, Checks::Fail)
            ]
        );
        assert_eq!(
            (
                pulls[1].branch.as_str(),
                pulls[1].base.as_str(),
                pulls[1].head.as_str()
            ),
            ("retry-dashboard", "retry-metrics", "d4")
        );
        assert_eq!(parse_pulls("not json"), Vec::new());
        assert_eq!(parse_pulls("{}"), Vec::new());
    }

    #[test]
    fn a_pull_request_follows_its_base_and_waits_until_the_base_is_verified() {
        let pulls = parse_pulls(ANSWER);
        let verdicts = [
            verdict("retry-limit", "b2", true),
            verdict("retry-metrics", "old", true),
            verdict("retry-dashboard", "d4", true),
            verdict("refund-export", "e5", false),
        ];
        let rows = pull_rows(&pulls, &verdicts);
        let shown: Vec<(usize, u64, &str, &PullVerdict, &str)> = rows
            .iter()
            .map(|row| {
                (
                    row.order,
                    row.number,
                    row.base.as_str(),
                    &row.verdict,
                    row.next.as_str(),
                )
            })
            .collect();
        let by = || "codex".to_string();
        assert_eq!(
            shown,
            [
                (
                    1,
                    412,
                    "main",
                    &PullVerdict::Verified(by()),
                    "ready to merge"
                ),
                (
                    2,
                    413,
                    "#412",
                    &PullVerdict::Cleared,
                    "the branch changed · verdict cleared"
                ),
                (3, 414, "#413", &PullVerdict::Waiting(413), ""),
                (4, 415, "main", &PullVerdict::NotVerified(by()), ""),
                (5, 416, "main", &PullVerdict::None, "checks fail"),
            ]
        );
        assert_eq!(rows[0].session.as_deref(), Some("s-retry-limit"));
        let verified = [
            verdict("retry-limit", "b2", true),
            verdict("retry-metrics", "c3", true),
        ];
        let rows = pull_rows(&pulls, &verified);
        assert_eq!(
            (&rows[1].verdict, rows[1].next.as_str()),
            (&PullVerdict::Verified(by()), "after #412")
        );
        assert_eq!(
            rows[2].verdict,
            PullVerdict::None,
            "its base is verified, so it no longer waits"
        );
        assert_eq!(pull_rows(&[], &verified), Vec::new());
    }

    #[test]
    fn a_reader_without_a_folder_reads_nothing() {
        let mut reader = PullReader::default();
        assert_eq!(reader.poll(None, Path::new("/nonexistent")), None);
        reader.folder = Some(std::env::temp_dir());
        assert_eq!(
            reader.poll(None, Path::new("/nonexistent")),
            Some(Vec::new()),
            "leaving the folder clears the rows"
        );
    }
}
