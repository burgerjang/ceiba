//! How Claude Code names its tools in hook input.

use ceiba_rules::event::{Tool, ToolCall};
use serde_json::Value;

/// One Claude Code tool call in the shape the rules use.
pub fn call(name: &str, input: &Value) -> ToolCall {
    let text = |key: &str| input.get(key).and_then(Value::as_str).map(str::to_string);
    let on_path = |tool: Tool, key: &str| ToolCall {
        tool,
        paths: text(key).into_iter().collect(),
        ..ToolCall::default()
    };
    let mut call = match name {
        "Bash" => ToolCall {
            tool: Tool::Shell,
            command: Some(text("command").unwrap_or_default()),
            ..ToolCall::default()
        },
        "Read" => on_path(Tool::Read, "file_path"),
        "Write" => on_path(Tool::Write, "file_path"),
        "Edit" | "MultiEdit" => on_path(Tool::Edit, "file_path"),
        "NotebookEdit" => on_path(Tool::Edit, "notebook_path"),
        "Grep" | "Glob" if text("path").is_some() => on_path(Tool::Read, "path"),
        "WebFetch" | "WebSearch" => ToolCall {
            tool: Tool::Web,
            url: text("url"),
            ..ToolCall::default()
        },
        _ => ToolCall::default(),
    };
    call.native = name.to_string();
    call
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hook::decode;
    use ceiba_core::Agent;
    use ceiba_rules::event::{Outcome, What};

    const PRE_BASH: &str = include_str!("../../tests/fixtures/claude/pre_tool_use_bash.json");
    const POST_BASH: &str = include_str!("../../tests/fixtures/claude/post_tool_use_bash.json");
    const START: &str = include_str!("../../tests/fixtures/claude/session_start.json");
    const STOP: &str = include_str!("../../tests/fixtures/claude/stop.json");
    const PERMISSION: &str = include_str!("../../tests/fixtures/claude/permission_request.json");
    const PRE_AGENT: &str = include_str!("../../tests/fixtures/claude/pre_tool_use_agent.json");
    const STOP_FAILURE: &str =
        include_str!("../../tests/fixtures/claude/stop_failure_rate_limit.json");
    const QUOTA_FIRED: &str =
        include_str!("../../tests/fixtures/claude/notification_quota_fired.json");

    fn event(name: &str, input: &str) -> ceiba_rules::event::Event {
        decode(Agent::Claude, name, input.as_bytes()).expect("the recorded input decodes")
    }

    #[test]
    fn recorded_events_decode_to_the_common_shape() {
        let start = event("SessionStart", START);
        assert_eq!(start.session_id, "0e5a3f0c-7d59-4b1e-9d53-3f6e2a1c9b10");
        assert_eq!(start.cwd, "/home/user/work/app");
        assert_eq!(
            start.what,
            What::SessionStart {
                source: "startup".to_string()
            }
        );
        assert!(start.transcript_path.is_some());
        let What::PreToolUse(call) = event("PreToolUse", PRE_BASH).what else {
            panic!("a tool event carries a call");
        };
        assert_eq!(call.tool, Tool::Shell);
        assert_eq!(call.native, "Bash");
        assert_eq!(call.command.as_deref(), Some("echo hello-probe"));
        let What::PostToolUse { call, outcome } = event("PostToolUse", POST_BASH).what else {
            panic!("a tool event carries a call");
        };
        assert_eq!(call.command.as_deref(), Some("echo hello-probe"));
        assert_eq!(outcome, Outcome::Passed);
        let What::PostToolUse { outcome, .. } = event("PostToolUseFailure", POST_BASH).what else {
            panic!("a tool event carries a call");
        };
        assert_eq!(outcome, Outcome::Failed);
        assert_eq!(event("Stop", STOP).what, What::Stop);
        let What::PermissionRequest(call) = event("PermissionRequest", PERMISSION).what else {
            panic!("a permission request carries the call it asks for");
        };
        assert_eq!(call.native, "Bash");
        let What::PreToolUse(call) = event("PreToolUse", PRE_AGENT).what else {
            panic!("a tool event carries a call");
        };
        assert_eq!((call.tool, call.native.as_str()), (Tool::Other, "Agent"));
        let failure = event("StopFailure", STOP_FAILURE);
        assert_eq!(
            failure.what,
            What::StopFailure {
                error: "rate_limit".to_string(),
                message: Some(
                    "You've hit your 5-hour limit · resets 1:10pm (Asia/Seoul)".to_string()
                ),
            }
        );
        assert!(failure.transcript_path.is_some());
        assert_eq!(
            event("Notification", QUOTA_FIRED).what,
            What::Notification {
                kind: "quota_auto_resume_fired".to_string()
            }
        );
    }

    #[test]
    fn every_file_tool_gives_its_path() {
        let input = |text: &str| serde_json::from_str::<Value>(text).expect("valid JSON");
        let cases = [
            ("Read", r#"{"file_path":"/a/.env"}"#, Tool::Read, "/a/.env"),
            (
                "Write",
                r#"{"file_path":"/a/b.rs","content":"x"}"#,
                Tool::Write,
                "/a/b.rs",
            ),
            (
                "Edit",
                r#"{"file_path":"/a/b.rs","old_string":"x","new_string":"y"}"#,
                Tool::Edit,
                "/a/b.rs",
            ),
            (
                "MultiEdit",
                r#"{"file_path":"/a/c.rs","edits":[]}"#,
                Tool::Edit,
                "/a/c.rs",
            ),
            (
                "NotebookEdit",
                r#"{"notebook_path":"/a/n.ipynb"}"#,
                Tool::Edit,
                "/a/n.ipynb",
            ),
            (
                "Grep",
                r#"{"pattern":"KEY","path":"/a/.env"}"#,
                Tool::Read,
                "/a/.env",
            ),
        ];
        for (name, text, tool, path) in cases {
            let call = call(name, &input(text));
            assert_eq!(
                (call.tool, call.paths.as_slice()),
                (tool, &[path.to_string()][..]),
                "{name}"
            );
        }
        let web = call(
            "WebFetch",
            &input(r#"{"url":"https://example.com","prompt":"x"}"#),
        );
        assert_eq!(
            (web.tool, web.url.as_deref()),
            (Tool::Web, Some("https://example.com"))
        );
        let grep = call("Grep", &input(r#"{"pattern":"x"}"#));
        assert_eq!(grep.tool, Tool::Other);
        let mcp = call("mcp__server__tool", &input(r#"{"a":1}"#));
        assert_eq!(
            (mcp.tool, mcp.native.as_str()),
            (Tool::Other, "mcp__server__tool")
        );
    }
}
