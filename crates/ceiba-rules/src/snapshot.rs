//! Writes merged rules to a folder that a session keeps for its whole life.

use std::fmt::Write as _;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use std::collections::BTreeMap;

use crate::flow::{FlowSet, PlaybookRef};
use crate::guard::Guard;
use crate::layers::Rules;
use crate::router;

const FORMAT: &str = "1";
const ROUTER_FILE: &str = "router.txt";
const GUARDS_FILE: &str = "guards.json";
const FLOWS_FILE: &str = "flows.json";
const PRIVATE: u32 = 0o600;
const PRIVATE_RUNS: u32 = 0o700;

static STAGING: AtomicU64 = AtomicU64::new(0);

/// A rules folder that is ready for sessions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub dir: PathBuf,
    pub hash: String,
}

/// One file of a folder that is written in one step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub path: String,
    pub bytes: Vec<u8>,
    pub mode: u32,
}

impl Entry {
    /// A file that only the user can read and write.
    pub fn private(path: impl Into<String>, bytes: impl Into<Vec<u8>>) -> Self {
        Entry {
            path: path.into(),
            bytes: bytes.into(),
            mode: PRIVATE,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct GuardFile {
    guards: Vec<Guard>,
    /// The line of each row in its pack file, in row order; a row refuses keys it does not know, so the lines stay here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    lines: Vec<usize>,
}

/// The files under `dir` in name order, without links.
fn walk(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(folder) = todo.pop() {
        for entry in fs::read_dir(&folder)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_dir() {
                todo.push(entry.path());
            } else if kind.is_file() {
                out.push(entry.path());
            }
        }
    }
    out.sort();
    Ok(out)
}

fn make_dir(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    fs::set_permissions(dir, fs::Permissions::from_mode(PRIVATE_RUNS))
}

fn relative(file: &Path, dir: &Path) -> String {
    file.strip_prefix(dir)
        .unwrap_or(file)
        .to_string_lossy()
        .into_owned()
}

/// A short hash of labelled parts; the same parts in the same order give the same text.
pub fn digest<'a>(parts: impl IntoIterator<Item = (&'a str, &'a [u8])>) -> String {
    let mut hasher = Sha256::new();
    for (label, bytes) in parts {
        hasher.update((label.len() as u64).to_le_bytes());
        hasher.update(label.as_bytes());
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(bytes);
    }
    hasher
        .finalize()
        .iter()
        .take(8)
        .fold(String::new(), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

/// Writes `entries` to `dir` through a staging folder and one rename; a folder that is there is kept.
pub fn install(dir: &Path, entries: &[Entry]) -> io::Result<()> {
    if dir.is_dir() {
        return Ok(());
    }
    let (Some(parent), Some(name)) = (dir.parent(), dir.file_name()) else {
        return Err(io::Error::other("the folder has no parent"));
    };
    make_dir(parent)?;
    let staging = parent.join(format!(
        ".staging-{}-{}-{}",
        name.to_string_lossy(),
        std::process::id(),
        STAGING.fetch_add(1, Ordering::Relaxed)
    ));
    if staging.exists() {
        fs::remove_dir_all(&staging)?;
    }
    make_dir(&staging)?;
    for entry in entries {
        let file = staging.join(&entry.path);
        if let Some(folder) = file.parent() {
            make_dir(folder)?;
        }
        fs::write(&file, &entry.bytes)?;
        fs::set_permissions(&file, fs::Permissions::from_mode(entry.mode))?;
    }
    if let Err(error) = fs::rename(&staging, dir) {
        fs::remove_dir_all(&staging)?;
        if !dir.is_dir() {
            return Err(error);
        }
    }
    Ok(())
}

/// The name of the snapshot folder: the same rules give the same name.
pub fn hash(rules: &Rules) -> io::Result<String> {
    let mut parts: Vec<(String, Vec<u8>)> = Vec::new();
    let mut feed = |label: String, bytes: &[u8]| parts.push((label, bytes.to_vec()));
    let version = format!("{FORMAT} {}", env!("CARGO_PKG_VERSION"));
    feed("format".to_string(), version.as_bytes());
    if let Some(doc) = &rules.router {
        feed("router".to_string(), doc.text.as_bytes());
    }
    for doc in &rules.instructions {
        feed(format!("instruction/{}", doc.name), doc.text.as_bytes());
    }
    for playbook in &rules.playbooks {
        feed(
            format!("playbook/{}", playbook.name),
            playbook.text.as_bytes(),
        );
        feed("when".to_string(), playbook.when.as_bytes());
        let flow = playbook.flow.as_deref().unwrap_or("");
        feed("flow".to_string(), flow.as_bytes());
    }
    for skill in &rules.skills {
        feed("description".to_string(), skill.description.as_bytes());
        for file in walk(&skill.dir)? {
            let label = format!("skill/{}/{}", skill.name, relative(&file, &skill.dir));
            feed(label, &fs::read(&file)?);
        }
    }
    for doc in &rules.agents {
        feed(format!("agent/{}", doc.name), doc.text.as_bytes());
    }
    feed("guards".to_string(), &serde_json::to_vec(&rules.guards)?);
    let lines: Vec<usize> = rules.guards.iter().map(|guard| guard.line).collect();
    feed("guard-lines".to_string(), &serde_json::to_vec(&lines)?);
    feed("flows".to_string(), &serde_json::to_vec(&rules.flows)?);
    let mut sources = FlowSet {
        flows: rules.flows.clone(),
        ..FlowSet::default()
    };
    sources.keep_sources();
    feed(
        "flow-sources".to_string(),
        &serde_json::to_vec(&sources.sources)?,
    );
    feed("groups".to_string(), &serde_json::to_vec(&rules.groups)?);
    feed("docs".to_string(), &serde_json::to_vec(&rules.docs)?);
    feed("code".to_string(), &serde_json::to_vec(&rules.code)?);
    if !rules.proofs.is_empty() {
        feed("proofs".to_string(), &serde_json::to_vec(&rules.proofs)?);
    }
    let fallback = rules.fallback_flow.as_deref().unwrap_or("");
    feed("fallback".to_string(), fallback.as_bytes());
    Ok(digest(
        parts
            .iter()
            .map(|(label, bytes)| (label.as_str(), bytes.as_slice())),
    ))
}

/// The flows of the rules with the playbook paths of the snapshot folder `base`.
pub fn flow_set(rules: &Rules, base: &Path) -> FlowSet {
    let mut set = FlowSet {
        flows: rules.flows.clone(),
        groups: rules.groups.clone(),
        docs: rules.docs.clone(),
        code: rules.code.clone(),
        proofs: rules.proofs.clone(),
        fallback_flow: rules.fallback_flow.clone(),
        playbooks: rules
            .playbooks
            .iter()
            .map(|playbook| PlaybookRef {
                name: playbook.name.clone(),
                path: router::playbook_path(base, &playbook.name)
                    .to_string_lossy()
                    .into_owned(),
                flow: playbook.flow.clone(),
            })
            .collect(),
        sources: BTreeMap::new(),
    };
    set.keep_sources();
    set
}

fn entries(rules: &Rules, dir: &Path) -> io::Result<Vec<Entry>> {
    let mut out = Vec::new();
    for playbook in &rules.playbooks {
        out.push(Entry::private(
            format!("playbooks/{}.md", playbook.name),
            playbook.text.as_bytes(),
        ));
    }
    for skill in &rules.skills {
        for file in walk(&skill.dir)? {
            let runs = fs::metadata(&file)?.permissions().mode() & 0o111 != 0;
            out.push(Entry {
                path: format!("skills/{}/{}", skill.name, relative(&file, &skill.dir)),
                bytes: fs::read(&file)?,
                mode: if runs { PRIVATE_RUNS } else { PRIVATE },
            });
        }
    }
    for doc in &rules.agents {
        out.push(Entry::private(
            format!("agents/{}.md", doc.name),
            doc.text.as_bytes(),
        ));
    }
    let guards = GuardFile {
        guards: rules.guards.clone(),
        lines: rules.guards.iter().map(|guard| guard.line).collect(),
    };
    out.push(Entry::private(
        GUARDS_FILE,
        serde_json::to_vec_pretty(&guards)?,
    ));
    out.push(Entry::private(
        FLOWS_FILE,
        serde_json::to_vec_pretty(&flow_set(rules, dir))?,
    ));
    out.push(Entry::private(
        ROUTER_FILE,
        router::render(rules, dir).into_bytes(),
    ));
    Ok(out)
}

/// Writes the rules under `cache` and returns the folder; rules that are already there are used as they are.
pub fn build(rules: &Rules, cache: &Path) -> io::Result<Snapshot> {
    let hash = hash(rules)?;
    let dir = cache.join(&hash);
    if dir.is_dir() {
        fs::File::open(&dir)?.set_modified(SystemTime::now())?;
    } else {
        install(&dir, &entries(rules, &dir)?)?;
    }
    Ok(Snapshot { dir, hash })
}

/// The names of the rules that differ between two snapshots, such as `playbook design`, `skill drawit`, `guards` and `session text`.
pub fn changed(old: &Path, new: &Path) -> io::Result<Vec<String>> {
    let files = |dir: &Path| -> io::Result<std::collections::BTreeMap<String, Vec<u8>>> {
        let own = dir.to_string_lossy().into_owned();
        let mut out = std::collections::BTreeMap::new();
        for file in walk(dir)? {
            let name = relative(&file, dir);
            if name.starts_with("claude-plugin-") {
                continue;
            }
            let bytes = fs::read(&file)?;
            // The session text and the flows name files inside their own snapshot.
            let bytes = match name.as_str() {
                ROUTER_FILE | FLOWS_FILE => String::from_utf8_lossy(&bytes)
                    .replace(&own, "")
                    .into_bytes(),
                _ => bytes,
            };
            out.insert(name, bytes);
        }
        Ok(out)
    };
    let (before, after) = (files(old)?, files(new)?);
    let mut names = Vec::new();
    for name in before.keys().chain(after.keys()) {
        if before.get(name) == after.get(name) {
            continue;
        }
        let mut parts = name.split('/');
        let label = match (parts.next(), parts.next()) {
            (Some(ROUTER_FILE), None) => "session text".to_string(),
            (Some(GUARDS_FILE), None) => "guards".to_string(),
            (Some(FLOWS_FILE), None) => "flows".to_string(),
            (Some("playbooks"), Some(file)) => {
                format!("playbook {}", file.trim_end_matches(".md"))
            }
            (Some("skills"), Some(skill)) => format!("skill {skill}"),
            (Some("agents"), Some(file)) => format!("agent {}", file.trim_end_matches(".md")),
            _ => name.clone(),
        };
        if !names.contains(&label) {
            names.push(label);
        }
    }
    Ok(names)
}

/// Removes the snapshots under `cache` that are not in `keep` and are older than `grace`; returns how many it removed.
pub fn prune(cache: &Path, keep: &[PathBuf], grace: Duration) -> io::Result<usize> {
    let Ok(read) = fs::read_dir(cache) else {
        return Ok(0);
    };
    let now = SystemTime::now();
    let mut removed = 0;
    for entry in read.flatten() {
        let dir = entry.path();
        let staging = entry.file_name().to_string_lossy().starts_with('.');
        let kept = keep.contains(&dir);
        let fresh = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .map_or(true, |at| {
                now.duration_since(at).unwrap_or_default() < grace
            });
        if staging || kept || fresh || !dir.is_dir() {
            continue;
        }
        fs::remove_dir_all(&dir)?;
        removed += 1;
    }
    Ok(removed)
}

/// An error that names the snapshot file it came from.
fn named(path: &Path, error: impl std::fmt::Display, kind: io::ErrorKind) -> io::Error {
    io::Error::new(kind, format!("cannot read {}: {error}", path.display()))
}

/// The bytes of one snapshot file, or an error that names it.
fn read_file(path: &Path) -> io::Result<Vec<u8>> {
    fs::read(path).map_err(|error| named(path, &error, error.kind()))
}

/// The text a session gets at its start.
pub fn read_router(dir: &Path) -> io::Result<String> {
    let path = dir.join(ROUTER_FILE);
    String::from_utf8(read_file(&path)?)
        .map_err(|error| named(&path, error, io::ErrorKind::InvalidData))
}

/// The guard rows of a snapshot.
pub fn read_guards(dir: &Path) -> io::Result<Vec<Guard>> {
    let path = dir.join(GUARDS_FILE);
    let mut file: GuardFile = serde_json::from_slice(&read_file(&path)?)
        .map_err(|error| named(&path, error, io::ErrorKind::InvalidData))?;
    if file.lines.len() == file.guards.len() {
        for (guard, line) in file.guards.iter_mut().zip(file.lines) {
            guard.line = line;
        }
    }
    Ok(file.guards)
}

/// The flows, command groups and playbooks of a snapshot.
pub fn read_flows(dir: &Path) -> io::Result<FlowSet> {
    let path = dir.join(FLOWS_FILE);
    let mut set: FlowSet = serde_json::from_slice(&read_file(&path)?)
        .map_err(|error| named(&path, error, io::ErrorKind::InvalidData))?;
    set.apply_sources();
    Ok(set)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layers::load;

    fn put(root: &Path, file: &str, text: &str) {
        let path = root.join(file);
        fs::create_dir_all(path.parent().expect("the file has a folder")).expect("folder");
        fs::write(path, text).expect("file");
    }

    fn pack(root: &Path) {
        put(root, "pack.toml", "name = \"ceiba\"\n");
        put(root, "router.md", "# Router\n");
        put(root, "instructions/10-rules.md", "Do not guess.\n");
        put(
            root,
            "playbooks/bug-fix.md",
            "---\nwhen: A bug.\nflow: bug-fix\n---\n# Bug fix\n",
        );
        put(
            root,
            "skills/verify/SKILL.md",
            "---\ndescription: Prove it.\n---\n# Verify\n",
        );
        put(root, "skills/verify/tools/run.sh", "#!/bin/sh\necho ok\n");
        fs::set_permissions(
            root.join("skills/verify/tools/run.sh"),
            fs::Permissions::from_mode(0o755),
        )
        .expect("mode");
        put(root, "agents/reviewer.md", "Review.\n");
        put(root, "guards/git.toml", &guard("Ask the user."));
        put(root, "flows/bug-fix.toml", "[[stage]]\nname = \"verify\"\nrequired = true\nevidence = [{ kind = \"command\", group = \"test\", result = \"passed\", after = \"last-edit\" }]\n");
        put(
            root,
            "flows/_commands.toml",
            "[group]\ntest = [\"cargo test\"]\n\n[paths]\ncode = [\"*.rs\"]\n",
        );
    }

    fn guard(reason: &str) -> String {
        format!("[[guard]]\nname = \"no-hard-reset\"\ntool = \"shell\"\nprogram = \"git\"\nsubcommand = \"reset\"\nflags_any = [\"--hard\"]\nreason = \"{reason}\"\n")
    }

    fn mode(path: &Path) -> u32 {
        let meta = fs::metadata(path).expect("the file exists");
        meta.permissions().mode() & 0o777
    }

    /// A guard row as a build from before rule sources reads it.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct OlderGuard {
        #[serde(default)]
        name: String,
        #[serde(default, rename = "tool")]
        _tool: Vec<serde_json::Value>,
        #[serde(default, rename = "program")]
        _program: Vec<String>,
        #[serde(default, rename = "subcommand")]
        _subcommand: Vec<String>,
        #[serde(default, rename = "flags_all")]
        _flags_all: Vec<String>,
        #[serde(default, rename = "flags_any")]
        _flags_any: Vec<String>,
        #[serde(default, rename = "flags_none")]
        _flags_none: Vec<String>,
        #[serde(default, rename = "args_glob")]
        _args_glob: Vec<String>,
        #[serde(default, rename = "redirect_glob")]
        _redirect_glob: Vec<String>,
        #[serde(default, rename = "bare")]
        _bare: bool,
        #[serde(default, rename = "unjudged")]
        _unjudged: bool,
        #[serde(default, rename = "path_glob")]
        _path_glob: Vec<String>,
        #[serde(default, rename = "regex")]
        _regex: Option<String>,
        #[serde(default, rename = "decision")]
        _decision: String,
        #[serde(default, rename = "reason")]
        _reason: String,
        #[serde(default, rename = "exec")]
        _exec: Vec<String>,
        #[serde(default, rename = "layer")]
        _layer: String,
        #[serde(default, rename = "file")]
        _file: String,
    }

    #[derive(Deserialize)]
    struct OlderGuardFile {
        guards: Vec<OlderGuard>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct OlderStage {
        name: String,
        #[serde(default, rename = "required")]
        _required: bool,
        #[serde(default, rename = "hold_code")]
        _hold_code: bool,
        #[serde(default, rename = "evidence")]
        _evidence: Vec<serde_json::Value>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct OlderFlow {
        #[serde(default, rename = "name")]
        _name: String,
        #[serde(default, rename = "stage")]
        stages: Vec<OlderStage>,
        #[serde(default, rename = "layer")]
        _layer: String,
    }

    #[derive(Deserialize)]
    struct OlderFlowSet {
        flows: Vec<OlderFlow>,
    }

    #[test]
    fn an_older_build_reads_a_new_snapshot_and_the_new_build_keeps_the_rule_lines() {
        let dir = tempfile::tempdir().expect("temp dir");
        pack(&dir.path().join("pack"));
        let rules = load(&[dir.path().join("pack")]);
        let snapshot = build(&rules, &dir.path().join("cache")).expect("the snapshot builds");
        let guards = fs::read(snapshot.dir.join(GUARDS_FILE)).expect("guards.json");
        let older: OlderGuardFile =
            serde_json::from_slice(&guards).expect("an older build reads the guards");
        assert_eq!(older.guards[0].name, "no-hard-reset");
        let flows = fs::read(snapshot.dir.join(FLOWS_FILE)).expect("flows.json");
        let older: OlderFlowSet =
            serde_json::from_slice(&flows).expect("an older build reads the flows");
        assert_eq!(older.flows[0].stages[0].name, "verify");
        let read = read_guards(&snapshot.dir).expect("guards");
        assert_eq!(
            read[0].source(),
            "ceiba guards/git.toml:1 guard `no-hard-reset`"
        );
        let flows = read_flows(&snapshot.dir).expect("flows");
        assert_eq!(
            flows.flows[0].stage_source("verify"),
            "ceiba flows/bug-fix.toml:1 stage `verify`"
        );
    }

    #[test]
    fn a_snapshot_holds_what_a_hook_reads() {
        let dir = tempfile::tempdir().expect("temp dir");
        pack(&dir.path().join("pack"));
        let rules = load(&[dir.path().join("pack")]);
        let cache = dir.path().join("home/cache/rules");
        let snapshot = build(&rules, &cache).expect("the snapshot builds");
        assert_eq!(snapshot.hash.len(), 16);
        assert_eq!(snapshot.dir, cache.join(&snapshot.hash));
        let playbook = snapshot.dir.join("playbooks/bug-fix.md");
        let router = read_router(&snapshot.dir).expect("router");
        assert!(router.starts_with("# Router\n"), "{router}");
        assert!(
            router.contains(&format!("Read `{}`", playbook.display())),
            "{router}"
        );
        assert!(router.ends_with("Do not guess.\n"), "{router}");
        assert!(playbook.is_file());
        assert!(snapshot.dir.join("skills/verify/SKILL.md").is_file());
        assert!(snapshot.dir.join("agents/reviewer.md").is_file());
        let guards = read_guards(&snapshot.dir).expect("guards");
        assert_eq!(guards, rules.guards);
        let flows = read_flows(&snapshot.dir).expect("flows");
        assert_eq!(flows.flows, rules.flows);
        assert_eq!(flows.groups["test"], ["cargo test"]);
        assert_eq!(flows.code, ["*.rs"]);
        assert_eq!(flows.playbooks[0].path, playbook.to_string_lossy());
        assert_eq!(flows.playbooks[0].flow.as_deref(), Some("bug-fix"));
        assert_eq!(mode(&snapshot.dir), 0o700);
        assert_eq!(mode(&snapshot.dir.join(ROUTER_FILE)), 0o600);
        assert_eq!(mode(&snapshot.dir.join("skills/verify/SKILL.md")), 0o600);
        assert_eq!(
            mode(&snapshot.dir.join("skills/verify/tools/run.sh")),
            0o700
        );
        let left: Vec<String> = fs::read_dir(&cache)
            .expect("cache")
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(left, vec![snapshot.hash]);
    }

    #[test]
    fn a_change_of_the_code_list_alone_makes_a_new_snapshot() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path().join("pack");
        pack(&root);
        let cache = dir.path().join("cache");
        let first = build(&load(std::slice::from_ref(&root)), &cache).expect("first");
        put(
            &root,
            "flows/_commands.toml",
            "[group]\ntest = [\"cargo test\"]\n\n[paths]\ncode = [\"*.rs\", \"*.html\"]\n",
        );
        let changed = build(&load(&[root]), &cache).expect("changed");
        assert_ne!(changed.hash, first.hash);
        let flows = read_flows(&changed.dir).expect("flows");
        assert_eq!(flows.code, ["*.rs", "*.html"]);
    }

    #[test]
    fn the_same_rules_use_the_same_folder_and_changed_rules_get_a_new_one() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path().join("pack");
        pack(&root);
        let cache = dir.path().join("cache");
        let first = build(&load(std::slice::from_ref(&root)), &cache).expect("first");
        fs::write(first.dir.join("marker"), "kept").expect("marker");
        let again = build(&load(std::slice::from_ref(&root)), &cache).expect("again");
        assert_eq!(again, first);
        assert!(first.dir.join("marker").is_file());
        put(
            &root,
            "skills/verify/tools/run.sh",
            "#!/bin/sh\necho changed\n",
        );
        let changed = build(&load(std::slice::from_ref(&root)), &cache).expect("changed");
        assert_ne!(changed.hash, first.hash);
        let old = fs::read_to_string(first.dir.join("skills/verify/tools/run.sh")).expect("old");
        assert!(old.contains("echo ok"), "a session keeps its rules");
        put(&root, "guards/git.toml", &guard("Changed."));
        let third = build(&load(&[root]), &cache).expect("third");
        assert_ne!(third.hash, changed.hash);
    }

    #[test]
    fn prune_removes_old_snapshots_that_no_pane_keeps() {
        let dir = tempfile::tempdir().expect("temp dir");
        let cache = dir.path().join("cache");
        let old = SystemTime::now() - Duration::from_secs(3600);
        for name in ["kept", "unused", ".staging-x"] {
            make_dir(&cache.join(name)).expect("folder");
            fs::File::open(cache.join(name))
                .and_then(|folder| folder.set_modified(old))
                .expect("old");
        }
        make_dir(&cache.join("new")).expect("folder");
        let grace = Duration::from_secs(600);
        let removed = prune(&cache, &[cache.join("kept")], grace).expect("prune");
        assert_eq!(removed, 1);
        let mut left: Vec<String> = fs::read_dir(&cache)
            .expect("cache")
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(left, [".staging-x", "kept", "new"]);
        assert_eq!(
            prune(&dir.path().join("none"), &[], grace).expect("no cache"),
            0
        );
    }

    #[test]
    fn building_rules_that_are_there_makes_the_folder_new_again() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path().join("pack");
        pack(&root);
        let cache = dir.path().join("cache");
        let first = build(&load(std::slice::from_ref(&root)), &cache).expect("first");
        let old = SystemTime::now() - Duration::from_secs(3600);
        fs::File::open(&first.dir)
            .and_then(|folder| folder.set_modified(old))
            .expect("old");
        build(&load(&[root]), &cache).expect("again");
        assert_eq!(
            prune(&cache, &[], Duration::from_secs(600)).expect("prune"),
            0
        );
    }

    #[test]
    fn many_builds_of_the_same_rules_at_once_leave_one_whole_folder() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path().join("pack");
        pack(&root);
        let cache = dir.path().join("cache");
        let rules = load(&[root]);
        let built: Vec<Snapshot> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..8)
                .map(|_| scope.spawn(|| build(&rules, &cache).expect("the snapshot builds")))
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().expect("no panic"))
                .collect()
        });
        assert!(built.iter().all(|snapshot| *snapshot == built[0]));
        let left: Vec<String> = fs::read_dir(&cache)
            .expect("cache")
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(left, vec![built[0].hash.clone()]);
        assert!(read_router(&built[0].dir).is_ok());
        assert!(read_guards(&built[0].dir).is_ok());
        assert!(read_flows(&built[0].dir).is_ok());
    }
}
