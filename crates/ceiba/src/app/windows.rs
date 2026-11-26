//! What each Ceiba window holds open. A window writes one file of its own under `windows/`, so a second window can tell before it opens the same session.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// How often a window writes its file again when nothing changed. A file that stops changing then reads as a window that is gone.
pub const BEAT: Duration = Duration::from_secs(5);

/// How old the file of a running process may get before its window counts as gone. A process that took the number of a dead window never writes the file.
const GONE_AFTER: Duration = Duration::from_secs(30);

/// The sessions one window holds.
#[derive(Debug, Serialize, Deserialize)]
struct Held {
    pid: u32,
    sessions: Vec<String>,
}

fn folder(home: &Path) -> PathBuf {
    home.join("windows")
}

fn file(home: &Path, pid: u32) -> PathBuf {
    folder(home).join(format!("{pid}.json"))
}

/// Says that this window holds `sessions` now.
pub fn publish(home: &Path, sessions: &[String]) -> io::Result<()> {
    let pid = std::process::id();
    ceiba_core::private::create_dir_private(&folder(home))?;
    let path = file(home, pid);
    let staged = path.with_extension("json.tmp");
    let held = Held {
        pid,
        sessions: sessions.to_vec(),
    };
    std::fs::write(&staged, serde_json::to_vec(&held)?)?;
    std::fs::rename(&staged, &path)
}

/// Takes back what this window said. A window calls it when it ends.
pub fn retire(home: &Path) -> io::Result<()> {
    match std::fs::remove_file(file(home, std::process::id())) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// The sessions that other windows hold, each with the process of its window. The file of a process that is gone is removed.
pub fn elsewhere(home: &Path) -> HashMap<String, u32> {
    let own = std::process::id();
    let mut held = HashMap::new();
    let Ok(entries) = std::fs::read_dir(folder(home)) else {
        return held;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|kind| kind != "json") {
            continue;
        }
        let Some(window) = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Held>(&bytes).ok())
        else {
            continue;
        };
        if window.pid == own {
            continue;
        }
        if !crate::cli::run::alive(window.pid) {
            let _ = std::fs::remove_file(&path);
            continue;
        }
        let fresh = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|at| at.elapsed().ok())
            .is_some_and(|age| age < GONE_AFTER);
        if fresh {
            for session in window.sessions {
                held.insert(session, window.pid);
            }
        }
    }
    held
}

#[cfg(test)]
mod tests {
    use super::*;

    fn other(home: &Path, pid: u32, sessions: &[&str]) -> PathBuf {
        std::fs::create_dir_all(folder(home)).expect("folder");
        let path = file(home, pid);
        let held = Held {
            pid,
            sessions: sessions.iter().map(|id| id.to_string()).collect(),
        };
        std::fs::write(&path, serde_json::to_vec(&held).expect("json")).expect("file");
        path
    }

    #[test]
    fn only_a_running_window_with_a_fresh_file_holds_its_sessions() {
        let dir = tempfile::tempdir().expect("temp dir");
        let home = dir.path();
        assert!(elsewhere(home).is_empty(), "no folder, nothing held");
        publish(home, &["mine".to_string()]).expect("own file");
        // Process 1 always runs and is never this test.
        other(home, 1, &["a", "b"]);
        let dead = other(home, 999_999_999, &["c"]);
        let held = elsewhere(home);
        assert_eq!(
            (
                held.get("a"),
                held.get("b"),
                held.get("c"),
                held.get("mine")
            ),
            (Some(&1), Some(&1), None, None)
        );
        assert!(!dead.exists(), "the file of a dead window is removed");
        let old = std::time::SystemTime::now() - GONE_AFTER - Duration::from_secs(1);
        std::fs::File::options()
            .write(true)
            .open(file(home, 1))
            .and_then(|file| file.set_modified(old))
            .expect("an old file time");
        assert!(
            elsewhere(home).is_empty(),
            "a file that stopped changing holds nothing"
        );
        assert!(
            file(home, 1).exists(),
            "the file of a running process stays"
        );
    }

    #[test]
    fn a_window_takes_back_what_it_said_when_it_ends() {
        let dir = tempfile::tempdir().expect("temp dir");
        let home = dir.path();
        publish(home, &["a".to_string()]).expect("own file");
        assert!(file(home, std::process::id()).exists());
        retire(home).expect("removed");
        assert!(!file(home, std::process::id()).exists());
        retire(home).expect("a second time is not an error");
    }
}
