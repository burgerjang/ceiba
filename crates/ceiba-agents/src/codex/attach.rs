//! Attaches rules to Codex: one `-c hooks.<Event>=…` argument for each event.

use std::fmt::Write as _;

use crate::attach::{hook_command, Target, EVENTS, HOOK_TIMEOUT_SECONDS};
use crate::Attach;

/// A TOML basic string that holds `text`.
fn toml_string(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            other if other.is_control() => {
                let _ = write!(out, "\\u{:04X}", u32::from(other));
            }
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

/// The variable that, set to `bypass`, runs the hooks without Codex's hook review.
pub const HOOK_TRUST: &str = "CEIBA_CODEX_HOOK_TRUST";

/// The launch additions that make Codex call `ceiba hook` on every event.
pub fn attach(target: &Target) -> Attach {
    let bypass = std::env::var(HOOK_TRUST).is_ok_and(|value| value == "bypass");
    attach_with(target, bypass)
}

/// Like `attach`; `bypass` adds `--dangerously-bypass-hook-trust`, which also runs other hooks that are not reviewed.
pub fn attach_with(target: &Target, bypass: bool) -> Attach {
    let program = target.hook_program();
    let mut args = Vec::new();
    if bypass {
        args.push("--dangerously-bypass-hook-trust".to_string());
    }
    for event in EVENTS {
        let command = toml_string(&hook_command(&program, "codex", event));
        args.push("-c".to_string());
        args.push(format!(
            "hooks.{event}=[{{hooks=[{{type=\"command\",command={command},timeout={HOOK_TIMEOUT_SECONDS}}}]}}]"
        ));
    }
    target.attach(args)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn every_event_gets_one_config_argument() {
        let target = Target {
            home: PathBuf::from("/home/jane/.ceiba"),
            pane: "run-1".to_string(),
            snapshot: PathBuf::from("/home/jane/.ceiba/cache/rules/ab12"),
            resume_of: None,
        };
        let attach = attach(&target);
        assert_eq!(attach.args.len(), 14);
        assert!(attach.args.iter().step_by(2).all(|arg| arg == "-c"));
        assert_eq!(
            attach.args[13],
            "hooks.SessionEnd=[{hooks=[{type=\"command\",command=\"if [ -x '/home/jane/.ceiba/bin/ceiba-hook' ]; then exec '/home/jane/.ceiba/bin/ceiba-hook' codex SessionEnd; fi\",timeout=30}]}]"
        );
        let pre = attach
            .args
            .iter()
            .find(|arg| arg.starts_with("hooks.PreToolUse="))
            .expect("PreToolUse");
        assert!(pre.ends_with(",timeout=30}]}]"), "{pre}");
        assert!(
            pre.contains("exit 2"),
            "a missing hook program blocks the call: {pre}"
        );
        assert_eq!(attach.env, target.env());
    }

    #[test]
    fn bypass_adds_the_trust_flag_before_the_hooks() {
        let target = Target {
            home: PathBuf::from("/home/jane/.ceiba"),
            pane: "run-1".to_string(),
            snapshot: PathBuf::from("/home/jane/.ceiba/cache/rules/ab12"),
            resume_of: None,
        };
        let plain = attach_with(&target, false);
        let bypass = attach_with(&target, true);
        assert_eq!(bypass.args[0], "--dangerously-bypass-hook-trust");
        assert_eq!(&bypass.args[1..], plain.args.as_slice());
        assert!(!plain.args.iter().any(|arg| arg.contains("bypass")));
    }

    #[test]
    fn a_path_with_a_quote_or_a_backslash_stays_valid_toml() {
        assert_eq!(toml_string("a\"b\\c"), "\"a\\\"b\\\\c\"");
        assert_eq!(toml_string("two\nlines"), "\"two\\nlines\"");
        assert_eq!(
            toml_string("a\tb\rc\u{1}d\u{7f}e\u{8}"),
            "\"a\\tb\\rc\\u0001d\\u007Fe\\b\""
        );
        assert!(!toml_string("\u{0}\u{1f}").chars().any(char::is_control));
    }
}
