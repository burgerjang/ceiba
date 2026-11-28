//! Reading helpers both transcript parsers share: bounded reads, store walks and title cleanup.

use chrono::{DateTime, Utc};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

/// How many leading lines to scan for metadata or the first user prompt.
pub(crate) const HEAD_LINES: usize = 300;
/// Bytes of header a cold metadata read inspects.
pub(crate) const METADATA_HEAD_BYTES: u64 = 64 * 1024;
/// Bytes of recent records a cold metadata read inspects.
pub(crate) const METADATA_TAIL_BYTES: u64 = 256 * 1024;
/// Identity records that begin in the header are finished within this many bytes.
pub(crate) const IDENTITY_READ_BYTES: u64 = 1024 * 1024;

/// Decode one record at a time, leaving out a record cut by the budget; a record at the real EOF stays.
pub(crate) fn bounded_records(
    mut file: File,
    mut budget: u64,
) -> io::Result<impl Iterator<Item = io::Result<String>>> {
    if file.metadata()?.len() > budget {
        // Find the last complete record with fixed scratch space; never decode a huge cut record.
        let mut end = budget;
        let mut buffer = [0; 8192];
        budget = 0;
        while end > 0 {
            let start = end.saturating_sub(buffer.len() as u64);
            let chunk = &mut buffer[..(end - start) as usize];
            file.seek(SeekFrom::Start(start))?;
            file.read_exact(chunk)?;
            if let Some(newline) = chunk.iter().rposition(|&byte| byte == b'\n') {
                budget = start + newline as u64 + 1;
                break;
            }
            end = start;
        }
        file.rewind()?;
    }
    Ok(BufReader::new(file.take(budget)).split(b'\n').map(|bytes| {
        String::from_utf8(bytes?).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
    }))
}

/// Decode every record of the file one at a time; a record longer than `max_record` bytes is skipped without being held in memory.
pub(crate) fn every_record(
    file: File,
    max_record: usize,
) -> impl Iterator<Item = io::Result<String>> {
    let mut reader = BufReader::new(file);
    std::iter::from_fn(move || loop {
        let mut record = Vec::new();
        let read = match (&mut reader)
            .take(max_record as u64 + 1)
            .read_until(b'\n', &mut record)
        {
            Ok(read) => read,
            Err(error) => return Some(Err(error)),
        };
        if read == 0 {
            return None;
        }
        if record.len() > max_record && record.last() != Some(&b'\n') {
            if let Err(error) = skip_line(&mut reader) {
                return Some(Err(error));
            }
            continue;
        }
        if record.last() == Some(&b'\n') {
            record.pop();
        }
        return Some(
            String::from_utf8(record)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error)),
        );
    })
}

/// Consume the rest of the current line without storing it.
fn skip_line(reader: &mut impl BufRead) -> io::Result<()> {
    loop {
        let buffer = reader.fill_buf()?;
        if buffer.is_empty() {
            return Ok(());
        }
        if let Some(newline) = buffer.iter().position(|&byte| byte == b'\n') {
            reader.consume(newline + 1);
            return Ok(());
        }
        let len = buffer.len();
        reader.consume(len);
    }
}

/// The bytes of a cold metadata read and where its head ends.
pub(crate) struct MetadataWindow {
    pub bytes: Vec<u8>,
    pub head_end: usize,
    /// The window holds the whole file.
    pub complete: bool,
}

/// The whole lines in the last `budget` bytes of `path`; a line cut at the start of the window is left out.
pub(crate) fn tail_lines(path: &Path, budget: u64) -> io::Result<Vec<String>> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let start = len.saturating_sub(budget);
    let starts_on_line = if start == 0 {
        true
    } else {
        file.seek(SeekFrom::Start(start - 1))?;
        let mut previous = [0];
        file.read_exact(&mut previous)?;
        previous[0] == b'\n'
    };
    file.seek(SeekFrom::Start(start))?;
    let mut tail = Vec::new();
    file.take(len - start).read_to_end(&mut tail)?;
    let mut lines = tail.split(|&byte| byte == b'\n');
    if !starts_on_line {
        lines.next();
    }
    Ok(lines
        .filter_map(|line| String::from_utf8(line.to_vec()).ok())
        .collect())
}

