//! Reads whether a session stopped on a usage limit: the Claude Code transcript records, the reset time they carry and the notices that follow them.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Datelike, Local, NaiveDate, NaiveTime, TimeZone, Utc, Weekday};
use serde_json::Value;

/// How much of the end of a transcript the readers look at; a limit and its notices are the last records of a turn.
pub const TAIL_BYTES: u64 = 64 * 1024;

/// The longest line the watch keeps while it waits for the rest; a longer one is skipped.
const LINE_LIMIT: usize = 4 * 1024 * 1024;

/// A turn that ended on a usage limit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LimitHit {
    /// When the CLI wrote the limit.
    pub at: DateTime<Utc>,
    /// When the limit resets, in UNIX seconds, when the record says.
    pub resets_at: Option<i64>,
    /// The CLI continues the task by itself after the reset.
    pub auto: bool,
    /// The window that is full, such as `five_hour` or `seven_day`.
    pub kind: Option<String>,
    /// The CLI said the limit has reset and waits for the user.
    pub reset_seen: bool,
}

/// What the end of a Claude Code transcript says about a usage limit.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClaudeScan {
    /// The limit that ended the last turn, unless a later turn started.
    pub hit: Option<LimitHit>,
    /// When the main session last showed it runs again after its last limit: the resume notice, an answer or a prompt.
    pub resumed: Option<DateTime<Utc>>,
}

/// True for a text that says a usage limit stopped the turn, such as "You've hit your 5-hour limit · resets 1:10pm".
pub fn is_limit_text(text: &str) -> bool {
    let lower = text.to_lowercase();
    (lower.contains("hit your") && lower.contains("limit")) || lower.contains("usage limit")
}

fn timestamp(record: &Value) -> Option<DateTime<Utc>> {
    record
        .get("timestamp")
        .and_then(Value::as_str)
        .and_then(|text| DateTime::parse_from_rfc3339(text).ok())
        .map(|at| at.with_timezone(&Utc))
}

