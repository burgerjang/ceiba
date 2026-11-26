//! How Codex is started on one account: its environment, its arguments, its permission choices and its shared config.

use std::io;
use std::path::{Path, PathBuf};

use ceiba_core::accounts::{Account, Slot};
use ceiba_core::launch::LaunchEnv;
use ceiba_core::Agent;

use crate::launch::{Permission, CLI_DEFAULT};

/// The site whose browser session decides which account a sign-in lands on.
pub(crate) const SITE: &str = "chatgpt.com";

/// The words that sign Codex out.
pub(crate) const LOGOUT: &[&str] = &["logout"];

const fn choice(name: &'static str, args: &'static [&'static str]) -> Permission {
    Permission {
        agent: Agent::Codex,
        name,
        args,
    }
}

/// The sandbox and approval pairs a session can start with, after the choice that adds nothing.
pub const PERMISSIONS: [Permission; 4] = [
    choice(CLI_DEFAULT, &[]),
    choice(
        "read-only",
        &["--sandbox", "read-only", "--ask-for-approval", "on-request"],
    ),
    choice(
        "workspace-write",
        &[
            "--sandbox",
            "workspace-write",
            "--ask-for-approval",
            "on-request",
        ],
    ),
    choice(
        "full access",
        &[
            "--sandbox",
            "danger-full-access",
            "--ask-for-approval",
            "never",
        ],
    ),
];

/// The environment that makes Codex read this account: `CODEX_HOME`, and no ambient key.
pub fn launch_env(account: &Account) -> LaunchEnv {
    let path = match &account.slot {
        Slot::Inherited => std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".codex")),
        Slot::Isolated { path } => Some(path.clone()),
    };
    let Some(path) = path else {
        return LaunchEnv::default();
    };
    LaunchEnv {
        set: vec![("CODEX_HOME".into(), path.to_string_lossy().into_owned())],
        unset: vec![
            "CODEX_ACCESS_TOKEN".into(),
            "CODEX_API_KEY".into(),
            "OPENAI_API_KEY".into(),
        ],
    }
}

/// Where this account's rollouts are: `<CODEX_HOME>/sessions`.
pub fn session_root(account: &Account, home: &Path) -> PathBuf {
    match &account.slot {
        Slot::Inherited => home.join(".codex").join("sessions"),
        Slot::Isolated { path } => path.join("sessions"),
    }
}

/// The arguments of a new session before the permission choice.
pub(crate) fn new_args() -> Vec<String> {
    Vec::new()
}

/// The arguments that resume `id` before the permission choice.
pub(crate) fn resume_args(id: &str) -> Vec<String> {
    vec!["resume".to_string(), id.to_string()]
}

/// `codex login`.
pub(crate) fn login_args() -> Vec<String> {
    vec!["login".to_string()]
}

/// Link `config.toml` of an account home to `~/.codex/config.toml`; credentials and history are never shared.
pub fn prepare_config(codex_home: &Path, home: &Path) -> io::Result<()> {
    let source = home.join(".codex/config.toml");
    let target = codex_home.join("config.toml");
    if source == target {
        return Ok(());
    }
    let canonical_source = match source.canonicalize() {
        Ok(path) => path,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if !canonical_source.is_file() {
        return Err(io::Error::other("shared Codex config is not a file"));
    }
    if target.canonicalize().ok().as_ref() == Some(&canonical_source) {
        return Ok(());
    }
    #[cfg(unix)]
    {
        link_with_backup(&source, &target)
    }
    #[cfg(not(unix))]
    {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "sharing Codex config requires symlink support",
        ))
    }
}

