//! The account registry: several logins for one CLI, each a name and the folder that holds its login.

use crate::session::Agent;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// The CLIs that can hold more than one account.
pub const MULTI_ACCOUNT_AGENTS: [Agent; 2] = [Agent::Codex, Agent::Claude];

/// The name given to the login that already exists on this machine.
pub const DEFAULT_ACCOUNT: &str = "default";

/// Which login an account reads; credentials are never copied from one slot to another.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Slot {
    /// The login already on this machine, wherever the CLI normally keeps it.
    Inherited,
    /// A folder that holds this account's own login; it can be anywhere, also outside the data root.
    Isolated { path: PathBuf },
}

/// Whether an account is reached for first or only when the others cannot serve.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    #[default]
    Primary,
    Fallback,
}

/// One login: the CLI, a display name and the slot that holds it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub provider: Agent,
    pub name: String,
    pub slot: Slot,
    #[serde(default)]
    pub role: Role,
    #[serde(default)]
    pub disabled: bool,
    /// The Codex account fingerprint bound to this account; missing means the login is not verified yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex_identity: Option<String>,
    /// The Claude account fingerprint bound to this account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_identity: Option<String>,
    /// The organization UUID of the login bound as `claude_identity`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_workspace: Option<String>,
    /// The organization type of that login as the provider reports it, such as `claude_team`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_plan: Option<String>,
}

/// Why an account cannot be added, registered or forgotten.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccountError {
    /// The name would have to become a directory name and cannot.
    BadName(String),
    /// Two accounts of one CLI claimed the same name.
    Duplicate(String),
    /// The folder is not an absolute path to an existing directory.
    BadHome(PathBuf),
    /// The folder is already the home of the named account.
    HomeTaken { home: PathBuf, account: String },
    /// The login already on this machine is always listed.
    Inherited,
    /// No account of this name is registered for the CLI.
    Unknown(String),
}

impl std::fmt::Display for AccountError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AccountError::BadName(name) => write!(
                f,
                "`{name}` cannot be an account name: use 1 to 40 characters with no space at either end"
            ),
            AccountError::Duplicate(name) => write!(f, "an account named `{name}` already exists"),
            AccountError::BadHome(home) => write!(
                f,
                "{} cannot be an account home: give the full path of an existing folder",
                home.display()
            ),
            AccountError::HomeTaken { home, account } => write!(
                f,
                "{} is already the home of the account `{account}`",
                home.display()
            ),
            AccountError::Inherited => write!(
                f,
                "the login already on this machine is always listed and cannot be forgotten"
            ),
            AccountError::Unknown(name) => write!(f, "no account named `{name}` is registered"),
        }
    }
}

impl std::error::Error for AccountError {}

/// Accept a name a person reads: 1 to 40 characters, no control character, no space at either end; the folder gets its own safe name.
fn check_name(name: &str) -> Result<(), AccountError> {
    let ok = !name.is_empty()
        && name.chars().count() <= 40
        && name.trim() == name
        && !name.chars().any(char::is_control);
    if ok {
        Ok(())
    } else {
        Err(AccountError::BadName(name.to_string()))
    }
}

/// Accept a name for an account, or say why it cannot be one.
pub fn check_account_name(name: &str) -> Result<(), AccountError> {
    check_name(name)
}

/// The folder an account of this name gets when Ceiba creates its home.
pub fn slot_dir(root: &Path, provider: Agent, name: &str) -> PathBuf {
    accounts_dir(root, provider).join(folder_name(name))
}

/// One safe folder name for an account name: letters, digits, `-` and `_` stay, every other run of characters becomes one `-`.
pub fn folder_name(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() || c == '_' {
            out.push(c);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let out = out.trim_matches('-').to_string();
    if out.is_empty() {
        "login".to_string()
    } else {
        out
    }
}

/// Where the account homes that Ceiba creates live: `<data root>/accounts/<cli>/`.
pub fn accounts_dir(root: &Path, provider: Agent) -> PathBuf {
    root.join("accounts").join(provider.as_str())
}

/// The file that lists every account: `<data root>/accounts.json`.
pub fn accounts_path(root: &Path) -> PathBuf {
    root.join("accounts.json")
}

/// Makes the home of a new login called `name`; a name or a folder that is taken is refused.
pub fn reserve_named_account(
    root: &Path,
    provider: Agent,
    name: &str,
    registered: &[Account],
) -> std::io::Result<Account> {
    let account = Account::isolated(root, provider, name)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
    let path = account.slot_path();
    if registered.iter().any(|existing| {
        (existing.provider == provider && existing.name == name) || existing.slot_path() == path
    }) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!(
                "a {} login named `{name}` is there already",
                provider.as_str()
            ),
        ));
    }
    crate::private::create_dir_private(&accounts_dir(root, provider))?;
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(crate::private::DIR_MODE);
    }
    builder.create(&path).map_err(|e| match e.kind() {
        std::io::ErrorKind::AlreadyExists => std::io::Error::new(
            e.kind(),
            format!("the folder {} is there already", path.display()),
        ),
        _ => e,
    })?;
    Ok(account)
}

/// Reserve a new, empty home under the data root; no registered name, registered folder or occupied path is reused.
pub fn reserve_fresh_account(
    root: &Path,
    provider: Agent,
    registered: &[Account],
) -> std::io::Result<Account> {
    crate::private::create_dir_private(&accounts_dir(root, provider))?;
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(crate::private::DIR_MODE);
    }
    for n in 2..=u64::MAX {
        let name = format!("{}-{n}", provider.as_str());
        let account = Account::isolated(root, provider, &name)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
        let path = account.slot_path();
        if registered.iter().any(|existing| {
            (existing.provider == provider && existing.name == name) || existing.slot_path() == path
        }) {
            continue;
        }
        // The create is exclusive, so two callers and a file, folder or link already there never share a home.
        match builder.create(&path) {
            Ok(()) => return Ok(account),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "no fresh account home is available",
    ))
}

/// Register a folder that already exists as an account; nothing is created, moved or copied.
pub fn register_existing(
    registered: &[Account],
    provider: Agent,
    name: &str,
    home: &Path,
) -> Result<Account, AccountError> {
    let account = Account::registered(provider, name, home)?;
    if !home.is_dir() {
        return Err(AccountError::BadHome(home.to_path_buf()));
    }
    if registered
        .iter()
        .any(|existing| existing.provider == provider && existing.name == name)
    {
        return Err(AccountError::Duplicate(name.to_string()));
    }
    if let Some(holder) = registered
        .iter()
        .find(|existing| !existing.is_inherited() && same_folder(&existing.slot_path(), home))
    {
        return Err(AccountError::HomeTaken {
            home: home.to_path_buf(),
            account: holder.name.clone(),
        });
    }
    Ok(account)
}

