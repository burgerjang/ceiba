//! A child process in a pty: a reader thread feeds its output to the emulator, and input goes through a bounded queue.

use super::screen_status::ScreenStatus;
use anyhow::Result;
use ceiba_core::launch::Command;
use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const DEFAULT_SCROLLBACK_LINES: usize = 2_000;
const MIN_SCROLLBACK_LINES: usize = 200;
const MAX_SCROLLBACK_LINES: usize = 5_000;
const WRITE_QUEUE_CAP: usize = 128;
const TERMINAL_REPLY_GRACE: Duration = Duration::from_millis(250);
const TERMINAL_REPLY_TAIL_GRACE: Duration = Duration::from_millis(40);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TerminalReplyPrefix {
    Prefix,
    Complete,
    Invalid,
}

#[derive(Default)]
struct TerminalReplyGuard {
    pending: Vec<u8>,
    since: Option<Instant>,
}

impl TerminalReplyGuard {
    /// Take one encoded key event: a complete terminal reply is swallowed, a possible start of one is held, the rest is released byte for byte.
    fn push(&mut self, bytes: &[u8], now: Instant) -> Vec<Vec<u8>> {
        let released_prefix = if self
            .since
            .is_some_and(|since| now.saturating_duration_since(since) >= self.pending_grace())
            || (bytes.first() == Some(&0x1b)
                && !self.pending.starts_with(b"\x1b]")
                && !self.pending.starts_with(b"\x1bP"))
        {
            self.take_pending()
        } else {
            None
        };
        let mut out: Vec<Vec<u8>> = Vec::new();

        for &byte in bytes {
            if self.pending.is_empty() {
                if matches!(byte, 0x1b | b'[' | b';') {
                    self.pending.push(byte);
                    self.since = Some(now);
                } else if let Some(chunk) = out.last_mut() {
                    chunk.push(byte);
                } else {
                    out.push(vec![byte]);
                }
                continue;
            }

            self.pending.push(byte);
            match terminal_reply_prefix(&self.pending) {
                // The grace is a gap between bytes, so a reply that arrives slowly is held until it ends.
                TerminalReplyPrefix::Prefix => self.since = Some(now),
                TerminalReplyPrefix::Complete => {
                    self.pending.clear();
                    self.since = None;
                }
                TerminalReplyPrefix::Invalid => {
                    if let Some(pending) = self.take_pending() {
                        if let Some(chunk) = out.last_mut() {
                            chunk.extend_from_slice(&pending);
                        } else {
                            out.push(pending);
                        }
                    }
                }
            }
        }
        // A new ESC cannot extend a held candidate that is not a string reply, so that candidate goes out ahead of it.
        if let Some(prefix) = released_prefix {
            out.insert(0, prefix);
        }
        out
    }

    fn flush_due(&mut self, now: Instant) -> Option<Vec<u8>> {
        let since = self.since?;
        (now.saturating_duration_since(since) >= self.pending_grace())
            .then(|| self.take_pending())
            .flatten()
    }

    fn pending_grace(&self) -> Duration {
        if matches!(self.pending.first(), Some(b'[' | b';')) {
            TERMINAL_REPLY_TAIL_GRACE
        } else {
            TERMINAL_REPLY_GRACE
        }
    }

    fn take_pending(&mut self) -> Option<Vec<u8>> {
        self.since = None;
        (!self.pending.is_empty()).then(|| std::mem::take(&mut self.pending))
    }
}

/// Tell a reply of the terminal (an OSC or DCS string, a cursor position report, a private CSI answer) from input a keyboard can produce.
fn terminal_reply_prefix(bytes: &[u8]) -> TerminalReplyPrefix {
    match bytes.first() {
        None => return TerminalReplyPrefix::Prefix,
        // A tail that starts with `;` is what remains when the `CSI` of a position report was consumed earlier.
        Some(b';') => return position_report_tail(bytes),
        _ => {}
    }
    if b"\x1b".starts_with(bytes) {
        return TerminalReplyPrefix::Prefix;
    }
    let body = match bytes {
        [0x1b, b'[', rest @ ..] | [b'[', rest @ ..] => return csi_reply(rest),
        [0x1b, b']', rest @ ..] => rest,
        [0x1b, b'P', rest @ ..] => rest,
        [0x1b] => return TerminalReplyPrefix::Prefix,
        _ => return TerminalReplyPrefix::Invalid,
    };
    string_reply(body)
}

/// An OSC or DCS reply runs to its string terminator; the cap is wide enough for a clipboard answer and still bounded.
fn string_reply(body: &[u8]) -> TerminalReplyPrefix {
    const STRING_REPLY_MAX: usize = 512;
    if body.len() > STRING_REPLY_MAX {
        return TerminalReplyPrefix::Invalid;
    }
    if body.last() == Some(&0x07) || body.ends_with(b"\x1b\\") {
        return TerminalReplyPrefix::Complete;
    }
    TerminalReplyPrefix::Prefix
}

/// The part of a CSI sequence after `CSI`: parameters, then one final letter.
fn csi_reply(body: &[u8]) -> TerminalReplyPrefix {
    const CSI_REPLY_MAX: usize = 32;
    if body.len() > CSI_REPLY_MAX {
        return TerminalReplyPrefix::Invalid;
    }
    let private = body.first() == Some(&b'?');
    let params = if private { &body[1..] } else { body };
    let end = params
        .iter()
        .position(|b| !(b.is_ascii_digit() || *b == b';'));
    let Some(end) = end else {
        // The bytes are still parameters, so they can still become a reply.
        return TerminalReplyPrefix::Prefix;
    };
    let final_byte = params[end];
    if end + 1 != params.len() || !final_byte.is_ascii_alphabetic() {
        return TerminalReplyPrefix::Invalid;
    }
    // A keyboard never sends a private answer; a public one is a reply only as a position report, because arrow and function keys are CSI too.
    let is_reply = if private {
        true
    } else {
        final_byte == b'R' && params[..end].iter().any(u8::is_ascii_digit)
    };
    if is_reply {
        TerminalReplyPrefix::Complete
    } else {
        TerminalReplyPrefix::Invalid
    }
}

/// `;<digits>R`: a position report whose `CSI` and row were already released.
fn position_report_tail(bytes: &[u8]) -> TerminalReplyPrefix {
    const TAIL_MAX: usize = 16;
    if bytes.len() > TAIL_MAX {
        return TerminalReplyPrefix::Invalid;
    }
    let rest = &bytes[1..];
    let digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
    match rest.get(digits) {
        None => TerminalReplyPrefix::Prefix,
        Some(b'R') if digits > 0 && digits + 1 == rest.len() => TerminalReplyPrefix::Complete,
        _ => TerminalReplyPrefix::Invalid,
    }
}

