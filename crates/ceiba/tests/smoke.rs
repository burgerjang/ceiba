//! Smoke tests: the real `ceiba` binary in a pty, over a temporary home, with fake `claude` and `codex` programs.

mod support;

use std::path::Path;
use std::time::Duration;

use support::screen::{
    Ceiba, CTRL_D, CTRL_Q, CTRL_W, CTRL_X, CTRL_Z, DOWN, ENTER, ESC, RESCAN, RIGHT, SHIFT_TAB,
    STEP, TAB, WELCOME,
};
use support::world::{Launch, World};

const CLAUDE_A: &str = "11111111-aaaa-4aaa-8aaa-000000000001";
const CODEX_B: &str = "22222222-bbbb-7bbb-8bbb-000000000002";
const CLAUDE_C: &str = "33333333-cccc-4ccc-8ccc-000000000003";
const CLAUDE_OLD: &str = "44444444-dddd-4ddd-8ddd-000000000004";
const CLAUDE_NEW: &str = "55555555-eeee-4eee-8eee-000000000005";

const ALFA: &str = "Alfa webhook retries";
const BRAVO: &str = "Bravo deploy review";
const CHARLIE: &str = "Charlie billing export";
const DELTA: &str = "Delta old cleanup";

const GREEN: vt100::Color = vt100::Color::Rgb(0x8f, 0xd3, 0xa0);
const YELLOW: vt100::Color = vt100::Color::Rgb(0xf1, 0xcb, 0x76);
const DIM: vt100::Color = vt100::Color::Rgb(0x6f, 0x7a, 0x90);
const INK: vt100::Color = vt100::Color::Rgb(0x17, 0x1a, 0x21);

const SPINNER: [&str; 8] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧"];

const EVENTS: [&str; 7] = [
    "SessionStart",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "PermissionRequest",
    "Stop",
    "SessionEnd",
];

fn minutes(count: i64) -> chrono::Duration {
    chrono::Duration::minutes(count)
}

/// A Claude Code session `Alfa` and an older Codex session `Bravo`, both in the work folder.
fn two() -> World {
    two_in(World::new())
}

fn two_in(world: World) -> World {
    world.claude_session(CLAUDE_A, ALFA, &world.work, minutes(5));
    world.codex_session(CODEX_B, BRAVO, &world.work, minutes(10));
    world
}

/// Presses enter on the selected row and waits for its pane.
fn open_selected(ceiba: &mut Ceiba, world: &World, count: usize) -> Launch {
    ceiba.key(ENTER);
    let launch = world.wait_launches(count).remove(count - 1);
    ceiba.expect(&format!("PANE-READY {}", launch.pane));
    launch
}

/// Fills the new-session dialog: `cli` moves the CLI choice, `permission` moves the permission choice.
fn new_session(ceiba: &mut Ceiba, cli: usize, permission: usize, label: &str) {
    new_session_in(ceiba, None, cli, permission, label);
}

/// Pastes `text` the way a terminal with bracketed paste sends it.
fn paste(ceiba: &mut Ceiba, text: &str) {
    ceiba.key(format!("\x1b[200~{text}\x1b[201~").as_bytes());
}

/// Fills the new-session form and starts the session: the CLI, the folder when one is given (pasted on the folder line), the permission and the label.
fn new_session_in(
    ceiba: &mut Ceiba,
    folder: Option<&Path>,
    cli: usize,
    permission: usize,
    label: &str,
) {
    ceiba.expect("New session");
    for _ in 0..cli {
        ceiba.key(RIGHT);
    }
    ceiba.key(TAB);
    ceiba.key(TAB);
    if let Some(folder) = folder {
        paste(ceiba, &folder.display().to_string());
        let name = folder
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        ceiba.wait("the pasted folder", STEP, |text| {
            text.lines().any(|line| {
                line.contains("Folder") && line.contains("( ) home") && line.contains(&name)
            })
        });
    }
    ceiba.key(TAB);
    for _ in 0..permission {
        ceiba.key(RIGHT);
    }
    ceiba.key(TAB);
    ceiba.send(label.as_bytes());
    ceiba.expect(&format!("{label}▌"));
    ceiba.key(ENTER);
}

fn wait_dead(launch: &Launch) {
    let started = std::time::Instant::now();
    while launch.alive() {
        assert!(
            started.elapsed() < STEP,
            "the pane process {} still runs",
            launch.pid()
        );
        std::thread::sleep(Duration::from_millis(30));
    }
}

fn header(ceiba: &Ceiba) -> String {
    ceiba.line("active of").unwrap_or_default()
}

/// True when a list row says its session is not open: the STATE column holds only `·`.
fn not_open(line: &str) -> bool {
    line.split_whitespace().any(|word| word == "·")
}

/// True when the top line counts `active` of `total` sessions and `open` panes that need nothing.
fn counted(header: &str, active: usize, total: usize, open: usize) -> bool {
    header.contains(&format!("{active} active of {total} "))
        && header.contains(&format!(" {open} open "))
}

// The list.

/// The list shows the sessions of both CLIs in every workspace, newest first; `w` narrows it to one workspace.
#[test]
fn the_list_shows_every_workspace_and_w_narrows_it_to_one() {
    let world = two();
    world.claude_session(CLAUDE_C, CHARLIE, &world.root.join("elsewhere"), minutes(3));
    let mut ceiba = Ceiba::list(&world, &[]);
    let text = ceiba.expect(ALFA);
    assert!(
        header(&ceiba).contains(&format!("started in {}", world.work.display())),
        "{text}"
    );
    assert!(counted(&header(&ceiba), 3, 3, 0), "{text}");
    assert!(text.contains(BRAVO) && text.contains(CHARLIE), "{text}");
    assert!(text.contains(" recent ─"), "{text}");
    let alfa = ceiba.line(ALFA).expect("row");
    assert!(
        alfa.contains("    claude") && alfa.contains("default") && not_open(&alfa),
        "{alfa}"
    );
    let bravo = ceiba.line(BRAVO).expect("row");
    assert!(bravo.contains("codex") && not_open(&bravo), "{bravo}");
    let charlie = ceiba.line(CHARLIE).expect("row");
    assert!(
        charlie.contains(" ▸   claude") && charlie.contains("elsewhere"),
        "the newest session of any workspace comes first: {charlie}"
    );
    let at = |title: &str| text.find(title).expect("title");
    assert!(
        at(CHARLIE) < at(ALFA) && at(ALFA) < at(BRAVO),
        "newest first\n{text}"
    );
    assert!(
        text.contains("enter  open") && text.contains(" usage ─"),
        "{text}"
    );
    ceiba.key(b"w");
    ceiba.expect("every workspace");
    ceiba.key(world.work.display().to_string().as_bytes());
    ceiba.key(b"\r");
    let text = ceiba.wait("one workspace", STEP, |text| !text.contains(CHARLIE));
    assert!(
        header(&ceiba).contains(&format!("workspace {}", world.work.display())),
        "{text}"
    );
    assert!(counted(&header(&ceiba), 2, 2, 0), "{text}");
    assert!(text.contains(ALFA) && text.contains(BRAVO), "{text}");
    ceiba.quit();
    assert!(world.launches().is_empty());
}