/// True when two paths name one folder, also through another spelling or a link.
pub fn same_folder(a: &Path, b: &Path) -> bool {
    a == b || matches!((a.canonicalize(), b.canonicalize()), (Ok(x), Ok(y)) if x == y)
}

/// Take an account out of the list and return its folder; the folder and everything in it stay on disk.
pub fn forget_account(
    accounts: &mut Vec<Account>,
    provider: Agent,
    name: &str,
) -> Result<PathBuf, AccountError> {
    let at = accounts
        .iter()
        .position(|account| account.provider == provider && account.name == name)
        .ok_or_else(|| AccountError::Unknown(name.to_string()))?;
    if accounts[at].is_inherited() {
        return Err(AccountError::Inherited);
    }
    Ok(accounts.remove(at).slot_path())
}

impl Account {
    /// The login already on this machine.
    pub fn inherited(provider: Agent) -> Self {
        Self::named(provider, DEFAULT_ACCOUNT, Slot::Inherited)
    }

    /// A named account whose home Ceiba creates at `<data root>/accounts/<cli>/<name>/`.
    pub fn isolated(root: &Path, provider: Agent, name: &str) -> Result<Self, AccountError> {
        Self::check_new_name(name)?;
        let path = slot_dir(root, provider, name);
        Ok(Self::named(provider, name, Slot::Isolated { path }))
    }

    /// A named account on a folder that is used where it is; the path is kept exactly as given.
    pub fn registered(provider: Agent, name: &str, home: &Path) -> Result<Self, AccountError> {
        Self::check_new_name(name)?;
        if !home.is_absolute() {
            return Err(AccountError::BadHome(home.to_path_buf()));
        }
        let path = home.to_path_buf();
        Ok(Self::named(provider, name, Slot::Isolated { path }))
    }

    fn check_new_name(name: &str) -> Result<(), AccountError> {
        check_name(name)?;
        if name == DEFAULT_ACCOUNT {
            return Err(AccountError::Duplicate(name.to_string()));
        }
        Ok(())
    }

    fn named(provider: Agent, name: &str, slot: Slot) -> Self {
        Account {
            provider,
            name: name.to_string(),
            slot,
            role: Role::Primary,
            disabled: false,
            codex_identity: None,
            claude_identity: None,
            claude_workspace: None,
            claude_plan: None,
        }
    }

    /// The saved binding for this account's CLI, never the display name.
    pub fn identity_fingerprint(&self) -> Option<&str> {
        match self.provider {
            Agent::Codex => self.codex_identity.as_deref(),
            Agent::Claude => self.claude_identity.as_deref(),
        }
    }

    /// Change the binding of this account's CLI only.
    pub fn set_identity_fingerprint(&mut self, fingerprint: Option<String>) {
        match self.provider {
            Agent::Codex => self.codex_identity = fingerprint,
            Agent::Claude => self.claude_identity = fingerprint,
        }
    }

    /// Record the organization and plan of the login a Claude account is bound to; a Codex account ignores it.
    pub fn set_claude_login_facts(&mut self, workspace: &str, plan: &str) {
        if self.provider == Agent::Claude {
            self.claude_workspace = Some(workspace.to_string());
            self.claude_plan = Some(plan.to_string());
        }
    }

    /// Equality that ignores the stored Claude login facts, which a check refreshes without changing the login.
    pub fn eq_ignoring_login_facts(&self, other: &Account) -> bool {
        let Account {
            provider,
            name,
            slot,
            role,
            disabled,
            codex_identity,
            claude_identity,
            claude_workspace: _,
            claude_plan: _,
        } = self;
        *provider == other.provider
            && *name == other.name
            && *slot == other.slot
            && *role == other.role
            && *disabled == other.disabled
            && *codex_identity == other.codex_identity
            && *claude_identity == other.claude_identity
    }

    /// True for the login this machine already had before any account was added.
    pub fn is_inherited(&self) -> bool {
        matches!(self.slot, Slot::Inherited)
    }

    /// The folder that holds this account's login; empty for the inherited one.
    pub fn slot_path(&self) -> PathBuf {
        match &self.slot {
            Slot::Inherited => PathBuf::new(),
            Slot::Isolated { path } => path.clone(),
        }
    }
}

/// Every account; the inherited login of each CLI is present even when nothing is saved.
pub fn load_accounts(root: &Path) -> Vec<Account> {
    let saved: Vec<Account> = std::fs::read_to_string(accounts_path(root))
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    accounts_from_saved(saved)
}

/// The saved list, or `None` when the file is missing or does not parse, so a broken file is never an empty list.
pub fn read_saved_accounts(root: &Path) -> Option<Vec<Account>> {
    let raw = std::fs::read_to_string(accounts_path(root)).ok()?;
    let saved: Vec<Account> = serde_json::from_str(&raw).ok()?;
    Some(accounts_from_saved(saved))
}

/// Lay the edits of this instance (`ours` against `base`) onto a list another instance saved since.
pub fn merge_accounts(base: &[Account], ours: &[Account], theirs: &[Account]) -> Vec<Account> {
    // Both sides are compared as a reader sees them, so a second primary held only in memory is not a promotion.
    let base = &accounts_from_saved(base.to_vec());
    let ours = &accounts_from_saved(ours.to_vec());
    let key = |a: &Account| (a.provider, a.slot.clone());
    let mut out = theirs.to_vec();
    for gone in base
        .iter()
        .filter(|b| !ours.iter().any(|a| key(a) == key(b)))
    {
        out.retain(|t| key(t) != key(gone));
    }
    for a in ours {
        let Some(b) = base.iter().find(|b| key(b) == key(a)) else {
            if !out.iter().any(|t| key(t) == key(a)) {
                out.push(a.clone());
            }
            continue;
        };
        // An account the other side forgot stays forgotten.
        let Some(t) = out.iter_mut().find(|t| key(t) == key(a)) else {
            continue;
        };
        // Every field is named here, so a new one cannot be left out of the merge without a build error.
        let Account {
            provider: _,
            slot: _,
            role: _,
            name: _,
            disabled: _,
            codex_identity: _,
            claude_identity: _,
            claude_workspace: _,
            claude_plan: _,
        } = a;
        // Only the fields this side changed are laid on, so the other side's edits to the rest survive.
        if a.name != b.name {
            t.name.clone_from(&a.name);
        }
        if a.disabled != b.disabled {
            t.disabled = a.disabled;
        }
        if a.codex_identity != b.codex_identity {
            t.codex_identity.clone_from(&a.codex_identity);
        }
        if a.claude_identity != b.claude_identity {
            t.claude_identity.clone_from(&a.claude_identity);
        }
        if a.claude_workspace != b.claude_workspace {
            t.claude_workspace.clone_from(&a.claude_workspace);
        }
        if a.claude_plan != b.claude_plan {
            t.claude_plan.clone_from(&a.claude_plan);
        }
        // A demotion here only ever comes with a promotion, so only the promotion is replayed.
        if a.role == Role::Primary && b.role != Role::Primary {
            for t in out.iter_mut().filter(|t| t.provider == a.provider) {
                t.role = if key(t) == key(a) {
                    Role::Primary
                } else {
                    Role::Fallback
                };
            }
        }
    }
    accounts_from_saved(out)
}

