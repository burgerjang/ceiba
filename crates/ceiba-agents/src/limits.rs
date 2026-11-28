//! Usage readings shared by both CLIs: the failure kinds, the footer rows, the cache and the bounded child runner.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use ceiba_core::accounts::{Account, DEFAULT_ACCOUNT};
use ceiba_core::Agent;
use serde_json::Value;

use crate::claude::limits::{ClaudeLimits, ClaudeReading, KeychainFallback};
use crate::codex::limits::CodexLimits;

/// The source contract of the cached rows; a cache written under another contract is not reused.
const QUOTA_CACHE_SOURCE: &str = "app-server-rate-limits-v4-visible-slots";

/// The most bytes a bounded child may print on stdout before the reading is refused.
pub(crate) const MAX_OUTPUT: usize = 64 * 1024;

/// What a person can do about a failed reading, which is what the footer tells them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    /// The login is missing, expired, or refused: signing in again fixes it.
    SignIn,
    /// The network, the provider, or its CLI did not answer this time: the next refresh retries.
    Temporary,
    /// The provider's own request limit answered: the next refresh retries after a backoff.
    RateLimited,
    /// This login cannot report usage at all, so there is nothing to do.
    Unsupported,
    /// The provider's CLI is not on this machine; it is cached under the name `unsupported`.
    #[serde(rename(serialize = "unsupported"))]
    NotInstalled,
    /// The provider answered in a shape this build does not understand.
    Unreadable,
    /// Ceiba itself failed.
    Internal,
}

/// A failed reading: what kind of failure, and the cause the accounts screen shows.
#[derive(Debug, Clone, PartialEq)]
pub struct ProbeError {
    pub kind: FailureKind,
    pub detail: String,
}

impl ProbeError {
    pub fn new(kind: FailureKind, detail: impl Into<String>) -> Self {
        Self {
            kind,
            detail: detail.into(),
        }
    }
}

impl std::fmt::Display for ProbeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.detail)
    }
}

/// An unclassified failure is Ceiba's own, so a probe that forgot to say why reads as a bug.
impl From<String> for ProbeError {
    fn from(detail: String) -> Self {
        Self::new(FailureKind::Internal, detail)
    }
}

impl From<&str> for ProbeError {
    fn from(detail: &str) -> Self {
        Self::new(FailureKind::Internal, detail)
    }
}

/// The account a provider reports for one credential home.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountIdentity {
    pub fingerprint: String,
    pub email: String,
    pub workspace: String,
    /// The organization type the provider reports, or `unknown`.
    pub plan: String,
}

/// One account window for the footer, as values rather than a rendered line.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct QuotaRow {
    /// `claude 5h`, `codex weekly`: what the row is about.
    pub label: String,
    /// Which CLI the row is about.
    #[serde(default = "default_row_agent")]
    pub agent: Agent,
    /// The login the reading is for; empty on a row from a cache written before accounts existed.
    #[serde(default)]
    pub account: String,
    /// Percent USED; `None` means no window was reported, so no gauge is drawn.
    pub used_percent: Option<f64>,
    /// The figure behind the percentage, or the reason there is none.
    pub detail: String,
    /// When the window rolls over, already shortened for display.
    pub resets: Option<String>,
    /// When the window rolls over, as UNIX epoch seconds; `None` on a row from an older cache.
    #[serde(default)]
    pub resets_at: Option<i64>,
    /// The provider's own id for the login, which alone tells two logins on one account apart.
    #[serde(default)]
    pub identity: Option<String>,
    /// Set when there is no reading because the probe failed; `detail` then holds the cause.
    #[serde(default)]
    pub failure: Option<FailureKind>,
    /// This row is a spending cap rather than an included-usage window.
    #[serde(default)]
    pub spend_cap: bool,
    /// The provider refused ordinary usage for this account.
    #[serde(default)]
    pub blocked: bool,
    /// The organization type behind a Claude row, as the provider reports it.
    #[serde(default)]
    pub plan: Option<String>,
}

/// The CLI of a row from a cache written before rows named one; such a row is only shown.
pub(crate) fn default_row_agent() -> Agent {
    Agent::Claude
}

impl Default for QuotaRow {
    fn default() -> Self {
        Self {
            label: String::new(),
            agent: default_row_agent(),
            account: String::new(),
            used_percent: None,
            detail: String::new(),
            resets: None,
            resets_at: None,
            identity: None,
            failure: None,
            spend_cap: false,
            blocked: false,
            plan: None,
        }
    }
}

impl QuotaRow {
    /// A row that explains a failed reading instead of implying a full one.
    pub(crate) fn reason(label: &str, why: &ProbeError) -> Self {
        Self {
            label: label.to_string(),
            detail: why.detail.clone(),
            failure: Some(why.kind),
            ..Self::default()
        }
    }

    /// A row for a probe that answered but had no window to report, which is not a failure.
    pub(crate) fn note(label: &str, text: &str) -> Self {
        Self {
            label: label.to_string(),
            detail: text.to_string(),
            ..Self::default()
        }
    }

    /// True when this row carries a number the footer can gauge.
    pub fn has_gauge(&self) -> bool {
        self.used_percent.is_some()
    }
}

