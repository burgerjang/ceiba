//! End-to-end discovery over a mock session tree, plus state wiring.
#![expect(
    clippy::unwrap_used,
    reason = "the helpers of an integration test fail the test by panicking"
)]

use ceiba_agents::sessions::{self, refresh_activity, scan};
use ceiba_core::{Agent, Aggregate, ScanConfig, Scope, Session, State, TokenUsage};
use std::fs;
use std::path::Path;
use tempfile::tempdir;

mod catalog {
    pub use ceiba_agents::sessions::measure_usage;
}

const CODEX_ID: &str = "11111111-2222-7333-8444-555566667777";
const CLAUDE_ID: &str = "99999999-8888-7777-6666-555544443333";

fn write(path: &Path, lines: &[&str]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, lines.join("\n")).unwrap();
}

/// Build a fake Codex + Claude store and return a `ScanConfig` pointing at it.
fn fixture() -> (tempfile::TempDir, ScanConfig) {
    let dir = tempdir().unwrap();
    let codex_dir = dir.path().join("codex");
    let claude_dir = dir.path().join("claude");

    // Codex session in /work, 1,000 total tokens.
    write(
        &codex_dir
            .join("2026/01/02")
            .join(format!("rollout-2026-01-02T20-09-08-{CODEX_ID}.jsonl")),
        &[
            &format!(
                r#"{{"timestamp":"2026-01-02T11:09:19.113Z","type":"session_meta","payload":{{"id":"{CODEX_ID}","timestamp":"2026-01-02T11:09:08.122Z","cwd":"/work"}}}}"#
            ),
            r#"{"timestamp":"2026-01-02T11:10:00Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<x>tag</x> build ceiba"}]}}"#,
            r#"{"timestamp":"2026-01-02T11:11:00Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":600,"cached_input_tokens":100,"output_tokens":400,"total_tokens":1000}}}}"#,
        ],
    );

    // Codex session in a different cwd (/other), 50 total tokens.
    write(
        &codex_dir.join(
            "2026/01/02/rollout-2026-01-02T09-00-00-aaaaaaaa-409a-72a1-8ab7-000000000001.jsonl",
        ),
        &[
            r#"{"type":"session_meta","payload":{"id":"aaaaaaaa-409a-72a1-8ab7-000000000001","timestamp":"2026-01-02T09:00:00Z","cwd":"/other"}}"#,
            r#"{"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":50,"cached_input_tokens":0,"output_tokens":0,"total_tokens":50}}}}"#,
        ],
    );

    // Claude session in /work, usage 2+1080+2209+42463 across two messages.
    write(
        &claude_dir.join("-work").join(format!("{CLAUDE_ID}.jsonl")),
        &[
            &format!(
                r#"{{"type":"user","timestamp":"2026-01-03T02:04:41.130Z","cwd":"/work","sessionId":"{CLAUDE_ID}","message":{{"role":"user","content":"hello claude"}}}}"#
            ),
            r#"{"type":"assistant","timestamp":"2026-01-03T02:05:00Z","message":{"role":"assistant","usage":{"input_tokens":2,"output_tokens":1080,"cache_creation_input_tokens":2209,"cache_read_input_tokens":42463}}}"#,
            r#"{"type":"assistant","timestamp":"2026-01-03T02:06:00Z","message":{"role":"assistant","usage":{"input_tokens":2,"output_tokens":1080,"cache_creation_input_tokens":2209,"cache_read_input_tokens":42463}}}"#,
        ],
    );

    (
        dir,
        ScanConfig {
            codex_dir,
            claude_dir,
        },
    )
}

#[test]
fn global_scope_finds_all_four_agents() {
    let (_d, cfg) = fixture();
    let sessions = scan(&Scope::Global, &cfg);
    assert_eq!(sessions.len(), 3, "expected 2 codex + 1 claude");
}

#[test]
fn working_dir_scope_filters_by_cwd() {
    let (_d, cfg) = fixture();
    let sessions = scan(&Scope::WorkingDir("/work".into()), &cfg);
    // codex + claude are in /work; /other sessions are excluded.
    assert_eq!(sessions.len(), 2);
    assert!(sessions.iter().all(|s| s.cwd == Path::new("/work")));
}

