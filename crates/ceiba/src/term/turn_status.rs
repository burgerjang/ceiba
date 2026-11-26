//! Follows the turn events of a Codex JSONL rollout to tell whether a turn is working, idle, completed or stopped on a usage limit.

use crate::limit::LimitHit;
use serde_json::Value;
use std::fs::{self, File, Metadata};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

const READ_LIMIT: usize = 128 * 1024;
const BUFFER_LIMIT: usize = 256 * 1024;

/// The state of the latest Codex turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurnStatus {
    Working,
    Idle,
    Completed,
    /// The turn ended with `usage_limit_exceeded`.
    Limited,
}

/// Incrementally follows the active Codex JSONL session without replaying its history.
#[derive(Clone)]
pub struct TurnStatusReader {
    file: PathBuf,
    identity: Option<FileIdentity>,
    offset: u64,
    partial: Vec<u8>,
    status: Option<TurnStatus>,
    turn_id: Option<String>,
    allow_initial_start: bool,
    discarding: bool,
    cutoff: Option<chrono::DateTime<chrono::Utc>>,
    /// The reset time of the latest `token_count` that named a reached limit.
    reached: Option<Reached>,
    limit: Option<LimitHit>,
}

/// What the latest `token_count` says about a reached limit.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Reached {
    kind: Option<String>,
    resets_at: Option<i64>,
}

impl TurnStatusReader {
    /// Start at EOF. Existing session history must not complete a newly spawned pane.
    pub fn new(file: PathBuf) -> Self {
        Self::with_start(file, false)
    }

    /// Start at byte zero for a synthetic session that has just discovered its real file.
    pub fn new_from_start(file: PathBuf) -> Self {
        Self::with_start(file, true)
    }

    /// Start at byte zero but skip events older than `cutoff`, the last local input before the file was found.
    pub fn new_from_start_since(file: PathBuf, cutoff: chrono::DateTime<chrono::Utc>) -> Self {
        let mut reader = Self::new_from_start(file);
        reader.cutoff = Some(cutoff);
        reader
    }

    fn with_start(file: PathBuf, from_start: bool) -> Self {
        let (identity, offset) = fs::metadata(&file)
            .map(|metadata| {
                (
                    Some(FileIdentity::from(&metadata)),
                    if from_start { 0 } else { metadata.len() },
                )
            })
            .unwrap_or((None, 0));
        Self {
            file,
            identity,
            offset,
            partial: Vec::new(),
            status: None,
            turn_id: None,
            allow_initial_start: from_start || identity.is_none(),
            discarding: false,
            cutoff: None,
            reached: None,
            limit: None,
        }
    }

