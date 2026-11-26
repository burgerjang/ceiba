//! Guesses the state of a session from the text on its screen; the fallback for a pane that sent no hook event.

/// What the visible text of a screen says about a Claude Code or Codex session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScreenStatus {
    /// A confirm or approval prompt waits for the user.
    pub blocked: bool,
    /// A turn is running: an interrupt hint, a spinner or a live timer is on the screen.
    pub busy: bool,
    /// The input prompt is back and accepts input.
    pub idle: bool,
    /// The CLI says a rate, usage or spend limit stopped the turn.
    pub limited: bool,
}

impl ScreenStatus {
    /// Read the four signals from the plain text of one screen.
    pub fn from_text(screen: &str) -> Self {
        Self {
            blocked: text_looks_blocked(screen),
            busy: text_looks_busy(screen),
            idle: text_looks_idle(screen),
            limited: text_looks_limited(screen),
        }
    }

    /// Pack the four signals into one byte, so that one atomic holds a whole reading.
    pub(crate) fn to_bits(self) -> u8 {
        u8::from(self.blocked)
            | u8::from(self.busy) << 1
            | u8::from(self.idle) << 2
            | u8::from(self.limited) << 3
    }

    /// Unpack a byte that `to_bits` made.
    pub(crate) fn from_bits(bits: u8) -> Self {
        Self {
            blocked: bits & 1 != 0,
            busy: bits & 2 != 0,
            idle: bits & 4 != 0,
            limited: bits & 8 != 0,
        }
    }
}

/// Lowercased markers of a waiting prompt; they match anywhere in the last lines.
const BLOCKED_STRUCTURAL: &[&str] = &[
    "(y/n)",
    "[y/n]",
    "(y/n",
    "(yes/no)",
    "[yes/no]",
    "y/n)",
    "y/n]",
    "❯ 1.",
    "1. yes",
    "press enter to continue",
];

/// Approval words; they count only on a line that ends with `?`, so the same words in narration do not match.
const BLOCKED_ASKS: &[&str] = &[
    "do you want",
    "do you wish",
    // Narrower than a bare "would you like": the greeting "What would you like to work on?" invites and does not ask to approve.
    "would you like me to",
    "proceed",
    "continue",
    "confirm",
    "overwrite",
    "apply change",
    "allow",
];

/// True when the text shows a confirm or approval prompt: a structural marker, or a question line with an approval word.
fn text_looks_blocked(screen: &str) -> bool {
    let tail = bottom_lines(screen, 10);
    if tail_looks_like_interactive_prompt(&tail) {
        return true;
    }
    // The input line holds the user's own unsent draft, so only the other lines are read as the agent's narration.
    let narration: Vec<&String> = tail.iter().filter(|l| !is_input_prompt_line(l)).collect();
    if narration
        .iter()
        .any(|l| BLOCKED_STRUCTURAL.iter().any(|m| l.contains(m)))
    {
        return true;
    }
    narration
        .iter()
        .any(|l| l.ends_with('?') && BLOCKED_ASKS.iter().any(|m| l.contains(m)))
}

/// True for a picker that waits for a choice; it prints a footer such as "Enter to select · Tab/Arrow keys to navigate · Esc to cancel".
fn tail_looks_like_interactive_prompt(tail: &[String]) -> bool {
    tail.iter()
        .any(|l| l.contains("to navigate") && (l.contains("to select") || l.contains("to cancel")))
}

/// True when one of the last lines, other than the input line, says a limit stopped the turn.
fn text_looks_limited(screen: &str) -> bool {
    bottom_lines(screen, 10)
        .iter()
        .filter(|l| !is_input_prompt_line(l))
        .any(|l| line_looks_limit_blocked(l))
}

/// True for a line that says a rate, usage or spend limit was hit, such as "You've hit your 5-hour limit · resets 1:10pm".
fn line_looks_limit_blocked(line: &str) -> bool {
    let quota_limit = line.contains("rate limit")
        || line.contains("usage limit")
        || line.contains("spend limit")
        || line.contains("monthly spend limit")
        || line.contains("ask your admin to raise it")
        || line.contains("claude.ai/admin-settings/usage");
    let hit = line.contains("you've hit") || line.contains("you have hit");
    let own = (line.contains("you've hit your") || line.contains("you have hit your"))
        && line.contains("limit");
    (hit && quota_limit) || own
}

/// Lowercased markers that Codex and Claude Code show while a turn runs; most leave the screen when the prompt returns.
const BUSY_MARKERS: &[&str] = &[
    "esc to interrupt",
    "to interrupt",
    "ctrl-c to",
    "cogitat", // claude's "Cogitating…"
    "thinking…",
    "working…",
    "compacting",
    "still running",
    // Claude Code 2.1 prints a random verb and no interrupt hint, so the stable annotation is the anchor.
    "· thinking)",
    "· thought for",
];