/// Replace `target` with a link to `source`, and keep a private copy of any config that was there.
#[cfg(unix)]
fn link_with_backup(source: &Path, target: &Path) -> io::Result<()> {
    use std::fs;
    use std::os::unix::fs::{symlink, DirBuilderExt, OpenOptionsExt};
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_BACKUP: AtomicU64 = AtomicU64::new(0);
    let parent = target
        .parent()
        .ok_or_else(|| io::Error::other("account Codex config has no folder"))?;
    ceiba_core::private::create_dir_private(parent)?;
    // The lock file stays, because unlinking it would let another process lock a different inode.
    let _lock = ceiba_core::private::lock_exclusive(&parent.join(".ceiba-config.lock"))?;
    if target.canonicalize().ok() == Some(source.canonicalize()?) {
        return Ok(());
    }
    let staging = loop {
        let candidate = parent.join(format!(
            ".ceiba-config-backup-{}-{}",
            std::process::id(),
            NEXT_BACKUP.fetch_add(1, Ordering::Relaxed)
        ));
        match fs::DirBuilder::new().mode(0o700).create(&candidate) {
            Ok(()) => break candidate,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    };
    let previous = staging.join("config.toml");
    let replacement = staging.join("shared-config.toml");
    let result = (|| {
        match fs::symlink_metadata(target) {
            Ok(meta) if meta.is_file() || meta.file_type().is_symlink() => {
                // The contents are kept, not a relative link whose base would change inside the backup folder.
                if !fs::metadata(target)?.is_file() {
                    return Err(io::Error::other(
                        "account Codex config is not a regular file",
                    ));
                }
                // A nonblocking open and a check of the open file refuse a link swapped for a FIFO or a device.
                let mut old = fs::OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
                    .open(target)?;
                if !old.metadata()?.is_file() {
                    return Err(io::Error::other(
                        "account Codex config is not a regular file",
                    ));
                }
                let mut backup = ceiba_core::private::open_private(&previous, false)?;
                io::copy(&mut old, &mut backup)?;
                backup.sync_all()?;
            }
            Ok(_) => return Err(io::Error::other("account Codex config is not a file")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        symlink(source, &replacement)?;
        fs::rename(&replacement, target)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&replacement);
    }
    // A backup keeps its folder; a fresh home had nothing to back up, so the empty folder goes.
    let _ = fs::remove_dir(&staging);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inherited_codex_is_pinned_to_the_default_home() {
        let env = launch_env(&Account::inherited(Agent::Codex));
        let expected = std::env::var_os("HOME").map(|home| {
            PathBuf::from(home)
                .join(".codex")
                .to_string_lossy()
                .into_owned()
        });
        assert_eq!(
            env.set,
            expected
                .map(|path| vec![("CODEX_HOME".into(), path)])
                .unwrap_or_default()
        );
        assert!(env.unset.contains(&"CODEX_API_KEY".to_string()));
    }

    #[test]
    fn an_isolated_codex_account_points_codex_at_its_own_home() {
        let home = tempfile::tempdir().unwrap();
        let account = Account::isolated(home.path(), Agent::Codex, "work").unwrap();
        let dir = home.path().join("accounts").join("codex").join("work");
        assert_eq!(
            launch_env(&account).set,
            vec![("CODEX_HOME".to_string(), dir.to_string_lossy().into_owned())]
        );
        assert_eq!(session_root(&account, home.path()), dir.join("sessions"));
    }

    #[test]
    fn an_ambient_key_cannot_decide_which_account_serves() {
        let home = tempfile::tempdir().unwrap();
        let codex = Account::isolated(home.path(), Agent::Codex, "work").unwrap();
        for name in ["OPENAI_API_KEY", "CODEX_API_KEY", "CODEX_ACCESS_TOKEN"] {
            assert!(
                launch_env(&codex).unset.contains(&name.to_string()),
                "{name} would survive into an isolated codex slot"
            );
        }
    }
}

#[cfg(all(test, unix))]
mod config_tests {
    use super::*;
    use std::fs;

    fn fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let slot = home.join(".ceiba/accounts/codex/other");
        fs::create_dir_all(home.join(".codex")).unwrap();
        fs::create_dir_all(&slot).unwrap();
        (tmp, home, slot)
    }

    fn backups(slot: &Path) -> Vec<fs::DirEntry> {
        fs::read_dir(slot)
            .unwrap()
            .flatten()
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".ceiba-config-backup-")
            })
            .collect()
    }

    #[test]
    fn shares_latest_config_but_preserves_auth_and_history() {
        let (_tmp, home, slot) = fixture();
        let source = home.join(".codex/config.toml");
        fs::write(&source, "model = \"latest\"\n").unwrap();
        fs::write(slot.join("config.toml"), "model = \"old\"\n").unwrap();
        fs::write(slot.join("auth.json"), "isolated credentials").unwrap();
        fs::write(home.join(".codex/auth.json"), "inherited credentials").unwrap();
        fs::create_dir(slot.join("sessions")).unwrap();
        fs::write(slot.join("sessions/session.jsonl"), "isolated history").unwrap();

        prepare_config(&slot, &home).unwrap();
        assert_eq!(fs::read_link(slot.join("config.toml")).unwrap(), source);
        let backups = backups(&slot);
        assert_eq!(backups.len(), 1);
        assert_eq!(
            fs::read_to_string(backups[0].path().join("config.toml")).unwrap(),
            "model = \"old\"\n"
        );
        fs::write(&source, "model = \"newer\"\n").unwrap();
        prepare_config(&slot, &home).unwrap();
        assert_eq!(
            fs::read_to_string(slot.join("config.toml")).unwrap(),
            "model = \"newer\"\n"
        );
        assert_eq!(
            fs::read_to_string(slot.join("auth.json")).unwrap(),
            "isolated credentials"
        );
        assert_eq!(
            fs::read_to_string(slot.join("sessions/session.jsonl")).unwrap(),
            "isolated history"
        );
    }

    #[test]
    fn a_fresh_slot_does_not_inherit_credentials() {
        let (_tmp, home, slot) = fixture();
        fs::write(home.join(".codex/config.toml"), "model = \"latest\"\n").unwrap();
        fs::write(home.join(".codex/auth.json"), "inherited credentials").unwrap();
        prepare_config(&slot, &home).unwrap();
        assert!(slot.join("config.toml").is_symlink());
        assert!(!slot.join("auth.json").exists());
        let names: Vec<_> = fs::read_dir(&slot)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names.len(), 2, "{names:?}");
        assert!(names.contains(&".ceiba-config.lock".to_string()));
    }

    #[test]
    fn no_canonical_config_preserves_existing_preferences() {
        let (_tmp, home, slot) = fixture();
        fs::write(slot.join("config.toml"), "local").unwrap();
        prepare_config(&slot, &home).unwrap();
        assert_eq!(
            fs::read_to_string(slot.join("config.toml")).unwrap(),
            "local"
        );
        assert!(!slot.join("config.toml").is_symlink());
    }

    #[test]
    fn inherited_home_and_existing_shared_links_are_unchanged() {
        let (_tmp, home, slot) = fixture();
        let source = home.join(".codex/config.toml");
        fs::write(&source, "shared").unwrap();
        prepare_config(&home.join(".codex"), &home).unwrap();
        assert!(!source.is_symlink());
        std::os::unix::fs::symlink(&source, slot.join("config.toml")).unwrap();
        prepare_config(&slot, &home).unwrap();
        assert_eq!(fs::read_dir(&slot).unwrap().count(), 1);
    }

    #[test]
    fn a_directory_is_not_replaced_or_deleted() {
        let (_tmp, home, slot) = fixture();
        fs::write(home.join(".codex/config.toml"), "shared").unwrap();
        fs::create_dir(slot.join("config.toml")).unwrap();
        assert!(prepare_config(&slot, &home).is_err());
        assert!(slot.join("config.toml").is_dir());
        assert!(backups(&slot).is_empty());
    }

    #[test]
    fn relative_symlink_preferences_have_a_readable_backup() {
        let (_tmp, home, slot) = fixture();
        fs::write(home.join(".codex/config.toml"), "shared").unwrap();
        fs::write(slot.join("local.toml"), "local preferences").unwrap();
        std::os::unix::fs::symlink("local.toml", slot.join("config.toml")).unwrap();
        prepare_config(&slot, &home).unwrap();
        let backup = backups(&slot)[0].path().join("config.toml");
        assert_eq!(fs::read_to_string(backup).unwrap(), "local preferences");
        assert_eq!(
            fs::read_to_string(slot.join("local.toml")).unwrap(),
            "local preferences"
        );
    }

    #[test]
    fn a_symlink_to_a_fifo_is_refused_without_opening_it() {
        use std::os::unix::ffi::OsStrExt;
        let (_tmp, home, slot) = fixture();
        fs::write(home.join(".codex/config.toml"), "shared").unwrap();
        let fifo = slot.join("pipe");
        let name = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
        // SAFETY: name is a valid, NUL-terminated path inside the test fixture.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        std::os::unix::fs::symlink(&fifo, slot.join("config.toml")).unwrap();
        assert!(prepare_config(&slot, &home).is_err());
        assert_eq!(fs::read_link(slot.join("config.toml")).unwrap(), fifo);
    }

    #[test]
    fn concurrent_preparation_keeps_one_original_backup() {
        let (_tmp, home, slot) = fixture();
        fs::write(home.join(".codex/config.toml"), "shared").unwrap();
        fs::write(slot.join("config.toml"), "old preferences").unwrap();
        std::thread::scope(|scope| {
            let threads: Vec<_> = (0..8)
                .map(|_| scope.spawn(|| prepare_config(&slot, &home)))
                .collect();
            for thread in threads {
                thread.join().unwrap().unwrap();
            }
        });
        let backups = backups(&slot);
        assert_eq!(backups.len(), 1);
        assert_eq!(
            fs::read_to_string(backups[0].path().join("config.toml")).unwrap(),
            "old preferences"
        );
        assert_eq!(
            fs::read_to_string(slot.join("config.toml")).unwrap(),
            "shared"
        );
    }
}