/// The TOKENS column says `not measured` until `r` in the usage dialog measures the transcripts.
#[test]
fn the_tokens_column_shows_the_tokens_of_each_transcript() {
    let world = two();
    let mut ceiba = Ceiba::list(&world, &[]);
    ceiba.wait("not measured", STEP, |text| {
        text.lines()
            .any(|line| line.contains(ALFA) && line.contains("not measured"))
    });
    ceiba.key(b"r");
    ceiba.key(DOWN);
    ceiba.key(b"r");
    ceiba.wait("token counts", RESCAN, |text| {
        text.lines()
            .any(|line| line.contains(ALFA) && line.contains(" 3k "))
            && text
                .lines()
                .any(|line| line.contains(BRAVO) && line.contains(" 900 "))
    });
}

/// `ceiba --all` shows the sessions of every folder.
#[test]
fn all_shows_the_sessions_of_every_folder() {
    let world = two();
    world.claude_session(CLAUDE_C, CHARLIE, &world.root.join("elsewhere"), minutes(3));
    let ceiba = Ceiba::list(&world, &["--all"]);
    let text = ceiba.expect(CHARLIE);
    assert!(text.contains(ALFA) && text.contains(BRAVO), "{text}");
    assert!(header(&ceiba).contains("all workspaces"), "{text}");
    assert!(header(&ceiba).contains("3 active of 3"), "{text}");
}

/// Started in the home folder, the list shows every folder.
#[test]
fn started_in_the_home_folder_the_list_shows_every_folder() {
    let world = two();
    world.claude_session(CLAUDE_C, CHARLIE, &world.root.join("elsewhere"), minutes(3));
    let mut ceiba = Ceiba::start_in(&world, &world.home, &[]);
    let text = ceiba.expect(WELCOME);
    assert!(text.contains("▸ everything"), "{text}");
    ceiba.send(ENTER);
    let text = ceiba.expect(CHARLIE);
    assert!(header(&ceiba).contains("all workspaces"), "{text}");
}

/// An empty store says how to start a session.
#[test]
fn an_empty_store_says_how_to_start() {
    let world = World::new();
    let ceiba = Ceiba::list(&world, &[]);
    let text = ceiba.expect("No session here. Press n to start one.");
    assert!(counted(&header(&ceiba), 0, 0, 0), "{text}");
}

/// `q` on the list quits and starts nothing.
#[test]
fn q_on_the_list_quits_without_starting_a_session() {
    let world = two();
    let mut ceiba = Ceiba::list(&world, &[]);
    ceiba.expect(ALFA);
    ceiba.quit();
    assert!(world.launches().is_empty());
}

/// `q` ends the sessions that are open.
#[test]
fn q_quits_and_ends_the_open_sessions() {
    let world = two();
    let mut ceiba = Ceiba::list(&world, &[]);
    let launch = open_selected(&mut ceiba, &world, 1);
    ceiba.key(CTRL_X);
    ceiba.expect("active of");
    ceiba.quit();
    wait_dead(&launch);
}

/// `?` shows the keys.
#[test]
fn question_mark_shows_the_keys() {
    let world = two();
    let mut ceiba = Ceiba::list(&world, &[]);
    ceiba.key(b"?");
    let text = ceiba.expect("ctrl-z one pane or all panes");
    assert!(text.contains("state:    ● working  ! needs you"), "{text}");
    ceiba.key(ESC);
    ceiba.expect_gone("ctrl-z one pane or all panes");
}

/// A narrow terminal drops the TOKENS, ACCOUNT and STAGE columns, in that order, and keeps the title and the state.
#[test]
fn a_narrow_terminal_drops_columns_and_keeps_the_title() {
    let world = two();
    let mut ceiba = Ceiba::list(&world, &[]);
    ceiba.expect("TOKENS");
    ceiba.resize(30, 75);
    ceiba.wait("narrow list", STEP, |text| {
        !text.contains("TOKENS")
            && !text.contains("ACCOUNT")
            && !text.contains("STAGE")
            && text
                .lines()
                .any(|line| line.contains("TITLE") && line.contains("STATE"))
            && text
                .lines()
                .any(|line| line.contains(ALFA) && not_open(line))
    });
    ceiba.resize(40, 140);
    ceiba.expect("TOKENS");
}

// The first start.

/// The first screen shows once; Ceiba reads no folder of another session manager, even when one is there.
#[test]
fn the_first_start_shows_once_and_reads_no_other_program() {
    let world = two();
    let other = world.home.join(".mindplayer");
    std::fs::create_dir_all(&other).expect("other folder");
    let state = serde_json::json!({ "labels": { CLAUDE_A: "A label from elsewhere" } });
    std::fs::write(other.join("state.json"), state.to_string()).expect("other state");
    let mut ceiba = Ceiba::start(&world, &[]);
    let text = ceiba.expect(WELCOME);
    assert!(!text.to_lowercase().contains("mindplayer"), "{text}");
    ceiba.send(b"\r");
    let text = ceiba.expect(ALFA);
    assert!(
        !text.contains("A label from elsewhere") && text.contains(BRAVO),
        "{text}"
    );
    ceiba.quit();
    assert!(!world.data.join("state.json").exists());
    let ceiba = Ceiba::start(&world, &[]);
    let text = ceiba.expect("active of");
    assert!(!text.contains(WELCOME), "shown a second time\n{text}");
}