/// Saves what this instance changed (`ours` against `base`, the list it held before the change) on top of the list on disk now, and returns the saved list.
///
/// A lock next to the file keeps two instances from saving at the same time. Two logins of one CLI under one name are an error, and nothing is saved.
pub fn save_accounts_merged(
    root: &Path,
    base: &[Account],
    ours: &[Account],
) -> std::io::Result<Vec<Account>> {
    let path = accounts_path(root);
    if let Some(parent) = path.parent() {
        crate::private::create_dir_private(parent)?;
    }
    let _lock = crate::private::lock_exclusive(&path.with_extension("json.lock"))?;
    let merged = match read_saved_accounts(root) {
        Some(theirs) => merge_accounts(base, ours, &theirs),
        None => ours.to_vec(),
    };
    for (index, account) in merged.iter().enumerate() {
        let taken = merged[..index]
            .iter()
            .any(|other| other.provider == account.provider && other.name == account.name);
        if taken {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!(
                    "a {} login named `{}` is there already",
                    account.provider.as_str(),
                    account.name
                ),
            ));
        }
    }
    save_accounts(root, &merged)?;
    Ok(merged)
}

/// The list as a reader sees a saved one: the inherited logins present, bad names dropped, one primary per CLI.
pub fn accounts_from_saved(saved: Vec<Account>) -> Vec<Account> {
    let mut out = Vec::new();
    for agent in MULTI_ACCOUNT_AGENTS {
        if !saved
            .iter()
            .any(|a| a.provider == agent && a.is_inherited())
        {
            out.push(Account::inherited(agent));
        }
    }
    out.extend(saved.into_iter().filter(|a| check_name(&a.name).is_ok()));
    one_primary_per_provider(&mut out);
    out
}

/// Leave exactly one primary per CLI and keep the first, so the choice never depends on a hidden list order.
fn one_primary_per_provider(accounts: &mut [Account]) {
    for agent in MULTI_ACCOUNT_AGENTS {
        let mut seen = false;
        for account in accounts.iter_mut().filter(|a| a.provider == agent) {
            if account.role != Role::Primary {
                continue;
            }
            if seen {
                account.role = Role::Fallback;
            }
            seen = true;
        }
    }
}

/// Replace the stored list; the inherited accounts are stored too, so their role and disabled flag survive.
pub fn save_accounts(root: &Path, accounts: &[Account]) -> std::io::Result<()> {
    let path = accounts_path(root);
    if let Some(parent) = path.parent() {
        crate::private::create_dir_private(parent)?;
    }
    let body = serde_json::to_string_pretty(accounts)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    // A symlinked file keeps its link: the replacement lands on the file the link points at.
    let path = std::fs::canonicalize(&path).unwrap_or(path);
    // Other instances read this file again and again, so it is replaced whole and never rewritten in place.
    let staged = path.with_extension(format!("json.tmp-{}", std::process::id()));
    let written = (|| {
        use std::io::Write;
        let mut file = match crate::private::create_new_private(&staged) {
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                std::fs::remove_file(&staged)?;
                crate::private::create_new_private(&staged)?
            }
            other => other?,
        };
        file.write_all(body.as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&staged, &path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&staged);
    }
    written
}

#[cfg(test)]
mod record_tests {
    use super::*;

    #[test]
    fn claude_identity_survives_an_account_file_round_trip() {
        let root = tempfile::tempdir().unwrap();
        let account: Account = serde_json::from_value(serde_json::json!({
            "provider": "claude",
            "name": "default",
            "slot": {"kind": "inherited"},
            "claude_identity": "claude-user-opaque",
            "codex_identity": "preserve-other-binding"
        }))
        .unwrap();
        save_accounts(root.path(), &[account]).unwrap();
        let restored = load_accounts(root.path())
            .into_iter()
            .find(|account| account.provider == Agent::Claude)
            .unwrap();
        let stored = serde_json::to_value(restored).unwrap();
        assert_eq!(stored["claude_identity"], "claude-user-opaque");
        assert_eq!(stored["codex_identity"], "preserve-other-binding");
    }

    #[test]
    fn claude_login_facts_round_trip_and_old_files_load_without_them() {
        let root = tempfile::tempdir().unwrap();
        let mut account = Account::isolated(root.path(), Agent::Claude, "second").unwrap();
        assert_eq!(account.claude_workspace, None);
        assert_eq!(account.claude_plan, None);
        let stored = serde_json::to_value(&account).unwrap();
        assert!(stored.get("claude_workspace").is_none());
        assert!(stored.get("claude_plan").is_none());

        account.set_claude_login_facts("00000000-0000-4000-8000-000000000001", "claude_team");
        save_accounts(root.path(), std::slice::from_ref(&account)).unwrap();
        let restored = load_accounts(root.path())
            .into_iter()
            .find(|a| a.name == "second")
            .unwrap();
        assert_eq!(
            restored.claude_workspace.as_deref(),
            Some("00000000-0000-4000-8000-000000000001")
        );
        assert_eq!(restored.claude_plan.as_deref(), Some("claude_team"));

        let old: Account = serde_json::from_value(serde_json::json!({
            "provider": "claude", "name": "old", "slot": {"kind": "inherited"},
            "claude_identity": "claude-user-opaque"
        }))
        .unwrap();
        assert_eq!(old.claude_identity.as_deref(), Some("claude-user-opaque"));
        assert_eq!((old.claude_workspace, old.claude_plan), (None, None));
    }

    #[test]
    fn refreshing_login_facts_keeps_an_account_equal_for_lookups() {
        let mut account = Account::inherited(Agent::Claude);
        account.set_identity_fingerprint(Some("claude-user-bound".into()));
        let mut refreshed = account.clone();
        refreshed.set_claude_login_facts("00000000-0000-4000-8000-000000000001", "claude_max");
        assert_ne!(account, refreshed);
        assert!(account.eq_ignoring_login_facts(&refreshed));
        let mut rebound = refreshed.clone();
        rebound.set_identity_fingerprint(Some("claude-user-other".into()));
        assert!(!account.eq_ignoring_login_facts(&rebound));
        let mut renamed = refreshed.clone();
        renamed.name = "renamed".into();
        assert!(!account.eq_ignoring_login_facts(&renamed));
    }

    #[test]
    fn login_facts_belong_to_claude_accounts_only() {
        let mut codex = Account::inherited(Agent::Codex);
        codex.set_claude_login_facts("00000000-0000-4000-8000-000000000001", "claude_team");
        assert_eq!((codex.claude_workspace, codex.claude_plan), (None, None));
    }

