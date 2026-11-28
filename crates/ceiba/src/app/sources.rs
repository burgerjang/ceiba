//! The real sources of the screen: the session stores of every account, the usage probes and the launch commands.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use ceiba_agents::launch::{self, owner_of, permission, permission_choices, session_root};
use ceiba_agents::limits::{account_quota_rows, FailureKind, QuotaRow};
use ceiba_core::accounts::{
    check_account_name, forget_account, load_accounts, reserve_fresh_account,
    reserve_named_account, save_accounts_merged, Account, Role,
};
use ceiba_core::launch::Command;
use ceiba_core::{catalog, Agent, ModelInUse, Scope, Session, SessionRoot, State};
use chrono::{TimeZone, Utc};

use super::ui::Usage;
use super::usage_cache::{self, UsageCache};
use super::{AccountChange, AccountRow, LaunchRequest, LoginCheck, Sources};
use crate::cli::rules::rules_for;
use crate::cli::run::attach_rules;

/// The accounts and the sessions of one finished scan.
type Scanned = (Vec<Account>, Vec<Session>);

/// A measured transcript: its size when measured, its tokens, its context use and the model of its latest turn.
type Measured = (u64, ceiba_core::TokenUsage, Option<f64>, Option<ModelInUse>);

/// Reads sessions, accounts and usage from disk and builds launch commands with the rules attached.
pub struct DiskSources {
    home: PathBuf,
    user_home: PathBuf,
    binary: PathBuf,
    /// The size and change time of the binary when this Ceiba started.
    binary_seen: Option<(u64, std::time::SystemTime)>,
    packs: Vec<PathBuf>,
    accounts: Vec<Account>,
    sessions: HashMap<String, Session>,
    usage: Arc<Mutex<Option<UsageCache>>>,
    reading: Arc<Mutex<bool>>,
    force_usage: bool,
    measured: Arc<Mutex<HashMap<PathBuf, Measured>>>,
    measuring: Arc<Mutex<Work>>,
    fresh: Arc<AtomicBool>,
    wanted: HashSet<PathBuf>,
    scanned: Arc<Mutex<Option<Scanned>>>,
    scanning: Arc<Mutex<bool>>,
    rules_warning: Option<String>,
    login_check: Arc<Mutex<Option<LoginCheck>>>,
    pull_reader: super::pulls::PullReader,
    summary: String,
    pack_list: Vec<(String, String)>,
    guard_names: Vec<String>,
}

impl DiskSources {
    /// Sources over the data folder `home`; `packs` replace the installed packs when not empty.
    pub fn new(home: PathBuf, binary: PathBuf, packs: Vec<PathBuf>) -> Self {
        let user_home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
        let mut pack_list = Vec::new();
        let mut guard_names = Vec::new();
        let summary = match rules_for(&packs) {
            Ok(rules) => {
                let builtin = home.join("pack");
                pack_list = rules
                    .layers
                    .iter()
                    .map(|layer| {
                        let place = if layer.root.starts_with(&builtin) {
                            "built-in".to_string()
                        } else {
                            crate::app::show_folder(Some(&layer.root))
                        };
                        (
                            format!("{} {}", layer.name, layer.version)
                                .trim()
                                .to_string(),
                            place,
                        )
                    })
                    .collect();
                guard_names = rules.guards.iter().map(|row| row.name.clone()).collect();
                guard_names.dedup();
                let layers: Vec<String> = rules
                    .layers
                    .iter()
                    .map(|layer| {
                        format!("{} {}", layer.name, layer.version)
                            .trim()
                            .to_string()
                    })
                    .collect();
                let mut guards: Vec<&str> =
                    rules.guards.iter().map(|row| row.name.as_str()).collect();
                guards.dedup();
                format!(
                    "{} · {} guards · {} flows · {} playbooks",
                    layers.join(" + "),
                    guards.len(),
                    rules.flows.len(),
                    rules.playbooks.len()
                )
            }
            Err(error) => format!("cannot read the packs: {error}"),
        };
        DiskSources {
            accounts: load_accounts(&home),
            home,
            user_home,
            binary_seen: file_seen(&binary),
            binary,
            packs,
            sessions: HashMap::new(),
            usage: Arc::new(Mutex::new(None)),
            reading: Arc::new(Mutex::new(false)),
            force_usage: false,
            measured: Arc::new(Mutex::new(HashMap::new())),
            measuring: Arc::new(Mutex::new(Work::default())),
            fresh: Arc::new(AtomicBool::new(false)),
            wanted: HashSet::new(),
            scanned: Arc::new(Mutex::new(None)),
            scanning: Arc::new(Mutex::new(false)),
            rules_warning: None,
            login_check: Arc::new(Mutex::new(None)),
            pull_reader: super::pulls::PullReader::default(),
            summary,
            pack_list,
            guard_names,
        }
    }

    fn account(&self, agent: Agent, name: &str) -> Option<&Account> {
        let mut candidates = self
            .accounts
            .iter()
            .filter(|account| account.provider == agent);
        if name.is_empty() {
            candidates.next()
        } else {
            candidates.find(|account| account.name == name)
        }
    }

    /// Saves the edit that turned `base` into the logins held now, on top of what another window saved since, and holds the saved list. An edit that cannot be saved is taken back.
    fn save_edit(&mut self, base: Vec<Account>) -> io::Result<()> {
        match save_accounts_merged(&self.home, &base, &self.accounts) {
            Ok(saved) => {
                self.accounts = saved;
                Ok(())
            }
            Err(error) => {
                self.accounts = base;
                Err(error)
            }
        }
    }