// Open and resume.

/// Enter resumes a Claude Code session in its folder with the plugin folder of the rules.
#[test]
fn enter_resumes_a_claude_session_in_its_folder_with_the_rules_attached() {
    let world = two();
    let mut ceiba = Ceiba::list(&world, &[]);
    let launch = open_selected(&mut ceiba, &world, 1);
    assert_eq!(launch.program, "claude");
    assert!(launch.has(&["--resume", CLAUDE_A]), "{launch:?}");
    let settings: serde_json::Value =
        serde_json::from_str(launch.after("--settings").expect("--settings")).expect("JSON");
    assert_eq!(settings["tui"], "fullscreen", "{launch:?}");
    assert!(
        settings["permissions"]["allow"][0].is_string(),
        "{launch:?}"
    );
    assert!(!launch.has(&["--permission-mode"]), "{launch:?}");
    let plugin = Path::new(launch.after("--plugin-dir").expect("--plugin-dir"));
    assert!(plugin.join("hooks/hooks.json").is_file(), "{launch:?}");
    assert!(plugin.join(".claude-plugin/plugin.json").is_file());
    assert_eq!(launch.get("pwd"), world.work.to_string_lossy());
    assert_eq!(launch.get("CEIBA_HOME"), world.data.to_string_lossy());
    assert!(Path::new(launch.get("CEIBA_RULES")).is_dir(), "{launch:?}");
    assert_eq!(
        launch.get("size"),
        "32 109",
        "beside the navigator, right of the R3 rail, above the usage of two accounts"
    );
    let text = ceiba.expect("claude · default · CLI default");
    assert!(
        text.contains(&format!("▸1 ○ {ALFA}")) && text.contains("idle · claude · default"),
        "the navigator shows the idle pane\n{text}"
    );
    assert!(text.contains("ctrl-x  list"), "{text}");
    assert!(text.contains(" no playbook"), "{text}");
}

/// Enter resumes a Codex session with `resume <id>` and one `-c hooks.<event>` for each event.
#[test]
fn enter_resumes_a_codex_session_with_its_hook_config() {
    let world = two();
    let mut ceiba = Ceiba::list(&world, &[]);
    ceiba.key(DOWN);
    let launch = open_selected(&mut ceiba, &world, 1);
    assert_eq!(launch.program, "codex");
    assert_eq!(&launch.args[..2], ["resume", CODEX_B]);
    for event in EVENTS {
        let at = launch
            .args
            .iter()
            .position(|arg| arg.starts_with(&format!("hooks.{event}=")))
            .unwrap_or_else(|| panic!("no hook config for {event}: {launch:?}"));
        assert_eq!(launch.args[at - 1], "-c");
    }
    assert_eq!(
        launch.get("CODEX_HOME"),
        world.home.join(".codex").to_string_lossy()
    );
    assert_eq!(launch.get("pwd"), world.work.to_string_lossy());
    ceiba.expect("codex · default · CLI default");
}

/// Enter on a session that is already open goes back to its pane and starts nothing new; `ctrl-x` on the list does the same.
#[test]
fn enter_on_an_open_session_goes_back_to_its_pane() {
    let world = two();
    let mut ceiba = Ceiba::list(&world, &[]);
    let launch = open_selected(&mut ceiba, &world, 1);
    ceiba.key(CTRL_X);
    ceiba.expect("active of");
    let text = ceiba.wait("the open row", STEP, |text| {
        text.lines()
            .any(|line| line.contains(ALFA) && line.contains("○ idle"))
    });
    assert!(counted(&header(&ceiba), 2, 2, 1), "{text}");
    ceiba.key(ENTER);
    ceiba.expect(&format!("PANE-READY {}", launch.pane));
    ceiba.key(CTRL_X);
    ceiba.expect("active of");
    ceiba.key(CTRL_X);
    ceiba.expect(&format!("PANE-READY {}", launch.pane));
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(world.launches().len(), 1);
}

// New sessions.

/// `n` starts a Claude Code session in the home folder with the chosen permission, the label as its title and the rules.
#[test]
fn n_starts_a_claude_session_with_the_chosen_permission_and_label() {
    let world = two();
    let mut ceiba = Ceiba::list(&world, &[]);
    ceiba.key(b"n");
    let text = ceiba.expect("New session");
    assert!(text.contains("(•) Claude Code   ( ) Codex"), "{text}");
    assert!(text.contains("(•) default"), "{text}");
    assert!(
        text.contains("(•) CLI default         asks the way your CLI is set up"),
        "{text}"
    );
    assert!(
        text.contains("( ) bypassPermissions   never asks"),
        "{text}"
    );
    assert!(text.contains("(•) home ~   ( ) choose…"), "{text}");
    assert!(text.contains("Rules          ceiba 0.0.1"), "{text}");
    assert!(text.contains(" enter  start"), "{text}");
    new_session(&mut ceiba, 0, 2, "Smoke claude label");
    let launch = world.wait_launches(1).remove(0);
    ceiba.expect(&format!("PANE-READY {}", launch.pane));
    assert_eq!(launch.program, "claude");
    assert!(
        launch.has(&["--permission-mode", "acceptEdits"]),
        "{launch:?}"
    );
    assert!(!launch.has(&["--resume"]), "{launch:?}");
    assert!(launch.after("--plugin-dir").is_some(), "{launch:?}");
    assert_eq!(launch.get("pwd"), world.home.to_string_lossy());
    let text = ceiba.expect("claude · default · acceptEdits");
    assert!(text.contains("▸1 ○ Smoke claude label"), "{text}");
}

