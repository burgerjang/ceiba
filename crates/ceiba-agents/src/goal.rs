//! The `Goal:` line of the current turn, read from the end of a session transcript.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

use ceiba_core::Agent;

use crate::cli::cli;

/// How many bytes at the end of a transcript the search reads; a turn that wrote more than this before its goal line reads as a turn without one.
pub const READ_LIMIT: u64 = 2 * 1024 * 1024;

/// The word that starts a goal line.
const MARK: &str = "Goal:";

/// What one transcript line is to the search for the goal line of a turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Line {
    /// The turn starts here: nothing before this line belongs to it.
    Start,
    /// Text that the assistant wrote to the user.
    Said(String),
    /// Anything else, such as a tool call, a tool output or a record of the CLI.
    Other,
}

/// The goal line in text of the assistant: the first line that starts with `Goal:`, without that word and without Markdown marks around it.
pub fn goal_in(text: &str) -> Option<String> {
    let marks = |c: char| c.is_whitespace() || matches!(c, '*' | '_' | '#' | '>' | '-' | '`');
    text.lines().find_map(|line| {
        let rest = line.trim_start_matches(marks).strip_prefix(MARK)?;
        let goal: String = rest
            .trim_matches(marks)
            .chars()
            .filter(|c| !c.is_control())
            .collect();
        (!goal.is_empty()).then_some(goal)
    })
}

/// What the transcript says about the goal line of a turn that made the tool call `call`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Lookup {
    /// The goal line of the turn.
    Found(String),
    /// The transcript holds the call and the turn has no goal line.
    Missing,
    /// The transcript does not hold the call yet, so the text before the call may still come.
    NotYet,
}

/// The newest goal line that the assistant wrote in the current turn of the transcript `path` of `agent`; `None` when the turn has none within `READ_LIMIT`.
pub fn goal_of_turn(agent: Agent, path: &Path) -> io::Result<Option<String>> {
    Ok(match scan(agent, path, None)? {
        Lookup::Found(goal) => Some(goal),
        Lookup::Missing | Lookup::NotYet => None,
    })
}

/// Like `goal_of_turn`, and says whether the transcript already holds the tool call with the id `call`; a CLI can write a call and the text before it after the hooks of the call ran.
pub fn goal_before_call(agent: Agent, path: &Path, call: &str) -> io::Result<Lookup> {
    scan(agent, path, Some(call))
}

/// Reads the turn from the end of the transcript back to its start.
fn scan(agent: Agent, path: &Path, call: Option<&str>) -> io::Result<Lookup> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let start = len.saturating_sub(READ_LIMIT);
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::with_capacity((len - start) as usize);
    file.take(READ_LIMIT).read_to_end(&mut bytes)?;
    let whole = match (start, bytes.iter().position(|byte| *byte == b'\n')) {
        (0, _) => &bytes[..],
        (_, Some(end)) => &bytes[end + 1..],
        (_, None) => &[],
    };
    let mut held = false;
    for line in whole.rsplit(|byte| *byte == b'\n') {
        let Ok(line) = std::str::from_utf8(line) else {
            continue;
        };
        held = held || call.is_some_and(|call| line.contains(call));
        match cli(agent).turn_line(line) {
            Line::Start => break,
            Line::Said(text) => {
                if let Some(goal) = goal_in(&text) {
                    return Ok(Lookup::Found(goal));
                }
            }
            Line::Other => {}
        }
    }
    Ok(if held {
        Lookup::Missing
    } else {
        Lookup::NotYet
    })
}