/// Read the head and tail windows with whole lines at the seams; never allocate the whole transcript.
pub(crate) fn metadata_windows(path: &Path) -> io::Result<MetadataWindow> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let mut head = Vec::new();
    file.by_ref()
        .take(METADATA_HEAD_BYTES)
        .read_to_end(&mut head)?;
    if len <= METADATA_HEAD_BYTES {
        return Ok(MetadataWindow {
            head_end: head.len(),
            bytes: head,
            complete: true,
        });
    }
    let head_end = head
        .iter()
        .rposition(|&byte| byte == b'\n')
        .map_or(0, |position| position + 1);
    head.truncate(head_end);
    let start = len.saturating_sub(METADATA_TAIL_BYTES).max(head_end as u64);
    let starts_on_line = if start == 0 {
        true
    } else {
        file.seek(SeekFrom::Start(start - 1))?;
        let mut previous = [0];
        file.read_exact(&mut previous)?;
        previous[0] == b'\n'
    };
    file.seek(SeekFrom::Start(start))?;
    let mut tail = Vec::new();
    file.take(len - start).read_to_end(&mut tail)?;
    let tail_start = if starts_on_line {
        0
    } else {
        tail.iter()
            .position(|&byte| byte == b'\n')
            .map_or(tail.len(), |position| position + 1)
    };
    head.extend_from_slice(&tail[tail_start..]);
    Ok(MetadataWindow {
        complete: head.len() as u64 == len,
        bytes: head,
        head_end,
    })
}

/// Collect walked files that pass `matches`; false when part of the walk or a file's metadata failed.
pub(crate) fn gather_paths(walk: WalkDir, matches: impl Fn(&Path) -> bool) -> (Vec<PathBuf>, bool) {
    let mut complete = true;
    let mut paths = Vec::new();
    for entry in walk {
        let path = match entry {
            Ok(entry) => entry.into_path(),
            Err(error) => {
                // A CLI that is not installed has no store; every other walk failure leaves the census incomplete.
                if error.depth() != 0
                    || error
                        .io_error()
                        .is_none_or(|error| error.kind() != io::ErrorKind::NotFound)
                {
                    complete = false;
                }
                continue;
            }
        };
        if !matches(&path) {
            continue;
        }
        // A listable directory can still deny metadata of its children, even on a successful walk.
        match path.metadata() {
            Ok(metadata) if metadata.is_file() => paths.push(path),
            Ok(_) => {}
            Err(_) => complete = false,
        }
    }
    (paths, complete)
}

/// Every `.jsonl` file under `root`.
pub(crate) fn gather_jsonl(root: &Path) -> (Vec<PathBuf>, bool) {
    gather_paths(WalkDir::new(root), has_jsonl_extension)
}

fn has_jsonl_extension(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()) == Some("jsonl")
}

/// An RFC 3339 timestamp in UTC.
pub(crate) fn parse_ts(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|d| d.with_timezone(&Utc))
}

/// Title patterns of a spawned helper rather than a user session: role prompts and review passes.
pub(crate) fn looks_like_subagent_title(t: &str) -> bool {
    let t = t.trim_start();
    t.starts_with("You are ")
        || t.starts_with("Code review pass for")
        || t.starts_with("Security review pass for")
        || t.starts_with("Devil's advocate review")
        || t.starts_with("Documentation architecture review")
        || t.starts_with("Read-only")
}

/// Turn a raw user message into the best one-line intent for the list.
pub(crate) fn extract_intent(raw: &str) -> String {
    let raw = strip_prompt_context(raw);
    // The Codex goal loop wraps the real task in `<objective>` behind a generic preamble.
    if let Some(start) = raw.find("<objective>") {
        let after = &raw[start + "<objective>".len()..];
        let inner = after.split("</objective>").next().unwrap_or(after);
        let cleaned = clean_title(inner);
        if !cleaned.is_empty() && cleaned != "(empty)" {
            return cleaned;
        }
    }
    for task in ["Slack posting task", "Slack thread-reply task"] {
        if let Some(constraints) = raw
            .strip_prefix(task)
            .and_then(|rest| rest.strip_prefix(" in THIS ROOT THREAD only: no subagents"))
        {
            if let Some((index, _)) = constraints
                .match_indices('.')
                .find(|(index, _)| constraints[index + 1..].starts_with(char::is_whitespace))
            {
                let request = constraints[index + 1..].trim();
                let request = request.strip_prefix("1) ").unwrap_or(request);
                if !request.is_empty() {
                    return clean_title(&format!("{task}: {request}"));
                }
            }
        }
    }
    clean_title(raw)
}

