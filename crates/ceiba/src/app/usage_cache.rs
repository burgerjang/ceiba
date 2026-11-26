//! The usage reading every Ceiba window shares: one file decides when the next probe runs, backs off on a refusal, and keeps the last good reading.

use ceiba_agents::limits::{FailureKind, QuotaRow};
use ceiba_core::Agent;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::Path;

/// How long a reading stays fresh before the next probe.
pub const EVERY: i64 = 5 * 60;
/// The longest wait after the providers refuse with a rate limit.
pub const MAX_BACKOFF: i64 = 15 * 60;
/// How long one window holds the probe before another may take it.
pub const CLAIM: i64 = 60;

/// The rows of one login and when they were read.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub agent: Agent,
    pub account: String,
    pub read_at: i64,
    pub rows: Vec<QuotaRow>,
    /// Set when these rows are an older reading kept because the probe failed; the failure it replaced.
    #[serde(default)]
    pub kept_over: Option<FailureKind>,
}

/// The shared reading.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageCache {
    /// No window probes before this time, in UNIX seconds.
    pub next_at: i64,
    /// The wait chosen after the last probe, in seconds.
    pub backoff: i64,
    /// A window is probing now; no other window starts a probe before this time.
    #[serde(default)]
    pub claimed_until: i64,
    pub entries: Vec<Entry>,
}

impl UsageCache {
    /// The entry of one login.
    pub fn entry(&self, agent: Agent, account: &str) -> Option<&Entry> {
        self.entries
            .iter()
            .find(|entry| entry.agent == agent && entry.account == account)
    }

    /// True when a window should probe now: nobody else is probing, and the wait is over, a login has no reading yet, or `force` asks for one.
    pub fn is_due<'a>(
        &self,
        now: i64,
        force: bool,
        mut logins: impl Iterator<Item = (Agent, &'a str)>,
    ) -> bool {
        now >= self.claimed_until
            && (force && !self.backing_off()
                || now >= self.next_at
                || logins.any(|(agent, account)| self.entry(agent, account).is_none()))
    }

    /// True when the last probe was refused with a rate limit.
    pub fn backing_off(&self) -> bool {
        self.backoff > EVERY
    }

    /// Gives the reading of the login `from` to the name `to`; returns true when there was one.
    pub fn rename(&mut self, agent: Agent, from: &str, to: &str) -> bool {
        self.entries
            .retain(|entry| !(entry.agent == agent && entry.account == to));
        match self
            .entries
            .iter_mut()
            .find(|entry| entry.agent == agent && entry.account == from)
        {
            Some(entry) => {
                entry.account = to.to_string();
                true
            }
            None => false,
        }
    }
}

/// The cache on disk, or `None` when it is missing or unreadable.
pub fn load(path: &Path) -> Option<UsageCache> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

/// Write the cache whole, so another window never reads half of it.
pub fn save(path: &Path, cache: &UsageCache) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temp = path.with_extension(format!("json.{}", std::process::id()));
    fs::write(&temp, serde_json::to_vec(cache)?)?;
    fs::rename(&temp, path)
}

/// The entries to save after a probe: the fresh ones, then the stored ones of logins this window did not probe.
///
/// Another window can know a login this window does not know yet, or know it by its new name. Its reading stays while it is fresh, so the two windows do not probe in turns.
pub fn after_probe(fresh: Vec<Entry>, stored: &[Entry], now: i64) -> Vec<Entry> {
    let mut entries = fresh;
    for entry in stored {
        let probed = entries
            .iter()
            .any(|kept| kept.agent == entry.agent && kept.account == entry.account);
        if !probed && now - entry.read_at < EVERY {
            entries.push(entry.clone());
        }
    }
    entries
}

/// The wait after a probe: the normal interval, or double the last wait while the providers refuse.
pub fn next_backoff(previous: i64, rate_limited: bool) -> i64 {
    if rate_limited {
        previous.max(EVERY).saturating_mul(2).min(MAX_BACKOFF)
    } else {
        EVERY
    }
}