    /// Read at most one bounded tail chunk and return whether the visible status changed.
    pub fn poll(&mut self) -> bool {
        let metadata = match fs::metadata(&self.file) {
            Ok(metadata) => metadata,
            Err(_) => {
                let changed = self.status.is_some();
                let allow_initial_start = self.identity.is_none() && self.allow_initial_start;
                self.identity = None;
                self.offset = 0;
                self.partial.clear();
                self.status = None;
                self.limit = None;
                self.turn_id = None;
                self.allow_initial_start = allow_initial_start;
                self.discarding = false;
                return changed;
            }
        };
        let identity = FileIdentity::from(&metadata);
        if self.identity != Some(identity) || metadata.len() < self.offset {
            let first_discovery = self.identity.is_none() && self.allow_initial_start;
            let changed = self.status.is_some();
            self.identity = Some(identity);
            self.offset = if first_discovery { 0 } else { metadata.len() };
            self.partial.clear();
            self.status = None;
            self.limit = None;
            self.turn_id = None;
            self.discarding = false;
            self.allow_initial_start = false;
            if !first_discovery {
                return changed;
            }
        }
        if metadata.len() == self.offset {
            return false;
        }

        let Ok(mut file) = File::open(&self.file) else {
            return false;
        };
        if file.seek(SeekFrom::Start(self.offset)).is_err() {
            return false;
        }
        let to_read = (metadata.len() - self.offset).min(READ_LIMIT as u64) as usize;
        let mut bytes = vec![0; to_read];
        let Ok(read) = file.read(&mut bytes) else {
            return false;
        };
        self.offset += read as u64;
        self.partial.extend_from_slice(&bytes[..read]);

        let mut changed = false;
        while let Some(newline) = self.partial.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = self.partial.drain(..=newline).collect();
            if !self.discarding && newline <= BUFFER_LIMIT {
                changed |= self.consume_line(&line[..newline]);
            }
            self.discarding = false;
        }
        if self.partial.len() > BUFFER_LIMIT {
            self.partial.clear();
            self.discarding = true;
        }
        changed
    }

    /// Forget the current turn at a new local submission or interruption.
    pub fn reset_at_end(&mut self) {
        self.status = None;
        self.limit = None;
        self.turn_id = None;
        self.partial.clear();
        self.discarding = false;
        match fs::metadata(&self.file) {
            Ok(metadata) => {
                self.identity = Some(FileIdentity::from(&metadata));
                self.offset = metadata.len();
            }
            Err(_) => {
                self.identity = None;
                self.offset = 0;
            }
        }
    }

    pub fn status(&self) -> Option<TurnStatus> {
        self.status
    }

    /// The usage limit the latest turn ended on.
    pub fn limit(&self) -> Option<&LimitHit> {
        self.limit.as_ref()
    }

    /// The source path used by this reader, for reconciling updated Session paths.
    pub fn file(&self) -> &Path {
        &self.file
    }

    fn consume_line(&mut self, line: &[u8]) -> bool {
        let Ok(value) = serde_json::from_slice::<Value>(line) else {
            return false;
        };
        let Some(object) = value.as_object() else {
            return false;
        };
        if object.get("type").and_then(Value::as_str) != Some("event_msg") {
            return false;
        }
        if let Some(cutoff) = self.cutoff {
            let timestamp = object
                .get("timestamp")
                .and_then(Value::as_str)
                .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok());
            if timestamp.is_none_or(|t| t.timestamp_millis() < cutoff.timestamp_millis()) {
                return false;
            }
        }
        let Some(payload) = object.get("payload").and_then(Value::as_object) else {
            return false;
        };
        match payload.get("type").and_then(Value::as_str) {
            Some("token_count") => {
                self.reached = payload.get("rate_limits").and_then(reached);
                false
            }
            Some("task_started") => {
                let Some(turn_id) = payload.get("turn_id").and_then(Value::as_str) else {
                    return false;
                };
                self.turn_id = Some(turn_id.to_owned());
                self.limit = None;
                self.set_status(TurnStatus::Working)
            }
            Some("turn_aborted") => {
                self.turn_id = None;
                self.set_status(TurnStatus::Idle)
            }
            Some("task_complete") => {
                let Some(turn_id) = payload.get("turn_id").and_then(Value::as_str) else {
                    return false;
                };
                if self.turn_id.as_deref() != Some(turn_id) {
                    return false;
                }
                if limited_completion(payload) {
                    self.turn_id = None;
                    let at = object
                        .get("timestamp")
                        .and_then(Value::as_str)
                        .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
                        .map_or(chrono::DateTime::UNIX_EPOCH, |t| {
                            t.with_timezone(&chrono::Utc)
                        });
                    let reached = self.reached.take();
                    self.limit = Some(LimitHit {
                        at,
                        resets_at: reached.as_ref().and_then(|r| r.resets_at),
                        auto: false,
                        kind: reached.and_then(|r| r.kind),
                        reset_seen: false,
                    });
                    return self.set_status(TurnStatus::Limited);
                }
                if bad_completion(payload) {
                    self.turn_id = None;
                    return self.set_status(TurnStatus::Idle);
                }
                self.set_status(TurnStatus::Completed)
            }
            _ => false,
        }
    }

    fn set_status(&mut self, status: TurnStatus) -> bool {
        let changed = self.status != Some(status);
        self.status = Some(status);
        changed
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileIdentity {
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(not(unix))]
    modified: Option<std::time::SystemTime>,
}

