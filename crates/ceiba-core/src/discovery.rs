//! Session discovery that is the same for every CLI: scope, store roots, parallel parsing and recency order.

use crate::session::{Agent, Session};
use chrono::{DateTime, Utc};
use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};

/// Which sessions to include based on working directory.
#[derive(Debug, Clone)]
pub enum Scope {
    /// Only sessions whose `cwd` equals this directory.
    WorkingDir(PathBuf),
    /// Every session, regardless of `cwd`.
    Global,
}

impl Scope {
    /// True when a session that ran in `cwd` belongs to this scope.
    pub fn matches(&self, cwd: &Path) -> bool {
        match self {
            Scope::Global => true,
            Scope::WorkingDir(p) => cwd == p.as_path(),
        }
    }

    /// Stable token for persisting the last-used scope.
    pub fn label(&self) -> String {
        match self {
            Scope::Global => "global".to_string(),
            Scope::WorkingDir(_) => "working_dir".to_string(),
        }
    }
}

/// Where the session stores of the login this machine already has live; tests point it at fixtures.
#[derive(Debug, Clone)]
pub struct ScanConfig {
    /// Codex rollouts: `~/.codex/sessions`.
    pub codex_dir: PathBuf,
    /// Claude Code transcripts: `~/.claude/projects`.
    pub claude_dir: PathBuf,
}

impl ScanConfig {
    /// Default locations, with `CEIBA_CODEX_DIR` and `CEIBA_CLAUDE_DIR` overrides for manual testing.
    pub fn from_env() -> Self {
        ScanConfig {
            codex_dir: env_dir("CEIBA_CODEX_DIR", &[".codex", "sessions"]),
            claude_dir: env_dir("CEIBA_CLAUDE_DIR", &[".claude", "projects"]),
        }
    }

    /// These stores as scan roots.
    pub fn roots(&self) -> Vec<SessionRoot> {
        vec![
            SessionRoot {
                agent: Agent::Codex,
                dir: self.codex_dir.clone(),
            },
            SessionRoot {
                agent: Agent::Claude,
                dir: self.claude_dir.clone(),
            },
        ]
    }
}

/// One store to scan: a CLI's session directory for one account; the account is read back from the path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRoot {
    pub agent: Agent,
    pub dir: PathBuf,
}

fn env_dir(var: &str, under_home: &[&str]) -> PathBuf {
    if let Some(p) = std::env::var_os(var).filter(|p| !p.is_empty()) {
        return PathBuf::from(p);
    }
    let mut base = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    for part in under_home {
        base.push(part);
    }
    base
}

/// One candidate transcript; its original path also identifies the account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSource {
    pub agent: Agent,
    pub file: PathBuf,
    /// The working directory known from the store layout, used when the transcript records none.
    pub cwd_override: Option<PathBuf>,
}

/// How much of a transcript a parser reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParseMode {
    /// Bounded head and tail windows: identity, title and human prompt time, no token totals.
    Metadata,
    /// Everything the CLI's parser needs for token totals, within its read budget.
    Full,
}

/// What a CLI's session store must provide to the scan and the catalog.
pub trait SessionStore: Sync {
    /// The CLI whose roots this store reads.
    fn agent(&self) -> Agent;

    /// Candidate files under one root with their cwd overrides, and false when part of the walk failed.
    fn gather(&self, dir: &Path, scope: &Scope) -> (Vec<(PathBuf, Option<PathBuf>)>, bool);

    /// True when `gather` with a working-dir scope skips files of other directories, so its census is partial.
    fn gather_narrows_by_scope(&self) -> bool {
        false
    }

    /// Parse one source; `Ok(None)` means the file was read and holds no session.
    fn parse(&self, source: &SessionSource, mode: ParseMode) -> io::Result<Option<Session>>;

    /// A full parse for a list scan, with token totals; `None` when it is outside `scope` or unreadable.
    fn scan_source(&self, source: &SessionSource, scope: &Scope) -> Option<Session> {
        self.parse(source, ParseMode::Full)
            .ok()
            .flatten()
            .filter(|session| scope.matches(&session.cwd))
    }

    /// Fail when the native id or cwd in the bounded header is missing or differs from `session`.
    fn validate_header(&self, session: &Session) -> io::Result<()>;

    /// Measure usage on request; the flag is true when the read budget left records out.
    fn measure_usage(&self, source: &SessionSource) -> io::Result<Option<(Session, bool)>>;
}

