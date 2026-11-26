//! Cross-agent handoff: the command, the prompt and the artifact that carry one session's context into another.

use ceiba_agents::launch::{self, Permission, WrongCli};
use ceiba_agents::Attach;
use ceiba_core::accounts::Account;
use ceiba_core::launch::Command;
use ceiba_core::private::{create_dir_private, create_new_private, data_root};
use ceiba_core::{Agent, Session};
use serde_json::Value;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const INLINE_CHAR_BUDGET: usize = 60_000;
const LATEST_EXCERPT_CHAR_BUDGET: usize = 12_000;
const MAX_SOURCE_BYTES: u64 = 16 * 1024 * 1024;

type ParseTurn = fn(&Value) -> Option<(String, String)>;

/// The folder that holds handoff and sync artifacts: `<data root>/handoffs`.
pub fn handoff_dir() -> PathBuf {
    data_root().join("handoffs")
}

/// The command that starts the target session of a handoff in the source's folder on `account`.
pub fn command_for(
    source: &Session,
    account: &Account,
    permission: &Permission,
    attach: Option<&Attach>,
) -> Result<Command, WrongCli> {
    launch::new_session(source.cwd.clone(), account, permission, attach)
}

/// The list title of a handoff target before its CLI writes a transcript.
pub fn title_for(source: &Session, target: Agent) -> String {
    format!(
        "handoff {} -> {} {}",
        source.agent.as_str(),
        target.as_str(),
        short(&source.id)
    )
}

/// The bytes to type into the target pane, ending with a carriage return, and the artifact they point to.
pub struct PreparedHandoff {
    pub input: Vec<u8>,
    pub artifact: PathBuf,
    pub transcript_chars: usize,
    pub inline_truncated: bool,
}

/// The first input of a new `target` session that continues `source`.
pub fn prepare_initial_input(source: &Session, target: Agent) -> Result<PreparedHandoff, String> {
    prepare_initial_input_in(&handoff_dir(), source, target)
}

pub(crate) fn prepare_initial_input_in(
    dir: &Path,
    source: &Session,
    target: Agent,
) -> Result<PreparedHandoff, String> {
    let transcript = extract_transcript(source)?;
    let artifact = write_artifact(dir, source, target, &transcript)?;
    let transcript_chars = transcript.chars().count();
    let inline_truncated = transcript_chars > INLINE_CHAR_BUDGET;
    let inline = (!inline_truncated).then_some(transcript.as_str());
    let latest_excerpt =
        inline_truncated.then(|| tail_chars(&transcript, LATEST_EXCERPT_CHAR_BUDGET));
    let mut prompt = prompt_for(
        source,
        target,
        &artifact,
        inline,
        latest_excerpt.as_deref(),
        inline_truncated,
    );
    prompt.push('\r');
    Ok(PreparedHandoff {
        input: prompt.into_bytes(),
        artifact,
        transcript_chars,
        inline_truncated,
    })
}

/// One input that gives `target` the whole transcript of every other lane of its handoff thread.
pub fn prepare_thread_sync_input(
    target: &Session,
    peers: &[Session],
) -> Result<PreparedHandoff, String> {
    prepare_thread_sync_input_in(&handoff_dir(), target, peers)
}

pub(crate) fn prepare_thread_sync_input_in(
    dir: &Path,
    target: &Session,
    peers: &[Session],
) -> Result<PreparedHandoff, String> {
    let context = prepare_thread_context(dir, target, peers)?;
    let mut prompt = thread_sync_prompt_for(
        target,
        peers,
        &context.artifact,
        context.inline.as_deref(),
        context.inline_truncated,
    );
    prompt.push('\r');
    Ok(PreparedHandoff {
        input: prompt.into_bytes(),
        artifact: context.artifact,
        transcript_chars: context.transcript_chars,
        inline_truncated: context.inline_truncated,
    })
}

struct ThreadContext {
    artifact: PathBuf,
    transcript_chars: usize,
    inline_truncated: bool,
    inline: Option<String>,
}

fn prepare_thread_context(
    dir: &Path,
    target: &Session,
    peers: &[Session],
) -> Result<ThreadContext, String> {
    let mut sections = Vec::new();
    for peer in peers {
        if peer.id == target.id {
            continue;
        }
        let Ok(transcript) = extract_transcript(peer) else {
            continue;
        };
        sections.push(format!(
            "\
## {} lane

- session id: {}
- title: {}
- transcript file: {}

{}
",
            peer.agent.as_str(),
            peer.id,
            peer.title,
            peer.file.display(),
            transcript
        ));
    }
    if sections.is_empty() {
        return Err("no readable peer lane transcripts found".to_string());
    }
    let transcript = sections.join("\n\n---\n\n");
    let artifact = write_thread_sync_artifact(dir, target, peers, &transcript)?;
    let transcript_chars = transcript.chars().count();
    let inline_truncated = transcript_chars > INLINE_CHAR_BUDGET;
    let inline = (!inline_truncated).then_some(transcript);
    Ok(ThreadContext {
        artifact,
        transcript_chars,
        inline_truncated,
        inline,
    })
}

