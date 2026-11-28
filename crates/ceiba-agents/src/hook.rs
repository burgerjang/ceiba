//! Hook input and output that both CLIs share: one JSON object in, an exit code and two texts out.

use ceiba_core::Agent;
use ceiba_rules::event::{Event, Outcome, ToolCall, Verdict, What};
use serde_json::Value;

use crate::cli::cli;

/// The exit code that tells a CLI to refuse a tool call or to keep a turn going.
pub const REFUSE: i32 = 2;

/// What a hook process gives back to the CLI.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reply {
    pub stdout: String,
    pub stderr: String,
    pub code: i32,
}

/// The fields of a hook input that both CLIs name the same way.
pub struct Common<'a> {
    pub json: &'a Value,
    pub session_id: String,
    pub cwd: String,
    pub transcript_path: Option<String>,
}

impl Common<'_> {
    pub(crate) fn text(&self, key: &str) -> Option<&str> {
        self.json.get(key).and_then(Value::as_str)
    }

    /// The tool name and the tool input of a tool event.
    pub(crate) fn tool(&self) -> (&str, &Value) {
        let name = self.text("tool_name").unwrap_or("");
        let input = self.json.get("tool_input").unwrap_or(&Value::Null);
        (name, input)
    }

    /// What the tool call printed: Codex gives the text itself, Claude Code gives `stdout` and `stderr`.
    fn output(&self) -> Option<String> {
        let response = self.json.get("tool_response")?;
        let text = |key: &str| response.get(key).and_then(Value::as_str).unwrap_or("");
        let printed = match response.as_str() {
            Some(printed) => printed,
            None if text("stdout").trim().is_empty() => text("stderr"),
            None => text("stdout"),
        };
        (!printed.trim().is_empty()).then(|| printed.to_string())
    }

    fn event(&self, what: What) -> Event {
        let prompt = matches!(what, What::UserPromptSubmit)
            .then(|| self.text("prompt").map(str::to_string))
            .flatten();
        Event {
            session_id: self.session_id.clone(),
            cwd: self.cwd.clone(),
            transcript_path: self.transcript_path.clone(),
            what,
            prompt,
            call_id: self.text("tool_use_id").map(str::to_string),
            last_message: self.text("last_assistant_message").map(str::to_string),
            output: self.output(),
        }
    }
}

/// The hook events that Ceiba handles; any other name is an event of a newer CLI that Ceiba skips.
pub const HANDLED: [&str; 10] = [
    "SessionStart",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "PermissionRequest",
    "Stop",
    "StopFailure",
    "Notification",
    "SessionEnd",
];

/// True when Ceiba handles the hook event `name`.
pub fn handles(name: &str) -> bool {
    HANDLED.contains(&name)
}

/// Reads the hook input of `agent` for the event `name` into the shape the rules use.
pub fn decode(agent: Agent, name: &str, stdin: &[u8]) -> Result<Event, String> {
    let json: Value = serde_json::from_slice(stdin)
        .map_err(|error| format!("the hook input is not JSON: {error}"))?;
    let session_id = json
        .get("session_id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .ok_or("the hook input has no `session_id`")?
        .to_string();
    let text = |key: &str| json.get(key).and_then(Value::as_str).map(str::to_string);
    let common = Common {
        json: &json,
        session_id,
        cwd: text("cwd").unwrap_or_default(),
        transcript_path: text("transcript_path"),
    };
    let call = |common: &Common<'_>| -> ToolCall {
        let (tool, input) = common.tool();
        cli(agent).tool_call(tool, input)
    };
    let what = match name {
        "SessionStart" => What::SessionStart {
            source: text("source").unwrap_or_else(|| "startup".to_string()),
        },
        "UserPromptSubmit" => What::UserPromptSubmit,
        "PreToolUse" => What::PreToolUse(call(&common)),
        "PostToolUse" => What::PostToolUse {
            call: call(&common),
            outcome: cli(agent).outcome(&common),
        },
        "PostToolUseFailure" => What::PostToolUse {
            call: call(&common),
            outcome: Outcome::Failed,
        },
        "PermissionRequest" => What::PermissionRequest(call(&common)),
        "Stop" => What::Stop,
        "StopFailure" => What::StopFailure {
            error: text("error").unwrap_or_default(),
            message: text("last_assistant_message"),
        },
        "Notification" => What::Notification {
            kind: text("notification_type").unwrap_or_default(),
        },
        "SessionEnd" => What::SessionEnd,
        other => return Err(format!("`{other}` is not an event that Ceiba handles")),
    };
    Ok(common.event(what))
}

