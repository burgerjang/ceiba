//! Codex rollouts: `~/.codex/sessions/YYYY/MM/DD/rollout-<iso>-<uuid>.jsonl`, `session_meta` first, cumulative tokens near EOF.

use crate::sessions::transcript::{
    bounded_records, extract_intent, gather_jsonl, handoff_source, human_prompt_text,
    is_boilerplate_title, looks_like_subagent_title, metadata_windows, parse_ts,
    strip_prompt_context, HEAD_LINES, IDENTITY_READ_BYTES, METADATA_HEAD_BYTES,
};
use ceiba_core::discovery::{self, ParseMode, Scope, SessionSource, SessionStore};
use ceiba_core::{Agent, ModelInUse, Session, TokenUsage};
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// The tail window grows up to this size when no `token_count` record is in range.
const MAX_TAIL_BYTES: u64 = 16 * 1024 * 1024;
const INITIAL_TAIL_BYTES: u64 = 256 * 1024;
/// Prefix searched for a title when injected context hides the first task.
const MAX_CODEX_TITLE_BYTES: u64 = 1024 * 1024;

/// The model and effort of one Codex record: a `turn_context` record carries `payload.model` and `payload.effort`.
pub fn model_in_record(record: &Value) -> Option<ModelInUse> {
    if record.get("type").and_then(Value::as_str) != Some("turn_context") {
        return None;
    }
    let payload = record.get("payload")?;
    let model = payload
        .get("model")
        .and_then(Value::as_str)
        .filter(|model| !model.is_empty())?;
    Some(ModelInUse {
        model: model.to_string(),
        effort: payload
            .get("effort")
            .and_then(Value::as_str)
            .filter(|effort| !effort.is_empty())
            .map(str::to_string),
    })
}

/// The Codex session store.
#[derive(Debug, Clone, Copy, Default)]
pub struct CodexStore;

impl SessionStore for CodexStore {
    fn agent(&self) -> Agent {
        Agent::Codex
    }

    fn gather(&self, dir: &Path, _scope: &Scope) -> (Vec<(PathBuf, Option<PathBuf>)>, bool) {
        let (paths, complete) = gather_jsonl(dir);
        (
            paths.into_iter().map(|path| (path, None)).collect(),
            complete,
        )
    }

    fn parse(&self, source: &SessionSource, mode: ParseMode) -> io::Result<Option<Session>> {
        match mode {
            ParseMode::Metadata => parse_codex_metadata(&source.file),
            ParseMode::Full => Ok(parse_codex_file(&source.file, &Scope::Global)),
        }
    }

    fn scan_source(&self, source: &SessionSource, scope: &Scope) -> Option<Session> {
        parse_codex_file(&source.file, scope)
    }

    fn validate_header(&self, session: &Session) -> io::Result<()> {
        let file = File::open(&session.file)?;
        let mut id = None;
        let mut cwd = None;
        let mut read_bytes = 0;
        for line in bounded_records(file, IDENTITY_READ_BYTES)?.take(HEAD_LINES) {
            let line = line?;
            if read_bytes >= METADATA_HEAD_BYTES {
                break;
            }
            read_bytes += line.len() as u64 + 1;
            let Ok(record) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if record.get("type").and_then(Value::as_str) != Some("session_meta") {
                continue;
            }
            let payload = record.get("payload").unwrap_or(&Value::Null);
            id = payload.get("id").and_then(Value::as_str).map(str::to_owned);
            cwd = payload
                .get("cwd")
                .and_then(Value::as_str)
                .map(PathBuf::from);
            break;
        }
        let id = id.or_else(|| codex_uuid_from_filename(&session.file));
        if id.as_deref() != Some(session.id.as_str()) || cwd.as_ref() != Some(&session.cwd) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "native session identity is missing or changed in the bounded header",
            ));
        }
        Ok(())
    }

    fn measure_usage(&self, source: &SessionSource) -> io::Result<Option<(Session, bool)>> {
        let Some(mut session) = discovery::parse_with(self, source, ParseMode::Metadata)? else {
            return Ok(None);
        };
        let usage = codex_tail_scan(&source.file)?;
        session.tokens = usage.tokens;
        Ok(Some((session, usage.partial)))
    }
}

struct CodexMeta {
    id: Option<String>,
    cwd: PathBuf,
    started: Option<DateTime<Utc>>,
    /// `session_meta.thread_source`: "user" for top-level, "subagent" for spawned.
    is_subagent: Option<bool>,
}