fn prompt_for(
    source: &Session,
    target: Agent,
    artifact: &Path,
    transcript_inline: Option<&str>,
    latest_excerpt: Option<&str>,
    inline_truncated: bool,
) -> String {
    let transcript_block = if let Some(transcript_inline) = transcript_inline {
        format!(
            "\
The extracted transcript is included below and also saved in the handoff artifact.

```text
{transcript_inline}
```
"
        )
    } else {
        "\
The source session is large, so the transcript is not pasted into this prompt.
Do not answer from a preview. Read the handoff artifact before continuing.
"
        .to_string()
    };
    let latest_block = latest_excerpt
        .map(|excerpt| {
            format!(
                "\
Latest source-session excerpt is included directly below so you can continue even before opening the artifact.

```text
{excerpt}
```
"
            )
        })
        .unwrap_or_default();
    let size_note = if inline_truncated {
        "large source session; latest excerpt included; full artifact available"
    } else {
        "full inline transcript included"
    };
    format!(
        "\
Ceiba handoff from {source_agent} to {target_agent}.

Source session:
- agent: {source_agent}
- session id: {source_id}
- working directory: {cwd}
- title: {title}
- extracted transcript artifact: {artifact}
- transcript mode: {size_note}

Before answering, first read the handoff artifact above. Then identify the latest user request, summarize the relevant prior context in a few bullets, ignore unrelated runtime/setup/hook noise unless it changes the task, and continue the same task in this working directory.
Treat the artifact as the previous session context. If the artifact is inaccessible or insufficient, ask me before making irreversible changes.

{latest_block}
{transcript_block}
",
        source_agent = source.agent.as_str(),
        target_agent = target.as_str(),
        source_id = source.id,
        cwd = source.cwd.display(),
        title = source.title,
        artifact = artifact.display(),
    )
}

fn tail_chars(text: &str, max_chars: usize) -> String {
    let total = text.chars().count();
    if total <= max_chars {
        return text.to_string();
    }
    let skip = total.saturating_sub(max_chars);
    format!(
        "[Earlier transcript omitted from inline prompt; see artifact for full context.]\n\n{}",
        text.chars().skip(skip).collect::<String>()
    )
}

/// One input that gives `target` only what its category peers wrote since the last sync.
pub fn prepare_category_sync_input(
    target: &Session,
    category: &str,
    deltas: &[PeerDelta],
) -> Result<PreparedHandoff, String> {
    prepare_category_sync_input_in(&handoff_dir(), target, category, deltas)
}

