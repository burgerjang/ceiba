//! How Claude Code is started on one account: its environment, its arguments and its permission choices.

use std::path::{Path, PathBuf};

use ceiba_core::accounts::{Account, Slot};
use ceiba_core::launch::LaunchEnv;
use ceiba_core::Agent;
use serde_json::Value;

use crate::launch::{Permission, CLI_DEFAULT};

/// The `--settings` value that turns on the fullscreen renderer, which keeps history intact across pane resizes.
pub const CLAUDE_TUI_SETTINGS: &str = r#"{"tui":"fullscreen"}"#;

/// The site whose browser session decides which account a sign-in lands on.
pub(crate) const SITE: &str = "claude.ai";

/// The words that sign Claude Code out.
pub(crate) const LOGOUT: &[&str] = &["auth", "logout"];

const fn mode(name: &'static str, args: &'static [&'static str]) -> Permission {
    Permission {
        agent: Agent::Claude,
        name,
        args,
    }
}

/// The values of `--permission-mode` in the help of Claude Code 2.1.329, after the choice that adds nothing.
pub const PERMISSIONS: [Permission; 7] = [
    mode(CLI_DEFAULT, &[]),
    mode("manual", &["--permission-mode", "manual"]),
    mode("acceptEdits", &["--permission-mode", "acceptEdits"]),
    mode("auto", &["--permission-mode", "auto"]),
    mode("plan", &["--permission-mode", "plan"]),
    mode("dontAsk", &["--permission-mode", "dontAsk"]),
    mode(
        "bypassPermissions",
        &["--permission-mode", "bypassPermissions"],
    ),
];

/// The variables that would let an ambient credential or gateway decide which account serves.
const AMBIENT: [&str; 14] = [
    "CLAUDE_SECURESTORAGE_CONFIG_DIR",
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_REFRESH_TOKEN",
    "CLAUDE_CODE_OAUTH_SCOPES",
    "ANTHROPIC_CUSTOM_HEADERS",
    "ANTHROPIC_BASE_URL",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
    "CLAUDE_CODE_USE_ANTHROPIC_AWS",
    "CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD",
    "CLAUDE_CODE_USE_MANTLE",
];

/// The environment for a config folder, or for the native default when there is none.
pub(crate) fn config_env(config_dir: Option<&Path>) -> LaunchEnv {
    let mut env = LaunchEnv {
        set: config_dir
            .map(|path| {
                vec![(
                    "CLAUDE_CONFIG_DIR".to_string(),
                    path.to_string_lossy().into_owned(),
                )]
            })
            .unwrap_or_default(),
        unset: AMBIENT.iter().map(|name| name.to_string()).collect(),
    };
    // Setting `~/.claude` explicitly selects a different, path-hashed Keychain service, so the default unsets it.
    if config_dir.is_none() {
        env.unset.push("CLAUDE_CONFIG_DIR".into());
    }
    env
}

/// The environment that makes Claude Code read this account.
pub fn launch_env(account: &Account) -> LaunchEnv {
    match &account.slot {
        Slot::Inherited => config_env(None),
        Slot::Isolated { path } => config_env(Some(path)),
    }
}

/// Where this account's transcripts are: `<config folder>/projects`.
pub fn session_root(account: &Account, home: &Path) -> PathBuf {
    match &account.slot {
        Slot::Inherited => home.join(".claude").join("projects"),
        Slot::Isolated { path } => path.join("projects"),
    }
}

/// The arguments of a new session before the permission choice.
pub(crate) fn new_args() -> Vec<String> {
    vec!["--settings".to_string(), CLAUDE_TUI_SETTINGS.to_string()]
}

/// The arguments that resume `id` before the permission choice.
pub(crate) fn resume_args(id: &str) -> Vec<String> {
    vec![
        "--resume".to_string(),
        id.to_string(),
        "--settings".to_string(),
        CLAUDE_TUI_SETTINGS.to_string(),
    ]
}

fn merge(into: &mut serde_json::Map<String, Value>, from: serde_json::Map<String, Value>) {
    for (key, value) in from {
        let both_objects = matches!(into.get(&key), Some(Value::Object(_))) && value.is_object();
        if !both_objects {
            into.insert(key, value);
        } else if let (Some(Value::Object(old)), Value::Object(new)) = (into.get_mut(&key), value) {
            merge(old, new);
        }
    }
}

/// The arguments with every JSON `--settings` value merged into the first one. Claude Code keeps only the last `--settings` of a command line.
pub(crate) fn one_settings(args: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(args.len());
    let mut slot = None;
    let mut merged = serde_json::Map::new();
    let mut words = args.into_iter().peekable();
    while let Some(word) = words.next() {
        let (text, next_word) = match word.strip_prefix("--settings=") {
            Some(text) => (Some(text.to_string()), false),
            None if word == "--settings" => (words.peek().cloned(), true),
            None => (None, false),
        };
        let object = text
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .and_then(|value| match value {
                Value::Object(map) => Some(map),
                _ => None,
            });
        let Some(object) = object else {
            out.push(word);
            continue;
        };
        if next_word {
            words.next();
        }
        merge(&mut merged, object);
        if slot.is_none() {
            slot = Some(out.len() + 1);
            out.push("--settings".to_string());
            out.push(String::new());
        }
    }
    if let Some(at) = slot {
        out[at] = Value::Object(merged).to_string();
    }
    out
}

/// The stored organization UUID when it has the shape the CLI accepts for a forced login.
pub fn forced_org_uuid(account: &Account) -> Option<&str> {
    account
        .claude_workspace
        .as_deref()
        .filter(|w| w.len() == 36 && w.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-'))
}

/// `claude auth login`, with the stored organization chosen; `--settings` must precede the subcommand.
pub(crate) fn login_args(account: &Account) -> Vec<String> {
    let mut args = Vec::new();
    if account.provider == Agent::Claude {
        if let Some(workspace) = forced_org_uuid(account) {
            args.push("--settings".to_string());
            args.push(serde_json::json!({ "forceLoginOrgUUID": workspace }).to_string());
        }
    }
    args.push("auth".to_string());
    args.push("login".to_string());
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_isolated_claude_account_points_claude_at_its_own_config_dir() {
        let home = tempfile::tempdir().unwrap();
        let account = Account::isolated(home.path(), Agent::Claude, "personal").unwrap();
        let dir = home.path().join("accounts").join("claude").join("personal");
        assert_eq!(
            launch_env(&account).set,
            vec![(
                "CLAUDE_CONFIG_DIR".to_string(),
                dir.to_string_lossy().into_owned()
            )]
        );
        assert_eq!(session_root(&account, home.path()), dir.join("projects"));
    }

    #[test]
    fn inherited_claude_preserves_the_unhashed_native_default_vault() {
        let env = launch_env(&Account::inherited(Agent::Claude));
        assert!(env.set.is_empty());
        for key in ["CLAUDE_CONFIG_DIR", "CLAUDE_SECURESTORAGE_CONFIG_DIR"] {
            assert!(env.unset.iter().any(|name| name == key), "{key} survived");
        }
    }

    #[test]
    fn both_claude_slots_clear_ambient_auth_and_gateway_routing() {
        let home = tempfile::tempdir().unwrap();
        let inherited = Account::inherited(Agent::Claude);
        let isolated = Account::isolated(home.path(), Agent::Claude, "other").unwrap();
        for account in [inherited, isolated] {
            let env = launch_env(&account);
            for key in [
                "ANTHROPIC_API_KEY",
                "ANTHROPIC_AUTH_TOKEN",
                "CLAUDE_CODE_OAUTH_TOKEN",
                "CLAUDE_CODE_OAUTH_REFRESH_TOKEN",
                "CLAUDE_CODE_OAUTH_SCOPES",
                "ANTHROPIC_CUSTOM_HEADERS",
                "ANTHROPIC_BASE_URL",
                "CLAUDE_CODE_USE_BEDROCK",
                "CLAUDE_CODE_USE_VERTEX",
                "CLAUDE_CODE_USE_FOUNDRY",
                "CLAUDE_CODE_USE_ANTHROPIC_AWS",
                "CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD",
                "CLAUDE_CODE_USE_MANTLE",
            ] {
                assert!(env.unset.iter().any(|name| name == key), "{key} survived");
            }
            assert!(!env.set.iter().any(|(name, _)| name == "HOME"));
        }
    }

    #[test]
    fn an_ambient_key_cannot_decide_which_account_serves() {
        let home = tempfile::tempdir().unwrap();
        let claude = Account::isolated(home.path(), Agent::Claude, "work").unwrap();
        for name in [
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_AUTH_TOKEN",
            "CLAUDE_CODE_OAUTH_TOKEN",
        ] {
            assert!(
                launch_env(&claude).unset.contains(&name.to_string()),
                "{name} would survive into an isolated claude slot"
            );
        }
    }

    #[test]
    fn only_a_uuid_shaped_workspace_can_preselect_an_organization() {
        let mut account = Account::inherited(Agent::Claude);
        assert_eq!(forced_org_uuid(&account), None);
        let good = "0123abcd-4567-89ef-0123-456789abcdef";
        for (workspace, expected) in [
            (good, Some(good)),
            ("org-fixture", None),
            ("", None),
            ("0123abcd-4567-89ef-0123-456789abcdeg", None),
            ("0123abcd-4567-89ef-0123-456789abcdef0", None),
            ("0123abcd-4567-89ef-0123-456789abcde\"", None),
        ] {
            account.claude_workspace = Some(workspace.to_string());
            assert_eq!(forced_org_uuid(&account), expected, "{workspace:?}");
        }
    }
}
