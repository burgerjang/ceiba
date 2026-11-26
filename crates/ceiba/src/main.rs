//! The `ceiba` binary.

use std::process::ExitCode;

fn main() -> ExitCode {
    let mut args = std::env::args_os();
    let program = args.next();
    ceiba::cli::run(ceiba::cli::arguments(program, args))
}