#[test]
fn tokens_are_parsed_per_agent() {
    let (_d, cfg) = fixture();
    let sessions = scan(&Scope::Global, &cfg);
    let agg = Aggregate::of(&sessions);
    assert_eq!(agg.codex.total, 1050, "1000 + 50 codex total");
    let per_msg: u64 = 2 + 1080 + 2209 + 42463;
    assert_eq!(agg.claude.total, per_msg * 2);
    assert_eq!(agg.total.total, 1050 + per_msg * 2);
    assert_eq!(agg.codex_count, 2);
    assert_eq!(agg.claude_count, 1);
}

#[test]
fn title_is_cleaned() {
    let (_d, cfg) = fixture();
    let sessions = scan(&Scope::Global, &cfg);
    let target = sessions.iter().find(|s| s.id == CODEX_ID).unwrap();
    assert_eq!(target.title, "tag build ceiba");
}

#[test]
fn refresh_activity_populates_mtime_and_sorts() {
    let dir = tempdir().unwrap();
    let mut sessions: Vec<Session> = ["a", "b", "c"]
        .iter()
        .map(|name| {
            let file = dir.path().join(format!("{name}.jsonl"));
            fs::write(&file, "x").unwrap();
            Session {
                id: (*name).into(),
                agent: Agent::Codex,
                cwd: std::path::PathBuf::new(),
                file,
                started_at: None,
                last_active: None,
                last_prompt_at: None,
                tokens: TokenUsage::default(),
                title: String::new(),
                archived: false,
                is_subagent: false,
                context_pct: None,
            }
        })
        .collect();

    sessions::refresh_activity(&mut sessions);

    assert!(
        sessions.iter().all(|s| s.last_active.is_some()),
        "mtime populated for every session"
    );
    let times: Vec<_> = sessions.iter().map(|s| s.last_active.unwrap()).collect();
    assert!(
        times.windows(2).all(|w| w[0] >= w[1]),
        "refreshed sessions sorted newest-active first"
    );
}

#[test]
fn codex_tail_finds_token_after_huge_line() {
    // A line over 256 KiB before token_count starts the tail window mid-line; the real record must survive.
    let dir = tempdir().unwrap();
    let codex_dir = dir.path().join("codex");
    let claude_dir = dir.path().join("claude");
    let big_text = "x".repeat(400_000);
    write(
        &codex_dir.join(
            "2026/01/02/rollout-2026-01-02T10-00-00-bbbbbbbb-409a-72a1-8ab7-000000000002.jsonl",
        ),
        &[
            r#"{"type":"session_meta","payload":{"id":"bbbbbbbb-409a-72a1-8ab7-000000000002","timestamp":"2026-01-02T10:00:00Z","cwd":"/work"}}"#,
            &format!(
                r#"{{"type":"response_item","payload":{{"type":"message","role":"user","content":[{{"type":"input_text","text":"{big_text}"}}]}}}}"#
            ),
            r#"{"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":7,"cached_input_tokens":0,"output_tokens":3,"total_tokens":10}}}}"#,
        ],
    );
    let cfg = ScanConfig {
        codex_dir,
        claude_dir,
    };
    let sessions = scan(&Scope::WorkingDir("/work".into()), &cfg);
    let s = sessions
        .iter()
        .find(|s| s.id == "bbbbbbbb-409a-72a1-8ab7-000000000002")
        .expect("session found");
    assert_eq!(
        s.tokens.total, 10,
        "token_count after huge line must be read"
    );
}