    #[test]
    fn old_accounts_remain_unbound_without_changing_codex_bindings() {
        for provider in ["codex", "claude"] {
            let account: Account = serde_json::from_value(serde_json::json!({
                "provider": provider,
                "name": "default",
                "slot": {"kind": "inherited"},
                "codex_identity": "old-codex-binding"
            }))
            .unwrap();
            let stored = serde_json::to_value(account).unwrap();
            assert_eq!(stored["codex_identity"], "old-codex-binding");
            assert!(stored.get("claude_identity").is_none());
        }
    }

    #[test]
    fn generic_binding_accessors_select_only_the_accounts_provider() {
        for provider in MULTI_ACCOUNT_AGENTS {
            let mut account = Account::inherited(provider);
            account.codex_identity = Some("old-codex".into());
            account.claude_identity = Some("old-claude".into());
            let expected = match provider {
                Agent::Codex => "old-codex",
                Agent::Claude => "old-claude",
            };
            assert_eq!(account.identity_fingerprint(), Some(expected));

            account.set_identity_fingerprint(Some("new-binding".into()));
            assert_eq!(account.identity_fingerprint(), Some("new-binding"));
            if provider != Agent::Codex {
                assert_eq!(account.codex_identity.as_deref(), Some("old-codex"));
            }
            if provider != Agent::Claude {
                assert_eq!(account.claude_identity.as_deref(), Some("old-claude"));
            }
            account.set_identity_fingerprint(None);
            assert_eq!(account.identity_fingerprint(), None);
        }
    }

