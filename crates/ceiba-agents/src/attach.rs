//! What both CLIs need to attach rules to a session: the hook command line and the session environment.

use std::path::{Path, PathBuf};

use crate::Attach;

/// The hook events that Ceiba attaches to on both CLIs.
pub const EVENTS: [&str; 7] = [
    "SessionStart",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "PermissionRequest",
    "Stop",
    "SessionEnd",
];

/// Where the rules of one launch are and where its hooks report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub home: PathBuf,
    pub pane: String,
    pub snapshot: PathBuf,
    pub resume_of: Option<String>,
}

impl Target {
    /// The link to the binary that every hook command calls.
    pub fn hook_program(&self) -> PathBuf {
        self.home.join("bin").join("ceiba-hook")
    }

    /// The environment that lets a hook find the data folder, the pane and the rules.
    pub fn env(&self) -> Vec<(String, String)> {
        let text = |path: &Path| path.to_string_lossy().into_owned();
        let mut env = vec![
            ("CEIBA_HOME".to_string(), text(&self.home)),
            ("CEIBA_PANE".to_string(), self.pane.clone()),
            ("CEIBA_RULES".to_string(), text(&self.snapshot)),
        ];
        if let Some(session) = &self.resume_of {
            env.push(("CEIBA_RESUME_OF".to_string(), session.clone()));
        }
        env
    }

    /// The folders a session reads its rules from: the link of the pane, which follows the packs, and the folder of the snapshots it leads to.
    pub fn rule_folders(&self) -> Vec<PathBuf> {
        let mut out = vec![self.home.join("run").join(&self.pane).join("rules")];
        out.extend(self.snapshot.parent().map(Path::to_path_buf));
        out
    }

    pub(crate) fn attach(&self, args: Vec<String>) -> Attach {
        Attach {
            args,
            env: self.env(),
        }
    }
}

fn quoted(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"))
}

/// How long the CLI may run one hook, in seconds; the hook keeps its own work under this.
pub const HOOK_TIMEOUT_SECONDS: u64 = 30;

