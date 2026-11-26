//! Keeps Ceiba's own records readable only by their owner: 0700 directories and 0600 files.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Directory mode: the owner may enter and list, nobody else.
pub const DIR_MODE: u32 = 0o700;
/// File mode: the owner may read and write, nobody else.
pub const FILE_MODE: u32 = 0o600;

/// The data root: `$CEIBA_HOME` when it is set and not empty, else `~/.ceiba`.
pub fn data_root() -> PathBuf {
    data_root_from(std::env::var_os("CEIBA_HOME"), std::env::var_os("HOME"))
}

fn data_root_from(ceiba_home: Option<OsString>, home: Option<OsString>) -> PathBuf {
    match ceiba_home.filter(|root| !root.is_empty()) {
        Some(root) => PathBuf::from(root),
        None => PathBuf::from(home.unwrap_or_default()).join(".ceiba"),
    }
}

/// Create `dir` and any missing parents, owner-only; a directory that already exists keeps its mode.
pub fn create_dir_private(dir: &Path) -> io::Result<()> {
    let mut b = fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        b.mode(DIR_MODE);
    }
    b.create(dir)
}

/// Open `path` for writing, owner-only when created; `O_NOFOLLOW` refuses a symlink.
pub fn open_private(path: &Path, append: bool) -> io::Result<fs::File> {
    match open_at(path, append) {
        // A missing directory is rare, so it is created on the failure path and not checked on every write.
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if let Some(dir) = path.parent() {
                create_dir_private(dir)?;
            }
            open_at(path, append)
        }
        other => other,
    }
}

fn open_at(path: &Path, append: bool) -> io::Result<fs::File> {
    let mut opts = fs::OpenOptions::new();
    opts.create(true);
    if append {
        opts.append(true);
    } else {
        opts.write(true).truncate(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(FILE_MODE);
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    opts.open(path)
}

/// Create `path` as a new owner-only file; `O_EXCL` fails when anything is already there.
pub fn create_new_private(path: &Path) -> io::Result<fs::File> {
    if let Some(dir) = path.parent() {
        create_dir_private(dir)?;
    }
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(FILE_MODE);
    }
    opts.open(path)
}

/// Take an exclusive advisory lock on `path`, creating the file owner-only; closing the returned file releases it.
pub fn lock_exclusive(path: &Path) -> io::Result<fs::File> {
    use std::os::fd::AsRawFd;
    let file = open_private(path, true)?;
    loop {
        // SAFETY: `file` owns the descriptor and stays open for the whole call.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } == 0 {
            return Ok(file);
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

/// How long `lock_exclusive_within` sleeps between two tries.
const LOCK_RETRY: std::time::Duration = std::time::Duration::from_millis(25);

/// Take an exclusive advisory lock on `path` like `lock_exclusive`, but give up with `TimedOut` after `wait`.
pub fn lock_exclusive_within(path: &Path, wait: std::time::Duration) -> io::Result<fs::File> {
    use std::os::fd::AsRawFd;
    let file = open_private(path, true)?;
    let started = std::time::Instant::now();
    loop {
        // SAFETY: `file` owns the descriptor and stays open for the whole call.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(file);
        }
        let error = io::Error::last_os_error();
        match error.kind() {
            io::ErrorKind::Interrupted => continue,
            io::ErrorKind::WouldBlock if started.elapsed() < wait => std::thread::sleep(LOCK_RETRY),
            io::ErrorKind::WouldBlock => {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!(
                        "another hook held {} for more than {} s",
                        path.file_name().map_or_else(
                            || path.display().to_string(),
                            |name| name.to_string_lossy().into_owned()
                        ),
                        wait.as_secs_f32()
                    ),
                ))
            }
            _ => return Err(error),
        }
    }
}

/// Replace `path` with `bytes` in one step: an owner-only temp file in the same folder, then a rename.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".tmp-{}", std::process::id()));
    let temp = PathBuf::from(name);
    let mut file = open_private(&temp, false)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&temp, path)
}

/// Narrow the data root and the directories directly inside it; existing files keep their mode.
pub fn migrate_data_root(root: &Path) -> io::Result<()> {
    if !root.exists() {
        return Ok(());
    }
    tighten(root)?;
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            tighten(&entry.path())?;
        }
    }
    Ok(())
}