    #[test]
    fn constructors_and_legacy_files_start_without_an_inferred_binding() {
        let root = tempfile::tempdir().unwrap();
        for provider in [Agent::Codex, Agent::Claude] {
            let legacy: Account = serde_json::from_value(serde_json::json!({
                "provider": provider.as_str(),
                "name": "arbitrary-label",
                "slot": {"kind": "inherited"}
            }))
            .unwrap();
            for account in [
                Account::inherited(provider),
                Account::isolated(root.path(), provider, "arbitrary-label").unwrap(),
                Account::registered(provider, "arbitrary-label", root.path()).unwrap(),
                legacy,
            ] {
                assert_eq!(account.identity_fingerprint(), None);
                assert_eq!(account.codex_identity, None);
                assert_eq!(account.claude_identity, None);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_home_that_ceiba_creates_is_under_the_accounts_folder_of_the_data_root() {
        let root = Path::new("/home/user/.ceiba");
        for (provider, cli) in [(Agent::Codex, "codex"), (Agent::Claude, "claude")] {
            let account = Account::isolated(root, provider, "work").unwrap();
            let expected = root.join("accounts").join(cli).join("work");
            assert_eq!(account.slot_path(), expected);
            assert_eq!(slot_dir(root, provider, "work"), expected);
        }
        assert_eq!(accounts_path(root), root.join("accounts.json"));
    }

    #[test]
    fn no_provider_is_left_out() {
        let root = tempfile::tempdir().unwrap();
        for agent in [Agent::Codex, Agent::Claude] {
            assert!(MULTI_ACCOUNT_AGENTS.contains(&agent), "{agent:?}");
            assert!(
                Account::isolated(root.path(), agent, "second").is_ok(),
                "{agent:?}"
            );
        }
    }

    #[test]
    fn any_name_gets_a_folder_inside_the_accounts_directory() {
        let root = tempfile::tempdir().unwrap();
        let inside = accounts_dir(root.path(), Agent::Codex);
        for (name, folder) in [
            ("..", "login"),
            (".", "login"),
            ("a/b", "a-b"),
            ("../escape", "escape"),
            ("example.ai", "example-ai"),
            ("wörk", "w-rk"),
            ("-lead", "lead"),
        ] {
            let account = Account::isolated(root.path(), Agent::Codex, name).unwrap();
            assert_eq!(account.name, name);
            assert_eq!(account.slot_path(), inside.join(folder), "{name}");
        }
        for name in ["", "  ", " lead", "a\0b", &"x".repeat(41)] {
            assert!(
                Account::isolated(root.path(), Agent::Codex, name).is_err(),
                "`{name}` was accepted as an account name"
            );
            assert!(
                Account::registered(Agent::Codex, name, root.path()).is_err(),
                "`{name}` was accepted as the name of a registered folder"
            );
        }
        assert!(Account::isolated(root.path(), Agent::Codex, "work-2_b").is_ok());
    }

    #[test]
    fn the_default_name_is_reserved_for_the_existing_login() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(
            Account::isolated(root.path(), Agent::Codex, DEFAULT_ACCOUNT),
            Err(AccountError::Duplicate(DEFAULT_ACCOUNT.to_string()))
        );
        assert_eq!(
            Account::registered(Agent::Codex, DEFAULT_ACCOUNT, root.path()),
            Err(AccountError::Duplicate(DEFAULT_ACCOUNT.to_string()))
        );
    }

    #[test]
    fn a_machine_with_nothing_saved_still_has_one_account_per_provider() {
        let root = tempfile::tempdir().unwrap();
        let accounts = load_accounts(root.path());
        assert_eq!(accounts.len(), MULTI_ACCOUNT_AGENTS.len());
        for agent in MULTI_ACCOUNT_AGENTS {
            let found = accounts.iter().find(|a| a.provider == agent).unwrap();
            assert!(found.is_inherited());
            assert_eq!(found.name, DEFAULT_ACCOUNT);
        }
    }

    #[test]
    fn a_saved_list_survives_a_restart_without_growing_a_second_default() {
        let root = tempfile::tempdir().unwrap();
        let mut accounts = load_accounts(root.path());
        accounts.push(Account::isolated(root.path(), Agent::Codex, "overflow").unwrap());
        if let Some(first) = accounts.iter_mut().find(|a| a.provider == Agent::Codex) {
            first.role = Role::Fallback;
        }
        save_accounts(root.path(), &accounts).unwrap();

        let reloaded = load_accounts(root.path());
        assert_eq!(reloaded.len(), accounts.len(), "{reloaded:?}");
        assert_eq!(
            reloaded
                .iter()
                .filter(|a| a.provider == Agent::Codex && a.is_inherited())
                .count(),
            1
        );
        assert_eq!(
            reloaded
                .iter()
                .find(|a| a.provider == Agent::Codex && a.is_inherited())
                .map(|a| a.role),
            Some(Role::Fallback)
        );
    }

    #[test]
    fn identity_binding_round_trips_and_old_account_files_load_unverified() {
        let root = tempfile::tempdir().unwrap();
        let mut account = Account::inherited(Agent::Codex);
        account.codex_identity = Some("codex-user-opaque".into());
        save_accounts(root.path(), std::slice::from_ref(&account)).unwrap();
        let restored = load_accounts(root.path())
            .into_iter()
            .find(|entry| entry.provider == Agent::Codex)
            .unwrap();
        assert_eq!(
            restored.codex_identity.as_deref(),
            Some("codex-user-opaque")
        );

        std::fs::write(
            accounts_path(root.path()),
            r#"[{"provider":"codex","name":"default","slot":{"kind":"inherited"},"role":"primary","disabled":false}]"#,
        )
        .unwrap();
        let legacy = load_accounts(root.path())
            .into_iter()
            .find(|entry| entry.provider == Agent::Codex)
            .unwrap();
        assert_eq!(legacy.codex_identity, None);
    }

    #[test]
    fn a_stored_name_with_a_control_character_is_dropped_on_load() {
        let root = tempfile::tempdir().unwrap();
        let forged = r#"[{"provider":"codex","name":"bad\u0007name","slot":{"kind":"isolated","path":"/tmp/x"}},{"provider":"codex","name":"example.ai","slot":{"kind":"isolated","path":"/tmp/y"}}]"#;
        std::fs::write(accounts_path(root.path()), forged).unwrap();
        let accounts = load_accounts(root.path());
        assert!(
            accounts.iter().all(|a| !a.name.contains('\u{7}')),
            "{accounts:?}"
        );
        assert!(
            accounts.iter().any(|a| a.name == "example.ai"),
            "{accounts:?}"
        );
    }
}

#[cfg(test)]
mod registered_folder_tests {
    use super::*;
    use std::fs;

    #[test]
    fn an_existing_folder_is_registered_where_it_is() {
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path().join("data-root");
        let home = scratch.path().join("elsewhere").join("codex-work");
        fs::create_dir_all(home.join("sessions")).unwrap();
        fs::write(home.join("sessions/rollout.jsonl"), b"transcript").unwrap();
        fs::write(home.join("login-marker"), b"made-up login").unwrap();

        let registered = load_accounts(&root);
        let account = register_existing(&registered, Agent::Codex, "work", &home).unwrap();

        assert_eq!(account.slot, Slot::Isolated { path: home.clone() });
        assert!(!account.slot_path().starts_with(&root));
        assert!(!root.exists(), "registering writes nothing by itself");
        assert_eq!(
            fs::read(home.join("login-marker")).unwrap(),
            b"made-up login"
        );
        assert_eq!(
            fs::read(home.join("sessions/rollout.jsonl")).unwrap(),
            b"transcript"
        );
        assert_eq!(fs::read_dir(&home).unwrap().count(), 2);
    }

    #[test]
    fn a_registered_folder_outside_the_data_root_survives_a_restart() {
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path().join("data-root");
        let home = scratch.path().join("claude-personal");
        fs::create_dir_all(&home).unwrap();
        let mut accounts = load_accounts(&root);
        accounts.push(register_existing(&accounts, Agent::Claude, "personal", &home).unwrap());
        save_accounts(&root, &accounts).unwrap();

        let reloaded = load_accounts(&root);
        let found = reloaded.iter().find(|a| a.name == "personal").unwrap();
        assert_eq!(found.provider, Agent::Claude);
        assert_eq!(found.slot_path(), home);
        assert!(!accounts_dir(&root, Agent::Claude).exists());
    }

    #[test]
    fn the_path_of_a_registered_folder_is_kept_as_it_was_given() {
        let scratch = tempfile::tempdir().unwrap();
        fs::create_dir_all(scratch.path().join("profile")).unwrap();
        let spelled = scratch.path().join(".").join("profile");
        let account = register_existing(&[], Agent::Claude, "spelled", &spelled).unwrap();
        assert_eq!(account.slot_path().as_os_str(), spelled.as_os_str());
    }

    #[test]
    fn a_folder_that_is_missing_relative_or_a_file_is_refused() {
        let scratch = tempfile::tempdir().unwrap();
        let file = scratch.path().join("a-file");
        fs::write(&file, b"not a folder").unwrap();
        for home in [
            scratch.path().join("absent"),
            PathBuf::from("relative/folder"),
            PathBuf::new(),
            file.clone(),
        ] {
            assert_eq!(
                register_existing(&[], Agent::Codex, "work", &home),
                Err(AccountError::BadHome(home.clone())),
                "{home:?}"
            );
        }
        assert!(!scratch.path().join("absent").exists());
        assert_eq!(fs::read(file).unwrap(), b"not a folder");
    }

    #[test]
    fn a_name_already_used_by_the_same_cli_is_refused() {
        let scratch = tempfile::tempdir().unwrap();
        let first = scratch.path().join("first");
        let second = scratch.path().join("second");
        fs::create_dir_all(&first).unwrap();
        fs::create_dir_all(&second).unwrap();
        let registered = vec![register_existing(&[], Agent::Codex, "work", &first).unwrap()];

        assert_eq!(
            register_existing(&registered, Agent::Codex, "work", &second),
            Err(AccountError::Duplicate("work".into()))
        );
        assert!(register_existing(&registered, Agent::Claude, "work", &second).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_that_is_already_an_account_home_is_refused_under_any_spelling() {
        let scratch = tempfile::tempdir().unwrap();
        let home = scratch.path().join("shared");
        fs::create_dir_all(&home).unwrap();
        let link = scratch.path().join("link-to-shared");
        std::os::unix::fs::symlink(&home, &link).unwrap();
        let registered = vec![register_existing(&[], Agent::Codex, "first", &home).unwrap()];

        for spelling in [home.clone(), scratch.path().join("./shared"), link] {
            assert_eq!(
                register_existing(&registered, Agent::Claude, "second", &spelling),
                Err(AccountError::HomeTaken {
                    home: spelling.clone(),
                    account: "first".into()
                }),
                "{spelling:?}"
            );
        }
    }

    #[test]
    fn a_named_login_gets_its_own_home_and_a_taken_name_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let named = reserve_named_account(root.path(), Agent::Claude, "night", &[]).unwrap();
        assert_eq!(named.name, "night");
        assert!(named.slot_path().is_dir());
        let taken = reserve_named_account(
            root.path(),
            Agent::Claude,
            "night",
            std::slice::from_ref(&named),
        );
        assert_eq!(taken.unwrap_err().kind(), std::io::ErrorKind::AlreadyExists);
        let folder = reserve_named_account(root.path(), Agent::Claude, "night", &[]);
        assert_eq!(
            folder.unwrap_err().kind(),
            std::io::ErrorKind::AlreadyExists
        );
        let bad = reserve_named_account(root.path(), Agent::Claude, " up", &[]);
        assert_eq!(bad.unwrap_err().kind(), std::io::ErrorKind::InvalidInput);
        let dotted = reserve_named_account(root.path(), Agent::Claude, "night.2", &[]).unwrap();
        assert_eq!(
            dotted.slot_path(),
            accounts_dir(root.path(), Agent::Claude).join("night-2")
        );
    }

    #[test]
    fn a_home_that_ceiba_created_and_then_forgot_can_be_registered_again() {
        let root = tempfile::tempdir().unwrap();
        let mut accounts = load_accounts(root.path());
        let fresh = reserve_fresh_account(root.path(), Agent::Codex, &accounts).unwrap();
        accounts.push(fresh.clone());
        let left = forget_account(&mut accounts, Agent::Codex, &fresh.name).unwrap();

        let again = register_existing(&accounts, Agent::Codex, "again", &left).unwrap();
        assert_eq!(again.slot_path(), fresh.slot_path());
    }
}

#[cfg(test)]
mod fresh_home_reservation_tests {
    use super::*;
    use std::fs;

    #[test]
    fn registered_names_and_renamed_absent_paths_are_reserved() {
        let root = tempfile::tempdir().unwrap();
        for provider in MULTI_ACCOUNT_AGENTS {
            let mut named = Account::isolated(root.path(), provider, "original").unwrap();
            named.name = format!("{}-2", provider.as_str());
            let mut renamed =
                Account::isolated(root.path(), provider, &format!("{}-3", provider.as_str()))
                    .unwrap();
            renamed.name = "renamed".into();
            renamed.disabled = true;
            let registered = [named, renamed];

            let fresh = reserve_fresh_account(root.path(), provider, &registered).unwrap();

            assert_eq!(fresh.name, format!("{}-4", provider.as_str()));
            assert!(fresh.slot_path().is_dir());
            assert!(!slot_dir(root.path(), provider, &registered[0].name).exists());
            for account in &registered {
                assert!(!account.slot_path().exists(), "reserved homes stay absent");
            }
        }
    }

    #[test]
    fn a_renamed_present_home_keeps_its_sentinel() {
        let root = tempfile::tempdir().unwrap();
        let mut renamed = Account::isolated(root.path(), Agent::Codex, "codex-2").unwrap();
        renamed.name = "renamed".into();
        crate::private::create_dir_private(&renamed.slot_path()).unwrap();
        let sentinel = renamed.slot_path().join("sentinel");
        fs::write(&sentinel, b"synthetic existing login").unwrap();

        let fresh =
            reserve_fresh_account(root.path(), Agent::Codex, std::slice::from_ref(&renamed))
                .unwrap();

        assert_eq!(fresh.name, "codex-3");
        assert_ne!(fresh.slot_path(), renamed.slot_path());
        assert_eq!(fs::read(sentinel).unwrap(), b"synthetic existing login");
        assert_eq!(fs::read_dir(fresh.slot_path()).unwrap().count(), 0);
    }

    #[test]
    fn a_path_registered_to_another_provider_is_also_reserved() {
        let root = tempfile::tempdir().unwrap();
        let mut registered = Account::isolated(root.path(), Agent::Codex, "codex-2").unwrap();
        registered.provider = Agent::Claude;
        registered.name = "elsewhere".into();

        let fresh =
            reserve_fresh_account(root.path(), Agent::Codex, std::slice::from_ref(&registered))
                .unwrap();

        assert_eq!(fresh.name, "codex-3");
        assert!(!registered.slot_path().exists());
    }

    #[test]
    fn orphan_directories_and_files_are_skipped_without_changing_them() {
        let root = tempfile::tempdir().unwrap();
        let orphan = slot_dir(root.path(), Agent::Codex, "codex-2");
        crate::private::create_dir_private(&orphan).unwrap();
        fs::write(orphan.join("sentinel"), b"synthetic orphan login").unwrap();
        let occupied_file = slot_dir(root.path(), Agent::Codex, "codex-3");
        fs::write(&occupied_file, b"occupied file").unwrap();

        let fresh = reserve_fresh_account(root.path(), Agent::Codex, &[]).unwrap();

        assert_eq!(fresh.name, "codex-4");
        assert_eq!(
            fs::read(orphan.join("sentinel")).unwrap(),
            b"synthetic orphan login"
        );
        assert_eq!(fs::read(occupied_file).unwrap(), b"occupied file");
        assert_eq!(fs::read_dir(fresh.slot_path()).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn live_and_dangling_symlinks_are_skipped_without_following_them() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        let root = tempfile::tempdir().unwrap();
        let parent = accounts_dir(root.path(), Agent::Codex);
        crate::private::create_dir_private(&parent).unwrap();
        let target = root.path().join("sentinel-home");
        fs::create_dir(&target).unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(target.join("sentinel"), b"synthetic symlink target").unwrap();
        let live = parent.join("codex-2");
        let dangling = parent.join("codex-3");
        let absent_target = root.path().join("absent-target");
        symlink(&target, &live).unwrap();
        symlink(&absent_target, &dangling).unwrap();

        let fresh = reserve_fresh_account(root.path(), Agent::Codex, &[]).unwrap();

        assert_eq!(fresh.name, "codex-4");
        assert_eq!(fs::read_link(live).unwrap(), target);
        assert_eq!(fs::read_link(dangling).unwrap(), absent_target);
        assert!(!absent_target.exists());
        assert_eq!(
            fs::read(target.join("sentinel")).unwrap(),
            b"synthetic symlink target"
        );
        assert_eq!(
            fs::metadata(target).unwrap().permissions().mode() & 0o777,
            0o755
        );
        assert_eq!(fs::read_dir(fresh.slot_path()).unwrap().count(), 0);
    }

    #[test]
    fn concurrent_allocations_claim_distinct_empty_homes() {
        use std::collections::HashSet;
        use std::sync::Barrier;

        let root = tempfile::tempdir().unwrap();
        let ready = Barrier::new(8);
        let accounts = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        ready.wait();
                        reserve_fresh_account(root.path(), Agent::Codex, &[]).unwrap()
                    })
                })
                .collect();
            workers
                .into_iter()
                .map(|worker| worker.join().unwrap())
                .collect::<Vec<_>>()
        });

        let paths: HashSet<_> = accounts.iter().map(Account::slot_path).collect();
        let names: HashSet<_> = accounts.iter().map(|account| &account.name).collect();
        assert_eq!(paths.len(), 8);
        assert_eq!(names.len(), 8);
        for path in paths {
            assert!(path.is_dir());
            assert_eq!(fs::read_dir(path).unwrap().count(), 0);
        }
    }

    #[cfg(unix)]
    #[test]
    fn new_homes_and_parents_are_private_and_existing_parents_keep_their_mode() {
        use std::os::unix::fs::PermissionsExt;

        let home = tempfile::tempdir().unwrap();
        fs::set_permissions(home.path(), fs::Permissions::from_mode(0o755)).unwrap();
        let root = home.path().join(".ceiba");

        let fresh = reserve_fresh_account(&root, Agent::Codex, &[]).unwrap();

        for path in [
            root.clone(),
            root.join("accounts"),
            accounts_dir(&root, Agent::Codex),
            fresh.slot_path(),
        ] {
            assert_eq!(
                fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
        assert_eq!(
            fs::metadata(home.path()).unwrap().permissions().mode() & 0o777,
            0o755
        );
    }

    #[test]
    fn other_io_errors_are_returned_without_changing_the_blocker() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join(".ceiba");
        fs::write(&root, b"not a directory").unwrap();
        let expected =
            crate::private::create_dir_private(&accounts_dir(&root, Agent::Codex)).unwrap_err();

        let error = reserve_fresh_account(&root, Agent::Codex, &[]).unwrap_err();

        assert_eq!(error.kind(), expected.kind());
        assert_eq!(error.raw_os_error(), expected.raw_os_error());
        assert_eq!(fs::read(root).unwrap(), b"not a directory");
    }
}

