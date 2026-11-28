//! Claude Code transcripts: `~/.claude/projects/<project folder>/<sessionId>.jsonl`, usage summed once per assistant message.

use crate::sessions::transcript::{
    bounded_records, clean_title, every_record, extract_intent, gather_jsonl, handoff_source,
    human_prompt_text, looks_like_subagent_title, metadata_windows, parse_ts, IDENTITY_READ_BYTES,
    METADATA_HEAD_BYTES,
};
use ceiba_core::discovery::{self, ParseMode, Scope, SessionSource, SessionStore};
use ceiba_core::{Agent, ModelInUse, Session, TokenUsage};
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use unicode_normalization::UnicodeNormalization;

/// Upper bound on one record of a transcript, so a corrupt file cannot exhaust memory.
const MAX_CLAUDE_RECORD_BYTES: usize = 64 * 1024 * 1024;
/// How far from the start of a transcript the first prompt is looked for when it is not in the head window; Claude Code writes long startup records before it.
const MAX_CLAUDE_TITLE_BYTES: u64 = 1024 * 1024;
/// Claude Code keeps this many characters of a long project folder name before the hash suffix.
const MAX_PROJECT_DIR_CHARS: usize = 200;
/// Record types of a conversation turn; only these carry the `agentName` of an orchestrated helper.
const TURN_TYPES: [&str; 4] = ["user", "assistant", "system", "attachment"];

/// The Claude Code session store.
#[derive(Debug, Clone, Copy, Default)]
pub struct ClaudeStore;

impl SessionStore for ClaudeStore {
    fn agent(&self) -> Agent {
        Agent::Claude
    }

    fn gather(&self, dir: &Path, scope: &Scope) -> (Vec<(PathBuf, Option<PathBuf>)>, bool) {
        gather_claude_items(dir, scope)
    }

    fn gather_narrows_by_scope(&self) -> bool {
        true
    }

    fn parse(&self, source: &SessionSource, mode: ParseMode) -> io::Result<Option<Session>> {
        parse_claude_file_mode(&source.file, source.cwd_override.as_deref(), mode)
    }

    fn validate_header(&self, session: &Session) -> io::Result<()> {
        let file = File::open(&session.file)?;
        // Small transcripts keep the filename and folder fallbacks.
        if file.metadata()?.len() <= METADATA_HEAD_BYTES {
            return Ok(());
        }
        let mut id = None;
        let mut cwd = None;
        let mut read_bytes = 0;
        for line in bounded_records(file, IDENTITY_READ_BYTES)? {
            let line = line?;
            if read_bytes >= METADATA_HEAD_BYTES {
                break;
            }
            read_bytes += line.len() as u64 + 1;
            let Ok(record) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if id.is_none() {
                id = record
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
            }
            if cwd.is_none() {
                cwd = record.get("cwd").and_then(Value::as_str).map(PathBuf::from);
            }
            if id.is_some() && cwd.is_some() {
                break;
            }
        }
        let id_matches = session.is_subagent || id.as_deref() == Some(session.id.as_str());
        if !id_matches || cwd.as_ref() != Some(&session.cwd) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "native session identity is missing or changed in the bounded header",
            ));
        }
        Ok(())
    }

    fn measure_usage(&self, source: &SessionSource) -> io::Result<Option<(Session, bool)>> {
        let Some(session) = discovery::parse_with(self, source, ParseMode::Full)? else {
            return Ok(None);
        };
        Ok(Some((session, false)))
    }
}

/// The model and effort of one Claude Code record: an assistant record carries `message.model` and a top-level `effort`.
pub fn model_in_record(record: &Value) -> Option<ModelInUse> {
    if record.get("type").and_then(Value::as_str) != Some("assistant") {
        return None;
    }
    let model = record
        .get("message")
        .and_then(|message| message.get("model"))
        .and_then(Value::as_str)
        .filter(|model| !model.is_empty() && !model.starts_with('<'))?;
    Some(ModelInUse {
        model: model.to_string(),
        effort: record
            .get("effort")
            .and_then(Value::as_str)
            .filter(|effort| !effort.is_empty())
            .map(str::to_string),
    })
}

