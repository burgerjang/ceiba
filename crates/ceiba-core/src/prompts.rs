//! User-editable prompt templates, kept as plain text files and read from disk on every use.

use std::path::{Path, PathBuf};

/// The prompts folder: `$CEIBA_PROMPTS_DIR` when set, else `prompts/` under the data root.
pub fn default_prompts_dir() -> PathBuf {
    if let Ok(p) = std::env::var("CEIBA_PROMPTS_DIR") {
        return PathBuf::from(p);
    }
    crate::private::data_root().join("prompts")
}

/// Load `<default_prompts_dir>/<name>.md`, seeding it with `default` on first use.
pub fn load_prompt(name: &str, default: &str) -> String {
    load_prompt_from(&default_prompts_dir(), name, default)
}

/// Load `<dir>/<name>.md`; a missing file is seeded with `default`, and any I/O failure returns `default`.
pub fn load_prompt_from(dir: &Path, name: &str, default: &str) -> String {
    let path = dir.join(format!("{name}.md"));
    if let Ok(existing) = std::fs::read_to_string(&path) {
        return existing.trim_end().to_string();
    }
    if let Ok(mut file) = crate::private::create_new_private(&path) {
        let _ = std::io::Write::write_all(&mut file, default.as_bytes());
    }
    default.to_string()
}

/// The names of the prompt files in the prompts folder, without `.md`, in name order.
pub fn list_prompts() -> Vec<String> {
    list_prompts_in(&default_prompts_dir())
}

/// The names of the `.md` files of `dir`, without `.md`, in name order; a folder that is not there has none.
pub fn list_prompts_in(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_file() && path.extension().is_some_and(|kind| kind == "md"))
        .filter_map(|path| {
            path.file_stem()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .collect();
    names.sort();
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_prompt_list_names_the_md_files_in_order() {
        let dir = tmp_dir("list");
        let _ = std::fs::remove_dir_all(&dir);
        assert!(list_prompts_in(&dir).is_empty());
        std::fs::create_dir_all(&dir).expect("folder");
        for name in ["review.md", "catchup.md", "notes.txt"] {
            std::fs::write(dir.join(name), "x").expect("file");
        }
        assert_eq!(list_prompts_in(&dir), ["catchup", "review"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn tmp_dir(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("ceiba-prompts-test-{name}-{}", std::process::id()))
    }

    #[cfg(unix)]
    #[test]
    fn a_seeded_prompt_file_is_readable_by_its_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tmp_dir("mode");
        load_prompt_from(&dir, "catchup", "x");
        let meta = std::fs::metadata(dir.join("catchup.md")).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_prompt_seeds_the_file_with_the_default_on_first_use() {
        let dir = tmp_dir("seed");
        let text = load_prompt_from(&dir, "catchup", "hello default");
        assert_eq!(text, "hello default");
        let on_disk = std::fs::read_to_string(dir.join("catchup.md")).unwrap();
        assert_eq!(on_disk, "hello default");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_prompt_returns_edited_content_without_overwriting_it() {
        let dir = tmp_dir("edited");
        crate::private::create_dir_private(&dir).unwrap();
        std::fs::write(dir.join("catchup.md"), "a user-edited prompt\n").unwrap();

        let text = load_prompt_from(&dir, "catchup", "the default, unused here");
        assert_eq!(text, "a user-edited prompt");
        // Loading again must not have touched the file back to the default.
        let on_disk = std::fs::read_to_string(dir.join("catchup.md")).unwrap();
        assert_eq!(on_disk, "a user-edited prompt\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_prompt_names_are_independent() {
        let dir = tmp_dir("independent");
        let a = load_prompt_from(&dir, "catchup", "catchup default");
        let b = load_prompt_from(&dir, "transition_report", "transition default");
        assert_eq!(a, "catchup default");
        assert_eq!(b, "transition default");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
