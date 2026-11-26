//! The hook event in the shape that every CLI adapter decodes to.

use serde::{Deserialize, Serialize};

/// The kind of tool a call uses, the same for every CLI.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tool {
    Shell,
    Write,
    Edit,
    Read,
    Web,
    #[default]
    Other,
}

/// One tool call as a guard and a flow see it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCall {
    pub tool: Tool,
    pub native: String,
    pub command: Option<String>,
    pub paths: Vec<String>,
    pub url: Option<String>,
}

impl ToolCall {
    /// A shell call that runs `command`.
    pub fn shell(command: &str) -> Self {
        ToolCall {
            tool: Tool::Shell,
            command: Some(command.to_string()),
            ..ToolCall::default()
        }
    }

    /// A call of a file tool on one path.
    pub fn file(tool: Tool, path: &str) -> Self {
        ToolCall {
            tool,
            paths: vec![path.to_string()],
            ..ToolCall::default()
        }
    }

    /// The text a person reads to know what the call does.
    pub fn subject(&self) -> String {
        if let Some(command) = &self.command {
            return command.clone();
        }
        if !self.paths.is_empty() {
            return self.paths.join(", ");
        }
        self.url.clone().unwrap_or_else(|| self.native.clone())
    }
}

/// How a tool call ended.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    Passed,
    Failed,
    #[default]
    Unknown,
}

/// What happened in the session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum What {
    SessionStart {
        source: String,
    },
    UserPromptSubmit,
    PreToolUse(ToolCall),
    PostToolUse {
        call: ToolCall,
        outcome: Outcome,
    },
    /// The CLI asks the user to approve this call.
    PermissionRequest(ToolCall),
    Stop,
    /// The turn ended on an API error such as `rate_limit` instead of a normal stop.
    StopFailure {
        error: String,
        /// The last text of the turn, such as "You've hit your 5-hour limit · resets 1:10pm".
        message: Option<String>,
    },
    /// A notice of the CLI, named by its type such as `quota_auto_resume_fired`.
    Notification {
        kind: String,
    },
    SessionEnd,
}

/// One hook event of a session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event {
    pub session_id: String,
    pub cwd: String,
    pub transcript_path: Option<String>,
    pub what: What,
    /// The text the user sent, on a prompt event.
    pub prompt: Option<String>,
    /// The id the CLI gave the tool call, on a tool event.
    pub call_id: Option<String>,
    /// The last text of the assistant, on a stop event.
    pub last_message: Option<String>,
    /// What a finished tool call printed, on a `PostToolUse` event.
    pub output: Option<String>,
}

/// How many characters of a refused call the status and flow files keep.
pub const SUBJECT_CHARS: usize = 130;

/// How many characters of a command a refusal keeps of the part that decided it.
pub const MATCHED_CHARS: usize = 130;

/// How many characters of a prompt the choice trace keeps.
pub const PROMPT_CHARS: usize = 80;

/// `text` on one line and cut to `chars` characters, with `…` when it was cut; it reads no further than it keeps.
pub fn excerpt(text: &str, chars: usize) -> String {
    let mut kept: Vec<char> = Vec::with_capacity(chars + 1);
    let mut gap = false;
    for c in text.chars() {
        if c.is_whitespace() {
            gap = !kept.is_empty();
            continue;
        }
        if gap {
            kept.push(' ');
            gap = false;
        }
        kept.push(c);
        if kept.len() > chars {
            break;
        }
    }
    if kept.len() <= chars {
        return kept.into_iter().collect();
    }
    kept.truncate(chars.saturating_sub(1));
    kept.push('…');
    kept.into_iter().collect()
}

/// What the hook answers to the CLI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    Continue,
    Say(String),
    Refuse { rule: String, message: String },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_excerpt_is_one_line_and_cut_with_an_ellipsis() {
        assert_eq!(excerpt("fix  the\nlogin test", 80), "fix the login test");
        assert_eq!(excerpt("abcdef", 4), "abc…");
        assert_eq!(excerpt("한글한글한글", 4).chars().count(), 4);
        assert_eq!(excerpt("  a \n\t b  ", 80), "a b");
        assert_eq!(excerpt("abcd", 4), "abcd");
        let huge = format!("cat <<'EOF'\n{}\nEOF", "x ".repeat(500_000));
        let cut = excerpt(&huge, 130);
        assert_eq!(cut.chars().count(), 130);
        assert!(
            cut.starts_with("cat <<'EOF' x x") && cut.ends_with('…'),
            "{cut}"
        );
    }

    #[test]
    fn the_subject_of_a_call_is_what_it_acts_on() {
        assert_eq!(ToolCall::shell("git status").subject(), "git status");
        assert_eq!(ToolCall::file(Tool::Read, "/a/b.rs").subject(), "/a/b.rs");
        let web = ToolCall {
            tool: Tool::Web,
            url: Some("https://example.com".to_string()),
            ..ToolCall::default()
        };
        assert_eq!(web.subject(), "https://example.com");
    }
}
