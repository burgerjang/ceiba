//! Path patterns for guards and flows: `*`, `?` and `**`.

/// Returns true when `path` matches `pattern`; a pattern without `/` is compared with the file name only.
pub fn matches(pattern: &str, path: &str) -> bool {
    let path = path.trim_start_matches("./");
    if !pattern.contains('/') {
        let name = path.rsplit('/').next().unwrap_or(path);
        return segment(pattern.as_bytes(), name.as_bytes());
    }
    let wanted: Vec<&str> = pattern.split('/').collect();
    let given: Vec<&str> = path.split('/').collect();
    segments(&wanted, &given)
}

/// Returns true when any pattern of `patterns` matches `path`.
pub fn any(patterns: &[String], path: &str) -> bool {
    patterns.iter().any(|pattern| matches(pattern, path))
}

fn segments(wanted: &[&str], given: &[&str]) -> bool {
    match wanted.split_first() {
        None => given.is_empty(),
        Some((&"**", rest)) => (0..=given.len()).any(|skip| segments(rest, &given[skip..])),
        Some((first, rest)) => match given.split_first() {
            Some((name, tail)) => {
                segment(first.as_bytes(), name.as_bytes()) && segments(rest, tail)
            }
            None => false,
        },
    }
}

fn segment(pattern: &[u8], name: &[u8]) -> bool {
    match pattern.split_first() {
        None => name.is_empty(),
        Some((b'*', rest)) => (0..=name.len()).any(|skip| segment(rest, &name[skip..])),
        Some((b'?', rest)) => !name.is_empty() && segment(rest, &name[1..]),
        Some((wanted, rest)) => name.first() == Some(wanted) && segment(rest, &name[1..]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pattern_without_a_slash_is_compared_with_the_file_name() {
        assert!(matches(".env", ".env"));
        assert!(matches(".env", "app/config/.env"));
        assert!(matches("*.pem", "keys/server.pem"));
        assert!(!matches("*.pem", "keys/server.pem.bak"));
        assert!(matches("*secret*", "notes/my-secret-plan.txt"));
    }

    #[test]
    fn double_star_spans_any_number_of_folders() {
        assert!(matches("**/.env.*", ".env.local"));
        assert!(matches("**/.env.*", "a/b/.env.production"));
        assert!(matches("src/**/*.rs", "src/main.rs"));
        assert!(matches("src/**/*.rs", "src/app/pane.rs"));
        assert!(!matches("src/**/*.rs", "tests/app.rs"));
        assert!(matches("**/.git/config", "/home/jane/work/app/.git/config"));
    }

    #[test]
    fn a_single_star_stays_inside_one_folder() {
        assert!(matches("src/*.rs", "src/main.rs"));
        assert!(!matches("src/*.rs", "src/app/pane.rs"));
        assert!(matches("docs/?.md", "docs/a.md"));
        assert!(!matches("docs/?.md", "docs/ab.md"));
    }

    #[test]
    fn a_leading_dot_slash_is_ignored() {
        assert!(matches("src/*.rs", "./src/main.rs"));
        assert!(any(
            &["a".to_string(), "*.toml".to_string()],
            "./Cargo.toml"
        ));
    }
}