/// A live child process attached to a pty, with the emulator that holds its screen.
pub struct Pty {
    /// The emulator state; the reader thread updates it.
    parser: Arc<Mutex<vt100::Parser>>,
    /// Set by the reader thread on new output, so the pane redraws only after a change.
    dirty: Arc<AtomicBool>,
    /// A count of output reads that never resets; two readings that differ mean fresh output.
    seq: Arc<AtomicU64>,
    master: Box<dyn MasterPty + Send>,
    writer: PtyWriter,
    /// Holds back a terminal reply that arrives split across key events.
    terminal_reply_guard: TerminalReplyGuard,
    child: Box<dyn Child + Send + Sync>,
    /// Set once the child is seen to have exited; the system can reuse a reaped pid, so nothing signals it after this.
    exited: bool,
    exit_success: bool,
    /// The process group, equal to the leader's pid, captured at spawn so that helper processes get the signal after the leader is reaped.
    pgid: Option<i32>,
    /// True once the group got SIGTERM, so that it is signalled only once.
    group_signalled: bool,
    /// The packed `ScreenStatus` of the last read; the reader thread computes it while it holds the parser lock.
    status: Arc<AtomicU8>,
    /// True while a synchronized frame is held; only then does an idle tick check for a timeout.
    synchronized_pending: Arc<AtomicBool>,
    pub rows: u16,
    pub cols: u16,
}

/// The input path that never blocks: the caller queues bytes, and a writer thread does the write that a stuck child can block.
#[derive(Clone)]
struct PtyWriter {
    tx: SyncSender<Vec<u8>>,
    closed: Arc<AtomicBool>,
}

impl PtyWriter {
    fn spawn(mut writer: Box<dyn Write + Send>) -> Self {
        let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(WRITE_QUEUE_CAP);
        let closed = Arc::new(AtomicBool::new(false));
        let closed_for_thread = closed.clone();
        thread::spawn(move || {
            for bytes in rx {
                if writer
                    .write_all(&bytes)
                    .and_then(|_| writer.flush())
                    .is_err()
                {
                    break;
                }
            }
            closed_for_thread.store(true, Ordering::Relaxed);
        });
        Self { tx, closed }
    }

    fn enqueue(&self, bytes: Vec<u8>) -> bool {
        if bytes.is_empty() || self.closed.load(Ordering::Relaxed) {
            return false;
        }
        match self.tx.try_send(bytes) {
            Ok(()) => true,
            Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => false,
        }
    }
}

impl Pty {
    /// Start `cmd` in a new pty of `rows` by `cols`; `pane_id` reaches the child as `CEIBA_PANE` and names its stderr log.
    pub fn spawn(cmd: &Command, pane_id: &str, rows: u16, cols: u16) -> Result<Self> {
        Self::spawn_logging_to(cmd, pane_id, rows, cols, &stderr_log_path(pane_id))
    }

    fn spawn_logging_to(
        cmd: &Command,
        pane_id: &str,
        rows: u16,
        cols: u16,
        stderr_log: &str,
    ) -> Result<Self> {
        let rows = rows.max(1);
        let cols = cols.max(1);
        let pty_system = native_pty_system();
        let pair = pty_system.openpty(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        })?;

        // The shell resolves the program name on PATH when it runs, and it sends stderr to the pane's log file and not to the pty.
        let mut shell_line = String::from("exec ");
        shell_line.push_str(&shell_quote(&cmd.program));
        for arg in &cmd.args {
            shell_line.push(' ');
            shell_line.push_str(&shell_quote(arg));
        }
        shell_line.push_str(" 2>>");
        shell_line.push_str(&shell_quote(stderr_log));

        let mut builder = CommandBuilder::new("sh");
        builder.arg("-c");
        builder.arg(&shell_line);
        if !cmd.cwd.as_os_str().is_empty() {
            builder.cwd(&cmd.cwd);
        }
        builder.env("TERM", "xterm-256color");
        // A hook of the session reads the pane id to report to the pane that runs it.
        builder.env("CEIBA_PANE", pane_id);
        // Clearing comes first, so a variable that the launch both clears and sets keeps the value it sets.
        for name in &cmd.env.unset {
            builder.env_remove(name);
        }
        for (name, value) in &cmd.env.set {
            builder.env(name, value);
        }

        // The handles that can fail are taken before the child starts, so a setup failure leaves no child running.
        let mut reader = pair.master.try_clone_reader()?;
        let writer = pair.master.take_writer()?;
        let child = pair.slave.spawn_command(builder)?;
        // The parent closes its slave handle, so the child alone owns that side of the terminal.
        drop(pair.slave);
        // The process group id is read now, while the leader is alive.
        let pgid = child.process_id().map(|p| p as i32);

        let writer = PtyWriter::spawn(writer);
        let parser = Arc::new(Mutex::new(vt100::Parser::new(
            rows,
            cols,
            scrollback_lines_from_env(),
        )));
        let dirty = Arc::new(AtomicBool::new(true)); // draw the first frame
        let seq = Arc::new(AtomicU64::new(0));
        let status = Arc::new(AtomicU8::new(0));
        let synchronized_pending = Arc::new(AtomicBool::new(false));

