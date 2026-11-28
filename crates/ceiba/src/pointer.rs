//! The rules of one pane: the snapshot it was started on, the snapshot its hooks read now, and the link that leads to it.

use std::fmt::Write as _;
use std::io;
use std::path::{Path, PathBuf};

use ceiba_core::private::{create_dir_private, write_atomic};
use ceiba_core::Agent;
use ceiba_rules::check::{check, has_errors};
use ceiba_rules::layers::pack_dirs;
use ceiba_rules::snapshot;
use serde::{Deserialize, Serialize};

use crate::builtin;
use crate::cli::rules::rules_for;
use crate::hook::status_path;

const STAMP_DEPTH: usize = 8;

/// The file `run/<pane>/rules.json`: who holds the pane and which rules it reads.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pointer {
    /// The process that holds the pane.
    pub pid: u32,
    /// The snapshot of the launch; the plugin folder of Claude Code is inside it.
    pub rules: PathBuf,
    /// The snapshot the hooks read now. A file of an older Ceiba has none, and that pane keeps the snapshot of its launch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub now: Option<PathBuf>,
    /// The stamp of the packs when `now` was built.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stamp: Option<String>,
    /// The `--pack` folders of the launch; none means the installed packs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub packs: Vec<PathBuf>,
    /// True when the rules of now have an agent that the launch did not load; only a new launch loads it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reopen: bool,
}

/// What a pane got when its rules were renewed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Renewed {
    pub dir: PathBuf,
    /// What the session is told: the names of the changed rules, and the session text when it changed.
    pub note: String,
    pub reopen: bool,
}

/// Where the pointer of `pane` is.
pub fn file(home: &Path, pane: &str) -> PathBuf {
    status_path(home, pane).with_file_name("rules.json")
}

/// The link that leads to the rules `pane` reads now; the session text names rule files through it, so their paths stay the same.
pub fn link(home: &Path, pane: &str) -> PathBuf {
    status_path(home, pane).with_file_name("rules")
}

/// The pointer of `pane`, when its file is there and reads.
pub fn read(home: &Path, pane: &str) -> Option<Pointer> {
    serde_json::from_slice(&std::fs::read(file(home, pane)).ok()?).ok()
}

/// Writes the pointer of `pane` in one step.
pub fn write(home: &Path, pane: &str, pointer: &Pointer) -> io::Result<()> {
    let path = file(home, pane);
    if let Some(folder) = path.parent() {
        create_dir_private(&home.join("run"))?;
        create_dir_private(folder)?;
    }
    write_atomic(
        &path,
        &serde_json::to_vec(pointer).map_err(io::Error::other)?,
    )
}

/// Turns the link of `pane` to `dir` in one step.
pub fn point(home: &Path, pane: &str, dir: &Path) -> io::Result<()> {
    let link = link(home, pane);
    let fresh = link.with_file_name(format!("rules.new-{}", std::process::id()));
    if fresh.symlink_metadata().is_ok() {
        std::fs::remove_file(&fresh)?;
    }
    std::os::unix::fs::symlink(dir, &fresh)?;
    std::fs::rename(&fresh, &link)
}

/// The folder the hooks of a pane read: the one its pointer names when that folder is there, else the folder of the launch. A pointer counts only when it is of this launch, so a session with a wrong `CEIBA_RULES` still fails on it.
pub fn current(home: &Path, pane: Option<&str>, launch: PathBuf) -> PathBuf {
    pane.and_then(|pane| read(home, pane))
        .filter(|pointer| pointer.rules == launch)
        .and_then(|pointer| pointer.now)
        .filter(|dir| dir.is_absolute() && dir.is_dir())
        .unwrap_or(launch)
}

/// `text` with the files of the snapshot `dir` named through `link`.
pub fn through_link(text: &str, dir: &Path, link: &Path) -> String {
    text.replace(
        &format!("{}/", dir.display()),
        &format!("{}/", link.display()),
    )
}

fn stamp_files(dir: &Path, depth: usize, out: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        out.push(format!("{} cannot be read", dir.display()));
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        match std::fs::metadata(&path) {
            Ok(meta) if meta.is_dir() && depth < STAMP_DEPTH => stamp_files(&path, depth + 1, out),
            Ok(meta) if meta.is_file() => out.push(format!(
                "{} {} {:?}",
                path.display(),
                meta.len(),
                meta.modified().ok()
            )),
            _ => {}
        }
    }
}