/// `n` with the CLI moved to Codex starts Codex with the sandbox arguments, and its `SessionStart` hook writes the pane status.
#[test]
fn n_starts_a_codex_session_whose_session_start_hook_reports() {
    let world = World::new().with_hooks();
    let mut ceiba = Ceiba::list(&world, &[]);
    ceiba.key(b"n");
    ceiba.expect("New session");
    ceiba.key(RIGHT);
    ceiba.expect("( ) Claude Code   (•) Codex");
    ceiba.expect("( ) read-only");
    new_session(&mut ceiba, 0, 1, "Smoke codex label");
    let launch = world.wait_launches(1).remove(0);
    ceiba.expect(&format!("PANE-READY {}", launch.pane));
    assert_eq!(launch.program, "codex");
    assert!(
        launch.has(&["--sandbox", "read-only", "--ask-for-approval", "on-request"]),
        "{launch:?}"
    );
    assert_eq!(launch.get("hook"), "0", "the hook command ran: {launch:?}");
    let status = world.wait_status(&launch.pane, |status| status["cli"] == "codex");
    assert_eq!(status["session_id"], format!("fresh-{}", launch.pane));
    assert_eq!(status["state"], "idle");
    assert_eq!(status["pane"], launch.pane);
    ceiba.expect("codex · default · read-only");
}

/// The new-session dialog takes a pasted folder only when it exists, refuses to start in a picked folder that is gone, keeps the form, and esc closes it without a launch.
#[test]
fn a_new_session_in_a_missing_folder_is_refused() {
    let world = two();
    let mut ceiba = Ceiba::list(&world, &[]);
    ceiba.key(b"n");
    ceiba.expect("New session");
    ceiba.key(TAB);
    ceiba.key(TAB);
    paste(&mut ceiba, "/nope/smoke");
    ceiba.expect("/nope/smoke is not a folder");
    let gone = world.root.join("gone-smoke");
    std::fs::create_dir_all(&gone).expect("folder");
    paste(&mut ceiba, &gone.display().to_string());
    ceiba.wait("the pasted folder", STEP, |text| {
        text.lines()
            .any(|line| line.contains("Folder") && line.contains("gone-smoke"))
    });
    std::fs::remove_dir(&gone).expect("the folder goes");
    ceiba.key(ENTER);
    let text = ceiba.expect("gone-smoke does not exist");
    assert!(text.contains("New session"), "{text}");
    ceiba.key(ESC);
    ceiba.expect_gone("New session");
    std::thread::sleep(Duration::from_millis(500));
    assert!(world.launches().is_empty());
}

/// The label of a new session names its transcript once the CLI writes it and the list reads the stores again.
#[test]
fn the_label_of_a_new_session_names_its_transcript() {
    let world = World::new();
    let mut ceiba = Ceiba::list(&world, &[]);
    ceiba.key(b"n");
    new_session_in(&mut ceiba, Some(&world.work), 0, 0, "Fresh smoke label");
    let launch = world.wait_launches(1).remove(0);
    ceiba.expect(&format!("PANE-READY {}", launch.pane));
    std::thread::sleep(Duration::from_millis(1100));
    world.claude_session(
        CLAUDE_NEW,
        "an untitled first prompt",
        &world.work,
        minutes(0),
    );
    ceiba.key(CTRL_X);
    ceiba.expect("active of");
    let text = ceiba.wait("the labelled row", RESCAN, |text| {
        text.lines()
            .any(|line| line.contains("Fresh smoke label") && line.contains("claude"))
    });
    assert!(!text.contains("an untitled first prompt"), "{text}");
}

/// A resumed session starts with the permission it was created with.
#[test]
fn a_resumed_session_keeps_the_permission_it_was_created_with() {
    let world = World::new();
    let mut ceiba = Ceiba::list(&world, &[]);
    ceiba.key(b"n");
    new_session_in(&mut ceiba, Some(&world.work), 0, 4, "Plan smoke label");
    let first = world.wait_launches(1).remove(0);
    assert!(first.has(&["--permission-mode", "plan"]), "{first:?}");
    std::thread::sleep(Duration::from_millis(1100));
    world.claude_session(CLAUDE_NEW, "a planned prompt", &world.work, minutes(0));
    ceiba.key(CTRL_Q);
    ceiba.expect("active of");
    ceiba.wait("the labelled row", RESCAN, |text| {
        text.contains("Plan smoke label")
    });
    let second = open_selected(&mut ceiba, &world, 2);
    assert!(second.has(&["--resume", CLAUDE_NEW]), "{second:?}");
    assert!(second.has(&["--permission-mode", "plan"]), "{second:?}");
}

/// `h` hands a Claude Code session to Codex: the dialog picks the other CLI and the new session gets a note to read.
#[test]
fn h_hands_a_claude_session_to_codex_with_a_note() {
    let world = two();
    let mut ceiba = Ceiba::list(&world, &[]);
    ceiba.key(b"h");
    let text = ceiba.expect("the request and the last turns");
    assert!(text.contains("( ) Claude Code   (•) Codex"), "{text}");
    assert!(text.contains("Hand off ") && text.contains(ALFA), "{text}");
    ceiba.key(ENTER);
    let launch = world.wait_launches(1).remove(0);
    ceiba.expect(&format!("PANE-READY {}", launch.pane));
    assert_eq!(launch.program, "codex");
    assert!(
        !launch
            .args
            .iter()
            .any(|arg| arg.starts_with("Ceiba handoff")),
        "the handoff goes in as input, not as an argument: {launch:?}"
    );
    let text = ceiba.expect("- agent: claude");
    let notes: Vec<_> = std::fs::read_dir(world.data.join("handoffs"))
        .expect("handoff folder")
        .flatten()
        .collect();
    assert_eq!(notes.len(), 1, "{text}");
    ceiba.expect(&format!("(handoff) {ALFA}"));
}

// Several panes.

/// `v` then `space` marks two sessions, enter opens both side by side, and `ctrl-z` leaves one pane.
#[test]
fn space_marks_two_sessions_and_enter_opens_them_side_by_side() {
    let world = two();
    let mut ceiba = Ceiba::list(&world, &[]);
    ceiba.key(b"v");
    ceiba.key(b" ");
    ceiba.key(DOWN);
    ceiba.key(b" ");
    ceiba.wait("both marked", STEP, |text| {
        text.lines()
            .any(|line| line.starts_with(" *   claude") && line.contains(ALFA))
    });
    ceiba.key(ENTER);
    let launches = world.wait_launches(2);
    let (first, second) = (&launches[0], &launches[1]);
    let text = ceiba.wait("two panes", STEP, |text| {
        text.contains(&format!("PANE-READY {}", first.pane))
            && text.contains(&format!("PANE-READY {}", second.pane))
    });
    assert!(
        text.contains("claude · default") && text.contains("codex · default"),
        "{text}"
    );
    assert!(
        text.contains(&format!("▸1 ○ {ALFA}")) && text.contains(&format!("  2 ○ {BRAVO}")),
        "{text}"
    );
    ceiba.key(CTRL_Z);
    ceiba.wait("one pane", STEP, |text| {
        text.contains(&format!("PANE-READY {}", first.pane))
            != text.contains(&format!("PANE-READY {}", second.pane))
    });
}

