//! Keeps drawing off the event loop: a frame goes to a mailbox, and a writer thread does the blocking write to stdout.

use std::io::{self, Write};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// How long `drain` waits for the writer thread; the bound keeps a stuck terminal from hanging process exit.
const DRAIN_TIMEOUT: Duration = Duration::from_millis(300);

/// Why the mailbox lock is never poisoned: no code that holds it can panic.
const UNPOISONED: &str =
    "the mailbox lock is held only to move bytes and flags, which cannot panic";

struct MailboxState {
    pending: Vec<u8>,
    /// True from the moment the writer thread takes a frame until its write ends; an empty `pending` alone does not mean "written".
    writing: bool,
}

struct Mailbox {
    state: Mutex<MailboxState>,
    cvar: Condvar,
}

#[derive(Clone)]
struct RenderWriter {
    mailbox: Arc<Mailbox>,
}

impl RenderWriter {
    /// Take the real stdout; from here on only the writer thread writes to it.
    fn spawn(mut stdout: impl Write + Send + 'static) -> Self {
        let mailbox = Arc::new(Mailbox {
            state: Mutex::new(MailboxState {
                pending: Vec::new(),
                writing: false,
            }),
            cvar: Condvar::new(),
        });
        let worker = Arc::clone(&mailbox);
        // The thread is detached: the process exits right after the event loop, and `drain` is how teardown waits for it.
        std::thread::Builder::new()
            .name("ceiba-render-writer".into())
            .spawn(move || loop {
                let frame = {
                    let mut guard = worker.state.lock().expect(UNPOISONED);
                    while guard.pending.is_empty() {
                        guard = worker.cvar.wait(guard).expect(UNPOISONED);
                    }
                    guard.writing = true;
                    std::mem::take(&mut guard.pending)
                };
                let ok = stdout.write_all(&frame).is_ok() && stdout.flush().is_ok();
                {
                    // `writing` is cleared on the error path too, so `drain` returns at once after the writer thread died.
                    let mut guard = worker.state.lock().expect(UNPOISONED);
                    guard.writing = false;
                    worker.cvar.notify_all();
                }
                if !ok {
                    return;
                }
            })
            .expect("failed to spawn render-writer thread");
        RenderWriter { mailbox }
    }

    /// Hand off a frame without blocking; a frame is a diff against the one before it, so bytes are appended and never replaced.
    fn send(&self, mut frame: Vec<u8>) {
        if frame.is_empty() {
            return;
        }
        let mut guard = self.mailbox.state.lock().expect(UNPOISONED);
        if guard.pending.is_empty() {
            guard.pending = frame;
        } else {
            guard.pending.append(&mut frame);
        }
        self.mailbox.cvar.notify_one();
    }

    /// Wait until every frame handed over so far reached the terminal or `DRAIN_TIMEOUT` passed; true when nothing is left.
    fn drain(&self) -> bool {
        let deadline = Instant::now() + DRAIN_TIMEOUT;
        let mut guard = self.mailbox.state.lock().expect(UNPOISONED);
        while !guard.pending.is_empty() || guard.writing {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let (next_guard, _timeout) = self
                .mailbox
                .cvar
                .wait_timeout(guard, remaining)
                .expect(UNPOISONED);
            guard = next_guard;
        }
        // The state is read again here: a wakeup at the deadline can report a timeout although the writer caught up.
        guard.pending.is_empty() && !guard.writing
    }
}

/// The writer for `CrosstermBackend`: a write fills a buffer, and `flush` hands the frame to the writer thread.
pub struct FrameSink {
    buf: Vec<u8>,
    writer: RenderWriter,
}

impl FrameSink {
    pub fn spawn(stdout: impl Write + Send + 'static) -> Self {
        let writer = RenderWriter::spawn(stdout);
        // The first writer is also kept in a global, so `drain_global` works from teardown and from the panic hook.
        let _ = GLOBAL_WRITER.set(writer.clone());
        FrameSink {
            buf: Vec::new(),
            writer,
        }
    }
}

static GLOBAL_WRITER: std::sync::OnceLock<RenderWriter> = std::sync::OnceLock::new();

/// Wait for the writer thread before another handle writes to stdout; does nothing when no `FrameSink` was made.
pub fn drain_global() {
    if let Some(writer) = GLOBAL_WRITER.get() {
        writer.drain();
    }
}