    /// Gives the usage reading of a login to its new name, in this window and in the file the windows share, so its bars stay.
    fn rename_usage(&mut self, agent: Agent, from: &str, to: &str) -> io::Result<()> {
        if let Ok(mut slot) = self.usage.lock() {
            if let Some(cache) = slot.as_mut() {
                cache.rename(agent, from, to);
            }
        }
        let path = self.usage_path();
        let Some(mut cache) = usage_cache::load(&path) else {
            return Ok(());
        };
        if cache.rename(agent, from, to) {
            usage_cache::save(&path, &cache)?;
        }
        Ok(())
    }

    /// Keeps the accounts and the sessions of a scan, with token totals filled in.
    fn keep(&mut self, accounts: Vec<Account>, sessions: Vec<Session>) -> Vec<Session> {
        self.accounts = accounts;
        let sessions = with_tokens(&self.meter(), &self.wanted, sessions);
        self.sessions = sessions
            .iter()
            .map(|session| (session.id.clone(), session.clone()))
            .collect();
        sessions
    }

    fn meter(&self) -> Meter {
        Meter {
            measured: Arc::clone(&self.measured),
            work: Arc::clone(&self.measuring),
            fresh: Arc::clone(&self.fresh),
        }
    }

    fn usage_path(&self) -> PathBuf {
        self.home.join("cache").join("usage.json")
    }

    /// Takes the shared reading, and probes the logins in the background when it is this window's turn.
    fn read_usage_in_background(&mut self) {
        let Ok(mut reading) = self.reading.lock() else {
            return;
        };
        if *reading {
            return;
        }
        let path = self.usage_path();
        let cache = usage_cache::load(&path).unwrap_or_default();
        if !cache.entries.is_empty() {
            if let Ok(mut slot) = self.usage.lock() {
                *slot = Some(cache.clone());
            }
        }
        let accounts: Vec<Account> = self
            .accounts
            .iter()
            .filter(|account| !account.disabled)
            .cloned()
            .collect();
        let now = Utc::now().timestamp();
        let force = std::mem::take(&mut self.force_usage);
        let logins = accounts
            .iter()
            .map(|account| (account.provider, account.name.as_str()));
        if accounts.is_empty() || !cache.is_due(now, force, logins) {
            return;
        }
        let claim = UsageCache {
            claimed_until: now + usage_cache::CLAIM,
            ..cache.clone()
        };
        if usage_cache::save(&path, &claim).is_err() {
            return;
        }
        *reading = true;
        let (user_home, target, flag) = (
            self.user_home.clone(),
            Arc::clone(&self.usage),
            Arc::clone(&self.reading),
        );
        std::thread::spawn(move || {
            let fresh: Vec<(&Account, Vec<QuotaRow>)> = accounts
                .iter()
                .map(|account| (account, account_quota_rows(account, &user_home)))
                .collect();
            let now = Utc::now().timestamp();
            let stored = usage_cache::load(&path).unwrap_or(cache);
            let rate_limited = fresh.iter().any(|(_, rows)| {
                rows.iter()
                    .any(|row| row.failure == Some(FailureKind::RateLimited))
            });
            let backoff = usage_cache::next_backoff(stored.backoff, rate_limited);
            let next = UsageCache {
                next_at: now + backoff,
                backoff,
                claimed_until: 0,
                entries: usage_cache::after_probe(
                    fresh
                        .into_iter()
                        .map(|(account, rows)| {
                            let old = stored.entry(account.provider, &account.name);
                            usage_cache::merge(account.provider, &account.name, rows, old, now)
                        })
                        .collect(),
                    &stored.entries,
                    now,
                ),
            };
            let _ = usage_cache::save(&path, &next);
            if let Ok(mut slot) = target.lock() {
                *slot = Some(next);
            }
            if let Ok(mut reading) = flag.lock() {
                *reading = false;
            }
        });
    }
}

/// The usage line of one login from the shared reading; a kept reading says when it was read and why it was kept.
fn usage_from(account: &Account, entry: &usage_cache::Entry) -> Usage {
    let mut usage = usage_of(account, &entry.rows);
    if let Some(kind) = entry.kept_over {
        let why = match kind {
            FailureKind::RateLimited => "rate limited",
            _ => "no answer",
        };
        let at = chrono::Local
            .timestamp_opt(entry.read_at, 0)
            .single()
            .map_or_else(String::new, |at| at.format("%H:%M").to_string());
        usage.note = Some(format!("read {at} · {why}"));
    }
    usage
}

/// The session folders of every account; the machine login follows the store overrides.
fn roots_of(accounts: &[Account], user_home: &Path) -> Vec<SessionRoot> {
    let mut roots: Vec<SessionRoot> = Vec::new();
    for account in accounts {
        let configured = ceiba_core::ScanConfig::from_env();
        let dir = match (account.is_inherited(), account.provider) {
            (true, Agent::Claude) => configured.claude_dir,
            (true, Agent::Codex) => configured.codex_dir,
            (false, _) => session_root(account, user_home),
        };
        let root = SessionRoot {
            agent: account.provider,
            dir,
        };
        if !roots.contains(&root) {
            roots.push(root);
        }
    }
    roots
}

/// Accounts show grouped by CLI, Claude first, each group in the saved order.
fn cli_order(agent: Agent) -> u8 {
    match agent {
        Agent::Claude => 0,
        Agent::Codex => 1,
    }
}

