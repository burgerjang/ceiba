//! Attaches rules to Claude Code: a plugin folder with hooks and agents, passed with `--plugin-dir`, and a permission to read the rules folder.

use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use ceiba_rules::snapshot::{digest, install, Entry};
use serde_json::json;

use crate::attach::{hook_command, Target, EVENTS, HOOK_TIMEOUT_SECONDS};
use crate::Attach;

/// The events that only Claude Code sends, attached beside the shared ones.
pub(crate) const EXTRA_EVENTS: [&str; 3] = ["PostToolUseFailure", "StopFailure", "Notification"];

fn files_under(dir: &Path, prefix: &str, out: &mut Vec<Entry>) -> io::Result<()> {
    let Ok(read) = fs::read_dir(dir) else {
        return Ok(());
    };
    let mut paths: Vec<PathBuf> = read.flatten().map(|entry| entry.path()).collect();
    paths.sort();
    for path in paths {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let inside = format!("{prefix}/{name}");
        if path.is_dir() {
            files_under(&path, &inside, out)?;
        } else if path.is_file() {
            out.push(Entry {
                path: inside,
                mode: fs::metadata(&path)?.permissions().mode() & 0o777,
                bytes: fs::read(&path)?,
            });
        }
    }
    Ok(())
}

fn plugin_files(target: &Target) -> io::Result<Vec<Entry>> {
    let program = target.hook_program();
    let mut hooks = serde_json::Map::new();
    for event in EVENTS.iter().chain(&EXTRA_EVENTS) {
        let command = hook_command(&program, "claude", event);
        let entry = json!([{ "hooks": [{ "type": "command", "command": command, "timeout": HOOK_TIMEOUT_SECONDS }] }]);
        hooks.insert(event.to_string(), entry);
    }
    let manifest = json!({
        "name": "ceiba",
        "version": env!("CARGO_PKG_VERSION"),
        "description": "The rules that Ceiba attaches to this session",
    });
    let hook_file = json!({
        "description": "Every event calls `ceiba hook`: instructions, guards and flows",
        "hooks": hooks,
    });
    let mut out = vec![
        Entry::private(
            ".claude-plugin/plugin.json",
            serde_json::to_vec_pretty(&manifest)?,
        ),
        Entry::private("hooks/hooks.json", serde_json::to_vec_pretty(&hook_file)?),
    ];
    files_under(&target.snapshot.join("agents"), "agents", &mut out)?;
    Ok(out)
}

/// Writes the plugin folder inside the snapshot when it is not there, and returns the launch additions.
pub fn attach(target: &Target) -> io::Result<Attach> {
    let files = plugin_files(target)?;
    let name = digest(
        files
            .iter()
            .map(|file| (file.path.as_str(), file.bytes.as_slice())),
    );
    let dir = target.snapshot.join(format!("claude-plugin-{name}"));
    install(&dir, &files)?;
    Ok(target.attach(vec![
        "--plugin-dir".to_string(),
        dir.to_string_lossy().into_owned(),
        format!(
            "--settings={}",
            serde_json::json!({
                "permissions": {"allow": target.rule_folders().iter().map(|folder| format!("Read(/{}/**)", folder.to_string_lossy())).collect::<Vec<_>>()},
                "statusLine": {"type": "command", "command": hook_command(&target.hook_program(), "claude", "statusline"), "padding": 0},
            })
        ),
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn target(root: &Path) -> Target {
        let snapshot = root.join("cache/rules/ab12");
        fs::create_dir_all(snapshot.join("skills/verify/tools")).expect("skills");
        fs::write(snapshot.join("skills/verify/SKILL.md"), "# Verify\n").expect("skill");
        fs::write(snapshot.join("skills/verify/tools/run.sh"), "#!/bin/sh\n").expect("tool");
        fs::set_permissions(
            snapshot.join("skills/verify/tools/run.sh"),
            fs::Permissions::from_mode(0o700),
        )
        .expect("mode");
        fs::create_dir_all(snapshot.join("agents")).expect("agents");
        fs::write(snapshot.join("agents/reviewer.md"), "Review.\n").expect("agent");
        Target {
            home: root.to_path_buf(),
            pane: "run-1".to_string(),
            snapshot,
            resume_of: None,
        }
    }

    #[test]
    fn the_plugin_folder_holds_hooks_and_agents_and_the_session_may_read_its_rules() {
        let root = tempfile::tempdir().expect("temp dir");
        let target = target(root.path());
        let attach = attach(&target).expect("the plugin is written");
        assert_eq!(attach.args[0], "--plugin-dir");
        let dir = PathBuf::from(&attach.args[1]);
        assert!(dir.starts_with(&target.snapshot));
        let settings: Value = serde_json::from_str(
            attach.args[2]
                .strip_prefix("--settings=")
                .expect("settings"),
        )
        .expect("JSON");
        assert_eq!(
            settings["permissions"]["allow"],
            serde_json::json!([
                format!(
                    "Read(/{}/**)",
                    root.path().join("run/run-1/rules").display()
                ),
                format!("Read(/{}/**)", root.path().join("cache/rules").display()),
            ])
        );
        let status = settings["statusLine"]["command"]
            .as_str()
            .expect("a status line");
        assert!(
            status.ends_with("ceiba-hook' claude statusline; fi"),
            "{status}"
        );
        assert_eq!(attach.env, target.env());
        let manifest: Value = serde_json::from_slice(
            &fs::read(dir.join(".claude-plugin/plugin.json")).expect("manifest"),
        )
        .expect("JSON");
        assert_eq!(manifest["name"], "ceiba");
        let hooks: Value =
            serde_json::from_slice(&fs::read(dir.join("hooks/hooks.json")).expect("hooks"))
                .expect("JSON");
        let events: Vec<&String> = hooks["hooks"]
            .as_object()
            .expect("an object")
            .keys()
            .collect();
        assert_eq!(events.len(), 10);
        let stop = hooks["hooks"]["Stop"][0]["hooks"][0]["command"]
            .as_str()
            .expect("a command");
        assert_eq!(stop, hook_command(&target.hook_program(), "claude", "Stop"));
        for extra in ["PostToolUseFailure", "StopFailure", "Notification"] {
            assert!(hooks["hooks"][extra].is_array(), "{extra}");
        }
        assert!(
            !dir.join("skills").exists(),
            "a session reads its skills from its rules folder"
        );
        assert!(dir.join("agents/reviewer.md").is_file());
    }

    #[test]
    fn the_same_rules_use_the_same_plugin_folder_and_changed_rules_get_a_new_one() {
        let root = tempfile::tempdir().expect("temp dir");
        let target = target(root.path());
        let first = attach(&target).expect("first");
        let again = attach(&target).expect("again");
        assert_eq!(first, again);
        fs::write(
            target.snapshot.join("agents/reviewer.md"),
            "Review twice.\n",
        )
        .expect("skill");
        let changed = attach(&target).expect("changed");
        assert_ne!(changed.args[1], first.args[1]);
    }

    #[test]
    fn a_snapshot_without_skills_still_gets_hooks() {
        let root = tempfile::tempdir().expect("temp dir");
        let target = Target {
            home: root.path().to_path_buf(),
            pane: "run-1".to_string(),
            snapshot: root.path().join("cache/rules/empty"),
            resume_of: None,
        };
        let attach = attach(&target).expect("the plugin is written");
        assert!(Path::new(&attach.args[1])
            .join("hooks/hooks.json")
            .is_file());
    }
}