/// Fill note-only rows from the same login's cache, and keep explicit failures.
pub fn merge_with_last_good(fresh: &[QuotaRow], stored: &[QuotaRow]) -> (Vec<QuotaRow>, bool) {
    let mut used_cache = false;
    let mut rows = Vec::new();
    for row in fresh {
        if row.has_gauge() || row.failure.is_some() {
            rows.push(row.clone());
            continue;
        }
        // Only the same login's own older reading may stand in, never another login of the same CLI.
        let fallback: Vec<_> = stored
            .iter()
            .filter(|old| old.has_gauge() && old.agent == row.agent && stands_in_for(old, row))
            .cloned()
            .collect();
        if fallback.is_empty() {
            rows.push(row.clone());
        } else {
            used_cache = true;
            rows.extend(fallback);
        }
    }
    (rows, used_cache)
}

/// The last reading on disk, stamped with the build that wrote it so another build does not read it.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct QuotaCache {
    written_at: i64,
    rows: Vec<QuotaRow>,
    #[serde(default)]
    build: String,
    #[serde(default)]
    source: String,
}

/// The cache file: `<data root>/limits-cache.json`.
fn quota_cache_path(root: &Path) -> PathBuf {
    root.join("limits-cache.json")
}

/// Store a reading stamped with `build`; a failed row is stored too, so an old number cannot outlive a failure.
pub fn save_quota_cache(root: &Path, rows: &[QuotaRow], build: &str) {
    // A note-only reading would replace the last good one with nothing, so it is not stored.
    if rows.is_empty()
        || !rows
            .iter()
            .any(|row| row.has_gauge() || row.failure.is_some())
    {
        return;
    }
    let stored = load_quota_cache(root, build);
    let (stored_rows, stored_at) = stored
        .as_ref()
        .map_or((&[][..], None), |(rows, at)| (rows.as_slice(), Some(*at)));
    let (rows, used_cache) = merge_with_last_good(rows, stored_rows);
    let now = chrono::Utc::now().timestamp();
    let cache = QuotaCache {
        written_at: if used_cache {
            stored_at.map_or(now, |at| at.timestamp())
        } else {
            now
        },
        rows,
        build: build.to_string(),
        source: QUOTA_CACHE_SOURCE.to_string(),
    };
    let Ok(body) = serde_json::to_vec(&cache) else {
        return;
    };
    let _ = ceiba_core::private::write_atomic(&quota_cache_path(root), &body);
}

/// The stored reading and when it was taken, or `None` when there is none this `build` can read.
pub fn load_quota_cache(
    root: &Path,
    build: &str,
) -> Option<(Vec<QuotaRow>, chrono::DateTime<chrono::Utc>)> {
    let body = std::fs::read(quota_cache_path(root)).ok()?;
    let mut cache: QuotaCache = serde_json::from_slice(&body).ok()?;
    if cache.rows.is_empty() || cache.build != build || cache.source != QUOTA_CACHE_SOURCE {
        return None;
    }
    cache.rows.retain(|row| row.agent != Agent::Codex);
    if cache.rows.is_empty() {
        return None;
    }
    let at = chrono::DateTime::from_timestamp(cache.written_at, 0)?;
    Some((cache.rows, at))
}

/// When some pane last asked, whatever build it was; this keeps several panes off one account's request budget.
pub fn quota_cache_taken_at(root: &Path) -> Option<chrono::DateTime<chrono::Utc>> {
    let body = std::fs::read(quota_cache_path(root)).ok()?;
    let cache: QuotaCache = serde_json::from_slice(&body).ok()?;
    chrono::DateTime::from_timestamp(cache.written_at, 0)
}

/// A reset epoch as a clock for windows that roll over within a day, else as a date.
pub(crate) fn epoch_label(epoch: i64, clock: bool) -> Option<String> {
    use chrono::TimeZone;
    let when = chrono::Local.timestamp_opt(epoch, 0).single()?;
    Some(
        when.format(if clock { "%H:%M" } else { "%m-%d" })
            .to_string(),
    )
}

/// A reset epoch as month, day and clock.
pub(crate) fn epoch_label_date_time(epoch: i64) -> Option<String> {
    use chrono::TimeZone;
    let when = chrono::Local.timestamp_opt(epoch, 0).single()?;
    Some(when.format("%m-%d %H:%M").to_string())
}

/// A reset time as UNIX epoch seconds, from an integer, a float or an RFC 3339 string.
pub(crate) fn parse_epoch(v: &Value) -> Option<i64> {
    if let Some(n) = v.as_i64() {
        return Some(n);
    }
    if let Some(f) = v.as_f64() {
        return Some(f as i64);
    }
    let s = v.as_str()?;
    chrono::DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|dt| dt.timestamp())
}

/// A number written either as a JSON number or as a JSON string.
pub(crate) fn parse_number(v: &Value) -> Option<f64> {
    v.as_f64().or_else(|| v.as_str()?.trim().parse().ok())
}

/// Both CLIs, each either a reading or the reason there is none.
#[derive(Debug, Clone)]
pub struct Limits {
    pub claude: Result<ClaudeLimits, ProbeError>,
    pub codex: Result<CodexLimits, ProbeError>,
}

impl Limits {
    /// True when at least one CLI produced a displayable number.
    pub fn has_any(&self) -> bool {
        self.claude.as_ref().is_ok_and(ClaudeLimits::has_any)
            || self.codex.as_ref().is_ok_and(CodexLimits::has_any)
    }

    /// Whether the account API refused a request for asking too often.
    pub fn network_rate_limited(&self) -> bool {
        self.claude
            .as_ref()
            .err()
            .is_some_and(|error| error.kind == FailureKind::RateLimited)
    }