/// Fills token totals from what was measured; returns the wanted sessions that were never measured or grew since.
fn fill_tokens(
    measured: &HashMap<PathBuf, Measured>,
    wanted: &HashSet<PathBuf>,
    sessions: &mut [Session],
    size: impl Fn(&Session) -> u64,
) -> Vec<Session> {
    let mut stale = Vec::new();
    for session in sessions.iter_mut() {
        match measured.get(&session.file) {
            Some((len, tokens, context, _)) if *len == size(session) => {
                session.tokens = *tokens;
                session.context_pct = session.context_pct.or(*context);
            }
            Some((_, tokens, _, _)) => {
                session.tokens = *tokens;
                if wanted.contains(&session.file) {
                    stale.push(session.clone());
                }
            }
            None if wanted.contains(&session.file) => stale.push(session.clone()),
            None => {}
        }
    }
    stale
}

/// The measure thread: one runs at a time, requests that come meanwhile wait in its queue.
#[derive(Default)]
struct Work {
    busy: bool,
    queue: Vec<Session>,
}

/// What the measure thread shares with the screen.
#[derive(Clone)]
struct Meter {
    measured: Arc<Mutex<HashMap<PathBuf, Measured>>>,
    work: Arc<Mutex<Work>>,
    fresh: Arc<AtomicBool>,
}

/// Fills token totals from what was measured, and measures the wanted sessions whose transcript changed.
fn with_tokens(
    meter: &Meter,
    wanted: &HashSet<PathBuf>,
    mut sessions: Vec<Session>,
) -> Vec<Session> {
    let measured_slot = &meter.measured;
    let size = |session: &Session| {
        std::fs::metadata(&session.file)
            .map(|meta| meta.len())
            .unwrap_or(0)
    };
    let stale = match measured_slot.lock() {
        Ok(measured) => fill_tokens(&measured, wanted, &mut sessions, size),
        Err(_) => Vec::new(),
    };
    let Ok(mut work) = meter.work.lock() else {
        return sessions;
    };
    if stale.is_empty() {
        return sessions;
    }
    if work.busy {
        for session in stale {
            if !work.queue.iter().any(|queued| queued.file == session.file) {
                work.queue.push(session);
            }
        }
        return sessions;
    }
    work.busy = true;
    let meter = meter.clone();
    std::thread::spawn(move || {
        let mut batch = stale;
        loop {
            for session in batch {
                measure_one(&meter, &session);
            }
            meter.fresh.store(true, Ordering::SeqCst);
            let Ok(mut work) = meter.work.lock() else {
                return;
            };
            if work.queue.is_empty() {
                work.busy = false;
                return;
            }
            batch = std::mem::take(&mut work.queue);
        }
    });
    sessions
}

fn measure_one(meter: &Meter, session: &Session) {
    let len = std::fs::metadata(&session.file)
        .map(|meta| meta.len())
        .unwrap_or(0);
    let Ok(snapshot) = ceiba_agents::sessions::measure_usage(session) else {
        return;
    };
    let model = ceiba_agents::sessions::model_in_use(session).ok().flatten();
    if let Ok(mut measured) = meter.measured.lock() {
        let model = model.or_else(|| {
            measured
                .get(&session.file)
                .and_then(|entry| entry.3.clone())
        });
        measured.insert(
            session.file.clone(),
            (len, snapshot.tokens, snapshot.context_pct, model),
        );
    }
}

/// Reads every account's sessions from the catalog; this is the slow part of a scan.
fn scan_now(home: &Path, user_home: &Path) -> (Vec<Account>, Vec<Session>) {
    let accounts = load_accounts(home);
    let state = State::load();
    let snapshot = ceiba_agents::sessions::catalog(
        &Scope::Global,
        &roots_of(&accounts, user_home),
        &state,
        &HashSet::new(),
        &catalog::default_catalog_path(),
        Utc::now(),
    );
    let sessions = match snapshot {
        Ok(snapshot) => snapshot
            .active
            .into_iter()
            .chain(snapshot.archive)
            .collect(),
        Err(_) => Vec::new(),
    };
    (accounts, sessions)
}

/// One usage line from the quota rows of an account.
pub fn usage_of(account: &Account, rows: &[QuotaRow]) -> Usage {
    let mut usage = Usage {
        agent: Some(account.provider),
        account: account.name.clone(),
        ..Usage::default()
    };
    for row in rows {
        let label = row.label.to_lowercase();
        if usage.plan.is_empty() {
            usage.plan = row
                .plan
                .clone()
                .unwrap_or_default()
                .trim_start_matches("claude_")
                .to_string();
        }
        if let Some(kind) = row.failure {
            usage.missing = Some(row.detail.clone());
            usage.missing_color = Some(match kind {
                FailureKind::RateLimited | FailureKind::Temporary => super::theme::YELLOW,
                FailureKind::SignIn => super::theme::RED,
                _ => super::theme::DIM,
            });
            continue;
        }
        // A refused login has used its limit, whatever the provider reports as the percent.
        let used = if row.blocked {
            usage.blocked = true;
            Some(row.used_percent.unwrap_or(100.0).max(100.0))
        } else {
            row.used_percent
        };
        let resets = row.resets.clone().unwrap_or_default();
        if label.contains("5h") || label.contains("session") {
            usage.five_hour = used;
            usage.five_hour_resets = resets;
            usage.five_hour_reset_at = row.resets_at;
        } else if label.contains("week") || label.split_whitespace().any(|word| word == "wk") {
            usage.week = used;
            usage.week_resets = resets;
            usage.week_reset_at = row.resets_at;
        } else if let Some(percent) = row.used_percent.filter(|_| label.contains("credit")) {
            usage.plan = format!("credits {percent:.0}%");
        }
    }
    if usage.five_hour.is_none()
        && usage.week.is_none()
        && usage.missing.is_none()
        && !usage.plan.starts_with("credits")
    {
        usage.missing = Some(
            if usage.blocked {
                "blocked"
            } else {
                "no usage reported"
            }
            .to_string(),
        );
        if usage.blocked {
            usage.missing_color = Some(super::theme::RED);
        }
    } else if usage.five_hour.is_some() || usage.week.is_some() {
        usage.missing = None;
    }
    usage
}

