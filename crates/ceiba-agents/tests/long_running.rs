//! A rate-limited row has to show the figure it had a moment ago, not the refusal.

use ceiba_agents::limits::{merge_with_last_good, QuotaRow};
use ceiba_core::Agent;

fn row(agent: Agent, account: &str, label: &str, used: Option<f64>, detail: &str) -> QuotaRow {
    QuotaRow {
        label: label.into(),
        agent,
        account: account.into(),
        used_percent: used,
        detail: detail.into(),
        ..Default::default()
    }
}

/// Every Claude tool on the machine spends one account limit, so a refusal is ordinary and the last figure stays.
#[test]
fn a_refused_reading_shows_the_figure_it_had_before() {
    let fresh = vec![row(
        Agent::Claude,
        "default",
        "claude",
        None,
        "rate limited by the account API (HTTP 429)",
    )];
    let stored = vec![row(Agent::Claude, "default", "claude wk", Some(26.0), "")];

    let (rows, used_cache) = merge_with_last_good(&fresh, &stored);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].used_percent, Some(26.0), "{rows:?}");
    assert!(
        used_cache,
        "the footer has to say the figure is not current"
    );
}

/// A row from before accounts has no name, and then a CLI had only the login this machine came with.
#[test]
fn a_cache_from_before_accounts_speaks_for_the_login_this_machine_came_with() {
    let fresh = vec![row(Agent::Claude, "default", "claude", None, "429")];
    let stored = vec![row(Agent::Claude, "", "claude wk", Some(26.0), "")];

    let (rows, used_cache) = merge_with_last_good(&fresh, &stored);
    assert_eq!(rows[0].used_percent, Some(26.0), "{rows:?}");
    assert!(used_cache);
}

/// A named second login is a different subscription, so a nameless row never speaks for it.
#[test]
fn it_does_not_speak_for_a_named_login() {
    let fresh = vec![row(Agent::Claude, "team", "claude", None, "timed out")];
    let stored = vec![row(Agent::Claude, "", "claude wk", Some(52.0), "")];

    let (rows, used_cache) = merge_with_last_good(&fresh, &stored);
    assert_eq!(rows[0].used_percent, None, "{rows:?}");
    assert!(!used_cache);
}