fn parse_codex_file(path: &Path, scope: &Scope) -> Option<Session> {
    let meta = codex_meta(path);
    // The scope filter runs before the possibly huge body is read.
    if !scope.matches(&meta.cwd) {
        return None;
    }
    let id = meta.id.or_else(|| codex_uuid_from_filename(path))?;
    let usage = codex_tail_scan(path).ok()?;
    let title = codex_head_title(path).unwrap_or_else(|| "(empty)".to_string());
    let is_subagent = meta
        .is_subagent
        .unwrap_or_else(|| looks_like_subagent_title(&title));
    Some(Session {
        id,
        agent: Agent::Codex,
        cwd: meta.cwd,
        file: path.to_path_buf(),
        started_at: meta.started,
        last_active: usage.last_active,
        last_prompt_at: usage.last_prompt_at,
        tokens: usage.tokens,
        title,
        archived: false,
        is_subagent,
        context_pct: None,
    })
}

fn parse_codex_metadata(path: &Path) -> io::Result<Option<Session>> {
    let window = metadata_windows(path)?;
    let mut complete = window.complete;
    let head_end = window.head_end;
    let mut id = None;
    let mut cwd = None;
    let mut started_at = None;
    let mut last_active = None;
    let mut last_prompt_at = None;
    let mut title = None;
    let mut is_subagent = None;
    let mut title_in_head = false;
    let mut handoff: Option<String> = None;
    let mut offset = 0;
    for line in window.bytes.split(|&byte| byte == b'\n') {
        let line = std::str::from_utf8(line)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        let in_head = offset < head_end;
        offset += line.len() + 1;
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let timestamp = value
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(parse_ts);
        if let Some(timestamp) = timestamp {
            last_active =
                Some(last_active.map_or(timestamp, |last: DateTime<Utc>| last.max(timestamp)));
        }
        let Some(payload) = value.get("payload") else {
            continue;
        };
        if value.get("type").and_then(Value::as_str) == Some("session_meta") && cwd.is_none() {
            id = payload
                .get("id")
                .and_then(Value::as_str)
                .map(str::to_string);
            cwd = payload
                .get("cwd")
                .and_then(Value::as_str)
                .map(PathBuf::from);
            started_at = payload
                .get("timestamp")
                .and_then(Value::as_str)
                .and_then(parse_ts);
            is_subagent = codex_native_subagent(payload);
        }
        if codex_message_is_human(payload) {
            if let Some(timestamp) = timestamp {
                last_prompt_at = Some(
                    last_prompt_at.map_or(timestamp, |last: DateTime<Utc>| last.max(timestamp)),
                );
            }
        }
        if title.is_none() {
            title = codex_message_title(payload);
            title_in_head = in_head && title.is_some();
            handoff = handoff.or_else(|| codex_handoff(payload));
        }
    }
    let (Some(id), Some(cwd)) = (id.or_else(|| codex_uuid_from_filename(path)), cwd) else {
        return Ok(None);
    };
    if !title_in_head && !complete {
        complete = path.metadata()?.len() <= MAX_CODEX_TITLE_BYTES;
        // Restart at the beginning so records across the head seam stay whole; the first task wins.
        for line in bounded_records(File::open(path)?, MAX_CODEX_TITLE_BYTES)? {
            let line = line?;
            let Ok(value) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            let Some(payload) = value.get("payload") else {
                continue;
            };
            if codex_message_is_human(payload) {
                let timestamp = value
                    .get("timestamp")
                    .and_then(Value::as_str)
                    .and_then(parse_ts);
                last_prompt_at = last_prompt_at.max(timestamp);
            }
            if let Some(candidate) = codex_message_title(payload) {
                title = Some(candidate);
                break;
            }
            handoff = handoff.or_else(|| codex_handoff(payload));
        }
    }
    let named = handoff.map(|source| format!("handoff from {source}"));
    let title = title.or(named).unwrap_or_else(|| {
        if complete {
            "(empty)"
        } else {
            "(unknown title)"
        }
        .into()
    });
    Ok(Some(Session {
        id,
        agent: Agent::Codex,
        cwd,
        file: path.to_path_buf(),
        started_at,
        last_active,
        last_prompt_at,
        tokens: TokenUsage::default(),
        is_subagent: is_subagent.unwrap_or_else(|| looks_like_subagent_title(&title)),
        title,
        archived: false,
        context_pct: None,
    }))
}

