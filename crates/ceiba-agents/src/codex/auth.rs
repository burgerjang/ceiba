//! Which ChatGPT account a `CODEX_HOME` is signed in to, read from the app-server's `account/read`.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;
use std::process::Command;

use serde_json::Value;

use super::limits::{codex_rpc_failure, rpc_error, run_codex_app_server, CODEX_APP_SERVER_TIMEOUT};
use crate::limits::{AccountIdentity, FailureKind, ProbeError};

/// The command that says whether a home holds a login, and the phrase of its answer when it holds none.
pub(crate) const WHOAMI: (&[&str], &str) = (&["login", "status"], "not logged in");

/// Refresh and read this home's account within the bounded app-server deadline.
pub fn codex_account_in(codex_home: &Path) -> Result<AccountIdentity, ProbeError> {
    let mut command = Command::new("codex");
    let (account, quota) =
        run_codex_app_server(&mut command, codex_home, CODEX_APP_SERVER_TIMEOUT, 3)?;
    codex_account_from_exchange(&account, quota.as_ref())
}

/// The opaque identity Codex reports for this exact `CODEX_HOME`.
pub fn codex_identity_in(codex_home: &Path) -> Result<String, ProbeError> {
    codex_account_in(codex_home).map(|identity| identity.fingerprint)
}

#[cfg(test)]
fn codex_identity_in_with(
    mut command: Command,
    codex_home: &Path,
    timeout: std::time::Duration,
) -> Result<String, ProbeError> {
    let (account, quota) = run_codex_app_server(&mut command, codex_home, timeout, 3)?;
    codex_account_from_exchange(&account, quota.as_ref()).map(|identity| identity.fingerprint)
}

/// The fingerprint of an app-server exchange, the same one stored account bindings use.
pub fn codex_exchange_fingerprint(
    account_response: &Value,
    quota_response: Option<&Value>,
) -> Result<String, ProbeError> {
    codex_account_from_exchange(account_response, quota_response)
        .map(|identity| identity.fingerprint)
}

fn codex_account_from_exchange(
    response: &Value,
    quota_response: Option<&Value>,
) -> Result<AccountIdentity, ProbeError> {
    if let Some(error) = rpc_error(response) {
        return Err(codex_rpc_failure(error, "identity"));
    }
    let unreadable = || ProbeError::new(FailureKind::Unreadable, "Codex identity unavailable");
    let result = response.get("result").ok_or_else(unreadable)?;
    let account = result.get("account").ok_or_else(unreadable)?;
    if account.is_null() {
        return Err(ProbeError::new(
            FailureKind::SignIn,
            "Codex account sign-in required",
        ));
    }
    if account.get("type").and_then(Value::as_str) != Some("chatgpt") {
        return Err(unreadable());
    }
    let email = account
        .get("email")
        .and_then(Value::as_str)
        .filter(|email| !email.chars().any(char::is_control))
        .map(|email| email.trim().to_lowercase())
        .filter(|email| !email.is_empty())
        .ok_or_else(unreadable)?;
    // Only an older server without `workspaceRouting` may take the workspace from the quota answer.
    let quota_workspace = quota_response
        .filter(|response| rpc_error(response).is_none())
        .and_then(|response| response.pointer("/result/accountId"))
        .and_then(Value::as_str);
    let workspace = match result.get("workspaceRouting") {
        Some(routing) => routing.get("chatgptAccountId").and_then(Value::as_str),
        None => quota_workspace,
    }
    .filter(|workspace| !workspace.trim().is_empty() && !workspace.chars().any(char::is_control))
    .ok_or_else(unreadable)?;
    if quota_workspace.is_some_and(|quota_workspace| quota_workspace != workspace) {
        return Err(unreadable());
    }
    Ok(AccountIdentity {
        fingerprint: codex_identity_fingerprint(workspace, &email),
        email,
        workspace: workspace.to_string(),
        plan: "unknown".to_string(),
    })
}

