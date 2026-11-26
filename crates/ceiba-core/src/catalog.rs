//! Rebuildable session metadata cache and usage measured only on request; run scans on a worker thread.

use crate::discovery::{self, ParseMode, Scope, SessionRoot, SessionSource, SessionStore};
use crate::session::{Agent, Session, TokenUsage};
use crate::state::{SourceUse, State};
use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const CATALOG_VERSION: u32 = 8;
static NEXT_WRITE: AtomicU64 = AtomicU64::new(0);

/// The catalog file: `session-catalog.json` under the data root.
pub fn default_catalog_path() -> PathBuf {
    crate::private::data_root().join("session-catalog.json")
}

/// A worker's raw session lists and counts of source parser invocations.
#[derive(Default, Debug)]
pub struct CatalogSnapshot {
    /// Lightweight metadata; every row has `archived == false`.
    pub active: Vec<Session>,
    /// Lightweight metadata; every row has `archived == true`.
    pub archive: Vec<Session>,
    /// Sources inspected with bounded metadata reads during this scan.
    pub metadata_reads: usize,
    /// Full parses during this scan; metadata-only scans leave this zero.
    pub detail_reads: usize,
    /// New legacy-use bindings from a complete census; merge only into IDs that are still unbound.
    pub use_sources: BTreeMap<String, Vec<SourceUse>>,
}