        {
            let parser = parser.clone();
            let writer = writer.clone();
            let dirty = dirty.clone();
            let seq = seq.clone();
            let status = status.clone();
            let synchronized_pending = synchronized_pending.clone();
            thread::spawn(move || {
                let mut buf = [0u8; 8192];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) => break, // EOF: the child closed the pty
                        Ok(n) => {
                            let replies = if let Ok(mut p) = parser.lock() {
                                p.process(&buf[..n]);
                                synchronized_pending
                                    .store(p.synchronized_update_pending(), Ordering::Relaxed);
                                // The screen-text signals are computed under the lock that is already held, so drawing never computes them.
                                let text = p.screen().contents();
                                status.store(
                                    ScreenStatus::from_text(&text).to_bits(),
                                    Ordering::Relaxed,
                                );
                                p.take_terminal_replies()
                            } else {
                                Vec::new()
                            };
                            // Replies go through the bounded writer after the lock is released; a full or closed queue drops them, and the reader never waits.
                            writer.enqueue(replies);
                            dirty.store(true, Ordering::Relaxed);
                            seq.fetch_add(1, Ordering::Relaxed);
                        }
                        // EINTR is transient, so reading goes on.
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
                // A frame held by an unfinished synchronized update is released, so the last output of the child shows.
                if let Ok(mut p) = parser.lock() {
                    p.end_synchronized_update();
                    synchronized_pending.store(false, Ordering::Relaxed);
                }
                dirty.store(true, Ordering::Relaxed);
            });
        }

        Ok(Self {
            parser,
            dirty,
            seq,
            master: pair.master,
            writer,
            terminal_reply_guard: TerminalReplyGuard::default(),
            child,
            exited: false,
            exit_success: false,
            pgid,
            group_signalled: false,
            status,
            synchronized_pending,
            rows,
            cols,
        })
    }

    /// True, and reset, when the screen changed since the last call or a held synchronized frame timed out.
    pub fn take_dirty(&self) -> bool {
        let mut expired = false;
        // A held frame is checked here on idle ticks too, so a missing end marker cannot freeze a quiet pane.
        if self.synchronized_pending.load(Ordering::Relaxed) {
            if let Ok(mut parser) = self.parser.try_lock() {
                expired = parser.expire_synchronized_update();
                self.synchronized_pending
                    .store(parser.synchronized_update_pending(), Ordering::Relaxed);
            }
        }
        self.dirty.swap(false, Ordering::Relaxed) || expired
    }

    /// The count of output reads; it never resets.
    pub fn output_seq(&self) -> u64 {
        self.seq.load(Ordering::Relaxed)
    }

    /// What the text on the screen says about the session; use it only for a pane that sent no hook event.
    pub fn screen_status(&self) -> ScreenStatus {
        ScreenStatus::from_bits(self.status.load(Ordering::Relaxed))
    }

    /// The emulator: lock it, then draw from `render_screen()` or read the live state from `screen()`.
    pub fn parser(&self) -> &Arc<Mutex<vt100::Parser>> {
        &self.parser
    }

    /// Scroll the view through the scrollback; a positive `delta` shows older lines. True when the offset changed.
    pub fn scroll_by(&self, delta: isize) -> bool {
        if let Ok(mut p) = self.parser.lock() {
            let cur = p.screen().scrollback() as isize;
            let next = (cur + delta).max(0) as usize;
            p.set_scrollback(next);
            return p.screen().scrollback() != cur as usize;
        }
        false
    }

    /// Jump back to the live bottom of the scrollback.
    pub fn scroll_reset(&self) {
        if let Ok(mut p) = self.parser.lock() {
            p.set_scrollback(0);
        }
    }

    /// Send raw bytes to the child; false when the queue is full or closed.
    pub fn send(&mut self, bytes: &[u8]) -> bool {
        self.scroll_reset();
        self.writer.enqueue(bytes.to_vec())
    }

    /// Pass one encoded user key through the reply guard; the caller sends the chunks that come back.
    pub fn filtered_key_chunks(&mut self, bytes: &[u8]) -> Vec<Vec<u8>> {
        self.terminal_reply_guard.push(bytes, Instant::now())
    }

    /// The bytes that the reply guard held, once its grace has passed.
    pub fn pending_key_due(&mut self) -> Option<Vec<u8>> {
        self.terminal_reply_guard.flush_due(Instant::now())
    }

    /// True when the child turned on bracketed paste (DECSET 2004).
    pub fn bracketed_paste_enabled(&self) -> bool {
        self.parser
            .lock()
            .map(|parser| parser.screen().bracketed_paste())
            .unwrap_or(false)
    }

    /// Paste text; with bracketed paste on, the paste markers wrap it, so a newline inserts a line and does not submit.
    pub fn paste(&mut self, text: &str) -> bool {
        self.scroll_reset();
        let bracketed = self.bracketed_paste_enabled();
        self.writer.enqueue(paste_bytes(text, bracketed))
    }

    /// Paste a prepared prompt behind a `---` separator, which keeps it apart from an unsent draft, then send its submit key.
    pub fn paste_and_submit(&mut self, bytes: &[u8]) -> bool {
        self.scroll_reset();
        let bracketed = self.bracketed_paste_enabled();
        self.writer
            .enqueue(paste_and_submit_payload(bytes, bracketed))
    }

    /// True when the child asked for mouse reports; wheel and click then belong to the child and not to the scrollback.
    pub fn mouse_wanted(&self) -> bool {
        self.parser
            .lock()
            .map(|p| p.screen().mouse_protocol_mode() != vt100::MouseProtocolMode::None)
            .unwrap_or(false)
    }

    /// Send one mouse event in the child's encoding: `cb` is 0, 1, 2 for a button, 64 or 65 for the wheel, 3 for none; `col` and `row` are 1-based in the pane.
    pub fn forward_mouse(
        &mut self,
        cb: u16,
        release: bool,
        motion: bool,
        col: u16,
        row: u16,
    ) -> bool {
        let (mode, encoding) = match self.parser.lock() {
            Ok(p) => (
                p.screen().mouse_protocol_mode(),
                p.screen().mouse_protocol_encoding(),
            ),
            Err(_) => return false,
        };
        if !mouse_allowed(mode, release, motion, cb) {
            return false;
        }
        let bytes = mouse_sequence(encoding, cb, release, motion, col, row);
        self.writer.enqueue(bytes)
    }

    /// Resize the pty and the emulator together; a size below 1 becomes 1.
    pub fn resize(&mut self, rows: u16, cols: u16) {
        let rows = rows.max(1);
        let cols = cols.max(1);
        if rows == self.rows && cols == self.cols {
            return;
        }
        // The parser lock is held across the resize: the child can repaint right after SIGWINCH, and its output must meet the new size.
        let Ok(mut p) = self.parser.lock() else {
            return;
        };
        if self
            .master
            .resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .is_err()
        {
            return;
        }
        p.set_size(rows, cols);
        self.synchronized_pending.store(false, Ordering::Relaxed);
        self.rows = rows;
        self.cols = cols;
        self.dirty.store(true, Ordering::Relaxed);
    }

    /// True while the child runs; the first false also records how it exited.
    pub fn is_alive(&mut self) -> bool {
        if self.exited {
            return false;
        }
        match self.child.try_wait() {
            Ok(None) => true,
            result => {
                // `Ok(Some(_))` reaped the child and `Err` cannot tell; in both cases its pid gets no signal after this.
                self.exited = true;
                self.exit_success = result.ok().flatten().is_some_and(|status| status.success());
                false
            }
        }
    }

    /// True when the child has exited with status 0.
    pub fn exited_successfully(&self) -> bool {
        self.exited && self.exit_success
    }

    /// Terminate the child and its process group; used when a pane closes and when the app exits.
    pub fn kill(&mut self) {
        self.terminate();
    }

    /// Send SIGTERM to the child's process group, once; the group id comes from spawn, so helper processes stop after the leader is gone.
    pub fn signal_group(&mut self) {
        if self.group_signalled {
            return;
        }
        self.group_signalled = true;
        if let Some(pgid) = self.pgid {
            unsafe {
                libc::killpg(pgid, libc::SIGTERM);
            }
        }
    }

    fn terminate(&mut self) {
        // The group gets its signal even when the leader was reaped, so its helper processes do not stay behind.
        self.signal_group();
        // The leader is killed and reaped only when it was not reaped before, so no zombie stays and no reused pid is hit.
        if !self.exited {
            let _ = self.child.kill();
            let _ = self.child.wait();
            self.exited = true;
        }
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        self.terminate();
    }
}

fn scrollback_lines_from_env() -> usize {
    parse_scrollback_lines(std::env::var("CEIBA_SCROLLBACK_LINES").ok().as_deref())
}

fn parse_scrollback_lines(raw: Option<&str>) -> usize {
    raw.and_then(|s| s.trim().parse::<usize>().ok())
        .unwrap_or(DEFAULT_SCROLLBACK_LINES)
        .clamp(MIN_SCROLLBACK_LINES, MAX_SCROLLBACK_LINES)
}

fn paste_bytes(text: &str, bracketed: bool) -> Vec<u8> {
    if !bracketed {
        return text.as_bytes().to_vec();
    }
    let mut bytes = Vec::with_capacity(b"\x1b[200~".len() + text.len() + b"\x1b[201~".len());
    bytes.extend_from_slice(b"\x1b[200~");
    bytes.extend_from_slice(text.as_bytes());
    bytes.extend_from_slice(b"\x1b[201~");
    bytes
}

/// The bytes for `Pty::paste_and_submit`: the separator, the pasted text, then the submit key that `bytes` ended with.
fn paste_and_submit_payload(bytes: &[u8], bracketed: bool) -> Vec<u8> {
    let (body, submit) = bytes
        .strip_suffix(b"\r")
        .map(|body| (body, Some(b"\r".as_slice())))
        .or_else(|| {
            bytes
                .strip_suffix(b"\n")
                .map(|body| (body, Some(b"\n".as_slice())))
        })
        .unwrap_or((bytes, None));
    let text = String::from_utf8_lossy(body);
    let separated = format!("\n\n---\n\n{text}");
    let mut payload = paste_bytes(&separated, bracketed);
    if let Some(submit) = submit {
        payload.extend_from_slice(submit);
    }
    payload
}