#[cfg(test)]
mod forget_account_tests {
    use super::*;

    fn listed(account: &Account) -> Vec<Account> {
        accounts_from_saved(vec![account.clone()])
    }

    #[test]
    fn forgetting_an_account_keeps_its_home_and_returns_the_path() {
        let root = tempfile::tempdir().unwrap();
        let account = Account::isolated(root.path(), Agent::Codex, "spare").unwrap();
        let path = account.slot_path();
        std::fs::create_dir_all(path.join("sessions")).unwrap();
        std::fs::write(path.join("marker"), b"x").unwrap();
        std::fs::write(path.join("sessions/rollout.jsonl"), b"transcript").unwrap();
        let mut accounts = listed(&account);

        let left = forget_account(&mut accounts, Agent::Codex, "spare").unwrap();

        assert_eq!(left, path);
        assert!(accounts.iter().all(|a| a.name != "spare"), "{accounts:?}");
        assert_eq!(std::fs::read(path.join("marker")).unwrap(), b"x");
        assert_eq!(
            std::fs::read(path.join("sessions/rollout.jsonl")).unwrap(),
            b"transcript",
            "the transcripts of a forgotten account stay on disk"
        );
    }

    #[test]
    fn a_forgotten_account_stays_out_of_the_saved_list_and_its_home_stays_on_disk() {
        let root = tempfile::tempdir().unwrap();
        let mut accounts = load_accounts(root.path());
        let fresh = reserve_fresh_account(root.path(), Agent::Claude, &accounts).unwrap();
        accounts.push(fresh.clone());
        save_accounts(root.path(), &accounts).unwrap();

        let left = forget_account(&mut accounts, Agent::Claude, &fresh.name).unwrap();
        save_accounts(root.path(), &accounts).unwrap();

        assert!(load_accounts(root.path())
            .iter()
            .all(|a| a.name != fresh.name));
        assert!(left.is_dir());
    }

