//! Codex account limits from a bounded local `codex app-server --stdio` exchange, one `CODEX_HOME` at a time.

use std::io::{BufRead, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::limits::{
    compact_decimal, epoch_label_date_time, parse_epoch, parse_number, FailureKind, ProbeError,
    QuotaRow,
};

/// The app-server read is a footer decoration and must not block the screen.
pub(crate) const CODEX_APP_SERVER_TIMEOUT: Duration = Duration::from_secs(8);
/// How long a quota reading waits for the optional identity after its own answer.
const CODEX_IDENTITY_GRACE: Duration = Duration::from_millis(250);
/// One day of window length in minutes; a window this long or longer is weekly.
const CODEX_DAY_MINUTES: f64 = 1440.0;

/// Codex's snapshot: percentage windows on consumer plans, a credit balance on business plans, or neither.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CodexLimits {
    pub primary: Option<f64>,
    pub secondary: Option<f64>,
    pub primary_reset: Option<i64>,
    pub secondary_reset: Option<i64>,
    /// Each slot's window length, which says whether it is the weekly window.
    pub primary_window_minutes: Option<f64>,
    pub secondary_window_minutes: Option<f64>,
    pub individual_limit: Option<f64>,
    pub individual_used: Option<f64>,
    pub individual_remaining_percent: Option<f64>,
    pub individual_reset: Option<i64>,
    pub credit_balance: Option<f64>,
    pub credits_unlimited: bool,
    pub plan_type: Option<String>,
    /// Which pool the balance belongs to, such as `codex` or `premium`.
    pub limit_id: Option<String>,
    /// The workspace of the snapshot, not the individual login.
    pub account_id: Option<String>,
    /// The workspace and email fingerprint from `account/read`; unknown never hides another login's usage.
    pub user: Option<String>,
    /// Set when the account has hit a limit, which outranks the balance on screen.
    pub rate_limit_reached: Option<String>,
    pub spend_control_reached: bool,
    /// Whether Codex still permits included usage.
    pub ordinary_usage_allowed: Option<bool>,
}

impl CodexLimits {
    /// Is there anything worth putting on screen?
    pub fn has_any(&self) -> bool {
        self.primary.is_some()
            || self.secondary.is_some()
            || self.credit_remaining().is_some()
            || self.credit_balance.is_some()
            || self.credits_unlimited
            || self.rate_limit_reached.is_some()
            || self.ordinary_usage_allowed == Some(false)
    }

    fn credit_remaining(&self) -> Option<f64> {
        self.individual_remaining_percent
            .filter(|_| self.individual_limit.is_none_or(|limit| limit > 0.0))
    }
}

/// A `rate_limit_reached_type` a person can read; an unknown value is shown with its underscores opened.
fn reached_label(raw: &str) -> String {
    match raw {
        "workspace_member_usage_limit_reached" => "workspace limit reached".to_string(),
        "usage_limit_reached" => "usage limit reached".to_string(),
        other => other.replace('_', " "),
    }
}

/// A window named by its length: weekly from a day up, hours from an hour up, else minutes.
fn window_label(window_minutes: Option<f64>) -> String {
    const HOUR: f64 = 60.0;
    match window_minutes {
        Some(m) if m >= CODEX_DAY_MINUTES => "weekly".to_string(),
        Some(m) if m >= HOUR => format!("{:.0}h", m / HOUR),
        Some(m) if m > 0.0 => format!("{m:.0}m"),
        _ => "window".to_string(),
    }
}

fn codex_individual_detail(c: &CodexLimits) -> String {
    match (c.individual_used, c.individual_limit) {
        (Some(used), Some(limit)) => {
            format!("{}/{}", compact_decimal(used), compact_decimal(limit))
        }
        _ => String::new(),
    }
}

fn codex_credit_cap_reached(c: &CodexLimits) -> bool {
    c.individual_remaining_percent
        .is_some_and(|remaining| remaining <= 0.0)
        || c.spend_control_reached
        || c.rate_limit_reached.as_deref() == Some("workspace_member_usage_limit_reached")
}

/// The footer rows of a Codex reading; a balance is never drawn as a percentage window.
pub(crate) fn rows(reading: &Result<CodexLimits, ProbeError>) -> Vec<QuotaRow> {
    let mut out = Vec::new();
    match reading {
        Ok(c) if c.has_any() => {
            let blocked = c.ordinary_usage_allowed == Some(false);
            let windowed = [
                (c.primary, c.primary_window_minutes, c.primary_reset),
                (c.secondary, c.secondary_window_minutes, c.secondary_reset),
            ];
            let mut any_window = false;
            for (used, window, reset) in windowed {
                if let Some(p) = used {
                    any_window = true;
                    out.push(QuotaRow {
                        label: format!("codex {}", window_label(window)),
                        used_percent: Some(p),
                        resets: reset.and_then(epoch_label_date_time),
                        resets_at: reset,
                        blocked,
                        ..QuotaRow::default()
                    });
                }
            }
            let credits_used = c
                .credit_remaining()
                .map(|remaining| (100.0 - remaining).clamp(0.0, 100.0));
            if let Some(credits) = credits_used {
                let mut detail = codex_individual_detail(c);
                if !any_window && codex_credit_cap_reached(c) {
                    let reached = c
                        .rate_limit_reached
                        .as_deref()
                        .map_or_else(|| "spend control reached".to_string(), reached_label);
                    detail = if detail.is_empty() {
                        reached
                    } else {
                        format!("{reached} · {detail}")
                    };
                }
                out.push(QuotaRow {
                    label: "codex credits".into(),
                    used_percent: Some(credits),
                    detail,
                    resets: c.individual_reset.and_then(epoch_label_date_time),
                    spend_cap: any_window,
                    blocked,
                    ..QuotaRow::default()
                });
                any_window = true;
            }
            if !any_window {
                // A limit the account hit leads, because it is the one thing here the user can act on.
                let detail = if let Some(reached) = c.rate_limit_reached.as_deref() {
                    reached_label(reached)
                } else if c.credits_unlimited {
                    "credits unlimited".to_string()
                } else if let Some(b) = c.credit_balance {
                    format!("credits {b:.0} · no window reported")
                } else {
                    "no window reported".to_string()
                };
                out.push(QuotaRow {
                    label: "codex".into(),
                    detail,
                    blocked,
                    ..QuotaRow::default()
                });
            }
            if blocked {
                for row in &mut out {
                    row.blocked = true;
                    row.detail = "blocked".into();
                }
            }
        }
        Ok(c) => out.push(QuotaRow::note(
            "codex",
            &format!(
                "no windows on {} plan",
                c.plan_type.as_deref().unwrap_or("this")
            ),
        )),
        Err(e) => out.push(QuotaRow::reason("codex", e)),
    }
    out
}