    /// One row per account window; `used_percent` is `None` when no window was reported.
    pub fn quota_rows(&self) -> Vec<QuotaRow> {
        let mut out = crate::claude::limits::rows(&self.claude);
        tag_rows(&mut out, 0, Agent::Claude);
        let mark = out.len();
        out.extend(crate::codex::limits::rows(&self.codex));
        tag_rows(&mut out, mark, Agent::Codex);
        out
    }

    /// One row per CLI: the line to show, and whether that CLI produced a number.
    pub fn summary_rows(&self) -> Vec<(String, bool)> {
        self.summary_lines()
            .into_iter()
            .zip([
                self.claude.as_ref().is_ok_and(ClaudeLimits::has_any),
                self.codex.as_ref().is_ok_and(CodexLimits::has_any),
            ])
            .collect()
    }

    /// One short line per CLI for the screen, value or reason.
    pub fn summary_lines(&self) -> Vec<String> {
        vec![
            crate::claude::limits::summary_line(&self.claude),
            crate::codex::limits::summary_line(&self.codex),
        ]
    }
}

/// A number with fewer decimals as it grows, and no trailing zeros.
pub fn compact_decimal(value: f64) -> String {
    let precision = if value >= 1000.0 {
        0
    } else if value >= 10.0 {
        1
    } else {
        2
    };
    let mut text = format!("{value:.precision$}");
    if text.contains('.') {
        while text.ends_with('0') {
            text.pop();
        }
        if text.ends_with('.') {
            text.pop();
        }
    }
    text
}

/// The order CLIs appear in, fixed here rather than taken from the order accounts were stored in.
pub const PROVIDER_ORDER: [Agent; 2] = [Agent::Codex, Agent::Claude];

/// Put rows in CLI order, and within a CLI put the login a new session would take first.
pub fn order_for_display(rows: &mut [QuotaRow], in_use: impl Fn(Agent) -> String) {
    let rank = |agent: Agent| {
        PROVIDER_ORDER
            .iter()
            .position(|a| *a == agent)
            .unwrap_or(PROVIDER_ORDER.len())
    };
    rows.sort_by_key(|row| {
        let current = in_use(row.agent);
        // A row with no account name predates accounts, so it sorts with the login in use.
        let elsewhere = !row.account.is_empty() && row.account != current;
        (rank(row.agent), u8::from(elsewhere), row.account.clone())
    });
}

/// What is left of a row's label once the CLI's own name, its first word, is taken out.
pub fn label_without_provider(row: &QuotaRow) -> &str {
    let provider = row.agent.as_str();
    match row.label.strip_prefix(provider) {
        Some(rest) => rest.trim_start(),
        None => row.label.as_str(),
    }
}

/// Whether `old` is the same login's earlier reading; a nameless old row speaks for the default login only.
fn stands_in_for(old: &QuotaRow, fresh: &QuotaRow) -> bool {
    if fresh.agent == Agent::Codex {
        return false;
    }
    old.account == fresh.account || (old.account.is_empty() && fresh.account == DEFAULT_ACCOUNT)
}

/// Whether any row was refused for asking too often; only Claude is read over the network.
pub fn rows_are_rate_limited(rows: &[QuotaRow]) -> bool {
    rows.iter()
        .filter(|row| row.agent == Agent::Claude)
        .filter(|row| row.used_percent.is_none())
        .any(|row| row.failure == Some(FailureKind::RateLimited))
}

/// Stamp a CLI onto the rows a section just produced.
fn tag_rows(rows: &mut [QuotaRow], from: usize, agent: Agent) {
    for row in rows.iter_mut().skip(from) {
        row.agent = agent;
    }
}

/// The usage reading for one login, read only where that login keeps its own state.
pub fn account_quota_rows(account: &Account, fallback_home: &Path) -> Vec<QuotaRow> {
    account_quota_rows_with(
        account,
        fallback_home,
        crate::claude::limits::claude_reading_in,
    )
}

pub(crate) fn account_quota_rows_with(
    account: &Account,
    fallback_home: &Path,
    claude_reading: impl FnOnce(&Path, KeychainFallback) -> ClaudeReading,
) -> Vec<QuotaRow> {
    use ceiba_core::accounts::Slot;
    const SKIPPED: &str = "not probed";
    let mut limits = Limits {
        claude: Err(SKIPPED.into()),
        codex: Err(SKIPPED.into()),
    };
    let mut profile = None;
    match (&account.slot, account.provider) {
        (Slot::Inherited, Agent::Claude) => {
            let reading = claude_reading(&fallback_home.join(".claude"), KeychainFallback::Allow);
            limits.claude = reading.limits;
            profile = reading.profile;
        }
        (Slot::Inherited, Agent::Codex) => {
            limits.codex = crate::codex::limits::codex_limits(fallback_home);
        }
        // `CLAUDE_CONFIG_DIR` replaces `~/.claude`, so the slot is that directory itself.
        (Slot::Isolated { path }, Agent::Claude) => {
            let reading = claude_reading(path, KeychainFallback::Refuse);
            limits.claude = reading.limits;
            profile = reading.profile;
        }
        (Slot::Isolated { path }, Agent::Codex) => {
            limits.codex = crate::codex::limits::codex_limits_in(path);
        }
    }
    let identity = limits
        .codex
        .as_ref()
        .ok()
        .and_then(|c| c.user.clone())
        .or_else(|| profile.as_ref().map(|p| p.fingerprint.clone()));
    let plan = profile.map(|p| p.plan);
    let mut rows = limits.quota_rows();
    rows.retain(|row| row.agent == account.provider);
    for row in &mut rows {
        row.account.clone_from(&account.name);
        row.identity.clone_from(&identity);
        row.plan.clone_from(&plan);
    }
    rows
}