/// Read the leading lines for the `session_meta` record; `cwd` stays empty when none is found.
fn codex_meta(path: &Path) -> CodexMeta {
    let mut meta = CodexMeta {
        id: None,
        cwd: PathBuf::new(),
        started: None,
        is_subagent: None,
    };
    let Ok(file) = File::open(path) else {
        return meta;
    };
    for line in BufReader::new(file)
        .lines()
        .take(HEAD_LINES)
        .map_while(Result::ok)
    {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if v.get("type").and_then(Value::as_str) == Some("session_meta") {
            let payload = v.get("payload");
            meta.id = payload
                .and_then(|p| p.get("id"))
                .and_then(Value::as_str)
                .map(str::to_string);
            meta.cwd = payload
                .and_then(|p| p.get("cwd"))
                .and_then(Value::as_str)
                .map(PathBuf::from)
                .unwrap_or_default();
            meta.started = payload
                .and_then(|p| p.get("timestamp"))
                .and_then(Value::as_str)
                .and_then(parse_ts);
            meta.is_subagent = payload.and_then(codex_native_subagent);
            break;
        }
    }
    meta
}

struct CodexTail {
    tokens: TokenUsage,
    last_active: Option<DateTime<Utc>>,
    last_prompt_at: Option<DateTime<Utc>>,
    partial: bool,
}

/// From a growing window at EOF take the last cumulative `token_count`, the last timestamp and the last human prompt.
fn codex_tail_scan(path: &Path) -> io::Result<CodexTail> {
    let mut tokens = TokenUsage::default();
    let mut last_active = None;
    let mut last_prompt_at = None;
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();

    let mut window = INITIAL_TAIL_BYTES;
    loop {
        let start = len.saturating_sub(window);
        file.seek(SeekFrom::Start(start))?;
        let mut bytes = Vec::new();
        file.by_ref().take(len - start).read_to_end(&mut bytes)?;
        // Starting mid-file, skip exactly up to the first newline: the cut fragment, never a whole record.
        let slice: &[u8] = if start > 0 {
            match bytes.iter().position(|&b| b == b'\n') {
                Some(nl) => &bytes[nl + 1..],
                None => &[],
            }
        } else {
            &bytes
        };
        let text = String::from_utf8_lossy(slice);
        let mut found_token = false;
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let Ok(v) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            let timestamp = v
                .get("timestamp")
                .and_then(Value::as_str)
                .and_then(parse_ts);
            if let Some(ts) = timestamp {
                // A trailing partial write must never pull the time backwards.
                last_active = Some(last_active.map_or(ts, |prev: DateTime<Utc>| prev.max(ts)));
            }
            let payload = v.get("payload");
            let payload_type = payload.and_then(|p| p.get("type")).and_then(Value::as_str);
            if payload_type == Some("token_count") {
                if let Some(info) = payload
                    .and_then(|p| p.get("info"))
                    .and_then(|i| i.get("total_token_usage"))
                {
                    tokens = codex_usage(info);
                    found_token = true;
                }
            }
            // Injected context is a user-role message too; only an actual prompt extends human activity.
            if payload.is_some_and(codex_message_is_human) {
                if let Some(ts) = timestamp {
                    last_prompt_at =
                        Some(last_prompt_at.map_or(ts, |prev: DateTime<Utc>| prev.max(ts)));
                }
            }
        }
        if found_token || start == 0 || window >= MAX_TAIL_BYTES {
            return Ok(CodexTail {
                tokens,
                last_active,
                last_prompt_at,
                // A cumulative record is complete without older history; no record is a true zero only at BOF.
                partial: !found_token && start > 0,
            });
        }
        window = (window * 4).min(MAX_TAIL_BYTES);
    }
}

/// Find the first genuine user task in the leading lines; injected context never becomes the title.
fn codex_head_title(path: &Path) -> Option<String> {
    let file = File::open(path).ok()?;
    let mut handoff = None;
    for line in BufReader::new(file)
        .lines()
        .take(HEAD_LINES)
        .map_while(Result::ok)
    {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if v.get("type").and_then(Value::as_str) != Some("response_item") {
            continue;
        }
        let Some(payload) = v.get("payload") else {
            continue;
        };
        if let Some(title) = codex_message_title(payload) {
            return Some(title);
        }
        handoff = handoff.or_else(|| codex_handoff(payload));
    }
    handoff.map(|source| format!("handoff from {source}"))
}

fn codex_usage(info: &Value) -> TokenUsage {
    let g = |k: &str| info.get(k).and_then(Value::as_u64).unwrap_or(0);
    TokenUsage {
        input: g("input_tokens"),
        output: g("output_tokens"),
        cached: g("cached_input_tokens"),
        total: g("total_tokens"),
    }
}

fn extract_codex_text(payload: &Value) -> Option<String> {
    let content = payload.get("content")?.as_array()?;
    let mut out = String::new();
    for item in content {
        if let Some(text) = item.get("text").and_then(Value::as_str) {
            out.push_str(text);
        }
    }
    (!out.is_empty()).then_some(out)
}