/// One short line for the screen, value or reason.
pub(crate) fn summary_line(reading: &Result<CodexLimits, ProbeError>) -> String {
    match reading {
        Ok(c) if c.has_any() => {
            let mut parts = Vec::new();
            for (used, window) in [
                (c.primary, c.primary_window_minutes),
                (c.secondary, c.secondary_window_minutes),
            ] {
                if let Some(p) = used {
                    parts.push(format!("{} {p:.0}%", window_label(window)));
                }
            }
            if let Some(remaining) = c.credit_remaining() {
                let monthly = (100.0 - remaining).clamp(0.0, 100.0);
                let detail = codex_individual_detail(c);
                if detail.is_empty() {
                    parts.push(format!("credits {monthly:.0}%"));
                } else {
                    parts.push(format!("credits {monthly:.0}% {detail}"));
                }
            }
            if c.ordinary_usage_allowed == Some(false) {
                parts.push("blocked".into());
            } else if c.primary.is_none() && c.secondary.is_none() {
                if let Some(reached) = c.rate_limit_reached.as_deref() {
                    parts.push(reached_label(reached));
                }
            }
            // The plain `codex` pool is not named again on a line that already starts with `codex`.
            let pool = match c.limit_id.as_deref() {
                Some("codex") | None => String::new(),
                Some(other) => format!("{other} "),
            };
            if c.credits_unlimited {
                parts.push(format!("{pool}credits unlimited"));
            } else if let Some(b) = c.credit_balance {
                parts.push(format!("{pool}credits {b:.0}"));
            }
            format!("codex   {}", parts.join("  "))
        }
        Ok(c) => format!(
            "codex   no windows on {} plan",
            c.plan_type.as_deref().unwrap_or("this")
        ),
        Err(e) => format!("codex   — {e}"),
    }
}

/// Live account limits of the login in `~/.codex`.
pub fn codex_limits(home: &Path) -> Result<CodexLimits, ProbeError> {
    codex_limits_in(&home.join(".codex"))
}

/// The same reading, given the folder Codex calls `CODEX_HOME`.
pub fn codex_limits_in(codex_home: &Path) -> Result<CodexLimits, ProbeError> {
    let live = codex_app_server_limits(codex_home, CODEX_APP_SERVER_TIMEOUT)?;
    if live.has_any() {
        return Ok(live);
    }
    Err(ProbeError::new(
        FailureKind::Unreadable,
        "Codex app-server response carried no account limits",
    ))
}

fn codex_app_server_limits(
    codex_home: &Path,
    timeout: Duration,
) -> Result<CodexLimits, ProbeError> {
    let mut command = Command::new("codex");
    let (response, account) = run_codex_app_server(&mut command, codex_home, timeout, 2)?;
    codex_limits_from_exchange(&response, account.as_ref())
}

#[cfg(test)]
pub(crate) fn codex_app_server_limits_with(
    mut command: Command,
    codex_home: &Path,
    timeout: Duration,
) -> Result<CodexLimits, ProbeError> {
    let (response, account) = run_codex_app_server(&mut command, codex_home, timeout, 2)?;
    codex_limits_from_exchange(&response, account.as_ref())
}

fn configure_codex_app_server_command(command: &mut Command, codex_home: &Path) {
    command
        .args(["app-server", "--stdio"])
        .env("CODEX_HOME", codex_home)
        .env_remove("CODEX_ACCESS_TOKEN")
        .env_remove("CODEX_API_KEY")
        .env_remove("OPENAI_API_KEY");
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
}

/// Ask the app-server for limits (id 2) and the account (id 3); `required_id` is the answer that must arrive.
pub(crate) fn run_codex_app_server(
    command: &mut Command,
    codex_home: &Path,
    timeout: Duration,
    required_id: i64,
) -> Result<(Value, Option<Value>), ProbeError> {
    configure_codex_app_server_command(command, codex_home);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|e| {
        let kind = if e.kind() == std::io::ErrorKind::NotFound {
            FailureKind::NotInstalled
        } else {
            FailureKind::Temporary
        };
        ProbeError::new(kind, "cannot start codex app-server")
    })?;
    let cleanup = |child: &mut std::process::Child| {
        kill_codex_app_server(child);
        let _ = child.wait();
    };
    let pipe_error = |what: &str| ProbeError::new(FailureKind::Temporary, what);

    let (Some(mut stdin), Some(stdout), Some(stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        cleanup(&mut child);
        return Err(pipe_error("cannot open codex app-server pipes"));
    };

    let (tx, rx) = mpsc::channel();
    let stdout_reader = std::thread::spawn(move || {
        let reader = std::io::BufReader::new(stdout);
        for line in reader.lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    let stderr_reader = std::thread::spawn(move || {
        let mut stderr = stderr;
        let _ = std::io::copy(&mut stderr, &mut std::io::sink());
    });

    let initialize = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "clientInfo": {
                "name": "ceiba",
                "version": env!("CARGO_PKG_VERSION")
            },
            "capabilities": {
                "optOutNotificationMethods": ["thread/started"]
            }
        }
    });
    let initialized = serde_json::json!({
        "jsonrpc": "2.0",
        "method": "initialized"
    });
    let read = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "account/rateLimits/read",
        "params": null
    });
    let account_read = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "account/read",
        "params": { "refreshToken": required_id == 3 }
    });

    let result = (|| {
        if writeln!(stdin, "{initialize}").is_err() {
            return Err(pipe_error("cannot write to codex app-server"));
        }
        let start = Instant::now();
        match wait_for_json_rpc_id(&mut child, &rx, start, timeout, 1, None, None) {
            Ok((value, _)) if rpc_error(&value).is_none() => {}
            Ok(_) => return Err(pipe_error("codex app-server initialize failed")),
            Err(e) => return Err(e),
        }
        for message in [initialized, account_read, read] {
            if writeln!(stdin, "{message}").is_err() {
                return Err(pipe_error("cannot write to codex app-server"));
            }
        }
        let (optional_id, optional_grace) = if required_id == 3 {
            (2, None)
        } else {
            (3, Some(CODEX_IDENTITY_GRACE))
        };
        wait_for_json_rpc_id(
            &mut child,
            &rx,
            start,
            timeout,
            required_id,
            Some(optional_id),
            optional_grace,
        )
    })();
    drop(stdin);
    cleanup(&mut child);
    let _ = stdout_reader.join();
    let _ = stderr_reader.join();
    result
}