/// With a session already open, marking it and another one and pressing enter shows both side by side.
#[test]
fn marking_an_open_session_and_another_opens_both_side_by_side() {
    let world = two();
    let mut ceiba = Ceiba::list(&world, &[]);
    let first = open_selected(&mut ceiba, &world, 1);
    ceiba.key(CTRL_Z);
    ceiba.key(CTRL_X);
    ceiba.expect("active of");
    ceiba.key(b"v");
    ceiba.key(b" ");
    ceiba.key(DOWN);
    ceiba.key(b" ");
    ceiba.key(ENTER);
    let second = world.wait_launches(2).remove(1);
    ceiba.wait("two panes", STEP, |text| {
        text.contains(&format!("PANE-READY {}", first.pane))
            && text.contains(&format!("PANE-READY {}", second.pane))
    });
}

/// Two open panes show side by side; `tab`, `shift-tab` and `ctrl-w` move the keys between them.
#[test]
fn tab_shift_tab_and_ctrl_w_switch_between_panes() {
    let world = two();
    let mut ceiba = Ceiba::list(&world, &[]);
    let first = open_selected(&mut ceiba, &world, 1);
    ceiba.key(CTRL_X);
    ceiba.expect("active of");
    ceiba.key(DOWN);
    let second = open_selected(&mut ceiba, &world, 2);
    let one = format!("PANE-READY {}", first.pane);
    let two = format!("PANE-READY {}", second.pane);
    ceiba.wait("both panes", STEP, |text| {
        text.contains(&one) && text.contains(&two)
    });
    let column = |text: &str, word: &str| {
        text.lines()
            .find_map(|line| line.find(word).map(|at| line[..at].chars().count()))
            .unwrap_or(usize::MAX)
    };
    ceiba.key(TAB);
    ceiba.send(b"firstpanetext");
    let text = ceiba.expect("firstpanetext");
    assert!(column(&text, "firstpanetext") < 56, "{text}");
    ceiba.key(SHIFT_TAB);
    ceiba.send(b"secondpanetext");
    let text = ceiba.expect("secondpanetext");
    assert!(column(&text, "secondpanetext") > 56, "{text}");
    ceiba.key(CTRL_W);
    ceiba.send(b"thirdtext");
    let text = ceiba.expect("thirdtext");
    assert!(column(&text, "thirdtext") < 56, "{text}");
}

