//! `ceiba pack check`, `ceiba pack explain` and `ceiba guard test`.

use std::io;
use std::path::PathBuf;
use std::process::ExitCode;

use ceiba_core::private::data_root;
use ceiba_rules::check::{check, has_errors, report};
use ceiba_rules::event::ToolCall;
use ceiba_rules::guard::{protect_home, Guards};
use ceiba_rules::layers::{load, pack_dirs, Rules};
use ceiba_rules::pack::Level;
use ceiba_rules::path::Place;
use ceiba_rules::shell;

use crate::builtin;

/// Merges the folders given; with no folder it merges the built-in pack and the packs of the user.
pub fn rules_for(dirs: &[PathBuf]) -> io::Result<Rules> {
    if !dirs.is_empty() {
        return Ok(load(dirs));
    }
    let home = data_root();
    let builtin = builtin::unpack(&home)?;
    Ok(load(&pack_dirs(&builtin, &home.join("packs"))))
}

fn failed(error: io::Error) -> ExitCode {
    eprintln!("ceiba: cannot read the packs: {error}");
    ExitCode::from(2)
}

fn count(number: usize, word: &str) -> String {
    let plural = if number == 1 { "" } else { "s" };
    format!("{number} {word}{plural}")
}

/// Prints every problem of the merged packs; the exit code is 1 when one of them is an error.
pub fn pack_check(dirs: &[PathBuf]) -> ExitCode {
    let rules = match rules_for(dirs) {
        Ok(rules) => rules,
        Err(error) => return failed(error),
    };
    let problems = check(&rules);
    let packs = count(rules.layers.len(), "pack");
    if problems.is_empty() {
        println!("ceiba: no problem in {packs}");
        return ExitCode::SUCCESS;
    }
    println!("{}", report(&problems));
    let errors = problems
        .iter()
        .filter(|problem| problem.level == Level::Error)
        .count();
    let warnings = problems.len() - errors;
    println!(
        "ceiba: {} and {} in {packs}",
        count(errors, "error"),
        count(warnings, "warning")
    );
    if has_errors(&problems) {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

/// Prints which pack gives each rule and what was replaced or turned off.
pub fn pack_explain(dirs: &[PathBuf]) -> ExitCode {
    match rules_for(dirs) {
        Ok(rules) => {
            println!("{}", rules.explain());
            ExitCode::SUCCESS
        }
        Err(error) => failed(error),
    }
}

/// Prints how Ceiba reads a shell command and which guards refuse it.
pub fn guard_test(packs: &[PathBuf], command: &str) -> ExitCode {
    let rules = match rules_for(packs) {
        Ok(rules) => rules,
        Err(error) => return failed(error),
    };
    let parsed = shell::parse(command);
    let read: Vec<String> = parsed
        .commands
        .iter()
        .map(|simple| simple.text().replace('\n', " "))
        .collect();
    println!("read as: {}", read.join(" | "));
    if let Some(reason) = &parsed.unjudged {
        println!("cannot be judged: {reason}");
    }
    let cwd = std::env::current_dir().unwrap_or_default();
    let cwd = cwd.to_string_lossy();
    let user_home = std::env::var("HOME").ok();
    let place = Place {
        cwd: &cwd,
        home: user_home.as_deref(),
    };
    let call = ToolCall::shell(command);
    let mut denials = Guards::new(rules.guards).matching(&call, &place);
    denials.extend(protect_home(&call, &place, &data_root().to_string_lossy()));
    if denials.is_empty() {
        println!("no guard refuses this command");
    }
    for denial in denials {
        let from = if denial.layer.is_empty() {
            "built into Ceiba".to_string()
        } else {
            format!("pack {}", denial.layer)
        };
        println!(
            "refused by `{}` ({from})\n  {}",
            denial.guard, denial.reason
        );
    }
    ExitCode::SUCCESS
}