/// Say so when two accounts turn out to be one login; every figure stays visible.
pub fn mark_shared_logins(rows: &mut [QuotaRow]) {
    let mut owner: Vec<(Agent, String, String)> = Vec::new();
    // Claude rows are compared where they are drawn, by subscription rather than by login.
    for row in rows.iter_mut().filter(|row| row.agent != Agent::Claude) {
        let Some(identity) = row.identity.clone() else {
            continue;
        };
        match owner
            .iter()
            .find(|(agent, id, _)| *agent == row.agent && *id == identity)
        {
            Some((_, _, first)) if *first != row.account => {
                row.detail = format!("same login as {first}");
            }
            Some(_) => {}
            None => owner.push((row.agent, identity, row.account.clone())),
        }
    }
}

/// Read both CLIs of the machine's own login at the same time, so a slow one does not hold up the other.
pub fn fetch(home: &Path) -> Limits {
    fetch_parallel(
        || crate::claude::limits::claude_limits(home),
        || crate::codex::limits::codex_limits(home),
    )
}

fn fetch_parallel<C, D>(claude: C, codex: D) -> Limits
where
    C: FnOnce() -> Result<ClaudeLimits, ProbeError> + Send,
    D: FnOnce() -> Result<CodexLimits, ProbeError> + Send,
{
    std::thread::scope(|scope| {
        let claude = scope.spawn(claude);
        let codex = scope.spawn(codex);
        Limits {
            claude: claude
                .join()
                .unwrap_or_else(|_| Err("Claude limits probe panicked".into())),
            codex: codex
                .join()
                .unwrap_or_else(|_| Err("Codex limits probe panicked".into())),
        }
    })
}

/// A missing CLI of a provider reads as not installed; any other missing program as unsupported.
pub(crate) fn spawn_error(label: &str, e: &std::io::Error) -> ProbeError {
    let provider_cli = [Agent::Codex, Agent::Claude]
        .iter()
        .any(|agent| agent.program() == label);
    let kind = match e.kind() {
        std::io::ErrorKind::NotFound if provider_cli => FailureKind::NotInstalled,
        std::io::ErrorKind::NotFound => FailureKind::Unsupported,
        _ => FailureKind::Internal,
    };
    ProbeError::new(kind, format!("cannot start {label}: {e}"))
}

/// Run a probe to completion with `/dev/null` on stdin, so it can never write to the user's terminal.
pub(crate) fn probe_output(command: &mut Command) -> std::io::Result<Output> {
    command.stdin(Stdio::null()).output()
}

fn temporary() -> ProbeError {
    ProbeError::new(
        FailureKind::Temporary,
        "account check timed out or could not connect; retry",
    )
}

fn unreadable() -> ProbeError {
    ProbeError::new(
        FailureKind::Unreadable,
        "account check output was too large",
    )
}

/// Run `command` in its own process group with `input` on stdin, bounded by `deadline` and by `MAX_OUTPUT`.
#[cfg(unix)]
pub(crate) fn run(
    command: &mut Command,
    input: &[u8],
    deadline: Instant,
) -> Result<Output, ProbeError> {
    use std::os::fd::AsRawFd;
    use std::os::unix::process::CommandExt;
    struct Child(std::process::Child);
    impl Drop for Child {
        fn drop(&mut self) {
            if let Ok(group) = libc::pid_t::try_from(self.0.id()) {
                // SAFETY: the group id is the child's own pid, and SIGKILL to a gone group is harmless.
                unsafe {
                    libc::killpg(group, libc::SIGKILL);
                }
            }
            let _ = self.0.wait();
        }
    }
    fn nonblocking(fd: libc::c_int) -> Result<(), ProbeError> {
        // SAFETY: `fd` is a pipe this function owns for the whole call.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        // SAFETY: as above.
        if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
            return Err(temporary());
        }
        Ok(())
    }
    fn drain(reader: &mut impl Read, capture: Option<&mut Vec<u8>>) -> Result<bool, ProbeError> {
        let mut capture = capture;
        let mut chunk = [0; 8192];
        for _ in 0..8 {
            match reader.read(&mut chunk) {
                Ok(0) => return Ok(true),
                Ok(n) => {
                    if let Some(bytes) = &mut capture {
                        if bytes.len() + n > MAX_OUTPUT {
                            return Err(unreadable());
                        }
                        bytes.extend_from_slice(&chunk[..n]);
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => return Ok(false),
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => return Err(temporary()),
            }
        }
        Ok(false)
    }
    if Instant::now() >= deadline {
        return Err(temporary());
    }
    let mut child = Child(
        command
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|_| temporary())?,
    );
    let mut stdin = Some(child.0.stdin.take().ok_or_else(temporary)?);
    let mut stdout = child.0.stdout.take().ok_or_else(temporary)?;
    let mut stderr = child.0.stderr.take().ok_or_else(temporary)?;
    if let Some(pipe) = stdin.as_ref() {
        nonblocking(pipe.as_raw_fd())?;
    }
    nonblocking(stdout.as_raw_fd())?;
    nonblocking(stderr.as_raw_fd())?;
    let mut sent = 0;
    let mut bytes = Vec::new();
    let mut status = None;
    loop {
        if Instant::now() >= deadline {
            return Err(temporary());
        }
        if let Some(writer) = stdin.as_mut() {
            if sent == input.len() {
                stdin.take();
            } else {
                match writer.write(&input[sent..]) {
                    Ok(n) => sent += n,
                    Err(error)
                        if matches!(
                            error.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                        ) => {}
                    Err(_) => return Err(temporary()),
                }
            }
        }
        let stdout_done = drain(&mut stdout, Some(&mut bytes))?;
        let stderr_done = drain(&mut stderr, None)?;
        if status.is_none() {
            status = child.0.try_wait().map_err(|_| temporary())?;
        }
        if let Some(status) = status {
            if stdout_done && stderr_done {
                return Ok(Output {
                    status,
                    stdout: bytes,
                    stderr: Vec::new(),
                });
            }
            let group = libc::pid_t::try_from(child.0.id()).expect("a process ID fits pid_t");
            // SAFETY: the group id is the child's own pid; a wrapper may exit while descendants hold the pipes.
            unsafe {
                libc::killpg(group, libc::SIGKILL);
            }
        }
        std::thread::sleep(
            Duration::from_millis(5).min(deadline.saturating_duration_since(Instant::now())),
        );
    }
}

