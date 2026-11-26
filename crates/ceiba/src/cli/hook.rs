//! `ceiba hook <cli> <event>`: the one command that every hook of a session calls.

use std::io::{Read, Write};
use std::process::ExitCode;

use ceiba_agents::hook::{agent_named, Reply};

use crate::hook::{answer, cannot_check, quiet_panics, shielded, trace, Context};

/// Reads the hook input from standard input and answers the CLI: a failure blocks `PreToolUse` and lets every other event go on; a panic anywhere follows the same rule.
pub fn hook(cli: &str, event: &str) -> ExitCode {
    quiet_panics();
    let reply = shielded(event, || answer_input(cli, event));
    let _ = std::io::stdout().write_all(reply.stdout.as_bytes());
    let _ = std::io::stderr().write_all(reply.stderr.as_bytes());
    ExitCode::from(u8::try_from(reply.code).unwrap_or(1))
}

fn answer_input(cli: &str, event: &str) -> Reply {
    let mut input = Vec::new();
    let _ = std::io::stdin().read_to_end(&mut input);
    if event == "statusline" {
        let line = crate::statusline::run(&input, &crate::statusline::config_dir());
        return Reply {
            stdout: format!("{line}\n"),
            ..Reply::default()
        };
    }
    if let Some(file) = std::env::var_os("CEIBA_HOOK_TRACE").filter(|file| !file.is_empty()) {
        trace(std::path::Path::new(&file), cli, event, &input);
    }
    let Some(agent) = agent_named(cli) else {
        if event == "PreToolUse" {
            return cannot_check(&format!("`{cli}` is not a CLI that Ceiba knows"));
        }
        return Reply::default();
    };
    let ctx = Context::from_env(agent);
    answer(&ctx, event, &input)
}