/// The workspace and normalized email hash that stored bindings were made with.
pub(crate) fn codex_identity_fingerprint(workspace: &str, email: &str) -> String {
    let mut hash = DefaultHasher::new();
    (workspace, email).hash(&mut hash);
    format!("codex-user-{:016x}", hash.finish())
}

#[cfg(all(test, unix))]
mod codex_auth_probe_tests {
    use super::*;
    use crate::codex::limits::tests::{fake_codex, fake_codex_script};
    use crate::codex::limits::{
        codex_app_server_limits_with, codex_limits_from_exchange, wait_for_json_rpc_id,
    };
    use crate::limits::mark_shared_logins;
    use crate::limits::QuotaRow;
    use serde_json::json;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    fn identity_probe(account: Value, quota: Value) -> Result<String, ProbeError> {
        let fake = fake_codex_script(&format!(
            r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*) printf '%s\n' '{{"id":1,"result":{{}}}}' ;;
    *'"method":"account/rateLimits/read"'*)
      printf '%s\n' '{quota}'
      printf '%s\n' '{account}'
      ;;
  esac
done
"#
        ));
        let home = tempfile::tempdir().unwrap();
        codex_identity_in_with(fake_codex(&fake), home.path(), CODEX_APP_SERVER_TIMEOUT)
    }

    fn account_response() -> Value {
        json!({"id": 3, "result": {
            "account": {"type": "chatgpt", "email": " ONE@example.com ", "planType": "business"},
            "requiresOpenaiAuth": true,
            "workspaceRouting": {"chatgptAccountId": "workspace-shared", "backendOrigin": "https://example.com", "accountRoutingOverride": null}
        }})
    }

    fn quota_response() -> Value {
        json!({"id": 2, "result": {
            "accountId": "workspace-shared", "rateLimits": {"primary": {"usedPercent": 5}}
        }})
    }

    #[test]
    fn identity_waits_for_account_read_beyond_the_quota_grace() {
        let fake = fake_codex_script(&format!(
            r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*) printf '%s\n' '{{"id":1,"result":{{}}}}' ;;
    *'"method":"account/rateLimits/read"'*)
      printf '%s\n' '{}'
      sleep 0.8
      printf '%s\n' '{}'
      ;;
  esac
done
"#,
            quota_response(),
            account_response()
        ));
        let home = tempfile::tempdir().unwrap();
        let identity =
            codex_identity_in_with(fake_codex(&fake), home.path(), CODEX_APP_SERVER_TIMEOUT)
                .expect("account/read is required even after the optional quota grace expires");
        let old = codex_limits_from_exchange(&quota_response(), Some(&account_response())).unwrap();
        assert_eq!(Some(identity), old.user);
    }

    #[test]
    fn identity_with_workspace_routing_survives_quota_errors() {
        for message in [
            "quota service unavailable",
            "authentication required for quota",
        ] {
            let identity = identity_probe(
                account_response(),
                json!({"id": 2, "error": {"message": message}}),
            )
            .expect("workspace identity does not require a successful quota response");
            let old =
                codex_limits_from_exchange(&quota_response(), Some(&account_response())).unwrap();
            assert_eq!(Some(identity), old.user);
        }
    }

    #[test]
    fn a_null_account_requires_sign_in_even_when_quota_succeeds() {
        let error = identity_probe(
            json!({"id": 3, "result": {"account": null, "requiresOpenaiAuth": true}}),
            quota_response(),
        )
        .unwrap_err();
        assert_eq!(error.kind, FailureKind::SignIn);
    }

    #[test]
    fn api_keys_and_incomplete_identity_are_unreadable() {
        for account in [
            json!({"id": 3, "result": {"account": {"type": "apiKey", "email": "one@example.com"}}}),
            json!({"id": 3, "result": {"account": {"type": "chatgpt"}}}),
            json!({"id": 3, "result": {"account": {"type": "chatgpt", "email": " "}}}),
            json!({"id": 3, "result": {}}),
        ] {
            assert_eq!(
                identity_probe(account, quota_response()).unwrap_err().kind,
                FailureKind::Unreadable
            );
        }
        let mut quota = quota_response();
        quota["result"].as_object_mut().unwrap().remove("accountId");
        let mut account = account_response();
        account["result"]
            .as_object_mut()
            .unwrap()
            .remove("workspaceRouting");
        assert_eq!(
            identity_probe(account, quota).unwrap_err().kind,
            FailureKind::Unreadable,
            "email alone must never identify a workspace"
        );
    }

    #[test]
    fn identity_rejects_control_characters_before_normalization_or_hashing() {
        for control in ['\n', '\t', '\r', '\u{1b}', '\u{7f}', '\u{85}'] {
            let mut account = account_response();
            account["result"]["account"]["email"] = format!("{control}one@example.com").into();
            assert_eq!(
                identity_probe(account, quota_response()).unwrap_err().kind,
                FailureKind::Unreadable
            );
            let mut account = account_response();
            let workspace = format!("workspace-shared{control}");
            account["result"]["workspaceRouting"]["chatgptAccountId"] = workspace.clone().into();
            let mut quota = quota_response();
            quota["result"]["accountId"] = workspace.into();
            assert_eq!(
                identity_probe(account, quota).unwrap_err().kind,
                FailureKind::Unreadable
            );
        }
    }

    #[test]
    fn identity_rejects_conflicting_routing_and_quota_workspaces() {
        let mut quota = quota_response();
        quota["result"]["accountId"] = "workspace-other".into();
        assert_eq!(
            identity_probe(account_response(), quota).unwrap_err().kind,
            FailureKind::Unreadable
        );
    }

    #[test]
    fn queued_quota_is_checked_when_account_arrives_first() {
        let (tx, rx) = mpsc::channel();
        tx.send(account_response().to_string()).unwrap();
        let mut quota = quota_response();
        quota["result"]["accountId"] = "workspace-other".into();
        tx.send(quota.to_string()).unwrap();
        let mut child = Command::new("sh").args(["-c", "exit 0"]).spawn().unwrap();
        let exchange = wait_for_json_rpc_id(
            &mut child,
            &rx,
            Instant::now(),
            CODEX_APP_SERVER_TIMEOUT,
            3,
            Some(2),
            None,
        );
        child.wait().unwrap();
        let (account, quota) = exchange.unwrap();
        assert_eq!(
            codex_account_from_exchange(&account, quota.as_ref())
                .unwrap_err()
                .kind,
            FailureKind::Unreadable
        );
    }

    #[test]
    fn account_details_preserve_existing_fingerprint_bindings() {
        let modern = codex_account_from_exchange(&account_response(), None).unwrap();
        assert_eq!(
            modern,
            AccountIdentity {
                fingerprint: "codex-user-48ba19b0360d2c16".into(),
                email: "one@example.com".into(),
                workspace: "workspace-shared".into(),
                plan: "unknown".into(),
            }
        );
        assert_eq!(
            codex_exchange_fingerprint(&account_response(), None).unwrap(),
            modern.fingerprint
        );
        let mut legacy = account_response();
        legacy["result"]
            .as_object_mut()
            .unwrap()
            .remove("workspaceRouting");
        assert_eq!(
            codex_account_from_exchange(&legacy, Some(&quota_response())).unwrap(),
            modern
        );
        let old = codex_limits_from_exchange(&quota_response(), Some(&legacy)).unwrap();
        assert_eq!(old.user.as_deref(), Some(modern.fingerprint.as_str()));

        let mut another_user = account_response();
        another_user["result"]["account"]["email"] = "two@example.com".into();
        let other = codex_account_from_exchange(&another_user, None).unwrap();
        assert_ne!(other.fingerprint, modern.fingerprint);
        let mut another_workspace = account_response();
        another_workspace["result"]["workspaceRouting"]["chatgptAccountId"] =
            "workspace-other".into();
        let other = codex_account_from_exchange(&another_workspace, None).unwrap();
        assert_ne!(other.fingerprint, modern.fingerprint);
    }

    #[test]
    fn incomplete_modern_workspace_routing_never_uses_the_legacy_fallback() {
        for routing in [
            Value::Null,
            json!({}),
            json!({"chatgptAccountId": null}),
            json!({"chatgptAccountId": " "}),
            json!({"chatgptAccountId": 123}),
        ] {
            let mut account = account_response();
            account["result"]["workspaceRouting"] = routing;
            assert_eq!(
                identity_probe(account, quota_response()).unwrap_err().kind,
                FailureKind::Unreadable
            );
        }
    }

    #[test]
    fn legacy_workspace_fallback_waits_beyond_the_quota_grace() {
        let mut legacy = account_response();
        legacy["result"]
            .as_object_mut()
            .unwrap()
            .remove("workspaceRouting");
        let fake = fake_codex_script(&format!(
            r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*) printf '%s\n' '{{"id":1,"result":{{}}}}' ;;
    *'"method":"account/read"'*) printf '%s\n' '{legacy}' ;;
    *'"method":"account/rateLimits/read"'*)
      sleep 0.8
      printf '%s\n' '{{"id":2,"result":{{"accountId":"workspace-shared"}}}}'
      ;;
  esac