#[cfg(not(unix))]
pub(crate) fn run(_: &mut Command, _: &[u8], _: Instant) -> Result<Output, ProbeError> {
    Err(ProbeError::new(
        FailureKind::Unsupported,
        "account checks need a Unix system",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claude::limits::parse_claude_usage;
    use crate::codex::limits::{parse_codex_app_server_rate_limits, parse_codex_rate_limits};
    use serde_json::json;

    /// Stand-in for the binary's release string.
    const BUILD: &str = "0.34.0-test";

    #[test]
    fn codex_cache_cannot_restore_pre_reset_usage_but_other_providers_survive() {
        let home = tempfile::tempdir().unwrap();
        let codex = QuotaRow {
            label: "codex weekly".into(),
            agent: Agent::Codex,
            account: "work".into(),
            used_percent: Some(100.0),
            ..Default::default()
        };
        let claude = QuotaRow {
            label: "claude 5h".into(),
            agent: Agent::Claude,
            used_percent: Some(20.0),
            ..Default::default()
        };
        save_quota_cache(home.path(), &[codex.clone(), claude.clone()], BUILD);
        let (cached, _) = load_quota_cache(home.path(), BUILD).unwrap();
        assert_eq!(cached, vec![claude]);
        let unavailable = QuotaRow {
            used_percent: None,
            detail: "codex app-server timed out".into(),
            ..codex.clone()
        };
        let (merged, reused) = merge_with_last_good(
            std::slice::from_ref(&unavailable),
            std::slice::from_ref(&codex),
        );
        assert_eq!(merged, vec![unavailable]);
        assert!(!reused);
    }

    #[test]
    fn only_a_missing_provider_cli_reads_as_not_installed() {
        let missing = std::io::Error::from(std::io::ErrorKind::NotFound);
        assert_eq!(
            spawn_error("claude", &missing).kind,
            FailureKind::NotInstalled
        );
        assert_eq!(
            spawn_error("security(1)", &missing).kind,
            FailureKind::Unsupported
        );
        assert_eq!(spawn_error("curl", &missing).kind, FailureKind::Unsupported);
        let denied = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        assert_eq!(spawn_error("codex", &denied).kind, FailureKind::Internal);
    }

    #[test]
    fn not_installed_is_cached_under_a_name_older_builds_read() {
        let written = serde_json::to_string(&FailureKind::NotInstalled).unwrap();
        assert_eq!(written, "\"unsupported\"");
        let read: FailureKind = serde_json::from_str(&written).unwrap();
        assert_eq!(read, FailureKind::Unsupported);
    }

    /// A probe handed the parent's terminal on stdin can query it, and the answer arrives as typed keys.
    #[test]
    fn a_probe_is_spawned_with_no_terminal_on_stdin() {
        let mut command = Command::new("sh");
        command.args(["-c", "test -t 0 && echo tty; wc -c"]);

        let out = probe_output(&mut command).expect("the probe runs");
        let stdout = String::from_utf8_lossy(&out.stdout);

        assert!(out.status.success(), "{stdout:?}");
        assert!(
            !stdout.contains("tty"),
            "a probe that can see a terminal can query it: {stdout:?}"
        );
        assert_eq!(
            stdout.split_whitespace().last(),
            Some("0"),
            "stdin is at end of file, not a stream to read: {stdout:?}"
        );
    }

    #[test]
    fn each_row_reports_its_own_provider_availability() {
        let mixed = Limits {
            claude: Ok(ClaudeLimits {
                five_hour: Some(42.0),
                ..ClaudeLimits::default()
            }),
            codex: Err("no codex rollouts found".into()),
        };
        assert!(mixed.has_any(), "aggregate is true — the old trap");
        let rows = mixed.summary_rows();
        assert_eq!(rows.len(), 2);
        assert!(rows[0].0.contains("5h 42%"), "{:?}", rows[0]);
        assert!(rows[0].1, "claude produced a number");
        assert!(rows[1].0.contains("no codex rollouts"), "{:?}", rows[1]);
        assert!(
            !rows[1].1,
            "codex produced none, so its row must not claim otherwise"
        );

        let flipped = Limits {
            claude: Err("no subscription OAuth token found".into()),
            codex: Ok(parse_codex_rate_limits(
                &json!({ "credits": { "unlimited": true } }),
            )),
        };
        let rows = flipped.summary_rows();
        assert!(!rows[0].1, "claude errored");
        assert!(rows[1].1, "codex produced a value");
    }

    #[test]
    fn an_empty_snapshot_has_nothing_to_show() {
        let got = parse_codex_rate_limits(&json!({ "plan_type": "business" }));
        assert!(!got.has_any());
        let limits = Limits {
            claude: Err("no subscription OAuth token found".into()),
            codex: Ok(got),
        };
        assert!(!limits.has_any());
        let lines = limits.summary_lines();
        assert!(
            lines[0].contains("no subscription OAuth token"),
            "{lines:?}"
        );
        assert!(lines[1].contains("business"), "{lines:?}");
    }

    /// A rate-limited Claude reading is what the backoff keys on.
    #[test]
    fn a_rate_limited_probe_reads_as_a_limit_rather_than_a_curl_error() {
        let error = crate::claude::limits::curl_failure(
            "exit status: 22",
            b"curl: (56) The requested URL returned error: 429\n",
        );
        assert_eq!(error.kind, FailureKind::RateLimited);
        assert!(
            !error.detail.contains("curl"),
            "curl's own wording is not the reason a reader needs: {error}"
        );
        let limits = Limits {
            claude: Err(error.clone()),
            codex: Ok(CodexLimits::default()),
        };
        assert!(
            limits.network_rate_limited(),
            "the backoff still recognises it: {error}"
        );
    }

    #[test]
    fn a_saved_reading_comes_back_with_the_time_it_was_taken() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();

        assert!(load_quota_cache(home, BUILD).is_none(), "nothing saved yet");

        let rows = vec![
            QuotaRow {
                label: "claude wk".into(),
                agent: default_row_agent(),
                account: String::new(),
                used_percent: Some(6.4),
                detail: String::new(),
                resets: Some("10-01".into()),
                resets_at: Some(1_790_000_000),
                identity: None,
                failure: None,
                spend_cap: false,
                blocked: false,
                plan: None,
            },
            QuotaRow::note("claude", "no window reported"),
        ];
        let before = chrono::Utc::now().timestamp();
        save_quota_cache(home, &rows, BUILD);

        let (back, at) = load_quota_cache(home, BUILD).expect("the reading comes back");
        assert_eq!(back, rows);
        assert!(at.timestamp() >= before, "the time it was taken is kept");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(quota_cache_path(home))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o077, 0, "group/other can read it: {mode:o}");
        }

        save_quota_cache(home, &[], BUILD);
        assert_eq!(
            load_quota_cache(home, BUILD).map(|(rows, _)| rows),
            Some(rows),
            "an empty save must not erase the last real reading"
        );
        let refused = QuotaRow::reason(
            "claude",
            &ProbeError::new(FailureKind::RateLimited, "HTTP 429"),
        );
        save_quota_cache(home, std::slice::from_ref(&refused), BUILD);
        assert_eq!(
            load_quota_cache(home, BUILD).map(|(rows, _)| rows),
            Some(vec![refused]),
            "an all-failure save must replace stale numbers with the failure"
        );

        std::fs::write(quota_cache_path(home), b"{ not json").unwrap();
        assert!(
            load_quota_cache(home, BUILD).is_none(),
            "a corrupt cache is just absent"
        );
    }

    #[test]
    fn a_reading_from_another_build_is_neither_shown_nor_merged() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let theirs = vec![QuotaRow {
            label: "claude wk".into(),
            used_percent: Some(96.0),
            ..Default::default()
        }];
        save_quota_cache(home, &theirs, "0.33.0");

        assert!(
            load_quota_cache(home, "0.34.0").is_none(),
            "another build's rows must not pass for this build's"
        );
        assert_eq!(
            load_quota_cache(home, "0.33.0").map(|(rows, _)| rows),
            Some(theirs),
            "the build that wrote them still reads them"
        );

        let mine = vec![QuotaRow {
            label: "claude wk".into(),
            used_percent: Some(96.0),
            resets: Some("09-19".into()),
            ..Default::default()
        }];
        save_quota_cache(home, &mine, "0.34.0");
        assert_eq!(
            load_quota_cache(home, "0.34.0").map(|(rows, _)| rows),
            Some(mine)
        );
    }

    #[test]
    fn an_unstamped_reading_is_treated_as_another_builds() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let path = quota_cache_path(home);
        std::fs::write(
            &path,
            br#"{"written_at":1789300000,"rows":[{"label":"claude 5h","used_percent":0.0,"detail":"","resets":null}]}"#,
        )
        .unwrap();

        assert!(load_quota_cache(home, BUILD).is_none(), "{path:?}");
    }

    #[test]
    fn exhausted_app_server_snapshot_names_the_reached_limit() {
        let rl = json!({
            "limitId": "premium",
            "primary": null,
            "secondary": null,
            "credits": { "hasCredits": true, "unlimited": false, "balance": "0" },
            "individualLimit": {
                "limit": "2500",
                "used": "2500.1157455444336",
                "remainingPercent": 0,
                "resetsAt": 1_790_812_800
            },
            "planType": "business",
            "rateLimitReachedType": "workspace_member_usage_limit_reached",
            "spendControlReached": true
        });
        let limits = Limits {
            claude: Err("not under test".into()),
            codex: Ok(parse_codex_app_server_rate_limits(&rl)),
        };

        let rows: Vec<_> = limits
            .quota_rows()
            .into_iter()
            .filter(|row| row.agent == Agent::Codex)
            .collect();
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].label, "codex credits");
        assert_eq!(rows[0].used_percent, Some(100.0), "{rows:?}");
        assert_eq!(rows[0].detail, "workspace limit reached · 2500/2500");
        assert_eq!(
            rows[0].resets.as_deref(),
            epoch_label_date_time(1_790_812_800).as_deref()
        );
        assert!(
            limits.summary_lines()[1].contains("workspace limit reached"),
            "{:?}",
            limits.summary_lines()
        );
    }

    #[test]
    fn a_window_with_no_usage_and_no_reset_is_not_drawn() {
        let body = json!({
            "five_hour": { "utilization": 0.0, "resets_at": null },
            "seven_day": { "utilization": 98.0, "resets_at": "2026-09-14T17:00:00.426423+00:00" }
        });
        let limits = Limits {
            claude: Ok(parse_claude_usage(&body)),
            codex: Err("not under test".into()),
        };

        let rows = limits.quota_rows();

        assert!(
            rows.iter().all(|row| row.label != "claude 5h"),
            "a window the account is not running has no row: {rows:?}"
        );
        assert!(
            rows.iter()
                .any(|row| row.label == "claude wk" && row.used_percent == Some(98.0)),
            "{rows:?}"
        );
        assert!(
            !limits.summary_lines()[0].contains("5h"),
            "{:?}",
            limits.summary_lines()[0]
        );
    }
}