/// The store that reads `agent`'s roots, if one is registered.
pub fn store_for<'a>(
    stores: &[&'a dyn SessionStore],
    agent: Agent,
) -> Option<&'a dyn SessionStore> {
    stores.iter().copied().find(|store| store.agent() == agent)
}

/// Scan the configured stores and return every session in `scope`, newest work first.
pub fn scan(stores: &[&dyn SessionStore], scope: &Scope, cfg: &ScanConfig) -> Vec<Session> {
    scan_roots(stores, scope, &cfg.roots())
}

/// Scan every given root and return every session in `scope`; a root named twice is walked once.
pub fn scan_roots(
    stores: &[&dyn SessionStore],
    scope: &Scope,
    roots: &[SessionRoot],
) -> Vec<Session> {
    let (sources, _) = gather_sources(stores, scope, roots);
    let mut sessions = parallel_filter_map(&sources, |source| {
        store_for(stores, source.agent)?.scan_source(source, scope)
    });
    // Parsers take last_active from transcript timestamps; the refresh uses mtime like the periodic refresh does.
    refresh_activity(stores, &mut sessions);
    sessions
}

/// Enumerate candidates without opening transcripts; false when a root or part of one could not be listed.
pub fn gather_sources(
    stores: &[&dyn SessionStore],
    scope: &Scope,
    roots: &[SessionRoot],
) -> (Vec<SessionSource>, bool) {
    let mut sources = Vec::new();
    let mut complete = true;
    let mut seen_roots: Vec<&SessionRoot> = Vec::new();
    let mut seen_sources = HashSet::new();
    for root in roots {
        if seen_roots.contains(&root) {
            continue;
        }
        seen_roots.push(root);
        let Some(store) = store_for(stores, root.agent) else {
            complete = false;
            continue;
        };
        let (items, root_complete) = store.gather(&root.dir, scope);
        complete &= root_complete;
        for (file, cwd_override) in items {
            if seen_sources.insert((root.agent, file.clone())) {
                sources.push(SessionSource {
                    agent: root.agent,
                    file,
                    cwd_override,
                });
            }
        }
    }
    (sources, complete)
}

/// Parse one source and reject a session without a native id or an absolute cwd.
pub fn parse_source(
    stores: &[&dyn SessionStore],
    source: &SessionSource,
    mode: ParseMode,
) -> io::Result<Option<Session>> {
    let store = store_for(stores, source.agent).ok_or_else(|| no_store(source.agent))?;
    parse_with(store, source, mode)
}

/// [`parse_source`] with a known store, for a store's own `measure_usage`.
pub fn parse_with(
    store: &dyn SessionStore,
    source: &SessionSource,
    mode: ParseMode,
) -> io::Result<Option<Session>> {
    let Some(mut session) = store.parse(source, mode)? else {
        return Ok(None);
    };
    // Filename fallbacks cannot turn a missing header into a resumable conversation.
    if session.id.trim().is_empty() || !session.cwd.is_absolute() {
        return Ok(None);
    }
    session.file.clone_from(&source.file);
    Ok(Some(session))
}

/// Check that the bounded header of `session.file` still names the same native session.
pub fn validate_source_header(stores: &[&dyn SessionStore], session: &Session) -> io::Result<()> {
    store_for(stores, session.agent)
        .ok_or_else(|| no_store(session.agent))?
        .validate_header(session)
}

/// Measure one source's usage with its store's own budget and completeness rules.
pub fn measure_source_usage(
    stores: &[&dyn SessionStore],
    source: &SessionSource,
) -> io::Result<Option<(Session, bool)>> {
    store_for(stores, source.agent)
        .ok_or_else(|| no_store(source.agent))?
        .measure_usage(source)
}

fn no_store(agent: Agent) -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        format!("no session store for {}", agent.as_str()),
    )
}

/// True if the session was last touched (active or started) within a rolling 24 hours, not a calendar day.
pub fn touched_recently(session: &Session, now: DateTime<Utc>) -> bool {
    let Some(touched) = session.last_active.or(session.started_at) else {
        return false;
    };
    now - touched < chrono::Duration::hours(24)
}

/// Order the last 24h of work first, then newest-active, then newest-created.
pub fn sort_by_recency(sessions: &mut [Session]) {
    let now = Utc::now();
    sessions.sort_by(|a, b| {
        touched_recently(b, now)
            .cmp(&touched_recently(a, now))
            .then(b.last_active.cmp(&a.last_active))
            .then(b.started_at.cmp(&a.started_at))
    });
}

