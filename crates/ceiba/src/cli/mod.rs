//! The command line of the binary: the arguments and the subcommands that do not open the screen.

pub mod hook;
pub mod list;
pub mod rules;
pub mod run;
pub mod screen;

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;

use ceiba_core::Agent;

use self::run::RunArgs;

const VERSION: &str = concat!("ceiba ", env!("CARGO_PKG_VERSION"));

const HELP: &str = "\
Run Claude Code and Codex sessions in one terminal and attach rules to them.

Usage: ceiba [--all]
       ceiba run <claude|codex> [--pack DIR]... [--print-command] [--] [ARGS]...
       ceiba list [--json] [--active] [--folder DIR]
       ceiba pack check [DIR]...
       ceiba pack explain [DIR]...
       ceiba guard test [--pack DIR]... <COMMAND>

Commands:
  run            Start one CLI session in this terminal with the rules attached
  list           Print the sessions the screen shows
  pack check     List what is wrong in the packs; DIRs replace the installed packs
  pack explain   Show which pack gives each rule
  guard test     Show which guards refuse a shell command
  hook           Answer one hook event of a session; sessions call this, people do not

Options:
  -h, --help         Print this help
  -v, -V, --version  Print the version";

/// What one invocation asks for.
#[derive(Debug, PartialEq, Eq)]
enum Invocation {
    Version,
    Help,
    Screen,
    PackCheck(Vec<PathBuf>),
    PackExplain(Vec<PathBuf>),
    GuardTest {
        packs: Vec<PathBuf>,
        command: String,
    },
    Run(RunArgs),
    List(list::ListArgs),
    Hook {
        cli: String,
        event: String,
    },
    Wrong(String),
}

fn parse_pack(rest: &[String]) -> Invocation {
    let dirs = || rest[1..].iter().map(PathBuf::from).collect();
    match rest.first().map(String::as_str) {
        Some("check") => Invocation::PackCheck(dirs()),
        Some("explain") => Invocation::PackExplain(dirs()),
        _ => Invocation::Wrong("usage: ceiba pack check|explain [DIR]...".to_string()),
    }
}

fn parse_guard(rest: &[String]) -> Invocation {
    let usage =
        || Invocation::Wrong("usage: ceiba guard test [--pack DIR]... <COMMAND>".to_string());
    if rest.first().map(String::as_str) != Some("test") {
        return usage();
    }
    let mut packs = Vec::new();
    let mut at = 1;
    while rest.get(at).map(String::as_str) == Some("--pack") {
        let Some(dir) = rest.get(at + 1) else {
            return usage();
        };
        packs.push(PathBuf::from(dir));
        at += 2;
    }
    match &rest[at.min(rest.len())..] {
        [command] => Invocation::GuardTest {
            packs,
            command: command.clone(),
        },
        _ => usage(),
    }
}

fn parse_list(rest: &[String]) -> Invocation {
    let mut list = list::ListArgs::default();
    let mut at = 0;
    while let Some(arg) = rest.get(at) {
        match (arg.as_str(), rest.get(at + 1)) {
            ("--json", _) => list.json = true,
            ("--active", _) => list.active_only = true,
            ("--folder", Some(dir)) => {
                list.folder = Some(PathBuf::from(dir));
                at += 1;
            }
            _ => {
                return Invocation::Wrong(
                    "usage: ceiba list [--json] [--active] [--folder DIR]".to_string(),
                )
            }
        }
        at += 1;
    }
    Invocation::List(list)
}

fn parse_run(rest: &[String]) -> Invocation {
    let usage = || {
        Invocation::Wrong(
            "usage: ceiba run <claude|codex> [--pack DIR]... [--print-command] [--] [ARGS]..."
                .to_string(),
        )
    };
    let agent = match rest.first().map(String::as_str) {
        Some("claude") => Agent::Claude,
        Some("codex") => Agent::Codex,
        _ => return usage(),
    };
    let mut run = RunArgs {
        agent,
        packs: Vec::new(),
        print: false,
        rest: Vec::new(),
    };
    let mut at = 1;
    while let Some(arg) = rest.get(at) {
        match arg.as_str() {
            "--pack" => {
                let Some(dir) = rest.get(at + 1) else {
                    return usage();
                };
                run.packs.push(PathBuf::from(dir));
                at += 2;
            }
            "--print-command" => {
                run.print = true;
                at += 1;
            }
            "--" => {
                at += 1;
                break;
            }
            _ => break,
        }
    }
    run.rest = rest[at.min(rest.len())..].to_vec();
    Invocation::Run(run)
}

