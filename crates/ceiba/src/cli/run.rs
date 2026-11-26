//! `ceiba run <cli>`: starts one CLI session in this terminal with the rules attached.

use std::io;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::Duration;

use ceiba_agents::attach::Target;
use ceiba_core::private::{create_dir_private, data_root};
use ceiba_core::Agent;
use ceiba_rules::check::{check, has_errors};
use ceiba_rules::snapshot;

use super::rules::rules_for;
use crate::pointer::{self, Pointer};

/// What `ceiba run` was asked to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunArgs {
    pub agent: Agent,
    pub packs: Vec<PathBuf>,
    pub print: bool,
    pub rest: Vec<String>,
}

/// One launch that is ready: the program, its arguments and the variables to set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Launch {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub warning: Option<String>,
}

/// Points `<home>/bin/ceiba-hook` at this binary, so that the hook command line never changes.
pub fn link_hook(home: &Path, binary: &Path) -> io::Result<PathBuf> {
    let link = home.join("bin").join("ceiba-hook");
    if std::fs::read_link(&link).is_ok_and(|target| target == binary) {
        return Ok(link);
    }
    create_dir_private(&home.join("bin"))?;
    if link.symlink_metadata().is_ok() {
        std::fs::remove_file(&link)?;
    }
    std::os::unix::fs::symlink(binary, &link)?;
    Ok(link)
}

/// A pane name that no other process and no other second can give.
pub fn pane_id() -> String {
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    format!("run-{stamp}-{}", std::process::id())
}

/// How long a new snapshot stays even when no pane names it yet.
const RULES_GRACE: Duration = Duration::from_secs(600);

/// Records that this process holds `pane`, which starts on `rules` built from `packs`, and turns the link of the pane to them.
fn keep_rules(home: &Path, pane: &str, rules: &Path, packs: &[PathBuf]) -> io::Result<()> {
    let packs: Vec<PathBuf> = packs
        .iter()
        .map(|pack| pack.canonicalize().unwrap_or_else(|_| pack.clone()))
        .collect();
    let kept = Pointer {
        pid: std::process::id(),
        rules: rules.to_path_buf(),
        now: Some(rules.to_path_buf()),
        stamp: Some(pointer::stamp(home, &packs)),
        packs,
        reopen: false,
    };
    pointer::write(home, pane, &kept)?;
    pointer::point(home, pane, rules)
}