#[test]
fn provider_fetches_overlap_so_a_slow_probe_does_not_starve_the_other() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    fn observe(active: &AtomicUsize, peak: &AtomicUsize) {
        let now = active.fetch_add(1, Ordering::SeqCst) + 1;
        peak.fetch_max(now, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(80));
        active.fetch_sub(1, Ordering::SeqCst);
    }

    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let claude_probe = (Arc::clone(&active), Arc::clone(&peak));
    let codex_probe = (active, Arc::clone(&peak));

    let _ = fetch_parallel(
        move || {
            observe(&claude_probe.0, &claude_probe.1);
            Err::<ClaudeLimits, _>(ProbeError::from("synthetic"))
        },
        move || {
            observe(&codex_probe.0, &codex_probe.1);
            Err::<CodexLimits, _>(ProbeError::from("synthetic"))
        },
    );

    assert_eq!(
        peak.load(Ordering::SeqCst),
        2,
        "both probes must be in flight together"
    );
}

#[cfg(test)]
mod fallback_stays_with_its_login {
    use super::*;

    fn row(agent: Agent, account: &str, label: &str, used: Option<f64>) -> QuotaRow {
        QuotaRow {
            label: label.into(),
            agent,
            account: account.into(),
            used_percent: used,
            ..Default::default()
        }
    }