/// True when the child's reporting mode takes this mouse event; `cb == 3` with `motion` is a move with no button held.
fn mouse_allowed(mode: vt100::MouseProtocolMode, release: bool, motion: bool, cb: u16) -> bool {
    use vt100::MouseProtocolMode as M;
    let plain_motion = motion && cb == 3;
    match mode {
        M::None => false,
        M::Press => !release && !motion,
        M::PressRelease => !motion,
        M::ButtonMotion => !plain_motion,
        M::AnyMotion => true,
    }
}

/// Encode a mouse event for the child's encoding; `cb` is the base button code, `col` and `row` are 1-based in the pane.
fn mouse_sequence(
    encoding: vt100::MouseProtocolEncoding,
    cb: u16,
    release: bool,
    motion: bool,
    col: u16,
    row: u16,
) -> Vec<u8> {
    match encoding {
        // SGR (1006): `ESC [ < Cb ; Cx ; Cy`, then `M` for a press or `m` for a release.
        vt100::MouseProtocolEncoding::Sgr => {
            let final_cb = cb + if motion { 32 } else { 0 };
            let end = if release { 'm' } else { 'M' };
            format!("\x1b[<{final_cb};{col};{row}{end}").into_bytes()
        }
        // X10 and UTF-8: `ESC [ M Cb Cx Cy`, each value offset by 32.
        _ => {
            let base = if cb >= 64 {
                cb // a wheel code carries its own bit
            } else if release {
                3 // X10 reports every button release as button 3
            } else {
                cb + if motion { 32 } else { 0 } // press or drag
            };
            let enc = |v: u16| -> u8 { v.saturating_add(32).min(255) as u8 };
            vec![0x1b, b'[', b'M', enc(base), enc(col), enc(row)]
        }
    }
}

/// Quote a token in POSIX single quotes, so it is safe inside `sh -c`.
fn shell_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// The stderr log of a pane under `logs/` in the data root; the call creates the folder 0700 and the file 0600.
pub fn stderr_log_path(pane_id: &str) -> String {
    stderr_log_path_in(&ceiba_core::private::data_root().join("logs"), pane_id)
}

fn stderr_log_path_in(dir: &Path, pane_id: &str) -> String {
    let _ = ceiba_core::private::create_dir_private(dir);
    let safe: String = pane_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let path = dir.join(format!("{safe}.stderr.log"));
    // The file exists owner-only before the shell appends to it.
    let _ = ceiba_core::private::open_private(&path, true);
    path.to_string_lossy().into_owned()
}

#[cfg(test)]
mod fixture {
    use super::*;

    /// A pane for a test; its stderr log is in a temporary folder that is removed after the pane.
    pub(super) struct TestPane {
        pub(super) pty: Pty,
        _logs: tempfile::TempDir,
    }

    pub(super) fn spawn(cmd: &Command, pane_id: &str, rows: u16, cols: u16) -> TestPane {
        let logs = tempfile::tempdir().unwrap();
        let log = stderr_log_path_in(logs.path(), pane_id);
        let pty = Pty::spawn_logging_to(cmd, pane_id, rows, cols, &log).unwrap();
        TestPane { pty, _logs: logs }
    }