/// The first argument decides; anything that is not a known word opens the screen.
fn parse(args: impl IntoIterator<Item = OsString>) -> Invocation {
    let args: Vec<String> = args
        .into_iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    match args.first().map(String::as_str) {
        Some("-v" | "-V" | "--version") => Invocation::Version,
        Some("-h" | "--help") => Invocation::Help,
        Some("--all") => Invocation::Screen,
        Some("pack") => parse_pack(&args[1..]),
        Some("guard") => parse_guard(&args[1..]),
        Some("run") => parse_run(&args[1..]),
        Some("list") => parse_list(&args[1..]),
        Some("hook") => match &args[1..] {
            [cli, event] => Invocation::Hook {
                cli: cli.clone(),
                event: event.clone(),
            },
            _ => Invocation::Wrong("usage: ceiba hook <claude|codex> <EVENT>".to_string()),
        },
        _ => Invocation::Screen,
    }
}

/// The arguments of a process started as `program`; the hook link `ceiba-hook` means `ceiba hook`.
pub fn arguments(
    program: Option<OsString>,
    rest: impl IntoIterator<Item = OsString>,
) -> Vec<OsString> {
    let as_hook = program
        .map(PathBuf::from)
        .and_then(|path| path.file_name().map(|name| name == "ceiba-hook"))
        .unwrap_or(false);
    let mut args: Vec<OsString> = Vec::new();
    if as_hook {
        args.push(OsString::from("hook"));
    }
    args.extend(rest);
    args
}