pub(crate) fn alive(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    // SAFETY: signal 0 only asks whether the process exists.
    let sent = unsafe { libc::kill(pid, 0) };
    sent == 0 || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// The rules folders of panes whose process still runs: the one of each launch, and the one its hooks read now when that is another.
fn rules_in_use(home: &Path) -> Vec<PathBuf> {
    let Ok(read) = std::fs::read_dir(home.join("run")) else {
        return Vec::new();
    };
    read.flatten()
        .filter_map(|entry| std::fs::read(entry.path().join("rules.json")).ok())
        .filter_map(|bytes| serde_json::from_slice::<Pointer>(&bytes).ok())
        .filter(|kept| alive(kept.pid))
        .flat_map(|kept| {
            let now = kept.now.filter(|now| *now != kept.rules);
            std::iter::once(kept.rules).chain(now)
        })
        .collect()
}

/// Builds the rules snapshot of `packs` and the launch additions of one session; also says when the packs have errors.
pub fn attach_rules(
    agent: Agent,
    packs: &[PathBuf],
    home: &Path,
    binary: &Path,
    pane: String,
    resume_of: Option<String>,
) -> io::Result<(ceiba_agents::Attach, Option<String>)> {
    create_dir_private(home)?;
    let rules = rules_for(packs)?;
    let warning = has_errors(&check(&rules))
        .then(|| "the packs have errors; run `ceiba pack check` to see them".to_string());
    let cache = home.join("cache").join("rules");
    let built = snapshot::build(&rules, &cache)?;
    keep_rules(home, &pane, &built.dir, packs)?;
    snapshot::prune(&cache, &rules_in_use(home), RULES_GRACE)?;
    link_hook(home, binary)?;
    let target = Target {
        home: home.to_path_buf(),
        pane,
        snapshot: built.dir,
        resume_of,
    };
    Ok((ceiba_agents::attach(agent, &target)?, warning))
}

/// Builds the rules snapshot and the command that starts the session with it.
pub fn prepare(args: &RunArgs, home: &Path, binary: &Path, pane: String) -> io::Result<Launch> {
    let (attach, warning) = attach_rules(args.agent, &args.packs, home, binary, pane, None)?;
    let mut launch_args = attach.args;
    launch_args.extend(args.rest.iter().cloned());
    Ok(Launch {
        program: args.agent.program().to_string(),
        args: launch_args,
        env: attach.env,
        warning,
    })
}

fn quoted(word: &str) -> String {
    let plain = !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./=:,@%+".contains(c));
    if plain {
        word.to_string()
    } else {
        format!("'{}'", word.replace('\'', "'\\''"))
    }
}

impl Launch {
    /// The launch as one shell line, for `--print-command`.
    pub fn line(&self) -> String {
        let mut words: Vec<String> = self
            .env
            .iter()
            .map(|(name, value)| format!("{name}={}", quoted(value)))
            .collect();
        words.push(quoted(&self.program));
        words.extend(self.args.iter().map(|arg| quoted(arg)));
        words.join(" ")
    }
}

/// Starts the session; this process becomes the CLI, so the CLI owns the terminal.
pub fn run(args: &RunArgs) -> ExitCode {
    let home = data_root();
    let binary = match std::env::current_exe().and_then(|path| path.canonicalize()) {
        Ok(binary) => binary,
        Err(error) => {
            eprintln!("ceiba: cannot find its own binary: {error}");
            return ExitCode::from(2);
        }
    };
    let launch = match prepare(args, &home, &binary, pane_id()) {
        Ok(launch) => launch,
        Err(error) => {
            eprintln!("ceiba: cannot attach the rules: {error}");
            return ExitCode::from(2);
        }
    };
    if let Some(warning) = &launch.warning {
        eprintln!("ceiba: {warning}");
    }
    if args.print {
        println!("{}", launch.line());
        return ExitCode::SUCCESS;
    }
    let mut command = Command::new(&launch.program);
    for name in ceiba_agents::launch::PARENT_SESSION {
        command.env_remove(name);
    }
    let error = command
        .args(&launch.args)
        .envs(launch.env.iter().map(|(name, value)| (name, value)))
        .exec();
    eprintln!("ceiba: cannot start `{}`: {error}", launch.program);
    ExitCode::from(127)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(root: &Path, file: &str, text: &str) {
        let path = root.join(file);
        std::fs::create_dir_all(path.parent().expect("the file has a folder")).expect("folder");
        std::fs::write(path, text).expect("file");
    }

    fn pack(root: &Path) -> PathBuf {
        let pack = root.join("pack");
        put(&pack, "pack.toml", "name = \"test\"\n");
        put(&pack, "router.md", "# Router\n");
        put(
            &pack,
            "skills/verify/SKILL.md",
            "---\ndescription: Prove it.\n---\n",
        );
        pack
    }

    fn age(folder: &Path) {
        let old = std::time::SystemTime::now() - Duration::from_secs(3600);
        std::fs::File::open(folder)
            .and_then(|file| file.set_modified(old))
            .expect("old");
    }

    #[test]
    fn a_launch_removes_old_rules_that_only_ended_panes_used() {
        let dir = tempfile::tempdir().expect("temp dir");
        let home = dir.path().join("home");
        let cache = home.join("cache/rules");
        let mut ended = Command::new("true").spawn().expect("a process");
        ended.wait().expect("it ends");
        for (pane, pid) in [("live", std::process::id()), ("ended", ended.id())] {
            let rules = cache.join(pane);
            std::fs::create_dir_all(&rules).expect("rules");
            age(&rules);
            keep_rules(&home, pane, &rules, &[]).expect("owner");
            if pid != std::process::id() {
                let mut kept = pointer::read(&home, pane).expect("pointer");
                kept.pid = pid;
                pointer::write(&home, pane, &kept).expect("owner");
            }
        }
        assert_eq!(rules_in_use(&home), [cache.join("live")]);
        let (attach, _) = attach_rules(
            Agent::Codex,
            &[pack(dir.path())],
            &home,
            &dir.path().join("ceiba"),
            "new".to_string(),
            None,
        )
        .expect("attached");
        assert!(cache.join("live").is_dir());
        assert!(!cache.join("ended").exists());
        let rules = attach
            .env
            .iter()
            .find(|(name, _)| name == "CEIBA_RULES")
            .map(|(_, value)| PathBuf::from(value))
            .expect("rules");
        assert!(rules.is_dir());
        assert!(rules_in_use(&home).contains(&rules));
    }

    #[test]
    fn a_claude_launch_gets_a_plugin_folder_and_the_session_variables() {
        let dir = tempfile::tempdir().expect("temp dir");
        let home = dir.path().join("home");
        let args = RunArgs {
            agent: Agent::Claude,
            packs: vec![pack(dir.path())],
            print: true,
            rest: vec!["-p".to_string(), "say hi".to_string()],
        };
        let binary = dir.path().join("ceiba");
        let launch = prepare(&args, &home, &binary, "run-1".to_string()).expect("prepared");
        assert_eq!(launch.program, "claude");
        assert_eq!(launch.args[0], "--plugin-dir");
        assert!(Path::new(&launch.args[1])
            .join("hooks/hooks.json")
            .is_file());
        assert!(launch.args[2].starts_with("--settings="));
        let kept = pointer::read(&home, "run-1").expect("pointer");
        assert_eq!(kept.now.as_deref(), Some(kept.rules.as_path()));
        assert!(kept.stamp.is_some());
        assert_eq!(
            std::fs::read_link(pointer::link(&home, "run-1")).expect("link"),
            kept.rules
        );
        assert!(kept.rules.join("skills/verify/SKILL.md").is_file());
        assert_eq!(&launch.args[3..], ["-p", "say hi"]);
        let names: Vec<&str> = launch.env.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, ["CEIBA_HOME", "CEIBA_PANE", "CEIBA_RULES"]);
        assert_eq!(launch.warning, None);
        assert_eq!(
            std::fs::read_link(home.join("bin/ceiba-hook")).expect("link"),
            binary
        );
        assert!(launch.line().ends_with(" -p 'say hi'"), "{}", launch.line());
        assert!(
            launch.line().starts_with("CEIBA_HOME="),
            "{}",
            launch.line()
        );
    }

    #[test]
    fn a_codex_launch_gets_one_hook_argument_for_each_event() {
        let dir = tempfile::tempdir().expect("temp dir");
        let home = dir.path().join("home");
        let args = RunArgs {
            agent: Agent::Codex,
            packs: vec![pack(dir.path())],
            print: true,
            rest: vec!["exec".to_string(), "hello".to_string()],
        };
        let launch =
            prepare(&args, &home, Path::new("/opt/ceiba"), "run-2".to_string()).expect("prepared");
        assert_eq!(launch.program, "codex");
        assert_eq!(launch.args.len(), 16);
        assert!(launch.args[1].starts_with("hooks.SessionStart=[{hooks=[{type=\"command\""));
        assert_eq!(&launch.args[14..], ["exec", "hello"]);
    }

    #[test]
    fn the_hook_link_follows_the_binary_when_it_moves() {
        let dir = tempfile::tempdir().expect("temp dir");
        let first = link_hook(dir.path(), Path::new("/opt/one/ceiba")).expect("first");
        assert_eq!(
            std::fs::read_link(&first).expect("link"),
            Path::new("/opt/one/ceiba")
        );
        link_hook(dir.path(), Path::new("/opt/two/ceiba")).expect("second");
        assert_eq!(
            std::fs::read_link(&first).expect("link"),
            Path::new("/opt/two/ceiba")
        );
    }

    #[test]
    fn a_pack_with_an_error_still_launches_and_says_so() {
        let dir = tempfile::tempdir().expect("temp dir");
        let broken = dir.path().join("broken");
        put(&broken, "pack.toml", "name = \"broken\"\n");
        let args = RunArgs {
            agent: Agent::Codex,
            packs: vec![broken],
            print: true,
            rest: Vec::new(),
        };
        let launch = prepare(
            &args,
            &dir.path().join("home"),
            Path::new("/opt/ceiba"),
            "run-3".to_string(),
        )
        .expect("prepared");
        assert!(launch.warning.is_some());
    }

    #[test]
    fn pane_names_carry_the_time_and_the_process() {
        let pane = pane_id();
        assert!(
            pane.starts_with("run-") && pane.ends_with(&std::process::id().to_string()),
            "{pane}"
        );
    }
}