    pub(super) fn sh(script: &str) -> Command {
        Command {
            program: "sh".into(),
            args: vec!["-c".into(), script.into()],
            cwd: std::env::temp_dir(),
            env: Default::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bare_cursor_position_suffix_never_reaches_the_child() {
        let start = Instant::now();
        let mut guard = TerminalReplyGuard::default();
        let mut forwarded = Vec::new();
        for (i, byte) in b";1R".iter().enumerate() {
            forwarded.extend(guard.push(
                std::slice::from_ref(byte),
                start + Duration::from_millis(i as u64),
            ));
        }
        assert!(forwarded.is_empty(), "CPR suffix leaked: {forwarded:?}");
    }

    /// A report whose bytes arrive with gaps is still a reply: the grace counts from the last byte and not from the first.
    #[test]
    fn a_slowly_arriving_cursor_position_report_still_never_reaches_the_child() {
        for gap in [1u64, 30, 45, 120] {
            let start = Instant::now();
            let mut guard = TerminalReplyGuard::default();
            let mut forwarded = Vec::new();
            for (i, byte) in b"\x1b[66;1R".iter().enumerate() {
                forwarded.extend(guard.push(
                    std::slice::from_ref(byte),
                    start + Duration::from_millis(i as u64 * gap),
                ));
            }
            assert!(
                forwarded.is_empty(),
                "gap {gap}ms leaked {:?}",
                String::from_utf8_lossy(&forwarded.concat())
            );
        }
    }

    /// Drive the guard one byte at a time, the way a reply arrives.
    fn forwarded(seq: &[u8]) -> Vec<u8> {
        let start = Instant::now();
        let mut guard = TerminalReplyGuard::default();
        let mut out = Vec::new();
        for (i, b) in seq.iter().enumerate() {
            out.extend(guard.push(
                std::slice::from_ref(b),
                start + Duration::from_millis(i as u64),
            ));
        }
        if let Some(rest) = guard.flush_due(start + TERMINAL_REPLY_GRACE * 3) {
            out.push(rest);
        }
        out.concat()
    }

    /// A child asks the terminal several questions when it starts, and every answer comes back on the path of the keys.
    #[test]
    fn no_terminal_answer_reaches_the_child() {
        for reply in [
            &b"\x1b[66;1R"[..],                  // position report
            b"\x1b[?62;4c",                      // device attributes
            b"\x1b[?11u",                        // keyboard flags
            b"\x1b]10;rgb:c4c4/caca/d5d5\x1b\\", // foreground
            b"\x1b]11;rgb:1e1e/1e1e/2e2e\x07",   // background, BEL-ended
            b"\x1bP>|codex 1.0\x1b\\",           // version
        ] {
            let leaked = forwarded(reply);
            assert!(
                leaked.is_empty(),
                "{:?} leaked {:?}",
                String::from_utf8_lossy(reply),
                String::from_utf8_lossy(&leaked)
            );
        }
    }

    #[test]
    fn terminal_answers_are_consumed_regardless_of_event_chunking() {
        let cases: &[&[&[u8]]] = &[
            &[b"\x1b[", b"66", b";1R"],
            &[b"\x1b[66;1R"],
            &[b"\x1b]", b"11;rgb:1e1e/1e1e/2e2e\x1b\\"],
            &[b"\x1b]11;rgb:1e1e/1e1e/2e2e\x1b\\"],
        ];
        for chunks in cases {
            let start = Instant::now();
            let mut guard = TerminalReplyGuard::default();
            let mut leaked = Vec::new();
            for (i, chunk) in chunks.iter().enumerate() {
                leaked.extend(guard.push(chunk, start + Duration::from_millis(i as u64)));
            }
            if let Some(rest) = guard.flush_due(start + TERMINAL_REPLY_GRACE * 3) {
                leaked.push(rest);
            }
            assert!(
                leaked.is_empty(),
                "terminal reply leaked under chunking {chunks:?}: {:?}",
                String::from_utf8_lossy(&leaked.concat())
            );
        }
    }

    /// Arrow and function keys are CSI too, and a guard that swallowed them would break the keyboard.
    #[test]
    fn every_real_key_still_reaches_the_child() {
        for key in [
            &b"\x1b[A"[..], // up
            b"\x1b[1;2A",   // shift-up
            b"\x1b[15~",    // F5
            b"\x1b[H",      // home
            b"\x1bOP",      // F1
            b"\x1b",        // a bare Escape
            b"hello",
        ] {
            assert_eq!(
                forwarded(key),
                key.to_vec(),
                "{:?} was swallowed",
                String::from_utf8_lossy(key)
            );
        }
    }

    #[test]
    fn an_ordinary_semicolon_sequence_is_preserved_byte_for_byte() {
        let start = Instant::now();
        let mut guard = TerminalReplyGuard::default();
        let mut forwarded = guard.push(b";", start);
        forwarded.extend(guard.push(b"x", start + Duration::from_millis(1)));
        assert_eq!(forwarded.concat(), b";x");
    }

    #[test]
    fn a_bare_fragmented_cursor_position_tail_never_reaches_the_child() {
        let start = Instant::now();
        let mut guard = TerminalReplyGuard::default();
        let mut forwarded = Vec::new();
        for (i, byte) in b"[4;1R".iter().enumerate() {
            forwarded.extend(guard.push(
                std::slice::from_ref(byte),
                start + Duration::from_millis(i as u64),
            ));
        }
        assert!(forwarded.is_empty(), "bare CPR tail leaked: {forwarded:?}");
        assert_eq!(guard.flush_due(start + TERMINAL_REPLY_GRACE * 2), None);
    }

    #[test]
    fn an_ordinary_open_bracket_is_released_after_the_short_tail_grace() {
        let start = Instant::now();
        let mut guard = TerminalReplyGuard::default();
        assert!(guard.push(b"[", start).is_empty());
        assert_eq!(
            guard.flush_due(start + TERMINAL_REPLY_TAIL_GRACE),
            Some(b"[".to_vec())
        );
    }

    #[test]
    fn an_ordinary_open_bracket_sequence_is_preserved_byte_for_byte() {
        let start = Instant::now();
        let mut guard = TerminalReplyGuard::default();
        let mut forwarded = guard.push(b"[", start);
        forwarded.extend(guard.push(b"x", start + Duration::from_millis(1)));
        assert_eq!(forwarded.concat(), b"[x");
    }

    #[test]
    fn a_fragmented_cursor_position_report_never_reaches_the_child() {
        let start = Instant::now();
        let mut guard = TerminalReplyGuard::default();
        let mut forwarded = Vec::new();
        forwarded.extend(guard.push(b"\x1b", start));
        for (i, byte) in b"[80;1R".iter().enumerate() {
            forwarded.extend(guard.push(
                std::slice::from_ref(byte),
                start + Duration::from_millis(150 + i as u64),
            ));
        }
        assert!(forwarded.is_empty(), "CPR bytes leaked: {forwarded:?}");
        assert_eq!(guard.flush_due(start + TERMINAL_REPLY_GRACE * 2), None);
    }

    #[test]
    fn a_real_escape_key_is_forwarded_after_the_reply_grace() {
        let start = Instant::now();
        let mut guard = TerminalReplyGuard::default();
        assert!(guard.push(b"\x1b", start).is_empty());
        assert_eq!(
            guard.flush_due(start + TERMINAL_REPLY_GRACE),
            Some(b"\x1b".to_vec())
        );
    }

    #[test]
    fn a_non_cpr_escape_sequence_is_preserved_byte_for_byte() {
        let start = Instant::now();
        let mut guard = TerminalReplyGuard::default();
        let mut forwarded = guard.push(b"\x1b", start);
        forwarded.extend(guard.push(b"[", start + Duration::from_millis(1)));
        forwarded.extend(guard.push(b"A", start + Duration::from_millis(2)));
        assert_eq!(forwarded.concat(), b"\x1b[A");
    }

    #[test]
    fn scrollback_env_defaults_and_clamps() {
        assert_eq!(parse_scrollback_lines(None), DEFAULT_SCROLLBACK_LINES);
        assert_eq!(
            parse_scrollback_lines(Some("bad")),
            DEFAULT_SCROLLBACK_LINES
        );
        assert_eq!(parse_scrollback_lines(Some("10")), MIN_SCROLLBACK_LINES);
        assert_eq!(parse_scrollback_lines(Some("999999")), MAX_SCROLLBACK_LINES);
        assert_eq!(parse_scrollback_lines(Some("1200")), 1200);
    }

    #[test]
    fn bracketed_paste_is_one_enqueued_payload() {
        assert_eq!(paste_bytes("abc", false), b"abc");
        assert_eq!(paste_bytes("a\nb", true), b"\x1b[200~a\nb\x1b[201~");
    }

    #[test]
    fn paste_and_submit_separates_from_any_existing_unsent_draft() {
        // The separator leads the paste, so the prompt does not join a draft that the user typed and did not send.
        let payload = paste_and_submit_payload(b"do the thing\r", false);
        assert_eq!(payload, b"\n\n---\n\ndo the thing\r");

        // With bracketed paste the separator is inside the markers and the submit byte comes after them.
        let bracketed = paste_and_submit_payload(b"multi\nline\n", true);
        assert_eq!(
            bracketed,
            b"\x1b[200~\n\n---\n\nmulti\nline\x1b[201~\n".to_vec()
        );

        // Without a submit suffix the text is still separated and nothing follows it.
        let no_submit = paste_and_submit_payload(b"no newline here", false);
        assert_eq!(no_submit, b"\n\n---\n\nno newline here");
    }

    #[test]
    fn shell_quote_wraps_and_escapes() {
        assert_eq!(shell_quote("codex"), "'codex'");
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
    }

    #[test]
    fn stderr_log_path_sanitizes_id() {
        let logs = tempfile::tempdir().unwrap();
        let p = stderr_log_path_in(logs.path(), "new:codex");
        assert!(p.ends_with("new_codex.stderr.log"), "got {p}");
        assert!(Path::new(&p).is_file(), "the log file is created: {p}");
        let p2 = stderr_log_path_in(logs.path(), "11111111-2222-7333");
        assert!(p2.ends_with("11111111-2222-7333.stderr.log"), "got {p2}");
    }

    #[test]
    fn mouse_sequence_sgr_wheel_and_drag() {
        use vt100::MouseProtocolEncoding::Sgr;
        // Wheel up at column 5, row 3: a press without motion.
        assert_eq!(
            mouse_sequence(Sgr, 64, false, false, 5, 3),
            b"\x1b[<64;5;3M"
        );
        // Wheel down.
        assert_eq!(
            mouse_sequence(Sgr, 65, false, false, 1, 1),
            b"\x1b[<65;1;1M"
        );
        // A left release ends with a lowercase m.
        assert_eq!(mouse_sequence(Sgr, 0, true, false, 2, 4), b"\x1b[<0;2;4m");
        // A left drag sets the motion bit (+32).
        assert_eq!(mouse_sequence(Sgr, 0, false, true, 2, 4), b"\x1b[<32;2;4M");
    }

    #[test]
    fn mouse_sequence_x10_offsets_by_32() {
        use vt100::MouseProtocolEncoding::Default;
        // Wheel up at column 1, row 1: ESC [ M, then 64+32, 1+32, 1+32.
        assert_eq!(
            mouse_sequence(Default, 64, false, false, 1, 1),
            vec![0x1b, b'[', b'M', 96, 33, 33]
        );
        // A release is reported as button 3, so 3+32 = 35.
        assert_eq!(
            mouse_sequence(Default, 0, true, false, 1, 1),
            vec![0x1b, b'[', b'M', 35, 33, 33]
        );
    }

    #[test]
    fn mouse_allowed_respects_mode() {
        use vt100::MouseProtocolMode::*;
        // None forwards nothing.
        assert!(!mouse_allowed(None, false, false, 64));
        // Press takes a wheel or a press, and no release or motion.
        assert!(mouse_allowed(Press, false, false, 64));
        assert!(!mouse_allowed(Press, true, false, 0));
        assert!(!mouse_allowed(Press, false, true, 0));
        // PressRelease takes a release and no motion.
        assert!(mouse_allowed(PressRelease, true, false, 0));
        assert!(!mouse_allowed(PressRelease, false, true, 0));
        // ButtonMotion takes a drag and no move without a button (cb == 3).
        assert!(mouse_allowed(ButtonMotion, false, true, 0));
        assert!(!mouse_allowed(ButtonMotion, false, true, 3));
        // AnyMotion takes everything, a move without a button too.
        assert!(mouse_allowed(AnyMotion, false, true, 3));
    }
}

#[cfg(test)]
mod account_env {
    use super::*;
    use ceiba_core::launch::LaunchEnv;
    use std::path::PathBuf;

    const LEAK: &str = "HOME";
    const SLOT: &str = "CEIBA_ACCOUNT_ENV_TEST_SLOT";

    fn read_pane(pty: &Pty, deadline: Duration) -> String {
        let start = Instant::now();
        loop {
            let text = {
                let parser = pty.parser().lock().unwrap();
                parser.screen().contents()
            };
            if text.contains("done") || start.elapsed() >= deadline {
                return text;
            }
            thread::sleep(Duration::from_millis(25));
        }
    }

    /// The environment of the child decides the account of a pane, so this reads back what a real child saw.
    #[test]
    fn the_child_runs_with_the_account_environment_and_without_an_ambient_one() {
        // HOME stands in for an ambient credential: it is inherited, the shell does not need it, and no test has to call `set_var`.
        assert!(
            std::env::var_os(LEAK).is_some(),
            "{LEAK} is not inherited here"
        );
        let cmd = Command {
            program: "sh".to_string(),
            args: vec![
                "-c".to_string(),
                format!("printf 'slot=[%s] leak=[%s] done' \"${SLOT}\" \"${LEAK}\""),
            ],
            cwd: PathBuf::from("/tmp"),
            env: LaunchEnv {
                set: vec![(SLOT.to_string(), "/slot/for/this/account".to_string())],
                unset: vec![LEAK.to_string()],
            },
        };

        let pane = fixture::spawn(&cmd, "account-env-test", 10, 120);
        let text = read_pane(&pane.pty, Duration::from_secs(10));

        assert!(
            text.contains("slot=[/slot/for/this/account]"),
            "the slot's variable never reached the child: {text:?}"
        );
        assert!(
            text.contains("leak=[]"),
            "an ambient variable survived into the pane, so the slot does not decide the account: {text:?}"
        );
    }

    #[test]
    fn the_child_sees_its_pane_id() {
        let cmd = fixture::sh("printf 'pane=[%s] done' \"$CEIBA_PANE\"");
        let pane = fixture::spawn(&cmd, "new:codex:pane-id-test", 4, 80);
        let text = read_pane(&pane.pty, Duration::from_secs(10));
        assert!(text.contains("pane=[new:codex:pane-id-test]"), "{text:?}");
    }
}

#[cfg(test)]
mod terminal_queries {
    use super::*;

    #[test]
    fn cloned_writer_shares_a_bounded_fifo_without_blocking_when_full() {
        let (tx, rx) = mpsc::sync_channel(2);
        let writer = PtyWriter {
            tx,
            closed: Arc::new(AtomicBool::new(false)),
        };
        let replies = writer.clone();
        assert!(writer.enqueue(b"draft".to_vec()));
        assert!(replies.enqueue(b"\x1b[3;5R".to_vec()));
        assert!(!replies.enqueue(b"\x1b[7;9R".to_vec()));
        assert_eq!(rx.try_recv().unwrap(), b"draft");
        assert_eq!(rx.try_recv().unwrap(), b"\x1b[3;5R");
        assert!(replies.enqueue(b"\x1b[7;9R".to_vec()));
        assert_eq!(rx.try_recv().unwrap(), b"\x1b[7;9R");
        writer.closed.store(true, Ordering::Relaxed);
        assert!(!replies.enqueue(b"closed".to_vec()));
    }

    #[test]
    fn child_cursor_queries_receive_pane_local_replies_without_user_input() {
        // The short read timeout of the terminal lets a missing reply fail the test and not wait for a key.
        let script = r#"stty raw -echo min 0 time 5
printf '\033[3;5H\033[6n\033[7;9H\033[6n'
reply=$(dd bs=1 count=12 2>/dev/null | od -An -tx1 | tr -d ' \n')
printf '\033[Hreply=%s done' "$reply""#;
        let mut pane = fixture::spawn(&fixture::sh(script), "child-cursor-query-test", 10, 100);
        let deadline = Instant::now() + Duration::from_secs(5);
        let text = loop {
            let text = pane.pty.parser.lock().unwrap().screen().contents();
            if text.contains("done") && !pane.pty.is_alive() {
                break text;
            }
            assert!(Instant::now() < deadline, "child did not finish: {text:?}");
            thread::sleep(Duration::from_millis(10));
        };
        assert!(pane.pty.exited_successfully(), "child failed: {text:?}");
        assert!(
            text.contains("reply=1b5b333b35521b5b373b3952 done"),
            "child did not receive its query-time cursor positions: {text:?}"
        );
    }
}

#[cfg(test)]
mod synchronized_presentation {
    use super::*;

    fn pane(id: &str, pause: bool) -> fixture::TestPane {
        let script = format!(
            "printf 'old\\033[?2026h\\rnew'; {}",
            if pause { "sleep 3" } else { ":" }
        );
        fixture::spawn(&fixture::sh(&script), id, 4, 24)
    }

    #[test]
    fn an_idle_pane_requests_a_redraw_when_a_missing_end_marker_expires() {
        let pane = pane("sync-timeout-test", true);
        let session = &pane.pty;
        let deadline = Instant::now() + Duration::from_secs(3);
        while !session.synchronized_pending.load(Ordering::Relaxed) {
            assert!(Instant::now() < deadline, "child never began its frame");
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            session.parser.lock().unwrap().render_screen().contents(),
            "old"
        );
        session.take_dirty(); // consume the output notice, then go idle
        loop {
            if session.take_dirty() {
                assert_eq!(
                    session.parser.lock().unwrap().render_screen().contents(),
                    "new"
                );
                break;
            }
            assert!(
                Instant::now() < deadline,
                "idle frame timeout did not request a redraw"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn eof_releases_the_final_frame_even_without_an_end_marker() {
        let pane = pane("sync-eof-test", false);
        let session = &pane.pty;
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let parser = session.parser.lock().unwrap();
            if parser.screen().contents() == "new" && !parser.synchronized_update_pending() {
                assert_eq!(parser.render_screen().contents(), "new");
                break;
            }
            drop(parser);
            assert!(Instant::now() < deadline, "EOF left the presentation held");
            thread::sleep(Duration::from_millis(10));
        }
    }
}

// The vendored vt100 crate is outside the workspace, so its reflow is tested here through its public API.

#[cfg(test)]
mod vt100_reflow {
    use vt100::Parser;

    #[test]
    fn a_one_column_pane_can_receive_and_repaint_wide_text_after_shrink() {
        let mut parser = Parser::new(3, 8, 100);
        parser.process("한국어".as_bytes());
        parser.set_size(3, 1);
        parser.process("\x1b[H한\x1b[Hok".as_bytes());
        assert_eq!(parser.screen().size(), (3, 1));
        assert!(parser.screen().contents().contains('k'));
        parser.set_size(3, 8);
        parser.process("\x1b[2J\x1b[H한국어".as_bytes());
        assert_eq!(parser.screen().contents(), "한국어");
    }

    #[test]
    fn shrinking_an_addressed_row_does_not_leave_half_a_wide_glyph() {
        let mut parser = Parser::new(3, 8, 100);
        parser.process("\x1b[HAB한\x1b[2;1H한글".as_bytes());
        parser.set_size(3, 3);
        parser.process(b"\x1b[1;3Hx\x1b[2;3Hy");
        assert_eq!(
            parser.screen().rows(0, 3).collect::<Vec<_>>(),
            ["ABx", "한y", ""]
        );
    }

    /// The pane as drawn: one string per row with blanks as spaces, so a test sees the shape a user sees.
    fn painted(p: &Parser) -> Vec<String> {
        let s = p.screen();
        let (rows, cols) = s.size();
        (0..rows)
            .map(|r| {
                let mut line = String::new();
                let mut skip = false;
                for c in 0..cols {
                    if skip {
                        skip = false;
                        continue;
                    }
                    match s.cell(r, c) {
                        Some(cell) if cell.has_contents() => {
                            skip = cell.is_wide();
                            line.push_str(&cell.contents());
                        }
                        _ => line.push(' '),
                    }
                }
                line.trim_end().to_string()
            })
            .collect()
    }

    /// Claude-style output streams long lines that wrap and scroll off the top, and widening must rewrap them.
    #[test]
    fn widening_rewraps_lines_that_already_scrolled_past() {
        let mut p = Parser::new(8, 20, 100);
        for i in 0..6 {
            p.process(format!("line {i} is longer than twenty columns wide\r\n").as_bytes());
        }
        p.set_size(8, 60);
        let seen = painted(&p);
        assert!(
            seen.iter()
                .any(|l| l == "line 5 is longer than twenty columns wide"),
            "a line that wrapped at 20 columns should occupy one row at 60: {seen:#?}"
        );
        assert!(
            !seen.iter().any(|l| l == "line 5 is longer tha"),
            "no row may keep the old 20-column wrap: {seen:#?}"
        );
    }

    /// Narrowing is the same operation in reverse.
    #[test]
    fn narrowing_rewraps_instead_of_truncating() {
        let mut p = Parser::new(8, 60, 100);
        p.process(b"line 0 is longer than twenty columns wide\r\n");
        p.set_size(8, 20);
        let seen = painted(&p);
        assert!(
            seen.iter().any(|l| l == "line 0 is longer tha"),
            "{seen:#?}"
        );
        assert!(
            seen.iter().any(|l| l == "n twenty columns wid"),
            "{seen:#?}"
        );
    }

    /// Codex-style output uses absolute cursor addressing and the application repaints it, so reflow leaves it alone.
    #[test]
    fn a_repainted_region_is_untouched_by_widening() {
        let mut p = Parser::new(4, 20, 100);
        for r in 1..=4 {
            p.process(format!("\x1b[{r};1H\x1b[Krepaint row {r}").as_bytes());
        }
        let before = painted(&p);
        p.set_size(4, 60);
        assert_eq!(before, painted(&p));
    }

    /// A narrowed painted screen keeps the rows it showed, so text does not move while the window is dragged.
    #[test]
    fn a_repainted_screen_keeps_its_rows_when_narrowed() {
        let mut p = Parser::new(6, 60, 100);
        for r in 1..=6 {
            p.process(format!("\x1b[{r};1H\x1b[Krow {r} ").as_bytes());
            p.process("x".repeat(50).as_bytes());
        }
        let before = painted(&p);
        p.set_size(6, 40);
        let after = painted(&p);

        assert_eq!(after.len(), before.len(), "{after:#?}");
        for (i, (was, now)) in before.iter().zip(after.iter()).enumerate() {
            assert!(
                now.trim_end().len() <= 40,
                "row {i} is wider than the pane: {now:?}"
            );
            assert!(
                was.starts_with(now.trim_end()),
                "row {i} is no longer the row it was:\n  was: {was:?}\n  now: {now:?}"
            );
        }
    }

    /// A streamed transcript above a painted footer still rewraps, and the footer keeps its rows.
    #[test]
    fn a_streamed_transcript_still_rewraps_under_a_painted_footer() {
        let mut p = Parser::new(8, 20, 100);
        for i in 0..6 {
            p.process(format!("line {i} is longer than twenty columns wide\r\n").as_bytes());
        }
        p.process(b"\x1b[8;1H\x1b[Kfooter stays put");
        p.set_size(8, 60);
        let seen = painted(&p);

        assert!(
            seen.iter()
                .any(|l| l == "line 5 is longer than twenty columns wide"),
            "the streamed part stopped rewrapping: {seen:#?}"
        );
        assert!(
            seen.iter().any(|l| l == "footer stays put"),
            "the painted row was lost: {seen:#?}"
        );
    }

    /// A painted row that scrolled off is history that is never repainted, so widening rewraps it like any other line.
    #[test]
    fn a_painted_row_that_scrolled_off_still_rewraps() {
        let mut p = Parser::new(4, 20, 100);
        for r in 1..=10 {
            p.process(format!("\x1b[4;1H\x1b[Kpainted line {r} runs past twenty").as_bytes());
            p.process(b"\n");
        }
        p.set_size(4, 60);
        let seen = painted(&p);
        let all = format!("{seen:#?}");
        assert!(
            seen.iter().any(|l| l.len() > 20),
            "scrolled-off painted rows kept the old width: {all}"
        );
    }

    /// VPA addresses a row as absolutely as CUP, so a screen painted with it keeps its rows too.
    #[test]
    fn a_screen_painted_with_vpa_keeps_its_rows_when_narrowed() {
        let mut p = Parser::new(6, 60, 100);
        for r in 1..=6 {
            p.process(format!("\x1b[{r}d\r\x1b[Krow {r} ").as_bytes());
            p.process("x".repeat(50).as_bytes());
        }
        let before = painted(&p);
        p.set_size(6, 40);
        let after = painted(&p);
        for (i, (was, now)) in before.iter().zip(after.iter()).enumerate() {
            assert!(
                was.starts_with(now.trim_end()),
                "row {i} moved:\n  was: {was:?}\n  now: {now:?}"
            );
        }
    }

    #[test]
    fn rewrapping_history_keeps_the_live_viewport_and_cursor_at_their_addresses() {
        let mut p = Parser::new(8, 20, 100);
        for i in 0..20 {
            p.process(format!("history {i} has a long wrapped transcript line\r\n").as_bytes());
        }
        p.process(b"\x1b[2J\x1b[2;1Hlive row\x1b[4;1H> draft");
        let before = painted(&p);
        let cursor = p.screen().cursor_position();

        for cols in [60, 12, 40, 20, 60, 20] {
            p.set_size(8, cols);
            let after = painted(&p);
            assert_eq!(
                after[1],
                before[1].chars().take(cols.into()).collect::<String>()
            );
            assert_eq!(
                after[3], "> draft",
                "live prompt moved at width {cols}: {after:#?}"
            );
            assert_eq!(
                p.screen().cursor_position(),
                cursor,
                "cursor moved at width {cols}"
            );
        }
    }

    #[test]
    fn reflow_keeps_a_painted_footer_at_its_original_row() {
        let mut p = Parser::new(8, 20, 100);
        for i in 0..6 {
            p.process(format!("line {i} is longer than twenty columns wide\r\n").as_bytes());
        }
        p.process(b"\x1b[8;1H\x1b[K> draft");
        p.set_size(8, 60);
        let seen = painted(&p);
        assert_eq!(seen[7], "> draft", "footer moved: {seen:#?}");
    }

    #[test]
    fn severe_height_shrink_retains_the_addressed_footer_and_its_cursor() {
        for cols in [12, 20, 40] {
            let mut parser = Parser::new(8, 20, 100);
            for i in 0..12 {
                parser.process(format!("history {i} is a long streamed line\r\n").as_bytes());
            }
            parser.process(b"\x1b[7;1H\x1b[K> draft\x1b[8;1H\x1b[Kstatus\x1b[7;6H");
            parser.set_size(3, cols);
            let rows = painted(&parser);
            assert_eq!(rows[1], "> draft", "footer lost at width {cols}: {rows:#?}");
            assert_eq!(rows[2], "status", "status lost at width {cols}: {rows:#?}");
            assert_eq!(parser.screen().cursor_position(), (1, 5));
        }
    }

    #[test]
    fn an_addressed_suffix_taller_than_the_new_pane_keeps_its_tail() {
        let mut parser = Parser::new(8, 20, 100);
        for row in 1..=8 {
            parser.process(format!("\x1b[{row};1Hrow {row}").as_bytes());
        }
        parser.process(b"\x1b[7;5H");
        parser.set_size(3, 12);
        assert_eq!(painted(&parser), ["row 6", "row 7", "row 8"]);
        assert_eq!(parser.screen().cursor_position(), (1, 4));
        parser.set_scrollback(100);
        assert!(parser.screen().contents().contains("row 1"));
    }

    #[test]
    fn a_cursor_in_the_cropped_part_of_an_addressed_suffix_clamps_to_the_top() {
        let mut parser = Parser::new(8, 20, 100);
        for row in 1..=8 {
            parser.process(format!("\x1b[{row};1Hrow {row}").as_bytes());
        }
        parser.process(b"\x1b[3;5H");
        parser.set_size(3, 12);
        assert_eq!(painted(&parser), ["row 6", "row 7", "row 8"]);
        assert_eq!(parser.screen().cursor_position(), (0, 4));
    }

    #[test]
    fn height_only_shrink_ignores_unused_bottom_rows_and_bounds_a_saved_cursor() {
        let mut parser = Parser::new(8, 20, 100);
        parser.process(b"\x1b[8;20H\x1b7\x1b[4;1H> draft\x1b[4;4H");
        parser.set_size(3, 20);
        assert_eq!(painted(&parser), ["", "", "> draft"]);
        assert_eq!(parser.screen().cursor_position(), (2, 3));
        parser.process(b"\x1b8");
        assert_eq!(parser.screen().cursor_position(), (2, 19));
    }

    #[test]
    fn restoring_a_cursor_saved_before_shrinking_stays_inside_the_screen() {
        let mut p = Parser::new(8, 40, 100);
        p.process(b"\x1b[8;40H\x1b7");
        p.set_size(3, 20);
        p.process(b"\x1b8");
        assert_eq!(p.screen().cursor_position(), (2, 19));
        p.process(b"x");
        assert_eq!(painted(&p)[2], format!("{}x", " ".repeat(19)));
    }

    #[test]
    fn codex_history_replay_discards_the_previous_scrollback() {
        let mut p = Parser::new(6, 24, 100);
        for cycle in 0..3 {
            p.process(b"\x1b[r\x1b[0m\x1b[H\x1b[2J\x1b[3J\x1b[H");
            for i in 0..12 {
                p.process(format!("cycle-{cycle} line-{i}\r\n").as_bytes());
            }
            p.set_scrollback(100);
            let history = p.screen().contents();
            assert!(history.contains(&format!("cycle-{cycle}")), "{history}");
            if cycle > 0 {
                assert!(
                    !history.contains(&format!("cycle-{}", cycle - 1)),
                    "stale history: {history}"
                );
            }
            p.set_scrollback(0);
            p.set_size(6, if cycle % 2 == 0 { 20 } else { 24 });
        }
    }

    /// A painted row the rewrap pushes into scrollback is history, so a later narrowing wraps it instead of cutting it.
    #[test]
    fn a_painted_row_pushed_off_by_a_resize_rewraps_later() {
        let mut p = Parser::new(3, 40, 100);
        p.process(b"\x1b[1;1Hpainted 0123456789abc\r\n");
        p.process("s".repeat(80).as_bytes());
        p.set_size(3, 21);
        p.set_size(3, 10);
        p.set_size(3, 40);
        p.set_scrollback(100);
        let seen = painted(&p);
        assert!(
            seen.iter().any(|l| l == "painted 0123456789abc"),
            "the scrolled-off painted row was cut at the narrower width: {seen:#?}"
        );
    }

    /// A double-width character must not be split across the wrap point.
    #[test]
    fn a_wide_character_is_never_cut_in_half() {
        // The pane is tall enough that narrowing pushes nothing into scrollback.
        let mut p = Parser::new(12, 20, 100);
        p.process("한글이 아주 길게 이어지는 줄입니다\r\n".as_bytes());
        p.set_size(12, 9);
        let seen = painted(&p);
        let joined: String = seen.join("");
        assert!(joined.contains("한글이"), "{seen:#?}");
        assert!(joined.contains("줄입니다"), "{seen:#?}");
        for line in &seen {
            assert!(
                line.chars().count() <= 9,
                "row wider than the pane: {line:?}"
            );
        }
    }

    /// Scrolling back further than one screenful must not run off either end.
    #[test]
    fn scrolling_back_past_the_pane_height_stays_in_bounds() {
        let mut p = Parser::new(4, 20, 100);
        for i in 0..40 {
            p.process(format!("row {i}\r\n").as_bytes());
        }
        p.set_scrollback(30);
        assert_eq!(painted(&p).len(), 4);
        p.set_scrollback(1000);
        assert_eq!(painted(&p).len(), 4);
    }
}

#[cfg(test)]
mod spawn_output {
    use super::*;

    #[test]
    fn a_spawned_child_prints_onto_the_emulator_screen() {
        let pane = fixture::spawn(
            &fixture::sh("printf \"hello\\n\"; sleep 0.2"),
            "spawn-output-test",
            4,
            40,
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let text = pane.pty.parser().lock().unwrap().screen().contents();
            if text.contains("hello") {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the screen never showed hello: {text:?}"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }
}
