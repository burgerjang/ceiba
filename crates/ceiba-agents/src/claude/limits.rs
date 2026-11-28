//! Claude Code subscription windows from a live `GET /api/oauth/usage`, sent through `curl` with the login's own token.

use std::path::Path;

use serde_json::Value;

use super::auth::{identity_from_profile, token_from_credentials, PROFILE_URL};
use crate::limits::{
    epoch_label, parse_epoch, probe_output, spawn_error, FailureKind, ProbeError, QuotaRow,
};

/// Claude's OAuth usage endpoint.
pub(crate) const CLAUDE_USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
/// The beta header the usage endpoint requires.
const CLAUDE_BETA_HEADER: &str = "anthropic-beta: oauth-2025-04-20";
/// Seconds before the `curl` call is abandoned; the reading must never hold anything up.
const CURL_TIMEOUT_SECS: u32 = 8;

/// Claude's two subscription windows, as percentages already.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ClaudeLimits {
    pub five_hour: Option<f64>,
    pub seven_day: Option<f64>,
    /// UNIX epoch seconds at which each window resets, when reported.
    pub five_hour_reset: Option<i64>,
    pub seven_day_reset: Option<i64>,
}

impl ClaudeLimits {
    pub fn has_any(&self) -> bool {
        self.five_hour.is_some() || self.seven_day.is_some()
    }
}

/// A window the account runs has a reset or some usage; an unmetered one comes back `0.0` with no reset.
fn window_is_open(used: Option<f64>, reset: Option<i64>) -> bool {
    reset.is_some() || used.is_some_and(|p| p > 0.0)
}

/// The footer rows of a Claude reading: one per open window, or one row that says why there is none.
pub(crate) fn rows(reading: &Result<ClaudeLimits, ProbeError>) -> Vec<QuotaRow> {
    let mut out = Vec::new();
    match reading {
        Ok(c) if c.has_any() => {
            for (label, used, reset, clock) in [
                ("claude 5h", c.five_hour, c.five_hour_reset, true),
                ("claude wk", c.seven_day, c.seven_day_reset, false),
            ] {
                if let Some(p) = used.filter(|_| window_is_open(used, reset)) {
                    out.push(QuotaRow {
                        label: label.into(),
                        used_percent: Some(p),
                        resets: reset.and_then(|e| epoch_label(e, clock)),
                        resets_at: reset,
                        ..QuotaRow::default()
                    });
                }
            }
            if out.is_empty() {
                out.push(QuotaRow::note("claude", "no windows reported"));
            }
        }
        Ok(_) => out.push(QuotaRow::note("claude", "no windows reported")),
        Err(e) => out.push(QuotaRow::reason("claude", e)),
    }
    out
}

/// One short line for the screen, value or reason.
pub(crate) fn summary_line(reading: &Result<ClaudeLimits, ProbeError>) -> String {
    match reading {
        Ok(c) if c.has_any() => {
            let mut parts = Vec::new();
            if let Some(p) = c
                .five_hour
                .filter(|_| window_is_open(c.five_hour, c.five_hour_reset))
            {
                parts.push(format!("5h {p:.0}%"));
            }
            if let Some(p) = c
                .seven_day
                .filter(|_| window_is_open(c.seven_day, c.seven_day_reset))
            {
                parts.push(format!("week {p:.0}%"));
            }
            if parts.is_empty() {
                "claude  no windows reported".into()
            } else {
                format!("claude  {}", parts.join("  "))
            }
        }
        Ok(_) => "claude  no windows reported".into(),
        Err(e) => format!("claude  — {e}"),
    }
}

/// Whether a probe may reach the machine-global Keychain when the config folder holds no credentials.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeychainFallback {
    /// The login this machine came with; the Keychain is its store.
    Allow,
    /// An account with its own home; the Keychain belongs to another login, so absent is the honest answer.
    Refuse,
}

/// The usage of the login in `~/.claude`.
pub fn claude_limits(home: &Path) -> Result<ClaudeLimits, ProbeError> {
    claude_limits_in(&home.join(".claude"), KeychainFallback::Allow)
}

