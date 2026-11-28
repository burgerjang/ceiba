//! Context sync between the lanes of a handoff thread or a topic: who the peers are, what is new, and the marks to record.

use crate::handoff::{self, PeerDelta};
use ceiba_core::{Session, State};
use std::path::{Path, PathBuf};

/// The label a handoff target inherits from its source: `(handoff)` in front, added once.
pub fn handoff_label(label: &str) -> Option<String> {
    let label = label.trim();
    if label.is_empty() {
        None
    } else if label.starts_with("(handoff)") {
        Some(label.to_string())
    } else {
        Some(format!("(handoff){label}"))
    }
}

/// Read each peer from its mark and keep only the peers with something new.
pub fn deltas_for(marks: Vec<(Session, u64)>) -> Vec<PeerDelta> {
    marks
        .into_iter()
        .filter_map(|(peer, mark)| handoff::extract_transcript_delta(&peer, mark))
        .collect()
}

/// The category of a session, or of its thread root when the session has none.
pub fn category_of_session(state: &State, id: &str) -> Option<String> {
    if let Some(c) = state.category_of(id) {
        return Some(c.to_string());
    }
    state.category_of(state.thread_root(id)).map(str::to_string)
}

/// The other sessions with the same handoff thread root as `id`.
pub fn thread_peer_sessions(state: &State, sessions: &[Session], id: &str) -> Vec<Session> {
    let root = state.thread_root(id);
    sessions
        .iter()
        .filter(|s| s.id != id && state.thread_root(&s.id) == root)
        .cloned()
        .collect()
}

/// The other sessions in the same category as `id`; a handoff lane counts through its thread root.
pub fn category_peer_sessions(state: &State, sessions: &[Session], id: &str) -> Vec<Session> {
    let Some(cat) = category_of_session(state, id) else {
        return Vec::new();
    };
    sessions
        .iter()
        .filter(|s| s.id != id && category_of_session(state, &s.id).as_deref() == Some(&cat))
        .cloned()
        .collect()
}

/// What each category peer of `id` wrote after the mark `id` last received.
pub fn category_deltas(state: &State, sessions: &[Session], id: &str) -> Vec<PeerDelta> {
    let marks = category_peer_sessions(state, sessions, id)
        .into_iter()
        .map(|p| {
            let m = state.sync_mark(id, &p.id);
            (p, m)
        })
        .collect();
    deltas_for(marks)
}

/// True when `id` has peers and has never received a thread sync.
pub fn thread_sync_needed(state: &State, id: &str, peers: &[Session]) -> bool {
    !peers.is_empty() && !state.thread_synced.contains(id)
}

/// A sync ready to type into the target pane, and what to record once it is delivered.
pub struct PeerSync {
    /// The session that receives the input.
    pub target: String,
    /// The bytes to type, ending with a carriage return.
    pub input: Vec<u8>,
    pub artifact: PathBuf,
    /// True for a thread sync, which runs once per target.
    pub thread: bool,
    /// Peer id and the new mark, for a category sync.
    pub advance: Vec<(String, u64)>,
}

/// The thread sync for `target`, or `None` when it already ran, it has no peers, or no peer is readable.
pub fn thread_sync(state: &State, sessions: &[Session], target: &Session) -> Option<PeerSync> {
    thread_sync_in(&handoff::handoff_dir(), state, sessions, target)
}

fn thread_sync_in(
    dir: &Path,
    state: &State,
    sessions: &[Session],
    target: &Session,
) -> Option<PeerSync> {
    let peers = thread_peer_sessions(state, sessions, &target.id);
    if !thread_sync_needed(state, &target.id, &peers) {
        return None;
    }
    let prepared = handoff::prepare_thread_sync_input_in(dir, target, &peers).ok()?;
    Some(PeerSync {
        target: target.id.clone(),
        input: prepared.input,
        artifact: prepared.artifact,
        thread: true,
        advance: Vec::new(),
    })
}

/// The category sync for `target`, or `None` when it has no category, auto sync is off and `force` is false, or no peer has anything new.
pub fn category_sync(
    state: &State,
    sessions: &[Session],
    target: &Session,
    force: bool,
) -> Option<PeerSync> {
    category_sync_in(&handoff::handoff_dir(), state, sessions, target, force)
}

fn category_sync_in(
    dir: &Path,
    state: &State,
    sessions: &[Session],
    target: &Session,
    force: bool,
) -> Option<PeerSync> {
    let cat = category_of_session(state, &target.id)?;
    if !force && !state.category_auto_sync(&cat) {
        return None;
    }
    let deltas = category_deltas(state, sessions, &target.id);
    if deltas.is_empty() {
        return None;
    }
    let name = state.category_name(&cat).unwrap_or("(unnamed)");
    let prepared = handoff::prepare_category_sync_input_in(dir, target, name, &deltas).ok()?;
    Some(PeerSync {
        target: target.id.clone(),
        input: prepared.input,
        artifact: prepared.artifact,
        thread: false,
        advance: deltas
            .iter()
            .map(|d| (d.session.id.clone(), d.new_len))
            .collect(),
    })
}