/// The CLI that a hand-off note names as its source, when `text` is the note that Ceiba, or `MindPlayer` before it, pastes as the first prompt of a hand-off. Such a note says nothing about the task, so it is no title.
pub(crate) fn handoff_source(text: &str) -> Option<String> {
    let text = text.trim_start();
    let text = match text.strip_prefix("<pasted_content") {
        Some(rest) => rest.split_once('>').map_or(rest, |(_, body)| body),
        None => text,
    };
    let text = text.trim_start().trim_start_matches('-').trim_start();
    let rest = ["Ceiba handoff from ", "MindPlayer handoff from "]
        .iter()
        .find_map(|start| text.strip_prefix(start))?;
    let source: String = rest.chars().take_while(|c| c.is_alphanumeric()).collect();
    (!source.is_empty() && rest[source.len()..].starts_with(" to ")).then_some(source)
}

/// Remove generated context in front of a user record and keep the genuine request appended to it.
pub(crate) fn strip_prompt_context(mut text: &str) -> &str {
    text = text.trim_start();
    loop {
        let wrapper = text
            .strip_prefix("<system-reminder>")
            .map(|rest| (rest, "</system-reminder>"))
            .or_else(|| {
                text.strip_prefix("<turn_aborted>")
                    .map(|rest| (rest, "</turn_aborted>"))
            });
        if let Some((body, closing)) = wrapper {
            let Some((_, rest)) = body.split_once(closing) else {
                return "";
            };
            text = rest.trim_start();
            continue;
        }
        let handoff = text.strip_prefix("---\n\n").unwrap_or(text);
        if !handoff.starts_with("Ceiba handoff from ") {
            return text;
        }
        // Match the generated handoff prompt exactly, not an ordinary request about handoffs.
        let Some((header, body)) = handoff.split_once(concat!(
            "\n\nBefore answering, first read the handoff artifact above. ",
            "Then identify the latest user request, summarize the relevant prior context ",
            "in a few bullets, ignore unrelated runtime/setup/hook noise unless it changes ",
            "the task, and continue the same task in this working directory.\n",
            "Treat the artifact as the previous session context. If the artifact is ",
            "inaccessible or insufficient, ask me before making irreversible changes."
        )) else {
            return text;
        };
        if !header.contains("\n\nSource session:\n")
            || ![
                "\n- agent:",
                "\n- session id:",
                "\n- working directory:",
                "\n- title:",
                "\n- extracted transcript artifact:",
                "\n- transcript mode:",
            ]
            .iter()
            .all(|field| header.contains(field))
        {
            return text;
        }
        if let Some((_, rest)) = body.split_once(concat!(
            "The source session is large, so the transcript is not pasted into this prompt.\n",
            "Do not answer from a preview. Read the handoff artifact before continuing."
        )) {
            text = rest.trim_start();
        } else if let Some((_, transcript)) = body.split_once(concat!(
            "The extracted transcript is included below and also saved in the handoff artifact.",
            "\n\n```text\n"
        )) {
            let mut depth = 1;
            let mut end = 0;
            for line in transcript.split_inclusive('\n') {
                end += line.len();
                let fence = line.trim();
                if fence == "```" {
                    depth -= 1;
                } else if fence.starts_with("```") {
                    depth += 1;
                }
                if depth == 0 {
                    break;
                }
            }
            if depth != 0 {
                return text;
            }
            text = transcript[end..].trim_start();
        } else {
            return text;
        }
    }
}

/// Injected context or a system preamble that must not become a session title.
pub(crate) fn is_boilerplate_title(t: &str) -> bool {
    let t = t.trim_start();
    t.is_empty()
        || t == "(empty)"
        || t.starts_with("# AGENTS.md instructions")
        || t.starts_with("# CLAUDE.md instructions")
        || t.contains("AUTONOMY DIRECTIVE")
        || t.starts_with("Continue working toward the active")
        || t.starts_with("Caveat: The messages below")
        || t.starts_with("This session is being continued")
        || t.starts_with("<system-reminder>")
        || t.starts_with("<environment_context>")
        || t.starts_with("<local-command-caveat>")
        || t.starts_with("<local-command-stdout>")
        || t.starts_with("<command-name>")
        || t.starts_with("<task-notification>")
}

/// True when the text of a user record is something a person typed.
pub(crate) fn human_prompt_text(text: &str) -> bool {
    let text = strip_prompt_context(text);
    !is_boilerplate_title(text) && !is_boilerplate_title(&extract_intent(text))
}