impl From<&Metadata> for FileIdentity {
    fn from(metadata: &Metadata) -> Self {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Self {
                dev: metadata.dev(),
                ino: metadata.ino(),
            }
        }
        #[cfg(not(unix))]
        {
            Self {
                modified: metadata.modified().ok(),
            }
        }
    }
}

/// A turn that Codex ended because the plan or the workspace limit was reached.
fn limited_completion(payload: &serde_json::Map<String, Value>) -> bool {
    payload
        .get("error")
        .and_then(|error| error.get("codex_error_info"))
        .and_then(Value::as_str)
        == Some("usage_limit_exceeded")
}

/// The reset of a reached limit in `rate_limits`: a full window first, else the latest window when a limit is named.
fn reached(limits: &Value) -> Option<Reached> {
    let windows: Vec<&Value> = ["primary", "secondary"]
        .iter()
        .filter_map(|key| limits.get(*key))
        .filter(|window| window.is_object())
        .collect();
    let reset = |window: &&Value| window.get("resets_at").and_then(Value::as_i64);
    let full = windows
        .iter()
        .filter(|window| {
            window
                .get("used_percent")
                .and_then(Value::as_f64)
                .is_some_and(|used| used >= 100.0)
        })
        .filter_map(reset)
        .max();
    let named = limits
        .get("rate_limit_reached_type")
        .and_then(Value::as_str)
        .map(str::to_string);
    let own = limits
        .get("individual_limit")
        .and_then(|own| own.get("resets_at").or_else(|| own.get("resetsAt")))
        .and_then(Value::as_i64);
    if full.is_none() && named.is_none() {
        return None;
    }
    let resets_at = full
        .or(own)
        .or_else(|| windows.iter().filter_map(reset).max());
    Some(Reached {
        kind: named,
        resets_at,
    })
}

fn bad_completion(object: &serde_json::Map<String, Value>) -> bool {
    bad_fields(object)
        || object
            .get("payload")
            .and_then(Value::as_object)
            .is_some_and(bad_fields)
}

fn bad_fields(object: &serde_json::Map<String, Value>) -> bool {
    ["status", "error"]
        .iter()
        .any(|key| object.get(*key).is_some_and(contains_bad_marker))
}

fn contains_bad_marker(value: &Value) -> bool {
    match value {
        Value::String(value) => {
            let value = value.to_ascii_lowercase();
            ["failed", "canceled", "aborted"]
                .iter()
                .any(|bad| value.contains(bad))
        }
        Value::Array(values) => values.iter().any(contains_bad_marker),
        Value::Object(values) => values.values().any(contains_bad_marker),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_file(name: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("ceiba-turn-status-{name}-{stamp}.jsonl"))
    }

    fn append(path: &Path, text: &str) {
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap();
        file.write_all(text.as_bytes()).unwrap();
        file.sync_all().unwrap();
    }

    #[test]
    fn starts_at_eof_and_tracks_matching_turn() {
        let path = temp_file("lifecycle");
        append(
            &path,
            r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"old"}}
"#,
        );
        let mut reader = TurnStatusReader::new(path.clone());
        assert_eq!(reader.status(), None);
        append(
            &path,
            r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"new"}}
{"type":"event_msg","payload":{"type":"task_complete","turn_id":"old"}}
{"type":"event_msg","payload":{"type":"task_complete","turn_id":"new"}}
"#,
        );
        assert!(reader.poll());
        assert_eq!(reader.status(), Some(TurnStatus::Completed));
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn ignores_unpaired_bad_and_non_task_events() {
        let path = temp_file("guards");
        let mut reader = TurnStatusReader::new(path.clone());
        append(
            &path,
            r#"{"type":"assistant","text":"task_started"}
{"type":"task_complete","turn_id":"x"}
"#,
        );
        assert!(!reader.poll());
        assert_eq!(reader.status(), None);
        append(
            &path,
            r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"x"}}
{"type":"event_msg","payload":{"type":"task_complete","turn_id":"x","status":"failed"}}
"#,
        );
        assert!(reader.poll());
        assert_eq!(reader.status(), Some(TurnStatus::Idle));
        append(
            &path,
            r#"{"type":"event_msg","payload":{"type":"turn_aborted"}}
"#,
        );
        assert!(!reader.poll());
        assert_eq!(reader.status(), Some(TurnStatus::Idle));
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn preserves_partial_lines_and_resets_on_submission() {
        let path = temp_file("partial");
        let mut reader = TurnStatusReader::new(path.clone());
        append(
            &path,
            r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"x"}}"#,
        );
        assert!(!reader.poll());
        append(&path, "\n");
        assert!(reader.poll());
        assert_eq!(reader.status(), Some(TurnStatus::Working));
        append(
            &path,
            r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"x"}}
