//! Which lines of a Codex rollout start a turn and which hold text of the assistant.

use serde_json::Value;

use crate::goal::{may_hold_goal, Line};

/// Reads one rollout line: `task_started` starts a turn, and an `output_text` block of an assistant message is what it said. A user message does not start a turn, since Codex writes `AGENTS.md` as one too.
pub fn turn_line(line: &str) -> Line {
    if !may_hold_goal(line) && !line.contains("task_started") {
        return Line::Other;
    }
    let Ok(record) = serde_json::from_str::<Value>(line) else {
        return Line::Other;
    };
    let text = |value: &Value, key: &str| {
        value
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let Some(payload) = record.get("payload") else {
        return Line::Other;
    };
    match (
        text(&record, "type").as_str(),
        text(payload, "type").as_str(),
    ) {
        ("event_msg", "task_started") => Line::Start,
        ("response_item", "message") if text(payload, "role") == "assistant" => {
            let texts: Vec<String> = payload
                .get("content")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[])
                .iter()
                .filter(|block| text(block, "type") == "output_text")
                .map(|block| text(block, "text"))
                .collect();
            if texts.is_empty() {
                Line::Other
            } else {
                Line::Said(texts.join("\n"))
            }
        }
        _ => Line::Other,
    }
}