impl Write for FrameSink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.buf.extend_from_slice(buf);
        Ok(buf.len())
    }

    /// `Terminal::draw` calls this once per frame, after it wrote the whole frame.
    fn flush(&mut self) -> io::Result<()> {
        self.writer.send(std::mem::take(&mut self.buf));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::{Duration, Instant};

    #[derive(Clone, Default)]
    struct RecordingSink(Arc<Mutex<Vec<u8>>>);

    impl Write for RecordingSink {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().expect(UNPOISONED).extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn wait_for(recorded: &Arc<Mutex<Vec<u8>>>, expected: &[u8]) -> bool {
        let deadline = Instant::now() + Duration::from_secs(1);
        while Instant::now() < deadline {
            if recorded.lock().expect(UNPOISONED).as_slice() == expected {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }

    #[test]
    fn write_only_buffers_flush_hands_the_frame_to_the_writer_thread() {
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let mut sink = FrameSink::spawn(RecordingSink(Arc::clone(&recorded)));

        sink.write_all(b"hello frame").unwrap();
        // Nothing reaches the terminal before the flush.
        assert!(recorded.lock().expect(UNPOISONED).is_empty());

        sink.flush().unwrap();
        assert!(wait_for(&recorded, b"hello frame"));
    }

    #[derive(Clone, Default)]
    struct GatedSink {
        recorded: Arc<Mutex<Vec<u8>>>,
        started: Arc<(Mutex<bool>, Condvar)>,
        gate: Arc<(Mutex<bool>, Condvar)>,
    }

    impl Write for GatedSink {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            {
                let (lock, cvar) = &*self.started;
                *lock.lock().expect(UNPOISONED) = true;
                cvar.notify_all();
            }
            {
                let (lock, cvar) = &*self.gate;
                let mut opened = lock.lock().expect(UNPOISONED);
                while !*opened {
                    opened = cvar.wait(opened).unwrap();
                }
            }
            self.recorded
                .lock()
                .expect(UNPOISONED)
                .extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// Block until the writer thread is inside the gated write of the first frame.
    fn wait_until_writing(started: &Arc<(Mutex<bool>, Condvar)>) {
        let (lock, cvar) = &**started;
        let mut s = lock.lock().expect(UNPOISONED);
        let deadline = Instant::now() + Duration::from_secs(1);
        while !*s && Instant::now() < deadline {
            let (guard, _) = cvar.wait_timeout(s, Duration::from_millis(50)).unwrap();
            s = guard;
        }
        assert!(*s, "writer thread never entered the blocking write");
    }

    fn open(gate: &Arc<(Mutex<bool>, Condvar)>) {
        let (lock, cvar) = &**gate;
        *lock.lock().expect(UNPOISONED) = true;
        cvar.notify_all();
    }

    /// A dropped frame would leave the terminal out of step with ratatui for good, so every queued frame must arrive in order.
    #[test]
    fn pending_frames_are_coalesced_not_dropped_while_writer_is_busy() {
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let started = Arc::new((Mutex::new(false), Condvar::new()));
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let sink = GatedSink {
            recorded: Arc::clone(&recorded),
            started: Arc::clone(&started),
            gate: Arc::clone(&gate),
        };
        let mut frame_sink = FrameSink::spawn(sink);

        frame_sink.write_all(b"frame1").unwrap();
        frame_sink.flush().unwrap();
        wait_until_writing(&started);

        // Both frames queue behind the write that is stuck; the second does not replace the first.
        frame_sink.write_all(b"frame2").unwrap();
        frame_sink.flush().unwrap();
        frame_sink.write_all(b"frame3").unwrap();
        frame_sink.flush().unwrap();

        open(&gate);

        assert!(wait_for(&recorded, b"frame1frame2frame3"));
    }

    #[test]
    fn drain_waits_for_an_in_flight_write_before_returning() {
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let started = Arc::new((Mutex::new(false), Condvar::new()));
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let sink = GatedSink {
            recorded: Arc::clone(&recorded),
            started: Arc::clone(&started),
            gate: Arc::clone(&gate),
        };
        let mut frame_sink = FrameSink::spawn(sink);
        frame_sink.write_all(b"frame1").unwrap();
        frame_sink.flush().unwrap();
        wait_until_writing(&started);

        // `drain` runs on another thread, because it must block while the gate is shut.
        let writer = frame_sink.writer.clone();
        let drained = std::thread::spawn(move || writer.drain());

        // After a moment `drain` must still wait, because the write is still gated.
        std::thread::sleep(Duration::from_millis(50));
        assert!(
            !drained.is_finished(),
            "drain() returned before the write finished"
        );

        open(&gate);

        assert!(
            drained.join().unwrap(),
            "drain() should report success once the writer catches up"
        );
        assert_eq!(*recorded.lock().expect(UNPOISONED), b"frame1");
    }

    #[test]
    fn drain_gives_up_after_its_timeout_instead_of_hanging_forever() {
        // The gate never opens, as with a stuck terminal; `drain` must return false and not hang teardown.
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let started = Arc::new((Mutex::new(false), Condvar::new()));
        let never_opens = Arc::new((Mutex::new(false), Condvar::new()));
        let sink = GatedSink {
            recorded,
            started,
            gate: never_opens,
        };
        let mut frame_sink = FrameSink::spawn(sink);
        frame_sink.write_all(b"stuck").unwrap();
        frame_sink.flush().unwrap();

        let before = Instant::now();
        let drained = frame_sink.writer.drain();
        assert!(!drained);
        assert!(
            before.elapsed() < Duration::from_secs(2),
            "drain() should give up around DRAIN_TIMEOUT, not hang"
        );
    }
}