/// The same reading, given the folder Claude calls `CLAUDE_CONFIG_DIR`.
pub fn claude_limits_in(
    config_dir: &Path,
    fallback: KeychainFallback,
) -> Result<ClaudeLimits, ProbeError> {
    let token = claude_token_in(config_dir, fallback)?;
    claude_usage_with(&token, &curl_json)
}

/// Who a Claude login is, from the OAuth profile read with the usage token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeProfile {
    /// The same fingerprint the auth check binds an account to.
    pub fingerprint: String,
    /// The organization type, or `unknown`.
    pub plan: String,
}

/// One usage reading together with the login behind it, when the profile could be read.
#[derive(Debug, Clone)]
pub struct ClaudeReading {
    pub limits: Result<ClaudeLimits, ProbeError>,
    pub profile: Option<ClaudeProfile>,
}

/// The usage reading plus a best-effort profile request, both with this slot's own token.
pub fn claude_reading_in(config_dir: &Path, fallback: KeychainFallback) -> ClaudeReading {
    claude_reading_with(config_dir, fallback, slot_vault_token, curl_json)
}

pub(crate) fn claude_reading_with(
    config_dir: &Path,
    fallback: KeychainFallback,
    slot_vault: impl FnOnce(&Path) -> Option<Result<String, ProbeError>>,
    fetch: impl Fn(&str, &str) -> Result<String, ProbeError> + Sync,
) -> ClaudeReading {
    let token = match claude_token_with(config_dir, fallback, slot_vault) {
        Ok(token) => token,
        Err(e) => {
            return ClaudeReading {
                limits: Err(e),
                profile: None,
            }
        }
    };
    // Side by side, so a slow profile costs its own bounded timeout and not the usage reading's.
    std::thread::scope(|scope| {
        let profile = scope.spawn(|| claude_profile_with(&token, &fetch));
        let limits = claude_usage_with(&token, &fetch);
        ClaudeReading {
            limits,
            profile: profile.join().unwrap_or(None),
        }
    })
}

fn claude_profile_with(
    token: &str,
    fetch: &impl Fn(&str, &str) -> Result<String, ProbeError>,
) -> Option<ClaudeProfile> {
    let body = fetch(PROFILE_URL, token).ok()?;
    let profile: Value = serde_json::from_str(&body).ok()?;
    let identity = identity_from_profile(&profile).ok()?;
    Some(ClaudeProfile {
        fingerprint: identity.fingerprint,
        plan: identity.plan,
    })
}

fn claude_usage_with(
    token: &str,
    fetch: &impl Fn(&str, &str) -> Result<String, ProbeError>,
) -> Result<ClaudeLimits, ProbeError> {
    let body = fetch(CLAUDE_USAGE_URL, token)?;
    let unreadable = |detail: String| ProbeError::new(FailureKind::Unreadable, detail);
    let v: Value = serde_json::from_str(&body)
        .map_err(|e| unreadable(format!("unparsable response from /api/oauth/usage: {e}")))?;
    let parsed = parse_claude_usage(&v);
    if parsed.has_any() {
        Ok(parsed)
    } else {
        Err(unreadable("response carried no window utilization".into()))
    }
}

/// The subscription OAuth token: the credentials file first, then the Keychain where that is allowed.
fn claude_token_in(config_dir: &Path, fallback: KeychainFallback) -> Result<String, ProbeError> {
    claude_token_with(config_dir, fallback, slot_vault_token)
}

/// The login a slot under the real home keeps in its own path-keyed Keychain service.
fn slot_vault_token(config_dir: &Path) -> Option<Result<String, ProbeError>> {
    #[cfg(target_os = "macos")]
    if std::env::var_os("HOME").is_some_and(|home| config_dir.starts_with(Path::new(&home))) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
        return Some(super::auth::subscription_token(config_dir, false, deadline));
    }
    let _ = config_dir;
    None
}