/// A short text that changes when a pack file changes: the path, size and change time of every file of `packs`, or of the installed packs when there is none. The built-in pack counts by the binary that asks.
pub fn stamp(home: &Path, packs: &[PathBuf]) -> String {
    let dirs = if packs.is_empty() {
        pack_dirs(
            &home.join("pack").join(builtin::folder_name()),
            &home.join("packs"),
        )
    } else {
        packs.to_vec()
    };
    let mut lines = Vec::new();
    for dir in &dirs {
        stamp_files(dir, 0, &mut lines);
    }
    lines.sort();
    snapshot::digest([("packs", lines.join("\n").as_bytes())])
}

fn note(changed: &[String], agents: bool, link: &Path, router: Option<&str>) -> String {
    let mut out = String::from(
        "Ceiba: the rules of this session changed while it ran. From this prompt on, its guards, flows, playbooks and skills are the new ones.\n",
    );
    let _ = writeln!(out, "Changed: {}.", changed.join(", "));
    let _ = writeln!(out,
        "Read a changed playbook or skill again before you follow it. Its file is under `{}`, at the same path as before.",
        link.display()
    );
    if agents {
        out.push_str("An agent changed too. This session keeps the agents it started with until the user opens it again.\n");
    }
    if let Some(router) = router {
        out.push_str("\nThe session text is now:\n\n");
        out.push_str(router);
    }
    out
}