/// The text of a record: the `content` of a system record, or the text blocks of a message.
fn record_text(record: &Value) -> String {
    if let Some(text) = record.get("content").and_then(Value::as_str) {
        return text.to_string();
    }
    match record.pointer("/message/content") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter_map(|block| block.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn is_limit(record: &Value, text: &str) -> bool {
    if record.get("isApiErrorMessage").and_then(Value::as_bool) != Some(true) {
        return false;
    }
    if record.get("apiError").and_then(Value::as_str) == Some("usage_limit_reached") {
        return true;
    }
    record.get("error").and_then(Value::as_str) == Some("rate_limit") && is_limit_text(text)
}

/// The reset time of a limit record: `quotaLimits.resetsAt`, the epoch after `usage limit reached|`, or the clock time after `resets`.
fn reset_of(record: &Value, text: &str, at: Option<DateTime<Utc>>) -> Option<i64> {
    if let Some(epoch) = record
        .pointer("/quotaLimits/resetsAt")
        .and_then(Value::as_i64)
    {
        return Some(epoch);
    }
    if let Some((_, rest)) = text.split_once('|') {
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        if let Ok(epoch) = digits.parse::<i64>() {
            return Some(epoch);
        }
    }
    reset_from_text(text, at.unwrap_or_else(Utc::now))
}

/// The time in `… resets 1:10pm (Asia/Seoul)`, `… resets Mon 9am` or `… resets Nov 27, 3pm`, read in the local zone, first after `after`.
pub fn reset_from_text(text: &str, after: DateTime<Utc>) -> Option<i64> {
    let lower = text.to_lowercase();
    let start = lower.find("resets ")? + "resets ".len();
    let rest = lower[start..].split(['(', '·', '\n']).next()?.trim();
    let words: Vec<&str> = rest
        .split(|c: char| c.is_whitespace() || c == ',')
        .map(|word| word.trim_matches(|c: char| !c.is_alphanumeric() && c != ':'))
        .filter(|word| !word.is_empty() && *word != "at")
        .collect();
    let clock = clock_of(words.last()?)?;
    let local = after.with_timezone(&Local);
    let at = |date: NaiveDate| Local.from_local_datetime(&date.and_time(clock)).earliest();
    let when = match words.as_slice() {
        [month, day, _] => {
            let month = month_of(month)?;
            let day: u32 = day.parse().ok()?;
            let year = if month < local.month() {
                local.year() + 1
            } else {
                local.year()
            };
            at(NaiveDate::from_ymd_opt(year, month, day)?)?
        }
        [day, _] => {
            let weekday = weekday_of(day)?;
            let today = local.date_naive();
            let ahead = (7 + i64::from(weekday.num_days_from_monday())
                - i64::from(today.weekday().num_days_from_monday()))
                % 7;
            let first = at(today + chrono::Duration::days(ahead))?;
            if first < local {
                at(today + chrono::Duration::days(ahead + 7))?
            } else {
                first
            }
        }
        _ => {
            let today = at(local.date_naive())?;
            if today < local {
                at(local.date_naive().succ_opt()?)?
            } else {
                today
            }
        }
    };
    Some(when.timestamp())
}

fn weekday_of(word: &str) -> Option<Weekday> {
    const DAYS: [(&str, Weekday); 7] = [
        ("mon", Weekday::Mon),
        ("tue", Weekday::Tue),
        ("wed", Weekday::Wed),
        ("thu", Weekday::Thu),
        ("fri", Weekday::Fri),
        ("sat", Weekday::Sat),
        ("sun", Weekday::Sun),
    ];
    let prefix: String = word.chars().take(3).collect();
    DAYS.iter()
        .find(|(name, _)| *name == prefix)
        .map(|(_, day)| *day)
}

fn clock_of(word: &str) -> Option<NaiveTime> {
    let (number, pm) = if let Some(number) = word.strip_suffix("pm") {
        (number, true)
    } else {
        (word.strip_suffix("am")?, false)
    };
    let (hour, minute) = match number.split_once(':') {
        Some((hour, minute)) => (hour.parse::<u32>().ok()?, minute.parse::<u32>().ok()?),
        None => (number.parse::<u32>().ok()?, 0),
    };
    if !(1..=12).contains(&hour) {
        return None;
    }
    let hour = match (hour, pm) {
        (12, false) => 0,
        (12, true) => 12,
        (hour, true) => hour + 12,
        (hour, false) => hour,
    };
    NaiveTime::from_hms_opt(hour, minute, 0)
}

fn month_of(word: &str) -> Option<u32> {
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let prefix: String = word.chars().take(3).collect();
    MONTHS
        .iter()
        .position(|month| *month == prefix)
        .map(|index| index as u32 + 1)
}

/// Reads the records of the main session in order and keeps what the last limit and its notices say.
pub fn scan_claude<'a>(lines: impl IntoIterator<Item = &'a str>) -> ClaudeScan {
    let mut scan = ClaudeScan::default();
    for line in lines {
        scan.feed(line);
    }
    scan
}

impl ClaudeScan {
    /// Applies one transcript line.
    pub fn feed(&mut self, line: &str) {
        let Ok(record) = serde_json::from_str::<Value>(line) else {
            return;
        };
        if record.get("isSidechain").and_then(Value::as_bool) == Some(true) {
            return;
        }
        let at = timestamp(&record);
        let text = record_text(&record);
        match record.get("type").and_then(Value::as_str) {
            Some("assistant") if is_limit(&record, &text) => {
                self.hit = Some(LimitHit {
                    at: at.unwrap_or(DateTime::UNIX_EPOCH),
                    resets_at: reset_of(&record, &text, at),
                    auto: false,
                    kind: record
                        .pointer("/quotaLimits/rateLimitType")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                    reset_seen: false,
                });
                self.resumed = None;
            }
            Some("assistant") => self.runs_again(at),
            Some("user") if starts_turn(&record) => self.runs_again(at),
            Some("system") => notice(self, &text.to_lowercase(), at),
            _ => {}
        }
    }

    /// A record of the main turn: it clears the last limit and, after one, says when the session ran again.
    fn runs_again(&mut self, at: Option<DateTime<Utc>>) {
        if self.hit.take().is_some() || self.resumed.is_some() {
            self.resumed = at.or(self.resumed).or(Some(DateTime::UNIX_EPOCH));
        }
    }
}

/// A user record that reaches the model: not a meta record and not a queued entry that only the transcript keeps.
fn starts_turn(record: &Value) -> bool {
    let flag = |key: &str| record.get(key).and_then(Value::as_bool) == Some(true);
    !flag("isMeta") && !flag("queueTranscriptOnly")
}

/// Applies one notice of the CLI to the last limit.
fn notice(scan: &mut ClaudeScan, text: &str, at: Option<DateTime<Utc>>) {
    if !text.contains("limit") && !text.contains("automatic continue") {
        return;
    }
    let resumed = (text.contains("limit reset") && text.contains("continuing"))
        || (text.contains("available again") && text.contains("continuing"));
    if resumed {
        scan.runs_again(at);
        return;
    }
    let Some(hit) = scan.hit.as_mut() else {
        return;
    };
    if text.contains("limit has reset") {
        hit.reset_seen = true;
        hit.auto = false;
    } else if text.contains("automatic continue")
        && ["turned off", "cancelled", "stopped", "did not run"]
            .iter()
            .any(|word| text.contains(word))
    {
        hit.auto = false;
    } else if text.contains("continue automatically") || text.contains("continuing automatically") {
        hit.auto = true;
    }
}

/// The last `bytes` of a file as text, without the first line when it was cut.
pub fn read_tail(path: &Path, bytes: u64) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let start = len.saturating_sub(bytes);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut buffer = Vec::with_capacity((len - start) as usize);
    file.read_to_end(&mut buffer).ok()?;
    let text = String::from_utf8_lossy(&buffer).into_owned();
    if start == 0 {
        return Some(text);
    }
    Some(
        text.split_once('\n')
            .map(|(_, rest)| rest.to_string())
            .unwrap_or_default(),
    )
}