/// The project folder Claude Code makes for `cwd`: NFC, then every UTF-16 unit that is not an ASCII letter or digit becomes `-`.
pub fn project_dir_name(cwd: &Path) -> String {
    let nfc: String = cwd.to_string_lossy().nfc().collect();
    let mut name = String::with_capacity(nfc.len());
    for ch in nfc.chars() {
        if ch.is_ascii_alphanumeric() {
            name.push(ch);
        } else {
            name.extend(std::iter::repeat_n('-', ch.len_utf16()));
        }
    }
    if name.len() <= MAX_PROJECT_DIR_CHARS {
        return name;
    }
    format!("{}-{}", &name[..MAX_PROJECT_DIR_CHARS], name_hash(&nfc))
}

/// The suffix of a long project folder: a 32-bit djb2 over UTF-16 units, absolute value, base 36.
fn name_hash(text: &str) -> String {
    let mut hash: i32 = 0;
    for unit in text.encode_utf16() {
        hash = hash
            .wrapping_shl(5)
            .wrapping_sub(hash)
            .wrapping_add(i32::from(unit));
    }
    let mut value = hash.unsigned_abs();
    if value == 0 {
        return "0".to_string();
    }
    let mut digits = Vec::new();
    while value > 0 {
        digits.push(char::from_digit(value % 36, 36).unwrap_or('0'));
        value /= 36;
    }
    digits.iter().rev().collect()
}

/// Which project folders hold a working directory's sessions, and whether the folder alone proves the cwd.
fn folder_match(name: &str, want: &str) -> Option<bool> {
    if name == want {
        return Some(true);
    }
    // A long name whose hash suffix differs is matched by its prefix; the transcript cwd then decides.
    let long = want.len() > MAX_PROJECT_DIR_CHARS
        && name.len() > MAX_PROJECT_DIR_CHARS + 1
        && name.as_bytes()[MAX_PROJECT_DIR_CHARS] == b'-'
        && name[..MAX_PROJECT_DIR_CHARS] == want[..MAX_PROJECT_DIR_CHARS];
    long.then_some(false)
}

/// Gather by folder name, so a working-dir scope opens only its own project folders.
fn gather_claude_items(root: &Path, scope: &Scope) -> (Vec<(PathBuf, Option<PathBuf>)>, bool) {
    let mut out = Vec::new();
    let mut complete = true;
    let want = match scope {
        Scope::WorkingDir(p) => Some((p, project_dir_name(p))),
        Scope::Global => None,
    };
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) => return (out, error.kind() == io::ErrorKind::NotFound),
    };
    for entry in entries {
        let Ok(entry) = entry else {
            complete = false;
            continue;
        };
        let dir = entry.path();
        let Ok(metadata) = dir.metadata() else {
            complete = false;
            continue;
        };
        if !metadata.is_dir() {
            continue;
        }
        let cwd_override = match &want {
            None => None,
            Some((cwd, name)) => {
                let folder = dir.file_name().and_then(|n| n.to_str()).unwrap_or("");
                match folder_match(folder, name) {
                    Some(true) => Some((*cwd).clone()),
                    Some(false) => None,
                    None => continue,
                }
            }
        };
        let (paths, bucket_complete) = gather_jsonl(&dir);
        complete &= bucket_complete;
        for path in paths {
            out.push((path, cwd_override.clone()));
        }
    }
    (out, complete)
}

type TranscriptLines = Box<dyn Iterator<Item = io::Result<String>>>;

fn transcript_lines(path: &Path, mode: ParseMode) -> io::Result<(TranscriptLines, bool)> {
    match mode {
        ParseMode::Full => Ok((
            Box::new(every_record(File::open(path)?, MAX_CLAUDE_RECORD_BYTES)),
            true,
        )),
        ParseMode::Metadata => {
            let window = metadata_windows(path)?;
            let lines: Vec<io::Result<String>> = window
                .bytes
                .split(|&byte| byte == b'\n')
                .map(|line| {
                    String::from_utf8(line.to_vec())
                        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
                })
                .collect();
            Ok((Box::new(lines.into_iter()), window.complete))
        }
    }
}

