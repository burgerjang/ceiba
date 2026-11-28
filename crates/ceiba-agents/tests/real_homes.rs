//! Counts from the real `~/.claude` and `~/.codex` stores; run with `--ignored --nocapture`, prints numbers only.

use ceiba_agents::sessions;
use ceiba_core::{Agent, ScanConfig, Scope, State};
use std::collections::{BTreeMap, HashSet};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

fn transcripts(root: &Path) -> Vec<PathBuf> {
    walkdir::WalkDir::new(root)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_file())
        .map(walkdir::DirEntry::into_path)
        .filter(|path| path.extension().and_then(|e| e.to_str()) == Some("jsonl"))
        .collect()
}

fn has_session_record(path: &Path) -> bool {
    let Ok(file) = std::fs::File::open(path) else {
        return false;
    };
    BufReader::new(file)
        .lines()
        .map_while(Result::ok)
        .any(|line| {
            serde_json::from_str::<serde_json::Value>(&line).is_ok_and(|v| {
                v.get("sessionId").and_then(|id| id.as_str()).is_some()
                    || v.get("type").and_then(|t| t.as_str()) == Some("session_meta")
            })
        })
}

/// Why a transcript that the list scan found is missing from the catalog.
fn catalog_gap(path: &Path) -> &'static str {
    let Ok(bytes) = std::fs::read(path) else {
        return "unreadable";
    };
    let Ok(text) = String::from_utf8(bytes) else {
        return "invalid UTF-8";
    };
    let identity = text
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find_map(|v| {
            let record = if v.get("type").and_then(|t| t.as_str()) == Some("session_meta") {
                v.get("payload").cloned()?
            } else {
                v.get("sessionId")?;
                v
            };
            Some(
                record
                    .get("cwd")
                    .and_then(|c| c.as_str())
                    .map(str::to_owned),
            )
        });
    match identity {
        None => "no identity record",
        Some(None) => "identity record without cwd",
        Some(Some(cwd)) if !Path::new(&cwd).is_absolute() => "relative cwd",
        Some(Some(_)) => "other",
    }
}

#[test]
#[ignore = "reads the real CLI homes of this machine"]
fn real_homes_scan_counts_next_to_transcript_files() {
    let home = PathBuf::from(std::env::var_os("HOME").expect("HOME"));
    let config = ScanConfig {
        codex_dir: home.join(".codex/sessions"),
        claude_dir: home.join(".claude/projects"),
    };
    let found = sessions::scan(&Scope::Global, &config);
    let cache = tempfile::tempdir().unwrap();
    let catalog = sessions::catalog(
        &Scope::Global,
        &config.roots(),
        &State::default(),
        &HashSet::new(),
        &cache.path().join("session-catalog.json"),
        chrono::Utc::now(),
    )
    .unwrap();
    let catalog_files: HashSet<&Path> = catalog
        .active
        .iter()
        .chain(&catalog.archive)
        .map(|s| s.file.as_path())
        .collect();
    for (agent, dir) in [
        (Agent::Claude, &config.claude_dir),
        (Agent::Codex, &config.codex_dir),
    ] {
        let files = transcripts(dir);
        let scanned: Vec<_> = found.iter().filter(|s| s.agent == agent).collect();
        let scanned_files: HashSet<&Path> = scanned.iter().map(|s| s.file.as_path()).collect();
        let mut missing: BTreeMap<&str, usize> = BTreeMap::new();
        for file in &files {
            if scanned_files.contains(file.as_path()) {
                continue;
            }
            let category = if std::fs::metadata(file).map(|m| m.len()).unwrap_or(0) == 0 {
                "empty file"
            } else if !has_session_record(file) {
                "no session record"
            } else {
                "has a session record"
            };
            *missing.entry(category).or_default() += 1;
        }
        let helpers = scanned.iter().filter(|s| s.is_subagent).count();
        let in_subagents_dir = files
            .iter()
            .filter(|f| f.components().any(|c| c.as_os_str() == "subagents"))
            .count();
        let mut catalog_gaps: BTreeMap<&str, usize> = BTreeMap::new();
        for file in &files {
            if scanned_files.contains(file.as_path()) && !catalog_files.contains(file.as_path()) {
                *catalog_gaps.entry(catalog_gap(file)).or_default() += 1;
            }
        }
        let mut per_id: BTreeMap<&str, Vec<bool>> = BTreeMap::new();
        for s in &scanned {
            per_id.entry(s.id.as_str()).or_default().push(s.is_subagent);
        }
        let shared: Vec<_> = per_id.values().filter(|v| v.len() > 1).collect();
        let ids: HashSet<&str> = scanned.iter().map(|s| s.id.as_str()).collect();
        let in_catalog = files
            .iter()
            .filter(|f| catalog_files.contains(f.as_path()))
            .count();
        println!(
            "{}: transcript files {} (in subagents folders {}), scan sessions {} (helpers {}, distinct ids {}), catalog rows {}, not scanned {:?}, scanned but not in catalog {:?}, ids shared by several files {:?}",
            agent.as_str(),
            files.len(),
            in_subagents_dir,
            scanned.len(),
            helpers,
            ids.len(),
            in_catalog,
            missing,
            catalog_gaps,
            shared
        );
    }
    let archived = home.join(".codex/archived_sessions");
    println!(
        "codex archived_sessions transcript files outside the scan root: {}",
        transcripts(&archived).len()
    );
}