pub(crate) fn prepare_category_sync_input_in(
    dir: &Path,
    target: &Session,
    category: &str,
    deltas: &[PeerDelta],
) -> Result<PreparedHandoff, String> {
    if deltas.is_empty() {
        return Err("no peer lane has anything new".to_string());
    }
    let sections = deltas
        .iter()
        .map(|d| {
            let scope = if d.reset {
                "full re-read (peer transcript was rewritten)"
            } else {
                "since last sync"
            };
            format!(
                "## {} lane ({scope})\n\n- session id: {}\n- title: {}\n\n{}\n",
                d.session.agent.as_str(),
                d.session.id,
                d.session.title,
                d.text
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n---\n\n");

    let peers: Vec<Session> = deltas.iter().map(|d| d.session.clone()).collect();
    let artifact = write_thread_sync_artifact(dir, target, &peers, &sections)?;
    let transcript_chars = sections.chars().count();
    let inline_truncated = transcript_chars > INLINE_CHAR_BUDGET;

    let peer_list = deltas
        .iter()
        .map(|d| {
            format!(
                "- {}: {} ({})",
                d.session.agent.as_str(),
                d.session.id,
                d.session.title
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let size_note = deltas
        .iter()
        .map(|d| {
            format!(
                "{} +{}",
                d.session.agent.as_str(),
                human_bytes(d.added_bytes)
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    let transcript_block = if inline_truncated {
        "\
The new peer lane context is large, so it is not pasted into this prompt.
Do not answer from a preview. Read the sync artifact before continuing.
"
        .to_string()
    } else {
        format!(
            "\
The new peer lane context is included below and also saved in the sync artifact.

```text
{sections}
```
"
        )
    };

    let mut prompt = format!(
        "\
Ceiba category sync for this {target_agent} session.

This session is one lane in the \"{category}\" category. Other lanes have context that may not exist in this native {target_agent} session yet.

Current lane:
- agent: {target_agent}
- session id: {target_id}
- working directory: {cwd}
- title: {title}

Peer lanes:
{peer_list}

This is an incremental update: only what the peer lanes did since the last sync is included. Treat it as continuing prior conversation state, not a fresh briefing — do not re-summarize or redo what you already know.

Full peer context artifact: {artifact}
Transcript mode: delta ({size_note})

{transcript_block}
",
        target_agent = target.agent.as_str(),
        target_id = target.id,
        cwd = target.cwd.display(),
        title = target.title,
        artifact = artifact.display(),
    );
    prompt.push('\r');
    Ok(PreparedHandoff {
        input: prompt.into_bytes(),
        artifact,
        transcript_chars,
        inline_truncated,
    })
}

fn human_bytes(n: u64) -> String {
    if n >= 1024 * 1024 {
        format!("{:.1}MB", n as f64 / (1024.0 * 1024.0))
    } else if n >= 1024 {
        format!("{:.1}KB", n as f64 / 1024.0)
    } else {
        format!("{n}B")
    }
}

fn thread_sync_prompt_for(
    target: &Session,
    peers: &[Session],
    artifact: &Path,
    transcript_inline: Option<&str>,
    inline_truncated: bool,
) -> String {
    let peer_list = peers
        .iter()
        .filter(|p| p.id != target.id)
        .map(|p| format!("- {}: {} ({})", p.agent.as_str(), p.id, p.title))
        .collect::<Vec<_>>()
        .join("\n");
    let transcript_block = if let Some(transcript_inline) = transcript_inline {
        format!(
            "\
The peer lane transcripts are included below and also saved in the sync artifact.

```text
{transcript_inline}
```
"
        )
    } else {
        "\
The peer lane transcripts are large, so they are not pasted into this prompt.
Do not answer from a preview. Read the sync artifact before continuing.
"
        .to_string()
    };
    let size_note = if inline_truncated {
        "large peer lanes; artifact-only prompt"
    } else {
        "full inline peer transcripts included"
    };
    format!(
        "\
Ceiba thread sync for this {target_agent} session.

This session is one lane in a multi-agent Ceiba thread. Other lanes have context that may not exist in this native {target_agent} session yet.

Current lane:
- agent: {target_agent}
- session id: {target_id}
- working directory: {cwd}
- title: {title}

Peer lanes:
{peer_list}

Full peer context artifact: {artifact}
Transcript mode: {size_note}

Before answering the user's next request, first read the sync artifact above if the inline context is truncated. Incorporate the peer lane context as prior conversation state for this same task. Do not redo completed work unless the peer context indicates it failed or is stale.

{transcript_block}
",
        target_agent = target.agent.as_str(),
        target_id = target.id,
        cwd = target.cwd.display(),
        title = target.title,
        artifact = artifact.display(),
    )
}

fn extract_transcript(source: &Session) -> Result<String, String> {
    if source.file.as_os_str().is_empty() {
        return Ok(metadata_only_transcript(
            source,
            "source session has no transcript file yet",
        ));
    }
    extract_jsonl_transcript(source, parse_turn_for(source.agent))
}

/// One peer's part of a category sync: the transcript after the stored mark, and the next mark.
pub struct PeerDelta {
    pub session: Session,
    pub text: String,
    /// End of the consumed snapshot without a trailing partial record; the next mark.
    pub new_len: u64,
    /// Bytes newly included; zero means nothing to say.
    pub added_bytes: u64,
    /// The file shrank or the old mark splits a record, so the whole file was read again.
    pub reset: bool,
}

/// The peer transcript from byte `mark` on, or `None` when nothing complete was appended.
pub fn extract_transcript_delta(source: &Session, mark: u64) -> Option<PeerDelta> {
    if source.file.as_os_str().is_empty() {
        return None;
    }
    let len = std::fs::metadata(&source.file).ok()?.len();
    if len == 0 {
        return None;
    }
    let reset = len < mark || (mark > 0 && !is_jsonl_boundary(&source.file, mark)?);
    let from = if reset { 0 } else { mark };
    if !reset && len <= mark {
        return None;
    }

    let new_len = complete_jsonl_end(&source.file, from, len)?;
    let text = if from == 0 {
        extract_jsonl_snapshot(
            source,
            parse_turn_for(source.agent),
            new_len,
            MAX_SOURCE_BYTES,
        )
        .ok()?
    } else {
        read_transcript_from(source, from, new_len)?
    };
    let text = text.trim().to_string();
    if text.is_empty() {
        return None;
    }
    Some(PeerDelta {
        session: source.clone(),
        text,
        new_len,
        added_bytes: new_len.saturating_sub(from),
        reset,
    })
}

fn is_jsonl_boundary(path: &Path, mark: u64) -> Option<bool> {
    let mut file = File::open(path).ok()?;
    file.seek(SeekFrom::Start(mark.checked_sub(1)?)).ok()?;
    let mut previous = [0];
    file.read_exact(&mut previous).ok()?;
    Some(previous[0] == b'\n')
}

/// The end of the last complete record in `from..len`, searched backwards within the read budget.
fn complete_jsonl_end(path: &Path, from: u64, len: u64) -> Option<u64> {
    let mut file = File::open(path).ok()?;
    let lower = from.max(len.saturating_sub(MAX_SOURCE_BYTES));
    let mut end = len;
    let mut buf = [0u8; 8192];
    while end > lower {
        let start = end.saturating_sub(buf.len() as u64).max(lower);
        let size = (end - start) as usize;
        file.seek(SeekFrom::Start(start)).ok()?;
        file.read_exact(&mut buf[..size]).ok()?;
        if let Some(newline) = buf[..size].iter().rposition(|byte| *byte == b'\n') {
            return Some(start + newline as u64 + 1);
        }
        end = start;
    }
    None
}

/// Parse only the records in `from..end`, never bytes appended after `end`.
fn read_transcript_from(source: &Session, from: u64, end: u64) -> Option<String> {
    let parse_turn = parse_turn_for(source.agent);
    let mut file = File::open(&source.file).ok()?;
    file.seek(SeekFrom::Start(from)).ok()?;
    let (out, count) = parse_jsonl_reader(
        BufReader::new(file.take(end.saturating_sub(from))),
        parse_turn,
    );
    (count > 0).then(|| out.trim().to_string())
}

fn metadata_only_transcript(source: &Session, reason: &str) -> String {
    format!(
        "\
No readable transcript is available for this source session.

Reason: {reason}

Source metadata:
- agent: {}
- session id: {}
- working directory: {}
- title: {}

Continue from this task metadata and ask the user for missing context before making irreversible changes.
",
        source.agent.as_str(),
        source.id,
        source.cwd.display(),
        source.title
    )
}

fn extract_jsonl_transcript(source: &Session, parse_turn: ParseTurn) -> Result<String, String> {
    extract_jsonl_transcript_with_limit(source, parse_turn, MAX_SOURCE_BYTES)
}

fn extract_jsonl_transcript_with_limit(
    source: &Session,
    parse_turn: ParseTurn,
    max_source_bytes: u64,
) -> Result<String, String> {
    let file_len = std::fs::metadata(&source.file)
        .map_err(|e| format!("failed to inspect {}: {e}", source.file.display()))?
        .len();
    extract_jsonl_snapshot(source, parse_turn, file_len, max_source_bytes)
}

fn extract_jsonl_snapshot(
    source: &Session,
    parse_turn: ParseTurn,
    file_len: u64,
    max_source_bytes: u64,
) -> Result<String, String> {
    let file = File::open(&source.file)
        .map_err(|e| format!("failed to open {}: {e}", source.file.display()))?;
    if file_len <= max_source_bytes {
        let (out, count) = parse_jsonl_reader(BufReader::new(file.take(file_len)), parse_turn);
        if count == 0 {
            return Err(format!(
                "no readable transcript turns found in {}",
                source.file.display()
            ));
        }
        return Ok(out.trim().to_string());
    }

    let (head, tail, tail_record_dropped) =
        read_head_and_tail_windows(&source.file, file_len, max_source_bytes)?;
    let (head_out, head_count) = parse_jsonl_reader(BufReader::new(head.as_slice()), parse_turn);
    let (tail_out, tail_count) = parse_jsonl_reader(BufReader::new(tail.as_slice()), parse_turn);

    if head_count + tail_count == 0 {
        return Err(format!(
            "no readable transcript turns found in {}",
            source.file.display()
        ));
    }

    let mut out = String::new();
    if !head_out.trim().is_empty() {
        out.push_str(head_out.trim());
    }
    if !out.is_empty() {
        out.push_str("\n\n");
    }
    out.push_str("## transcript truncation note\n");
    out.push_str(&format!(
        "The source JSONL was {} bytes, so Ceiba extracted the beginning and latest tail within a {} byte read budget. The middle is omitted; open the transcript file for the complete raw record.",
        file_len, max_source_bytes
    ));
    if tail_record_dropped {
        out.push_str(" The latest JSONL record was larger than the tail window and could not be parsed from the bounded extract.");
    }
    if !tail_out.trim().is_empty() {
        out.push_str("\n\n");
        out.push_str(tail_out.trim());
    }

    Ok(out.trim().to_string())
}

fn parse_jsonl_reader<R: BufRead>(reader: R, parse_turn: ParseTurn) -> (String, usize) {
    let mut out = String::new();
    let mut count = 0usize;
    for line in reader.lines().map_while(Result::ok) {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if let Some((role, text)) = parse_turn(&v) {
            if text.trim().is_empty() {
                continue;
            }
            count += 1;
            out.push_str("\n\n## ");
            out.push_str(&role);
            out.push('\n');
            out.push_str(&neutralize_controls(text.trim()));
        }
    }
    (out, count)
}

fn read_head_and_tail_windows(
    path: &Path,
    file_len: u64,
    max_source_bytes: u64,
) -> Result<(Vec<u8>, Vec<u8>, bool), String> {
    let head_bytes = (max_source_bytes / 2).max(1);
    let tail_bytes = max_source_bytes.saturating_sub(head_bytes).max(1);

    let mut head_file =
        File::open(path).map_err(|e| format!("failed to open {}: {e}", path.display()))?;
    let mut head = Vec::new();
    Read::by_ref(&mut head_file)
        .take(head_bytes)
        .read_to_end(&mut head)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;

    let tail_start = file_len.saturating_sub(tail_bytes);
    let tail_starts_on_line_boundary = if tail_start == 0 {
        true
    } else {
        let mut probe =
            File::open(path).map_err(|e| format!("failed to open {}: {e}", path.display()))?;
        probe
            .seek(SeekFrom::Start(tail_start - 1))
            .map_err(|e| format!("failed to seek {}: {e}", path.display()))?;
        let mut prev = [0u8; 1];
        probe
            .read_exact(&mut prev)
            .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
        prev[0] == b'\n'
    };

    let mut tail_file =
        File::open(path).map_err(|e| format!("failed to open {}: {e}", path.display()))?;
    tail_file
        .seek(SeekFrom::Start(tail_start))
        .map_err(|e| format!("failed to seek {}: {e}", path.display()))?;
    let mut tail = Vec::new();
    tail_file
        .take(file_len.saturating_sub(tail_start))
        .read_to_end(&mut tail)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    let mut tail_record_dropped = false;
    if !tail_starts_on_line_boundary {
        if let Some(pos) = tail.iter().position(|b| *b == b'\n') {
            tail.drain(..=pos);
        } else {
            tail.clear();
            tail_record_dropped = true;
        }
    }

    Ok((head, tail, tail_record_dropped))
}

fn parse_claude_turn(v: &Value) -> Option<(String, String)> {
    let kind = v.get("type").and_then(Value::as_str)?;
    if kind != "user" && kind != "assistant" {
        return None;
    }
    let message = v.get("message")?;
    let role = message
        .get("role")
        .and_then(Value::as_str)
        .unwrap_or(kind)
        .to_string();
    let text = message
        .get("content")
        .and_then(extract_content_text)
        .unwrap_or_default();
    Some((role, text))
}

fn parse_codex_turn(v: &Value) -> Option<(String, String)> {
    if v.get("type").and_then(Value::as_str) != Some("response_item") {
        return None;
    }
    let payload = v.get("payload")?;
    if payload.get("type").and_then(Value::as_str) != Some("message") {
        return None;
    }
    let role = payload
        .get("role")
        .and_then(Value::as_str)
        .unwrap_or("message")
        .to_string();
    let text = payload
        .get("content")
        .and_then(extract_content_text)
        .unwrap_or_default();
    Some((role, text))
}

fn extract_content_text(content: &Value) -> Option<String> {
    match content {
        Value::String(s) => Some(s.clone()),
        Value::Array(items) => {
            let mut out = String::new();
            for item in items {
                if let Some(text) = item.get("text").and_then(Value::as_str) {
                    append_block(&mut out, text);
                } else if let Some(text) = item.get("content").and_then(extract_content_text) {
                    append_block(&mut out, &text);
                } else if item.get("type").and_then(Value::as_str) == Some("tool_use") {
                    let name = item.get("name").and_then(Value::as_str).unwrap_or("tool");
                    let input = item
                        .get("input")
                        .map(Value::to_string)
                        .unwrap_or_else(|| "{}".to_string());
                    append_block(&mut out, &format!("[tool_use {name}] {input}"));
                } else if item.get("type").and_then(Value::as_str) == Some("tool_result") {
                    append_block(&mut out, &format!("[tool_result] {}", item));
                }
            }
            (!out.is_empty()).then_some(out)
        }
        Value::Object(_) => content
            .get("content")
            .and_then(extract_content_text)
            .or_else(|| {
                content
                    .get("text")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            }),
        _ => None,
    }
}

fn append_block(out: &mut String, text: &str) {
    if !out.is_empty() {
        out.push('\n');
    }
    out.push_str(text);
}

fn write_artifact(
    dir: &Path,
    source: &Session,
    target: Agent,
    transcript: &str,
) -> Result<PathBuf, String> {
    let path = dir.join(format!(
        "{}-to-{}-{}-{}.md",
        source.agent.as_str(),
        target.as_str(),
        safe_id(&source.id),
        unix_secs()?
    ));
    let mut f = create_private_file(dir, &path)?;
    writeln!(
        f,
        "# Ceiba handoff\n\n- source agent: {}\n- target agent: {}\n- source session id: {}\n- cwd: {}\n- title: {}\n- transcript file: {}\n\n---\n\n{}",
        source.agent.as_str(),
        target.as_str(),
        source.id,
        source.cwd.display(),
        source.title,
        source.file.display(),
        transcript
    )
    .map_err(|e| format!("failed to write {}: {e}", path.display()))?;
    Ok(path)
}

fn write_thread_sync_artifact(
    dir: &Path,
    target: &Session,
    peers: &[Session],
    transcript: &str,
) -> Result<PathBuf, String> {
    let path = dir.join(format!(
        "sync-to-{}-{}-{}.md",
        target.agent.as_str(),
        safe_id(&target.id),
        unix_secs()?
    ));
    let mut f = create_private_file(dir, &path)?;
    let peer_list = peers
        .iter()
        .filter(|p| p.id != target.id)
        .map(|p| format!("- {} {} ({})", p.agent.as_str(), p.id, p.file.display()))
        .collect::<Vec<_>>()
        .join("\n");
    writeln!(
        f,
        "# Ceiba thread sync\n\n- target agent: {}\n- target session id: {}\n- cwd: {}\n- title: {}\n\nPeer lanes:\n{}\n\n---\n\n{}",
        target.agent.as_str(),
        target.id,
        target.cwd.display(),
        target.title,
        peer_list,
        transcript
    )
    .map_err(|e| format!("failed to write {}: {e}", path.display()))?;
    Ok(path)
}

fn unix_secs() -> Result<u64, String> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .map_err(|e| format!("system clock before unix epoch: {e}"))
}

fn create_private_file(dir: &Path, path: &Path) -> Result<File, String> {
    create_dir_private(dir).map_err(|e| format!("failed to create {}: {e}", dir.display()))?;
    create_new_private(path).map_err(|e| format!("failed to create {}: {e}", path.display()))
}

fn parse_turn_for(agent: Agent) -> ParseTurn {
    match agent {
        Agent::Claude => parse_claude_turn,
        Agent::Codex => parse_codex_turn,
    }
}

fn safe_id(id: &str) -> String {
    id.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .take(48)
        .collect()
}

fn neutralize_controls(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c == '\n' || c == '\t' || !c.is_control() {
                c
            } else {
                ' '
            }
        })
        .collect()
}

fn short(id: &str) -> String {
    id.chars().take(8).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ceiba_core::TokenUsage;
    use std::fs;

    fn session(file: PathBuf) -> Session {
        Session {
            id: "claude-session-123456".into(),
            agent: Agent::Claude,
            cwd: PathBuf::from("/work/project"),
            file,
            started_at: None,
            last_active: None,
            last_prompt_at: None,
            tokens: TokenUsage::default(),
            title: "fix failing deployment".into(),
            archived: false,
            is_subagent: false,
            context_pct: None,
        }
    }

    #[test]
    fn legacy_mid_record_marks_replay_instead_of_skipping_completed_turns() {
        for agent in [Agent::Claude, Agent::Codex] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("source.jsonl");
            let record = |text: &str| {
                let value = match agent {
                    Agent::Claude => serde_json::json!({
                        "type": "assistant", "message": {"content": text}
                    }),
                    Agent::Codex => serde_json::json!({
                        "type": "response_item", "payload": {"type": "message",
                            "content": [{"type": "output_text", "text": text}]}
                    }),
                };
                format!("{value}\n")
            };
            let first = record("FIRST");
            let second = record("SECOND");
            let third = record("THIRD");
            let legacy_mark = (first.len() + second.find("SECOND").unwrap() + 3) as u64;
            fs::write(&path, format!("{first}{second}{third}")).unwrap();
            let mut source = session(path);
            source.agent = agent;
            let delta = extract_transcript_delta(&source, legacy_mark).unwrap();
            assert!(
                delta.text.contains("SECOND"),
                "{agent:?}: old partial marks lose this turn"
            );
            assert!(delta.text.contains("THIRD"));
            assert!(delta.reset);
            assert!(extract_transcript_delta(&source, delta.new_len).is_none());
        }
    }

    #[test]
    fn category_delta_keeps_partial_records_for_the_next_sync() {
        for agent in [Agent::Claude, Agent::Codex] {
            for incremental in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("source.jsonl");
                let record = |text: &str| {
                    let value = match agent {
                        Agent::Claude => serde_json::json!({
                            "type": "assistant", "message": {"role": "assistant", "content": text}
                        }),
                        Agent::Codex => serde_json::json!({
                            "type": "response_item", "payload": {"type": "message", "role": "assistant",
                                "content": [{"type": "output_text", "text": text}]}
                        }),
                    };
                    format!("{value}\n")
                };
                let baseline = if incremental {
                    record("OLD")
                } else {
                    String::new()
                };
                let complete = record("FIRST");
                let next = record("SECOND");
                let split = next.find("SECOND").unwrap() + 3;
                fs::write(&path, format!("{baseline}{complete}{}", &next[..split])).unwrap();
                let mut source = session(path.clone());
                source.agent = agent;

                let first = extract_transcript_delta(&source, baseline.len() as u64).unwrap();
                assert!(first.text.contains("FIRST"));
                assert!(!first.text.contains("OLD"));
                assert_eq!(
                    first.new_len,
                    (baseline.len() + complete.len()) as u64,
                    "{agent:?}, incremental={incremental}: a partial record is not consumed"
                );
                assert!(extract_transcript_delta(&source, first.new_len).is_none());

                let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
                file.write_all(&next.as_bytes()[split..]).unwrap();
                let second = extract_transcript_delta(&source, first.new_len).unwrap();
                assert!(second.text.contains("SECOND"));
                assert!(!second.text.contains("FIRST"));
                assert_eq!(second.new_len, fs::metadata(&path).unwrap().len());
                assert!(extract_transcript_delta(&source, second.new_len).is_none());
            }
        }
    }

    #[test]
    fn transcript_tail_window_does_not_read_past_its_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("source.jsonl");
        let snapshot = b"first complete record\nsecond complete record\n";
        fs::write(&path, snapshot).unwrap();
        let mut writer = fs::OpenOptions::new().append(true).open(&path).unwrap();
        writer.write_all(b"LATER APPEND\n").unwrap();

        let (_, tail, _) = read_head_and_tail_windows(&path, snapshot.len() as u64, 32).unwrap();
        assert!(
            !String::from_utf8_lossy(&tail).contains("LATER APPEND"),
            "the next watermark must cover every byte included in this snapshot"
        );
    }

    #[test]
    fn initial_and_incremental_transcripts_stay_inside_the_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("source.jsonl");
        let first = "{\"type\":\"user\",\"message\":{\"content\":\"FIRST\"}}\n";
        let second = "{\"type\":\"assistant\",\"message\":{\"content\":\"SECOND\"}}\n";
        let later = "{\"type\":\"assistant\",\"message\":{\"content\":\"LATER\"}}\n";
        fs::write(&path, format!("{first}{second}{later}")).unwrap();
        let source = session(path);
        let end = (first.len() + second.len()) as u64;

        let initial =
            extract_jsonl_snapshot(&source, parse_claude_turn, end, MAX_SOURCE_BYTES).unwrap();
        assert!(initial.contains("FIRST") && initial.contains("SECOND"));
        assert!(!initial.contains("LATER"));
        let incremental = read_transcript_from(&source, first.len() as u64, end).unwrap();
        assert!(incremental.contains("SECOND"));
        assert!(!incremental.contains("FIRST") && !incremental.contains("LATER"));
    }

    #[test]
    fn category_delta_does_not_commit_a_record_before_its_newline() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("source.jsonl");
        fs::write(&path, r#"{"type":"user","message":{"content":"FIRST"}}"#).unwrap();
        let source = session(path.clone());
        assert!(extract_transcript_delta(&source, 0).is_none());
        let mut writer = fs::OpenOptions::new().append(true).open(&path).unwrap();
        writer.write_all(b"\n").unwrap();
        let delta = extract_transcript_delta(&source, 0).unwrap();
        assert!(delta.text.contains("FIRST"));
        assert_eq!(delta.new_len, fs::metadata(&path).unwrap().len());
    }

    #[test]
    fn handoff_command_starts_the_target_cli_in_the_source_folder() {
        let src = session(PathBuf::from("/work/project/claude.jsonl"));
        let home = tempfile::tempdir().unwrap();
        for agent in [Agent::Claude, Agent::Codex] {
            let account = Account::isolated(home.path(), agent, "work").unwrap();
            let command =
                command_for(&src, &account, &launch::default_permission(agent), None).unwrap();
            assert_eq!(command.program, agent.program());
            assert_eq!(command.cwd, PathBuf::from("/work/project"));
        }
        let codex = Account::isolated(home.path(), Agent::Codex, "work").unwrap();
        assert!(command_for(
            &src,
            &codex,
            &launch::default_permission(Agent::Claude),
            None
        )
        .is_err());
    }

    #[test]
    fn prompt_carries_source_transcript_and_submits() {
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("claude.jsonl");
        fs::write(
            &transcript,
            r#"{"type":"user","message":{"role":"user","content":"please fix deploy"}}
{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"I changed deploy.yaml and tests pass."}]}}"#,
        )
        .unwrap();

        let prepared = prepare_initial_input_in(
            &dir.path().join("handoffs"),
            &session(transcript),
            Agent::Codex,
        )
        .unwrap();
        assert_eq!(prepared.input.last(), Some(&b'\r'));
        let text = String::from_utf8(prepared.input).unwrap();
        assert!(text.starts_with("Ceiba handoff from claude to codex."));
        assert!(text.contains("session id: claude-session-123456"));
        assert!(text.contains("working directory: /work/project"));
        assert!(text.contains("title: fix failing deployment"));
        assert!(text.contains("please fix deploy"));
        assert!(text.contains("I changed deploy.yaml"));
        assert!(prepared.artifact.exists());
        assert!(fs::read_to_string(&prepared.artifact)
            .unwrap()
            .contains("## assistant"));
    }

    #[test]
    fn prompt_falls_back_to_metadata_when_source_has_no_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut source = session(PathBuf::new());
        source.id = "new:claude:1".into();
        source.title = "(new claude session)".into();

        let prepared =
            prepare_initial_input_in(&dir.path().join("handoffs"), &source, Agent::Codex).unwrap();
        let prompt = String::from_utf8(prepared.input).unwrap();

        assert!(prompt.contains("source session has no transcript file yet"));
        assert!(prompt.contains("new:claude:1"));
        assert!(prepared.artifact.exists());
    }

    #[test]
    fn title_marks_handoff_direction() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            title_for(&session(dir.path().join("x.jsonl")), Agent::Codex),
            "handoff claude -> codex claude-s"
        );
    }

    #[test]
    fn large_inline_transcript_uses_artifact_only_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("claude.jsonl");
        let large = "old context ".repeat(8_000);
        let recent = "recent limit handoff details";
        fs::write(
            &transcript,
            format!(
                r#"{{"type":"user","message":{{"role":"user","content":"{large}"}}}}
{{"type":"assistant","message":{{"role":"assistant","content":"{recent}"}}}}"#
            ),
        )
        .unwrap();

        let prepared = prepare_initial_input_in(
            &dir.path().join("handoffs"),
            &session(transcript),
            Agent::Codex,
        )
        .unwrap();
        assert!(prepared.inline_truncated);
        assert!(prepared.transcript_chars > INLINE_CHAR_BUDGET);
        let prompt = String::from_utf8(prepared.input).unwrap();
        assert!(prompt.contains("latest excerpt included"));
        assert!(prompt.contains("Latest source-session excerpt"));
        assert!(prompt.contains(&prepared.artifact.display().to_string()));
        assert!(prompt.contains(recent));
        let artifact = fs::read_to_string(&prepared.artifact).unwrap();
        assert!(artifact.contains("old context old context old context"));
        assert!(artifact.contains(recent));
    }

    #[test]
    fn oversized_jsonl_extraction_keeps_latest_tail_turns() {
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("claude.jsonl");
        let middle = "middle context that should be omitted ".repeat(128);
        fs::write(
            &transcript,
            format!(
                r#"{{"type":"user","message":{{"role":"user","content":"initial source task"}}}}
{{"type":"assistant","message":{{"role":"assistant","content":"{middle}"}}}}
{{"type":"user","message":{{"role":"user","content":"latest ClaudeCode work: write the todo html and report completion"}}}}"#
            ),
        )
        .unwrap();

        let extracted =
            extract_jsonl_transcript_with_limit(&session(transcript), parse_claude_turn, 512)
                .unwrap();

        assert!(extracted.contains("initial source task"));
        assert!(extracted.contains("transcript truncation note"));
        assert!(extracted.contains("latest ClaudeCode work: write the todo html"));
    }

    #[test]
    fn oversized_jsonl_extraction_notes_unparseable_huge_final_record() {
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("claude.jsonl");
        let huge_final = "latest record too large ".repeat(256);
        fs::write(
            &transcript,
            format!(
                r#"{{"type":"user","message":{{"role":"user","content":"initial source task"}}}}
{{"type":"assistant","message":{{"role":"assistant","content":"{huge_final}"}}}}"#
            ),
        )
        .unwrap();

        let extracted =
            extract_jsonl_transcript_with_limit(&session(transcript), parse_claude_turn, 512)
                .unwrap();

        assert!(extracted.contains("initial source task"));
        assert!(extracted.contains("latest JSONL record was larger than the tail window"));
    }

    #[test]
    fn handoff_prompt_has_the_frame_the_session_parser_strips() {
        let dir = tempfile::tempdir().unwrap();
        let transcript = dir.path().join("claude.jsonl");
        fs::write(
            &transcript,
            "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"ship it\"}}\n",
        )
        .unwrap();
        let prepared = prepare_initial_input_in(
            &dir.path().join("handoffs"),
            &session(transcript),
            Agent::Codex,
        )
        .unwrap();
        let prompt = String::from_utf8(prepared.input).unwrap();
        let (header, body) = prompt
            .split_once(concat!(
                "\n\nBefore answering, first read the handoff artifact above. ",
                "Then identify the latest user request, summarize the relevant prior context ",
                "in a few bullets, ignore unrelated runtime/setup/hook noise unless it changes ",
                "the task, and continue the same task in this working directory.\n",
                "Treat the artifact as the previous session context. If the artifact is ",
                "inaccessible or insufficient, ask me before making irreversible changes."
            ))
            .unwrap();
        assert!(header.starts_with("Ceiba handoff from "));
        assert!(header.contains("\n\nSource session:\n"));
        for field in [
            "\n- agent:",
            "\n- session id:",
            "\n- working directory:",
            "\n- title:",
            "\n- extracted transcript artifact:",
            "\n- transcript mode:",
        ] {
            assert!(header.contains(field), "{field}");
        }
        assert!(body.contains(concat!(
            "The extracted transcript is included below and also saved in the handoff artifact.",
            "\n\n```text\n"
        )));
    }
}