/// Strip `<...>` tags, turn control characters into spaces, collapse whitespace and keep 60 characters.
pub(crate) fn clean_title(raw: &str) -> String {
    let mut s = String::with_capacity(raw.len());
    let mut in_tag = false;
    for ch in raw.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            // A space, not nothing, so that escape sequences cannot form and words do not merge.
            _ if !in_tag && ch.is_control() => s.push(' '),
            _ if !in_tag => s.push(ch),
            _ => {}
        }
    }
    let collapsed = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let title: String = collapsed.trim().chars().take(60).collect();
    if title.is_empty() {
        "(empty)".to_string()
    } else {
        title
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_record_reads_to_the_end_and_skips_only_an_oversized_record() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.jsonl");
        let mut file = File::create(&path).unwrap();
        file.write_all(b"one\n").unwrap();
        file.write_all(&[b'x'; 100]).unwrap();
        file.write_all(b"\ntwo\nexact\nthree").unwrap();
        drop(file);
        let records: Vec<String> = every_record(File::open(&path).unwrap(), 5)
            .collect::<io::Result<_>>()
            .unwrap();
        assert_eq!(records, ["one", "two", "exact", "three"]);
    }

    #[test]
    fn cold_metadata_windows_bound_bytes_and_skip_incomplete_seams() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("large.jsonl");
        let first = b"{\"head\":true}\n";
        let last = b"{\"tail\":true}\n";
        let mut file = File::create(&path).unwrap();
        file.write_all(first).unwrap();
        file.write_all(&vec![b'a'; METADATA_HEAD_BYTES as usize * 2])
            .unwrap();
        file.write_all(b"\n{\"middle\":true}\n").unwrap();
        file.write_all(&vec![b'b'; METADATA_TAIL_BYTES as usize * 2])
            .unwrap();
        file.write_all(b"\n").unwrap();
        file.write_all(last).unwrap();
        drop(file);
        let original = std::fs::read(&path).unwrap();
        let metadata = metadata_windows(&path).unwrap().bytes;
        assert!(metadata.len() as u64 <= METADATA_HEAD_BYTES + METADATA_TAIL_BYTES);
        assert_eq!(metadata, [first.as_slice(), last.as_slice()].concat());
        assert_eq!(std::fs::read(path).unwrap(), original);
    }

    #[test]
    fn tail_lines_leave_out_the_line_cut_at_the_window_start() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("t.jsonl");
        std::fs::write(&path, "first line\nsecond\nthird\n").expect("write");
        assert_eq!(tail_lines(&path, 12).expect("tail"), ["third", ""]);
        assert_eq!(
            tail_lines(&path, 13).expect("tail"),
            ["second", "third", ""]
        );
        assert_eq!(tail_lines(&path, 1024).expect("tail")[0], "first line");
    }

    #[test]
    fn clean_title_strips_command_tags_and_truncates() {
        let raw = "<command-name>/x</command-name>\n  hello   world  ";
        assert_eq!(clean_title(raw), "/x hello world");
        let long = "a".repeat(100);
        assert_eq!(clean_title(&long).chars().count(), 60);
        assert_eq!(clean_title("   "), "(empty)");
    }

    #[test]
    fn clean_title_neutralizes_escape_sequences() {
        let raw = "ev\x1b[31mil\x07 \x1b]0;pwn\x07title";
        let out = clean_title(raw);
        assert!(!out.contains('\x1b'), "ESC stripped: {out:?}");
        assert!(!out.contains('\x07'), "BEL stripped: {out:?}");
        assert!(out.chars().all(|c| !c.is_control()));
        assert_eq!(out, "ev [31mil ]0;pwn title");
    }

    #[test]
    fn objective_is_extracted_from_goal_wrapper() {
        let raw = r#"<codex_internal_context source="goal"> Continue working toward the active thread goal. <objective> add a dark mode toggle to settings </objective> </codex_internal_context>"#;
        assert_eq!(extract_intent(raw), "add a dark mode toggle to settings");
        assert_eq!(extract_intent("just do X"), "just do X");
    }

    #[test]
    fn subagent_titles_detected() {
        assert!(looks_like_subagent_title(
            "You are TEAM WORKER \"worker-04\""
        ));
        assert!(looks_like_subagent_title("Code review pass for /repo/x"));
        assert!(looks_like_subagent_title("Security review pass for /x"));
        assert!(!looks_like_subagent_title("fix the failing test"));
        assert!(!looks_like_subagent_title("You said hello"));
        assert!(!looks_like_subagent_title("작업 디렉토리: /repo/app"));
        assert!(looks_like_subagent_title(
            "Read-only investigation. In /repo, search for X"
        ));
        assert!(looks_like_subagent_title(
            "Read-only. Read the file /repo/index.html"
        ));
        assert!(!looks_like_subagent_title("mcp 없나?"));
        assert!(!looks_like_subagent_title(
            "local disk full 나고 있대 삭제할 만한거 찾아봐줘"
        ));
    }
}
