//! `ceiba list`: the sessions the screen shows, as text or JSON, for scripts and for checking.

use std::collections::HashSet;
use std::path::PathBuf;
use std::process::ExitCode;

use ceiba_core::private::data_root;
use ceiba_core::State;
use chrono::Utc;
use serde_json::json;

use crate::app::sources::DiskSources;
use crate::app::Sources;

/// What `ceiba list` prints.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ListArgs {
    pub json: bool,
    pub active_only: bool,
    pub folder: Option<PathBuf>,
}

/// Prints every session that is not a helper, with its account and whether the list counts it as active.
pub fn run(args: &ListArgs) -> ExitCode {
    let home = data_root();
    let mut sources = DiskSources::new(home, PathBuf::new(), Vec::new());
    let state = State::load();
    let now = Utc::now();
    let protected = HashSet::new();
    let mut rows = Vec::new();
    for session in sources.sessions() {
        if session.is_subagent {
            continue;
        }
        if args
            .folder
            .as_ref()
            .is_some_and(|folder| !session.cwd.starts_with(folder))
        {
            continue;
        }
        let active = state.is_active_session(&session, now, &protected);
        if args.active_only && !active {
            continue;
        }
        rows.push((sources.account_of(&session), active, session));
    }
    if args.json {
        let list: Vec<_> = rows
            .iter()
            .map(|(account, active, session)| {
                json!({
                    "id": session.id,
                    "cli": session.agent.as_str(),
                    "account": account,
                    "cwd": session.cwd,
                    "file": session.file,
                    "title": state.label_for(&session.id).unwrap_or(&session.title),
                    "active": active,
                    "archived": state.is_session_archived(session),
                    "tokens": session.tokens.fresh(),
                    "last_active": session.last_active,
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&list).unwrap_or_default()
        );
    } else {
        for (account, active, session) in &rows {
            let mark = if *active { "active" } else { "-" };
            let title = state.label_for(&session.id).unwrap_or(&session.title);
            println!(
                "{:<7} {:<10} {:<7} {}  {}",
                session.agent.as_str(),
                account,
                mark,
                session.id,
                title
            );
        }
        let active = rows.iter().filter(|(_, active, _)| *active).count();
        println!("ceiba: {} sessions, {active} active", rows.len());
    }
    ExitCode::SUCCESS
}