    #[test]
    fn the_machines_own_login_is_refused() {
        let mut accounts = accounts_from_saved(Vec::new());
        let before = accounts.clone();
        let err = forget_account(&mut accounts, Agent::Codex, DEFAULT_ACCOUNT).unwrap_err();
        assert_eq!(err, AccountError::Inherited);
        assert!(err.to_string().contains("always listed"), "{err}");
        assert_eq!(accounts, before);
    }

    #[test]
    fn a_renamed_account_still_returns_its_original_home() {
        let root = tempfile::tempdir().unwrap();
        let mut account = Account::isolated(root.path(), Agent::Codex, "before-rename").unwrap();
        let path = account.slot_path();
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("login-marker"), "test login").unwrap();
        account.name = "after-rename".into();
        let mut accounts = listed(&account);

        let left = forget_account(&mut accounts, Agent::Codex, "after-rename").unwrap();

        assert_eq!(left, path);
        assert_eq!(
            std::fs::read_to_string(path.join("login-marker")).unwrap(),
            "test login"
        );
    }

    #[test]
    fn a_home_somewhere_else_is_forgotten_and_left_alone() {
        let scratch = tempfile::tempdir().unwrap();
        let elsewhere = scratch.path().join("not-ours");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::write(elsewhere.join("marker"), b"x").unwrap();
        let account = register_existing(&[], Agent::Codex, "spare", &elsewhere).unwrap();
        let mut accounts = listed(&account);

        let left = forget_account(&mut accounts, Agent::Codex, "spare").unwrap();

        assert_eq!(left, elsewhere);
        assert_eq!(std::fs::read(elsewhere.join("marker")).unwrap(), b"x");
    }

    #[test]
    fn a_home_that_is_already_gone_is_not_an_error() {
        let root = tempfile::tempdir().unwrap();
        let account = Account::isolated(root.path(), Agent::Codex, "never-made").unwrap();
        let mut accounts = listed(&account);
        let left = forget_account(&mut accounts, Agent::Codex, "never-made").unwrap();
        assert_eq!(left, account.slot_path());
        assert!(!left.exists());
    }

    #[test]
    fn an_account_of_another_cli_or_an_unknown_name_is_not_forgotten() {
        let root = tempfile::tempdir().unwrap();
        let account = Account::isolated(root.path(), Agent::Codex, "spare").unwrap();
        let mut accounts = listed(&account);
        let before = accounts.clone();
        for (provider, name) in [(Agent::Claude, "spare"), (Agent::Codex, "missing")] {
            assert_eq!(
                forget_account(&mut accounts, provider, name),
                Err(AccountError::Unknown(name.to_string()))
            );
        }
        assert_eq!(accounts, before);
    }
}

/// Several instances share one accounts file, so a save keeps the edits of the others.
#[cfg(test)]
mod shared_file_tests {
    use super::*;

    fn slot(root: &Path, name: &str) -> Account {
        Account::isolated(root, Agent::Codex, name).unwrap()
    }

    fn names(accounts: &[Account]) -> Vec<&str> {
        accounts.iter().map(|a| a.name.as_str()).collect()
    }

    #[test]
    fn a_save_keeps_what_another_instance_saved_since() {
        let root = tempfile::tempdir().unwrap();
        let base = accounts_from_saved(vec![slot(root.path(), "a"), slot(root.path(), "c")]);
        // This one renames `a` and removes `c`; the other one adds `b` meanwhile.
        let mut ours = base.clone();
        ours.iter_mut().find(|x| x.name == "a").unwrap().name = "a-renamed".into();
        ours.retain(|x| x.name != "c");
        let mut theirs = base.clone();
        theirs.push(slot(root.path(), "b"));

        let merged = merge_accounts(&base, &ours, &theirs);
        let merged = names(&merged);
        assert!(merged.contains(&"a-renamed"), "{merged:?}");
        assert!(
            merged.contains(&"b"),
            "the account of the other instance was dropped: {merged:?}"
        );
        assert!(
            !merged.contains(&"a") && !merged.contains(&"c"),
            "{merged:?}"
        );
    }