/// Usage measured on explicit request, never persisted in the metadata catalog.
#[derive(Debug, Clone, Copy)]
pub struct UsageSnapshot {
    pub tokens: TokenUsage,
    pub context_pct: Option<f64>,
    /// The read budget left out records needed for a complete total.
    pub partial: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
struct SourceKey {
    agent: Agent,
    file: PathBuf,
    // A scope-supplied cwd fallback must never leak into a scan of a different scope.
    cwd_override: Option<PathBuf>,
}

impl From<&SessionSource> for SourceKey {
    fn from(source: &SessionSource) -> Self {
        Self {
            agent: source.agent,
            file: source.file.clone(),
            cwd_override: source.cwd_override.clone(),
        }
    }
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Fingerprint {
    modified: DateTime<Utc>,
    len: u64,
}

impl Fingerprint {
    fn read(path: &Path) -> Option<Self> {
        let metadata = fs::metadata(path).ok()?;
        if !metadata.is_file() {
            return None;
        }
        Some(Self {
            modified: metadata.modified().ok()?.into(),
            len: metadata.len(),
        })
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Entry {
    source: SourceKey,
    fingerprint: Fingerprint,
    // A successful read may find no session; I/O failures never become entries.
    metadata: Option<Session>,
}

#[derive(Serialize, Deserialize)]
struct Catalog {
    version: u32,
    entries: Vec<Entry>,
}

impl Catalog {
    fn load(path: &Path) -> Option<Self> {
        let catalog: Self = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
        if catalog.version != CATALOG_VERSION
            || catalog.entries.iter().any(|entry| {
                entry.metadata.as_ref().is_some_and(|session| {
                    session.file != entry.source.file
                        || session.agent != entry.source.agent
                        || session.id.trim().is_empty()
                        || !session.cwd.is_absolute()
                })
            })
        {
            return None;
        }
        Some(catalog)
    }

    fn save(&self, path: &Path) -> Result<()> {
        let suffix = NEXT_WRITE.fetch_add(1, Ordering::Relaxed);
        let tmp = path.with_extension(format!("json.tmp.{}.{suffix}", std::process::id()));
        let mut file = crate::private::create_new_private(&tmp)
            .with_context(|| format!("creating catalog temporary file {}", tmp.display()))?;
        let result = (|| -> Result<()> {
            // One write for the whole catalog: `to_writer` on a file makes a system call for each piece of JSON.
            file.write_all(&serde_json::to_vec(self)?)?;
            file.flush()?;
            file.sync_all()?;
            fs::rename(&tmp, path)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result.with_context(|| format!("saving catalog {}", path.display()))
    }
}

/// Split sessions into active and archive by `state` and `now`, reusing unchanged cached metadata; fails if the cache cannot be saved or would overwrite a source.
pub fn scan(
    stores: &[&dyn SessionStore],
    scope: &Scope,
    roots: &[SessionRoot],
    state: &State,
    protected: &HashSet<String>,
    cache_path: &Path,
    now: DateTime<Utc>,
) -> Result<CatalogSnapshot> {
    let cache_path = if cache_path.is_absolute() {
        cache_path.to_path_buf()
    } else {
        std::env::current_dir()?.join(cache_path)
    };
    let (sources, enumerated_all) = discovery::gather_sources(stores, scope, roots);
    let cache_target = fs::canonicalize(&cache_path).unwrap_or_else(|_| cache_path.clone());
    ensure!(
        !sources.iter().any(|source| {
            fs::canonicalize(&source.file).is_ok_and(|path| path == cache_target)
        }),
        "catalog path must not overwrite a session source"
    );
    let loaded = Catalog::load(&cache_path);
    let mut dirty = loaded.is_none();
    let mut entries: HashMap<SourceKey, Entry> = loaded
        .into_iter()
        .flat_map(|catalog| catalog.entries)
        .map(|entry| (entry.source.clone(), entry))
        .collect();
    let mut snapshot = CatalogSnapshot::default();
    let mut metadata_census = Vec::new();
    // A store that narrows its walk by scope cannot prove that an ID-only use has one source.
    let scoped = matches!(scope, Scope::WorkingDir(_));
    let mut complete_census = enumerated_all
        && !(scoped
            && roots.iter().any(|root| {
                discovery::store_for(stores, root.agent)
                    .is_some_and(|store| store.gather_narrows_by_scope())
            }));
    for source in sources {
        let key = SourceKey::from(&source);
        let Some(fingerprint) = Fingerprint::read(&source.file) else {
            dirty |= entries.remove(&key).is_some();
            complete_census = false;
            continue;
        };
        let unchanged = entries
            .get(&key)
            .is_some_and(|entry| entry.fingerprint == fingerprint);
        if !unchanged {
            snapshot.metadata_reads += 1;
            let Ok(mut metadata) = discovery::parse_source(stores, &source, ParseMode::Metadata)
            else {
                // A read error can recover without a len or mtime change, so the next scan retries it.
                dirty |= entries.remove(&key).is_some();
                complete_census = false;
                continue;
            };
            if let (Some(current), Some(previous)) = (
                metadata.as_mut(),
                entries.get(&key).and_then(|entry| entry.metadata.as_ref()),
            ) {
                if current.id == previous.id && current.cwd == previous.cwd {
                    // Appended output can push a known human turn out of both windows; keep it.
                    current.last_prompt_at = current.last_prompt_at.max(previous.last_prompt_at);
                }
            }
            // A source that changed during the read is retried next scan, not cached as a mixed read.
            if Fingerprint::read(&source.file).as_ref() != Some(&fingerprint) {
                entries.remove(&key);
                dirty = true;
                complete_census = false;
                continue;
            }
            entries.insert(
                key.clone(),
                Entry {
                    source: key.clone(),
                    fingerprint,
                    metadata,
                },
            );
            dirty = true;
        }
        if let Some(session) = entries.get(&key).and_then(|entry| entry.metadata.clone()) {
            metadata_census.push((key, session));
        }
    }
    let mut classified_state = state.clone();
    if complete_census {
        classified_state
            .bind_legacy_use_sources(metadata_census.iter().map(|(_, session)| session));
        snapshot.use_sources = classified_state
            .last_used_sources
            .iter()
            .filter(|(id, _)| !state.last_used_sources.contains_key(*id))
            .map(|(id, uses)| (id.clone(), uses.clone()))
            .collect();
    }
    // An unresolved legacy use is deferred: no guessed source and no ambiguous-use tombstone.
    for id in classified_state.last_used.keys() {
        classified_state
            .last_used_sources
            .entry(id.clone())
            .or_default();
    }
    for (_, mut session) in metadata_census {
        if matches!(scope, Scope::WorkingDir(cwd) if session.cwd != *cwd) {
            continue;
        }
        session.archived = !classified_state.is_active_session(&session, now, protected);
        session.tokens = TokenUsage::default();
        if session.archived {
            snapshot.archive.push(session);
        } else {
            snapshot.active.push(session);
        }
    }
    discovery::sort_by_recency(&mut snapshot.active);
    discovery::sort_by_recency(&mut snapshot.archive);
    if dirty {
        let mut entries: Vec<_> = entries.into_values().collect();
        entries.sort_by(|a, b| {
            a.source
                .agent
                .as_str()
                .cmp(b.source.agent.as_str())
                .then(a.source.file.cmp(&b.source.file))
                .then(a.source.cwd_override.cmp(&b.source.cwd_override))
        });
        Catalog {
            version: CATALOG_VERSION,
            entries,
        }
        .save(&cache_path)?;
    }
    Ok(snapshot)
}

/// Refresh one source's metadata and check its native identity without measuring usage; fails when the source or its identity changed.
pub fn hydrate(stores: &[&dyn SessionStore], session: &Session) -> Result<Session> {
    discovery::validate_source_header(stores, session)
        .with_context(|| format!("validating session source {}", session.file.display()))?;
    let mut metadata =
        discovery::parse_source(stores, &session_source(session), ParseMode::Metadata)
            .with_context(|| format!("reading session source {}", session.file.display()))?
            .with_context(|| format!("cannot hydrate session source {}", session.file.display()))?;
    validate_identity(session, &metadata)?;
    metadata.archived = session.archived;
    Ok(metadata)
}

/// Measure exactly one source even when its mtime has not changed; fails when it cannot be read or its identity changed.
pub fn measure_usage(stores: &[&dyn SessionStore], session: &Session) -> Result<UsageSnapshot> {
    // Validate before and after the read so that a replaced source never lends its usage to this row.
    hydrate(stores, session)?;
    let (measured, partial) = discovery::measure_source_usage(stores, &session_source(session))
        .with_context(|| format!("measuring session source {}", session.file.display()))?
        .with_context(|| format!("invalid session source {}", session.file.display()))?;
    validate_identity(session, &measured)?;
    hydrate(stores, session)?;
    Ok(UsageSnapshot {
        tokens: measured.tokens,
        context_pct: measured.context_pct,
        partial,
    })
}

fn session_source(session: &Session) -> SessionSource {
    SessionSource {
        agent: session.agent,
        file: session.file.clone(),
        cwd_override: Some(session.cwd.clone()),
    }
}

fn validate_identity(session: &Session, parsed: &Session) -> Result<()> {
    ensure!(
        parsed.id == session.id
            && parsed.agent == session.agent
            && parsed.file == session.file
            && parsed.cwd == session.cwd,
        "session source identity changed at {}",
        session.file.display()
    );
    Ok(())
}