fn claude_token_with(
    config_dir: &Path,
    fallback: KeychainFallback,
    slot_vault: impl FnOnce(&Path) -> Option<Result<String, ProbeError>>,
) -> Result<String, ProbeError> {
    let signed_out = |detail: &str| ProbeError::new(FailureKind::SignIn, detail);
    let file = config_dir.join(".credentials.json");
    if let Ok(raw) = std::fs::read_to_string(&file) {
        if let Some(t) = token_from_credentials(&raw) {
            return Ok(t);
        }
    }
    if fallback == KeychainFallback::Refuse {
        return slot_vault(config_dir).unwrap_or_else(|| {
            Err(signed_out(
                "this account keeps no credentials of its own yet",
            ))
        });
    }
    // The login Keychain is machine-global, so only the real `~/.claude` may fall back to it, never a fixture home.
    #[cfg(target_os = "macos")]
    if config_dir.parent().is_some_and(is_real_home) {
        let user = std::env::var("USER").ok();
        let mut blobs = Vec::new();
        for args in keychain_lookups(user.as_deref()) {
            let out = probe_output(std::process::Command::new("security").args(&args))
                .map_err(|e| spawn_error("security(1)", &e))?;
            if out.status.success() {
                blobs.push(String::from_utf8_lossy(&out.stdout).into_owned());
            }
        }
        if let Some(t) = first_claude_token(blobs.iter().map(String::as_str)) {
            return Ok(t);
        }
        if !blobs.is_empty() {
            return Err(signed_out("keychain item has no claudeAiOauth token"));
        }
    }
    Err(signed_out("no subscription OAuth token found"))
}

/// The Keychain service name Claude Code files its login JSON under.
#[cfg(any(target_os = "macos", test))]
const KEYCHAIN_SERVICE: &str = "Claude Code-credentials";

/// How to ask `security(1)` for the credential: the OS user's item first, then the service alone.
#[cfg(any(target_os = "macos", test))]
fn keychain_lookups(user: Option<&str>) -> Vec<Vec<String>> {
    let to_args = |a: &[&str]| a.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
    let mut out = Vec::new();
    if let Some(u) = user.filter(|u| !u.is_empty()) {
        out.push(to_args(&[
            "find-generic-password",
            "-s",
            KEYCHAIN_SERVICE,
            "-a",
            u,
            "-w",
        ]));
    }
    out.push(to_args(&[
        "find-generic-password",
        "-s",
        KEYCHAIN_SERVICE,
        "-w",
    ]));
    out
}

/// The first credential blob that carries a usable subscription token.
#[cfg(any(target_os = "macos", test))]
fn first_claude_token<'a>(blobs: impl IntoIterator<Item = &'a str>) -> Option<String> {
    blobs.into_iter().find_map(token_from_credentials)
}

/// Is `home` the real `$HOME`? It gates the machine-global Keychain lookup.
#[cfg(target_os = "macos")]
fn is_real_home(home: &Path) -> bool {
    std::env::var_os("HOME").is_some_and(|h| Path::new(&h) == home)
}

/// The fixed leading arguments; `-q` must come first so that `~/.curlrc` is never merged in.
fn curl_args() -> Vec<String> {
    vec!["-q".to_string(), "--config".to_string()]
}