fn kill_codex_app_server(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        let pgid = libc::pid_t::try_from(child.id()).expect("a process ID fits pid_t");
        // SAFETY: the child leads its own process group, so the group kill reaches only it and its helpers.
        unsafe {
            libc::killpg(pgid, libc::SIGKILL);
        }
    }
    #[cfg(not(unix))]
    {
        let _ = child.kill();
    }
}

pub(crate) fn wait_for_json_rpc_id(
    child: &mut std::process::Child,
    rx: &mpsc::Receiver<String>,
    start: Instant,
    timeout: Duration,
    id: i64,
    optional_id: Option<i64>,
    optional_grace: Option<Duration>,
) -> Result<(Value, Option<Value>), ProbeError> {
    let temporary = |detail: &str| ProbeError::new(FailureKind::Temporary, detail);
    let mut required = None;
    let mut optional = None;
    let mut optional_deadline = None;
    loop {
        let expired = start.elapsed() >= timeout;
        if optional_id.is_none()
            || optional.is_some()
            || (expired && id != 3)
            || optional_deadline.is_some_and(|deadline| Instant::now() >= deadline)
            || (id == 3
                && required
                    .as_ref()
                    .is_some_and(|value| !codex_account_needs_legacy_workspace(value)))
        {
            if let Some(value) = required.take() {
                // Quota routing already queued is checked without waiting for quota when the account named its workspace.
                while id == 3 && optional.is_none() && start.elapsed() < timeout {
                    let Ok(line) = rx.try_recv() else { break };
                    let Ok(response) = serde_json::from_str::<Value>(&line) else {
                        continue;
                    };
                    if response.get("id").and_then(Value::as_i64) == optional_id {
                        optional = Some(response);
                    }
                }
                return Ok((value, optional));
            }
        }
        if expired {
            return Err(temporary("codex app-server timed out"));
        }
        match rx
            .recv_timeout(Duration::from_millis(50).min(timeout.saturating_sub(start.elapsed())))
        {
            Ok(line) => {
                let Ok(value) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                match value.get("id").and_then(Value::as_i64) {
                    Some(response_id) if response_id == id => {
                        if rpc_error(&value).is_some() {
                            return Ok((value, optional));
                        }
                        required = Some(value);
                        optional_deadline = optional_grace.map(|grace| Instant::now() + grace);
                    }
                    Some(response_id) if Some(response_id) == optional_id => {
                        optional = Some(value);
                    }
                    _ => {}
                }
            }
            Err(error) => {
                // Queued answers are read before the exit check, because a short-lived wrapper may have written them all.
                let status = child
                    .try_wait()
                    .map_err(|_| temporary("cannot wait for codex app-server"))?;
                if status.is_some() || matches!(error, mpsc::RecvTimeoutError::Disconnected) {
                    if let Some(value) = required {
                        if id != 3
                            || optional.is_some()
                            || !codex_account_needs_legacy_workspace(&value)
                        {
                            return Ok((value, optional));
                        }
                    }
                    return Err(temporary("codex app-server closed before response"));
                }
            }
        }
    }
}

/// An older server without `workspaceRouting` needs the quota answer's `accountId` to name the workspace.
pub(crate) fn codex_account_needs_legacy_workspace(response: &Value) -> bool {
    response.get("result").is_some_and(|result| {
        result.get("workspaceRouting").is_none()
            && result.pointer("/account/type").and_then(Value::as_str) == Some("chatgpt")
            && result
                .pointer("/account/email")
                .and_then(Value::as_str)
                .is_some_and(|email| !email.trim().is_empty())
    })
}

pub(crate) fn codex_limits_from_exchange(
    response: &Value,
    account_response: Option<&Value>,
) -> Result<CodexLimits, ProbeError> {
    let mut limits = parse_codex_app_server_response(response)?;
    let account = account_response
        .filter(|response| rpc_error(response).is_none())
        .and_then(|response| response.pointer("/result/account"));
    if let (Some(workspace), Some(account)) = (limits.account_id.as_deref(), account) {
        if account.get("type").and_then(Value::as_str) == Some("chatgpt") {
            if let Some(email) = account.get("email").and_then(Value::as_str) {
                let email = email.trim().to_lowercase();
                if !email.is_empty() {
                    // An equality fingerprint keeps the email out of the footer cache.
                    limits.user = Some(super::auth::codex_identity_fingerprint(workspace, &email));
                }
            }
        }
    }
    Ok(limits)
}