#[test]
fn activity_refresh_preserves_usage_and_manual_measurement_ignores_mtime() {
    let dir = tempdir().unwrap();
    let codex = dir.path().join("codex.jsonl");
    write(
        &codex,
        &[
            r#"{"type":"session_meta","payload":{"id":"codex-1","timestamp":"2026-01-02T10:00:00Z","cwd":"/work"}}"#,
            r#"{"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":7,"cached_input_tokens":2,"output_tokens":3,"total_tokens":10}}}}"#,
        ],
    );
    let claude = dir.path().join("claude.jsonl");
    write(
        &claude,
        &[
            r#"{"type":"last-prompt","sessionId":"claude-1"}"#,
            r#"{"type":"assistant","timestamp":"2026-01-03T02:05:00Z","sessionId":"claude-1","cwd":"/work","message":{"role":"assistant","usage":{"input_tokens":2,"output_tokens":5,"cache_creation_input_tokens":11,"cache_read_input_tokens":13}}}"#,
        ],
    );

    let mut sessions = vec![
        Session {
            id: "codex-1".into(),
            agent: Agent::Codex,
            cwd: "/work".into(),
            file: codex,
            started_at: None,
            last_active: None,
            last_prompt_at: None,
            tokens: TokenUsage::default(),
            title: "codex".into(),
            archived: false,
            is_subagent: false,
            context_pct: None,
        },
        Session {
            id: "claude-1".into(),
            agent: Agent::Claude,
            cwd: "/work".into(),
            file: claude,
            started_at: None,
            last_active: None,
            last_prompt_at: None,
            tokens: TokenUsage::default(),
            title: "claude".into(),
            archived: false,
            is_subagent: false,
            context_pct: None,
        },
    ];

    refresh_activity(&mut sessions);
    for session in &mut sessions {
        assert!(session.last_active.is_some());
        assert_eq!(session.tokens, TokenUsage::default());
        let usage = catalog::measure_usage(session).unwrap();
        let (total, cached) = match session.agent {
            Agent::Codex => (10, 2),
            Agent::Claude => (31, 13),
        };
        assert_eq!(usage.tokens.total, total);
        assert_eq!(usage.tokens.cached, cached);
        assert!(!usage.partial);
        session.tokens = usage.tokens;
        session.context_pct = Some(42.0);
    }
    refresh_activity(&mut sessions);
    for session in &sessions {
        let repeated = catalog::measure_usage(session).unwrap();
        assert_eq!(repeated.tokens, session.tokens);
        assert_eq!(session.context_pct, Some(42.0));
    }
}