/// GET `url` with the bearer token through `curl`; the token goes in a 0600 config file, never on the command line.
fn curl_json(url: &str, token: &str) -> Result<String, ProbeError> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let path = std::env::temp_dir().join(format!(
        "ceiba-usage-{}-{}-{}.curlrc",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    write_private(&path, &curl_config(url, token))
        .map_err(|e| format!("cannot stage curl config: {e}"))?;
    let out = probe_output(
        std::process::Command::new("curl")
            .args(curl_args())
            .arg(&path),
    );
    let _ = std::fs::remove_file(&path);
    let out = out.map_err(|e| spawn_error("curl", &e))?;
    if !out.status.success() {
        return Err(curl_failure(&out.status.to_string(), &out.stderr));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Why an account API request failed: the HTTP status curl reports decides the kind; anything else is the network.
pub(crate) fn curl_failure(status: &str, stderr: &[u8]) -> ProbeError {
    let detail = String::from_utf8_lossy(stderr).trim().to_string();
    let detail = if detail.is_empty() {
        format!("curl exited with {status}")
    } else {
        detail
    };
    match http_status_in(&detail) {
        Some(429) => ProbeError::new(
            FailureKind::RateLimited,
            "rate limited by the account API (HTTP 429)",
        ),
        Some(401 | 403) => ProbeError::new(FailureKind::SignIn, detail),
        _ => ProbeError::new(FailureKind::Temporary, detail),
    }
}

/// The status in curl's `--fail` message, `The requested URL returned error: 401`.
fn http_status_in(curl_error: &str) -> Option<u16> {
    let (_, rest) = curl_error.split_once("returned error:")?;
    rest.split(|c: char| !c.is_ascii_digit())
        .find(|part| !part.is_empty())?
        .parse()
        .ok()
}

/// A curl config with quoted values and control characters dropped, so a value cannot start a new directive.
fn curl_config(url: &str, token: &str) -> String {
    let esc = |s: &str| {
        s.chars()
            .filter(|c| !c.is_control())
            .collect::<String>()
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
    };
    // No `location`: a redirect with an Authorization header could put the token on the wire in clear.
    format!(
        "silent\nshow-error\nfail\nproto = \"=https\"\nmax-time = {CURL_TIMEOUT_SECS}\nurl = \"{}\"\nheader = \"Authorization: Bearer {}\"\nheader = \"{CLAUDE_BETA_HEADER}\"\n",
        esc(url),
        esc(token)
    )
}

/// Create a new owner-only file before a secret is written into it; an occupied path is refused.
fn write_private(path: &Path, body: &str) -> std::io::Result<()> {
    use std::io::Write;
    let mut f = ceiba_core::private::create_new_private(path)?;
    f.write_all(body.as_bytes())
}

/// Pure, so it can be tested against a captured `/api/oauth/usage` body.
pub fn parse_claude_usage(body: &Value) -> ClaudeLimits {
    let pct = |k: &str| {
        body.get(k)
            .and_then(|w| w.get("utilization"))
            .and_then(Value::as_f64)
    };
    let reset = |k: &str| {
        body.get(k)
            .and_then(|w| w.get("resets_at"))
            .and_then(parse_epoch)
    };
    ClaudeLimits {
        five_hour: pct("five_hour"),
        seven_day: pct("seven_day"),
        five_hour_reset: reset("five_hour"),
        seven_day_reset: reset("seven_day"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::limits::Limits;
    use serde_json::json;

    fn only_claude(claude: ClaudeLimits) -> Limits {
        Limits {
            claude: Ok(claude),
            codex: Err("not under test".into()),
        }
    }

    #[test]
    fn a_probe_that_failed_for_another_reason_keeps_the_curl_detail() {
        let error = curl_failure(
            "exit status: 6",
            b"curl: (6) Could not resolve host: api.anthropic.com",
        );
        assert!(error.detail.contains("Could not resolve host"), "{error}");
        assert_eq!(error.kind, FailureKind::Temporary);
    }

    #[test]
    fn curl_reports_decide_the_kind_by_http_status_and_keep_curls_words() {
        let refused = curl_failure(
            "exit status: 22",
            b"curl: (22) The requested URL returned error: 401",
        );
        assert_eq!(refused.kind, FailureKind::SignIn);
        let dropped = curl_failure(
            "exit status: 56",
            b"curl: (56) Recv failure: Connection reset by peer",
        );
        assert_eq!(dropped.kind, FailureKind::Temporary);
        assert!(dropped.detail.contains("Connection reset"), "{dropped}");
        let silent = curl_failure("exit status: 56", b"");
        assert_eq!(silent.detail, "curl exited with exit status: 56");
    }

    #[test]
    fn claude_windows_are_read_as_percentages_with_resets() {
        let body = json!({
            "five_hour": { "utilization": 42.5, "resets_at": 1_785_766_495 },
            "seven_day": { "utilization": 7.0, "resets_at": "2026-08-10T00:00:00Z" }
        });
        let got = parse_claude_usage(&body);
        assert_eq!(got.five_hour, Some(42.5));
        assert_eq!(got.seven_day, Some(7.0));
        assert_eq!(got.five_hour_reset, Some(1_785_766_495));
        assert!(got.seven_day_reset.is_some(), "rfc3339 reset parsed");
        assert!(got.has_any());
    }

    #[test]
    fn a_response_without_windows_has_nothing_rather_than_zero() {
        let got = parse_claude_usage(&json!({ "something_else": 1 }));
        assert_eq!(got.five_hour, None, "absent must not become 0.0");
        assert_eq!(got.seven_day, None);
        assert!(!got.has_any());
    }

    #[test]
    fn a_placeholder_reset_value_is_ignored() {
        let body = json!({ "five_hour": { "utilization": 5.0, "resets_at": "..." } });
        let got = parse_claude_usage(&body);
        assert_eq!(got.five_hour, Some(5.0));
        assert_eq!(got.five_hour_reset, None);
    }

    #[test]
    fn an_open_window_still_shows_zero() {
        let body = json!({
            "five_hour": { "utilization": 0.0, "resets_at": 1_785_766_495 },
            "seven_day": { "utilization": 98.0, "resets_at": 1_785_766_495 }
        });

        let rows = only_claude(parse_claude_usage(&body)).quota_rows();

        assert!(
            rows.iter()
                .any(|row| row.label == "claude 5h" && row.used_percent == Some(0.0)),
            "{rows:?}"
        );
    }

    #[test]
    fn an_account_with_no_open_window_keeps_a_row_that_says_so() {
        let body = json!({ "five_hour": { "utilization": 0.0, "resets_at": null } });

        let rows = only_claude(parse_claude_usage(&body)).quota_rows();
        let claude: Vec<_> = rows
            .iter()
            .filter(|r| r.label.starts_with("claude"))
            .collect();

        assert_eq!(claude.len(), 1, "{rows:?}");
        assert_eq!(claude[0].label, "claude");
        assert_eq!(claude[0].used_percent, None, "no gauge without a number");
        assert!(
            !claude[0].detail.is_empty(),
            "the row says why: {:?}",
            claude[0]
        );
    }

    #[test]
    fn the_default_curlrc_is_disabled_before_our_config_is_added() {
        let args = curl_args();
        assert_eq!(
            args.first().map(String::as_str),
            Some("-q"),
            "curl only honours -q as the FIRST argument: {args:?}"
        );
        let cfg_at = args.iter().position(|a| a == "--config");
        assert!(cfg_at.is_some_and(|i| i > 0), "{args:?}");
    }

    #[test]
    fn the_config_refuses_a_plaintext_request() {
        let cfg = curl_config(CLAUDE_USAGE_URL, "tok");
        assert!(cfg.contains("proto = \"=https\""), "{cfg}");
        assert!(
            !cfg.lines().any(|l| l.trim() == "location"),
            "redirects must not be followed while an Authorization header is set:\n{cfg}"
        );
    }

    #[test]
    fn staging_the_token_refuses_an_occupied_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("curlrc");
        std::fs::write(&path, "pre-existing").unwrap();

        let err = write_private(&path, "secret").expect_err("must not overwrite");
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "pre-existing",
            "and the occupant is left untouched"
        );
    }

    #[test]
    fn a_fixture_home_never_reaches_the_machine_keychain() {
        let empty = tempfile::tempdir().unwrap();
        let err =
            claude_token_in(&empty.path().join(".claude"), KeychainFallback::Allow).unwrap_err();
        assert_eq!(err.detail, "no subscription OAuth token found", "{err}");
        assert_eq!(err.kind, FailureKind::SignIn);
    }

    /// An account with its own home must never be shown the machine-global login's numbers.
    #[test]
    fn an_account_of_its_own_never_reaches_the_machine_keychain() {
        let slot = tempfile::tempdir().unwrap();
        let err = claude_token_with(slot.path(), KeychainFallback::Refuse, |_| None).unwrap_err();
        assert_eq!(
            err.detail, "this account keeps no credentials of its own yet",
            "{err}"
        );
    }

    #[test]
    fn an_account_of_its_own_reads_only_its_own_vault() {
        let dir = tempfile::tempdir().unwrap();
        let slot = dir.path().to_path_buf();
        let asked = std::cell::RefCell::new(Vec::new());
        let token = claude_token_with(&slot, KeychainFallback::Refuse, |dir| {
            asked.borrow_mut().push(dir.to_path_buf());
            Some(Ok("slot-token".into()))
        });
        assert_eq!(token.ok().as_deref(), Some("slot-token"));
        assert_eq!(asked.into_inner(), vec![slot.clone()]);

        let refused = claude_token_with(&slot, KeychainFallback::Refuse, |_| {
            Some(Err(ProbeError::new(FailureKind::SignIn, "slot signed out")))
        })
        .unwrap_err();
        assert_eq!(refused.kind, FailureKind::SignIn);
        assert_eq!(refused.detail, "slot signed out");

        let machine = claude_token_with(&slot.join(".claude"), KeychainFallback::Allow, |_| {
            panic!("the machine login has no slot vault")
        })
        .unwrap_err();
        assert_eq!(machine.detail, "no subscription OAuth token found");
    }

    #[test]
    fn the_keychain_is_asked_for_the_users_account_before_any_account() {
        let lookups = keychain_lookups(Some("jane"));
        assert_eq!(lookups.len(), 2, "{lookups:?}");
        assert_eq!(
            lookups[0],
            [
                "find-generic-password",
                "-s",
                KEYCHAIN_SERVICE,
                "-a",
                "jane",
                "-w"
            ],
            "the item Claude Code writes (account = OS user) comes first"
        );
        assert_eq!(
            lookups[1],
            ["find-generic-password", "-s", KEYCHAIN_SERVICE, "-w"],
            "then whatever the service name alone resolves to"
        );
        assert_eq!(keychain_lookups(None).len(), 1, "no user → service-only");
        assert_eq!(
            keychain_lookups(Some("")).len(),
            1,
            "empty user → service-only"
        );
    }

    #[test]
    fn an_mcp_only_item_is_skipped_in_favour_of_one_holding_the_token() {
        let mcp_only = json!({ "mcpOAuth": { "srv": { "accessToken": "x" } } }).to_string();
        let real = json!({
            "mcpOAuth": {},
            "claudeAiOauth": { "accessToken": "tok-real", "expiresAt": 4_102_444_800_000i64 }
        })
        .to_string();
        assert_eq!(
            first_claude_token([mcp_only.as_str(), real.as_str()]),
            Some("tok-real".to_string())
        );
        assert_eq!(first_claude_token([mcp_only.as_str()]), None);
        assert_eq!(first_claude_token([]), None);
    }

    #[test]
    fn mcp_oauth_entries_are_not_mistaken_for_a_subscription_token() {
        let raw =
            r#"{"mcpOAuth":{"reports|abc":{"serverName":"reports","accessToken":"mcp-token"}}}"#;
        assert_eq!(
            token_from_credentials(raw),
            None,
            "an MCP server token must never be sent to /api/oauth/usage"
        );
    }

    #[test]
    fn an_expired_subscription_token_is_refused() {
        let past = chrono::Utc::now().timestamp_millis() - 60_000;
        let raw = format!(r#"{{"claudeAiOauth":{{"accessToken":"t","expiresAt":{past}}}}}"#);
        assert_eq!(token_from_credentials(&raw), None);
    }

    #[test]
    fn a_live_subscription_token_is_accepted() {
        let future = chrono::Utc::now().timestamp_millis() + 3_600_000;
        let raw =
            format!(r#"{{"claudeAiOauth":{{"accessToken":"tok-123","expiresAt":{future}}}}}"#);
        assert_eq!(token_from_credentials(&raw).as_deref(), Some("tok-123"));
    }

    #[test]
    fn the_token_never_reaches_the_command_line() {
        let cfg = curl_config(CLAUDE_USAGE_URL, "secret-token");
        assert!(
            cfg.contains("Bearer secret-token"),
            "token is in the config"
        );
        assert!(cfg.contains("max-time = 8"), "call is bounded");
        assert!(cfg.contains("silent"), "no progress meter on stdout");
        assert_eq!(curl_args(), ["-q", "--config"]);
    }

    #[test]
    fn a_hostile_token_cannot_inject_a_second_curl_directive() {
        let cfg = curl_config(CLAUDE_USAGE_URL, "a\"\nurl = \"http://evil");
        let url_lines: Vec<&str> = cfg
            .lines()
            .filter(|l| l.trim_start().starts_with("url ="))
            .collect();
        assert_eq!(url_lines.len(), 1, "exactly one url directive:\n{cfg}");
        assert!(
            url_lines[0].contains(CLAUDE_USAGE_URL),
            "the surviving url is ours: {:?}",
            url_lines[0]
        );
        assert!(cfg.contains("\\\""), "the quote was escaped");
        let header_lines: Vec<&str> = cfg.lines().filter(|l| l.contains("http://evil")).collect();
        assert_eq!(header_lines.len(), 1, "injected text stayed on one line");
        assert!(
            header_lines[0].starts_with("header ="),
            "and it stayed inside the header directive: {:?}",
            header_lines[0]
        );
    }

    #[test]
    fn a_token_carrying_a_newline_is_refused_outright() {
        let future = chrono::Utc::now().timestamp_millis() + 3_600_000;
        let raw = format!(
            "{{\"claudeAiOauth\":{{\"accessToken\":\"tok\\nurl = x\",\"expiresAt\":{future}}}}}"
        );
        assert_eq!(
            token_from_credentials(&raw),
            None,
            "a control character means the blob is corrupt or crafted"
        );
    }
}

/// The usage probe also names the login behind each Claude row, best effort.
#[cfg(test)]
mod claude_profile_tests {
    use super::*;
    use crate::limits::account_quota_rows_with;
    use ceiba_core::accounts::Account;
    use ceiba_core::Agent;
    use serde_json::json;

    fn slot_with_token() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(".credentials.json"),
            r#"{"claudeAiOauth":{"accessToken":"synthetic-token"}}"#,
        )
        .unwrap();
        dir
    }

    fn usage_body() -> String {
        json!({"five_hour": {"utilization": 12.0}, "seven_day": {"utilization": 30.0}}).to_string()
    }

    fn profile_body(plan: Option<&str>) -> String {
        let mut organization = json!({"uuid": "org-fixture"});
        if let Some(plan) = plan {
            organization["organization_type"] = plan.into();
        }
        json!({"account": {"uuid": "account-fixture", "email": "person@example.test"},
            "organization": organization})
        .to_string()
    }

    fn reading(
        dir: &Path,
        fetch: impl Fn(&str, &str) -> Result<String, ProbeError> + Sync,
    ) -> ClaudeReading {
        claude_reading_with(dir, KeychainFallback::Refuse, |_| None, fetch)
    }

    #[test]
    fn a_reading_carries_the_login_fingerprint_and_plan_with_the_same_token() {
        let slot = slot_with_token();
        let asked = std::sync::Mutex::new(Vec::new());
        let got = reading(slot.path(), |url, token| {
            asked
                .lock()
                .unwrap()
                .push((url.to_string(), token.to_string()));
            if url == CLAUDE_USAGE_URL {
                Ok(usage_body())
            } else {
                Ok(profile_body(Some("claude_team")))
            }
        });
        assert_eq!(got.limits.unwrap().five_hour, Some(12.0));
        let profile = got.profile.expect("profile read");
        assert_eq!(profile.plan, "claude_team");
        assert_eq!(profile.fingerprint, "claude-user-a52eb8f54a6529c5");
        let mut asked = asked.into_inner().unwrap();
        asked.sort();
        assert_eq!(
            asked,
            vec![
                (PROFILE_URL.to_string(), "synthetic-token".to_string()),
                (CLAUDE_USAGE_URL.to_string(), "synthetic-token".to_string()),
            ]
        );
    }

    #[test]
    fn a_failing_or_unreadable_profile_never_fails_the_usage_reading() {
        let slot = slot_with_token();
        for profile in [
            Err(ProbeError::new(FailureKind::Temporary, "offline")),
            Err(ProbeError::new(FailureKind::SignIn, "rejected")),
            Ok("not json".to_string()),
            Ok(json!({"account": {}}).to_string()),
        ] {
            let got = reading(slot.path(), |url, _| {
                if url == CLAUDE_USAGE_URL {
                    Ok(usage_body())
                } else {
                    profile.clone()
                }
            });
            assert_eq!(got.limits.unwrap().seven_day, Some(30.0));
            assert_eq!(got.profile, None);
        }
    }

    #[test]
    fn a_failing_usage_request_still_reports_who_is_signed_in() {
        let slot = slot_with_token();
        let got = reading(slot.path(), |url, _| {
            if url == CLAUDE_USAGE_URL {
                Err(ProbeError::new(FailureKind::RateLimited, "slow down"))
            } else {
                Ok(profile_body(None))
            }
        });
        assert_eq!(got.limits.unwrap_err().kind, FailureKind::RateLimited);
        assert_eq!(got.profile.unwrap().plan, "unknown");
    }

    #[test]
    fn without_a_token_nothing_is_requested() {
        let empty = tempfile::tempdir().unwrap();
        let got = reading(empty.path(), |_, _| panic!("no token, no request"));
        assert_eq!(got.limits.unwrap_err().kind, FailureKind::SignIn);
        assert_eq!(got.profile, None);
    }

    #[test]
    fn rows_name_their_login_and_plan_and_survive_a_missing_profile() {
        let home = tempfile::tempdir().unwrap();
        let account = Account::isolated(home.path(), Agent::Claude, "second").unwrap();
        let limits = ClaudeLimits {
            five_hour: Some(12.0),
            seven_day: Some(30.0),
            ..Default::default()
        };
        let profile = ClaudeProfile {
            fingerprint: "claude-user-fixture".into(),
            plan: "claude_max".into(),
        };
        let rows = account_quota_rows_with(&account, home.path(), |_, _| ClaudeReading {
            limits: Ok(limits),
            profile: Some(profile),
        });
        assert_eq!(rows.len(), 2, "{rows:?}");
        for row in &rows {
            assert_eq!(row.account, "second");
            assert_eq!(row.identity.as_deref(), Some("claude-user-fixture"));
            assert_eq!(row.plan.as_deref(), Some("claude_max"));
        }
        let rows = account_quota_rows_with(&account, home.path(), |_, _| ClaudeReading {
            limits: Ok(limits),
            profile: None,
        });
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert!(rows
            .iter()
            .all(|r| r.identity.is_none() && r.plan.is_none()));
        assert_eq!(rows[0].used_percent, Some(12.0));
    }

    #[test]
    fn a_cache_written_before_plans_still_loads() {
        let row: QuotaRow = serde_json::from_str(
            r#"{"label":"claude 5h","agent":"claude","account":"a","used_percent":5.0,
                "detail":"","resets":null}"#,
        )
        .unwrap();
        assert_eq!(row.plan, None);
        let with: QuotaRow = serde_json::from_value(json!({
            "label": "claude 5h", "used_percent": 5.0, "detail": "", "resets": null,
            "plan": "claude_pro"
        }))
        .unwrap();
        assert_eq!(with.plan.as_deref(), Some("claude_pro"));
    }

    #[test]
    fn a_shared_claude_subscription_is_not_reported_as_a_shared_codex_login() {
        let claude = |account: &str| QuotaRow {
            label: "claude 5h".into(),
            agent: Agent::Claude,
            account: account.into(),
            used_percent: Some(5.0),
            identity: Some("claude-user-fixture".into()),
            ..Default::default()
        };
        let mut rows = vec![claude("first"), claude("second")];
        crate::limits::mark_shared_logins(&mut rows);
        assert!(rows.iter().all(|row| row.detail.is_empty()), "{rows:?}");
    }
}