/// What the end of the transcript at `path` says about a usage limit.
pub fn scan_claude_file(path: &Path) -> ClaudeScan {
    read_tail(path, TAIL_BYTES)
        .map(|text| scan_claude(text.lines()))
        .unwrap_or_default()
}

/// Follows one transcript for the screen: the last 64 KiB once, then only the bytes appended since the last read.
#[derive(Clone, Debug, Default)]
pub struct ClaudeWatch {
    file: Option<PathBuf>,
    identity: Option<(u64, u64)>,
    offset: u64,
    partial: Vec<u8>,
    skipping: bool,
    scan: ClaudeScan,
    read: u64,
}

impl ClaudeWatch {
    /// Reads what `file` gained since the last call, or its tail again when it is another, shorter or much longer file; returns true when the scan changed.
    pub fn poll(&mut self, file: &Path) -> bool {
        let before = self.scan.clone();
        let Ok(meta) = std::fs::metadata(file) else {
            *self = ClaudeWatch {
                file: Some(file.to_path_buf()),
                read: self.read,
                ..ClaudeWatch::default()
            };
            return self.scan != before;
        };
        let identity = (meta.dev(), meta.ino());
        let len = meta.len();
        let fresh = self.file.as_deref() != Some(file)
            || self.identity != Some(identity)
            || len < self.offset
            || len - self.offset > TAIL_BYTES;
        if fresh {
            *self = ClaudeWatch {
                file: Some(file.to_path_buf()),
                identity: Some(identity),
                offset: len.saturating_sub(TAIL_BYTES),
                skipping: len > TAIL_BYTES,
                read: self.read,
                ..ClaudeWatch::default()
            };
        }
        if len > self.offset {
            self.read_to(file, len);
        }
        self.scan != before
    }