/// The entry for a fresh probe of one login, keeping the older reading when the probe failed for a passing reason.
pub fn merge(
    agent: Agent,
    account: &str,
    fresh: Vec<QuotaRow>,
    stored: Option<&Entry>,
    now: i64,
) -> Entry {
    let failure = fresh.iter().find_map(|row| row.failure);
    let passing = matches!(
        failure,
        Some(FailureKind::RateLimited | FailureKind::Temporary)
    );
    let has_gauge = |rows: &[QuotaRow]| rows.iter().any(|row| row.used_percent.is_some());
    if passing && !has_gauge(&fresh) {
        if let Some(stored) = stored {
            let rows: Vec<QuotaRow> = stored
                .rows
                .iter()
                .cloned()
                .map(|mut row| {
                    // A window that rolled over since the reading no longer has that percent.
                    if row.resets_at.is_some_and(|at| at <= now) {
                        row.used_percent = None;
                    }
                    row
                })
                .collect();
            if has_gauge(&rows) {
                return Entry {
                    agent,
                    account: account.to_string(),
                    read_at: stored.read_at,
                    rows,
                    kept_over: failure,
                };
            }
        }
    }
    Entry {
        agent,
        account: account.to_string(),
        read_at: now,
        rows: fresh,
        kept_over: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(percent: Option<f64>, failure: Option<FailureKind>, resets_at: Option<i64>) -> QuotaRow {
        QuotaRow {
            label: "claude 5h".to_string(),
            account: "team".to_string(),
            used_percent: percent,
            resets_at,
            failure,
            ..QuotaRow::default()
        }
    }

    #[test]
    fn a_rate_limit_keeps_the_last_reading_until_its_window_rolls_over() {
        let good = merge(
            Agent::Claude,
            "team",
            vec![row(Some(4.0), None, Some(1_000))],
            None,
            100,
        );
        let refused = vec![row(None, Some(FailureKind::RateLimited), None)];
        let kept = merge(Agent::Claude, "team", refused.clone(), Some(&good), 200);
        assert_eq!(kept.read_at, 100);
        assert_eq!(kept.rows[0].used_percent, Some(4.0));
        assert_eq!(kept.kept_over, Some(FailureKind::RateLimited));
        let rolled = merge(Agent::Claude, "team", refused.clone(), Some(&good), 1_000);
        assert_eq!(rolled.rows, refused);
        assert_eq!(rolled.kept_over, None);
    }

    #[test]
    fn a_reading_follows_the_new_name_of_its_login() {
        let read = |account: &str, percent: f64| {
            merge(
                Agent::Claude,
                account,
                vec![row(Some(percent), None, Some(1_000))],
                None,
                100,
            )
        };
        let mut cache = UsageCache {
            entries: vec![read("work", 40.0), read("main", 7.0), read("side", 1.0)],
            ..UsageCache::default()
        };
        assert!(cache.rename(Agent::Claude, "work", "main"));
        let percent = |cache: &UsageCache, account: &str| {
            cache
                .entry(Agent::Claude, account)
                .map(|entry| entry.rows[0].used_percent)
        };
        assert_eq!(percent(&cache, "main"), Some(Some(40.0)));
        assert_eq!(percent(&cache, "work"), None);
        assert_eq!(percent(&cache, "side"), Some(Some(1.0)));
        assert_eq!(
            cache.entries.len(),
            2,
            "the older reading under the new name is gone"
        );
        assert!(!cache.rename(Agent::Claude, "nobody", "x"));
        assert!(!cache.rename(Agent::Codex, "main", "x"));
    }

    #[test]
    fn a_probe_keeps_the_fresh_reading_of_a_login_only_another_window_knows() {
        let read = |account: &str, at: i64| {
            merge(
                Agent::Claude,
                account,
                vec![row(Some(1.0), None, Some(9_000))],
                None,
                at,
            )
        };
        let stored = [read("default", 900), read("main", 900), read("old", 100)];
        let saved = after_probe(vec![read("default", 1_000)], &stored, 1_000);
        let names: Vec<(&str, i64)> = saved
            .iter()
            .map(|entry| (entry.account.as_str(), entry.read_at))
            .collect();
        assert_eq!(names, [("default", 1_000), ("main", 900)]);
    }

    #[test]
    fn a_sign_in_failure_is_shown_and_not_hidden_behind_an_old_reading() {
        let good = merge(
            Agent::Claude,
            "team",
            vec![row(Some(4.0), None, None)],
            None,
            100,
        );
        let signed_out = vec![row(None, Some(FailureKind::SignIn), None)];
        assert_eq!(
            merge(Agent::Claude, "team", signed_out.clone(), Some(&good), 200).rows,
            signed_out
        );
    }

    #[test]
    fn the_wait_doubles_while_refused_and_stops_at_fifteen_minutes() {
        assert_eq!(next_backoff(EVERY, false), EVERY);
        assert_eq!(next_backoff(EVERY, true), 10 * 60);
        assert_eq!(next_backoff(10 * 60, true), MAX_BACKOFF);
        assert_eq!(next_backoff(MAX_BACKOFF, true), MAX_BACKOFF);
        assert_eq!(next_backoff(MAX_BACKOFF, false), EVERY);
    }

    #[test]
    fn a_window_probes_when_the_wait_is_over_or_a_login_has_no_reading() {
        let mut cache = UsageCache {
            next_at: 500,
            backoff: EVERY,
            entries: vec![merge(
                Agent::Claude,
                "team",
                vec![row(Some(4.0), None, None)],
                None,
                100,
            )],
            ..UsageCache::default()
        };
        let team = || [(Agent::Claude, "team")].into_iter();
        assert!(!cache.is_due(400, false, team()));
        assert!(cache.is_due(500, false, team()));
        assert!(cache.is_due(400, true, team()));
        assert!(cache.is_due(
            400,
            false,
            [(Agent::Claude, "team"), (Agent::Codex, "new")].into_iter()
        ));
        cache.claimed_until = 600;
        assert!(
            !cache.is_due(500, true, team()),
            "another window is probing"
        );
        cache.claimed_until = 0;
        cache.backoff = MAX_BACKOFF;
        assert!(
            !cache.is_due(400, true, team()),
            "a refresh waits out a rate limit"
        );
    }

    #[test]
    fn the_cache_survives_a_round_trip_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache/usage.json");
        let cache = UsageCache {
            next_at: 7,
            backoff: EVERY,
            claimed_until: 0,
            entries: vec![merge(
                Agent::Claude,
                "team",
                vec![row(Some(4.0), None, None)],
                None,
                1,
            )],
        };
        save(&path, &cache).unwrap();
        assert_eq!(load(&path), Some(cache));
    }
}
