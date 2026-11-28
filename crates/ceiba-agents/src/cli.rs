//! The one trait each CLI folder implements; adding a CLI means adding a folder with one more `AgentCli`.

use std::io;
use std::path::{Path, PathBuf};

use ceiba_core::accounts::Account;
use ceiba_core::discovery::SessionStore;
use ceiba_core::launch::LaunchEnv;
use ceiba_core::Agent;
use ceiba_rules::event::{Outcome, ToolCall};
use serde_json::Value;

use crate::attach::Target;
use crate::goal::Line;
use crate::hook::Common;
use crate::launch::Permission;
use crate::{claude, codex, Attach};

/// Everything that differs between two CLIs.
pub trait AgentCli: Sync {
    fn kind(&self) -> Agent;

    /// Where the sessions of this CLI are found on disk.
    fn store(&self) -> &'static dyn SessionStore;
    /// The arguments of a new session, before the permission and the rules.
    fn new_args(&self) -> Vec<String>;
    /// The arguments that resume the session `id`.
    fn resume_args(&self, id: &str) -> Vec<String>;
    /// The arguments of a whole launch in the form the CLI reads them.
    fn launch_args(&self, args: Vec<String>) -> Vec<String> {
        args
    }
    /// The arguments of the CLI's own sign-in.
    fn login_args(&self, account: &Account) -> Vec<String>;
    /// The arguments that sign the CLI out.
    fn logout_args(&self) -> &'static [&'static str];
    /// The command that says whether a home holds a login, and the phrase of its answer when it holds none.
    fn whoami(&self) -> (&'static [&'static str], &'static str);
    /// The environment that makes the CLI read this account.
    fn launch_env(&self, account: &Account) -> LaunchEnv;
    /// Where this account's sessions are written.
    fn session_root(&self, account: &Account, home: &Path) -> PathBuf;
    /// The permission choices, `CLI default` first.
    fn permission_choices(&self) -> &'static [Permission];
    /// The site whose browser login a sign-in reuses.
    fn site(&self) -> &'static str;

    /// The arguments and environment that attach the rules of `target`.
    fn attach(&self, target: &Target) -> io::Result<Attach>;
    /// One tool call of a hook input in the shape the rules use.
    fn tool_call(&self, tool: &str, input: &Value) -> ToolCall;
    /// How the tool call of a `PostToolUse` input ended.
    fn outcome(&self, common: &Common<'_>) -> Outcome;
    /// What one line of a transcript is to the search for the goal line of a turn.
    fn turn_line(&self, line: &str) -> Line;
    /// True when the CLI writes a tool call and the text before it to the transcript only after the hooks of that call ran.
    fn transcript_trails_hooks(&self) -> bool;
}

/// Claude Code.
pub struct Claude;
/// Codex.
pub struct Codex;

impl AgentCli for Claude {
    fn kind(&self) -> Agent {
        Agent::Claude
    }
    fn store(&self) -> &'static dyn SessionStore {
        &claude::discovery::ClaudeStore
    }
    fn new_args(&self) -> Vec<String> {
        claude::launch::new_args()
    }
    fn resume_args(&self, id: &str) -> Vec<String> {
        claude::launch::resume_args(id)
    }
    fn launch_args(&self, args: Vec<String>) -> Vec<String> {
        claude::launch::one_settings(args)
    }
    fn login_args(&self, account: &Account) -> Vec<String> {
        claude::launch::login_args(account)
    }
    fn logout_args(&self) -> &'static [&'static str] {
        claude::launch::LOGOUT
    }
    fn whoami(&self) -> (&'static [&'static str], &'static str) {
        claude::auth::WHOAMI
    }
    fn launch_env(&self, account: &Account) -> LaunchEnv {
        claude::launch::launch_env(account)
    }
    fn session_root(&self, account: &Account, home: &Path) -> PathBuf {
        claude::launch::session_root(account, home)
    }
    fn permission_choices(&self) -> &'static [Permission] {
        &claude::launch::PERMISSIONS
    }
    fn site(&self) -> &'static str {
        claude::launch::SITE
    }
    fn attach(&self, target: &Target) -> io::Result<Attach> {
        claude::attach::attach(target)
    }
    fn tool_call(&self, tool: &str, input: &Value) -> ToolCall {
        claude::hook::call(tool, input)
    }
    fn outcome(&self, _common: &Common<'_>) -> Outcome {
        Outcome::Passed
    }
    fn turn_line(&self, line: &str) -> Line {
        claude::goal::turn_line(line)
    }
    fn transcript_trails_hooks(&self) -> bool {
        true
    }
}

impl AgentCli for Codex {
    fn kind(&self) -> Agent {
        Agent::Codex
    }
    fn store(&self) -> &'static dyn SessionStore {
        &codex::discovery::CodexStore
    }
    fn new_args(&self) -> Vec<String> {
        codex::launch::new_args()
    }
    fn resume_args(&self, id: &str) -> Vec<String> {
        codex::launch::resume_args(id)
    }
    fn login_args(&self, _account: &Account) -> Vec<String> {
        codex::launch::login_args()
    }
    fn logout_args(&self) -> &'static [&'static str] {
        codex::launch::LOGOUT
    }
    fn whoami(&self) -> (&'static [&'static str], &'static str) {
        codex::auth::WHOAMI
    }
    fn launch_env(&self, account: &Account) -> LaunchEnv {
        codex::launch::launch_env(account)
    }
    fn session_root(&self, account: &Account, home: &Path) -> PathBuf {
        codex::launch::session_root(account, home)
    }
    fn permission_choices(&self) -> &'static [Permission] {
        &codex::launch::PERMISSIONS
    }
    fn site(&self) -> &'static str {
        codex::launch::SITE
    }
    fn attach(&self, target: &Target) -> io::Result<Attach> {
        Ok(codex::attach::attach(target))
    }
    fn tool_call(&self, tool: &str, input: &Value) -> ToolCall {
        codex::hook::call(tool, input)
    }
    fn outcome(&self, common: &Common<'_>) -> Outcome {
        codex::hook::outcome(common)
    }
    fn turn_line(&self, line: &str) -> Line {
        codex::goal::turn_line(line)
    }
    fn transcript_trails_hooks(&self) -> bool {
        false
    }
}

/// The implementation of `agent`.
pub fn cli(agent: Agent) -> &'static dyn AgentCli {
    match agent {
        Agent::Claude => &Claude,
        Agent::Codex => &Codex,
    }
}

/// Every CLI Ceiba knows.
pub static CLIS: [&dyn AgentCli; 2] = [&Claude, &Codex];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_cli_answers_for_its_own_kind() {
        for each in CLIS {
            assert_eq!(cli(each.kind()).kind(), each.kind());
            assert_eq!(each.store().agent(), each.kind());
            assert_eq!(each.permission_choices()[0].name, "CLI default");
            assert!(each
                .permission_choices()
                .iter()
                .all(|choice| choice.agent == each.kind()));
        }
    }
}