/// Set `last_active` to file mtime and refresh human prompt time from bounded metadata; token totals stay.
pub fn refresh_activity(stores: &[&dyn SessionStore], sessions: &mut [Session]) {
    for s in sessions.iter_mut() {
        let modified = std::fs::metadata(&s.file)
            .and_then(|m| m.modified())
            .ok()
            .map(DateTime::<Utc>::from);
        let changed = modified.is_none() || modified != s.last_active;
        if let Some(modified) = modified {
            s.last_active = Some(modified);
        }
        if !changed {
            continue;
        }
        let Some(store) = store_for(stores, s.agent) else {
            continue;
        };
        let source = SessionSource {
            agent: s.agent,
            file: s.file.clone(),
            cwd_override: Some(s.cwd.clone()),
        };
        if store.validate_header(s).is_ok() {
            if let Ok(Some(metadata)) = parse_with(store, &source, ParseMode::Metadata) {
                if metadata.agent == s.agent && metadata.id == s.id && metadata.cwd == s.cwd {
                    s.last_prompt_at = s.last_prompt_at.max(metadata.last_prompt_at);
                }
            }
        }
    }
    sort_by_recency(sessions);
}

/// Map `items` across scoped threads sized to the machine; a panicking chunk is reported and skipped.
pub fn parallel_filter_map<T, R, F>(items: &[T], f: F) -> Vec<R>
where
    T: Sync,
    R: Send,
    F: Fn(&T) -> Option<R> + Sync,
{
    if items.is_empty() {
        return Vec::new();
    }
    let threads = std::thread::available_parallelism()
        .map(std::num::NonZero::get)
        .unwrap_or(4)
        .min(items.len());
    let chunk = items.len().div_ceil(threads);
    let f = &f;
    std::thread::scope(|s| {
        let handles: Vec<_> = items
            .chunks(chunk)
            .map(|c| s.spawn(move || c.iter().filter_map(f).collect::<Vec<R>>()))
            .collect();
        let mut out = Vec::new();
        for handle in handles {
            match handle.join() {
                Ok(part) => out.extend(part),
                Err(_) => eprintln!(
                    "ceiba: a scan worker thread panicked; some sessions in that batch were skipped"
                ),
            }
        }
        out
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::TokenUsage;

    fn session(id: &str, last_active: Option<DateTime<Utc>>) -> Session {
        Session {
            id: id.into(),
            agent: Agent::Codex,
            cwd: PathBuf::new(),
            file: PathBuf::new(),
            started_at: None,
            last_active,
            last_prompt_at: None,
            tokens: TokenUsage::default(),
            title: id.into(),
            archived: false,
            is_subagent: false,
            context_pct: None,
        }
    }

    #[test]
    fn scope_matches_working_dir_exactly() {
        let scope = Scope::WorkingDir(PathBuf::from("/a/b"));
        assert!(scope.matches(Path::new("/a/b")));
        assert!(!scope.matches(Path::new("/a/b/c")));
        assert!(Scope::Global.matches(Path::new("/anything")));
    }

    #[test]
    fn sort_by_recency_promotes_sessions_touched_within_24h() {
        let now = Utc::now();
        let mut old = session("old", Some(now - chrono::Duration::hours(25)));
        old.started_at = Some(now - chrono::Duration::days(2));
        let mut recent_older = old.clone();
        recent_older.id = "recent-older".into();
        recent_older.last_active = Some(now - chrono::Duration::hours(23));
        let mut recent_newer = recent_older.clone();
        recent_newer.id = "recent-newer".into();
        recent_newer.last_active = Some(now - chrono::Duration::hours(1));

        let mut sessions = vec![old, recent_older, recent_newer];
        sort_by_recency(&mut sessions);

        let ids: Vec<_> = sessions.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["recent-newer", "recent-older", "old"]);
    }

    #[test]
    fn touched_recently_uses_a_rolling_window_not_a_calendar_day() {
        let now = Utc::now();
        let mut s = session("s", Some(now - chrono::Duration::hours(23)));
        assert!(touched_recently(&s, now), "23h ago is inside the window");
        s.last_active = Some(now - chrono::Duration::hours(25));
        assert!(!touched_recently(&s, now), "25h ago is outside the window");
    }

    #[test]
    fn a_root_without_a_registered_store_leaves_the_census_incomplete() {
        let roots = [SessionRoot {
            agent: Agent::Claude,
            dir: PathBuf::from("/nowhere"),
        }];
        let (sources, complete) = gather_sources(&[], &Scope::Global, &roots);
        assert!(sources.is_empty());
        assert!(!complete);
        assert!(scan_roots(&[], &Scope::Global, &roots).is_empty());
    }
}