/// Record a delivered sync: the thread mark and every peer's new byte mark. Call it only after the input reached the pane.
pub fn acknowledge(state: &mut State, sync: &PeerSync) {
    if sync.thread {
        state.thread_synced.insert(sync.target.clone());
    }
    for (peer, len) in &sync.advance {
        state.set_sync_mark(&sync.target, peer, *len);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ceiba_core::{Agent, TokenUsage};
    use std::fmt::Write as _;

    fn session(id: &str, agent: Agent) -> Session {
        Session {
            id: id.into(),
            agent,
            cwd: PathBuf::new(),
            file: PathBuf::new(),
            started_at: None,
            last_active: Some(chrono::Utc::now()),
            last_prompt_at: None,
            tokens: TokenUsage::default(),
            title: id.into(),
            archived: false,
            is_subagent: false,
            context_pct: None,
        }
    }

    fn categorize(state: &mut State, name: &str, ids: &[&str]) -> String {
        let cat = state
            .create_category(name, chrono::Utc::now())
            .expect("non-blank name");
        for id in ids {
            assert!(state.assign_category(id, &cat), "assign {id}");
        }
        cat
    }

    fn write_claude_transcript(dir: &Path, id: &str, turns: &[(&str, &str)]) -> PathBuf {
        let path = dir.join(format!("{id}.jsonl"));
        let mut out = String::new();
        for (role, text) in turns {
            let _ = write!(
                out,
                r#"{{"type":"{role}","message":{{"role":"{role}","content":[{{"type":"text","text":"{text}"}}]}}}}"#
            );
            out.push('\n');
        }
        std::fs::write(&path, out).unwrap();
        path
    }

    #[test]
    fn handoff_label_prefixes_once() {
        assert_eq!(
            handoff_label("msk cohome").as_deref(),
            Some("(handoff)msk cohome")
        );
        assert_eq!(
            handoff_label("(handoff)msk cohome").as_deref(),
            Some("(handoff)msk cohome")
        );
        assert_eq!(handoff_label("   "), None);
    }

    #[test]
    fn thread_sync_needed_fires_once_then_stays_quiet_even_as_peer_keeps_working() {
        let mut state = State::default();
        let mut peer = session("main-session", Agent::Claude);
        assert!(
            thread_sync_needed(&state, "handoff-target", std::slice::from_ref(&peer)),
            "never synced before: the first entry should sync"
        );
        acknowledge(
            &mut state,
            &PeerSync {
                target: "handoff-target".into(),
                input: Vec::new(),
                artifact: PathBuf::new(),
                thread: true,
                advance: Vec::new(),
            },
        );
        peer.last_active = Some(chrono::Utc::now() + chrono::Duration::hours(1));
        assert!(
            !thread_sync_needed(&state, "handoff-target", &[peer]),
            "already synced once: must not re-fire on later re-entries"
        );
    }

    #[test]
    fn thread_sync_needed_stays_quiet_across_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        let mut state = State::default();
        state.thread_synced.insert("handoff-target".to_string());
        state.save_to(&path).unwrap();
        let state = State::load_from(&path);
        let peers = vec![session("main-session", Agent::Claude)];
        assert!(!thread_sync_needed(&state, "handoff-target", &peers));
    }

    #[test]
    fn category_peers_need_no_handoff_link_between_them() {
        let sessions = vec![session("a", Agent::Codex), session("b", Agent::Claude)];
        let mut state = State::default();
        categorize(&mut state, "topic", &["a", "b"]);
        assert!(thread_peer_sessions(&state, &sessions, "b").is_empty());
        let peers = category_peer_sessions(&state, &sessions, "b");
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].id, "a");
    }

    #[test]
    fn a_handoff_lane_inherits_its_roots_category_for_peering() {
        let now = chrono::Utc::now();
        let sessions = vec![
            session("p", Agent::Codex),
            session("c", Agent::Claude),
            session("solo", Agent::Codex),
        ];
        let mut state = State::default();
        state.set_handoff_link("c", "p", PathBuf::from("artifact.md"), now);
        categorize(&mut state, "topic", &["p", "solo"]);
        assert_eq!(
            category_of_session(&state, "c"),
            category_of_session(&state, "p"),
            "a lane follows its root into the topic"
        );
        let ids: Vec<String> = category_peer_sessions(&state, &sessions, "c")
            .into_iter()
            .map(|s| s.id)
            .collect();
        assert!(ids.contains(&"p".to_string()) && ids.contains(&"solo".to_string()));
        let thread: Vec<String> = thread_peer_sessions(&state, &sessions, "c")
            .into_iter()
            .map(|s| s.id)
            .collect();
        assert_eq!(thread, ["p"]);
    }

    #[test]
    fn an_uncategorized_session_has_no_category_peers() {
        let sessions = vec![session("a", Agent::Codex), session("b", Agent::Claude)];
        let state = State::default();
        assert!(category_peer_sessions(&state, &sessions, "a").is_empty());
        assert!(category_of_session(&state, "a").is_none());
    }

    #[test]
    fn a_second_sync_with_no_peer_activity_produces_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let mut a = session("a", Agent::Claude);
        a.file = write_claude_transcript(
            dir.path(),
            "a",
            &[("user", "first task"), ("assistant", "done")],
        );
        let sessions = vec![a, session("b", Agent::Claude)];
        let mut state = State::default();
        categorize(&mut state, "topic", &["a", "b"]);

        let first = category_deltas(&state, &sessions, "b");
        assert_eq!(first.len(), 1, "peer a has unseen content");
        assert!(first[0].added_bytes > 0);
        for d in &first {
            state.set_sync_mark("b", &d.session.id, d.new_len);
        }
        assert!(category_deltas(&state, &sessions, "b").is_empty());
    }

    #[test]
    fn only_new_bytes_are_included_after_the_peer_advances() {
        let dir = tempfile::tempdir().unwrap();
        let mut a = session("a", Agent::Claude);
        a.file = write_claude_transcript(dir.path(), "a", &[("user", "ALPHA")]);
        let path = a.file.clone();
        let sessions = vec![a, session("b", Agent::Claude)];
        let mut state = State::default();
        categorize(&mut state, "topic", &["a", "b"]);

        let first = category_deltas(&state, &sessions, "b");
        state.set_sync_mark("b", "a", first[0].new_len);
        let mut extra = std::fs::read_to_string(&path).unwrap();
        extra.push_str(
            r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"BRAVO"}]}}"#,
        );
        extra.push('\n');
        std::fs::write(&path, extra).unwrap();

        let second = category_deltas(&state, &sessions, "b");
        assert_eq!(second.len(), 1);
        assert!(second[0].text.contains("BRAVO"), "{}", second[0].text);
        assert!(!second[0].text.contains("ALPHA"), "{}", second[0].text);
        assert!(!second[0].reset);
    }

    #[test]
    fn a_shrunk_peer_transcript_falls_back_to_a_full_read() {
        let dir = tempfile::tempdir().unwrap();
        let mut a = session("a", Agent::Claude);
        a.file = write_claude_transcript(dir.path(), "a", &[("user", "REWRITTEN")]);
        let sessions = vec![a, session("b", Agent::Claude)];
        let mut state = State::default();
        categorize(&mut state, "topic", &["a", "b"]);
        state.set_sync_mark("b", "a", 10_000_000);
        let deltas = category_deltas(&state, &sessions, "b");
        assert_eq!(deltas.len(), 1, "must not silently skip a rewritten peer");
        assert!(deltas[0].reset);
        assert!(deltas[0].text.contains("REWRITTEN"));
    }

    #[test]
    fn category_sync_returns_input_once_and_acknowledge_records_the_marks() {
        let dir = tempfile::tempdir().unwrap();
        let mut a = session("a", Agent::Codex);
        a.file = dir.path().join("a.jsonl");
        std::fs::write(
            &a.file,
            "{\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"CHARLIE\"}]}}\n",
        )
        .unwrap();
        let b = session("b", Agent::Claude);
        let sessions = vec![a, b.clone()];
        let mut state = State::default();
        let cat = categorize(&mut state, "topic", &["a", "b"]);
        let handoffs = dir.path().join("handoffs");

        state.set_category_auto_sync(&cat, false);
        assert!(category_sync_in(&handoffs, &state, &sessions, &b, false).is_none());
        let sync = category_sync_in(&handoffs, &state, &sessions, &b, true).unwrap();
        let text = String::from_utf8(sync.input.clone()).unwrap();
        assert!(text.starts_with("Ceiba category sync for this claude session."));
        assert!(text.contains("\"topic\" category"));
        assert!(text.contains("CHARLIE"));
        assert!(text.ends_with('\r'));
        assert!(sync.artifact.starts_with(&handoffs));
        assert_eq!(sync.advance.len(), 1);

        acknowledge(&mut state, &sync);
        assert_eq!(state.sync_mark("b", "a"), sync.advance[0].1);
        assert!(!state.thread_synced.contains("b"));
        assert!(category_sync_in(&handoffs, &state, &sessions, &b, true).is_none());
    }

    #[test]
    fn thread_sync_returns_input_once_and_acknowledge_records_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut root = session("root", Agent::Claude);
        root.file = write_claude_transcript(dir.path(), "root", &[("user", "DELTA")]);
        let lane = session("lane", Agent::Codex);
        let sessions = vec![root, lane.clone()];
        let mut state = State::default();
        state.set_handoff_link(
            "lane",
            "root",
            PathBuf::from("artifact.md"),
            chrono::Utc::now(),
        );
        let handoffs = dir.path().join("handoffs");

        let sync = thread_sync_in(&handoffs, &state, &sessions, &lane).unwrap();
        let text = String::from_utf8(sync.input.clone()).unwrap();
        assert!(text.starts_with("Ceiba thread sync for this codex session."));
        assert!(text.contains("DELTA"));
        assert!(sync.thread && sync.advance.is_empty());

        acknowledge(&mut state, &sync);
        assert!(thread_sync_in(&handoffs, &state, &sessions, &lane).is_none());
    }
}
