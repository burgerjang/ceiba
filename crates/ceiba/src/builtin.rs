//! The built-in pack that the binary carries and unpacks into the data folder.

use std::io;
use std::path::{Path, PathBuf};

use ceiba_rules::snapshot::{digest, install, Entry};

include!(concat!(env!("OUT_DIR"), "/builtin_pack.rs"));

/// The folder name of the built-in pack: the version and a hash of its files.
pub fn folder_name() -> String {
    let hash = digest(FILES.iter().copied());
    format!("{}-{hash}", env!("CARGO_PKG_VERSION"))
}

/// Unpacks the built-in pack under the data folder `home` when it is not there; returns its folder.
pub fn unpack(home: &Path) -> io::Result<PathBuf> {
    let dir = home.join("pack").join(folder_name());
    if !dir.is_dir() {
        let entries: Vec<Entry> = FILES
            .iter()
            .map(|(path, bytes)| Entry::private(*path, *bytes))
            .collect();
        install(&dir, &entries)?;
    }
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_binary_carries_the_pack_of_the_repository() {
        let names: Vec<&str> = FILES.iter().map(|(path, _)| *path).collect();
        assert!(names.contains(&"pack.toml"), "{names:?}");
        assert!(names.contains(&"guards/git.toml"), "{names:?}");
        assert!(names.contains(&"flows/_commands.toml"), "{names:?}");
        assert!(names.iter().all(|name| !name.starts_with('.')), "{names:?}");
    }

    #[test]
    fn unpack_writes_the_pack_one_time_and_keeps_it() {
        let home = tempfile::tempdir().expect("temp dir");
        let dir = unpack(home.path()).expect("the pack unpacks");
        assert_eq!(dir, home.path().join("pack").join(folder_name()));
        assert!(folder_name().starts_with("0.0.1-"));
        for (path, bytes) in FILES {
            assert_eq!(
                std::fs::read(dir.join(path)).expect("the file is there"),
                *bytes
            );
        }
        std::fs::write(dir.join("marker"), "kept").expect("marker");
        assert_eq!(unpack(home.path()).expect("the second call works"), dir);
        assert!(dir.join("marker").is_file());
    }
}
