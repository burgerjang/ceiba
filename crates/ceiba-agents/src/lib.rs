//! Everything that differs between Claude Code and Codex: sessions on disk, launch commands, hooks.

pub mod attach;
pub mod claude;
pub mod cli;
pub mod codex;
pub mod goal;
pub mod hook;
pub mod launch;
pub mod limits;
pub mod sessions;
pub(crate) mod transcript;
pub mod updates;

use std::io;

use ceiba_core::Agent;

/// What a launch adds to a CLI so that the session gets the rules: extra arguments and environment.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Attach {
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

/// The launch additions that attach the rules of `target` to a session of `agent`.
pub fn attach(agent: Agent, target: &attach::Target) -> io::Result<Attach> {
    cli::cli(agent).attach(target)
}