impl Sources for DiskSources {
    fn sessions(&mut self) -> Vec<Session> {
        let (accounts, sessions) = scan_now(&self.home, &self.user_home);
        self.keep(accounts, sessions)
    }

    fn scan_in_background(&mut self) -> bool {
        let Ok(mut running) = self.scanning.lock() else {
            return false;
        };
        if *running {
            return true;
        }
        *running = true;
        let (home, user_home) = (self.home.clone(), self.user_home.clone());
        let (slot, flag) = (Arc::clone(&self.scanned), Arc::clone(&self.scanning));
        std::thread::spawn(move || {
            let found = scan_now(&home, &user_home);
            if let Ok(mut slot) = slot.lock() {
                *slot = Some(found);
            }
            if let Ok(mut running) = flag.lock() {
                *running = false;
            }
        });
        true
    }

    fn measure(&mut self, files: Vec<PathBuf>) {
        let asked: HashSet<PathBuf> = files.into_iter().collect();
        self.wanted.extend(asked.iter().cloned());
        let sessions: Vec<Session> = self
            .sessions
            .values()
            .filter(|session| asked.contains(&session.file))
            .cloned()
            .collect();
        with_tokens(&self.meter(), &self.wanted, sessions);
    }

    fn take_measured(&mut self, sessions: &mut [Session]) -> bool {
        if !self.fresh.swap(false, Ordering::SeqCst) {
            return false;
        }
        let size = |session: &Session| {
            std::fs::metadata(&session.file)
                .map(|meta| meta.len())
                .unwrap_or(0)
        };
        if let Ok(measured) = self.measured.lock() {
            fill_tokens(&measured, &HashSet::new(), sessions, size);
            for session in sessions.iter() {
                if let Some(kept) = self.sessions.get_mut(&session.id) {
                    kept.tokens = session.tokens;
                    kept.context_pct = session.context_pct;
                }
            }
        }
        true
    }

    fn is_measured(&self, session: &Session) -> bool {
        self.measured
            .lock()
            .is_ok_and(|measured| measured.contains_key(&session.file))
    }

    fn model_of(&self, session: &Session) -> Option<ModelInUse> {
        self.measured
            .lock()
            .ok()?
            .get(&session.file)
            .and_then(|entry| entry.3.clone())
    }

    fn poll_sessions(&mut self) -> Option<Vec<Session>> {
        let (accounts, sessions) = self.scanned.lock().ok()?.take()?;
        Some(self.keep(accounts, sessions))
    }

    fn refresh_usage(&mut self) -> String {
        let cache = usage_cache::load(&self.usage_path()).unwrap_or_default();
        let now = Utc::now().timestamp();
        if cache.backing_off() && now < cache.next_at {
            let at = chrono::Local
                .timestamp_opt(cache.next_at, 0)
                .single()
                .map_or_else(String::new, |at| at.format("%H:%M").to_string());
            return format!("The usage API asked to slow down. Ceiba reads again at {at}.");
        }
        self.force_usage = true;
        "Usage is read again in the background.".to_string()
    }

    fn usage(&mut self) -> Vec<Usage> {
        self.read_usage_in_background();
        let cache = self.usage.lock().ok().and_then(|slot| slot.clone());
        let mut rows: Vec<Usage> = self
            .accounts
            .iter()
            .filter(|account| !account.disabled)
            .map(|account| {
                match cache
                    .as_ref()
                    .and_then(|cache| cache.entry(account.provider, &account.name))
                {
                    Some(entry) => usage_from(account, entry),
                    None => Usage {
                        agent: Some(account.provider),
                        account: account.name.clone(),
                        missing: Some("reading usage…".to_string()),
                        ..Usage::default()
                    },
                }
            })
            .collect();
        rows.sort_by_key(|usage| usage.agent.map(cli_order));
        rows
    }

    fn account_of(&self, session: &Session) -> String {
        owner_of(
            &self.accounts,
            session.agent,
            &session.file,
            &self.user_home,
        )
        .name
    }

    fn accounts(&self, agent: Agent) -> Vec<String> {
        let mut usable: Vec<&Account> = self
            .accounts
            .iter()
            .filter(|account| account.provider == agent && !account.disabled)
            .collect();
        usable.sort_by_key(|account| account.role != Role::Primary);
        usable
            .into_iter()
            .map(|account| account.name.clone())
            .collect()
    }

    fn permissions(&self, agent: Agent) -> Vec<String> {
        permission_choices(agent)
            .iter()
            .map(|choice| choice.name.to_string())
            .collect()
    }

