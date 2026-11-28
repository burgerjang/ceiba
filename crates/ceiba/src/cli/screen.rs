//! `ceiba` with no arguments: shows the first screen on the first start, then opens the list of every workspace.

use std::process::ExitCode;

use ceiba_core::private::data_root;
use ceiba_core::State;

use crate::app::sources::{start_folder, DiskSources};
use crate::app::{run, App};

/// Opens the screen on the working folder.
pub fn run() -> ExitCode {
    let home = data_root();
    let first_run = !home.join(".welcomed").exists();
    let binary = match std::env::current_exe().and_then(|path| path.canonicalize()) {
        Ok(binary) => binary,
        Err(error) => {
            eprintln!("ceiba: cannot find its own binary: {error}");
            return ExitCode::from(2);
        }
    };
    let cwd = std::env::current_dir().unwrap_or_default();
    let all = std::env::args().any(|arg| arg == "--all");
    let sources = DiskSources::new(home.clone(), binary, Vec::new());
    let mut app = App::new(home.clone(), None, Box::new(sources), State::load());
    app.started_in = if all { None } else { start_folder(&cwd) };
    if first_run {
        app.welcome();
        let _ = ceiba_core::private::create_dir_private(&home);
        let _ = ceiba_core::private::write_atomic(&home.join(".welcomed"), b"");
    }
    match run::run(app) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("ceiba: the screen stopped: {error}");
            ExitCode::from(1)
        }
    }
}