/// The shell line of one hook. A tool call is blocked with a one-line reason when the binary is gone or ends with a code other than 0 or 2; every other event runs the binary and keeps its exit.
pub fn hook_command(program: &Path, cli: &str, event: &str) -> String {
    let shown = program.to_string_lossy().replace('\'', "");
    let program = quoted(program);
    if event != "PreToolUse" {
        return format!("if [ -x {program} ]; then exec {program} {cli} {event}; fi");
    }
    let missing = quoted(Path::new(&format!(
        "Ceiba could not check this call: the hook program {shown} is missing. Fix the rules or restart the pane."
    )));
    format!(
        "if [ -x {program} ]; then {{ {program} {cli} {event} 2>&3 3>&-; }} 3>&2 2>/dev/null; code=$?; [ \"$code\" -eq 0 ] || [ \"$code\" -eq 2 ] && exit \"$code\"; echo \"Ceiba could not check this call: the hook program ended with code $code. Fix the rules or restart the pane.\" >&2; exit 2; fi; echo {missing} >&2; exit 2"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hook_command_runs_the_link_only_when_it_is_there() {
        let line = hook_command(
            Path::new("/home/jane/.ceiba/bin/ceiba-hook"),
            "codex",
            "Stop",
        );
        assert_eq!(
            line,
            "if [ -x '/home/jane/.ceiba/bin/ceiba-hook' ]; then exec '/home/jane/.ceiba/bin/ceiba-hook' codex Stop; fi"
        );
        let odd = hook_command(Path::new("/home/o'brien/a b/ceiba-hook"), "claude", "Stop");
        assert!(
            odd.contains("'/home/o'\\''brien/a b/ceiba-hook' claude Stop"),
            "{odd}"
        );
    }

    #[test]
    fn the_hook_command_really_runs_under_a_shell() {
        let dir = tempfile::tempdir().expect("temp dir");
        let folder = dir.path().join("a b's");
        std::fs::create_dir_all(&folder).expect("folder");
        let program = folder.join("ceiba-hook");
        std::fs::write(&program, "#!/bin/sh\necho \"$1 $2\"\nexit 2\n").expect("script");
        let run = |line: &str| {
            std::process::Command::new("/bin/sh")
                .args(["-c", line])
                .output()
                .expect("sh runs")
        };
        let missing = run(&hook_command(&program, "claude", "Stop"));
        assert_eq!((missing.status.code(), missing.stdout.len()), (Some(0), 0));
        let blocked = run(&hook_command(&program, "claude", "PreToolUse"));
        assert_eq!(
            blocked.status.code(),
            Some(2),
            "a missing program blocks a tool call"
        );
        let reason = String::from_utf8_lossy(&blocked.stderr).into_owned();
        assert!(
            reason.starts_with("Ceiba could not check this call: the hook program")
                && reason
                    .trim_end()
                    .ends_with("Fix the rules or restart the pane.")
                && reason.trim_end().lines().count() == 1,
            "{reason}"
        );
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).expect("mode");
        let present = run(&hook_command(&program, "claude", "Stop"));
        assert_eq!(present.status.code(), Some(2));
        assert_eq!(String::from_utf8_lossy(&present.stdout), "claude Stop\n");
    }

    #[test]
    fn a_tool_call_is_blocked_when_the_hook_program_dies_or_fails() {
        use std::io::Write;
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("temp dir");
        let program = dir.path().join("ceiba-hook");
        let run = |body: &str, event: &str| {
            std::fs::write(&program, format!("#!/bin/sh\n{body}\n")).expect("script");
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755))
                .expect("mode");
            let mut child = std::process::Command::new("/bin/sh")
                .args(["-c", &hook_command(&program, "claude", event)])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .expect("sh runs");
            let written = child
                .stdin
                .take()
                .expect("stdin")
                .write_all(b"{\"tool\":1}");
            // A program that ends without reading its input can close the pipe before the write.
            assert!(
                written.as_ref().map_or_else(
                    |error| error.kind() == std::io::ErrorKind::BrokenPipe,
                    |()| true
                ),
                "input: {written:?}"
            );
            let output = child.wait_with_output().expect("output");
            (
                output.status.code(),
                String::from_utf8_lossy(&output.stdout).into_owned(),
                String::from_utf8_lossy(&output.stderr).into_owned(),
            )
        };
        for body in ["kill -9 $$", "exit 1", "exit 134"] {
            let (code, _, reason) = run(body, "PreToolUse");
            assert_eq!(code, Some(2), "`{body}` blocks the call");
            let lines: Vec<&str> = reason.trim_end().lines().collect();
            let last = lines.last().copied().unwrap_or("");
            assert!(
                last.starts_with(
                    "Ceiba could not check this call: the hook program ended with code "
                ) && last.ends_with("Fix the rules or restart the pane."),
                "{body}: {reason}"
            );
            let notice = usize::from(body.starts_with("kill"));
            assert!(
                lines.len() <= 1 + notice,
                "only the notice of dash about a killed program may come first: {body}: {reason}"
            );
        }
        assert_eq!(
            run("cat; exit 0", "PreToolUse"),
            (Some(0), "{\"tool\":1}".to_string(), String::new()),
            "the input reaches the program and its answer comes back"
        );
        assert_eq!(
            run("echo 'Guard says no.' >&2; exit 2", "PreToolUse"),
            (Some(2), String::new(), "Guard says no.\n".to_string())
        );
        assert_eq!(
            run("exit 1", "Stop").0,
            Some(1),
            "other events keep the exit"
        );
    }

    #[test]
    fn every_attached_event_is_one_that_ceiba_handles() {
        for event in EVENTS.iter().chain(&crate::claude::attach::EXTRA_EVENTS) {
            assert!(
                crate::hook::handles(event),
                "{event} is attached but not handled"
            );
        }
        let target = Target {
            home: PathBuf::from("/h/.ceiba"),
            pane: "run-1".to_string(),
            snapshot: PathBuf::from("/h/.ceiba/cache/rules/ab12"),
            resume_of: None,
        };
        let codex = crate::codex::attach::attach_with(&target, false);
        for arg in codex.args.iter().filter(|arg| arg.starts_with("hooks.")) {
            let event = arg["hooks.".len()..].split('=').next().unwrap_or("");
            assert!(crate::hook::handles(event), "{event}");
        }
    }

    #[test]
    fn the_session_environment_names_the_home_the_pane_and_the_rules() {
        let mut target = Target {
            home: PathBuf::from("/home/jane/.ceiba"),
            pane: "run-1".to_string(),
            snapshot: PathBuf::from("/home/jane/.ceiba/cache/rules/ab12"),
            resume_of: None,
        };
        let names: Vec<String> = target.env().into_iter().map(|(name, _)| name).collect();
        assert_eq!(names, ["CEIBA_HOME", "CEIBA_PANE", "CEIBA_RULES"]);
        target.resume_of = Some("old-session".to_string());
        assert_eq!(
            target.env().last(),
            Some(&("CEIBA_RESUME_OF".to_string(), "old-session".to_string()))
        );
        assert_eq!(
            target.hook_program(),
            PathBuf::from("/home/jane/.ceiba/bin/ceiba-hook")
        );
    }
}