/// Busy markers that count even when the input prompt is visible: they mean a job that can still be cancelled.
const STRONG_BUSY_MARKERS: &[&str] = &[
    "esc to interrupt",
    "to interrupt",
    "ctrl-c to",
    "compacting",
    "still running",
    // The live annotations of Claude Code win over "? for shortcuts", which stays on the screen during a turn.
    "· thinking)",
    "· thought for",
];

/// The last `n` lines that are not blank, trimmed and lowercased; the emulator pads a frame with blank rows below the status line.
fn bottom_lines(screen: &str, n: usize) -> Vec<String> {
    let mut lines: Vec<String> = screen
        .lines()
        .map(|l| l.trim().to_lowercase())
        .filter(|l| !l.is_empty())
        .collect();
    let start = lines.len().saturating_sub(n);
    lines.split_off(start)
}

/// A streaming status line such as "… (1m 1s · ↓2.8k tokens)": the word "tokens" counts only next to an arrow.
fn line_has_streaming_tokens(l: &str) -> bool {
    l.contains("tokens") && (l.contains('↓') || l.contains('↑'))
}

/// A live status line holds an elapsed timer in parentheses with a `·` separator, such as "(13s · still thinking)".
fn line_has_elapsed_timer(l: &str) -> bool {
    let b = l.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'(' {
            let mut j = i + 1;
            let mut saw_digit = false;
            while j < b.len() && b[j].is_ascii_digit() {
                saw_digit = true;
                j += 1;
            }
            if saw_digit && j < b.len() && (b[j] == b's' || b[j] == b'm') {
                let tail = &l[i..];
                if tail
                    .split(')')
                    .next()
                    .is_some_and(|part| part.contains('·'))
                {
                    return true;
                }
            }
        }
        i += 1;
    }
    false
}

/// True when the text shows that the agent works on a turn.
fn text_looks_busy(screen: &str) -> bool {
    let lines = bottom_lines(screen, 12);
    let has_busy = lines.iter().any(|l| {
        BUSY_MARKERS.iter().any(|m| l.contains(m))
            || line_has_streaming_tokens(l)
            || line_has_elapsed_timer(l)
    });
    if !has_busy {
        return false;
    }
    let has_strong_busy = lines.iter().any(|l| {
        STRONG_BUSY_MARKERS.iter().any(|m| l.contains(m))
            || line_has_streaming_tokens(l)
            || line_has_elapsed_timer(l)
    });
    has_strong_busy || !text_looks_idle(screen)
}

/// True when a trimmed line starts with the prompt glyph and then ends or has whitespace; Claude Code puts a no-break space there.
fn is_input_prompt_line(line: &str) -> bool {
    for glyph in ['›', '❯', '>'] {
        if let Some(rest) = line.strip_prefix(glyph) {
            return rest.is_empty() || rest.starts_with(char::is_whitespace);
        }
    }
    false
}