    fn command(&mut self, request: &LaunchRequest) -> io::Result<Command> {
        let account = self
            .account(request.agent, &request.account)
            .cloned()
            .ok_or_else(|| {
                io::Error::other(format!(
                    "no {} account named `{}`",
                    request.agent.as_str(),
                    request.account
                ))
            })?;
        let choice = permission(request.agent, &request.permission)
            .unwrap_or_else(|| launch::default_permission(request.agent));
        let (attach, warning) = attach_rules(
            request.agent,
            &self.packs,
            &self.home,
            &self.binary,
            request.pane.clone(),
            request.resume.clone(),
        )?;
        self.rules_warning = warning;
        let mut command = match &request.resume {
            Some(id) => {
                let session = self
                    .sessions
                    .get(id)
                    .ok_or_else(|| io::Error::other(format!("the session {id} is not on disk")))?;
                launch::resume(session, &account, &choice, Some(&attach))
            }
            None => launch::new_session(request.cwd.clone(), &account, &choice, Some(&attach)),
        }
        .map_err(|error| io::Error::other(format!("{error:?}")))?;
        if let Some(prompt) = &request.prompt {
            command.args.push(prompt.clone());
        }
        if let Some(finish) = &request.finish {
            command
                .env
                .set
                .push(("CEIBA_FINISH".to_string(), finish.clone()));
        }
        if let Some((tries, seconds)) = request.keep {
            command
                .env
                .set
                .push(("CEIBA_KEEP_GOING".to_string(), format!("{tries}:{seconds}")));
        }
        if let Some(verifies) = &request.verifies {
            command
                .env
                .set
                .push(("CEIBA_VERIFIES".to_string(), verifies.clone()));
        }
        Ok(command)
    }

    fn take_rules_warning(&mut self) -> Option<String> {
        self.rules_warning.take()
    }

    fn rules_summary(&self) -> String {
        self.summary.clone()
    }

    fn packs(&self) -> Vec<(String, String)> {
        self.pack_list.clone()
    }

    fn guard_names(&self) -> Vec<String> {
        self.guard_names.clone()
    }

    fn rules_stamp(&self) -> Option<String> {
        Some(crate::pointer::stamp(&self.home, &self.packs))
    }

    fn rules_now(&self) -> Option<String> {
        let rules = rules_for(&self.packs).ok()?;
        ceiba_rules::snapshot::hash(&rules).ok()
    }

    fn binary_replaced(&self) -> bool {
        self.binary_seen.is_some() && file_seen(&self.binary) != self.binary_seen
    }

    fn flows(&self) -> Option<ceiba_rules::flow::FlowSet> {
        let rules = rules_for(&self.packs).ok()?;
        Some(ceiba_rules::snapshot::flow_set(
            &rules,
            &self.home.join("cache").join("rules"),
        ))
    }