/// Narrow one existing path to owner-only and keep setuid, setgid and sticky; a missing path is not an error.
pub fn tighten(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = match fs::metadata(path) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        let current = meta.permissions().mode();
        let want = if meta.is_dir() { DIR_MODE } else { FILE_MODE };
        // Only the permission bits are replaced, so the sticky bit of a directory survives.
        let next = (current & !0o777) | want;
        if current != next {
            fs::set_permissions(path, fs::Permissions::from_mode(next))?;
        }
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn write_atomic_replaces_the_file_and_leaves_no_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("status.json");
        write_atomic(&path, b"one").unwrap();
        write_atomic(&path, b"two").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"two");
        let names: Vec<_> = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name())
            .collect();
        assert_eq!(names.len(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                FILE_MODE
            );
        }
    }

    #[test]
    fn an_exclusive_lock_makes_writers_take_turns() {
        let dir = tempfile::tempdir().unwrap();
        let lock = dir.path().join("flow.lock");
        let counter = dir.path().join("counter");
        fs::write(&counter, "0").unwrap();
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    for _ in 0..25 {
                        let _held = lock_exclusive(&lock).unwrap();
                        let value: u32 = fs::read_to_string(&counter).unwrap().parse().unwrap();
                        fs::write(&counter, (value + 1).to_string()).unwrap();
                    }
                });
            }
        });
        assert_eq!(fs::read_to_string(&counter).unwrap(), "200");
    }
    use std::os::unix::fs::PermissionsExt;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ceiba-private-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn mode_of(p: &Path) -> u32 {
        fs::metadata(p).unwrap().permissions().mode() & 0o7777
    }

    #[test]
    fn the_data_root_is_ceiba_home_when_it_is_set() {
        let root = data_root_from(Some("/elsewhere/ceiba".into()), Some("/home/user".into()));
        assert_eq!(root, PathBuf::from("/elsewhere/ceiba"));
    }

    #[test]
    fn the_data_root_is_dot_ceiba_under_home_when_ceiba_home_is_unset_or_empty() {
        for unset in [None, Some(OsString::new())] {
            let root = data_root_from(unset, Some("/home/user".into()));
            assert_eq!(root, PathBuf::from("/home/user/.ceiba"));
        }
    }

    #[test]
    fn a_new_file_and_the_directories_made_for_it_are_owner_only() {
        let dir = scratch("new");
        let nested = dir.join("a").join("b");
        let file = nested.join("log.jsonl");
        let _f = open_private(&file, true).unwrap();
        for d in [&dir, &dir.join("a"), &nested] {
            assert_eq!(mode_of(d), DIR_MODE, "{}", d.display());
        }
        assert_eq!(mode_of(&file), FILE_MODE);
        let _ = fs::remove_dir_all(&dir);
    }

    /// The paths handed in are not always Ceiba's own, so a shared `1777` directory must keep its mode.
    #[test]
    fn opening_a_file_never_touches_a_directory_that_already_existed() {
        let dir = scratch("foreign");
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o1777)).unwrap();
        let before = mode_of(&dir);

        let _f = open_private(&dir.join("x.jsonl"), true).unwrap();

        assert_eq!(
            mode_of(&dir),
            before,
            "an existing directory must be left alone"
        );
        assert_eq!(before, 0o1777, "including its sticky bit");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_symlink_is_refused_rather_than_written_through() {
        let dir = scratch("symlink");
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("target");
        fs::write(&target, b"").unwrap();
        let link = dir.join("link.jsonl");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        let err = open_private(&link, true).unwrap_err();
        assert!(
            matches!(err.raw_os_error(), Some(libc::ELOOP) | Some(libc::EMLINK)),
            "expected the open to refuse the symlink, got {err:?}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// Files written before the rule keep their mode; the narrowed directory keeps other users out.
    #[test]
    fn migrating_narrows_our_own_directory_and_its_subdirectories() {
        let root = scratch("migrate");
        let convo = root.join("convo");
        fs::create_dir_all(&convo).unwrap();
        let old = convo.join("old.jsonl");
        fs::write(&old, b"transcript").unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&convo, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&old, fs::Permissions::from_mode(0o644)).unwrap();

        migrate_data_root(&root).unwrap();

        assert_eq!(mode_of(&root), DIR_MODE);
        assert_eq!(mode_of(&convo), DIR_MODE);
        assert_eq!(mode_of(&old), 0o644, "files are left as they are");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_pre_created_file_is_refused_rather_than_written_at_its_own_mode() {
        let dir = scratch("exclusive");
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("artifact.md");
        fs::write(&path, b"planted").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o666)).unwrap();

        let err = create_new_private(&path).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&path).unwrap(), b"planted", "left untouched");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_fresh_exclusive_file_is_owner_only() {
        let dir = scratch("exclusive-new");
        let path = dir.join("a").join("artifact.md");
        let _f = create_new_private(&path).unwrap();
        assert_eq!(mode_of(&path), FILE_MODE);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn migrating_a_missing_root_is_not_an_error() {
        assert!(migrate_data_root(&scratch("absent")).is_ok());
    }

    #[test]
    fn tightening_keeps_the_bits_above_the_permission_bits() {
        let dir = scratch("sticky");
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o1755)).unwrap();
        tighten(&dir).unwrap();
        assert_eq!(
            mode_of(&dir),
            0o1700,
            "sticky bit survives, permissions narrow"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn tightening_a_missing_path_is_not_an_error() {
        assert!(tighten(&scratch("gone").join("nope")).is_ok());
    }
}