done
"#
        ));
        let home = tempfile::tempdir().unwrap();
        assert_eq!(
            codex_identity_in_with(fake_codex(&fake), home.path(), CODEX_APP_SERVER_TIMEOUT,)
                .unwrap(),
            "codex-user-48ba19b0360d2c16"
        );
    }

    #[test]
    fn account_errors_are_typed_without_exposing_provider_payloads() {
        for (message, kind) in [
            ("secret-provider-token", FailureKind::Temporary),
            (
                "authentication required secret-provider-token",
                FailureKind::SignIn,
            ),
        ] {
            let error = identity_probe(
                json!({"id": 3, "error": {"message": message, "data": "secret-provider-token"}}),
                quota_response(),
            )
            .unwrap_err();
            assert_eq!(error.kind, kind);
            assert!(!error.detail.contains("secret"));
        }
        let home = tempfile::tempdir().unwrap();
        let error = codex_identity_in_with(
            Command::new(home.path().join("secret-missing-binary")),
            home.path(),
            Duration::from_millis(100),
        )
        .unwrap_err();
        assert_eq!(error.kind, FailureKind::NotInstalled);
        assert_eq!(error.detail, "cannot start codex app-server");
    }

    #[test]
    fn auth_probes_strip_ambient_tokens_and_clean_up_the_process_group() {
        assert_eq!(CODEX_APP_SERVER_TIMEOUT, Duration::from_secs(8));
        for outcome in [
            "success",
            "account-error",
            "timeout",
            "closed",
            "legacy-timeout",
        ] {
            let account = match outcome {
                "success" => account_response(),
                "account-error" => json!({"id": 3, "error": {"message": "secret-provider-token"}}),
                "legacy-timeout" => {
                    let mut account = account_response();
                    account["result"]
                        .as_object_mut()
                        .unwrap()
                        .remove("workspaceRouting");
                    account
                }
                _ => Value::Null,
            };
            let fake = fake_codex_script(&format!(
                r#"#!/bin/sh
[ "$#" -eq 2 ] && [ "$1" = app-server ] && [ "$2" = --stdio ] || exit 91
[ -z "${{CODEX_ACCESS_TOKEN+x}}${{CODEX_API_KEY+x}}${{OPENAI_API_KEY+x}}" ] || exit 92
sleep 30 &
helper=$!
printf '%s\n' "$$" "$helper" > "$CODEX_HOME/probe-pids"
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$CODEX_HOME/probe-requests"
  case "$line" in
    *'"method":"initialize"'*) printf '%s\n' '{{"id":1,"result":{{}}}}' ;;
    *'"method":"account/read"'*)
      [ '{outcome}' != closed ] || exit 0
      [ '{account}' = null ] || printf '%s\n' '{account}'
      ;;
    *'"method":"account/rateLimits/read"'*)
      [ '{outcome}' != timeout ] || printf '%s\n' '{}'
      ;;
  esac
done
"#,
                quota_response()
            ));
            let home = tempfile::tempdir().unwrap();
            let mut command = fake_codex(&fake);
            command
                .env("CODEX_HOME", "wrong-home")
                .env("CODEX_ACCESS_TOKEN", "secret-access-token")
                .env("CODEX_API_KEY", "secret-codex-key")
                .env("OPENAI_API_KEY", "secret-openai-key");
            let timeout = if outcome == "timeout" || outcome == "legacy-timeout" {
                Duration::from_secs(1)
            } else {
                CODEX_APP_SERVER_TIMEOUT
            };
            let start = Instant::now();
            let result = run_codex_app_server(&mut command, home.path(), timeout, 3)
                .and_then(|(account, quota)| codex_account_from_exchange(&account, quota.as_ref()));
            let requests = std::fs::read_to_string(home.path().join("probe-requests")).unwrap();
            assert!(
                start.elapsed() < timeout + Duration::from_secs(2),
                "{outcome}: elapsed={:?}, result={result:?}, requests={requests}",
                start.elapsed()
            );
            assert!(
                requests.lines().any(|line| {
                    let request: Value = serde_json::from_str(line).unwrap();
                    request["method"] == "account/read" && request["params"]["refreshToken"] == true
                }),
                "{outcome}: {requests}"
            );
            if outcome == "success" {
                assert_eq!(result.expect(&requests).workspace, "workspace-shared");
            } else {
                let error = result.unwrap_err();
                assert_eq!(error.kind, FailureKind::Temporary, "{outcome}");
                assert!(!error.detail.contains("secret"));
                if outcome == "timeout" || outcome == "legacy-timeout" {
                    assert!(start.elapsed() >= timeout);
                }
            }
            let pids = std::fs::read_to_string(home.path().join("probe-pids")).unwrap();
            for pid in pids.lines() {
                let stopped = (0..100).any(|_| {
                    let output = Command::new("ps")
                        .args(["-o", "stat=", "-p", pid])
                        .output()
                        .unwrap();
                    let state = String::from_utf8_lossy(&output.stdout);
                    if state.trim().is_empty() || state.trim_start().starts_with('Z') {
                        true
                    } else {
                        std::thread::sleep(Duration::from_millis(10));
                        false
                    }
                });
                assert!(stopped, "{outcome} left probe process {pid} running");
            }
        }
    }

    #[test]
    fn identity_requests_a_token_refresh() {
        let fake = fake_codex_script(&format!(
            r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*) printf '%s\n' '{{"id":1,"result":{{}}}}' ;;
    *'"method":"account/read"'*)
      printf '%s\n' "$line" > "$CODEX_HOME/account-request"
      printf '%s\n' '{}'
      ;;
    *'"method":"account/rateLimits/read"'*) printf '%s\n' '{}' ;;
  esac