    #[test]
    fn a_login_with_no_reading_is_not_given_another_logins() {
        let fresh = vec![
            row(Agent::Codex, "work", "codex weekly", Some(100.0)),
            row(Agent::Codex, "personal", "codex", None),
        ];
        let stored = vec![row(Agent::Codex, "work", "codex weekly", Some(100.0))];

        let (rows, used_cache) = merge_with_last_good(&fresh, &stored);

        assert_eq!(
            rows.iter().filter(|r| r.account == "work").count(),
            1,
            "the first login's reading was drawn twice: {rows:?}"
        );
        assert!(
            rows.iter().any(|r| r.account == "personal"),
            "the second login has no row at all: {rows:?}"
        );
        assert!(
            !used_cache,
            "a cache entry for another login must not count as this one's"
        );
    }

    #[test]
    fn a_logins_own_older_reading_still_stands_in() {
        let fresh = vec![row(Agent::Claude, "default", "claude", None)];
        let stored = vec![row(Agent::Claude, "default", "claude wk", Some(42.0))];

        let (rows, used_cache) = merge_with_last_good(&fresh, &stored);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].used_percent, Some(42.0));
        assert!(used_cache, "the row on screen is the stored one, so say so");
    }

    #[test]
    fn a_failed_reading_does_not_keep_an_old_number() {
        let fresh = vec![QuotaRow::reason(
            "claude",
            &ProbeError::new(FailureKind::SignIn, "Invalid bearer token"),
        )];
        let stored = vec![row(Agent::Claude, "default", "claude 5h", Some(36.0))];

        let (rows, used_cache) = merge_with_last_good(&fresh, &stored);

        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].used_percent, None);
        assert_eq!(rows[0].failure, Some(FailureKind::SignIn));
        assert_eq!(rows[0].detail, "Invalid bearer token");
        assert!(!used_cache, "a failed probe must not reuse its old number");
    }

    #[test]
    fn a_reading_from_before_accounts_is_not_claimed_by_a_named_login() {
        let fresh = vec![row(Agent::Claude, "team", "claude", None)];
        let stored = vec![row(Agent::Claude, "", "claude wk", Some(52.0))];

        let (rows, used_cache) = merge_with_last_good(&fresh, &stored);
        assert_eq!(rows[0].used_percent, None, "{rows:?}");
        assert!(!used_cache);
    }
}