pub(crate) fn parse_codex_app_server_response(response: &Value) -> Result<CodexLimits, ProbeError> {
    if let Some(error) = rpc_error(response) {
        return Err(codex_rpc_failure(error, "rate limits"));
    }
    let unreadable = |detail: &str| ProbeError::new(FailureKind::Unreadable, detail);
    let result = response
        .get("result")
        .ok_or_else(|| unreadable("codex app-server response had no result"))?;
    let rate_limits = result
        .get("rateLimits")
        .ok_or_else(|| unreadable("codex app-server response had no rateLimits"))?;
    let mut limits = parse_codex_app_server_rate_limits(rate_limits);
    // `accountId` sits beside `rateLimits`, not inside it.
    limits.account_id = result
        .get("accountId")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .map(str::to_string);
    limits.ordinary_usage_allowed = result.get("ordinaryUsageAllowed").and_then(Value::as_bool);
    Ok(limits)
}

/// Only a known marker in the RPC error picks the kind; the payload itself is never shown.
pub(crate) fn codex_rpc_failure(error: &Value, reading: &str) -> ProbeError {
    let signed_out = error
        .get("message")
        .and_then(Value::as_str)
        .is_some_and(|m| m.to_ascii_lowercase().contains("authentication required"));
    if signed_out {
        ProbeError::new(
            FailureKind::SignIn,
            format!("codex account authentication required to read {reading}"),
        )
    } else {
        ProbeError::new(
            FailureKind::Temporary,
            format!("codex app-server {reading} unavailable"),
        )
    }
}

pub(crate) fn rpc_error(response: &Value) -> Option<&Value> {
    response.get("error").filter(|error| !error.is_null())
}

