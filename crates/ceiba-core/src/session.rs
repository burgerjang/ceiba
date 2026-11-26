//! Core data model: agents, token usage, and a discovered session.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Which CLI produced a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Agent {
    Codex,
    Claude,
}

impl Agent {
    /// Stable key for display and matching; it is also the serde tag.
    pub fn as_str(self) -> &'static str {
        match self {
            Agent::Codex => "codex",
            Agent::Claude => "claude",
        }
    }

    /// The product name a person reads.
    pub fn label(self) -> &'static str {
        match self {
            Agent::Codex => "Codex",
            Agent::Claude => "Claude Code",
        }
    }

    /// The CLI binary to spawn.
    pub fn program(self) -> &'static str {
        match self {
            Agent::Codex => "codex",
            Agent::Claude => "claude",
        }
    }
}

/// Id prefixes of rows that have no transcript on disk and cannot be resumed.
pub const SYNTHETIC_ID_PREFIXES: [&str; 3] = ["new:", "handoff:", "login:"];

/// True when `id` names a row Ceiba invented and did not find on disk.
pub fn is_synthetic_id(id: &str) -> bool {
    SYNTHETIC_ID_PREFIXES
        .iter()
        .any(|prefix| id.starts_with(prefix))
}

/// Token usage of one session or of an aggregate; `total` is the grand total and `cached` the part read back from the prompt cache.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenUsage {
    pub input: u64,
    pub output: u64,
    pub cached: u64,
    pub total: u64,
}

impl TokenUsage {
    /// Tokens without the ones read back from the prompt cache; this is the number Ceiba shows.
    pub fn fresh(&self) -> u64 {
        self.total.saturating_sub(self.cached)
    }

    /// Add another usage into this one; saturating, so values from untrusted files cannot wrap.
    pub fn add(&mut self, other: &TokenUsage) {
        self.input = self.input.saturating_add(other.input);
        self.output = self.output.saturating_add(other.output);
        self.cached = self.cached.saturating_add(other.cached);
        self.total = self.total.saturating_add(other.total);
    }
}

/// The model and effort a CLI reported in its latest turn.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ModelInUse {
    /// The model id as the CLI wrote it, such as `claude-opus-5-5` or `gpt-5.6-luna`.
    pub model: String,
    /// The reasoning effort, such as `medium`, when the CLI wrote one.
    pub effort: Option<String>,
}

impl ModelInUse {
    /// The short model name a pane shows: `claude-opus-5-5` becomes `opus-5.5`; other shapes stay.
    pub fn short_name(&self) -> String {
        let Some(rest) = self.model.strip_prefix("claude-") else {
            return self.model.clone();
        };
        let mut parts: Vec<&str> = rest.split('-').collect();
        if parts.len() > 1 && parts.last().is_some_and(|part| is_date(part)) {
            parts.pop();
        }
        let digits = |part: &&str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
        match parts.as_slice() {
            [family @ .., major, minor] if !family.is_empty() && digits(major) && digits(minor) => {
                format!("{}-{major}.{minor}", family.join("-"))
            }
            [family @ .., major] if !family.is_empty() && digits(major) => {
                format!("{}-{major}", family.join("-"))
            }
            _ => self.model.clone(),
        }
    }
}

/// True for an eight-digit date suffix such as `20250929`.
fn is_date(part: &str) -> bool {
    part.len() == 8 && part.bytes().all(|b| b.is_ascii_digit())
}

/// A session discovered in a Claude Code or Codex store.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    /// Codex UUID or Claude sessionId.
    pub id: String,
    pub agent: Agent,
    /// Working directory the session ran in; `resume` is launched here.
    pub cwd: PathBuf,
    /// Path to the backing `.jsonl` rollout or transcript file.
    pub file: PathBuf,
    pub started_at: Option<DateTime<Utc>>,
    pub last_active: Option<DateTime<Utc>>,
    /// Time of the last prompt a human typed; automated tool round-trips do not count.
    pub last_prompt_at: Option<DateTime<Utc>>,
    pub tokens: TokenUsage,
    /// First user prompt, cleaned and truncated for the list; `(empty)` if none.
    pub title: String,
    /// Marked closed in the Ceiba list state; the original jsonl is untouched.
    pub archived: bool,
    /// A spawned helper session, not a top-level user session; hidden from the default list.
    pub is_subagent: bool,
    /// Context-window occupancy in percent (0 to 100), when the CLI reports it.
    pub context_pct: Option<f64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_keys_match_the_serde_tags_and_other_clis_are_rejected() {
        for agent in [Agent::Codex, Agent::Claude] {
            let tag = serde_json::to_value(agent).unwrap();
            assert_eq!(tag, serde_json::json!(agent.as_str()));
            assert_eq!(serde_json::from_value::<Agent>(tag).unwrap(), agent);
        }
        assert!(serde_json::from_str::<Agent>(r#""gemini""#).is_err());
    }

    #[test]
    fn model_names_are_shortened_for_the_pane_head() {
        let short = |model: &str| {
            ModelInUse {
                model: model.to_string(),
                effort: None,
            }
            .short_name()
        };
        assert_eq!(short("claude-opus-5-5"), "opus-5.5");
        assert_eq!(short("claude-sonnet-5-5"), "sonnet-5.5");
        assert_eq!(short("claude-haiku-5-5"), "haiku-5.5");
        assert_eq!(short("claude-sonnet-4-5-20250929"), "sonnet-4.5");
        assert_eq!(short("claude-opus-4-20250514"), "opus-4");
        assert_eq!(short("gpt-5.6-luna"), "gpt-5.6-luna");
        assert_eq!(short("<synthetic>"), "<synthetic>");
        assert_eq!(short("claude-custom"), "claude-custom");
    }

    #[test]
    fn synthetic_ids_are_recognized_by_prefix() {
        for id in ["new:claude:1", "handoff:codex:2", "login:claude:work"] {
            assert!(is_synthetic_id(id), "{id}");
        }
        assert!(!is_synthetic_id("11111111-2222-7333-8444-555566667777"));
        assert!(!is_synthetic_id("renewed:1"));
    }
}