/// The usage of every account stands under the open panes too, the same rows as in the list, and the panes still fit the screen.
#[test]
fn the_usage_of_every_account_stands_under_the_open_panes() {
    let world = two();
    let mut ceiba = Ceiba::list(&world, &[]);
    let list = ceiba.wait("the usage in the list", STEP, |text| {
        text.lines()
            .any(|line| line.starts_with("  claude  default"))
            && text
                .lines()
                .any(|line| line.starts_with("  codex   default"))
    });
    let rows_of = |text: &str| -> Vec<String> {
        text.lines()
            .filter(|line| {
                line.starts_with("  claude  default") || line.starts_with("  codex   default")
            })
            .map(|line| {
                line.split_whitespace()
                    .take(2)
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect()
    };
    let first = open_selected(&mut ceiba, &world, 1);
    ceiba.key(CTRL_X);
    ceiba.expect("active of");
    ceiba.key(DOWN);
    let second = open_selected(&mut ceiba, &world, 2);
    let (one, two) = (
        format!("PANE-READY {}", first.pane),
        format!("PANE-READY {}", second.pane),
    );
    let panes = ceiba.wait("both panes with the usage under them", STEP, |text| {
        text.contains(&one)
            && text.contains(&two)
            && text.lines().any(|line| line.starts_with("── usage ──"))
    });
    assert_eq!(rows_of(&panes), rows_of(&list), "{panes}");
    let lines: Vec<&str> = panes.lines().collect();
    let rule = lines
        .iter()
        .position(|line| line.starts_with("── usage ──"))
        .expect("the usage rule");
    assert_eq!(
        rule + 3,
        lines.len() - 1,
        "the two account rows, then the keys\n{panes}"
    );
    assert!(lines[rule + 3].contains("ctrl-x  list"), "{panes}");
}

/// `ctrl-q` closes the pane and ends its process; the session stays in the list.
#[test]
fn ctrl_q_closes_the_pane_and_the_session_stays_in_the_list() {
    let world = two();
    let mut ceiba = Ceiba::list(&world, &[]);
    let launch = open_selected(&mut ceiba, &world, 1);
    ceiba.key(CTRL_Q);
    ceiba.expect("active of");
    wait_dead(&launch);
    let text = ceiba.wait("the closed row", STEP, |text| {
        text.lines()
            .any(|line| line.contains(ALFA) && not_open(line))
    });
    assert!(header(&ceiba).contains("0 open"), "{text}");
}

/// From a session, `ctrl-x` goes to the list, where `n` and `u` open the new-session and the usage dialogs.
#[test]
fn from_a_session_the_list_opens_the_new_session_and_usage_dialogs() {
    let world = two();
    let mut ceiba = Ceiba::list(&world, &[]);
    open_selected(&mut ceiba, &world, 1);
    ceiba.key(CTRL_X);
    ceiba.expect("active of");
    ceiba.key(b"n");
    ceiba.expect("New session");
    ceiba.key(ESC);
    ceiba.expect_gone("New session");
    ceiba.key(b"u");
    let text = ceiba.expect("Accounts and usage");
    assert!(
        !text.contains("LAST PROMPT") && text.contains(" a  add a login"),
        "{text}"
    );
    ceiba.key(ESC);
    ceiba.expect_gone("Accounts and usage");
}

// Typed input and the pane process.

/// Typed text reaches the pane, `ctrl-x` goes to the list, and `ctrl-x` there comes back.
#[test]
fn typed_input_reaches_the_pane_and_ctrl_x_goes_back_and_forth() {
    let world = two();
    let mut ceiba = Ceiba::list(&world, &[]);
    open_selected(&mut ceiba, &world, 1);
    ceiba.send(b"zqxj");
    ceiba.expect("zqxj");
    ceiba.key(CTRL_X);
    ceiba.expect("active of");
    ceiba.key(CTRL_X);
    let text = ceiba.expect("zqxj");
    assert!(!text.contains("^X"), "{text}");
}

/// A search confirmed with enter lets enter open the match, and later keys reach the pane.
#[test]
fn search_then_typed_input_reaches_the_live_pane() {
    let world = two();
    let mut ceiba = Ceiba::list(&world, &[]);
    ceiba.key(b"/");
    ceiba.expect("Archived sessions too");
    ceiba.send(b"bravo");
    ceiba.wait("Bravo found", STEP, |text| {
        text.lines()
            .any(|line| line.contains("▸ codex") && line.contains("Bravo"))
    });
    ceiba.key(ENTER);
    let launch = world.wait_launches(1).remove(0);
    ceiba.expect(&format!("PANE-READY {}", launch.pane));
    assert!(launch.has(&["resume", CODEX_B]), "{launch:?}");
    ceiba.key(TAB);
    ceiba.send(b"zqxj");
    ceiba.expect("zqxj");
}

/// A pane started after a resize gets the new size, and typed input after one resize reaches it.
#[test]
fn a_pane_started_after_a_resize_gets_the_new_size() {
    let world = two();
    let mut ceiba = Ceiba::list(&world, &[]);
    ceiba.resize(30, 85);
    ceiba.wait("narrow list", STEP, |text| {
        !text.contains("TOKENS")
            && !text.contains("ACCOUNT")
            && text
                .lines()
                .any(|line| line.contains(ALFA) && not_open(line))
    });
    let launch = open_selected(&mut ceiba, &world, 1);
    assert_eq!(
        launch.get("size"),
        "19 83",
        "a narrow screen keeps the top line and the usage of two accounts"
    );
    ceiba.resize(36, 120);
    ceiba.expect("ctrl-x  list");
    ceiba.send(b"afterresize");
    ceiba.expect("afterresize");
}

/// Keys typed while the window resizes reach the pane without waiting for another key.
#[test]
fn resize_bursts_do_not_hold_back_typed_input() {
    let world = two();
    let mut ceiba = Ceiba::list(&world, &[]);
    open_selected(&mut ceiba, &world, 1);
    for cycle in 0..6u16 {
        let token = format!("k{cycle:02}x");
        for step in 0..4u16 {
            ceiba.resize(32 + step % 2, 120 + step % 3);
            if step == 2 {
                ceiba.send(token.as_bytes());
            }
        }
        ceiba.expect(&token);
    }
    ceiba.send(b"BATCH_1234567890");
    ceiba.expect("BATCH_1234567890");
}

/// A pane whose program ends leaves the screen, and the list says so.
#[test]
fn a_pane_whose_program_ends_leaves_and_the_list_says_so() {
    let world = two();
    let mut ceiba = Ceiba::list(&world, &[]);
    let launch = open_selected(&mut ceiba, &world, 1);
    ceiba.key(CTRL_D);
    let text = ceiba.expect(&format!("{ALFA} ended"));
    assert!(text.contains("active of"), "{text}");
    wait_dead(&launch);
    ceiba.wait("the closed row", STEP, |text| {
        text.lines()
            .any(|line| line.contains(&format!("claude  {ALFA}")) && not_open(line))
    });
    assert!(header(&ceiba).contains("0 open"), "{}", ceiba.text());
}

// States from the hooks.

/// The hook events of a session set the state symbol and color in the tab and in the list.
#[test]
fn hook_events_drive_the_state_in_the_tab_and_the_list() {
    let world = two().with_hooks();
    let mut ceiba = Ceiba::list(&world, &[]);
    let launch = open_selected(&mut ceiba, &world, 1);
    assert_eq!(launch.get("hook"), "0", "{launch:?}");
    world.wait_status(&launch.pane, |status| status["session_id"] == CLAUDE_A);
    world.hook(&launch, "UserPromptSubmit");
    ceiba.wait("a green spinner", STEP, |_| {
        SPINNER
            .iter()
            .any(|frame| ceiba.color_of(&format!("{frame} {ALFA}")) == Some(GREEN))
    });
    ceiba.expect("working ");
    world.hook(&launch, "PermissionRequest");
    ceiba.expect(&format!("! {ALFA}"));
    assert_eq!(ceiba.color_of(&format!("! {ALFA}")), Some(YELLOW));
    world.hook(&launch, "Stop");
    ceiba.expect(&format!("○ {ALFA}"));
    assert_eq!(ceiba.color_of(&format!("○ {ALFA}")), Some(DIM));
    ceiba.key(CTRL_X);
    ceiba.expect("active of");
    ceiba.wait("idle row", STEP, |text| {
        text.lines()
            .any(|line| line.contains(ALFA) && line.contains("○ idle"))
    });
    world.hook(&launch, "UserPromptSubmit");
    ceiba.wait("a green spinner on the list", STEP, |_| {
        SPINNER
            .iter()
            .any(|frame| ceiba.color_of(&format!("{frame} working ")) == Some(GREEN))
    });
    world.hook(&launch, "PermissionRequest");
    ceiba.expect("! needs you");
    ceiba.wait("the new request blinks: yellow text", STEP, |_| {
        ceiba.color_of("! needs you") == Some(YELLOW)
    });
    ceiba.wait("the new request blinks: reverse", STEP, |_| {
        ceiba.color_of("! needs you") == Some(INK)
    });
}

/// A state from the hooks stays through a zoom and a narrow resize.
#[test]
fn a_hook_state_survives_zoom_and_a_narrow_resize() {
    let world = two().with_hooks();
    let mut ceiba = Ceiba::list(&world, &[]);
    let launch = open_selected(&mut ceiba, &world, 1);
    world.wait_status(&launch.pane, |status| status["session_id"] == CLAUDE_A);
    world.hook(&launch, "PermissionRequest");
    ceiba.expect(&format!("! {ALFA}"));
    ceiba.key(CTRL_Z);
    ceiba.resize(24, 60);
    ceiba.wait("narrow tab", STEP, |text| {
        text.lines()
            .next()
            .is_some_and(|line| line.contains(" 1 ! "))
    });
    assert_eq!(ceiba.color_of(&format!("! {ALFA}")), Some(YELLOW));
}

// Rules.

/// `p` on the list shows the packs and, for a session that is not open, no flow yet.
#[test]
fn p_on_the_list_shows_the_packs_and_no_flow_for_a_closed_session() {
    let world = two();
    let mut ceiba = Ceiba::list(&world, &[]);
    ceiba.key(b"p");
    let text = ceiba.expect("waive the gate");
    for part in [
        &format!("Rules · {ALFA}"),
        "Packs      ceiba 0.0.1  built-in",
        "Playbook   none read yet",
        "› verify",
        "edit-check",
        "Gate       has not refused",
        "Guards     denied 0",
        "Session    claude · default · CLI default",
    ] {
        assert!(text.contains(part), "missing `{part}`\n{text}");
    }
    ceiba.key(ESC);
    ceiba.expect_gone("waive the gate");
}

/// After the `SessionStart` hook of a Claude Code session, the rules dialog and the pane show its flow and stages.
#[test]
fn the_rules_dialog_shows_the_flow_after_the_claude_session_start_hook() {
    let world = two().with_hooks();
    world.fallback_flow("feature");
    let mut ceiba = Ceiba::list(&world, &[]);
    let launch = open_selected(&mut ceiba, &world, 1);
    let status = world.wait_status(&launch.pane, |status| status["session_id"] == CLAUDE_A);
    assert_eq!(status["flow"], "feature", "{status}");
    assert_eq!(status["cli"], "claude");
    ceiba.expect(" flow feature  › build  · verify");
    ceiba.key(CTRL_X);
    ceiba.key(b"p");
    let text = ceiba.expect("waive the gate");
    for part in [
        "Packs      ceiba 0.0.1  built-in   +   smoke 1",
        "› build",
        "· verify",
        "feature",
        "Gate       has not refused",
        "Guards     denied 0",
    ] {
        assert!(text.contains(part), "missing `{part}`\n{text}");
    }
    ceiba.key(ESC);
    ceiba.expect_gone("waive the gate");
    let text = ceiba.wait("the stage column", STEP, |text| {
        text.lines()
            .any(|line| line.contains(ALFA) && line.contains("feature › build"))
    });
    assert!(header(&ceiba).contains("1 open"), "{text}");
}

/// `w` in the rules dialog opens the gate of the session for good.
#[test]
fn w_in_the_rules_dialog_opens_the_gate() {
    let world = two().with_hooks();
    world.fallback_flow("feature");
    let mut ceiba = Ceiba::list(&world, &[]);
    let launch = open_selected(&mut ceiba, &world, 1);
    world.wait_status(&launch.pane, |status| status["session_id"] == CLAUDE_A);
    ceiba.expect(" flow feature");
    ceiba.key(CTRL_X);
    ceiba.key(b"p");
    ceiba.expect("Gate       has not refused");
    ceiba.key(b"w");
    ceiba.expect("The gate of this session is open.");
    ceiba.key(b"p");
    ceiba.expect("Gate       open: you opened it");
    let flow = world
        .data
        .join("sessions/claude")
        .join(CLAUDE_A)
        .join("flow.json");
    let state: serde_json::Value =
        serde_json::from_slice(&std::fs::read(flow).expect("flow.json")).expect("json");
    assert_eq!(state["waived"], true, "{state}");
}

// Usage.

/// `u` lists every account and does not draw a number that was not measured.
#[test]
fn u_shows_each_account_without_unmeasured_numbers() {
    let world = two();
    let mut ceiba = Ceiba::list(&world, &[]);
    ceiba.key(b"u");
    let text = ceiba.expect("Accounts and usage");
    assert!(!text.contains("LAST PROMPT"), "{text}");
    for cli in ["claude ", "codex "] {
        let rows: Vec<&str> = text
            .lines()
            .filter(|line| line.contains(cli) && line.contains("default"))
            .collect();
        assert!(!rows.is_empty(), "no {cli} account\n{text}");
        assert!(rows.iter().all(|line| !line.contains('%')), "{text}");
    }
    ceiba.key(b"q");
    ceiba.expect_gone("Accounts and usage");
    ceiba.key(b"r");
    ceiba.expect("Measuring the tokens of");
    ceiba.key(b"u");
    ceiba.expect("Accounts and usage");
    ceiba.key(ESC);
    ceiba.expect_gone("Accounts and usage");
}

// Archive.

/// `x` asks, archives the session, `a` shows the archive, and `x` there restores it.
#[test]
fn x_archives_after_a_question_and_a_shows_the_archive_where_x_restores() {
    let world = two();
    let mut ceiba = Ceiba::list(&world, &[]);
    ceiba.key(b"x");
    let text = ceiba.expect("Ceiba deletes nothing.");
    assert!(
        text.contains("Close and archive") && text.contains(ALFA),
        "{text}"
    );
    ceiba.key(b"y");
    ceiba.expect("Archived 1 session. Find it with / or a.");
    ceiba.wait("Alfa gone", STEP, |text| {
        !text
            .lines()
            .any(|line| line.contains(ALFA) && line.contains("claude"))
    });
    ceiba.key(b"a");
    let text = ceiba.wait("the archive", STEP, |text| {
        text.contains(ALFA) && !text.contains(BRAVO)
    });
    assert!(
        text.lines()
            .any(|line| line.contains(ALFA) && not_open(line)),
        "{text}"
    );
    assert!(header(&ceiba).contains("1 active of 2"), "{text}");
    ceiba.key(b"x");
    ceiba.expect("The session comes back to this list.");
    ceiba.key(ENTER);
    ceiba.expect("Restored 1 session.");
    ceiba.key(ESC);
    ceiba.wait("both back", STEP, |text| {
        text.contains(ALFA) && text.contains(BRAVO)
    });
    assert!(world.home.join(".claude/projects").is_dir());
}

/// `n` in the archive question keeps the session.
#[test]
fn n_in_the_archive_question_keeps_the_session() {
    let world = two();
    let mut ceiba = Ceiba::list(&world, &[]);
    ceiba.key(b"x");
    ceiba.expect("Close and archive");
    ceiba.key(b"n");
    ceiba.expect_gone("Close and archive");
    let text = ceiba.expect(ALFA);
    assert!(header(&ceiba).contains("2 active of 2"), "{text}");
}

/// `x` on a session that is open closes its pane and ends its process.
#[test]
fn x_on_an_open_session_closes_its_pane() {
    let world = two();
    let mut ceiba = Ceiba::list(&world, &[]);
    let launch = open_selected(&mut ceiba, &world, 1);
    ceiba.key(CTRL_X);
    ceiba.expect("active of");
    ceiba.key(b"x");
    ceiba.expect("Close and archive");
    ceiba.key(b"y");
    ceiba.expect("Archived 1 session");
    wait_dead(&launch);
    ceiba.key(b"j");
    ceiba.wait("no pane open", STEP, |text| {
        text.lines().any(|line| counted(line, 1, 2, 0))
    });
}

/// An archived session stays archived after a restart.
#[test]
fn an_archived_session_stays_archived_after_a_restart() {
    let world = two();
    let mut ceiba = Ceiba::list(&world, &[]);
    ceiba.key(b"x");
    ceiba.expect("Close and archive");
    ceiba.key(b"y");
    ceiba.expect("Archived 1 session");
    ceiba.quit();
    let ceiba = Ceiba::list(&world, &[]);
    let text = ceiba.expect(BRAVO);
    assert!(!text.contains(ALFA), "{text}");
}

// Find, label, topic, in progress.

/// `/` finds an archived session, and esc clears the filter.
#[test]
fn search_finds_an_archived_session_and_esc_clears_it() {
    let world = two();
    let mut ceiba = Ceiba::list(&world, &[]);
    ceiba.key(DOWN);
    ceiba.key(b"x");
    ceiba.expect("Ceiba deletes nothing.");
    assert!(ceiba.text().contains(BRAVO));
    ceiba.key(b"y");
    ceiba.expect("Archived 1 session");
    ceiba.wait("Bravo gone", STEP, |text| !text.contains(BRAVO));
    ceiba.key(b"/");
    ceiba.expect("Archived sessions too");
    ceiba.send(b"BRAVO");
    ceiba.wait("Bravo found", STEP, |text| {
        text.lines()
            .any(|line| line.contains("Bravo") && line.contains("archived · "))
    });
    ceiba.key(ESC);
    ceiba.wait("dialog closed", STEP, |text| {
        text.contains(ALFA) && !text.contains(BRAVO) && !text.contains("Archived sessions too")
    });
}

/// `e` sets a label that replaces the title, is found by `/`, and survives a restart.
#[test]
fn e_sets_a_label_that_replaces_the_title_and_survives_a_restart() {
    let world = two();
    let mut ceiba = Ceiba::list(&world, &[]);
    ceiba.key(b"e");
    ceiba.expect(" enter  save");
    ceiba.send(b"Payments retry work");
    ceiba.expect("Payments retry work▌");
    ceiba.key(ENTER);
    ceiba.wait("the label row", STEP, |text| {
        text.lines()
            .any(|line| line.contains("Payments retry work") && not_open(line))
            && !text.contains(ALFA)
    });
    ceiba.key(b"/");
    ceiba.send(b"payments");
    ceiba.wait("found by label", STEP, |text| {
        text.lines()
            .any(|line| line.contains("▸   claude  Payments retry work") && not_open(line))
    });
    ceiba.key(ESC);
    ceiba.expect(BRAVO);
    ceiba.quit();
    let ceiba = Ceiba::list(&world, &[]);
    ceiba.expect("Payments retry work");
}

/// `t` puts a session in a topic that comes first; enter folds it; an empty name takes the session out.
#[test]
fn t_puts_a_session_in_a_topic_that_enter_folds() {
    let world = two();
    let mut ceiba = Ceiba::list(&world, &[]);
    ceiba.key(b"t");
    ceiba.expect("keep the sessions of this topic in sync");
    ceiba.send(b"payments");
    ceiba.expect("new topic  payments▌");
    ceiba.key(ENTER);
    let text = ceiba.expect("▾ payments  1 sessions");
    let at = |part: &str| text.find(part).expect("part");
    assert!(
        at("payments") < at(ALFA) && at(ALFA) < at(" recent ─"),
        "{text}"
    );
    ceiba.key(b"k");
    ceiba.key(ENTER);
    ceiba.wait("folded", STEP, |text| {
        text.contains("▸ payments  1 sessions") && !text.contains(ALFA)
    });
    ceiba.key(ENTER);
    ceiba.expect(ALFA);
    ceiba.key(b"j");
    ceiba.key(b"t");
    ceiba.expect("(•) payments");
    ceiba.key(DOWN);
    ceiba.expect("(•) no topic");
    ceiba.key(ENTER);
    ceiba.wait("no topic", STEP, |text| {
        !text.contains("payments") && text.contains(ALFA)
    });
}

/// `i` keeps a session older than the active days in the list.
#[test]
fn i_keeps_an_old_session_in_the_list() {
    let world = World::new();
    world.claude_session(CLAUDE_A, ALFA, &world.work, minutes(5));
    world.claude_session(CLAUDE_OLD, DELTA, &world.work, chrono::Duration::days(30));
    let mut ceiba = Ceiba::list(&world, &[]);
    let text = ceiba.expect(ALFA);
    assert!(!text.contains(DELTA), "{text}");
    assert!(header(&ceiba).contains("1 active of 2"), "{text}");
    ceiba.key(b"/");
    ceiba.send(b"delta");
    ceiba.wait("Delta found", STEP, |text| {
        text.lines()
            .any(|line| line.contains(DELTA) && line.contains("not open · 30d"))
    });
    ceiba.key(ENTER);
    let launch = world.wait_launches(1).remove(0);
    assert!(launch.has(&["--resume", CLAUDE_OLD]), "{launch:?}");
    ceiba.expect(&format!("PANE-READY {}", launch.pane));
    ceiba.key(CTRL_Q);
    ceiba.wait("both rows in the list", STEP, |text| {
        !text.contains("─ Find ") && text.contains(ALFA) && text.contains(DELTA)
    });
    ceiba.wait("the count of both", STEP, |text| {
        text.contains("2 active of 2")
    });
}