/// Builds the rules of now for `pane` when its packs changed since its rules were built, and turns its pointer and its link to them. `old` is the folder its hooks read until now.
///
/// Returns `None` when nothing changed, when the pane was started by a Ceiba that wrote no `now`, or when the changed packs have an error.
pub fn renew(home: &Path, pane: &str, agent: Agent, old: &Path) -> io::Result<Option<Renewed>> {
    let Some(mut pointer) = read(home, pane) else {
        return Ok(None);
    };
    let Some(now) = pointer.now.clone() else {
        return Ok(None);
    };
    if now.is_dir() && pointer.stamp.as_deref() == Some(stamp(home, &pointer.packs).as_str()) {
        return Ok(None);
    }
    let rules = rules_for(&pointer.packs)?;
    if has_errors(&check(&rules)) {
        return Ok(None);
    }
    let built = snapshot::build(&rules, &home.join("cache").join("rules"))?;
    pointer.stamp = Some(stamp(home, &pointer.packs));
    if built.dir == now {
        write(home, pane, &pointer)?;
        return Ok(None);
    }
    let changed = snapshot::changed(old, &built.dir)?;
    let agents = agent == Agent::Claude
        && snapshot::changed(&pointer.rules, &built.dir)?
            .iter()
            .any(|name| name.starts_with("agent "));
    pointer.now = Some(built.dir.clone());
    pointer.reopen = agents;
    point(home, pane, &built.dir)?;
    write(home, pane, &pointer)?;
    let link = link(home, pane);
    let router = if changed.iter().any(|name| name == "session text") {
        Some(through_link(
            &snapshot::read_router(&built.dir)?,
            &built.dir,
            &link,
        ))
    } else {
        None
    };
    Ok(Some(Renewed {
        note: note(&changed, agents, &link, router.as_deref()),
        dir: built.dir,
        reopen: agents,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ceiba_rules::layers::load;

    struct World {
        _dir: tempfile::TempDir,
        home: PathBuf,
        pack: PathBuf,
        launch: PathBuf,
    }

    fn put(root: &Path, file: &str, text: &str) {
        let path = root.join(file);
        std::fs::create_dir_all(path.parent().expect("the file has a folder")).expect("folder");
        std::fs::write(path, text).expect("file");
    }

    fn world() -> World {
        let dir = tempfile::tempdir().expect("temp dir");
        let pack = dir.path().join("pack");
        put(&pack, "pack.toml", "name = \"test\"\n");
        put(&pack, "router.md", "ROUTER-ONE\n");
        put(
            &pack,
            "playbooks/bug-fix.md",
            "---\nwhen: A bug.\n---\n# Fix\n",
        );
        put(&pack, "agents/reviewer.md", "Review.\n");
        let home = dir.path().join("home");
        let launch = snapshot::build(
            &load(std::slice::from_ref(&pack)),
            &home.join("cache/rules"),
        )
        .expect("snapshot")
        .dir;
        let kept = Pointer {
            pid: std::process::id(),
            rules: launch.clone(),
            now: Some(launch.clone()),
            stamp: Some(stamp(&home, std::slice::from_ref(&pack))),
            packs: vec![pack.clone()],
            reopen: false,
        };
        write(&home, "run-1", &kept).expect("pointer");
        point(&home, "run-1", &launch).expect("link");
        World {
            _dir: dir,
            home,
            pack,
            launch,
        }
    }

    #[test]
    fn a_pane_takes_the_rules_of_now_when_a_pack_changed_and_says_what_changed() {
        let w = world();
        assert_eq!(
            renew(&w.home, "run-1", Agent::Codex, &w.launch).expect("checked"),
            None
        );
        put(
            &w.pack,
            "playbooks/bug-fix.md",
            "---\nwhen: A bug.\n---\n# Fix it well\n",
        );
        put(
            &w.pack,
            "skills/verify/SKILL.md",
            "---\ndescription: Prove it.\n---\n",
        );
        let renewed = renew(&w.home, "run-1", Agent::Codex, &w.launch)
            .expect("renewed")
            .expect("the pack changed");
        assert_ne!(renewed.dir, w.launch);
        let link = link(&w.home, "run-1");
        assert_eq!(std::fs::read_link(&link).expect("link"), renewed.dir);
        assert_eq!(
            current(&w.home, Some("run-1"), w.launch.clone()),
            renewed.dir
        );
        for part in [
            "playbook bug-fix",
            "skill verify",
            "session text",
            "ROUTER-ONE",
        ] {
            assert!(renewed.note.contains(part), "{part}: {}", renewed.note);
        }
        assert!(
            renewed
                .note
                .contains(&format!("{}/playbooks/bug-fix.md", link.display())),
            "{}",
            renewed.note
        );
        assert!(
            !renewed
                .note
                .contains(&renewed.dir.to_string_lossy().into_owned()),
            "{}",
            renewed.note
        );
        assert!(!renewed.reopen);
        assert_eq!(
            renew(&w.home, "run-1", Agent::Codex, &renewed.dir).expect("checked"),
            None
        );
    }

    #[test]
    fn a_pack_with_an_error_or_a_pane_of_an_older_ceiba_keeps_its_rules() {
        let w = world();
        put(&w.pack, "guards/bad.toml", "[[guard]]\nname = 3\n");
        assert_eq!(
            renew(&w.home, "run-1", Agent::Claude, &w.launch).expect("checked"),
            None
        );
        assert_eq!(current(&w.home, Some("run-1"), w.launch.clone()), w.launch);
        std::fs::remove_file(w.pack.join("guards/bad.toml")).expect("removed");
        put(&w.pack, "router.md", "ROUTER-TWO\n");
        let mut older = read(&w.home, "run-1").expect("pointer");
        older.now = None;
        write(&w.home, "run-1", &older).expect("pointer");
        assert_eq!(
            renew(&w.home, "run-1", Agent::Claude, &w.launch).expect("checked"),
            None
        );
    }

    #[test]
    fn a_changed_agent_asks_a_claude_pane_to_be_opened_again() {
        let w = world();
        put(&w.pack, "agents/reviewer.md", "Review twice.\n");
        let codex = renew(&w.home, "run-1", Agent::Codex, &w.launch)
            .expect("renewed")
            .expect("the pack changed");
        assert!(!codex.reopen);
        let mut back = read(&w.home, "run-1").expect("pointer");
        back.now = Some(w.launch.clone());
        back.stamp = None;
        write(&w.home, "run-1", &back).expect("pointer");
        let claude = renew(&w.home, "run-1", Agent::Claude, &w.launch)
            .expect("renewed")
            .expect("the pack changed");
        assert!(claude.reopen);
        assert!(
            claude.note.contains("An agent changed too"),
            "{}",
            claude.note
        );
        assert!(read(&w.home, "run-1").expect("pointer").reopen);
    }
}