/// Turns the answer of the rules into what the hook process prints and returns.
pub fn encode(verdict: &Verdict) -> Reply {
    match verdict {
        Verdict::Continue => Reply::default(),
        Verdict::Say(text) => Reply {
            stdout: text.clone(),
            ..Reply::default()
        },
        Verdict::Refuse { message, .. } => Reply {
            stderr: message.clone(),
            code: REFUSE,
            ..Reply::default()
        },
    }
}

/// The CLI that the first argument of `ceiba hook` names.
pub fn agent_named(name: &str) -> Option<Agent> {
    match name {
        "claude" => Some(Agent::Claude),
        "codex" => Some(Agent::Codex),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_becomes_an_exit_code_and_a_text() {
        assert_eq!(encode(&Verdict::Continue), Reply::default());
        let say = encode(&Verdict::Say("read the router".to_string()));
        assert_eq!((say.stdout.as_str(), say.code), ("read the router", 0));
        let refuse = encode(&Verdict::Refuse {
            rule: "no-force-push".to_string(),
            message: "blocked".to_string(),
        });
        assert_eq!((refuse.stderr.as_str(), refuse.code), ("blocked", 2));
        assert!(refuse.stdout.is_empty());
    }

    #[test]
    fn an_input_that_cannot_be_used_is_an_error_and_not_a_panic() {
        let cases: [(&str, &[u8]); 4] = [
            ("Stop", b"not json"),
            ("Stop", br#"{"cwd":"/x"}"#),
            ("Stop", br#"{"session_id":""}"#),
            ("PostCompact", br#"{"session_id":"s"}"#),
        ];
        for (event, input) in cases {
            assert!(decode(Agent::Claude, event, input).is_err(), "{event}");
            assert!(decode(Agent::Codex, event, input).is_err(), "{event}");
        }
    }

    #[test]
    fn every_handled_event_decodes_and_no_other_does() {
        for name in HANDLED {
            let input = br#"{"session_id":"s","cwd":"/w"}"#;
            assert!(decode(Agent::Claude, name, input).is_ok(), "{name}");
            assert!(handles(name));
        }
        assert!(!handles("PostCompact") && !handles("statusline"));
    }

    #[test]
    fn the_output_of_a_finished_call_is_read_from_either_shape() {
        let output = |agent: Agent, response: &str| {
            let input = format!(
                r#"{{"session_id":"s","cwd":"/w","tool_name":"Bash","tool_input":{{"command":"ls"}},"tool_response":{response}}}"#
            );
            decode(agent, "PostToolUse", input.as_bytes())
                .expect("decodes")
                .output
        };
        let claude = output(Agent::Claude, r#"{"stdout":"ok. 3 passed","stderr":""}"#);
        assert_eq!(claude.as_deref(), Some("ok. 3 passed"));
        let failed = output(
            Agent::Claude,
            r#"{"stdout":" ","stderr":"error: no such file"}"#,
        );
        assert_eq!(failed.as_deref(), Some("error: no such file"));
        let codex = output(Agent::Codex, r#""ls: no such file\n""#);
        assert_eq!(codex.as_deref(), Some("ls: no such file\n"));
        assert_eq!(output(Agent::Claude, r#"{"stdout":"","stderr":""}"#), None);
        let stop = decode(Agent::Claude, "Stop", br#"{"session_id":"s"}"#).expect("decodes");
        assert_eq!(stop.output, None);
    }

    #[test]
    fn the_cli_name_of_the_hook_command_is_known() {
        assert_eq!(agent_named("claude"), Some(Agent::Claude));
        assert_eq!(agent_named("codex"), Some(Agent::Codex));
        assert_eq!(agent_named("other"), None);
    }
}
