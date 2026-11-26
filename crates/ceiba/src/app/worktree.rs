//! A git worktree for one session: its own folder and branch inside the repository.

use std::path::{Path, PathBuf};
use std::process::Command;

/// The folder under the repository root that holds the worktrees.
const FOLDER: &str = ".worktree";

fn git(folder: &Path, args: &[&str]) -> Result<String, String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(folder)
        .args(args)
        .output()
        .map_err(|error| format!("cannot run git: {error}"))?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).trim().to_string());
    }
    let said = String::from_utf8_lossy(&output.stderr);
    Err(said
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("git failed")
        .trim()
        .to_string())
}

/// Makes git leave the worktree folder out of the status of the repository at `root`.
fn keep_out(root: &Path) -> Result<(), String> {
    let common = PathBuf::from(git(root, &["rev-parse", "--git-common-dir"])?);
    let common = if common.is_absolute() {
        common
    } else {
        root.join(common)
    };
    let file = common.join("info").join("exclude");
    let text = std::fs::read_to_string(&file).unwrap_or_default();
    let line = format!("{FOLDER}/");
    if text.lines().any(|known| known.trim() == line) {
        return Ok(());
    }
    let gap = if text.is_empty() || text.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    std::fs::create_dir_all(common.join("info"))
        .and_then(|()| std::fs::write(&file, format!("{text}{gap}{line}\n")))
        .map_err(|error| format!("cannot write {}: {error}", file.display()))
}

/// Makes the worktree of `branch` under `.worktree/` of the repository that holds `folder`. Returns the folder a session starts in: the place inside the worktree that `folder` has inside the repository.
///
/// A branch that is there is checked out; another name becomes a new branch. A worktree folder that is there is an error, so nothing is written over.
pub fn add(folder: &Path, branch: &str) -> Result<PathBuf, String> {
    let root = git(folder, &["rev-parse", "--show-toplevel"])
        .map(PathBuf::from)
        .map_err(|_| format!("{} is not in a git repository", folder.display()))?;
    if branch.starts_with('-') || git(&root, &["check-ref-format", "--branch", branch]).is_err() {
        return Err(format!("`{branch}` is not a branch name"));
    }
    let tree = root.join(FOLDER).join(branch.replace('/', "-"));
    if tree.exists() {
        return Err(format!(
            "the worktree {} is already there; put that folder in Folder to start in it",
            tree.display()
        ));
    }
    keep_out(&root)?;
    let target = tree.to_string_lossy().into_owned();
    let head = format!("refs/heads/{branch}");
    if git(&root, &["rev-parse", "--verify", "--quiet", &head]).is_ok() {
        git(&root, &["worktree", "add", &target, branch])?;
    } else {
        git(&root, &["worktree", "add", "-b", branch, &target])?;
    }
    let inside = folder
        .canonicalize()
        .ok()
        .and_then(|folder| folder.strip_prefix(&root).ok().map(Path::to_path_buf))
        .unwrap_or_default();
    let start = tree.join(inside);
    Ok(if start.is_dir() { start } else { tree })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(folder: &Path, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(folder)
            .args(["-c", "user.name=test", "-c", "user.email=test@example.com"])
            .args(args)
            .output()
            .expect("git runs");
        assert!(status.status.success(), "{args:?}: {status:?}");
    }

    fn repo() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path().canonicalize().expect("a real path");
        run(&root, &["init", "-q", "-b", "main"]);
        std::fs::create_dir_all(root.join("web")).expect("folder");
        std::fs::write(root.join("web/app.js"), "let a = 1;\n").expect("file");
        run(&root, &["add", "."]);
        run(&root, &["commit", "-q", "-m", "first"]);
        (dir, root)
    }

    #[test]
    fn a_new_branch_gets_its_own_folder_and_git_leaves_the_folder_out() {
        let (_dir, root) = repo();
        let start = add(&root.join("web"), "feat/login").expect("a worktree");
        assert_eq!(start, root.join(".worktree/feat-login/web"));
        assert!(start.join("app.js").is_file());
        assert_eq!(
            git(&start, &["rev-parse", "--abbrev-ref", "HEAD"]).as_deref(),
            Ok("feat/login")
        );
        assert_eq!(git(&root, &["status", "--porcelain"]).as_deref(), Ok(""));
        let again = add(&root, "feat/login").expect_err("the folder is there");
        assert!(again.contains("already there"), "{again}");
    }

    #[test]
    fn a_branch_that_is_there_is_checked_out_and_a_bad_request_says_why() {
        let (_dir, root) = repo();
        run(&root, &["branch", "fix-a"]);
        let start = add(&root, "fix-a").expect("a worktree");
        assert_eq!(start, root.join(".worktree/fix-a"));
        let bad = add(&root, "-x").expect_err("not a branch name");
        assert!(bad.contains("not a branch name"), "{bad}");
        let outside = tempfile::tempdir().expect("temp dir");
        let lost = add(outside.path(), "feat-b").expect_err("no repository");
        assert!(lost.contains("not in a git repository"), "{lost}");
    }
}
