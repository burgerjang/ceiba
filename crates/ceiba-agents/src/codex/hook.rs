//! How Codex names its tools in hook input, and where it records how a command ended.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Duration;

use ceiba_rules::event::{Outcome, Tool, ToolCall};
use serde_json::Value;

use crate::hook::Common;

const TAIL_BYTES: u64 = 512 * 1024;
const TRIES: u32 = 6;
const WAIT: Duration = Duration::from_millis(40);
const PATCH_MARKS: [&str; 4] = [
    "*** Add File: ",
    "*** Update File: ",
    "*** Delete File: ",
    "*** Move to: ",
];

/// One Codex tool call in the shape the rules use.
pub fn call(name: &str, input: &Value) -> ToolCall {
    let text = |key: &str| input.get(key).and_then(Value::as_str);
    let mut call = match name {
        "Bash" => ToolCall {
            tool: Tool::Shell,
            command: Some(text("command").unwrap_or_default().to_string()),
            ..ToolCall::default()
        },
        "apply_patch" => {
            let patch = text("command")
                .or_else(|| text("patch"))
                .or_else(|| text("input"))
                .or_else(|| input.as_str())
                .unwrap_or_default();
            ToolCall {
                tool: Tool::Edit,
                paths: patch_paths(patch),
                ..ToolCall::default()
            }
        }
        _ => ToolCall::default(),
    };
    call.native = name.to_string();
    call
}

/// The files that an `apply_patch` text adds, updates, deletes or moves to.
fn patch_paths(patch: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in patch.lines() {
        let path = PATCH_MARKS
            .iter()
            .find_map(|mark| line.strip_prefix(mark))
            .map(|path| path.trim().to_string());
        if let Some(path) = path.filter(|path| !path.is_empty() && !out.contains(path)) {
            out.push(path);
        }
    }
    out
}

/// How the tool call of a `PostToolUse` input ended, read from the session file of Codex.
pub(crate) fn outcome(common: &Common<'_>) -> Outcome {
    let (Some(transcript), Some(id)) = (
        common.transcript_path.as_deref(),
        common.text("tool_use_id"),
    ) else {
        return Outcome::Unknown;
    };
    for attempt in 0..TRIES {
        if let Some(found) = outcome_in(Path::new(transcript), id) {
            return found;
        }
        if attempt + 1 < TRIES {
            std::thread::sleep(WAIT);
        }
    }
    Outcome::Unknown
}

/// Finds the finished command `id` in the tail of a session file; `None` when it is not there.
pub fn outcome_in(transcript: &Path, id: &str) -> Option<Outcome> {
    let mut file = File::open(transcript).ok()?;
    let size = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(size.saturating_sub(TAIL_BYTES)))
        .ok()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    for line in text.lines().rev() {
        if !line.contains(id) || !line.contains("exit_code") {
            continue;
        }
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let item = &row["payload"]["item"];
        if item["id"].as_str() != Some(id) {
            continue;
        }
        return Some(match item["exit_code"].as_i64() {
            Some(0) => Outcome::Passed,
            Some(_) => Outcome::Failed,
            None => Outcome::Unknown,
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hook::decode;
    use ceiba_core::Agent;
    use ceiba_rules::event::What;

    const PRE_BASH: &str = include_str!("../../tests/fixtures/codex/pre_tool_use_bash.json");
    const POST_BASH: &str = include_str!("../../tests/fixtures/codex/post_tool_use_bash.json");
    const START: &str = include_str!("../../tests/fixtures/codex/session_start.json");
    const STOP: &str = include_str!("../../tests/fixtures/codex/stop.json");
    const ROLLOUT: &str = include_str!("../../tests/fixtures/codex/rollout.jsonl");

    fn event(name: &str, input: &str) -> ceiba_rules::event::Event {
        decode(Agent::Codex, name, input.as_bytes()).expect("the recorded input decodes")
    }

    #[test]
    fn recorded_events_decode_to_the_common_shape() {
        let start = event("SessionStart", START);
        assert_eq!(start.session_id, "01a1f9c7-ff2a-78e0-a0ca-34e1e8a71823");
        assert_eq!(
            start.what,
            What::SessionStart {
                source: "startup".to_string()
            }
        );
        let What::PreToolUse(call) = event("PreToolUse", PRE_BASH).what else {
            panic!("a tool event carries a call");
        };
        assert_eq!((call.tool, call.native.as_str()), (Tool::Shell, "Bash"));
        assert_eq!(call.command.as_deref(), Some("ls /nonexistent-probe-zzz"));
        assert_eq!(event("Stop", STOP).what, What::Stop);
    }

    #[test]
    fn the_outcome_of_a_command_comes_from_the_session_file() {
        let dir = tempfile::tempdir().expect("temp dir");
        let rollout = dir.path().join("rollout.jsonl");
        std::fs::write(&rollout, ROLLOUT).expect("rollout");
        let failed = "exec-f6d9a4a1-2ac4-4b71-baca-07d462514fd9";
        let passed = "exec-3318a605-a1a7-41de-b22d-55ce71c7be34";
        assert_eq!(outcome_in(&rollout, failed), Some(Outcome::Failed));
        assert_eq!(outcome_in(&rollout, passed), Some(Outcome::Passed));
        assert_eq!(outcome_in(&rollout, "exec-unknown"), None);
        assert_eq!(outcome_in(&dir.path().join("missing"), passed), None);
        let input = POST_BASH.replace(
            "/home/user/.codex/sessions/rollout.jsonl",
            &rollout.to_string_lossy(),
        );
        let What::PostToolUse { call, outcome } = event("PostToolUse", &input).what else {
            panic!("a tool event carries a call");
        };
        assert_eq!(call.command.as_deref(), Some("ls /nonexistent-probe-zzz"));
        assert_eq!(outcome, Outcome::Failed);
        let What::PostToolUse { outcome, .. } = event("PostToolUse", POST_BASH).what else {
            panic!("a tool event carries a call");
        };
        assert_eq!(outcome, Outcome::Unknown);
    }

    #[test]
    fn a_patch_gives_the_files_it_changes() {
        let patch = "*** Begin Patch\n*** Update File: src/lib.rs\n@@\n-old\n+new\n*** Add File: docs/new.md\n+text\n*** Delete File: old.txt\n*** Update File: a.rs\n*** Move to: b.rs\n*** End Patch\n";
        let input = serde_json::json!({ "command": patch });
        let call = call("apply_patch", &input);
        assert_eq!(call.tool, Tool::Edit);
        assert_eq!(
            call.paths,
            ["src/lib.rs", "docs/new.md", "old.txt", "a.rs", "b.rs"]
        );
        let other = call_with_text(patch);
        assert_eq!(other.paths.len(), 5);
        let unknown = super::call("web_search", &serde_json::json!({ "query": "x" }));
        assert_eq!(
            (unknown.tool, unknown.native.as_str()),
            (Tool::Other, "web_search")
        );
    }

    fn call_with_text(patch: &str) -> ToolCall {
        call("apply_patch", &Value::String(patch.to_string()))
    }
}
