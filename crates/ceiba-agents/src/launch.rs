//! The commands that start, resume and sign in a session on one account, for either CLI.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ceiba_core::accounts::Account;
use ceiba_core::launch::{Command, LaunchEnv};
use ceiba_core::{Agent, Session};

use crate::cli::cli;
use crate::Attach;

/// The name of the choice that adds no permission arguments, so the CLI asks as the user configured it.
pub const CLI_DEFAULT: &str = "CLI default";

/// One permission choice of one CLI: the name shown, and the arguments it adds to a launch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Permission {
    pub agent: Agent,
    pub name: &'static str,
    pub args: &'static [&'static str],
}

impl Permission {
    /// True when the CLI runs every tool call without asking; then the guards are the only check.
    pub fn asks_nothing(&self) -> bool {
        self.args.contains(&"bypassPermissions")
            || self
                .args
                .windows(2)
                .any(|pair| pair == ["--ask-for-approval", "never"])
    }
}

/// True when the choice `name` of `agent` runs every tool call without asking.
pub fn asks_nothing(agent: Agent, name: &str) -> bool {
    permission(agent, name).is_some_and(|choice| choice.asks_nothing())
}

/// A permission or an account of one CLI was given to a launch of the other.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WrongCli {
    pub expected: Agent,
    pub found: Agent,
}

impl std::fmt::Display for WrongCli {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "a {} choice cannot launch {}",
            self.found.as_str(),
            self.expected.as_str()
        )
    }
}

impl std::error::Error for WrongCli {}

/// Every permission choice of `agent`, `CLI default` first.
pub fn permission_choices(agent: Agent) -> &'static [Permission] {
    cli(agent).permission_choices()
}

/// The choice of `agent` with this name, as a list state stores it.
pub fn permission(agent: Agent, name: &str) -> Option<Permission> {
    permission_choices(agent)
        .iter()
        .find(|choice| choice.name == name)
        .copied()
}

/// The choice that adds nothing.
pub fn default_permission(agent: Agent) -> Permission {
    permission_choices(agent)[0]
}

/// The environment that makes the account's CLI read this account's login and no ambient credential.
pub fn launch_env(account: &Account) -> LaunchEnv {
    let mut env = cli(account.provider).launch_env(account);
    for name in PARENT_SESSION {
        if !env.unset.iter().any(|known| known == name) {
            env.unset.push(name.to_string());
        }
    }
    env
}

/// The marks a running Claude Code session gives its children; a session that Ceiba starts is its own session, not a child.
pub const PARENT_SESSION: [&str; 10] = [
    "CLAUDECODE",
    "CLAUDE_CODE_CHILD_SESSION",
    "CLAUDE_CODE_CHILD_NOTES_DIR",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_EXECPATH",
    "CLAUDE_CODE_MESSAGING_SOCKET",
    "CLAUDE_CODE_MESSAGING_TOKEN",
    "CLAUDE_CODE_SESSION_ATTENDED",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_PID",
];

/// Where this account's sessions are written; `home` is the user's home for the inherited login.
pub fn session_root(account: &Account, home: &Path) -> PathBuf {
    cli(account.provider).session_root(account, home)
}

/// Which account wrote `file`, judged by the deepest session store it sits in; no match means the inherited login.
pub fn owner_of(accounts: &[Account], agent: Agent, file: &Path, home: &Path) -> Account {
    accounts
        .iter()
        .filter(|account| account.provider == agent)
        .filter_map(|account| {
            let root = session_root(account, home);
            file.starts_with(&root)
                .then(|| (root.components().count(), account))
        })
        .max_by_key(|(depth, _)| *depth)
        .map_or_else(
            || {
                accounts
                    .iter()
                    .find(|account| account.provider == agent && account.is_inherited())
                    .cloned()
                    .unwrap_or_else(|| Account::inherited(agent))
            },
            |(_, account)| account.clone(),
        )
}

/// How long the CLI may take to say which account it runs as.
const WHOAMI_TIMEOUT: Duration = Duration::from_secs(20);