fn parse_claude_file_mode(
    path: &Path,
    cwd_override: Option<&Path>,
    mode: ParseMode,
) -> io::Result<Option<Session>> {
    let (lines, complete) = transcript_lines(path, mode)?;
    let mut id: Option<String> = None;
    let mut cwd: Option<PathBuf> = None;
    let mut started_at: Option<DateTime<Utc>> = None;
    let mut last_active: Option<DateTime<Utc>> = None;
    let mut last_prompt_at: Option<DateTime<Utc>> = None;
    let mut tokens = TokenUsage::default();
    let mut usage_by_message: HashMap<String, TokenUsage> = HashMap::new();
    let mut title: Option<String> = None;
    let mut custom_title: Option<String> = None;
    let mut ai_title: Option<String> = None;
    let mut handoff: Option<String> = None;
    let mut is_sidechain = false;
    let mut has_agent_name = false;
    let mut headless_entry = false;
    let mut other_entry = false;
    let mut valid_record = false;

    for line in lines {
        let line = line?;
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let record_type = v.get("type").and_then(Value::as_str).unwrap_or("");
        let timestamp = v
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(parse_ts);
        valid_record |= v
            .get("sessionId")
            .and_then(Value::as_str)
            .is_some_and(|id| !id.trim().is_empty())
            || (timestamp.is_some()
                && matches!(record_type, "user" | "assistant" | "system")
                && (v.get("message").is_some_and(Value::is_object)
                    || v.get("cwd").is_some_and(Value::is_string)));
        if let Some(ts) = timestamp {
            if started_at.is_none() {
                started_at = Some(ts);
            }
            last_active = Some(ts);
        }
        if id.is_none() {
            id = v
                .get("sessionId")
                .and_then(Value::as_str)
                .map(str::to_string);
        }
        if cwd.is_none() {
            cwd = v.get("cwd").and_then(Value::as_str).map(PathBuf::from);
        }
        if v.get("isSidechain").and_then(Value::as_bool) == Some(true) {
            is_sidechain = true;
        }
        // `/rename` writes its own `agent-name` record; only a turn that carries `agentName` marks a helper.
        if TURN_TYPES.contains(&record_type)
            && v.get("agentName")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
        {
            has_agent_name = true;
        }
        match v.get("entrypoint").and_then(Value::as_str) {
            Some("sdk-cli") => headless_entry = true,
            Some(_) => other_entry = true,
            None => {}
        }
        match record_type {
            "user" => {
                let message = v.get("message");
                // Meta records and tool results are user-shaped but are neither the title nor human activity.
                if v.get("isMeta").and_then(Value::as_bool) != Some(true)
                    && claude_message_is_human(message)
                {
                    if title.is_none() {
                        let text = message.and_then(extract_claude_text);
                        match text.as_deref().and_then(handoff_source) {
                            Some(source) => handoff = handoff.or(Some(source)),
                            None => title = text.map(|text| extract_intent(&text)),
                        }
                    }
                    if let Some(ts) = timestamp {
                        last_prompt_at = Some(last_prompt_at.map_or(ts, |last| last.max(ts)));
                    }
                }
            }
            "ai-title" => {
                if let Some(text) = v.get("aiTitle").and_then(Value::as_str) {
                    let cleaned = clean_title(text);
                    // A title that Claude Code made from a hand-off note names the note, not the task.
                    let of_a_note = cleaned.to_lowercase().contains("handoff from");
                    ai_title = (cleaned != "(empty)" && !of_a_note)
                        .then_some(cleaned)
                        .or(ai_title);
                }
            }
            "custom-title" => {
                if let Some(text) = v.get("customTitle").and_then(Value::as_str) {
                    let cleaned = clean_title(text);
                    custom_title = (cleaned != "(empty)").then_some(cleaned).or(custom_title);
                }
            }
            "assistant" if mode == ParseMode::Full => {
                let message = v.get("message");
                if let Some(usage) = message.and_then(|m| m.get("usage")) {
                    // Claude Code writes one record per content block, each repeating the message's usage.
                    match message.and_then(|m| m.get("id")).and_then(Value::as_str) {
                        Some(id) => {
                            let mut one = TokenUsage::default();
                            add_claude_usage(&mut one, usage);
                            usage_by_message.insert(id.to_string(), one);
                        }
                        None => add_claude_usage(&mut tokens, usage),
                    }
                }
            }
            _ => {}
        }
    }

    if !valid_record {
        return Ok(None);
    }
    for usage in usage_by_message.values() {
        tokens.add(usage);
    }

    // The transcript's own cwd wins; folder names collide across real paths, so they are only a fallback.
    let cwd = cwd
        .or_else(|| cwd_override.map(Path::to_path_buf))
        .unwrap_or_else(|| decode_claude_cwd(path.parent()));
    // The windows of a long transcript can miss its first prompt, or hold only a later one; the first prompt within reach wins.
    if !complete {
        let (first, source) = first_prompt(path)?;
        title = first.or(title);
        handoff = source.or(handoff);
    }
    let prompt_title = match (handoff, title, ai_title) {
        (Some(_), _, Some(generated)) | (None, None, Some(generated)) => generated,
        (_, Some(title), _) => title,
        (Some(source), None, None) => format!("handoff from {source}"),
        (None, None, None) if complete => "(empty)".to_string(),
        (None, None, None) => "(unknown title)".to_string(),
    };
    // A run recorded only as `claude -p` was started by a script or another agent, not typed by the user.
    let headless_only = headless_entry && !other_entry;
    let is_subagent =
        is_sidechain || has_agent_name || headless_only || looks_like_subagent_title(&prompt_title);
    let stem_id = path
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::to_string);
    // A helper transcript records its parent's `sessionId`, so its own file stem is its id.
    let id = if is_subagent {
        stem_id.or(id)
    } else {
        id.or(stem_id)
    };
    let Some(id) = id else {
        return Ok(None);
    };
    Ok(Some(Session {
        id,
        agent: Agent::Claude,
        cwd,
        file: path.to_path_buf(),
        started_at,
        last_active,
        last_prompt_at,
        tokens,
        title: custom_title.unwrap_or(prompt_title),
        archived: false,
        is_subagent,
        context_pct: None,
    }))
}