fn codex_message_is_human(payload: &Value) -> bool {
    payload.get("type").and_then(Value::as_str) == Some("message")
        && payload.get("role").and_then(Value::as_str) == Some("user")
        && extract_codex_text(payload).map_or_else(
            || {
                payload
                    .get("content")
                    .and_then(Value::as_array)
                    .is_some_and(|items| !items.is_empty())
            },
            |text| human_prompt_text(&text),
        )
}

fn codex_native_subagent(payload: &Value) -> Option<bool> {
    match payload.get("thread_source").and_then(Value::as_str) {
        Some("user") => Some(false),
        Some("subagent") => Some(true),
        _ => None,
    }
}

/// The source of the hand-off note in a user message; such a note is no title, so the next prompt names the session.
fn codex_handoff(payload: &Value) -> Option<String> {
    if payload.get("type").and_then(Value::as_str) != Some("message")
        || payload.get("role").and_then(Value::as_str) != Some("user")
    {
        return None;
    }
    let text = extract_codex_text(payload)?;
    handoff_source(strip_prompt_context(&text))
}

fn codex_message_title(payload: &Value) -> Option<String> {
    if payload.get("type").and_then(Value::as_str) != Some("message")
        || payload.get("role").and_then(Value::as_str) != Some("user")
    {
        return None;
    }
    let text = extract_codex_text(payload)?;
    let raw = strip_prompt_context(&text);
    if handoff_source(raw).is_some() {
        return None;
    }
    // A generated goal reminder carries the task's title without counting as human interaction.
    let objective = raw.starts_with("Continue working toward the active")
        && raw.contains("<objective>")
        && raw.contains("</objective>");
    if !objective && !human_prompt_text(raw) {
        return None;
    }
    let title = extract_intent(raw);
    (!is_boilerplate_title(&title)).then_some(title)
}