/// Pure parser for the app-server's `account/rateLimits/read` answer.
pub fn parse_codex_app_server_rate_limits(rl: &Value) -> CodexLimits {
    let pct = |k: &str| {
        rl.get(k)
            .and_then(|w| w.get("usedPercent"))
            .and_then(Value::as_f64)
    };
    let reset = |k: &str| {
        rl.get(k)
            .and_then(|w| w.get("resetsAt"))
            .and_then(parse_epoch)
    };
    let window_minutes = |k: &str| {
        rl.get(k)
            .and_then(|w| w.get("windowDurationMins"))
            .and_then(Value::as_f64)
    };
    let credits = rl.get("credits");
    let individual = rl.get("individualLimit");
    CodexLimits {
        primary: pct("primary"),
        secondary: pct("secondary"),
        primary_reset: reset("primary"),
        secondary_reset: reset("secondary"),
        primary_window_minutes: window_minutes("primary"),
        secondary_window_minutes: window_minutes("secondary"),
        individual_limit: individual
            .and_then(|i| i.get("limit"))
            .and_then(parse_number),
        individual_used: individual
            .and_then(|i| i.get("used"))
            .and_then(parse_number),
        individual_remaining_percent: individual
            .and_then(|i| i.get("remainingPercent"))
            .and_then(Value::as_f64),
        individual_reset: individual
            .and_then(|i| i.get("resetsAt"))
            .and_then(parse_epoch),
        credit_balance: credits
            .and_then(|c| c.get("balance"))
            .and_then(parse_number),
        credits_unlimited: credits
            .and_then(|c| c.get("unlimited"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
        limit_id: rl
            .get("limitId")
            .and_then(Value::as_str)
            .map(str::to_string),
        rate_limit_reached: rl
            .get("rateLimitReachedType")
            .and_then(Value::as_str)
            .map(str::to_string),
        plan_type: rl
            .get("planType")
            .and_then(Value::as_str)
            .map(str::to_string),
        spend_control_reached: rl
            .get("spendControlReached")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        ordinary_usage_allowed: None,
        account_id: None,
        user: None,
    }
}

/// Pure parser for the `rate_limits` snapshot a rollout records, in snake case.
pub fn parse_codex_rate_limits(rl: &Value) -> CodexLimits {
    let pct = |k: &str| {
        rl.get(k)
            .and_then(|w| w.get("used_percent").or_else(|| w.get("utilization")))
            .and_then(Value::as_f64)
    };
    // Only `resets_at`, an absolute epoch; `resets_in_seconds` is a duration and would read as 1970.
    let reset = |k: &str| {
        rl.get(k)
            .and_then(|w| w.get("resets_at"))
            .and_then(parse_epoch)
    };
    let window_minutes = |k: &str| {
        rl.get(k)
            .and_then(|w| w.get("window_minutes"))
            .and_then(Value::as_f64)
    };
    let credits = rl.get("credits");
    CodexLimits {
        primary: pct("primary"),
        secondary: pct("secondary"),
        primary_reset: reset("primary"),
        secondary_reset: reset("secondary"),
        primary_window_minutes: window_minutes("primary"),
        secondary_window_minutes: window_minutes("secondary"),
        individual_limit: None,
        individual_used: None,
        individual_remaining_percent: None,
        individual_reset: None,
        credit_balance: credits
            .and_then(|c| c.get("balance"))
            .and_then(parse_number),
        credits_unlimited: credits
            .and_then(|c| c.get("unlimited"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
        limit_id: rl
            .get("limit_id")
            .and_then(Value::as_str)
            .map(str::to_string),
        rate_limit_reached: rl
            .get("rate_limit_reached_type")
            .and_then(Value::as_str)
            .map(str::to_string),
        plan_type: rl
            .get("plan_type")
            .and_then(Value::as_str)
            .map(str::to_string),
        spend_control_reached: false,
        ordinary_usage_allowed: None,
        account_id: None,
        user: None,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::limits::Limits;
    use serde_json::json;
    use std::fmt::Write as _;
    use std::path::PathBuf;
    use std::time::SystemTime;

    const ROLLOUT_TAIL_BYTES: u64 = 1 << 20;

    #[cfg(unix)]
    /// The fake runs as `sh <script>`: macOS checks a new executable on its first exec, slowly when many run at once.
    pub(crate) fn fake_codex(dir: &tempfile::TempDir) -> Command {
        let mut command = Command::new("/bin/sh");
        command.arg(dir.path().join("codex"));
        command
    }

    pub(crate) fn fake_codex_script(body: &str) -> tempfile::TempDir {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("codex");
        std::fs::write(&path, body).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        dir
    }

    fn only_codex(codex: CodexLimits) -> Limits {
        Limits {
            claude: Err("not under test".into()),
            codex: Ok(codex),
        }
    }

    fn codex_rows(limits: &Limits) -> Vec<QuotaRow> {
        limits
            .quota_rows()
            .into_iter()
            .filter(|row| row.agent == ceiba_core::Agent::Codex)
            .collect()
    }

    /// The newest rollout's last `rate_limits` snapshot; a parser check only, not the displayed source.
    fn codex_limits_from_rollout(codex_home: &Path) -> Result<CodexLimits, String> {
        let root = codex_home.join("sessions");
        let newest = newest_rollout(&root).ok_or_else(|| "no codex rollouts found".to_string())?;
        let tail = read_tail(&newest, ROLLOUT_TAIL_BYTES)
            .map_err(|e| format!("cannot read newest rollout: {e}"))?;
        for line in tail.lines().rev() {
            if !line.contains("\"rate_limits\"") {
                continue;
            }
            let Ok(v) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            if let Some(rl) = find_key(&v, "rate_limits") {
                return Ok(parse_codex_rate_limits(rl));
            }
        }
        Err("no rate_limits snapshot in the newest rollout's tail".into())
    }

    /// The last `n` bytes as lossy UTF-8, with the first, partial line dropped.
    fn read_tail(path: &Path, n: u64) -> std::io::Result<String> {
        use std::io::{Read, Seek, SeekFrom};
        let mut f = std::fs::File::open(path)?;
        let len = f.metadata()?.len();
        let from = len.saturating_sub(n);
        f.seek(SeekFrom::Start(from))?;
        let mut buf = Vec::new();
        f.take(n).read_to_end(&mut buf)?;
        let text = String::from_utf8_lossy(&buf).into_owned();
        if from == 0 {
            return Ok(text);
        }
        Ok(match text.find('\n') {
            Some(i) => text[i + 1..].to_string(),
            None => String::new(),
        })
    }

    fn newest_rollout(root: &Path) -> Option<PathBuf> {
        let mut best: Option<(SystemTime, PathBuf)> = None;
        walk_newest(root, &mut best, 0);
        best.map(|(_, p)| p)
    }

    fn walk_newest(dir: &Path, best: &mut Option<(SystemTime, PathBuf)>, depth: usize) {
        if depth > 8 {
            return;
        }
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for e in rd.flatten() {
            let Ok(ft) = e.file_type() else { continue };
            let p = e.path();
            if ft.is_dir() {
                walk_newest(&p, best, depth + 1);
                continue;
            }
            let is_rollout = ft.is_file()
                && p.extension().and_then(|s| s.to_str()) == Some("jsonl")
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("rollout-"));
            if !is_rollout {
                continue;
            }
            if let Ok(mt) = e.metadata().and_then(|m| m.modified()) {
                if best.as_ref().is_none_or(|(bt, _)| mt > *bt) {
                    *best = Some((mt, p));
                }
            }
        }
    }

    fn find_key<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
        if let Value::Object(map) = v {
            if let Some(found) = map.get(key) {
                return Some(found);
            }
            for child in map.values() {
                if let Some(found) = find_key(child, key) {
                    return Some(found);
                }
            }
        }
        None
    }

    #[test]
    fn a_business_plan_snapshot_reports_no_windows() {
        let rl = json!({
            "limit_id": "codex", "limit_name": null,
            "primary": null, "secondary": null,
            "credits": { "has_credits": true, "unlimited": false, "balance": "13587.356966495514" },
            "individual_limit": null, "plan_type": "business",
            "rate_limit_reached_type": null
        });
        let got = parse_codex_rate_limits(&rl);
        assert_eq!(got.primary, None);
        assert_eq!(got.secondary, None);
        assert_eq!(got.plan_type.as_deref(), Some("business"));
        assert_eq!(
            got.credit_balance,
            Some(13_587.356_966_495_514),
            "balance arrives as a JSON string and must still parse"
        );
        assert!(got.has_any(), "a credit balance is worth showing");
    }

    /// Hand-written from the field names, not captured from a consumer-plan account.
    #[test]
    fn a_consumer_plan_snapshot_reports_percentage_windows() {
        let rl = json!({
            "primary": { "used_percent": 63.2, "window_minutes": 300, "resets_at": 1_785_800_000 },
            "secondary": { "used_percent": 12.0, "window_minutes": 10080 },
            "plan_type": "plus"
        });
        let got = parse_codex_rate_limits(&rl);
        assert_eq!(got.primary, Some(63.2));
        assert_eq!(got.secondary, Some(12.0));
        assert_eq!(got.primary_reset, Some(1_785_800_000));
        assert_eq!(got.secondary_reset, None);
        assert_eq!(got.primary_window_minutes, Some(300.0));
        assert_eq!(got.secondary_window_minutes, Some(10080.0));
    }

    #[test]
    fn app_server_rate_limits_parse_camel_case_schema() {
        let rl = json!({
            "limitId": "codex",
            "primary": { "usedPercent": 7, "windowDurationMins": 300, "resetsAt": 1_790_809_200 },
            "secondary": { "usedPercent": 55, "windowDurationMins": 10080, "resetsAt": 1_790_812_800 },
            "credits": { "hasCredits": true, "unlimited": false, "balance": "206.69440960884094" },
            "individualLimit": {
                "limit": "2000",
                "used": "206.69440960884094",
                "remainingPercent": 90,
                "resetsAt": 1_790_812_800
            },
            "planType": "business",
            "rateLimitReachedType": null,
            "spendControlReached": false
        });
        let got = parse_codex_app_server_rate_limits(&rl);

        assert_eq!(got.primary, Some(7.0));
        assert_eq!(got.secondary, Some(55.0));
        assert_eq!(got.primary_window_minutes, Some(300.0));
        assert_eq!(got.secondary_window_minutes, Some(10080.0));
        assert_eq!(got.primary_reset, Some(1_790_809_200));
        assert_eq!(got.secondary_reset, Some(1_790_812_800));
        assert_eq!(got.credit_balance, Some(206.694_409_608_840_94));
        assert_eq!(got.individual_limit, Some(2000.0));
        assert_eq!(got.individual_used, Some(206.694_409_608_840_94));
        assert_eq!(got.individual_remaining_percent, Some(90.0));
        assert_eq!(got.individual_reset, Some(1_790_812_800));
        assert_eq!(got.limit_id.as_deref(), Some("codex"));
        assert_eq!(got.plan_type.as_deref(), Some("business"));
        assert_eq!(got.rate_limit_reached, None);
    }

    #[test]
    fn monthly_limit_does_not_fabricate_a_weekly_percentage() {
        let limits = only_codex(parse_codex_app_server_rate_limits(&json!({
            "limitId": "codex",
            "primary": null,
            "secondary": null,
            "credits": { "hasCredits": true, "unlimited": false, "balance": "1793.305590391159" },
            "individualLimit": {
                "limit": "2000",
                "used": "206.69440960884094",
                "remainingPercent": 90,
                "resetsAt": 1_790_812_800
            },
            "planType": "business",
            "rateLimitReachedType": null,
            "spendControlReached": false
        })));

        let rows = codex_rows(&limits);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].label, "codex credits");
        assert_eq!(rows[0].used_percent, Some(10.0), "{rows:?}");
        assert_eq!(rows[0].detail, "206.7/2000");
        assert_eq!(
            rows[0].resets.as_deref(),
            epoch_label_date_time(1_790_812_800).as_deref()
        );
    }

    #[test]
    fn a_spend_cap_beside_a_window_is_soft_but_backend_refusal_blocks() {
        let response = json!({
            "result": {
                "ordinaryUsageAllowed": true,
                "rateLimits": {
                    "primary": {"usedPercent": 5, "windowDurationMins": 10080},
                    "individualLimit": {"limit": "500", "used": "500", "remainingPercent": 0},
                    "spendControlReached": true
                }
            }
        });
        let rows = codex_rows(&only_codex(
            parse_codex_app_server_response(&response).unwrap(),
        ));
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert!(rows
            .iter()
            .any(|row| row.label == "codex credits" && row.spend_cap));
        assert!(rows.iter().all(|row| !row.blocked));

        let refused = json!({
            "result": {
                "ordinaryUsageAllowed": false,
                "rateLimits": {
                    "primary": {"usedPercent": 5, "windowDurationMins": 10080}
                }
            }
        });
        let rows = codex_rows(&only_codex(
            parse_codex_app_server_response(&refused).unwrap(),
        ));
        assert!(
            rows.iter()
                .all(|row| row.blocked && row.detail == "blocked"),
            "{rows:?}"
        );
    }

    #[test]
    fn a_zero_credit_cap_does_not_draw_an_exhausted_allowance() {
        let response = json!({"result": {
            "ordinaryUsageAllowed": true,
            "rateLimits": {
                "primary": {"usedPercent": 5, "windowDurationMins": 10080},
                "individualLimit": {"limit": "0", "used": "0", "remainingPercent": 0},
                "spendControlReached": true
            }
        }});
        let rows = codex_rows(&only_codex(
            parse_codex_app_server_response(&response).unwrap(),
        ));
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].label, "codex weekly");
        assert_eq!(rows[0].used_percent, Some(5.0));
        assert_eq!(rows[0].detail, "");
        assert!(!rows[0].blocked);
    }

    #[cfg(unix)]
    #[test]
    fn app_server_subprocess_uses_explicit_codex_home_per_account() {
        let script = r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*) printf '%s\n' '{"id":1,"result":{}}' ;;
    *'"method":"account/rateLimits/read"'*)
      case "$CODEX_HOME" in
        *account-one*) balance='111' ;;
        *account-two*) balance='222' ;;
        *) balance='999' ;;
      esac
      printf '{"id":2,"result":{"rateLimits":{"limitId":"codex","credits":{"hasCredits":true,"unlimited":false,"balance":"%s"},"individualLimit":{"limit":"1000","used":"10","remainingPercent":99,"resetsAt":1790812800},"planType":"business","spendControlReached":false,"rateLimitReachedType":null}}}\n' "$balance"
      ;;
  esac