/// True when a `type: "user"` record feeds a tool's result back: its content holds a `tool_result` block.
fn claude_message_is_tool_result(message: Option<&Value>) -> bool {
    let Some(content) = message.and_then(|m| m.get("content")) else {
        return false;
    };
    let Some(blocks) = content.as_array() else {
        return false;
    };
    blocks
        .iter()
        .any(|b| b.get("type").and_then(Value::as_str) == Some("tool_result"))
}

/// The title of the first prompt within `MAX_CLAUDE_TITLE_BYTES` of the start of a transcript, and the source of a hand-off note that comes before it.
fn first_prompt(path: &Path) -> io::Result<(Option<String>, Option<String>)> {
    let mut handoff = None;
    for line in bounded_records(File::open(path)?, MAX_CLAUDE_TITLE_BYTES)? {
        let line = line?;
        if !line.contains("\"user\"") {
            continue;
        }
        let Ok(record) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let message = record.get("message");
        if record.get("type").and_then(Value::as_str) != Some("user")
            || record.get("isMeta").and_then(Value::as_bool) == Some(true)
            || !claude_message_is_human(message)
        {
            continue;
        }
        let text = message.and_then(extract_claude_text);
        match text.as_deref().and_then(handoff_source) {
            Some(source) => handoff = handoff.or(Some(source)),
            None => return Ok((text.map(|text| extract_intent(&text)), handoff)),
        }
    }
    Ok((None, handoff))
}

fn claude_message_is_human(message: Option<&Value>) -> bool {
    !claude_message_is_tool_result(message)
        && message.is_some_and(|message| {
            extract_claude_text(message).map_or_else(
                || {
                    message
                        .get("content")
                        .and_then(Value::as_array)
                        .is_some_and(|items| !items.is_empty())
                },
                |text| human_prompt_text(&text),
            )
        })
}

fn extract_claude_text(message: &Value) -> Option<String> {
    let content = message.get("content")?;
    if let Some(s) = content.as_str() {
        return Some(s.to_string());
    }
    if let Some(arr) = content.as_array() {
        let mut out = String::new();
        for item in arr {
            if item.get("type").and_then(Value::as_str) == Some("text") {
                if let Some(text) = item.get("text").and_then(Value::as_str) {
                    out.push_str(text);
                }
            }
        }
        return (!out.is_empty()).then_some(out);
    }
    None
}

