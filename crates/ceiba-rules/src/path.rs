//! Turns a path from a tool call into an absolute path without touching the disk.

/// Where a tool call runs: the folder of the session and the home folder of the user.
#[derive(Clone, Copy, Debug)]
pub struct Place<'a> {
    pub cwd: &'a str,
    pub home: Option<&'a str>,
}

impl Place<'_> {
    /// Makes `path` absolute: expands `~` and `$HOME`, joins the session folder, removes `.` and `..`.
    pub fn absolute(&self, path: &str) -> String {
        let mut text = path.to_string();
        if let Some(home) = self.home {
            for prefix in ["~", "$HOME", "${HOME}"] {
                if let Some(expanded) = expand(&text, prefix, home) {
                    text = expanded;
                    break;
                }
            }
        }
        if !text.starts_with('/') {
            text = format!("{}/{}", self.cwd.trim_end_matches('/'), text);
        }
        let mut parts: Vec<&str> = Vec::new();
        for part in text.split('/') {
            match part {
                "" | "." => {}
                ".." => {
                    parts.pop();
                }
                other => parts.push(other),
            }
        }
        format!("/{}", parts.join("/"))
    }
}

/// Replaces `prefix` at the start of `path` with `value` when the prefix is a whole path part.
pub fn expand(path: &str, prefix: &str, value: &str) -> Option<String> {
    let rest = path.strip_prefix(prefix)?;
    if rest.is_empty() || rest.starts_with('/') {
        Some(format!("{}{}", value.trim_end_matches('/'), rest))
    } else {
        None
    }
}

/// Returns true when `path` is `root` or lies under it.
pub fn is_under(path: &str, root: &str) -> bool {
    let root = root.trim_end_matches('/');
    path == root
        || path
            .strip_prefix(root)
            .is_some_and(|rest| rest.starts_with('/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_becomes_absolute_and_loses_dots() {
        let place = Place {
            cwd: "/work/app",
            home: Some("/home/jane"),
        };
        assert_eq!(place.absolute("src/main.rs"), "/work/app/src/main.rs");
        assert_eq!(place.absolute("./a/../b.txt"), "/work/app/b.txt");
        assert_eq!(place.absolute("../other/x"), "/work/other/x");
        assert_eq!(place.absolute("/etc/hosts"), "/etc/hosts");
        assert_eq!(place.absolute("~/.zshrc"), "/home/jane/.zshrc");
        assert_eq!(place.absolute("$HOME/.ceiba/x"), "/home/jane/.ceiba/x");
        assert_eq!(place.absolute("${HOME}"), "/home/jane");
        assert_eq!(place.absolute("~user/x"), "/work/app/~user/x");
    }

    #[test]
    fn under_means_the_folder_or_below_it() {
        assert!(is_under("/home/jane/.ceiba", "/home/jane/.ceiba"));
        assert!(is_under(
            "/home/jane/.ceiba/state.json",
            "/home/jane/.ceiba/"
        ));
        assert!(!is_under("/home/jane/.ceiba-old/x", "/home/jane/.ceiba"));
        assert!(!is_under("/home/jane", "/home/jane/.ceiba"));
    }
}