/// True when a transcript line can hold a goal line; the parsers skip every other line without decoding it.
pub(crate) fn may_hold_goal(line: &str) -> bool {
    line.contains(MARK)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn file(lines: &[&str]) -> tempfile::NamedTempFile {
        let mut file = tempfile::NamedTempFile::new().expect("a temporary file");
        for line in lines {
            writeln!(file, "{line}").expect("the line is written");
        }
        file
    }

    const CLAUDE_PROMPT: &str = r#"{"parentUuid":null,"isSidechain":false,"promptId":"p1","type":"user","message":{"role":"user","content":"Fix the total. Goal: no crash"},"uuid":"u1","timestamp":"2026-11-25T06:10:44.331Z"}"#;
    const CLAUDE_TOOL_USE: &str = r#"{"parentUuid":"a1","isSidechain":false,"message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_1","name":"Write","input":{"file_path":"/w/app.py","content":"Goal: in a file"}}]},"type":"assistant","uuid":"a2"}"#;
    const CLAUDE_TOOL_RESULT: &str = r#"{"parentUuid":"a2","isSidechain":false,"promptId":"p1","type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_1","is_error":true,"content":"Ceiba: write one line that starts with Goal: and says what the user wants."}]},"uuid":"u2","toolUseResult":"Error"}"#;

    fn claude_text(text: &str) -> String {
        let message =
            serde_json::json!({"role": "assistant", "content": [{"type": "text", "text": text}]});
        format!(
            r#"{{"parentUuid":"u1","isSidechain":false,"message":{message},"type":"assistant","uuid":"a1","apiBlockIndex":1}}"#
        )
    }

    const CODEX_START: &str = r#"{"timestamp":"2026-11-25T05:45:12.000Z","type":"event_msg","payload":{"type":"task_started","turn_id":"t1"}}"#;
    const CODEX_AGENTS: &str = r##"{"timestamp":"2026-11-25T05:45:12.100Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"# AGENTS.md instructions\nGoal: follow the rules"}]}}"##;
    const CODEX_PROMPT: &str = r#"{"timestamp":"2026-11-25T05:45:12.200Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Fix the total. Goal: no crash"}]}}"#;
    const CODEX_CALL: &str = r#"{"timestamp":"2026-11-25T05:45:14.000Z","type":"response_item","payload":{"type":"custom_tool_call","call_id":"call_1","name":"exec","input":"echo 'Goal: in a file' > app.py"}}"#;
    const CODEX_OUTPUT: &str = r#"{"timestamp":"2026-11-25T05:45:15.000Z","type":"response_item","payload":{"type":"custom_tool_call_output","call_id":"call_1","output":"Ceiba: write one line that starts with Goal: and says what the user wants."}}"#;

    fn codex_text(text: &str) -> String {
        let payload = serde_json::json!({
            "type": "message",
            "role": "assistant",
            "phase": "commentary",
            "content": [{"type": "output_text", "text": text}],
        });
        format!(
            r#"{{"timestamp":"2026-11-25T05:45:13.000Z","type":"response_item","payload":{payload}}}"#
        )
    }

    #[test]
    fn a_goal_line_starts_with_the_word_and_may_wear_markdown() {
        assert_eq!(
            goal_in(
                "I read the code.\nGoal: the total stops crashing on an empty cart.\nNow the edit."
            ),
            Some("the total stops crashing on an empty cart.".to_string())
        );
        assert_eq!(
            goal_in("**Goal:** 빈 장바구니에서 합계가 멈추지 않게 한다"),
            Some("빈 장바구니에서 합계가 멈추지 않게 한다".to_string())
        );
        assert_eq!(goal_in("> - Goal: one\nGoal: two"), Some("one".to_string()));
        assert_eq!(
            goal_in("Goal: a\u{1b}[31mb\u{7}"),
            Some("a[31mb".to_string())
        );
        for text in [
            "The Goal: is plain",
            "Goal:",
            "Goal: **",
            "goal: lower case",
            "Goals: many",
        ] {
            assert_eq!(goal_in(text), None, "{text}");
        }
    }

    #[test]
    fn the_goal_of_a_claude_turn_is_the_assistant_text_after_the_last_prompt() {
        let said = claude_text(
            "I use the feature playbook.\n\nGoal: the cart total works for an empty cart.",
        );
        let found = file(&[CLAUDE_PROMPT, &said, CLAUDE_TOOL_USE]);
        assert_eq!(
            goal_of_turn(Agent::Claude, found.path()).expect("the file reads"),
            Some("the cart total works for an empty cart.".to_string())
        );
        let old = claude_text("Goal: the goal of the turn before.");
        let stale = file(&[
            CLAUDE_PROMPT,
            &old,
            CLAUDE_PROMPT,
            &claude_text("No goal here."),
            CLAUDE_TOOL_USE,
        ]);
        assert_eq!(
            goal_of_turn(Agent::Claude, stale.path()).expect("the file reads"),
            None
        );
        let elsewhere = file(&[
            CLAUDE_PROMPT,
            CLAUDE_TOOL_USE,
            CLAUDE_TOOL_RESULT,
            CLAUDE_TOOL_USE,
        ]);
        assert_eq!(
            goal_of_turn(Agent::Claude, elsewhere.path()).expect("the file reads"),
            None
        );
        let retried = file(&[
            CLAUDE_PROMPT,
            CLAUDE_TOOL_USE,
            CLAUDE_TOOL_RESULT,
            &said,
            CLAUDE_TOOL_USE,
        ]);
        assert!(goal_of_turn(Agent::Claude, retried.path())
            .expect("the file reads")
            .is_some());
    }

    #[test]
    fn a_claude_record_that_is_not_a_prompt_of_the_user_does_not_start_a_turn() {
        let said = claude_text("Goal: keep the goal across a tool result and a note.");
        let note = r#"{"isSidechain":false,"isMeta":true,"type":"user","message":{"role":"user","content":[{"type":"text","text":"<system-reminder>a note</system-reminder>"}]},"uuid":"u3"}"#;
        let summary = r#"{"isSidechain":false,"isCompactSummary":true,"type":"user","message":{"role":"user","content":"This session is being continued."},"uuid":"u4"}"#;
        let side = r#"{"isSidechain":true,"type":"user","message":{"role":"user","content":"Search the code."},"uuid":"u5"}"#;
        let side_text = r#"{"isSidechain":true,"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Goal: a goal of a subagent."}]},"uuid":"a5"}"#;
        let kept = file(&[
            CLAUDE_PROMPT,
            &said,
            CLAUDE_TOOL_USE,
            CLAUDE_TOOL_RESULT,
            note,
            summary,
            side,
            CLAUDE_TOOL_USE,
        ]);
        assert_eq!(
            goal_of_turn(Agent::Claude, kept.path()).expect("the file reads"),
            Some("keep the goal across a tool result and a note.".to_string())
        );
        let only_side = file(&[CLAUDE_PROMPT, side_text, CLAUDE_TOOL_USE]);
        assert_eq!(
            goal_of_turn(Agent::Claude, only_side.path()).expect("the file reads"),
            None
        );
    }

    #[test]
    fn the_goal_of_a_codex_turn_is_the_assistant_text_after_the_turn_started() {
        let said = codex_text("Goal: the cart total works for an empty cart.");
        let found = file(&[CODEX_START, CODEX_AGENTS, CODEX_PROMPT, &said, CODEX_CALL]);
        assert_eq!(
            goal_of_turn(Agent::Codex, found.path()).expect("the file reads"),
            Some("the cart total works for an empty cart.".to_string())
        );
        let old = codex_text("Goal: the goal of the turn before.");
        let stale = file(&[
            CODEX_START,
            CODEX_PROMPT,
            &old,
            CODEX_START,
            CODEX_AGENTS,
            CODEX_PROMPT,
            &codex_text("No goal here."),
            CODEX_CALL,
        ]);
        assert_eq!(
            goal_of_turn(Agent::Codex, stale.path()).expect("the file reads"),
            None
        );
        let elsewhere = file(&[
            CODEX_START,
            CODEX_AGENTS,
            CODEX_PROMPT,
            CODEX_CALL,
            CODEX_OUTPUT,
            CODEX_CALL,
        ]);
        assert_eq!(
            goal_of_turn(Agent::Codex, elsewhere.path()).expect("the file reads"),
            None
        );
    }

    #[test]
    fn a_turn_without_a_goal_line_is_missing_only_when_the_transcript_holds_the_call() {
        let said = claude_text("Goal: the cart total works for an empty cart.");
        let look = |lines: &[&str], call: &str| {
            goal_before_call(Agent::Claude, file(lines).path(), call).expect("the file reads")
        };
        assert_eq!(look(&[CLAUDE_PROMPT], "toolu_1"), Lookup::NotYet);
        assert_eq!(
            look(&[CLAUDE_PROMPT, CLAUDE_TOOL_USE], "toolu_1"),
            Lookup::Missing
        );
        assert_eq!(
            look(&[CLAUDE_PROMPT, CLAUDE_TOOL_USE], "toolu_2"),
            Lookup::NotYet
        );
        assert_eq!(
            look(&[CLAUDE_TOOL_USE, CLAUDE_PROMPT], "toolu_1"),
            Lookup::NotYet
        );
        let found = Lookup::Found("the cart total works for an empty cart.".to_string());
        assert_eq!(look(&[CLAUDE_PROMPT, &said], "toolu_1"), found);
        assert_eq!(
            look(&[CLAUDE_PROMPT, CLAUDE_TOOL_USE, &said], "toolu_1"),
            found
        );
    }

    #[test]
    fn a_transcript_is_read_from_its_end_and_no_further_than_the_limit() {
        let said = claude_text("Goal: found near the end.");
        let filler = format!(
            r#"{{"type":"attachment","text":"{}"}}"#,
            "x".repeat(64 * 1024)
        );
        let mut lines: Vec<&str> = vec![CLAUDE_PROMPT, &said];
        lines.extend(std::iter::repeat_n(filler.as_str(), 8));
        let near = file(&lines);
        assert!(goal_of_turn(Agent::Claude, near.path())
            .expect("the file reads")
            .is_some());
        lines.extend(std::iter::repeat_n(filler.as_str(), 32));
        let far = file(&lines);
        assert_eq!(
            goal_of_turn(Agent::Claude, far.path()).expect("the file reads"),
            None
        );
    }

    #[test]
    fn a_transcript_that_is_missing_or_broken_is_an_error_or_no_goal() {
        assert!(goal_of_turn(
            Agent::Claude,
            Path::new("/nonexistent/ceiba/transcript.jsonl")
        )
        .is_err());
        let said = claude_text("Goal: read past a broken line.");
        let broken = file(&[
            CLAUDE_PROMPT,
            &said,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Goal: cut"#,
        ]);
        assert_eq!(
            goal_of_turn(Agent::Claude, broken.path()).expect("the file reads"),
            Some("read past a broken line.".to_string())
        );
        assert_eq!(
            goal_of_turn(Agent::Codex, file(&[]).path()).expect("the file reads"),
            None
        );
    }
}