fn add_claude_usage(tokens: &mut TokenUsage, usage: &Value) {
    let g = |k: &str| usage.get(k).and_then(Value::as_u64).unwrap_or(0);
    let input = g("input_tokens");
    let output = g("output_tokens");
    let cache_creation = g("cache_creation_input_tokens");
    let cache_read = g("cache_read_input_tokens");
    tokens.input = tokens.input.saturating_add(input);
    tokens.output = tokens.output.saturating_add(output);
    tokens.cached = tokens.cached.saturating_add(cache_read);
    tokens.total = tokens
        .total
        .saturating_add(input)
        .saturating_add(output)
        .saturating_add(cache_creation)
        .saturating_add(cache_read);
}

/// Lossy inverse of [`project_dir_name`] for a transcript without a `cwd`: every `-` becomes `/`.
fn decode_claude_cwd(dir: Option<&Path>) -> PathBuf {
    let name = dir
        .and_then(Path::file_name)
        .and_then(|n| n.to_str())
        .unwrap_or("");
    PathBuf::from(name.replace('-', "/"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sessions::transcript::METADATA_TAIL_BYTES;

    fn parse_claude_file(path: &Path, cwd_override: Option<&Path>) -> Option<Session> {
        parse_claude_file_mode(path, cwd_override, ParseMode::Full)
            .ok()
            .flatten()
    }

    #[test]
    fn title_regression_claude_selects_first_human_task() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("human-task.jsonl");
        let ignored = [
            serde_json::json!({"isMeta":true,"message":{"content":"Generated context that looks like a request"}}),
            serde_json::json!({"message":{"content":"<local-command-caveat>The command below was run directly in Claude Code, not sent to you as a request.</local-command-caveat>"}}),
            serde_json::json!({"message":{"content":"<command-name>/clear</command-name><command-message>clear</command-message><command-args></command-args>"}}),
            serde_json::json!({"message":{"content":[{"type":"text","text":"Tool execution details"},{"type":"tool_result","content":"finished"}]}}),
            serde_json::json!({"message":{"content":"<task-notification><summary>Background task finished</summary></task-notification>"}}),
        ];
        for ignored in ignored {
            let mut record = ignored;
            record["type"] = "user".into();
            record["sessionId"] = "human-task".into();
            record["cwd"] = "/work".into();
            record["timestamp"] = "2026-01-01T00:00:00Z".into();
            let human = serde_json::json!({
                "type":"user","sessionId":"human-task","timestamp":"2026-01-01T00:01:00Z",
                "message":{"content":"Fix the failing login test"}
            });
            let mut later = record.clone();
            later["timestamp"] = "2026-01-01T00:02:00Z".into();
            std::fs::write(&path, format!("{record}\n{human}\n{later}\n")).unwrap();
            for mode in [ParseMode::Metadata, ParseMode::Full] {
                let session = parse_claude_file_mode(&path, None, mode).unwrap().unwrap();
                assert_eq!(session.title, "Fix the failing login test", "{record}");
                assert_eq!(
                    session.last_prompt_at,
                    parse_ts("2026-01-01T00:01:00Z"),
                    "{record}"
                );
            }
        }
    }

    #[test]
    fn title_regression_claude_unwraps_context_before_human_task() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wrapped-task.jsonl");
        let record = serde_json::json!({
            "type":"user","sessionId":"wrapped-task","cwd":"/work","timestamp":"2026-01-01T00:00:00Z",
            "message":{"content":"<system-reminder>Injected runtime context</system-reminder>\nPlease fix Slack notifications"}
        });
        std::fs::write(&path, format!("{record}\n")).unwrap();
        for mode in [ParseMode::Metadata, ParseMode::Full] {
            let session = parse_claude_file_mode(&path, None, mode).unwrap().unwrap();
            assert_eq!(session.title, "Please fix Slack notifications");
            assert_eq!(session.last_prompt_at, parse_ts("2026-01-01T00:00:00Z"));
        }
    }

    #[test]
    fn title_regression_no_human_task_uses_safe_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join("claude.jsonl");
        std::fs::write(&claude, concat!(
            "{\"type\":\"user\",\"sessionId\":\"claude\",\"cwd\":\"/work\",\"timestamp\":\"2026-01-01T00:00:00Z\",\"isMeta\":true,\"message\":{\"content\":\"<local-command-caveat>The command below was run directly in Claude Code, not sent to you as a request.</local-command-caveat>\"}}\n",
            "{\"type\":\"user\",\"sessionId\":\"claude\",\"timestamp\":\"2026-01-01T00:01:00Z\",\"message\":{\"content\":\"<command-name>/clear</command-name>\"}}\n"
        )).unwrap();
        for session in [
            parse_claude_file_mode(&claude, None, ParseMode::Metadata)
                .unwrap()
                .unwrap(),
            parse_claude_file(&claude, None).unwrap(),
        ] {
            assert_eq!(session.title, "(empty)");
            assert_eq!(session.last_prompt_at, None);
        }
    }

    fn user(text: &str, minute: u32) -> String {
        serde_json::json!({
            "type":"user","sessionId":"s","cwd":"/work","timestamp":format!("2026-01-01T00:{minute:02}:00Z"),
            "message":{"content":text}
        })
        .to_string()
    }

    fn filler(bytes: usize) -> String {
        serde_json::json!({"type":"attachment","sessionId":"s","text":"x".repeat(bytes)})
            .to_string()
    }

    fn title_of(lines: &[String]) -> String {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        std::fs::write(&path, format!("{}\n", lines.join("\n"))).unwrap();
        parse_claude_file_mode(&path, None, ParseMode::Metadata)
            .unwrap()
            .unwrap()
            .title
    }

    #[test]
    fn a_first_prompt_behind_long_startup_records_is_still_the_title() {
        let startup = filler(METADATA_HEAD_BYTES as usize + 8 * 1024);
        let tail = filler(METADATA_TAIL_BYTES as usize * 2);
        let lines = [
            startup.clone(),
            user("Fix the login test", 1),
            tail.clone(),
            user("And the logout test", 2),
        ];
        assert_eq!(title_of(&lines), "Fix the login test");
        let late = [startup, tail, user("Only a late prompt", 3)];
        assert_eq!(
            title_of(&late),
            "Only a late prompt",
            "a prompt in the tail still names a session without an earlier one"
        );
    }

    #[test]
    fn a_generated_title_names_a_session_whose_first_prompt_is_out_of_reach() {
        let ai =
            serde_json::json!({"type":"ai-title","sessionId":"s","aiTitle":"Login test repair"})
                .to_string();
        let hidden = [
            filler(MAX_CLAUDE_TITLE_BYTES as usize + 1024),
            user("Fix the login test", 1),
            filler(METADATA_TAIL_BYTES as usize * 2),
            ai.clone(),
        ];
        assert_eq!(title_of(&hidden), "Login test repair");
        let typed = [user("Fix the login test", 1), ai];
        assert_eq!(
            title_of(&typed),
            "Fix the login test",
            "the prompt of the user comes first"
        );
    }

    #[test]
    fn a_hand_off_session_is_named_by_its_generated_title_or_its_next_prompt() {
        let note = |from: &str| {
            user(
                &format!("<pasted_content id=\"773a\">\n\n\n---\n\n{from} handoff from codex to claude.\n\nSource session:\n- agent: codex\n- session id: 01a1\n</pasted_content>"),
                1,
            )
        };
        let ai = serde_json::json!({"type":"ai-title","sessionId":"s","aiTitle":"NLB EIP guide"})
            .to_string();
        for from in ["MindPlayer", "Ceiba"] {
            assert_eq!(title_of(&[note(from)]), "handoff from codex", "{from}");
            assert_eq!(
                title_of(&[note(from), user("Is this the best UI?", 2)]),
                "Is this the best UI?"
            );
            assert_eq!(
                title_of(&[note(from), user("Is this the best UI?", 2), ai.clone()]),
                "NLB EIP guide"
            );
            let of_the_note = serde_json::json!({"type":"ai-title","sessionId":"s","aiTitle":"MindPlayer handoff from Codex to Claude"}).to_string();
            assert_eq!(
                title_of(&[
                    note(from),
                    user("Open the pull request link", 2),
                    of_the_note
                ]),
                "Open the pull request link",
                "a generated title that only names the note is not used"
            );
        }
        let plain = user("Explain the handoff from codex to claude in MindPlayer", 1);
        assert_eq!(
            title_of(&[plain]),
            "Explain the handoff from codex to claude in MindPlayer"
        );
    }

    #[test]
    fn title_regression_metadata_does_not_scan_hidden_middle_or_tokens() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bounded-title.jsonl");
        let mut file = File::create(&path).unwrap();
        writeln!(
            file,
            "{}",
            serde_json::json!({
                "type":"user","sessionId":"bounded-title","cwd":"/work",
                "isMeta":true,"message":{"content":"Internal startup context"}
            })
        )
        .unwrap();
        file.write_all(&vec![b' '; MAX_CLAUDE_TITLE_BYTES as usize + 1024])
            .unwrap();
        writeln!(file).unwrap();
        writeln!(
            file,
            "{}",
            serde_json::json!({
                "type":"user","timestamp":"2026-01-01T00:01:00Z",
                "message":{"content":"Repair the hidden middle task"}
            })
        )
        .unwrap();
        file.write_all(&vec![b' '; METADATA_TAIL_BYTES as usize * 2])
            .unwrap();
        writeln!(file).unwrap();
        writeln!(
            file,
            "{}",
            serde_json::json!({
                "type":"assistant","message":{"usage":{"input_tokens":10,"output_tokens":5}}
            })
        )
        .unwrap();
        drop(file);
        let metadata = parse_claude_file_mode(&path, None, ParseMode::Metadata)
            .unwrap()
            .unwrap();
        assert_eq!(metadata.title, "(unknown title)");
        assert_eq!(metadata.last_prompt_at, None);
        assert_eq!(metadata.tokens, TokenUsage::default());
        let full = parse_claude_file(&path, None).unwrap();
        assert_eq!(full.title, "Repair the hidden middle task");
        assert_eq!(full.tokens.total, 15);
    }

    #[test]
    fn a_message_split_into_several_records_counts_its_usage_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("split.jsonl");
        let usage = serde_json::json!({"input_tokens":2,"output_tokens":10,"cache_creation_input_tokens":100,"cache_read_input_tokens":1000});
        let record = |id: &str| {
            serde_json::json!({"type":"assistant","sessionId":"s","cwd":"/work","timestamp":"2026-01-01T00:00:00Z",
                "message":{"id":id,"role":"assistant","usage":usage}})
        };
        let text = [
            record("msg-1"),
            record("msg-1"),
            record("msg-1"),
            record("msg-2"),
        ]
        .iter()
        .map(|record| format!("{record}\n"))
        .collect::<Vec<_>>()
        .concat();
        std::fs::write(&path, text).unwrap();
        let session = parse_claude_file_mode(&path, None, ParseMode::Full)
            .unwrap()
            .unwrap();
        assert_eq!(session.tokens.total, 1112 * 2);
        assert_eq!(session.tokens.fresh(), 112 * 2);
    }

    #[test]
    fn the_last_assistant_record_names_the_model_and_effort() {
        let lines = [
            r#"{"type":"assistant","effort":"high","message":{"model":"claude-sonnet-5-5"}}"#,
            r#"{"type":"user","message":{"content":"/model"}}"#,
            r#"{"type":"assistant","effort":"medium","message":{"model":"claude-opus-5-5"}}"#,
            r#"{"type":"assistant","message":{"model":"<synthetic>"}}"#,
        ];
        let last = lines
            .iter()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter_map(|record| model_in_record(&record))
            .next_back();
        assert_eq!(
            last,
            Some(ModelInUse {
                model: "claude-opus-5-5".to_string(),
                effort: Some("medium".to_string()),
            })
        );
        let user = serde_json::json!({"type":"user","message":{"model":"claude-opus-5-5"}});
        assert_eq!(model_in_record(&user), None);
    }

    #[test]
    fn claude_usage_sums_all_components() {
        let mut t = TokenUsage::default();
        let usage = serde_json::json!({
            "input_tokens": 2,
            "output_tokens": 1080,
            "cache_creation_input_tokens": 2209,
            "cache_read_input_tokens": 42463
        });
        add_claude_usage(&mut t, &usage);
        add_claude_usage(&mut t, &usage);
        assert_eq!(t.input, 4);
        assert_eq!(t.output, 2160);
        assert_eq!(t.cached, 42463 * 2);
        assert_eq!(t.total, (2 + 1080 + 2209 + 42463) * 2);
        assert_eq!(t.fresh(), (2 + 1080 + 2209) * 2);
    }

    #[test]
    fn claude_text_handles_string_and_array() {
        let s = serde_json::json!({"content": "hi there"});
        assert_eq!(extract_claude_text(&s).as_deref(), Some("hi there"));
        let a = serde_json::json!({"content": [
            {"type": "text", "text": "foo "},
            {"type": "tool_use", "name": "x"},
            {"type": "text", "text": "bar"}
        ]});
        assert_eq!(extract_claude_text(&a).as_deref(), Some("foo bar"));
    }

    #[test]
    fn encode_cwd_matches_claude_dirname() {
        assert_eq!(
            project_dir_name(Path::new("/Users/jane.doe/Work/my-project")),
            "-Users-jane-doe-Work-my-project"
        );
    }

    #[test]
    fn project_dir_name_replaces_every_character_that_is_not_an_ascii_letter_or_digit() {
        assert_eq!(
            project_dir_name(Path::new("/Users/jane/My Project_v2 (old)")),
            "-Users-jane-My-Project-v2--old-"
        );
        assert_eq!(project_dir_name(Path::new("/work/문서")), "-work---");
        assert_eq!(
            project_dir_name(Path::new("/work/\u{1112}\u{1161}\u{11ab}")),
            "-work--",
            "NFD jamo compose to one syllable before replacement"
        );
        assert_eq!(project_dir_name(Path::new("/work/a\u{1F600}")), "-work-a--");
    }

    #[test]
    fn long_project_dir_name_keeps_200_characters_and_a_base36_djb2_suffix() {
        let cwd = format!("/work/{}", "a".repeat(250));
        let name = project_dir_name(Path::new(&cwd));
        assert_eq!(&name[..200], &format!("-work-{}", "a".repeat(194)));
        assert_eq!(&name[200..201], "-");
        assert_eq!(&name[201..], name_hash(&cwd));
        assert_eq!(name_hash("a"), "2p");
        assert_eq!(name_hash("hello"), "1n1e4y");
        assert_eq!(name_hash(""), "0");
    }

    #[test]
    fn long_folder_with_another_hash_is_matched_by_prefix_without_trusting_the_folder() {
        let want = format!("{}-abc", "x".repeat(200));
        assert_eq!(folder_match(&want, &want), Some(true));
        assert_eq!(
            folder_match(&format!("{}-zzz", "x".repeat(200)), &want),
            Some(false)
        );
        assert_eq!(folder_match(&"x".repeat(200), &want), None);
        assert_eq!(folder_match("-work", "-work-a"), None);
    }

    #[test]
    fn rename_record_is_not_a_helper_and_custom_title_is_the_title() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("renamed.jsonl");
        let records = [
            serde_json::json!({"type":"user","sessionId":"renamed","cwd":"/work","timestamp":"2026-01-01T00:00:00Z","entrypoint":"cli","message":{"content":"Fix the login test"}}),
            serde_json::json!({"type":"custom-title","customTitle":"Old name","sessionId":"renamed"}),
            serde_json::json!({"type":"agent-name","agentName":"login-fix","sessionId":"renamed"}),
            serde_json::json!({"type":"custom-title","customTitle":"Login \u{1b}[31mfix","sessionId":"renamed"}),
        ];
        let text: Vec<String> = records.iter().map(ToString::to_string).collect();
        std::fs::write(&path, text.join("\n")).unwrap();
        for mode in [ParseMode::Metadata, ParseMode::Full] {
            let session = parse_claude_file_mode(&path, None, mode).unwrap().unwrap();
            assert!(!session.is_subagent, "{mode:?}");
            assert_eq!(session.id, "renamed");
            assert_eq!(session.title, "Login [31mfix", "{mode:?}");
        }
        let turn = serde_json::json!({"type":"assistant","sessionId":"renamed","agentName":"worker-a","message":{"content":"done"}});
        std::fs::write(&path, format!("{}\n{turn}\n", text.join("\n"))).unwrap();
        assert!(parse_claude_file(&path, None).unwrap().is_subagent);
    }
}