/// Runs one invocation of the binary and returns its exit code.
pub fn run(args: impl IntoIterator<Item = OsString>) -> ExitCode {
    match parse(args) {
        Invocation::Version => println!("{VERSION}"),
        Invocation::Help => println!("{VERSION}\n{HELP}"),
        Invocation::Screen => return screen::run(),
        Invocation::PackCheck(dirs) => return rules::pack_check(&dirs),
        Invocation::PackExplain(dirs) => return rules::pack_explain(&dirs),
        Invocation::GuardTest { packs, command } => return rules::guard_test(&packs, &command),
        Invocation::Run(args) => return run::run(&args),
        Invocation::List(args) => return list::run(&args),
        Invocation::Hook { cli, event } => return hook::hook(&cli, &event),
        Invocation::Wrong(usage) => {
            eprintln!("ceiba: {usage}");
            return ExitCode::from(2);
        }
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(args: &[&str]) -> Invocation {
        parse(args.iter().map(OsString::from))
    }

    #[test]
    fn version_flags_ask_for_the_version() {
        assert_eq!(parsed(&["-v"]), Invocation::Version);
        assert_eq!(parsed(&["-V"]), Invocation::Version);
        assert_eq!(parsed(&["--version"]), Invocation::Version);
        assert_eq!(VERSION, "ceiba 0.0.1");
    }

    #[test]
    fn help_flags_ask_for_the_help() {
        assert_eq!(parsed(&["-h"]), Invocation::Help);
        assert_eq!(parsed(&["--help"]), Invocation::Help);
        assert!(HELP.contains("--version") && HELP.contains("--help"));
        assert!(HELP.contains("pack check") && HELP.contains("guard test"));
    }

    #[test]
    fn anything_else_opens_the_screen() {
        for args in [&[][..], &["shop"], &["--Version"], &[""]] {
            assert_eq!(parsed(args), Invocation::Screen, "{args:?}");
        }
    }

    #[test]
    fn the_first_argument_decides() {
        assert_eq!(parsed(&["--help", "--version"]), Invocation::Help);
        assert_eq!(parsed(&["shop", "--version"]), Invocation::Screen);
    }

    #[cfg(unix)]
    #[test]
    fn an_argument_that_is_not_utf8_opens_the_screen() {
        use std::os::unix::ffi::OsStringExt;
        let raw = OsString::from_vec(vec![0x2d, 0x56, 0xff]);
        assert_eq!(parse([raw]), Invocation::Screen);
    }

    #[test]
    fn pack_commands_take_folders() {
        assert_eq!(parsed(&["pack", "check"]), Invocation::PackCheck(vec![]));
        assert_eq!(
            parsed(&["pack", "check", "a", "b"]),
            Invocation::PackCheck(vec![PathBuf::from("a"), PathBuf::from("b")])
        );
        assert_eq!(
            parsed(&["pack", "explain", "a"]),
            Invocation::PackExplain(vec![PathBuf::from("a")])
        );
        assert!(matches!(parsed(&["pack"]), Invocation::Wrong(_)));
        assert!(matches!(parsed(&["pack", "build"]), Invocation::Wrong(_)));
    }

    #[test]
    fn guard_test_takes_one_command_and_any_number_of_packs() {
        assert_eq!(
            parsed(&["guard", "test", "git push -f"]),
            Invocation::GuardTest {
                packs: vec![],
                command: "git push -f".to_string()
            }
        );
        assert_eq!(
            parsed(&["guard", "test", "--pack", "a", "--pack", "b", "ls"]),
            Invocation::GuardTest {
                packs: vec![PathBuf::from("a"), PathBuf::from("b")],
                command: "ls".to_string()
            }
        );
        for args in [
            &["guard"][..],
            &["guard", "test"],
            &["guard", "test", "git", "push"],
            &["guard", "test", "--pack"],
            &["guard", "run", "ls"],
        ] {
            assert!(matches!(parsed(args), Invocation::Wrong(_)), "{args:?}");
        }
    }

    #[test]
    fn run_takes_a_cli_then_its_own_flags_then_the_arguments_of_the_cli() {
        let args = [
            "run",
            "codex",
            "--pack",
            "p",
            "--print-command",
            "--",
            "exec",
            "--pack",
        ];
        let Invocation::Run(run) = parsed(&args) else {
            panic!("`run codex` is a run");
        };
        assert_eq!(run.agent, Agent::Codex);
        assert_eq!(run.packs, [PathBuf::from("p")]);
        assert!(run.print);
        assert_eq!(run.rest, ["exec", "--pack"]);
        let Invocation::Run(run) = parsed(&["run", "claude", "-p", "hi"]) else {
            panic!("`run claude` is a run");
        };
        assert_eq!((run.agent, run.print), (Agent::Claude, false));
        assert_eq!(run.rest, ["-p", "hi"]);
        for args in [
            &["run"][..],
            &["run", "other"],
            &["run", "claude", "--pack"],
        ] {
            assert!(matches!(parsed(args), Invocation::Wrong(_)), "{args:?}");
        }
    }

    #[test]
    fn hook_takes_a_cli_and_an_event_and_the_hook_link_means_hook() {
        assert_eq!(
            parsed(&["hook", "claude", "Stop"]),
            Invocation::Hook {
                cli: "claude".to_string(),
                event: "Stop".to_string()
            }
        );
        assert!(matches!(parsed(&["hook", "claude"]), Invocation::Wrong(_)));
        let rest = || ["codex", "PreToolUse"].map(OsString::from);
        let linked = arguments(
            Some(OsString::from("/home/jane/.ceiba/bin/ceiba-hook")),
            rest(),
        );
        assert_eq!(linked, ["hook", "codex", "PreToolUse"].map(OsString::from));
        let plain = arguments(Some(OsString::from("/usr/local/bin/ceiba")), rest());
        assert_eq!(plain, ["codex", "PreToolUse"].map(OsString::from));
        assert_eq!(arguments(None, rest()).len(), 2);
    }

    #[test]
    fn list_takes_json_active_and_a_folder() {
        assert_eq!(
            parsed(&["list", "--json", "--active", "--folder", "/w"]),
            Invocation::List(list::ListArgs {
                json: true,
                active_only: true,
                folder: Some(PathBuf::from("/w"))
            })
        );
        assert!(matches!(
            parsed(&["list", "--folder"]),
            Invocation::Wrong(_)
        ));
    }
}