    fn account_rows(&self) -> Vec<AccountRow> {
        let mut accounts: Vec<&Account> = self.accounts.iter().collect();
        accounts.sort_by_key(|account| cli_order(account.provider));
        accounts
            .into_iter()
            .map(|account| AccountRow {
                agent: account.provider,
                name: account.name.clone(),
                home: session_root(account, &self.user_home)
                    .parent()
                    .map(|home| home.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                machine_login: account.is_inherited(),
                disabled: account.disabled,
                primary: account.role == Role::Primary,
                bound: account.identity_fingerprint().map(str::to_string),
            })
            .collect()
    }

    fn change_account(
        &mut self,
        agent: Agent,
        name: &str,
        change: AccountChange,
    ) -> io::Result<String> {
        let Some(index) = self
            .accounts
            .iter()
            .position(|account| account.provider == agent && account.name == name)
        else {
            return Err(io::Error::other(format!(
                "no {} login named `{name}`",
                agent.as_str()
            )));
        };
        let base = self.accounts.clone();
        let renamed = match &change {
            AccountChange::Rename(new) => Some(new.trim().to_string()),
            _ => None,
        };
        let mut message = match change {
            AccountChange::Rename(new) => {
                let new = new.trim().to_string();
                check_account_name(&new).map_err(|error| io::Error::other(error.to_string()))?;
                if self
                    .accounts
                    .iter()
                    .any(|account| account.provider == agent && account.name == new)
                {
                    return Err(io::Error::other(format!(
                        "a {} login named `{new}` is there already",
                        agent.as_str()
                    )));
                }
                self.accounts[index].name.clone_from(&new);
                format!("Renamed `{name}` to `{new}`. Its folder stays where it is.")
            }
            AccountChange::MakePrimary => {
                if self.accounts[index].disabled {
                    return Err(io::Error::other(
                        "this login is off; turn it on with d first",
                    ));
                }
                for (other, account) in self.accounts.iter_mut().enumerate() {
                    if account.provider == agent {
                        account.role = if other == index {
                            Role::Primary
                        } else {
                            Role::Fallback
                        };
                    }
                }
                format!("New {} sessions start on `{name}`.", agent.as_str())
            }
            AccountChange::ToggleDisabled => {
                let account = &mut self.accounts[index];
                account.disabled = !account.disabled;
                if account.disabled {
                    format!("`{name}` is off. New sessions do not use it.")
                } else {
                    format!("`{name}` is on again.")
                }
            }
            AccountChange::Bind(fingerprint) => {
                self.accounts[index].set_identity_fingerprint(Some(fingerprint));
                format!("`{name}` is bound to the login it holds now.")
            }
        };
        self.save_edit(base)?;
        if let Some(new) = renamed {
            if let Err(error) = self.rename_usage(agent, name, &new) {
                let _ = write!(message, " Its usage reading could not follow: {error}.");
            }
        }
        Ok(message)
    }

    fn check_login(&mut self, agent: Agent, name: &str) {
        let Some(account) = self.account(agent, name).cloned() else {
            return;
        };
        let (slot, user_home) = (Arc::clone(&self.login_check), self.user_home.clone());
        std::thread::spawn(move || {
            let found = match agent {
                Agent::Claude => {
                    ceiba_agents::claude::auth::claude_account_for(&account, &user_home)
                }
                Agent::Codex => {
                    let home = session_root(&account, &user_home)
                        .parent()
                        .map(Path::to_path_buf)
                        .unwrap_or_default();
                    ceiba_agents::codex::auth::codex_account_in(&home)
                }
            };
            let result = found
                .map(|identity| (identity.fingerprint, identity.plan))
                .map_err(|error| error.to_string());
            if let Ok(mut slot) = slot.lock() {
                *slot = Some(LoginCheck {
                    agent,
                    name: account.name.clone(),
                    result,
                });
            }
        });
    }

    fn poll_login_check(&mut self) -> Option<LoginCheck> {
        self.login_check.lock().ok()?.take()
    }

    fn pulls(&mut self, folder: Option<&Path>) -> Option<Vec<super::pulls::PullRow>> {
        self.pull_reader.poll(folder, &self.home)
    }

    fn add_account(&mut self, agent: Agent, name: &str) -> io::Result<String> {
        let base = self.accounts.clone();
        let account = match name {
            "" => reserve_fresh_account(&self.home, agent, &self.accounts)?,
            name => reserve_named_account(&self.home, agent, name, &self.accounts)?,
        };
        if agent == Agent::Codex {
            ceiba_agents::codex::launch::prepare_config(&account.slot_path(), &self.user_home)?;
        }
        let name = account.name.clone();
        self.accounts.push(account);
        self.save_edit(base)?;
        Ok(name)
    }

    fn forget_account(&mut self, agent: Agent, name: &str) -> io::Result<PathBuf> {
        let base = self.accounts.clone();
        let folder = forget_account(&mut self.accounts, agent, name)
            .map_err(|error| io::Error::other(format!("{error:?}")))?;
        self.save_edit(base)?;
        Ok(folder)
    }

    fn login_command(
        &mut self,
        agent: Agent,
        account: &str,
        cwd: &Path,
        pane: &str,
    ) -> io::Result<Command> {
        let account = self.account(agent, account).cloned().ok_or_else(|| {
            io::Error::other(format!("no {} account named `{account}`", agent.as_str()))
        })?;
        let (attach, _) = attach_rules(
            agent,
            &self.packs,
            &self.home,
            &self.binary,
            pane.to_string(),
            None,
        )?;
        launch::login_then_start(
            cwd.to_path_buf(),
            &account,
            &launch::default_permission(agent),
            Some(&attach),
        )
        .map_err(|error| io::Error::other(format!("{error:?}")))
    }
}

/// The folder the list shows first: the working folder, or every folder when it is the home folder.
pub fn start_folder(cwd: &Path) -> Option<PathBuf> {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    (cwd != home && cwd != Path::new("/")).then(|| cwd.to_path_buf())
}

/// The size and change time of `file`, to tell when another binary took its place.
fn file_seen(file: &Path) -> Option<(u64, std::time::SystemTime)> {
    let meta = std::fs::metadata(file).ok()?;
    Some((meta.len(), meta.modified().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ceiba_core::accounts::Slot;

    fn account(agent: Agent, name: &str) -> Account {
        Account {
            provider: agent,
            name: name.to_string(),
            slot: Slot::Inherited,
            role: Role::default(),
            disabled: false,
            codex_identity: None,
            claude_identity: None,
            claude_workspace: None,
            claude_plan: None,
        }
    }

    fn row(label: &str, used: Option<f64>) -> QuotaRow {
        QuotaRow {
            label: label.to_string(),
            used_percent: used,
            resets: Some("in 2h".to_string()),
            plan: Some("claude_team".to_string()),
            ..QuotaRow::default()
        }
    }

    #[test]
    fn quota_rows_become_one_usage_line() {
        let usage = usage_of(
            &account(Agent::Claude, "work"),
            &[
                row("claude 5h", Some(62.0)),
                row("claude weekly", Some(31.0)),
            ],
        );
        assert_eq!(
            (usage.five_hour, usage.week, usage.missing.clone()),
            (Some(62.0), Some(31.0), None)
        );
        assert_eq!(
            (usage.plan.as_str(), usage.five_hour_resets.as_str()),
            ("team", "in 2h")
        );
        let mut failed = row("codex 5h", None);
        failed.failure = Some(ceiba_agents::limits::FailureKind::SignIn);
        failed.detail = "signed out".to_string();
        let usage = usage_of(&account(Agent::Codex, "work"), &[failed]);
        assert_eq!(usage.missing.as_deref(), Some("signed out"));
        assert_eq!(
            usage_of(&account(Agent::Codex, "x"), &[])
                .missing
                .as_deref(),
            Some("no usage reported")
        );
        let short = usage_of(
            &account(Agent::Claude, "personal"),
            &[row("claude wk", Some(9.0))],
        );
        assert_eq!(
            (short.five_hour, short.week, short.missing),
            (None, Some(9.0), None)
        );
        let credits = usage_of(
            &account(Agent::Codex, "team"),
            &[row("codex credits", Some(40.0))],
        );
        assert_eq!(
            (credits.plan.as_str(), credits.missing.clone()),
            ("credits 40%", None)
        );
    }

    #[test]
    fn a_blocked_login_shows_a_full_bar_and_a_failure_has_a_color() {
        let mut spent = row("codex weekly", Some(97.0));
        spent.blocked = true;
        let usage = usage_of(&account(Agent::Codex, "work"), &[spent]);
        assert_eq!(
            (usage.week, usage.blocked, usage.missing),
            (Some(100.0), true, None)
        );
        let mut bare = row("codex", None);
        bare.blocked = true;
        let usage = usage_of(&account(Agent::Codex, "work"), &[bare]);
        assert_eq!(usage.missing.as_deref(), Some("blocked"));
        assert_eq!(usage.missing_color, Some(super::super::theme::RED));
        let mut limited = row("claude 5h", None);
        limited.failure = Some(ceiba_agents::limits::FailureKind::RateLimited);
        let usage = usage_of(&account(Agent::Claude, "work"), &[limited]);
        assert_eq!(usage.missing_color, Some(super::super::theme::YELLOW));
    }

    #[test]
    fn the_home_folder_shows_every_folder() {
        let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
        assert_eq!(start_folder(&home), None);
        assert_eq!(start_folder(Path::new("/")), None);
        assert_eq!(
            start_folder(Path::new("/w/shop")),
            Some(PathBuf::from("/w/shop"))
        );
    }

    #[test]
    fn accounts_and_usage_rows_are_grouped_by_cli() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut sources = DiskSources::new(
            dir.path().join("data"),
            PathBuf::from("/bin/ceiba"),
            vec![dir.path().join("no-pack")],
        );
        sources.user_home = dir.path().join("user");
        for (agent, name) in [
            (Agent::Codex, "a"),
            (Agent::Claude, "b"),
            (Agent::Codex, "c"),
            (Agent::Claude, "d"),
        ] {
            sources.add_account(agent, name).expect(name);
        }
        let order = |rows: Vec<(Agent, String)>| {
            rows.into_iter()
                .map(|(agent, name)| format!("{} {name}", agent.as_str()))
                .collect::<Vec<_>>()
        };
        let accounts = order(
            sources
                .account_rows()
                .into_iter()
                .map(|row| (row.agent, row.name))
                .collect(),
        );
        let usage = order(
            sources
                .usage()
                .into_iter()
                .filter_map(|row| row.agent.map(|agent| (agent, row.account)))
                .collect(),
        );
        assert_eq!(
            accounts,
            [
                "claude default",
                "claude b",
                "claude d",
                "codex default",
                "codex a",
                "codex c"
            ]
        );
        assert_eq!(usage, accounts);
    }

    #[test]
    fn a_change_in_one_window_keeps_the_login_another_window_added() {
        let dir = tempfile::tempdir().expect("temp dir");
        let data = dir.path().join("data");
        let window = || {
            let mut sources = DiskSources::new(
                data.clone(),
                PathBuf::from("/bin/ceiba"),
                vec![dir.path().join("no-pack")],
            );
            sources.user_home = dir.path().join("user");
            sources
        };
        let (mut a, mut b) = (window(), window());
        let claude = |data: &Path| -> Vec<(String, bool)> {
            load_accounts(data)
                .into_iter()
                .filter(|account| account.provider == Agent::Claude)
                .map(|account| (account.name, account.disabled))
                .collect()
        };
        a.add_account(Agent::Claude, "extra")
            .expect("window A adds");
        b.change_account(Agent::Claude, "default", AccountChange::ToggleDisabled)
            .expect("window B turns another login off");
        assert_eq!(
            claude(&data),
            [("default".to_string(), true), ("extra".to_string(), false)]
        );
        assert!(
            b.account_rows().iter().any(|row| row.name == "extra"),
            "window B knows the login after its own save"
        );
        b.add_account(Agent::Claude, "third")
            .expect("window B adds");
        a.forget_account(Agent::Claude, "extra")
            .expect("window A forgets its own");
        assert_eq!(
            claude(&data),
            [("default".to_string(), true), ("third".to_string(), false)]
        );
        b.add_account(Agent::Claude, "fourth")
            .expect("window B adds");
        a.change_account(
            Agent::Claude,
            "default",
            AccountChange::Rename("fourth".to_string()),
        )
        .expect_err("a name that only the other window knows is taken");
        assert_eq!(
            claude(&data),
            [
                ("default".to_string(), true),
                ("third".to_string(), false),
                ("fourth".to_string(), false)
            ]
        );
        assert!(
            a.account_rows().iter().any(|row| row.name == "default"),
            "the edit that was not saved is taken back"
        );
    }

    #[test]
    fn the_usage_reading_of_a_login_follows_its_new_name_in_the_shared_file() {
        let dir = tempfile::tempdir().expect("temp dir");
        let data = dir.path().join("data");
        let mut sources = DiskSources::new(
            data,
            PathBuf::from("/bin/ceiba"),
            vec![dir.path().join("no-pack")],
        );
        sources.user_home = dir.path().join("user");
        sources.add_account(Agent::Claude, "day").expect("day");
        let reading = usage_cache::merge(Agent::Claude, "day", Vec::new(), None, 100);
        let cache = UsageCache {
            entries: vec![reading],
            ..UsageCache::default()
        };
        usage_cache::save(&sources.usage_path(), &cache).expect("the shared reading");
        sources
            .change_account(
                Agent::Claude,
                "day",
                AccountChange::Rename("noon".to_string()),
            )
            .expect("rename");
        let shared = usage_cache::load(&sources.usage_path()).expect("the shared reading");
        assert!(shared.entry(Agent::Claude, "noon").is_some());
        assert!(shared.entry(Agent::Claude, "day").is_none());
    }

    #[test]
    fn account_changes_are_saved_and_the_primary_login_comes_first() {
        let dir = tempfile::tempdir().expect("temp dir");
        let data = dir.path().join("data");
        let mut sources = DiskSources::new(
            data.clone(),
            PathBuf::from("/bin/ceiba"),
            vec![dir.path().join("no-pack")],
        );
        sources.user_home = dir.path().join("user");
        sources.add_account(Agent::Claude, "day").expect("day");
        sources.add_account(Agent::Claude, "night").expect("night");
        let first = |sources: &DiskSources| sources.accounts(Agent::Claude).first().cloned();
        sources
            .change_account(Agent::Claude, "night", AccountChange::MakePrimary)
            .expect("primary");
        assert_eq!(first(&sources).as_deref(), Some("night"));
        sources
            .change_account(
                Agent::Claude,
                "day",
                AccountChange::Rename("noon".to_string()),
            )
            .expect("rename");
        let taken = sources.change_account(
            Agent::Claude,
            "noon",
            AccountChange::Rename("night".to_string()),
        );
        assert!(taken.is_err());
        sources
            .change_account(Agent::Claude, "night", AccountChange::ToggleDisabled)
            .expect("off");
        assert!(sources
            .change_account(Agent::Claude, "night", AccountChange::MakePrimary)
            .is_err());
        sources
            .change_account(Agent::Claude, "noon", AccountChange::Bind("fp".to_string()))
            .expect("bind");
        let again = DiskSources::new(
            data,
            PathBuf::from("/bin/ceiba"),
            vec![dir.path().join("no-pack")],
        );
        let names: Vec<String> = again.accounts(Agent::Claude);
        assert!(
            names.contains(&"noon".to_string()) && !names.contains(&"night".to_string()),
            "{names:?}"
        );
        let noon = again
            .account_rows()
            .into_iter()
            .find(|row| row.name == "noon")
            .expect("noon");
        assert_eq!(noon.bound.as_deref(), Some("fp"));
        assert!(
            dir.path().join("data/accounts/claude/day").is_dir(),
            "the folder keeps its first name"
        );
    }

    #[test]
    fn a_new_codex_login_shares_the_main_config_and_a_registered_folder_is_left_alone() {
        let dir = tempfile::tempdir().expect("temp dir");
        let user_home = dir.path().join("user");
        std::fs::create_dir_all(user_home.join(".codex")).expect("codex folder");
        std::fs::write(user_home.join(".codex/config.toml"), "model = \"x\"\n").expect("config");
        let mut sources = DiskSources::new(
            dir.path().join("data"),
            PathBuf::from("/bin/ceiba"),
            vec![dir.path().join("no-pack")],
        );
        sources.user_home = user_home;
        let name = sources.add_account(Agent::Codex, "").expect("a new login");
        let home = sources
            .accounts
            .iter()
            .find(|account| account.name == name)
            .expect("saved")
            .slot_path();
        let config = home.join("config.toml");
        assert_eq!(
            std::fs::read_to_string(&config).expect("linked config"),
            "model = \"x\"\n"
        );
        assert!(std::fs::symlink_metadata(&config)
            .expect("meta")
            .file_type()
            .is_symlink());
    }
}

#[cfg(test)]
mod measure_tests {
    use super::*;

    fn session(id: &str) -> Session {
        Session {
            id: id.to_string(),
            agent: Agent::Claude,
            cwd: PathBuf::from("/w"),
            file: PathBuf::from(format!("/store/{id}.jsonl")),
            started_at: None,
            last_active: None,
            last_prompt_at: None,
            tokens: ceiba_core::TokenUsage::default(),
            title: id.to_string(),
            archived: false,
            is_subagent: false,
            context_pct: None,
        }
    }

    #[test]
    fn a_finished_measure_reaches_the_rows_without_waiting_for_a_scan() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut sources = DiskSources::new(
            dir.path().join("data"),
            PathBuf::from("/bin/ceiba"),
            vec![dir.path().join("no-pack")],
        );
        let mut rows = vec![session("a")];
        assert!(
            !sources.take_measured(&mut rows),
            "nothing was measured yet"
        );
        let tokens = ceiba_core::TokenUsage {
            total: 9,
            ..Default::default()
        };
        sources
            .measured
            .lock()
            .expect("lock")
            .insert(rows[0].file.clone(), (0, tokens, Some(12.0), None));
        sources.fresh.store(true, Ordering::SeqCst);
        assert!(sources.take_measured(&mut rows));
        assert_eq!((rows[0].tokens.total, rows[0].context_pct), (9, Some(12.0)));
        assert!(
            !sources.take_measured(&mut rows),
            "a result is handed over once"
        );
    }

    #[test]
    fn a_request_while_the_meter_is_busy_waits_in_its_queue() {
        let meter = Meter {
            measured: Arc::new(Mutex::new(HashMap::new())),
            work: Arc::new(Mutex::new(Work {
                busy: true,
                queue: Vec::new(),
            })),
            fresh: Arc::new(AtomicBool::new(false)),
        };
        let wanted: HashSet<PathBuf> = [session("a").file].into();
        with_tokens(&meter, &wanted, vec![session("a"), session("b")]);
        with_tokens(&meter, &wanted, vec![session("a")]);
        let work = meter.work.lock().expect("lock");
        let queued: Vec<&str> = work
            .queue
            .iter()
            .map(|session| session.id.as_str())
            .collect();
        assert_eq!(queued, ["a"], "only wanted sessions, each once");
    }

    #[test]
    fn only_wanted_transcripts_are_measured_and_a_kept_count_stays() {
        let mut sessions = vec![session("open"), session("grown"), session("other")];
        let tokens = ceiba_core::TokenUsage {
            total: 7,
            ..Default::default()
        };
        let measured: HashMap<PathBuf, Measured> = [
            (sessions[1].file.clone(), (10, tokens, None, None)),
            (sessions[2].file.clone(), (10, tokens, None, None)),
        ]
        .into();
        let wanted: HashSet<PathBuf> = [sessions[0].file.clone(), sessions[1].file.clone()].into();
        let stale = fill_tokens(&measured, &wanted, &mut sessions, |_| 20);
        let ids: Vec<&str> = stale.iter().map(|session| session.id.as_str()).collect();
        assert_eq!(ids, ["open", "grown"]);
        assert_eq!(
            sessions
                .iter()
                .map(|session| session.tokens.total)
                .collect::<Vec<_>>(),
            [0, 7, 7]
        );
    }
}
