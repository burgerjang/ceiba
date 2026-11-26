//! Which lines of a Claude Code transcript start a turn and which hold text of the assistant.

use serde_json::Value;

use crate::goal::{may_hold_goal, Line};

/// Reads one transcript line: a prompt of the user starts a turn, and a `text` block of the main assistant is what it said.
pub fn turn_line(line: &str) -> Line {
    if !may_hold_goal(line) && !line.contains("\"user\"") {
        return Line::Other;
    }
    let Ok(record) = serde_json::from_str::<Value>(line) else {
        return Line::Other;
    };
    let flag = |key: &str| record.get(key).and_then(Value::as_bool).unwrap_or(false);
    if flag("isSidechain") {
        return Line::Other;
    }
    let content = record
        .get("message")
        .and_then(|message| message.get("content"));
    let blocks = content
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let kind = |block: &Value| {
        block
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    match record.get("type").and_then(Value::as_str) {
        Some("assistant") => {
            let texts: Vec<&str> = blocks
                .iter()
                .filter(|block| kind(block) == "text")
                .filter_map(|block| block.get("text").and_then(Value::as_str))
                .collect();
            if texts.is_empty() {
                Line::Other
            } else {
                Line::Said(texts.join("\n"))
            }
        }
        Some("user") if !flag("isMeta") && !flag("isCompactSummary") => {
            let typed = content.is_some_and(Value::is_string)
                || (blocks.iter().any(|block| kind(block) == "text")
                    && !blocks.iter().any(|block| kind(block) == "tool_result"));
            if typed {
                Line::Start
            } else {
                Line::Other
            }
        }
        _ => Line::Other,
    }
}