    #[test]
    fn an_account_the_other_side_changed_keeps_that_change() {
        let root = tempfile::tempdir().unwrap();
        let base = accounts_from_saved(vec![slot(root.path(), "a"), slot(root.path(), "b")]);
        let mut ours = base.clone();
        ours.iter_mut().find(|x| x.name == "a").unwrap().disabled = true;
        let mut theirs = base.clone();
        theirs.iter_mut().find(|x| x.name == "b").unwrap().name = "b-renamed".into();

        let merged = merge_accounts(&base, &ours, &theirs);
        assert!(
            merged.iter().any(|x| x.name == "a" && x.disabled),
            "{merged:?}"
        );
        assert!(merged.iter().any(|x| x.name == "b-renamed"), "{merged:?}");
        assert!(!merged.iter().any(|x| x.name == "b"), "{merged:?}");
    }

    #[test]
    fn login_facts_changed_here_survive_a_merge_with_the_save_of_another_instance() {
        let root = tempfile::tempdir().unwrap();
        let claude = Account::isolated(root.path(), Agent::Claude, "second").unwrap();
        let base = accounts_from_saved(vec![claude, slot(root.path(), "a")]);
        let mut ours = base.clone();
        let account = ours.iter_mut().find(|x| x.name == "second").unwrap();
        account.set_identity_fingerprint(Some("claude-user-bound".into()));
        account.set_claude_login_facts("00000000-0000-4000-8000-000000000001", "claude_max");
        let mut theirs = base.clone();
        theirs.iter_mut().find(|x| x.name == "a").unwrap().disabled = true;

        let merged = merge_accounts(&base, &ours, &theirs);
        let second = merged.iter().find(|x| x.name == "second").unwrap();
        assert_eq!(second.claude_identity.as_deref(), Some("claude-user-bound"));
        assert_eq!(
            second.claude_workspace.as_deref(),
            Some("00000000-0000-4000-8000-000000000001")
        );
        assert_eq!(second.claude_plan.as_deref(), Some("claude_max"));
        assert!(merged.iter().any(|x| x.name == "a" && x.disabled));

        let mut refreshed = merged.clone();
        refreshed
            .iter_mut()
            .find(|x| x.name == "second")
            .unwrap()
            .set_claude_login_facts("00000000-0000-4000-8000-000000000001", "claude_team");
        let again = merge_accounts(&merged, &refreshed, &merged);
        assert_eq!(
            again
                .iter()
                .find(|x| x.name == "second")
                .unwrap()
                .claude_plan
                .as_deref(),
            Some("claude_team")
        );
    }

    #[test]
    fn making_one_primary_here_wins_over_the_saved_primary() {
        let root = tempfile::tempdir().unwrap();
        let mut a = slot(root.path(), "a");
        a.role = Role::Fallback;
        let base = accounts_from_saved(vec![a]);
        let mut ours = base.clone();
        for account in ours.iter_mut().filter(|x| x.provider == Agent::Codex) {
            account.role = if account.name == "a" {
                Role::Primary
            } else {
                Role::Fallback
            };
        }
        let merged = merge_accounts(&base, &ours, &base);
        let primary: Vec<&str> = merged
            .iter()
            .filter(|x| x.provider == Agent::Codex && x.role == Role::Primary)
            .map(|x| x.name.as_str())
            .collect();
        assert_eq!(primary, vec!["a"]);
    }

    fn codex_primaries(accounts: &[Account]) -> Vec<&str> {
        accounts
            .iter()
            .filter(|x| x.provider == Agent::Codex && x.role == Role::Primary)
            .map(|x| x.name.as_str())
            .collect()
    }

    #[test]
    fn fields_the_other_side_changed_survive_an_edit_here() {
        let root = tempfile::tempdir().unwrap();
        let base = accounts_from_saved(vec![slot(root.path(), "k")]);
        let mut ours = base.clone();
        ours.iter_mut().find(|x| x.name == "k").unwrap().disabled = true;
        let mut theirs = base.clone();
        let bound = theirs.iter_mut().find(|x| x.name == "k").unwrap();
        bound.name = "k2".into();
        bound.codex_identity = Some("codex-user-bound".into());

        let merged = merge_accounts(&base, &ours, &theirs);
        let k = merged
            .iter()
            .find(|x| x.slot == slot(root.path(), "k").slot)
            .unwrap();
        assert_eq!(k.name, "k2", "{merged:?}");
        assert_eq!(k.codex_identity.as_deref(), Some("codex-user-bound"));
        assert!(k.disabled);
    }

    #[test]
    fn turning_off_the_old_primary_keeps_their_new_primary() {
        let root = tempfile::tempdir().unwrap();
        let mut y = slot(root.path(), "y");
        y.role = Role::Fallback;
        let base = accounts_from_saved(vec![y]);
        let mut ours = base.clone();
        ours.iter_mut()
            .find(|x| x.name == DEFAULT_ACCOUNT && x.provider == Agent::Codex)
            .unwrap()
            .disabled = true;
        let mut theirs = base.clone();
        for x in theirs.iter_mut().filter(|x| x.provider == Agent::Codex) {
            x.role = if x.name == "y" {
                Role::Primary
            } else {
                Role::Fallback
            };
        }

        let merged = merge_accounts(&base, &ours, &theirs);
        assert_eq!(codex_primaries(&merged), vec!["y"], "{merged:?}");
    }

    #[test]
    fn promoting_an_account_they_removed_leaves_their_primary() {
        let root = tempfile::tempdir().unwrap();
        let mut x = slot(root.path(), "x");
        x.role = Role::Fallback;
        let base = accounts_from_saved(vec![x]);
        let mut ours = base.clone();
        for a in ours.iter_mut().filter(|a| a.provider == Agent::Codex) {
            a.role = if a.name == "x" {
                Role::Primary
            } else {
                Role::Fallback
            };
        }
        let theirs: Vec<Account> = base.iter().filter(|a| a.name != "x").cloned().collect();

        let merged = merge_accounts(&base, &ours, &theirs);
        assert_eq!(
            codex_primaries(&merged),
            vec![DEFAULT_ACCOUNT],
            "{merged:?}"
        );
    }

    #[test]
    fn a_broken_file_is_not_read_as_an_empty_list() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(read_saved_accounts(root.path()), None);
        std::fs::write(accounts_path(root.path()), "[{\"provider\":\"codex\",\"na").unwrap();
        assert_eq!(read_saved_accounts(root.path()), None);
    }

    #[test]
    fn a_save_replaces_the_file_whole_and_owner_only() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(accounts_path(root.path()), "[]").unwrap();
        save_accounts(root.path(), &[slot(root.path(), "whole")]).unwrap();
        let read = read_saved_accounts(root.path()).expect("a whole file reads");
        assert!(read.iter().any(|a| a.name == "whole"));
        assert_eq!(read, accounts_from_saved(vec![slot(root.path(), "whole")]));
        let leftovers: Vec<_> = std::fs::read_dir(root.path())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp-"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "the staged file was left behind: {leftovers:?}"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(accounts_path(root.path()))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_first_save_makes_the_data_root_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join(".ceiba");
        save_accounts(&root, &[slot(&root, "first")]).unwrap();
        let mode = std::fs::metadata(&root).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }
}
