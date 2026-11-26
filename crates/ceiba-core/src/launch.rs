//! The command that starts a CLI session, in a shape that is the same for every CLI.

use std::path::PathBuf;

/// The environment change that selects an account: what to set, and what to clear.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchEnv {
    pub set: Vec<(String, String)>,
    pub unset: Vec<String>,
}

impl LaunchEnv {
    /// True when launching needs no environment changes.
    pub fn is_empty(&self) -> bool {
        self.set.is_empty() && self.unset.is_empty()
    }
}

/// A command that can be spawned: the program, its arguments, the folder to run it in and its environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Command {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env: LaunchEnv,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_environment_with_nothing_to_set_or_clear_is_empty() {
        assert!(LaunchEnv::default().is_empty());
        let set = LaunchEnv {
            set: vec![("CODEX_HOME".to_string(), "/x".to_string())],
            unset: Vec::new(),
        };
        assert!(!set.is_empty());
        let unset = LaunchEnv {
            set: Vec::new(),
            unset: vec!["ANTHROPIC_API_KEY".to_string()],
        };
        assert!(!unset.is_empty());
    }
}