#[test]
fn activity_refresh_observes_human_prompts_only_for_matching_sources() {
    use std::fs::{File, FileTimes};
    use std::time::{Duration, SystemTime};

    for agent in [Agent::Codex, Agent::Claude] {
        let dir = tempdir().unwrap();
        let path = dir.path().join("session-a.jsonl");
        let mut session = Session {
            id: "session-a".into(),
            agent,
            cwd: "/work".into(),
            file: path.clone(),
            started_at: None,
            last_active: None,
            last_prompt_at: None,
            tokens: TokenUsage {
                total: 123,
                ..TokenUsage::default()
            },
            title: "unchanged".into(),
            archived: true,
            is_subagent: false,
            context_pct: Some(42.0),
        };
        let observed = "2026-01-02T10:00:00Z";
        for (index, (id, cwd, timestamp)) in [
            ("session-a", "/work", observed),
            ("replacement", "/work", "2026-01-02T11:00:00Z"),
            ("session-a", "/elsewhere", "2026-01-02T12:00:00Z"),
            ("session-a", "/work", "2026-01-02T09:00:00Z"),
        ]
        .into_iter()
        .enumerate()
        {
            let records = match agent {
                Agent::Codex => vec![
                    serde_json::json!({"type":"session_meta","payload":{"id":id,"cwd":cwd}}),
                    serde_json::json!({"type":"response_item","timestamp":timestamp,
                        "payload":{"type":"message","role":"user","content":[{"text":"genuine task"}]}}),
                ],
                Agent::Claude => vec![serde_json::json!({"type":"user","sessionId":id,"cwd":cwd,
                        "timestamp":timestamp,"message":{"content":"genuine task"}})],
            };
            fs::write(
                &path,
                records
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
            .unwrap();
            File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_times(
                    FileTimes::new().set_modified(
                        SystemTime::UNIX_EPOCH + Duration::from_secs(index as u64 + 1),
                    ),
                )
                .unwrap();
            refresh_activity(std::slice::from_mut(&mut session));
            assert_eq!(
                session.last_prompt_at,
                Some(observed.parse().unwrap()),
                "{agent:?}, {index}"
            );
            assert_eq!(session.tokens.total, 123);
            assert_eq!(session.context_pct, Some(42.0));
            assert_eq!(session.title, "unchanged");
            assert!(session.archived);
        }
    }
}

#[test]
fn archive_state_merges_into_sessions() {
    let (_d, cfg) = fixture();
    let mut sessions = scan(&Scope::Global, &cfg);
    let mut state = State::default();
    state.set_archived(CODEX_ID, true);
    state.apply(&mut sessions);
    let target = sessions.iter().find(|s| s.id == CODEX_ID).unwrap();
    assert!(target.archived);
    assert!(sessions
        .iter()
        .filter(|s| s.id != CODEX_ID)
        .all(|s| !s.archived));
}

#[test]
fn claude_subagent_transcript_gets_its_own_id_not_the_parents() {
    // A helper transcript under `<session>/subagents/` records its parent's sessionId; its own file name is its id.
    let dir = tempdir().unwrap();
    let claude_dir = dir.path().join("claude");
    const PARENT_ID: &str = "22222222-3333-4444-5555-666677778888";

    write(
        &claude_dir.join("-work").join(format!("{PARENT_ID}.jsonl")),
        &[&format!(
            r#"{{"type":"user","timestamp":"2026-02-01T09:00:00Z","cwd":"/work","sessionId":"{PARENT_ID}","message":{{"role":"user","content":"parent turn"}}}}"#
        )],
    );
    // The helper file is named "agent-sub1" but records the parent's sessionId, like real Claude Code output.
    write(
        &claude_dir
            .join("-work")
            .join(PARENT_ID)
            .join("subagents")
            .join("agent-sub1.jsonl"),
        &[&format!(
            r#"{{"type":"user","timestamp":"2026-02-01T09:05:00Z","cwd":"/work","sessionId":"{PARENT_ID}","isSidechain":true,"message":{{"role":"user","content":"You are TEAM WORKER doing the subtask"}}}}"#
        )],
    );

    let cfg = ScanConfig {
        codex_dir: dir.path().join("codex"),
        claude_dir,
    };
    let sessions = scan(&Scope::Global, &cfg);
    assert_eq!(
        sessions.len(),
        2,
        "the parent and its subagent must be two distinct sessions, not merged into one"
    );

    let parent = sessions.iter().find(|s| s.id == PARENT_ID);
    assert!(parent.is_some(), "the parent keeps its real sessionId");
    assert!(!parent.unwrap().is_subagent);

    let sub = sessions
        .iter()
        .find(|s| s.id != PARENT_ID)
        .expect("the subagent must not collide with the parent's id");
    assert_eq!(
        sub.id, "agent-sub1",
        "a subagent's id comes from its own unique filename, not the shared sessionId field"
    );
    assert!(sub.is_subagent);
}

#[test]
fn claude_agent_name_marks_an_externally_orchestrated_subagent_with_a_novel_title() {
    // An orchestrated helper has its own top-level file and sessionId; only `agentName` on its turns marks it.
    let dir = tempdir().unwrap();
    let claude_dir = dir.path().join("claude");
    const ORCHESTRATED_ID: &str = "33333333-4444-5555-6666-777788889999";

    write(
        &claude_dir
            .join("-work")
            .join(format!("{ORCHESTRATED_ID}.jsonl")),
        &[&format!(
            r#"{{"type":"user","timestamp":"2026-02-02T09:00:00Z","cwd":"/work","sessionId":"{ORCHESTRATED_ID}","isSidechain":false,"agentName":"worker-a","teamName":"session-parent0001","message":{{"role":"user","content":"summarize the notes in /work/scratch"}}}}"#
        )],
    );

    let cfg = ScanConfig {
        codex_dir: dir.path().join("codex"),
        claude_dir,
    };
    let sessions = scan(&Scope::Global, &cfg);
    let worker = sessions
        .iter()
        .find(|s| s.id == ORCHESTRATED_ID)
        .expect("orchestrated subagent session discovered");
    assert!(
        worker.is_subagent,
        "a non-empty agentName must mark a session as a sub-agent even when \
         isSidechain is false and its title matches no known prompt-prefix heuristic"
    );
}

#[test]
fn claude_headless_print_run_is_hidden_unless_it_was_ever_interactive() {
    let dir = tempdir().unwrap();
    let claude_dir = dir.path().join("claude");
    const HEADLESS: &str = "44444444-5555-6666-7777-888899990000";
    const RESUMED: &str = "55555555-6666-7777-8888-999900001111";
    const INTERACTIVE: &str = "66666666-7777-8888-9999-000011112222";
    let line = |id: &str, entry: &str, ts: &str, text: &str| {
        format!(
            r#"{{"type":"user","timestamp":"{ts}","cwd":"/work","sessionId":"{id}","isSidechain":false,"entrypoint":"{entry}","message":{{"role":"user","content":"{text}"}}}}"#
        )
    };
    let path = |id: &str| claude_dir.join("-work").join(format!("{id}.jsonl"));
    write(
        &path(HEADLESS),
        &[
            &line(
                HEADLESS,
                "sdk-cli",
                "2026-02-02T09:00:00Z",
                "post the release note to the team channel once",
            ),
            &line(HEADLESS, "sdk-cli", "2026-02-02T09:00:30Z", "done"),
        ],
    );
    write(
        &path(RESUMED),
        &[
            &line(
                RESUMED,
                "sdk-cli",
                "2026-02-02T09:00:00Z",
                "draft the migration plan",
            ),
            &line(
                RESUMED,
                "cli",
                "2026-02-02T10:00:00Z",
                "continue the plan here",
            ),
        ],
    );
    write(
        &path(INTERACTIVE),
        &[&line(
            INTERACTIVE,
            "cli",
            "2026-02-02T09:00:00Z",
            "review the alert rules",
        )],
    );

    let cfg = ScanConfig {
        codex_dir: dir.path().join("codex"),
        claude_dir,
    };
    let sessions = scan(&Scope::Global, &cfg);
    let hidden = |id: &str| {
        sessions
            .iter()
            .find(|s| s.id == id)
            .unwrap_or_else(|| panic!("{id} discovered"))
            .is_subagent
    };
    assert!(
        hidden(HEADLESS),
        "a run recorded only as `claude -p` is a helper, not a user session"
    );
    assert!(
        !hidden(RESUMED),
        "a headless run later resumed interactively is a user session"
    );
    assert!(!hidden(INTERACTIVE), "an interactive session stays visible");
}

#[test]
fn codex_last_prompt_at_ignores_the_tool_round_trip_that_follows_it() {
    let dir = tempdir().unwrap();
    let codex_dir = dir.path().join("codex");
    const ID: &str = "aaaaaaaa-1111-7222-8333-444455556666";
    write(
        &codex_dir
            .join("2026/03/01")
            .join(format!("rollout-2026-03-01T09-00-00-{ID}.jsonl")),
        &[
            &format!(
                r#"{{"timestamp":"2026-03-01T09:00:00Z","type":"session_meta","payload":{{"id":"{ID}","timestamp":"2026-03-01T09:00:00Z","cwd":"/work"}}}}"#
            ),
            r#"{"timestamp":"2026-03-01T09:01:00Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"add a health check endpoint"}]}}"#,
            // Tool round-trips are function_call items, never a user message, so they are not a fresher prompt.
            r#"{"timestamp":"2026-03-01T09:02:00Z","type":"response_item","payload":{"type":"function_call","name":"shell","arguments":"{}"}}"#,
            r#"{"timestamp":"2026-03-01T09:02:05Z","type":"response_item","payload":{"type":"function_call_output","output":"ok"}}"#,
            r#"{"timestamp":"2026-03-01T09:02:10Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":1,"cached_input_tokens":0,"output_tokens":1,"total_tokens":2}}}}"#,
        ],
    );
    let cfg = ScanConfig {
        codex_dir,
        claude_dir: dir.path().join("claude"),
    };
    let sessions = scan(&Scope::WorkingDir("/work".into()), &cfg);
    let s = sessions.iter().find(|s| s.id == ID).expect("session found");
    assert_eq!(
        s.last_prompt_at.map(|t| t.to_rfc3339()),
        Some("2026-03-01T09:01:00+00:00".to_string()),
        "last_prompt_at must be the user message's own timestamp, not the later tool round-trip"
    );
}

#[test]
fn claude_last_prompt_at_ignores_tool_result_feedback() {
    let dir = tempdir().unwrap();
    let claude_dir = dir.path().join("claude");
    const ID: &str = "bbbbbbbb-2222-7333-8444-555566667777";
    write(
        &claude_dir.join("-work").join(format!("{ID}.jsonl")),
        &[
            &format!(
                r#"{{"type":"user","timestamp":"2026-03-02T10:00:00Z","cwd":"/work","sessionId":"{ID}","message":{{"role":"user","content":"fix the failing deploy"}}}}"#
            ),
            &format!(
                r#"{{"type":"assistant","timestamp":"2026-03-02T10:00:05Z","sessionId":"{ID}","message":{{"role":"assistant","content":[{{"type":"tool_use","id":"tu_1","name":"Bash","input":{{}}}}]}}}}"#
            ),
            // A later tool_result comes back as a user-shaped record and must not count as a prompt.
            &format!(
                r#"{{"type":"user","timestamp":"2026-03-02T10:00:10Z","cwd":"/work","sessionId":"{ID}","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"tu_1","content":"deploy log tail"}}]}}}}"#
            ),
        ],
    );
    let cfg = ScanConfig {
        codex_dir: dir.path().join("codex"),
        claude_dir,
    };
    let sessions = scan(&Scope::WorkingDir("/work".into()), &cfg);
    let s = sessions.iter().find(|s| s.id == ID).expect("session found");
    assert_eq!(
        s.last_prompt_at.map(|t| t.to_rfc3339()),
        Some("2026-03-02T10:00:00+00:00".to_string()),
        "last_prompt_at must be the genuine prompt's timestamp, not the later tool_result feedback"
    );
}

/// A second account keeps its own store; discovery reads every root and never counts one store twice.
mod several_accounts {
    use super::*;
    use ceiba_agents::sessions::scan_roots;
    use ceiba_core::SessionRoot;

    const SECOND_ID: &str = "22222222-3333-7444-8555-666677778888";

    /// A Codex store with exactly one session, standing in for a second account.
    fn second_store(dir: &Path) -> SessionRoot {
        write(
            &dir.join("2026/01/04")
                .join(format!("rollout-2026-01-04T10-00-00-{SECOND_ID}.jsonl")),
            &[
                &format!(
                    r#"{{"timestamp":"2026-01-04T10:00:00Z","type":"session_meta","payload":{{"id":"{SECOND_ID}","timestamp":"2026-01-04T10:00:00Z","cwd":"/work"}}}}"#
                ),
                r#"{"timestamp":"2026-01-04T10:01:00Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"second account"}]}}"#,
            ],
        );
        SessionRoot {
            agent: Agent::Codex,
            dir: dir.to_path_buf(),
        }
    }

    #[test]
    fn sessions_from_every_account_are_found() {
        let (d, cfg) = fixture();
        let second = second_store(&d.path().join("codex-second"));

        let one = scan(&Scope::Global, &cfg);
        let mut roots = cfg.roots();
        roots.push(second);
        let both = scan_roots(&Scope::Global, &roots);

        assert_eq!(
            both.len(),
            one.len() + 1,
            "the second account's session never surfaced"
        );
        assert!(
            both.iter().any(|s| s.id == SECOND_ID),
            "found {:?}",
            both.iter().map(|s| &s.id).collect::<Vec<_>>()
        );
    }

    #[test]
    fn two_accounts_naming_one_store_do_not_double_it() {
        let (_d, cfg) = fixture();
        let once = scan(&Scope::Global, &cfg);

        let mut roots = cfg.roots();
        roots.extend(cfg.roots());
        let twice = scan_roots(&Scope::Global, &roots);

        assert_eq!(
            twice.len(),
            once.len(),
            "the same store was walked twice, so every session appeared twice"
        );
    }

    #[test]
    fn scanning_one_account_still_finds_what_it_always_did() {
        let (_d, cfg) = fixture();
        let via_cfg = scan(&Scope::Global, &cfg);
        let via_roots = scan_roots(&Scope::Global, &cfg.roots());
        assert_eq!(
            via_cfg.iter().map(|s| &s.id).collect::<Vec<_>>(),
            via_roots.iter().map(|s| &s.id).collect::<Vec<_>>()
        );
    }
}