done
"#;
        let fake = fake_codex_script(script);
        let root = tempfile::tempdir().unwrap();
        let one = root.path().join("account-one");
        let two = root.path().join("account-two");
        std::fs::create_dir_all(&one).unwrap();
        std::fs::create_dir_all(&two).unwrap();

        let first =
            codex_app_server_limits_with(fake_codex(&fake), &one, Duration::from_secs(2)).unwrap();
        let second =
            codex_app_server_limits_with(fake_codex(&fake), &two, Duration::from_secs(2)).unwrap();

        assert_eq!(first.credit_balance, Some(111.0));
        assert_eq!(second.credit_balance, Some(222.0));
        assert_eq!(first.individual_remaining_percent, Some(99.0));
    }

    #[cfg(unix)]
    #[test]
    fn app_server_rpc_errors_are_generic_and_do_not_expose_payloads() {
        let script = r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*) printf '%s\n' '{"id":1,"result":{}}' ;;
    *'"method":"account/rateLimits/read"'*) printf '%s\n' '{"id":2,"error":{"code":401,"message":"secret-token-shaped-detail"},"result":null}' ;;
  esac
done
"#;
        let fake = fake_codex_script(script);
        let home = tempfile::tempdir().unwrap();
        let err =
            codex_app_server_limits_with(fake_codex(&fake), home.path(), Duration::from_secs(2))
                .unwrap_err();
        assert_eq!(err.detail, "codex app-server rate limits unavailable");
        assert_eq!(err.kind, FailureKind::Temporary);
        assert!(!err.detail.contains("secret"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn app_server_initialize_error_stops_before_reading_limits() {
        let script = r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*) printf '%s\n' '{"id":1,"error":{"code":-1,"message":"bad init"}}' ;;
    *'"method":"account/rateLimits/read"'*) exit 45 ;;
  esac
done
"#;
        let fake = fake_codex_script(script);
        let home = tempfile::tempdir().unwrap();
        let err =
            codex_app_server_limits_with(fake_codex(&fake), home.path(), Duration::from_secs(2))
                .unwrap_err();
        assert_eq!(err.detail, "codex app-server initialize failed");
    }

    #[cfg(unix)]
    #[test]
    fn app_server_timeout_is_bounded() {
        let fake = fake_codex_script("#!/bin/sh\nsleep 10\n");
        let home = tempfile::tempdir().unwrap();
        let started = Instant::now();
        let err = codex_app_server_limits_with(
            fake_codex(&fake),
            home.path(),
            Duration::from_millis(100),
        )
        .unwrap_err();
        assert_eq!(err.detail, "codex app-server timed out");
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn a_codex_window_keeps_the_reset_it_reported() {
        let rl = json!({
            "primary": { "used_percent": 10.0, "window_minutes": 300, "resets_at": 1_785_800_000 },
            "secondary": { "used_percent": 93.0, "window_minutes": 10080, "resets_at": 1_786_406_400 },
            "plan_type": "plus"
        });
        let rows = only_codex(parse_codex_rate_limits(&rl)).quota_rows();
        let weekly = rows
            .iter()
            .find(|r| r.label == "codex weekly")
            .expect("weekly row");
        assert_eq!(weekly.used_percent, Some(93.0));
        assert_eq!(
            weekly.resets.as_deref(),
            epoch_label_date_time(1_786_406_400).as_deref(),
            "{weekly:?}"
        );
        let five_h = rows.iter().find(|r| r.label == "codex 5h").expect("5h row");
        assert_eq!(
            five_h.resets.as_deref(),
            epoch_label_date_time(1_785_800_000).as_deref(),
            "{five_h:?}"
        );
    }

    #[test]
    fn window_labels_come_from_the_window_length_not_the_slot_order() {
        let rl = json!({
            "primary": { "used_percent": 40.0, "window_minutes": 10080 },
            "secondary": { "used_percent": 5.0, "window_minutes": 300 },
        });
        let line = &only_codex(parse_codex_rate_limits(&rl)).summary_lines()[1];
        assert!(line.contains("weekly 40%"), "{line}");
        assert!(line.contains("5h 5%"), "{line}");
    }

    #[test]
    fn sub_hour_windows_are_labelled_in_minutes() {
        assert_eq!(window_label(Some(1.0)), "1m");
        assert_eq!(window_label(Some(30.0)), "30m");
        assert_eq!(window_label(Some(59.0)), "59m");
        assert_eq!(window_label(Some(60.0)), "1h");
        assert_eq!(window_label(Some(300.0)), "5h");
        assert_eq!(window_label(Some(1439.0)), "24h");
        assert_eq!(window_label(Some(1440.0)), "weekly");
        assert_eq!(window_label(Some(10080.0)), "weekly");
        assert_eq!(window_label(None), "window");
        assert_eq!(window_label(Some(0.0)), "window", "zero is not a window");
    }

    #[test]
    fn a_window_without_a_stated_length_is_not_mislabelled() {
        let rl = json!({ "primary": { "used_percent": 7.0 } });
        let line = &only_codex(parse_codex_rate_limits(&rl)).summary_lines()[1];
        assert!(line.contains("window 7%"), "{line}");
        assert!(!line.contains("weekly"), "must not guess weekly: {line}");
    }

    #[test]
    fn a_duration_style_reset_key_is_not_read_as_an_epoch() {
        let rl = json!({ "primary": { "used_percent": 1.0, "resets_in_seconds": 3600 } });
        let got = parse_codex_rate_limits(&rl);
        assert_eq!(got.primary, Some(1.0));
        assert_eq!(
            got.primary_reset, None,
            "a duration must not become an absolute time"
        );
    }

    #[test]
    fn a_limit_that_was_actually_hit_leads_the_line() {
        let rl = json!({
            "limit_id": "premium",
            "primary": null,
            "secondary": null,
            "credits": { "has_credits": true, "unlimited": false, "balance": "0" },
            "plan_type": "business",
            "rate_limit_reached_type": "workspace_member_usage_limit_reached"
        });
        let got = parse_codex_rate_limits(&rl);
        assert_eq!(
            got.rate_limit_reached.as_deref(),
            Some("workspace_member_usage_limit_reached")
        );
        assert_eq!(got.limit_id.as_deref(), Some("premium"));

        let line = &only_codex(got).summary_lines()[1];
        assert!(line.contains("workspace limit reached"), "{line}");
        assert!(line.contains("premium credits 0"), "{line}");
        assert!(
            line.find("workspace limit reached") < line.find("premium credits"),
            "the actionable half comes first: {line}"
        );
    }

    #[test]
    fn the_plain_codex_pool_is_not_labelled_twice() {
        let rl = json!({
            "limit_id": "codex",
            "credits": { "has_credits": true, "unlimited": false, "balance": "25571.1" },
            "plan_type": "business"
        });
        let line = &only_codex(parse_codex_rate_limits(&rl)).summary_lines()[1];
        assert!(line.contains("credits 25571"), "{line}");
        assert!(!line.contains("codex codex"), "{line}");
    }

    #[test]
    fn an_unnamed_limit_type_is_still_reported() {
        let rl = json!({
            "limit_id": "codex",
            "credits": { "has_credits": true, "unlimited": false, "balance": "0" },
            "rate_limit_reached_type": "some_future_limit_reached"
        });
        let line = &only_codex(parse_codex_rate_limits(&rl)).summary_lines()[1];
        assert!(line.contains("some future limit reached"), "{line}");
    }

    #[test]
    fn unlimited_credits_are_shown_without_a_balance() {
        let rl = json!({ "credits": { "unlimited": true }, "plan_type": "enterprise" });
        let got = parse_codex_rate_limits(&rl);
        assert!(got.credits_unlimited);
        assert!(got.has_any());
        let lines = only_codex(got).summary_lines();
        assert!(lines[1].contains("unlimited"), "{lines:?}");
    }

    #[test]
    fn a_rollout_tail_is_read_without_touching_the_head() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("rollout-x.jsonl");
        let mut body = String::new();
        let _ = writeln!(
            body,
            "{}",
            json!({"payload":{"rate_limits":{"plan_type":"STALE"}}})
        );
        body.push_str(&"x".repeat(2 * ROLLOUT_TAIL_BYTES as usize));
        body.push('\n');
        let _ = writeln!(
            body,
            "{}",
            json!({"payload":{"rate_limits":{"plan_type":"FRESH","primary":{"used_percent":9.0}}}})
        );
        std::fs::write(&f, body).unwrap();

        let tail = read_tail(&f, ROLLOUT_TAIL_BYTES).unwrap();
        assert!(
            !tail.contains("STALE"),
            "head must be outside the tail window"
        );
        assert!(tail.contains("FRESH"));
    }

    #[test]
    fn a_partial_first_line_is_dropped_from_the_tail() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("rollout-y.jsonl");
        std::fs::write(&f, "{\"broken\": tru\n{\"ok\":1}\n").unwrap();
        let tail = read_tail(&f, 12).unwrap();
        assert!(!tail.contains("broken"), "partial line dropped: {tail:?}");
    }

    #[test]
    fn missing_codex_rollouts_report_the_reason() {
        let empty = tempfile::tempdir().unwrap();
        let err = codex_limits_from_rollout(&empty.path().join(".codex")).unwrap_err();
        assert!(err.contains("no codex rollouts"), "{err}");
        let home = empty.path().join("with-rollout");
        std::fs::create_dir_all(home.join("sessions/2026")).unwrap();
        std::fs::write(
            home.join("sessions/2026/rollout-z.jsonl"),
            format!(
                "{}\n",
                json!({"payload":{"rate_limits":{"primary":{"used_percent":4.0}}}})
            ),
        )
        .unwrap();
        assert_eq!(codex_limits_from_rollout(&home).unwrap().primary, Some(4.0));
    }

    #[test]
    fn a_codex_without_a_login_reads_as_sign_in() {
        let response = json!({"error":{"code":-32600,"message":"codex account authentication required to read rate limits"},"id":2});
        let failure = parse_codex_app_server_response(&response).unwrap_err();
        assert_eq!(failure.kind, FailureKind::SignIn);
    }

    #[test]
    fn the_response_carries_the_account_it_answered_for() {
        let response = json!({
            "result": {
                "accountId": "58cd5562-7c8e-4de5-8383-d08f47fcb9cf",
                "rateLimits": {
                    "primary": {"usedPercent": 93.0, "windowDurationMins": 10080.0},
                    "individualLimit": {"remainingPercent": 90.0}
                }
            }
        });
        let limits = parse_codex_app_server_response(&response).unwrap();
        assert_eq!(
            limits.account_id.as_deref(),
            Some("58cd5562-7c8e-4de5-8383-d08f47fcb9cf")
        );
        assert_eq!(limits.primary, Some(93.0));
    }

    #[test]
    fn a_response_without_an_account_leaves_the_id_unset() {
        let response = json!({
            "result": { "rateLimits": {"primary": {"usedPercent": 1.0}} }
        });
        let limits = parse_codex_app_server_response(&response).unwrap();
        assert!(limits.account_id.is_none());
    }

    #[test]
    fn workspace_id_without_a_verified_user_is_not_login_identity() {
        let response = json!({"result": {
            "accountId": "workspace-shared", "rateLimits": {"primary": {"usedPercent": 5}}
        }});
        for account in [
            None,
            Some(json!({"error": {"message": "unsupported"}})),
            Some(json!({"result": {"account": null}})),
            Some(json!({"result": {"account": {"type": "chatgpt", "email": null}}})),
            Some(json!({"result": {"account": {"type": "chatgpt", "email": " "}}})),
        ] {
            let limits = codex_limits_from_exchange(&response, account.as_ref()).unwrap();
            assert!(limits.user.is_none());
            assert_eq!(limits.primary, Some(5.0));
        }
    }
}