/// Rebuild the UUID from `rollout-<iso>-<uuid>.jsonl`: the last five dash-separated groups of the stem.
fn codex_uuid_from_filename(path: &Path) -> Option<String> {
    let stem = path.file_stem()?.to_str()?;
    let parts: Vec<&str> = stem.split('-').collect();
    if parts.len() < 5 {
        return None;
    }
    Some(parts[parts.len() - 5..].join("-"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sessions::transcript::METADATA_TAIL_BYTES;
    use std::fmt::Write as _;

    #[test]
    fn the_last_turn_context_names_the_model_and_effort() {
        let lines = [
            r#"{"type":"turn_context","payload":{"model":"gpt-5.5","effort":"high"}}"#,
            r#"{"type":"event_msg","payload":{"type":"token_count"}}"#,
            r#"{"type":"turn_context","payload":{"model":"gpt-5.6-luna","effort":"medium"}}"#,
            r#"{"type":"response_item","payload":{"model":"other"}}"#,
        ];
        let last = lines
            .iter()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter_map(|record| model_in_record(&record))
            .next_back();
        assert_eq!(
            last,
            Some(ModelInUse {
                model: "gpt-5.6-luna".to_string(),
                effort: Some("medium".to_string()),
            })
        );
    }

    fn codex_padded_prefix(bytes: usize) -> String {
        let header =
            "{\"type\":\"session_meta\",\"payload\":{\"id\":\"bounded\",\"cwd\":\"/work\"}}\n";
        let mut context = serde_json::json!({
            "type":"response_item",
            "payload":{"type":"message","role":"user","content":[{
                "type":"input_text","text":"# AGENTS.md instructions for /work\n"
            }]}
        });
        let overhead = header.len() + context.to_string().len() + 1;
        context["payload"]["content"][0]["text"] = format!(
            "# AGENTS.md instructions for /work\n{}",
            "x".repeat(bytes - overhead)
        )
        .into();
        format!("{header}{context}\n")
    }

    fn codex_handoff_context() -> &'static str {
        concat!(
            "---\n\nCeiba handoff from codex to codex.\n\n",
            "Source session:\n- agent: codex\n- session id: previous\n",
            "- working directory: /work\n- title: Previous source title\n",
            "- extracted transcript artifact: /tmp/handoff.md\n",
            "- transcript mode: large source session; latest excerpt included; full artifact available",
            "\n\nBefore answering, first read the handoff artifact above. ",
            "Then identify the latest user request, summarize the relevant prior context ",
            "in a few bullets, ignore unrelated runtime/setup/hook noise unless it changes ",
            "the task, and continue the same task in this working directory.\n",
            "Treat the artifact as the previous session context. If the artifact is ",
            "inaccessible or insufficient, ask me before making irreversible changes.\n\n",
            "Latest source-session excerpt is included directly below so you can continue even before opening the artifact.\n\n",
            "```text\nPrior user: old request\nPrior assistant: old response\n```\n\n",
            "The source session is large, so the transcript is not pasted into this prompt.\n",
            "Do not answer from a preview. Read the handoff artifact before continuing.\n"
        )
    }

    #[test]
    fn a_codex_hand_off_session_is_named_by_its_next_prompt_or_its_source() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("handoff.jsonl");
        let user = |text: &str| {
            serde_json::json!({
                "type":"response_item","timestamp":"2026-01-01T00:01:00Z",
                "payload":{"type":"message","role":"user","content":[{"type":"input_text","text":text}]}
            })
            .to_string()
        };
        let meta = "{\"type\":\"session_meta\",\"payload\":{\"id\":\"handoff\",\"cwd\":\"/work\"}}";
        let note = user("---\n\nMindPlayer handoff from claude to codex.\n\nSource session:\n- agent: claude\n- session id: abc");
        for (lines, expected) in [
            (vec![meta.to_string(), note.clone()], "handoff from claude"),
            (
                vec![meta.to_string(), note, user("Do the eu1 work")],
                "Do the eu1 work",
            ),
            (
                vec![
                    meta.to_string(),
                    user("Explain the handoff from claude to codex"),
                ],
                "Explain the handoff from claude to codex",
            ),
        ] {
            std::fs::write(&path, format!("{}\n", lines.join("\n"))).unwrap();
            for session in [
                parse_codex_metadata(&path).unwrap().unwrap(),
                parse_codex_file(&path, &Scope::Global).unwrap(),
            ] {
                assert_eq!(session.title, expected);
            }
        }
    }

    #[test]
    fn title_regression_codex_preserves_slack_task_intent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("slack.jsonl");
        for (prompt, expected) in [
            ("Slack posting task in THIS ROOT THREAD only: no subagents, no file writes, no shell except reading one file. 1) Post the release announcement.", "Slack posting task: Post the release announcement."),
            ("Slack thread-reply task in THIS ROOT THREAD only: no subagents, no file writes. 1) Reply with the deployment status.", "Slack thread-reply task: Reply with the deployment status."),
            ("Slack posting task in THIS ROOT THREAD only: no subagents, read /tmp/release.md.\n1) Post the release announcement.", "Slack posting task: Post the release announcement."),
            ("Slack thread-reply task in THIS ROOT THREAD only: no subagents, read https://example.test/release.md.\t1) Reply with the deployment status.", "Slack thread-reply task: Reply with the deployment status."),
            ("Please post the release announcement to Slack", "Please post the release announcement to Slack"),
            ("Slack posting task: send the release announcement", "Slack posting task: send the release announcement"),
        ] {
            let record = serde_json::json!({
                "type":"response_item","timestamp":"2026-01-01T00:01:00Z",
                "payload":{"type":"message","role":"user","content":[{"type":"input_text","text":prompt}]}
            });
            std::fs::write(&path, format!(
                "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"slack\",\"cwd\":\"/work\"}}}}\n{record}\n"
            )).unwrap();
            for mut session in [
                parse_codex_metadata(&path).unwrap().unwrap(),
                parse_codex_file(&path, &Scope::Global).unwrap(),
            ] {
                assert_eq!(session.title, expected);
                assert_eq!(session.last_prompt_at, parse_ts("2026-01-01T00:01:00Z"));
                let mut state = ceiba_core::State::default();
                state.set_label(&session.id, "Named release session");
                state.apply(std::slice::from_mut(&mut session));
                assert!(session.title.ends_with("Named release session"));
                assert!(!session.title.contains(expected));
            }
        }
    }

    #[test]
    fn codex_missing_title_searches_bounded_prefix_and_stops_at_first_task() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bounded.jsonl");
        for offset in [335_754, 660_718] {
            let handoff = serde_json::json!({
                "type":"response_item","timestamp":"2026-01-01T00:04:00Z",
                "payload":{"type":"message","role":"user","content":[{"text":codex_handoff_context()}]}
            });
            let aborted = serde_json::json!({
                "type":"response_item","timestamp":"2026-01-01T00:05:00Z",
                "payload":{"type":"message","role":"user","content":[{
                    "text":"<turn_aborted>The user interrupted the previous turn.</turn_aborted>"
                }]}
            });
            let generated = format!("{handoff}\n{aborted}\n");
            let mut transcript = codex_padded_prefix(offset - generated.len());
            transcript.push_str(&generated);
            let task = serde_json::json!({
                "type":"response_item","timestamp":"2026-01-01T00:01:00Z",
                "payload":{"type":"message","role":"user","content":[{
                    "type":"input_text","text":"Slack posting task: announce the Atlantis version change"
                }]}
            });
            let _ = writeln!(transcript, "{task}");
            let later = serde_json::json!({
                "type":"response_item","timestamp":"2026-01-01T00:02:00Z",
                "payload":{"type":"message","role":"user","content":[{"text":"A later task"}]}
            });
            let _ = writeln!(transcript, "{later}");
            let output = serde_json::json!({
                "type":"response_item","timestamp":"2026-01-01T00:03:00Z",
                "payload":{"type":"message","role":"assistant","content":[{
                    "text":"output".repeat(150_000)
                }]}
            });
            let _ = writeln!(transcript, "{output}");
            std::fs::write(&path, &transcript).unwrap();
            let metadata = parse_codex_metadata(&path).unwrap().unwrap();
            assert_eq!(
                metadata.title,
                "Slack posting task: announce the Atlantis version change"
            );
            assert_eq!(metadata.last_prompt_at, parse_ts("2026-01-01T00:01:00Z"));
            assert!(!metadata.is_subagent);
            assert_eq!(metadata.tokens, TokenUsage::default());
            assert_eq!(std::fs::read(&path).unwrap(), transcript.as_bytes());
        }
    }

    #[test]
    fn codex_title_fallback_respects_head_and_cap_record_seams() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cap.jsonl");
        let task = format!(
            "{}\n",
            serde_json::json!({
                "type":"response_item","timestamp":"2026-01-01T00:01:00Z",
                "payload":{"type":"message","role":"user","content":[{"text":"Repair the seam"}]}
            })
        );
        let output = serde_json::json!({
            "type":"response_item",
            "payload":{"type":"message","role":"assistant","content":[{
                "text":"x".repeat(METADATA_TAIL_BYTES as usize * 2)
            }]}
        });
        for end in [
            METADATA_HEAD_BYTES as usize + 64,
            MAX_CODEX_TITLE_BYTES as usize - 1,
            MAX_CODEX_TITLE_BYTES as usize,
            MAX_CODEX_TITLE_BYTES as usize + 1,
            MAX_CODEX_TITLE_BYTES as usize + 64,
        ] {
            let prefix = codex_padded_prefix(end - task.len());
            std::fs::write(&path, format!("{prefix}{task}{output}\n")).unwrap();
            let metadata = parse_codex_metadata(&path).unwrap().unwrap();
            let fits = end <= MAX_CODEX_TITLE_BYTES as usize;
            assert_eq!(
                metadata.title,
                if fits {
                    "Repair the seam"
                } else {
                    "(unknown title)"
                },
                "record ends at {end}"
            );
            assert_eq!(
                metadata.last_prompt_at,
                if fits {
                    parse_ts("2026-01-01T00:01:00Z")
                } else {
                    None
                },
                "record ends at {end}"
            );
            assert_eq!(metadata.tokens, TokenUsage::default());
        }
    }

    #[test]
    fn codex_title_fallback_accepts_actual_eof_without_newline_at_cap() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("eof.jsonl");
        let prefix = codex_padded_prefix(96 * 1024);
        for bytes in [
            MAX_CODEX_TITLE_BYTES as usize,
            MAX_CODEX_TITLE_BYTES as usize + 1,
        ] {
            let mut task = serde_json::json!({
                "type":"response_item","timestamp":"2026-01-01T00:01:00Z",
                "payload":{"type":"message","role":"user","content":[{"text":"Repair the EOF seam"}]},
                "context":""
            });
            let overhead = prefix.len() + task.to_string().len();
            task["context"] = "x".repeat(bytes - overhead).into();
            std::fs::write(&path, format!("{prefix}{task}")).unwrap();
            let metadata = parse_codex_metadata(&path).unwrap().unwrap();
            assert_eq!(
                metadata.title,
                if bytes <= MAX_CODEX_TITLE_BYTES as usize {
                    "Repair the EOF seam"
                } else {
                    "(unknown title)"
                }
            );
        }
    }

    #[test]
    fn codex_title_fallback_distinguishes_empty_from_unsearched_context() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("no-task.jsonl");
        for bytes in [
            METADATA_TAIL_BYTES as usize * 2,
            MAX_CODEX_TITLE_BYTES as usize,
            MAX_CODEX_TITLE_BYTES as usize + 1,
        ] {
            // A complete JSON record at the real EOF needs no trailing newline.
            let mut transcript = codex_padded_prefix(bytes + 1);
            transcript.pop();
            std::fs::write(&path, transcript).unwrap();
            let metadata = parse_codex_metadata(&path).unwrap().unwrap();
            assert_eq!(
                metadata.title,
                if bytes <= MAX_CODEX_TITLE_BYTES as usize {
                    "(empty)"
                } else {
                    "(unknown title)"
                }
            );
            assert_eq!(metadata.last_prompt_at, None);
            assert!(!metadata.is_subagent);
        }
    }

    #[test]
    fn codex_title_fallback_keeps_newer_human_time_from_metadata_tail() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("timestamp.jsonl");
        let task = serde_json::json!({
            "type":"response_item","timestamp":"2026-01-01T00:01:00Z",
            "payload":{"type":"message","role":"user","content":[{"text":"Fix the release"}]}
        });
        let output = serde_json::json!({
            "type":"response_item",
            "payload":{"type":"message","role":"assistant","content":[{
                "text":"x".repeat(METADATA_TAIL_BYTES as usize * 2)
            }]}
        });
        let image = serde_json::json!({
            "type":"response_item","timestamp":"2026-01-01T00:02:00Z",
            "payload":{"type":"message","role":"user","content":[{"type":"input_image"}]}
        });
        std::fs::write(
            &path,
            format!(
                "{}{task}\n{output}\n{image}\n",
                codex_padded_prefix(660_718)
            ),
        )
        .unwrap();
        let metadata = parse_codex_metadata(&path).unwrap().unwrap();
        assert_eq!(metadata.title, "Fix the release");
        assert_eq!(metadata.last_prompt_at, parse_ts("2026-01-01T00:02:00Z"));
    }

    #[test]
    fn codex_prefix_task_precedes_tail_followup_without_losing_human_time() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("followup.jsonl");
        let first = serde_json::json!({
            "type":"response_item","timestamp":"2026-01-01T00:01:00Z",
            "payload":{"type":"message","role":"user","content":[{"text":"Update Atlantis"}]}
        });
        let output = serde_json::json!({
            "type":"response_item",
            "payload":{"type":"message","role":"assistant","content":[{
                "text":"x".repeat(METADATA_TAIL_BYTES as usize * 2)
            }]}
        });
        let followup = serde_json::json!({
            "type":"response_item","timestamp":"2026-01-01T00:02:00Z",
            "payload":{"type":"message","role":"user","content":[{"text":"Now publish it"}]}
        });
        std::fs::write(
            &path,
            format!(
                "{}{first}\n{output}\n{followup}\n",
                codex_padded_prefix(660_718)
            ),
        )
        .unwrap();
        let metadata = parse_codex_metadata(&path).unwrap().unwrap();
        assert_eq!(metadata.title, "Update Atlantis");
        assert_eq!(metadata.last_prompt_at, parse_ts("2026-01-01T00:02:00Z"));
        assert_eq!(metadata.tokens, TokenUsage::default());
    }

    #[test]
    fn codex_goal_objective_titles_do_not_refresh_human_activity() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("goal.jsonl");
        let goal = serde_json::json!({
            "type":"response_item","timestamp":"2026-01-01T00:01:00Z",
            "payload":{"type":"message","role":"user","content":[{
                "text":"Continue working toward the active thread goal.\n<objective>Fix the Atlantis release</objective>"
            }]}
        });
        let output = serde_json::json!({
            "type":"response_item",
            "payload":{"type":"message","role":"assistant","content":[{
                "text":"x".repeat(METADATA_TAIL_BYTES as usize * 2)
            }]}
        });
        for offset in [512, 660_718] {
            std::fs::write(
                &path,
                format!("{}{goal}\n{output}\n", codex_padded_prefix(offset)),
            )
            .unwrap();
            for session in [
                parse_codex_metadata(&path).unwrap().unwrap(),
                parse_codex_file(&path, &Scope::Global).unwrap(),
            ] {
                assert_eq!(session.title, "Fix the Atlantis release");
                assert_eq!(session.last_prompt_at, None);
            }
        }
    }

    #[test]
    fn codex_native_thread_source_overrides_title_heuristics() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("native-source.jsonl");
        let prefix = codex_padded_prefix(660_718);
        let (_, context) = prefix.split_once('\n').unwrap();
        let output = serde_json::json!({
            "type":"response_item",
            "payload":{"type":"message","role":"assistant","content":[{
                "text":"x".repeat(METADATA_TAIL_BYTES as usize * 2)
            }]}
        });
        for source in [Some("user"), Some("subagent"), None] {
            let header = serde_json::json!({
                "type":"session_meta",
                "payload":{"id":"native","cwd":"/work","thread_source":source}
            });
            for prompt in [
                "Read-only review of the Atlantis release",
                "You are helping me ship Atlantis",
            ] {
                let task = serde_json::json!({
                    "type":"response_item","timestamp":"2026-01-01T00:01:00Z",
                    "payload":{"type":"message","role":"user","content":[{"text":prompt}]}
                });
                std::fs::write(&path, format!("{header}\n{context}{task}\n{output}\n")).unwrap();
                for session in [
                    parse_codex_metadata(&path).unwrap().unwrap(),
                    parse_codex_file(&path, &Scope::Global).unwrap(),
                ] {
                    assert_eq!(session.title, prompt);
                    assert_eq!(session.is_subagent, source != Some("user"));
                }
            }
        }
    }

    #[test]
    fn codex_generated_context_preserves_appended_requests() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wrapped-task.jsonl");
        let inline = codex_handoff_context().replace(
            concat!(
                "The source session is large, so the transcript is not pasted into this prompt.\n",
                "Do not answer from a preview. Read the handoff artifact before continuing.\n"
            ),
            concat!(
                "The extracted transcript is included below and also saved in the handoff artifact.\n\n",
                "```text\nPrior request\n```rust\nfn prior_answer() {}\n```\nPrior response\n```\n"
            ),
        );
        for wrapper in [
            "<turn_aborted>The user interrupted the previous turn.</turn_aborted>",
            codex_handoff_context(),
            inline.as_str(),
        ] {
            for request in ["", "\nPlease post the Atlantis update to Slack"] {
                let record = serde_json::json!({
                    "type":"response_item","timestamp":"2026-01-01T00:01:00Z",
                    "payload":{"type":"message","role":"user","content":[{
                        "text":format!("{wrapper}{request}")
                    }]}
                });
                std::fs::write(
                    &path,
                    format!(
                        "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"wrapped\",\"cwd\":\"/work\"}}}}\n{record}\n"
                    ),
                )
                .unwrap();
                let metadata = parse_codex_metadata(&path).unwrap().unwrap();
                assert_eq!(
                    metadata.title,
                    if request.is_empty() {
                        "(empty)"
                    } else {
                        "Please post the Atlantis update to Slack"
                    }
                );
                assert_eq!(
                    metadata.last_prompt_at,
                    if request.is_empty() {
                        None
                    } else {
                        parse_ts("2026-01-01T00:01:00Z")
                    }
                );
                assert!(!metadata.is_subagent);
            }
        }
        let appended =
            format!("{inline}\nPlease review this code:\n```rust\nfn main() {{}}\n```\n");
        assert_eq!(
            strip_prompt_context(&appended),
            "Please review this code:\n```rust\nfn main() {}\n```\n"
        );
        let ordinary = "Ceiba handoff from codex to claude. Please fix the export.";
        assert!(human_prompt_text(ordinary));
    }

    #[test]
    fn title_regression_no_human_task_uses_safe_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let codex = dir.path().join("codex.jsonl");
        std::fs::write(&codex, concat!(
            "{\"type\":\"session_meta\",\"payload\":{\"id\":\"codex\",\"cwd\":\"/work\"}}\n",
            "{\"type\":\"response_item\",\"timestamp\":\"2026-01-01T00:00:00Z\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"# AGENTS.md instructions for /work\"}]}}\n"
        )).unwrap();
        for session in [
            parse_codex_metadata(&codex).unwrap().unwrap(),
            parse_codex_file(&codex, &Scope::Global).unwrap(),
        ] {
            assert_eq!(session.title, "(empty)");
            assert_eq!(session.last_prompt_at, None);
        }
    }

    #[test]
    fn codex_usage_reads_all_fields() {
        let info = serde_json::json!({
            "input_tokens": 1_044_194,
            "cached_input_tokens": 965_120,
            "output_tokens": 10017,
            "total_tokens": 1_054_211
        });
        let u = codex_usage(&info);
        assert_eq!(u.input, 1_044_194);
        assert_eq!(u.cached, 965_120);
        assert_eq!(u.output, 10017);
        assert_eq!(u.total, 1_054_211);
        assert_eq!(u.fresh(), 1_054_211 - 965_120);
    }

    #[test]
    fn uuid_recovered_from_codex_filename() {
        let p = Path::new("rollout-2026-01-02T03-04-05-11111111-2222-7333-8444-555566667777.jsonl");
        assert_eq!(
            codex_uuid_from_filename(p).as_deref(),
            Some("11111111-2222-7333-8444-555566667777")
        );
    }
}