/// True when the text shows the input prompt of a finished turn; this is narrower than "not busy".
fn text_looks_idle(screen: &str) -> bool {
    bottom_lines(screen, 14).iter().any(|l| {
        is_input_prompt_line(l.trim_start())
            || l.contains("type your message")
            || l.contains("enter your message")
            || l.contains("? for shortcuts")
            || l.trim() == "│ >"
            || l.trim() == "┃ >"
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_text_reports_the_four_signals_together() {
        assert_eq!(ScreenStatus::from_text(""), ScreenStatus::default());
        assert_eq!(
            ScreenStatus::from_text("Do you want to proceed? (y/n)\n❯ "),
            ScreenStatus {
                blocked: true,
                busy: false,
                idle: true,
                limited: false,
            }
        );
        assert_eq!(
            ScreenStatus::from_text("running build\n… (esc to interrupt)"),
            ScreenStatus {
                blocked: false,
                busy: true,
                idle: false,
                limited: false,
            }
        );
        assert_eq!(
            ScreenStatus::from_text(
                "  ⎿  You've hit your 5-hour limit · resets 1:10pm (Asia/Seoul)\n❯ "
            ),
            ScreenStatus {
                blocked: false,
                busy: false,
                idle: true,
                limited: true,
            }
        );
    }

    #[test]
    fn a_reading_survives_packing_into_one_byte() {
        for bits in 0..16u8 {
            assert_eq!(ScreenStatus::from_bits(bits).to_bits(), bits);
        }
        let reading = ScreenStatus {
            blocked: true,
            busy: false,
            idle: true,
            limited: true,
        };
        assert_eq!(ScreenStatus::from_bits(reading.to_bits()), reading);
    }

    #[test]
    fn an_invitation_to_start_is_not_an_approval_prompt() {
        for ready in [
            "Hi. What would you like to work on?",
            "What would you like me to look at next? (nothing pending)",
        ] {
            assert!(
                !text_looks_blocked(&format!("{ready}\n")),
                "{ready:?} read as blocked"
            );
        }
    }

    #[test]
    fn an_agent_asking_to_act_still_blocks() {
        for ask in [
            "Would you like me to apply this patch?",
            "Do you want to proceed?",
            "Continue?",
            "Shall I overwrite the file?",
        ] {
            assert!(
                text_looks_blocked(&format!("{ask}\n")),
                "{ask:?} was not read as blocked"
            );
        }
    }

    #[test]
    fn claude_v2_thinking_status_reads_busy() {
        // "? for shortcuts" is visible during the turn, so the annotation must be a strong marker to win over idle.
        let screen =
            "✻ Honking… (6s · thinking)\n╭─────────╮\n│ >       │\n╰─────────╯\n? for shortcuts";
        assert!(
            text_looks_idle(screen),
            "the input affordance is visible during the turn"
        );
        assert!(
            text_looks_busy(screen),
            "an active thinking turn must read busy"
        );
    }

    #[test]
    fn prose_requires_approval_is_not_blocked() {
        let screen = "This change requires approval from the owner.\nDone.\n❯ ";
        assert!(
            !text_looks_blocked(screen),
            "plain prose mentioning approval is not an approval dialog"
        );
    }

    #[test]
    fn claude_still_thinking_with_timer_reads_busy() {
        // A real Claude Code 2 screen: a random verb, "still thinking" and no interrupt hint; the timer is the signal.
        let screen = "✶ Tinkering… (13s · still thinking)\n  Tip: Use /agents to optimize specific tasks\n│ >       │\n? for shortcuts";
        assert!(
            text_looks_idle(screen),
            "input affordance visible during the turn"
        );
        assert!(
            text_looks_busy(screen),
            "active 'still thinking' turn (timer present) must read busy"
        );
    }

    #[test]
    fn prose_with_fake_paren_time_is_not_busy() {
        // In "(took 5s)" the digits do not follow "(" directly, so it is not a live timer.
        let screen = "it finished (took 5s) and wrote the file\n│ >       │\n? for shortcuts";
        assert!(
            !text_looks_busy(screen),
            "prose '(took 5s)' is not a live timer"
        );
    }

    #[test]
    fn finished_prose_with_elapsed_seconds_is_not_busy() {
        let screen = "build finished (13s)\n│ >       │\n? for shortcuts";
        assert!(
            !text_looks_busy(screen),
            "completed prose with '(13s)' is not a live status timer"
        );
    }

    #[test]
    fn claude_v2_streaming_tokens_reads_busy() {
        let screen = "… (1m 1s · ↓2.8k tokens)\n│ >       │\n? for shortcuts";
        assert!(
            text_looks_busy(screen),
            "streaming tokens with a ↓/↑ arrow is busy"
        );
    }

    #[test]
    fn finished_prose_mentioning_tokens_is_not_busy() {
        // The prose says "tokens)" without a streaming arrow, and the input prompt is visible.
        let screen = "the function returns about 500 tokens)\n│ >       │\n? for shortcuts";
        assert!(
            !text_looks_busy(screen),
            "prose 'tokens)' without a streaming arrow is not busy"
        );
    }

    #[test]
    fn blocked_detection_matches_prompts() {
        assert!(text_looks_blocked(
            "running…\nDo you want to proceed? (y/n)"
        ));
        assert!(text_looks_blocked("Apply changes?\n  1. Yes\n  2. No"));
        assert!(text_looks_blocked("Continue?"));
        assert!(!text_looks_blocked(
            "You've hit your org's monthly spend limit · ask your admin to raise it at claude.ai/admin-settings/usage\n›"
        ));
        assert!(text_looks_limited(
            "You've hit your org's monthly spend limit · ask your admin to raise it at claude.ai/admin-settings/usage\n›"
        ));
        assert!(text_looks_limited(
            "⎿  You've hit your 5-hour limit · resets 1:10pm (Asia/Seoul)\n❯ "
        ));
        assert!(text_looks_limited(
            "■ You've hit your usage limit. Try again later.\n›"
        ));
        assert!(!text_looks_limited(
            "You've hit the retry limit in that loop.\n›"
        ));
        assert!(!text_looks_limited("❯ you've hit your limit, right?"));
        // A Claude Code picker: its question holds no approval word, so the navigation footer alone marks it blocked.
        assert!(text_looks_blocked(
            "Which layout should the files use?\n› 1. Two new runbooks and a link hub\n  2. Two new runbooks only\nEnter to select · Tab/Arrow keys to navigate · Esc to cancel"
        ));
        // A permission picker with the same footer.
        assert!(text_looks_blocked(
            "Do you want to make this edit?\n❯ 1. Yes\n  2. No\nEnter to select · Tab/Arrow keys to navigate · Esc to cancel"
        ));
        // The same list without its footer is a prompt line and is not blocked.
        assert!(!text_looks_blocked("› 1. just a list item\n  2. another"));
        // A working screen and a finished screen are not blocked.
        assert!(!text_looks_blocked("Thinking…  esc to interrupt"));
        assert!(!text_looks_blocked("wrote foo.rs\nall done"));
        assert!(!text_looks_blocked(""));
        // Narration with approval words and no prompt is not blocked.
        assert!(!text_looks_blocked("I'll proceed to write the file now."));
        assert!(!text_looks_blocked("normalizing\n2. normalize the data"));
        assert!(!text_looks_blocked(
            "Claude rate limit happened earlier; the handoff artifact was truncated.\n›"
        ));
        assert!(!text_looks_blocked(
            "You've hit the retry limit in that loop.\n›"
        ));
    }

    #[test]
    fn typed_but_unsubmitted_draft_on_the_input_line_is_not_blocked() {
        // The CLI echoes an unsent draft onto its input line; a draft with an approval word must not read as a prompt.
        assert!(!text_looks_blocked("❯ should we continue?"));
        assert!(!text_looks_blocked("› Continue?"));
        assert!(!text_looks_blocked("> Do you want to proceed?"));
        // The input line of Claude Code has a no-break space (U+00A0) after the glyph.
        assert!(!text_looks_blocked("❯\u{a0}should we continue?"));
        // The same words as narration, with no prompt glyph, still read as a prompt.
        assert!(text_looks_blocked("should we continue?"));
        // A real approval question above an empty input line is still blocked.
        assert!(text_looks_blocked("Do you want to proceed? (y/n)\n❯ "));
    }

    #[test]
    fn busy_detection_matches_working_indicators() {
        // A turn that runs a subprocess prints no fresh output and still reads busy.
        assert!(text_looks_busy(
            "✻ Cogitated for 7m 28s · 1 shell still running\n  esc to interrupt"
        ));
        assert!(text_looks_busy("Thinking…"));
        assert!(text_looks_busy("running build\n… (esc to interrupt)"));
        // An idle prompt and finished output are not busy.
        assert!(!text_looks_busy("› \ntype your message"));
        assert!(!text_looks_busy("Thinking…\n> ask anything"));
        assert!(!text_looks_busy("wrote foo.rs\nall done"));
        assert!(!text_looks_busy(""));
    }

    #[test]
    fn busy_detection_survives_input_box_and_blank_padding() {
        // A real Claude Code frame: the status line sits above the input box, the hint and the blank padding.
        let frame = "\
✻ Churned for 9m 15s · 1 shell still running

╭──────────────────────────────────────────────╮
│ >                                              │
╰──────────────────────────────────────────────╯
  ? for shortcuts


";
        assert!(
            text_looks_busy(frame),
            "busy status line must be detected even below the input box + padding"
        );
        // Another verb in the same layout.
        let frame2 = "\
✻ Brewed for 2m 10s · 1 shell still running

╭──────────────────────────────────────────────╮
│ >                                              │
╰──────────────────────────────────────────────╯
  ? for shortcuts
";
        assert!(text_looks_busy(frame2));
    }

    #[test]
    fn idle_prompt_detection_overrides_stale_busy_text() {
        let frame = "\
✻ Churned for 9m 15s · 1 shell still running

╭──────────────────────────────────────────────╮
│ >                                            │
╰──────────────────────────────────────────────╯
  ? for shortcuts
";
        assert!(text_looks_busy(frame));
        assert!(
            text_looks_idle(frame),
            "visible prompt/input box means the turn is idle despite stale busy text"
        );

        assert!(text_looks_idle("› \ntype your message"));
        assert!(text_looks_idle("────────────────\n❯ \n────────────────"));
        assert!(text_looks_idle("│ >\n"));
        assert!(!text_looks_idle("│ >_ OpenAI Codex (v0.141.0)"));
        assert!(!text_looks_idle("running build\n… (esc to interrupt)"));
    }
}