    fn read_to(&mut self, file: &Path, len: u64) {
        let Ok(mut handle) = File::open(file) else {
            return;
        };
        if handle.seek(SeekFrom::Start(self.offset)).is_err() {
            return;
        }
        let mut bytes = Vec::with_capacity((len - self.offset) as usize);
        let Ok(count) = handle.take(len - self.offset).read_to_end(&mut bytes) else {
            return;
        };
        self.offset += count as u64;
        self.read += count as u64;
        self.partial.extend_from_slice(&bytes);
        while let Some(end) = self.partial.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = self.partial.drain(..=end).collect();
            if !std::mem::take(&mut self.skipping) {
                self.scan.feed(&String::from_utf8_lossy(&line[..end]));
            }
        }
        if self.partial.len() > LINE_LIMIT {
            self.partial.clear();
            self.skipping = true;
        }
    }

    /// The last scan.
    pub fn scan(&self) -> &ClaudeScan {
        &self.scan
    }

    /// How many bytes of the file the watch has read.
    #[cfg(test)]
    fn read_bytes(&self) -> u64 {
        self.read
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMIT: &str = include_str!("../../tests/fixtures/limit/claude_limit.jsonl");
    const TEXT_ONLY: &str = include_str!("../../tests/fixtures/limit/claude_limit_text_only.jsonl");
    const RESUMED: &str = include_str!("../../tests/fixtures/limit/claude_auto_resumed.jsonl");

    fn utc(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text)
            .expect("time")
            .with_timezone(&Utc)
    }

    #[test]
    fn a_limit_record_gives_its_reset_time_window_and_auto_continue() {
        let scan = scan_claude(LIMIT.lines());
        let hit = scan.hit.expect("the turn ended on a limit");
        assert_eq!(hit.resets_at, Some(1_795_493_400));
        assert_eq!(hit.kind.as_deref(), Some("five_hour"));
        assert!(
            hit.auto,
            "the notice after the limit says it continues by itself"
        );
        assert!(!hit.reset_seen);
        assert_eq!(hit.at, utc("2026-11-23T23:46:29.008Z"));
        assert_eq!(scan.resumed, None);
    }

    #[test]
    fn a_new_prompt_after_the_limit_clears_it() {
        let mut text = LIMIT.to_string();
        text.push_str(r#"{"type":"user","isSidechain":false,"timestamp":"2026-11-24T04:20:00.000Z","message":{"role":"user","content":"Go on."}}"#);
        text.push('\n');
        let scan = scan_claude(text.lines());
        assert_eq!(scan.hit, None);
        assert_eq!(scan.resumed, Some(utc("2026-11-24T04:20:00.000Z")));
        let mut meta = LIMIT.to_string();
        meta.push_str(r#"{"type":"user","isMeta":true,"isSidechain":false,"timestamp":"2026-11-24T00:00:00.000Z","message":{"role":"user","content":"local command"}}"#);
        assert!(
            scan_claude(meta.lines()).hit.is_some(),
            "a meta record is not a turn"
        );
        let mut queued = LIMIT.to_string();
        queued.push_str(r#"{"type":"user","isSidechain":false,"promptSource":"system","queueTranscriptOnly":true,"origin":{"kind":"task-notification"},"timestamp":"2026-11-23T23:48:42.000Z","message":{"role":"user","content":"a background task finished"}}"#);
        assert!(
            scan_claude(queued.lines()).hit.is_some(),
            "a queued entry that only the transcript keeps is not a turn"
        );
        let mut side = LIMIT.to_string();
        side.push_str(r#"{"type":"assistant","isSidechain":true,"timestamp":"2026-11-24T00:00:00.000Z","message":{"role":"assistant","content":[{"type":"text","text":"sub"}]}}"#);
        assert!(
            scan_claude(side.lines()).hit.is_some(),
            "a subagent is not the main turn"
        );
    }

    #[test]
    fn the_auto_continue_notice_resumes_the_turn() {
        let scan = scan_claude(RESUMED.lines());
        assert_eq!(scan.hit, None);
        assert_eq!(scan.resumed, Some(utc("2026-11-24T04:12:31.000Z")));
    }

    #[test]
    fn notices_turn_auto_continue_off_or_say_the_limit_reset() {
        let mut off = LIMIT.to_string();
        off.push_str(r#"{"type":"system","subtype":"informational","level":"warning","isSidechain":false,"timestamp":"2026-11-23T23:50:00.000Z","content":"Automatic continue was turned off · this task will not resume on its own"}"#);
        assert!(!scan_claude(off.lines()).hit.expect("limit").auto);
        let mut stale = LIMIT.to_string();
        stale.push_str(r#"{"type":"system","subtype":"informational","level":"notice","isSidechain":false,"timestamp":"2026-11-24T04:30:00.000Z","content":"Usage limit has reset · Press enter to continue"}"#);
        let hit = scan_claude(stale.lines()).hit.expect("limit");
        assert!(hit.reset_seen && !hit.auto);
    }

    #[test]
    fn an_older_record_without_quota_limits_reads_the_reset_from_its_text() {
        let hit = scan_claude(TEXT_ONLY.lines()).hit.expect("limit");
        let at = Local
            .timestamp_opt(hit.resets_at.expect("a reset time"), 0)
            .single()
            .expect("local time");
        assert_eq!((at.format("%H:%M").to_string()), "13:10");
        assert!(hit.resets_at.expect("reset") > hit.at.timestamp());
        assert_eq!(hit.kind, None);
        let old = r#"{"type":"assistant","isApiErrorMessage":true,"error":"rate_limit","timestamp":"2026-11-23T23:46:29.008Z","message":{"model":"<synthetic>","content":[{"type":"text","text":"Claude AI usage limit reached|1795493400"}]}}"#;
        assert_eq!(
            scan_claude([old]).hit.and_then(|hit| hit.resets_at),
            Some(1_795_493_400)
        );
    }

    #[test]
    fn a_reset_clock_takes_trailing_punctuation_and_a_weekday() {
        let after = Local
            .with_ymd_and_hms(2026, 11, 24, 8, 46, 0)
            .single()
            .expect("a Tuesday")
            .with_timezone(&Utc);
        let read = |text: &str| {
            reset_from_text(text, after).map(|at| {
                Local
                    .timestamp_opt(at, 0)
                    .single()
                    .expect("time")
                    .format("%a %m-%d %H:%M")
                    .to_string()
            })
        };
        assert_eq!(
            read("Limit reached, resets 5pm.").as_deref(),
            Some("Tue 11-24 17:00")
        );
        assert_eq!(read("resets 1:10pm).").as_deref(), Some("Tue 11-24 13:10"));
        assert_eq!(read("resets Mon 9am").as_deref(), Some("Mon 11-30 09:00"));
        assert_eq!(read("resets Tue 8am").as_deref(), Some("Tue 12-01 08:00"));
        assert_eq!(
            read("resets Tuesday 9am").as_deref(),
            Some("Tue 11-24 09:00")
        );
    }

    #[test]
    fn the_watch_reads_only_what_was_appended() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("t.jsonl");
        std::fs::write(&path, LIMIT).expect("file");
        let mut watch = ClaudeWatch::default();
        assert!(watch.poll(&path));
        let first = watch.read_bytes();
        assert_eq!(first, LIMIT.len() as u64);
        let line = r#"{"type":"system","subtype":"turn_duration","isSidechain":false,"timestamp":"2026-11-23T23:47:00.000Z"}"#;
        let half = line.len() / 2;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .expect("open");
        std::io::Write::write_all(&mut file, &line.as_bytes()[..half]).expect("half");
        watch.poll(&path);
        std::io::Write::write_all(&mut file, format!("{}\n", &line[half..]).as_bytes())
            .expect("rest");
        watch.poll(&path);
        assert_eq!(
            watch.read_bytes() - first,
            line.len() as u64 + 1,
            "only the appended bytes are read"
        );
        assert!(watch.scan().hit.is_some(), "the cut line joins its rest");
        let next = r#"{"type":"user","isSidechain":false,"timestamp":"2026-11-24T05:00:00.000Z","message":{"role":"user","content":"next"}}"#;
        std::io::Write::write_all(&mut file, format!("{next}\n").as_bytes()).expect("next");
        assert!(watch.poll(&path));
        assert_eq!(watch.scan().hit, None);
        std::fs::write(&path, LIMIT).expect("rewritten");
        assert!(
            watch.poll(&path),
            "a shorter file is read again from its tail"
        );
        assert!(watch.scan().hit.is_some());
    }

    #[test]
    fn a_reset_clock_is_the_next_one_after_the_record() {
        let after = Local
            .with_ymd_and_hms(2026, 11, 24, 8, 46, 0)
            .single()
            .expect("time")
            .with_timezone(&Utc);
        let read = |text: &str| {
            reset_from_text(text, after).map(|at| {
                Local
                    .timestamp_opt(at, 0)
                    .single()
                    .expect("time")
                    .format("%m-%d %H:%M")
                    .to_string()
            })
        };
        assert_eq!(
            read("resets 1:10pm (Asia/Seoul)").as_deref(),
            Some("11-24 13:10")
        );
        assert_eq!(
            read("resets 12pm (Asia/Seoul)").as_deref(),
            Some("11-24 12:00")
        );
        assert_eq!(read("resets 8am").as_deref(), Some("11-25 08:00"));
        assert_eq!(read("resets 12am").as_deref(), Some("11-25 00:00"));
        assert_eq!(read("resets Nov 27, 3pm").as_deref(), Some("11-27 15:00"));
        assert_eq!(read("You've hit the retry limit"), None);
        assert_eq!(read("resets soon"), None);
    }

    #[test]
    fn the_tail_drops_the_cut_line_and_the_watch_reads_only_after_a_change() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("t.jsonl");
        let long = format!("{{\"type\":\"user\",\"x\":\"{}\"}}\n", "y".repeat(200));
        std::fs::write(&path, format!("{long}{LIMIT}")).expect("file");
        let tail = read_tail(&path, LIMIT.len() as u64 + 10).expect("tail");
        assert_eq!(tail, LIMIT);
        let mut watch = ClaudeWatch::default();
        assert!(watch.poll(&path));
        assert!(watch.scan().hit.is_some());
        assert!(!watch.poll(&path), "an unchanged file is not read again");
        let mut more = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .expect("open");
        std::io::Write::write_all(&mut more, br#"{"type":"user","isSidechain":false,"timestamp":"2026-11-24T05:00:00.000Z","message":{"role":"user","content":"next"}}
"#)
        .expect("append");
        assert!(watch.poll(&path));
        assert_eq!(watch.scan().hit, None);
        assert!(!ClaudeWatch::default().poll(&dir.path().join("missing.jsonl")));
    }
}