"#,
        );
        reader.reset_at_end();
        assert_eq!(reader.status(), None);
        assert!(!reader.poll());
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn truncation_clears_old_turn_and_starts_from_new_eof() {
        let path = temp_file("truncate");
        let mut reader = TurnStatusReader::new(path.clone());
        append(
            &path,
            r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"x"}}
"#,
        );
        assert!(reader.poll());
        let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.set_len(0).unwrap();
        assert!(reader.poll());
        assert_eq!(reader.status(), None);
        append(
            &path,
            r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"x"}}
"#,
        );
        assert!(!reader.poll());
        assert_eq!(reader.status(), None);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_turn_that_ends_on_the_usage_limit_is_limited_with_its_reset() {
        let path = temp_file("limit");
        let mut reader = TurnStatusReader::new_from_start(path.clone());
        append(
            &path,
            include_str!("../../tests/fixtures/limit/codex_limit.jsonl"),
        );
        assert!(reader.poll());
        assert_eq!(reader.status(), Some(TurnStatus::Limited));
        let limit = reader.limit().expect("the limit of the turn");
        assert_eq!(limit.resets_at, Some(1_795_201_200));
        assert_eq!(limit.kind.as_deref(), Some("primary"));
        assert_eq!(
            limit
                .at
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            "2026-11-20T14:08:56.445Z"
        );
        append(
            &path,
            r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"turn-2"}}
"#,
        );
        assert!(reader.poll());
        assert_eq!(reader.status(), Some(TurnStatus::Working));
        assert_eq!(reader.limit(), None, "a new turn clears the limit");
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_spend_cap_is_limited_without_a_reset_and_a_full_window_alone_is_not() {
        let path = temp_file("spend-cap");
        let mut reader = TurnStatusReader::new_from_start(path.clone());
        append(
            &path,
            include_str!("../../tests/fixtures/limit/codex_spend_cap.jsonl"),
        );
        assert!(reader.poll());
        assert_eq!(reader.status(), Some(TurnStatus::Limited));
        let limit = reader.limit().expect("limit");
        assert_eq!(limit.resets_at, None);
        assert_eq!(
            limit.kind.as_deref(),
            Some("workspace_member_usage_limit_reached")
        );
        fs::remove_file(path).unwrap();
        let path = temp_file("full-window");
        let mut reader = TurnStatusReader::new_from_start(path.clone());
        append(
            &path,
            r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"t"}}
{"type":"event_msg","payload":{"type":"token_count","rate_limits":{"primary":{"used_percent":100.0,"resets_at":1795201200},"rate_limit_reached_type":null}}}
{"type":"event_msg","payload":{"type":"task_complete","turn_id":"t"}}
"#,
        );
        assert!(reader.poll());
        assert_eq!(reader.status(), Some(TurnStatus::Completed));
        assert_eq!(reader.limit(), None);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn missing_file_invalidates_visible_status() {
        let path = temp_file("missing");
        let mut reader = TurnStatusReader::new(path.clone());
        append(
            &path,
            r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"x"}}
