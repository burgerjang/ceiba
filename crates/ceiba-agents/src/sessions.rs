//! Session discovery and the catalog over the Claude Code and Codex stores together.

pub(crate) mod transcript;

use crate::claude::discovery::ClaudeStore;
use crate::codex::discovery::CodexStore;
use anyhow::Result;
use ceiba_core::catalog::{self, CatalogSnapshot, UsageSnapshot};
use ceiba_core::discovery::{self, ScanConfig, Scope, SessionRoot, SessionStore};
use ceiba_core::{Agent, ModelInUse, Session, State};
use chrono::{DateTime, Utc};
use std::collections::HashSet;
use std::io;
use std::path::Path;

/// Every session store Ceiba reads, one per supported CLI.
pub static STORES: [&dyn SessionStore; 2] = [&ClaudeStore, &CodexStore];

/// Scan both stores of `config` and return every session in `scope` with token totals, newest work first.
pub fn scan(scope: &Scope, config: &ScanConfig) -> Vec<Session> {
    discovery::scan(&STORES, scope, config)
}

/// Scan the given roots, for example one per account; a root named twice is walked once.
pub fn scan_roots(scope: &Scope, roots: &[SessionRoot]) -> Vec<Session> {
    discovery::scan_roots(&STORES, scope, roots)
}

/// Set `last_active` to file mtime, refresh human prompt time and sort; token totals stay.
pub fn refresh_activity(sessions: &mut [Session]) {
    discovery::refresh_activity(&STORES, sessions);
}

/// Split the sessions of `roots` into active and archive from cached metadata; saves the cache at `cache_path`.
pub fn catalog(
    scope: &Scope,
    roots: &[SessionRoot],
    state: &State,
    protected: &HashSet<String>,
    cache_path: &Path,
    now: DateTime<Utc>,
) -> Result<CatalogSnapshot> {
    catalog::scan(&STORES, scope, roots, state, protected, cache_path, now)
}

/// Reread one session's metadata after checking that its source still names the same session.
pub fn hydrate(session: &Session) -> Result<Session> {
    catalog::hydrate(&STORES, session)
}

/// Measure one session's token usage on request.
pub fn measure_usage(session: &Session) -> Result<UsageSnapshot> {
    catalog::measure_usage(&STORES, session)
}

/// Bytes at the end of a transcript searched for the latest model record.
const MODEL_TAIL_BYTES: u64 = 512 * 1024;

/// The model and effort of the latest turn in the last bytes of `session`'s transcript; `None` before the CLI has answered.
pub fn model_in_use(session: &Session) -> io::Result<Option<ModelInUse>> {
    let lines = transcript::tail_lines(&session.file, MODEL_TAIL_BYTES)?;
    let of_record = match session.agent {
        Agent::Claude => crate::claude::discovery::model_in_record,
        Agent::Codex => crate::codex::discovery::model_in_record,
    };
    Ok(lines
        .iter()
        .rev()
        .filter(|line| line.contains("\"model\""))
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find_map(|record| of_record(&record)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn session(agent: Agent, file: PathBuf) -> Session {
        Session {
            id: "s".to_string(),
            agent,
            cwd: PathBuf::from("/w"),
            file,
            started_at: None,
            last_active: None,
            last_prompt_at: None,
            tokens: ceiba_core::TokenUsage::default(),
            title: "s".to_string(),
            archived: false,
            is_subagent: false,
            context_pct: None,
        }
    }

    #[test]
    fn the_model_in_use_is_the_last_one_in_the_transcript_tail() {
        let dir = tempfile::tempdir().expect("temp dir");
        let claude = dir.path().join("c.jsonl");
        std::fs::write(
            &claude,
            concat!(
                r#"{"type":"assistant","effort":"high","message":{"model":"claude-sonnet-5-5"}}"#,
                "\n",
                r#"{"type":"assistant","effort":"medium","message":{"model":"claude-opus-5-5"}}"#,
                "\n",
                r#"{"type":"user","message":{"content":"hi"}}"#,
                "\n",
            ),
        )
        .expect("write");
        let found = model_in_use(&session(Agent::Claude, claude)).expect("read");
        assert_eq!(
            found.map(|model| (model.short_name(), model.effort)),
            Some(("opus-5.5".to_string(), Some("medium".to_string())))
        );
        let codex = dir.path().join("x.jsonl");
        std::fs::write(
            &codex,
            concat!(r#"{"type":"session_meta","payload":{"id":"s"}}"#, "\n"),
        )
        .expect("write");
        assert_eq!(
            model_in_use(&session(Agent::Codex, codex)).expect("read"),
            None
        );
    }
}