#[cfg(test)]
mod shared_login_tests {
    use super::*;

    fn codex_row(account: &str, identity: Option<&str>, used: f64) -> QuotaRow {
        QuotaRow {
            label: "codex weekly".into(),
            agent: Agent::Codex,
            account: account.into(),
            used_percent: Some(used),
            detail: "detail".into(),
            resets: Some("09-26".into()),
            resets_at: None,
            identity: identity.map(str::to_string),
            failure: None,
            spend_cap: false,
            blocked: false,
            plan: None,
        }
    }

    #[test]
    fn a_shared_login_keeps_each_accounts_reported_usage_visible() {
        let mut rows = vec![
            codex_row("work", Some("acct-1"), 93.0),
            codex_row("personal", Some("acct-1"), 93.0),
        ];
        mark_shared_logins(&mut rows);

        assert_eq!(
            rows[0].used_percent,
            Some(93.0),
            "the first keeps its figures"
        );
        assert_eq!(
            rows[1].used_percent,
            Some(93.0),
            "a shared identity must be warned about, not erase this slot's reading"
        );
        assert_eq!(rows[1].detail, "same login as work");
        assert_eq!(rows[1].resets.as_deref(), Some("09-26"));
    }

    #[test]
    fn two_real_accounts_are_both_left_alone() {
        let mut rows = vec![
            codex_row("work", Some("acct-1"), 93.0),
            codex_row("personal", Some("acct-2"), 4.0),
        ];
        mark_shared_logins(&mut rows);
        assert_eq!(rows[0].used_percent, Some(93.0));
        assert_eq!(
            rows[1].used_percent,
            Some(4.0),
            "different logins must keep their own figures"
        );
    }

    #[test]
    fn one_accounts_several_windows_are_not_a_collision() {
        let mut rows = vec![
            codex_row("work", Some("acct-1"), 93.0),
            QuotaRow {
                label: "codex credits".into(),
                ..codex_row("work", Some("acct-1"), 10.0)
            },
        ];
        mark_shared_logins(&mut rows);
        assert_eq!(rows[1].used_percent, Some(10.0));
        assert_eq!(rows[1].detail, "detail");
    }

    #[test]
    fn a_provider_that_reports_no_id_is_never_marked() {
        let mut rows = vec![codex_row("a", None, 50.0), codex_row("b", None, 50.0)];
        mark_shared_logins(&mut rows);
        assert_eq!(rows[1].used_percent, Some(50.0));
        assert_eq!(rows[1].detail, "detail");
    }

    /// Ids are only comparable within one CLI.
    #[test]
    fn the_same_id_under_two_providers_is_not_a_collision() {
        let mut claude = codex_row("claude-login", Some("acct-1"), 20.0);
        claude.agent = Agent::Claude;
        let mut rows = vec![codex_row("work", Some("acct-1"), 93.0), claude];
        mark_shared_logins(&mut rows);
        assert_eq!(rows[1].used_percent, Some(20.0));
        assert_eq!(rows[1].detail, "detail");
    }
}

#[cfg(test)]
mod failure_kind_tests {
    use super::*;

    #[test]
    fn a_failed_row_says_its_kind_and_an_empty_answer_is_not_a_failure() {
        let limits = Limits {
            claude: Ok(ClaudeLimits::default()),
            codex: Err(ProbeError::new(
                FailureKind::Temporary,
                "codex app-server timed out",
            )),
        };
        let rows = limits.quota_rows();
        let kind_of = |agent: Agent| rows.iter().find(|r| r.agent == agent).unwrap().failure;
        assert_eq!(kind_of(Agent::Codex), Some(FailureKind::Temporary));
        assert_eq!(
            kind_of(Agent::Claude),
            None,
            "no windows is an answer, not a failure"
        );
    }
}

#[cfg(test)]
mod display_order_tests {
    use super::*;

    fn row(agent: Agent, account: &str, label: &str) -> QuotaRow {
        QuotaRow {
            label: label.into(),
            agent,
            account: account.into(),
            ..Default::default()
        }
    }

    #[test]
    fn rows_follow_the_fixed_cli_order_and_the_login_in_use_leads() {
        let mut rows = vec![
            row(Agent::Claude, "default", "claude 5h"),
            row(Agent::Codex, "second", "codex weekly"),
            row(Agent::Codex, "default", "codex weekly"),
        ];
        order_for_display(&mut rows, |_| "default".to_string());
        let order: Vec<_> = rows.iter().map(|r| (r.agent, r.account.as_str())).collect();
        assert_eq!(
            order,
            [
                (Agent::Codex, "default"),
                (Agent::Codex, "second"),
                (Agent::Claude, "default")
            ]
        );
        assert_eq!(label_without_provider(&rows[0]), "weekly");
        assert_eq!(compact_decimal(206.69), "206.7");
        assert_eq!(compact_decimal(2000.0), "2000");
    }

    #[test]
    fn only_a_refused_claude_row_counts_as_rate_limited() {
        let refused = QuotaRow {
            agent: Agent::Claude,
            failure: Some(FailureKind::RateLimited),
            ..Default::default()
        };
        assert!(rows_are_rate_limited(std::slice::from_ref(&refused)));
        let codex = QuotaRow {
            agent: Agent::Codex,
            ..refused
        };
        assert!(!rows_are_rate_limited(&[codex]));
    }
}