"#,
        );
        assert!(reader.poll());
        assert_eq!(reader.status(), Some(TurnStatus::Working));
        fs::remove_file(&path).unwrap();
        assert!(reader.poll());
        assert_eq!(reader.status(), None);
    }

    #[test]
    fn deleted_then_restored_file_does_not_replay_old_history() {
        let path = temp_file("restored");
        let mut reader = TurnStatusReader::new(path.clone());
        append(
            &path,
            r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"old"}}
"#,
        );
        assert!(reader.poll());
        assert_eq!(reader.status(), Some(TurnStatus::Working));
        fs::remove_file(&path).unwrap();
        assert!(reader.poll());
        append(
            &path,
            r#"{"type":"event_msg","payload":{"type":"task_complete","turn_id":"old"}}
"#,
        );
        assert!(!reader.poll());
        assert_eq!(reader.status(), None);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn newly_discovered_file_obeys_the_pre_adoption_input_boundary() {
        let path = temp_file("adoption-cutoff");
        append(
            &path,
            r#"{"timestamp":"2026-10-12T10:00:00Z","type":"event_msg","payload":{"type":"task_started","turn_id":"old"}}
{"timestamp":"2026-10-12T10:00:02Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"old"}}
"#,
        );
        let cutoff = "2026-10-12T10:00:01Z".parse().unwrap();
        let mut reader = TurnStatusReader::new_from_start_since(path.clone(), cutoff);
        assert!(!reader.poll());
        assert_eq!(
            reader.status(),
            None,
            "old turn must not finish after interruption/adoption"
        );
        append(
            &path,
            r#"{"timestamp":"2026-10-12T10:00:03Z","type":"event_msg","payload":{"type":"task_started","turn_id":"new"}}
{"timestamp":"2026-10-12T10:00:04Z","type":"event_msg","payload":{"type":"task_complete","turn_id":"new"}}
"#,
        );
        assert!(reader.poll());
        assert_eq!(reader.status(), Some(TurnStatus::Completed));
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn new_from_start_reads_a_synthetic_session_file() {
        let path = temp_file("from-start");
        append(
            &path,
            r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"real"}}
{"type":"event_msg","payload":{"type":"task_complete","turn_id":"real"}}
"#,
        );
        let mut reader = TurnStatusReader::new_from_start(path.clone());
        assert!(reader.poll());
        assert_eq!(reader.status(), Some(TurnStatus::Completed));
        assert_eq!(reader.file(), path.as_path());
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn embedded_event_json_and_partial_utf8_are_not_falsely_parsed() {
        let path = temp_file("utf8");
        let mut reader = TurnStatusReader::new(path.clone());
        append(
            &path,
            r#"{"type":"assistant","text":"{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\",\"turn_id\":\"fake\"}}"}
"#,
        );
        assert!(!reader.poll());
        let line =
            "{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\",\"turn_id\":\"é\"}}\n";
        let split = line.find('é').unwrap() + 1;
        append_bytes(&path, &line.as_bytes()[..split]);
        assert!(!reader.poll());
        append_bytes(&path, &line.as_bytes()[split..]);
        assert!(reader.poll());
        assert_eq!(reader.status(), Some(TurnStatus::Working));
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn oversized_fragment_is_discarded_until_newline() {
        let path = temp_file("oversized");
        let mut reader = TurnStatusReader::new(path.clone());
        let oversized = format!(
            "{{\"type\":\"assistant\",\"text\":\"{}\"}}\n",
            "x".repeat(BUFFER_LIMIT + 1)
        );
        append(&path, &oversized);
        for _ in 0..4 {
            reader.poll();
        }
        append(
            &path,
            r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"after"}}
"#,
        );
        for _ in 0..3 {
            reader.poll();
        }
        assert_eq!(reader.status(), Some(TurnStatus::Working));
        fs::remove_file(path).unwrap();
    }

    fn append_bytes(path: &Path, bytes: &[u8]) {
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap();
        file.write_all(bytes).unwrap();
    }
}