done
"#,
            account_response(),
            quota_response()
        ));
        let home = tempfile::tempdir().unwrap();
        codex_identity_in_with(fake_codex(&fake), home.path(), CODEX_APP_SERVER_TIMEOUT).unwrap();
        let request: Value = serde_json::from_str(
            &std::fs::read_to_string(home.path().join("account-request")).unwrap(),
        )
        .unwrap();
        assert_eq!(request["params"]["refreshToken"], true);
    }

    fn codex_row(account: &str, identity: Option<&str>, used: f64) -> QuotaRow {
        QuotaRow {
            label: "codex weekly".into(),
            agent: ceiba_core::Agent::Codex,
            account: account.into(),
            used_percent: Some(used),
            detail: "detail".into(),
            resets: Some("09-26".into()),
            identity: identity.map(str::to_string),
            ..QuotaRow::default()
        }
    }

    #[test]
    fn two_people_in_one_workspace_keep_their_own_usage() {
        let response = json!({"result": {
            "accountId": "workspace-shared",
            "rateLimits": {"primary": {"usedPercent": 5, "windowDurationMins": 10080}}
        }});
        let account = |email: &str| {
            json!({"result": {"account": {
                "type": "chatgpt", "email": email, "planType": "business"
            }}})
        };
        let first =
            codex_limits_from_exchange(&response, Some(&account("one@example.com"))).unwrap();
        let second =
            codex_limits_from_exchange(&response, Some(&account("two@example.com"))).unwrap();
        let again =
            codex_limits_from_exchange(&response, Some(&account(" ONE@example.com "))).unwrap();
        assert_eq!(first.account_id, second.account_id);
        assert!(first.user.is_some());
        assert_ne!(first.user, second.user);
        assert_eq!(first.user, again.user);
        assert!(!first.user.as_ref().unwrap().contains('@'));

        let mut rows = vec![
            codex_row("kr", first.user.as_deref(), 5.0),
            codex_row("codex-2", second.user.as_deref(), 65.0),
            codex_row("com", again.user.as_deref(), 5.0),
        ];
        mark_shared_logins(&mut rows);
        assert_eq!(rows[1].used_percent, Some(65.0));
        assert_eq!(rows[2].detail, "same login as kr");

        let mut another_workspace = response.clone();
        another_workspace["result"]["accountId"] = "workspace-other".into();
        let other =
            codex_limits_from_exchange(&another_workspace, Some(&account("one@example.com")))
                .unwrap();
        assert_ne!(
            first.user, other.user,
            "one user's two workspaces can have different quotas"
        );
    }

    #[test]
    fn account_and_usage_rpc_responses_can_arrive_in_either_order() {
        let fake = fake_codex_script(
            r#"#!/bin/sh
account='{"id":3,"result":{"account":{"type":"chatgpt","email":"one@example.com","planType":"business"}}}'
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*) printf '%s\n' '{"id":1,"result":{}}' ;;
    *'"method":"account/read"'*)
      case "$CODEX_HOME" in *identity-first) printf '%s\n' "$account" ;; esac ;;
    *'"method":"account/rateLimits/read"'*)
      printf '%s\n' '{"id":2,"result":{"accountId":"workspace-shared","ordinaryUsageAllowed":true,"rateLimits":{"primary":{"usedPercent":5,"windowDurationMins":10080}}}}'
      case "$CODEX_HOME" in *limits-first) printf '%s\n' "$account" ;; esac ;;
  esac
done
"#,
        );
        let root = tempfile::tempdir().unwrap();
        let mut fingerprints = Vec::new();
        for order in ["identity-first", "limits-first", "identity-unavailable"] {
            let identity_result = codex_identity_in_with(
                fake_codex(&fake),
                &root.path().join(order),
                Duration::from_secs(2),
            );
            let limits = codex_app_server_limits_with(
                fake_codex(&fake),
                &root.path().join(order),
                Duration::from_secs(2),
            )
            .unwrap();
            assert_eq!(limits.primary, Some(5.0));
            assert_eq!(limits.ordinary_usage_allowed, Some(true));
            if order == "identity-unavailable" {
                assert!(limits.user.is_none());
                assert!(identity_result.is_err());
            } else {
                assert!(limits.user.is_some());
                assert_eq!(identity_result.unwrap(), limits.user.clone().unwrap());
                fingerprints.push(limits.user);
            }
        }
        assert_eq!(fingerprints[0], fingerprints[1]);
    }
}