#[cfg(test)]
mod a_capped_account_says_so {
    use super::*;
    use crate::limits::Limits;

    /// The snapshot a rollout recorded when the workspace owner's spend cap refused a turn.
    const CAPPED: &str = r#"{
        "limit_id": "premium",
        "primary": null,
        "secondary": null,
        "credits": {"has_credits": true, "unlimited": false, "balance": "0"},
        "rate_limit_reached_type": "workspace_member_usage_limit_reached"
    }"#;

    fn rows_from(raw: &str) -> Vec<QuotaRow> {
        let parsed = parse_codex_rate_limits(&serde_json::from_str(raw).unwrap());
        Limits {
            claude: Err("not under test".into()),
            codex: Ok(parsed),
        }
        .quota_rows()
        .into_iter()
        .filter(|r| r.agent == ceiba_core::Agent::Codex)
        .collect()
    }

    #[test]
    fn the_row_names_the_limit_rather_than_the_missing_window() {
        let rows = rows_from(CAPPED);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(
            rows[0].detail, "workspace limit reached",
            "an account refusing every turn read as missing data: {rows:?}"
        );
        assert!(
            rows[0].used_percent.is_none(),
            "a refused account has no percentage to draw: {rows:?}"
        );
    }

    #[test]
    fn a_balance_is_still_shown_when_nothing_was_hit() {
        let rows = rows_from(
            r#"{"limit_id":"codex","primary":null,"secondary":null,
                "credits":{"unlimited":false,"balance":"12"},
                "rate_limit_reached_type":null}"#,
        );
        assert!(
            rows[0].detail.contains("credits 12"),
            "the balance stopped being reported: {rows:?}"
        );
    }
}
