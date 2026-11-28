//! The command line of the binary: the arguments and the subcommands that do not open the screen.

pub mod hook;
mod invocation;
pub mod list;
pub mod rules;
pub mod run;
pub mod screen;

pub use self::invocation::{arguments, run};