/// `Some(true)` only when the CLI itself says the account holds no login; a missing, hung or odd CLI is `None`.
pub fn signed_out(account: &Account, cwd: &Path) -> Option<bool> {
    let (args, marker) = cli(account.provider).whoami();
    let mut command = std::process::Command::new(account.provider.program());
    command
        .args(args)
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let env = launch_env(account);
    for name in &env.unset {
        command.env_remove(name);
    }
    for (name, value) in &env.set {
        command.env(name, value);
    }
    let mut child = command.spawn().ok()?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if started.elapsed() < WHOAMI_TIMEOUT => {
                std::thread::sleep(Duration::from_millis(50));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let out = child.wait_with_output().ok()?;
    let mut answer = String::from_utf8_lossy(&out.stdout).into_owned();
    answer.push_str(&String::from_utf8_lossy(&out.stderr));
    Some(answer.to_lowercase().contains(marker))
}

fn same_cli(expected: Agent, found: Agent) -> Result<(), WrongCli> {
    if expected == found {
        Ok(())
    } else {
        Err(WrongCli { expected, found })
    }
}

/// Add the permission arguments and then the attach arguments and environment to a launch.
fn finish(mut command: Command, permission: &Permission, attach: Option<&Attach>) -> Command {
    command
        .args
        .extend(permission.args.iter().map(ToString::to_string));
    if let Some(attach) = attach {
        command.args.extend(attach.args.iter().cloned());
        add_env(&mut command.env, &attach.env);
    }
    command.args = cli(permission.agent).launch_args(std::mem::take(&mut command.args));
    command
}

/// Set each pair, replacing an earlier value and taking the name off the list of names to clear.
fn add_env(env: &mut LaunchEnv, pairs: &[(String, String)]) {
    for (key, value) in pairs {
        env.unset.retain(|name| name != key);
        env.set.retain(|(name, _)| name != key);
        env.set.push((key.clone(), value.clone()));
    }
}

/// A new session in `cwd` on `account`, with the chosen permission and the rules attached.
pub fn new_session(
    cwd: PathBuf,
    account: &Account,
    permission: &Permission,
    attach: Option<&Attach>,
) -> Result<Command, WrongCli> {
    let agent = account.provider;
    same_cli(agent, permission.agent)?;
    let args = cli(agent).new_args();
    let command = Command {
        program: agent.program().to_string(),
        args,
        cwd,
        env: launch_env(account),
    };
    Ok(finish(command, permission, attach))
}

/// Resume `session` in its own folder; `account` must be the one whose store holds it.
pub fn resume(
    session: &Session,
    account: &Account,
    permission: &Permission,
    attach: Option<&Attach>,
) -> Result<Command, WrongCli> {
    let agent = session.agent;
    same_cli(agent, account.provider)?;
    same_cli(agent, permission.agent)?;
    let args = cli(agent).resume_args(&session.id);
    let command = Command {
        program: agent.program().to_string(),
        args,
        cwd: session.cwd.clone(),
        env: launch_env(account),
    };
    Ok(finish(command, permission, attach))
}

/// The CLI's own sign-in, run in its own pane inside the account's home.
pub fn login(cwd: PathBuf, account: &Account) -> Command {
    let agent = account.provider;
    let args = cli(agent).login_args(account);
    Command {
        program: agent.program().to_string(),
        args,
        cwd,
        env: launch_env(account),
    }
}

/// One shell word: bare when it is plain, single-quoted otherwise.
fn shell_word(value: &str) -> String {
    if !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-/_=.".contains(&b))
    {
        value.into()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

/// The sign-in arguments as one shell-safe string.
fn login_line(cwd: &Path, account: &Account) -> String {
    login(cwd.to_path_buf(), account)
        .args
        .iter()
        .map(|arg| shell_word(arg))
        .collect::<Vec<_>>()
        .join(" ")
}

/// What to do in the browser before a sign-in, so it asks which account; it has no single quote.
pub fn browser_hint(agent: Agent) -> String {
    let site = cli(agent).site();
    format!(
        "Before signing in: sign out of {site} in your browser, or open the link in a private window. \
         A browser still signed in approves that account without asking."
    )
}

/// Sign an account out and straight back in, in one pane; the login the machine came with is refused.
pub fn relogin(cwd: PathBuf, account: &Account) -> Result<Command, String> {
    if account.is_inherited() {
        return Err("the login this machine came with is signed out where you made it".into());
    }
    let agent = account.provider;
    let program = agent.program();
    let logout = cli(agent).logout_args();
    // `exec` hands the pane to the sign-in, and the hint is printed right above the sign-in link.
    let line = format!(
        "printf '%s\\n\\n' '{}'; {} {} >/dev/null 2>&1; exec {} {}",
        browser_hint(agent),
        program,
        logout.join(" "),
        program,
        login_line(&cwd, account)
    );
    Ok(Command {
        program: "sh".to_string(),
        args: vec!["-c".to_string(), line],
        cwd,
        env: launch_env(account),
    })
}

/// Sign a home in and then start a session there in one pane; an abandoned sign-in starts nothing.
pub fn login_then_start(
    cwd: PathBuf,
    account: &Account,
    permission: &Permission,
    attach: Option<&Attach>,
) -> Result<Command, WrongCli> {
    let start = new_session(cwd, account, permission, attach)?;
    Ok(login_then_start_with(account, start))
}

/// Keep the sign-in native, then hand the pane to the caller's prepared session command.
pub fn login_then_start_with(account: &Account, start: Command) -> Command {
    let cwd = start.cwd;
    let agent = account.provider;
    let start_args = start
        .args
        .iter()
        .map(|s| shell_word(s))
        .collect::<Vec<_>>()
        .join(" ");
    let line = format!(
        "printf '%s\\n\\n' '{}'; {} {} && exec {} {}",
        browser_hint(agent),
        agent.program(),
        login_line(&cwd, account),
        shell_word(&start.program),
        start_args
    );
    let mut env = launch_env(account);
    add_env(&mut env, &start.env.set);
    Command {
        program: "sh".to_string(),
        args: vec!["-c".to_string(), line.trim_end().to_string()],
        cwd,
        env,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ceiba_core::accounts::{Role, Slot, DEFAULT_ACCOUNT};
    use ceiba_core::TokenUsage;

    fn session(agent: Agent, id: &str, cwd: &str) -> Session {
        Session {
            id: id.into(),
            agent,
            cwd: PathBuf::from(cwd),
            file: PathBuf::new(),
            started_at: None,
            last_active: None,
            last_prompt_at: None,
            tokens: TokenUsage::default(),
            title: String::new(),
            archived: false,
            is_subagent: false,
            context_pct: None,
        }
    }

    fn cli_default(agent: Agent) -> Permission {
        default_permission(agent)
    }

    fn start(agent: Agent, cwd: &str, account: &Account) -> Command {
        new_session(PathBuf::from(cwd), account, &cli_default(agent), None).unwrap()
    }

    fn resumed(agent: Agent, id: &str, cwd: &str, account: &Account) -> Command {
        resume(&session(agent, id, cwd), account, &cli_default(agent), None).unwrap()
    }

    #[test]
    fn codex_resume_uses_uuid_and_cwd() {
        let c = resumed(
            Agent::Codex,
            "uuid-1",
            "/work",
            &Account::inherited(Agent::Codex),
        );
        assert_eq!(c.program, "codex");
        assert_eq!(
            c.args,
            vec!["resume", "uuid-1"],
            "the default choice adds no permission flags"
        );
        assert_eq!(c.cwd, PathBuf::from("/work"));
    }

    #[test]
    fn a_new_codex_session_adds_no_permission_flags_by_default() {
        let c = start(Agent::Codex, "/here", &Account::inherited(Agent::Codex));
        assert_eq!(c.program, "codex");
        assert!(c.args.is_empty(), "{:?}", c.args);
        assert_eq!(c.cwd, PathBuf::from("/here"));
    }

    #[test]
    fn each_cli_offers_its_own_permission_choices_with_the_default_first() {
        let names = |agent| {
            permission_choices(agent)
                .iter()
                .map(|p| p.name)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            names(Agent::Claude),
            [
                CLI_DEFAULT,
                "manual",
                "acceptEdits",
                "auto",
                "plan",
                "dontAsk",
                "bypassPermissions"
            ]
        );
        assert_eq!(
            names(Agent::Codex),
            [CLI_DEFAULT, "read-only", "workspace-write", "full access"]
        );
        for agent in [Agent::Claude, Agent::Codex] {
            assert!(default_permission(agent).args.is_empty());
            for choice in permission_choices(agent) {
                assert_eq!(choice.agent, agent);
                assert_eq!(permission(agent, choice.name), Some(*choice));
            }
        }
        assert_eq!(permission(Agent::Codex, "plan"), None);
    }

    #[test]
    fn a_claude_permission_becomes_one_permission_mode_flag() {
        let account = Account::inherited(Agent::Claude);
        for choice in &permission_choices(Agent::Claude)[1..] {
            let c = new_session(PathBuf::from("/here"), &account, choice, None).unwrap();
            assert_eq!(
                c.args,
                [
                    "--settings",
                    crate::claude::launch::CLAUDE_TUI_SETTINGS,
                    "--permission-mode",
                    choice.name
                ]
            );
        }
    }

    #[test]
    fn a_codex_permission_sets_the_sandbox_and_the_approval_policy() {
        let account = Account::inherited(Agent::Codex);
        let args = |name: &str| {
            new_session(
                PathBuf::from("/here"),
                &account,
                &permission(Agent::Codex, name).unwrap(),
                None,
            )
            .unwrap()
            .args
        };
        assert_eq!(
            args("read-only"),
            ["--sandbox", "read-only", "--ask-for-approval", "on-request"]
        );
        assert_eq!(
            args("workspace-write"),
            [
                "--sandbox",
                "workspace-write",
                "--ask-for-approval",
                "on-request"
            ]
        );
        assert_eq!(
            args("full access"),
            [
                "--sandbox",
                "danger-full-access",
                "--ask-for-approval",
                "never"
            ]
        );
    }

    #[test]
    fn a_permission_of_the_other_cli_is_refused() {
        let claude = Account::inherited(Agent::Claude);
        let codex_choice = permission(Agent::Codex, "read-only").unwrap();
        assert_eq!(
            new_session(PathBuf::from("/here"), &claude, &codex_choice, None),
            Err(WrongCli {
                expected: Agent::Claude,
                found: Agent::Codex
            })
        );
        let codex = Account::inherited(Agent::Codex);
        assert!(resume(
            &session(Agent::Claude, "id", "/work"),
            &codex,
            &cli_default(Agent::Claude),
            None
        )
        .is_err());
    }

    #[test]
    fn attach_arguments_follow_the_cli_arguments_and_attach_environment_is_set() {
        let attach = Attach {
            args: vec!["--plugin-dir".into(), "/rules".into()],
            env: vec![
                ("CEIBA_PANE".into(), "run-1".into()),
                ("CLAUDE_CONFIG_DIR".into(), "/attach/wins".into()),
            ],
        };
        let account = Account::inherited(Agent::Claude);
        let plan = permission(Agent::Claude, "plan").unwrap();
        let started = new_session(PathBuf::from("/here"), &account, &plan, Some(&attach)).unwrap();
        assert_eq!(
            started.args,
            [
                "--settings",
                crate::claude::launch::CLAUDE_TUI_SETTINGS,
                "--permission-mode",
                "plan",
                "--plugin-dir",
                "/rules"
            ]
        );
        assert!(started
            .env
            .set
            .contains(&("CEIBA_PANE".to_string(), "run-1".to_string())));
        assert!(
            !started
                .env
                .unset
                .iter()
                .any(|name| name == "CLAUDE_CONFIG_DIR"),
            "a name the attach sets is not also cleared"
        );
        let resumed = resume(
            &session(Agent::Claude, "abc", "/work"),
            &account,
            &plan,
            Some(&attach),
        )
        .unwrap();
        assert_eq!(&resumed.args[..2], ["--resume", "abc"]);
        assert_eq!(
            &resumed.args[resumed.args.len() - 2..],
            ["--plugin-dir", "/rules"]
        );
    }

    #[test]
    fn a_claude_session_with_rules_gets_one_settings_value_that_keeps_the_fullscreen_renderer() {
        let root = tempfile::tempdir().unwrap();
        let snapshot = root.path().join("cache/rules/ab12");
        std::fs::create_dir_all(snapshot.join("skills")).unwrap();
        std::fs::create_dir_all(snapshot.join("agents")).unwrap();
        let target = crate::attach::Target {
            home: root.path().to_path_buf(),
            pane: "run-1".to_string(),
            snapshot,
            resume_of: None,
        };
        let attach = crate::claude::attach::attach(&target).unwrap();
        let account = Account::inherited(Agent::Claude);
        let auto = permission(Agent::Claude, "auto").unwrap();
        let started = new_session(PathBuf::from("/here"), &account, &auto, Some(&attach)).unwrap();
        let resumed = resume(
            &session(Agent::Claude, "abc", "/work"),
            &account,
            &auto,
            Some(&attach),
        )
        .unwrap();
        for args in [&started.args, &resumed.args] {
            let given: Vec<usize> = args
                .iter()
                .enumerate()
                .filter(|(_, arg)| *arg == "--settings" || arg.starts_with("--settings="))
                .map(|(at, _)| at)
                .collect();
            assert_eq!(given.len(), 1, "{args:?}");
            let settings: serde_json::Value =
                serde_json::from_str(&args[given[0] + 1]).expect("JSON");
            assert_eq!(settings["tui"], "fullscreen", "{args:?}");
            assert_eq!(
                settings["permissions"]["allow"][0],
                format!(
                    "Read(/{}/**)",
                    root.path().join("run/run-1/rules").display()
                )
            );
            assert!(settings["statusLine"]["command"].is_string(), "{args:?}");
        }
        assert_eq!(&resumed.args[..2], ["--resume", "abc"]);
    }

    #[test]
    fn the_attach_environment_survives_a_sign_in_in_front_of_the_session() {
        let dir = tempfile::tempdir().unwrap();
        let account = Account::isolated(dir.path(), Agent::Codex, "second").unwrap();
        let attach = Attach {
            args: vec!["-c".into(), "hooks.Stop=[]".into()],
            env: vec![("CEIBA_PANE".into(), "run-2".into())],
        };
        let command = login_then_start(
            PathBuf::from("/here"),
            &account,
            &cli_default(Agent::Codex),
            Some(&attach),
        )
        .unwrap();
        assert!(command
            .env
            .set
            .contains(&("CEIBA_PANE".to_string(), "run-2".to_string())));
        assert!(command.env.set.iter().any(|(name, _)| name == "CODEX_HOME"));
        assert!(
            command.args[1].ends_with("exec codex -c 'hooks.Stop=[]'"),
            "{}",
            command.args[1]
        );
    }

    #[test]
    fn an_isolated_codex_account_does_not_trust_the_directory_it_runs_in() {
        let dir = tempfile::tempdir().unwrap();
        let slot = Account::isolated(dir.path(), Agent::Codex, "second").unwrap();
        let started = start(Agent::Codex, "/Users/a.b/work", &slot);
        let resumed = resumed(Agent::Codex, "uuid-7", "/Users/a.b/work", &slot);
        for (what, args) in [("new", &started.args), ("resume", &resumed.args)] {
            assert!(
                !args.iter().any(|a| a.contains("trust_level")),
                "a {what} codex session trusts its folder for the user: {args:?}"
            );
        }
    }

    #[test]
    fn the_machines_own_codex_login_keeps_its_own_trust_list() {
        let started = start(Agent::Codex, "/work", &Account::inherited(Agent::Codex));
        assert!(
            !started.args.iter().any(|a| a.contains("trust_level")),
            "the machine's own trust list would be overridden: {:?}",
            started.args
        );
    }

    #[test]
    fn every_codex_launch_carries_the_same_flags() {
        let account = Account::inherited(Agent::Codex);
        for choice in permission_choices(Agent::Codex) {
            let started = new_session(PathBuf::from("/here"), &account, choice, None).unwrap();
            let resumed = resume(
                &session(Agent::Codex, "uuid-9", "/work"),
                &account,
                choice,
                None,
            )
            .unwrap();
            assert_eq!(started.args, choice.args, "{}", choice.name);
            assert_eq!(&resumed.args[2..], choice.args, "{}", choice.name);
        }
    }

    #[test]
    fn signing_in_happens_inside_the_slot_it_is_for() {
        let home = PathBuf::from("/tmp/ceiba-login-test");
        let account = Account::isolated(&home, Agent::Claude, "second").unwrap();
        let c = login(PathBuf::from("/here"), &account);
        assert_eq!(c.program, "claude");
        assert_eq!(c.args, vec!["auth", "login"]);
        assert_eq!(
            c.env,
            launch_env(&account),
            "signing in without the slot's environment would overwrite the existing login"
        );
    }

    #[test]
    fn a_stored_organization_is_preselected_before_the_login_subcommand() {
        let home = PathBuf::from("/tmp/ceiba-login-test");
        let uuid = "0123abcd-4567-89ef-0123-456789abcdef";
        let mut account = Account::isolated(&home, Agent::Claude, "second").unwrap();
        account.claude_workspace = Some(uuid.into());
        let c = login(PathBuf::from("/here"), &account);
        assert_eq!(c.program, "claude");
        assert_eq!(
            c.args,
            vec![
                "--settings".to_string(),
                format!("{{\"forceLoginOrgUUID\":\"{uuid}\"}}"),
                "auth".to_string(),
                "login".to_string()
            ]
        );
        assert_eq!(c.env, launch_env(&account));

        for workspace in [
            None,
            Some("org-fixture"),
            Some("0123abcd-4567-89ef-0123-456789abcd\"}"),
        ] {
            account.claude_workspace = workspace.map(str::to_string);
            let c = login(PathBuf::from("/here"), &account);
            assert_eq!(c.args, vec!["auth", "login"], "{workspace:?}");
        }
    }

    #[test]
    fn a_stored_organization_never_changes_another_providers_login() {
        let mut account = Account::inherited(Agent::Codex);
        account.claude_workspace = Some("0123abcd-4567-89ef-0123-456789abcdef".into());
        let c = login(PathBuf::from("/here"), &account);
        assert_eq!(c.args, vec!["login"]);
    }

    #[test]
    fn a_shell_line_quotes_the_organization_setting_as_one_word() {
        let home = PathBuf::from("/tmp/ceiba-login-test");
        let uuid = "0123abcd-4567-89ef-0123-456789abcdef";
        let mut account = Account::isolated(&home, Agent::Claude, "second").unwrap();
        account.claude_workspace = Some(uuid.into());
        let relogin = relogin(PathBuf::from("/here"), &account).unwrap();
        let line = &relogin.args[1];
        assert!(
            line.contains(&format!(
                "exec claude --settings '{{\"forceLoginOrgUUID\":\"{uuid}\"}}' auth login"
            )),
            "{line}"
        );
        let chained = login_then_start_with(&account, start(Agent::Claude, "/here", &account));
        assert!(
            chained.args[1].contains(&format!(
                "claude --settings '{{\"forceLoginOrgUUID\":\"{uuid}\"}}' auth login && exec"
            )),
            "{}",
            chained.args[1]
        );
    }

    #[test]
    fn each_cli_is_signed_in_with_its_own_words() {
        let c = login(PathBuf::from("/here"), &Account::inherited(Agent::Codex));
        assert_eq!(c.program, "codex");
        assert_eq!(c.args, ["login"]);
        let c = login(PathBuf::from("/here"), &Account::inherited(Agent::Claude));
        assert_eq!(c.program, "claude");
        assert_eq!(c.args, ["auth", "login"]);
    }

    #[test]
    fn inherited_claude_keeps_the_native_vault_and_clears_ambient_credentials() {
        let account = Account::inherited(Agent::Claude);
        for command in [
            start(Agent::Claude, "/here", &account),
            login(PathBuf::from("/here"), &account),
        ] {
            assert_eq!(command.env, launch_env(&account));
            assert!(command.env.set.is_empty());
            for key in [
                "CLAUDE_CONFIG_DIR",
                "CLAUDE_SECURESTORAGE_CONFIG_DIR",
                "ANTHROPIC_API_KEY",
                "CLAUDE_CODE_OAUTH_TOKEN",
            ] {
                assert!(command.env.unset.iter().any(|name| name == key));
            }
        }
    }

    #[test]
    fn the_existing_codex_login_is_pinned_to_the_default_home() {
        let c = start(Agent::Codex, "/here", &Account::inherited(Agent::Codex));
        assert_eq!(
            c.env.set.first().map(|(key, _)| key.as_str()),
            Some("CODEX_HOME")
        );
    }

    #[test]
    fn a_named_account_rides_along_with_the_command() {
        let home = PathBuf::from("/tmp/ceiba-resume-test");
        let account = Account::isolated(&home, Agent::Codex, "overflow").unwrap();
        let Slot::Isolated { path } = &account.slot else {
            panic!("an isolated account lost its slot");
        };

        let started = start(Agent::Codex, "/here", &account);
        assert_eq!(
            started.env.set,
            vec![(
                "CODEX_HOME".to_string(),
                path.to_string_lossy().into_owned()
            )]
        );

        let resumed = resumed(Agent::Codex, "uuid-9", "/work", &account);
        assert_eq!(
            resumed.env, started.env,
            "resuming must land on the same login that started the session"
        );
    }

    #[test]
    fn a_registered_folder_outside_the_data_root_is_the_home_the_cli_reads() {
        let elsewhere = tempfile::tempdir().unwrap();
        for agent in [Agent::Claude, Agent::Codex] {
            let account = Account::registered(agent, "mine", elsewhere.path()).unwrap();
            let env = launch_env(&account);
            let dir = elsewhere.path().to_string_lossy().into_owned();
            assert!(env.set.iter().any(|(_, value)| *value == dir), "{env:?}");
        }
    }

    #[test]
    fn every_browser_hint_is_safe_inside_single_quotes() {
        for agent in [Agent::Codex, Agent::Claude] {
            let hint = browser_hint(agent);
            assert!(
                !hint.contains('\''),
                "{} hint would break the shell line: {hint}",
                agent.as_str()
            );
        }
    }

    #[test]
    fn the_hint_names_a_site_only_where_one_is_known() {
        assert!(browser_hint(Agent::Codex).contains("chatgpt.com"));
        assert!(browser_hint(Agent::Claude).contains("claude.ai"));
    }

    /// Runs the real line against a stand-in `codex` on the child's own PATH, so nothing is signed in or out.
    #[cfg(unix)]
    fn run_with_stub(stub: &str) -> String {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("codex");
        std::fs::write(&bin, format!("#!/bin/sh\n{stub}\n")).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let opener = dir.path().join("open");
        std::fs::write(&opener, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(opener, std::fs::Permissions::from_mode(0o755)).unwrap();

        let account = Account::isolated(dir.path(), Agent::Codex, "probe").unwrap();
        let command = login_then_start(
            dir.path().to_path_buf(),
            &account,
            &cli_default(Agent::Codex),
            None,
        )
        .unwrap();
        assert_eq!(command.program, "sh");
        let out = std::process::Command::new("sh")
            .args(&command.args)
            .env_clear()
            .env("HOME", dir.path())
            .env("PATH", format!("{}:/usr/bin:/bin", dir.path().display()))
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    #[cfg(unix)]
    #[test]
    fn the_hint_comes_first_then_the_sign_in_then_the_session() {
        let out = run_with_stub(
            r#"if [ "$1" = login ]; then echo "stub login"; else echo "stub start $*"; fi"#,
        );
        let hint = out.find("chatgpt.com").expect("the hint was never printed");
        let login = out.find("stub login").expect("the sign-in never ran");
        let start = out.find("stub start").expect("the session never started");
        assert!(hint < login && login < start, "wrong order:\n{out}");
    }

    #[cfg(unix)]
    #[test]
    fn a_sign_in_that_does_not_finish_starts_nothing() {
        let out = run_with_stub(
            r#"if [ "$1" = login ]; then echo "stub login"; exit 1; fi; echo "stub start""#,
        );
        assert!(out.contains("stub login"), "{out}");
        assert!(
            !out.contains("stub start"),
            "a session started although the sign-in failed:\n{out}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn prepared_launch_runs_after_login_without_shell_interpreting_its_arguments() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("claude");
        std::fs::write(&bin, "#!/bin/sh\nprintf 'login-finished\\n'\n").unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        let account = Account::inherited(Agent::Claude);
        let literal = "한글 ' $(printf SHOULD_NOT_RUN) $PATH ; a folder";
        let start = Command {
            program: "/bin/sh".into(),
            args: vec![
                "-c".into(),
                "printf '<%s>\\n' \"$@\"".into(),
                "--".into(),
                literal.into(),
            ],
            cwd: dir.path().to_path_buf(),
            env: launch_env(&account),
        };
        let command = login_then_start_with(&account, start);
        let output = std::process::Command::new(&command.program)
            .args(&command.args)
            .env_clear()
            .env("HOME", dir.path())
            .env("PATH", format!("{}:/usr/bin:/bin", dir.path().display()))
            .output()
            .unwrap();
        assert!(output.status.success());
        assert!(String::from_utf8_lossy(&output.stdout)
            .ends_with(&format!("login-finished\n<{literal}>\n")));
    }

    #[test]
    fn signing_in_opens_one_browser_page_the_cli_opens() {
        let account =
            Account::isolated(&PathBuf::from("/tmp/ceiba-choice"), Agent::Codex, "second").unwrap();
        let line = login_then_start(
            PathBuf::from("/here"),
            &account,
            &cli_default(Agent::Codex),
            None,
        )
        .unwrap()
        .args
        .join(" ");
        assert!(
            !line.contains("open '") && !line.contains("https://"),
            "Ceiba opens no page itself: {line}"
        );
        let login = line.find("codex login").expect("no sign-in in the line");
        let start = line
            .find("exec codex")
            .expect("no session after the sign-in");
        assert!(login < start, "{line}");
    }

    #[test]
    fn the_login_this_machine_came_with_is_not_signed_out_by_a_relogin() {
        assert!(relogin(PathBuf::from("/here"), &Account::inherited(Agent::Codex)).is_err());
    }

    #[test]
    fn a_session_is_owned_by_the_account_whose_store_it_sits_in() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        let work = Account::isolated(home, Agent::Codex, "work").unwrap();
        let accounts = vec![Account::inherited(Agent::Codex), work.clone()];

        let in_work = session_root(&work, home).join("2026/09/15/rollout-a.jsonl");
        assert_eq!(
            owner_of(&accounts, Agent::Codex, &in_work, home).name,
            "work"
        );

        let inherited = home.join(".codex/sessions/2026/09/15/rollout-b.jsonl");
        assert_eq!(
            owner_of(&accounts, Agent::Codex, &inherited, home).name,
            DEFAULT_ACCOUNT
        );
    }

    #[test]
    fn a_session_from_before_any_slot_existed_still_resolves() {
        let home = tempfile::tempdir().unwrap();
        let stray = PathBuf::from("/somewhere/else/rollout-c.jsonl");
        let owner = owner_of(&[], Agent::Claude, &stray, home.path());
        assert!(owner.is_inherited());
        assert_eq!(
            launch_env(&owner),
            launch_env(&Account::inherited(Agent::Claude))
        );
    }

    #[test]
    fn an_unmatched_codex_session_keeps_the_registered_inherited_identity() {
        let home = tempfile::tempdir().unwrap();
        let mut inherited = Account::inherited(Agent::Codex);
        inherited.codex_identity = Some("codex-user-bound".into());
        let session = PathBuf::from("/an/overridden/codex/store/rollout.jsonl");

        let owner = owner_of(&[inherited], Agent::Codex, &session, home.path());

        assert_eq!(owner.codex_identity.as_deref(), Some("codex-user-bound"));
    }

    #[test]
    fn an_unmatched_claude_session_retains_its_registered_binding() {
        let home = tempfile::tempdir().unwrap();
        let mut inherited = Account::inherited(Agent::Claude);
        inherited.set_identity_fingerprint(Some("claude-user-bound".into()));
        let owner = owner_of(
            &[inherited],
            Agent::Claude,
            Path::new("/another/store/session.jsonl"),
            home.path(),
        );
        assert_eq!(owner.identity_fingerprint(), Some("claude-user-bound"));
    }

    #[test]
    fn a_store_nested_inside_another_is_not_mistaken_for_it() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        let slot = |name: &str, path: PathBuf| Account {
            provider: Agent::Codex,
            name: name.into(),
            slot: Slot::Isolated { path },
            role: Role::Primary,
            disabled: false,
            codex_identity: None,
            claude_identity: None,
            claude_workspace: None,
            claude_plan: None,
        };
        let outer = slot("outer", home.join("slots"));
        let inner = slot("inner", home.join("slots/sessions/deep"));
        let accounts = vec![outer, inner.clone()];
        let file = session_root(&inner, home).join("rollout-d.jsonl");
        assert_eq!(
            owner_of(&accounts, Agent::Codex, &file, home).name,
            "inner",
            "the shallower store swallowed a session that is not its own"
        );
    }

    #[test]
    fn one_provider_cannot_claim_another_providers_session() {
        let home = tempfile::tempdir().unwrap();
        let codex = Account::isolated(home.path(), Agent::Codex, "work").unwrap();
        let file = session_root(&codex, home.path()).join("rollout-e.jsonl");
        let owner = owner_of(&[codex], Agent::Claude, &file, home.path());
        assert!(owner.is_inherited());
        assert_eq!(owner.provider, Agent::Claude);
    }
}

#[cfg(test)]
mod parent_session_tests {
    use super::*;

    #[test]
    fn a_launched_session_never_inherits_the_marks_of_a_parent_claude_session() {
        for agent in [Agent::Claude, Agent::Codex] {
            let env = launch_env(&Account::inherited(agent));
            for name in PARENT_SESSION {
                assert!(
                    env.unset.iter().any(|known| known == name),
                    "{name} survives for {agent:?}"
                );
            }
        }
    }

    #[test]
    fn only_bypass_and_full_access_ask_nothing() {
        let asking: Vec<&str> = [Agent::Claude, Agent::Codex]
            .into_iter()
            .flat_map(|agent| permission_choices(agent).iter())
            .filter(|choice| choice.asks_nothing())
            .map(|choice| choice.name)
            .collect();
        assert_eq!(asking, ["bypassPermissions", "full access"]);
        assert!(asks_nothing(Agent::Codex, "full access"));
        assert!(!asks_nothing(Agent::Claude, "full access"));
    }
}
