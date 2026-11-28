//! Runs the real `ceiba` binary in a pty and reads what it draws through a vt100 parser.

use std::io::{Read, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};

use super::world::World;

pub const ROWS: u16 = 40;
pub const COLS: u16 = 140;

/// The longest wait for one step on the screen.
pub const STEP: Duration = Duration::from_secs(20);

/// The longest wait for a step that needs the screen to read the session stores again; it rescans every 15 seconds.
pub const RESCAN: Duration = Duration::from_secs(45);

pub const ENTER: &[u8] = b"\r";
pub const ESC: &[u8] = b"\x1b";
pub const TAB: &[u8] = b"\t";
pub const DOWN: &[u8] = b"\x1b[B";
pub const RIGHT: &[u8] = b"\x1b[C";
pub const CTRL_X: &[u8] = b"\x18";
pub const CTRL_Q: &[u8] = b"\x11";
pub const CTRL_Z: &[u8] = b"\x1a";
pub const CTRL_W: &[u8] = b"\x17";
pub const SHIFT_TAB: &[u8] = b"\x1b[Z";
pub const CTRL_D: &[u8] = b"\x04";

/// One running screen.
pub struct Ceiba {
    parser: Arc<Mutex<vt100::Parser>>,
    writer: Box<dyn Write + Send>,
    master: Box<dyn MasterPty + Send>,
    child: Box<dyn Child + Send + Sync>,
}

/// A line only the first screen shows.
pub const WELCOME: &str = "sessions and rules for your AI CLIs";

impl Ceiba {
    /// Starts `ceiba` in the work folder of `world`.
    pub fn start(world: &World, args: &[&str]) -> Self {
        Self::start_in(world, &world.work, args)
    }

    /// Starts `ceiba` in `cwd`.
    pub fn start_in(world: &World, cwd: &Path, args: &[&str]) -> Self {
        let pair = native_pty_system()
            .openpty(PtySize {
                rows: ROWS,
                cols: COLS,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("open a pty");
        let mut command = CommandBuilder::new(env!("CARGO_BIN_EXE_ceiba"));
        command.args(args);
        command.cwd(cwd);
        command.env_clear();
        for (name, value) in world.env() {
            command.env(name, value);
        }
        let child = pair.slave.spawn_command(command).expect("start ceiba");
        drop(pair.slave);
        let mut reader = pair.master.try_clone_reader().expect("reader");
        let writer = pair.master.take_writer().expect("writer");
        let parser = Arc::new(Mutex::new(vt100::Parser::new(ROWS, COLS, 0)));
        let feed = Arc::clone(&parser);
        std::thread::spawn(move || {
            let mut buffer = [0u8; 8192];
            loop {
                match reader.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(count) => {
                        if let Ok(mut parser) = feed.lock() {
                            parser.process(&buffer[..count]);
                        }
                    }
                }
            }
        });
        Ceiba {
            parser,
            writer,
            master: pair.master,
            child,
        }
    }

    /// Starts `ceiba` and waits for the list with the sessions in it. The screen reads the sessions in the background and says `reading sessions…` until the first reading is in, so a key sent before then finds an empty list.
    pub fn list(world: &World, args: &[&str]) -> Self {
        let mut ceiba = Self::start(world, args);
        let text = ceiba.wait(
            "the list or the first screen",
            Duration::from_secs(20),
            |text| text.contains("active of") || text.contains(WELCOME),
        );
        if text.contains(WELCOME) {
            ceiba.send(b"\r");
            ceiba.expect("active of");
        }
        ceiba.wait("the sessions read", Duration::from_secs(20), |text| {
            !text.contains("reading sessions")
        });
        ceiba
    }

    /// The screen as plain text.
    pub fn text(&self) -> String {
        self.parser.lock().expect("parser").screen().contents()
    }

    /// Sends bytes as if typed.
    pub fn send(&mut self, bytes: &[u8]) {
        self.writer.write_all(bytes).expect("write to the pty");
        self.writer.flush().expect("flush the pty");
    }

    /// Sends a key and gives the screen a moment, so that the next bytes are read as a new key.
    pub fn key(&mut self, bytes: &[u8]) {
        self.send(bytes);
        std::thread::sleep(Duration::from_millis(80));
    }

    /// Waits until `done` holds for the screen text; fails with the screen when it does not.
    pub fn wait(&self, what: &str, within: Duration, done: impl Fn(&str) -> bool) -> String {
        let started = Instant::now();
        loop {
            let text = self.text();
            if done(&text) {
                return text;
            }
            assert!(
                started.elapsed() < within,
                "{what}: not seen in {within:?}\n---- screen ----\n{text}\n----------------"
            );
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    /// Waits until the screen shows `needle`.
    pub fn expect(&self, needle: &str) -> String {
        self.wait(&format!("`{needle}`"), STEP, |text| text.contains(needle))
    }

    /// Waits until the screen no longer shows `needle`.
    pub fn expect_gone(&self, needle: &str) -> String {
        self.wait(&format!("`{needle}` gone"), STEP, |text| {
            !text.contains(needle)
        })
    }

    /// The first screen line that holds `needle`.
    pub fn line(&self, needle: &str) -> Option<String> {
        self.text()
            .lines()
            .find(|line| line.contains(needle))
            .map(str::to_string)
    }

    /// The foreground color of the first cell of `needle` on the first line that holds it.
    pub fn color_of(&self, needle: &str) -> Option<vt100::Color> {
        let parser = self.parser.lock().expect("parser");
        let screen = parser.screen();
        let (rows, cols) = screen.size();
        for row in 0..rows {
            let cells: Vec<String> = (0..cols)
                .map(|col| {
                    screen
                        .cell(row, col)
                        .map(vt100::Cell::contents)
                        .unwrap_or_default()
                })
                .collect();
            let first = needle.chars().next()?.to_string();
            for col in 0..cols as usize {
                if cells[col] != first {
                    continue;
                }
                let joined: String = cells[col..]
                    .iter()
                    .map(|cell| if cell.is_empty() { " " } else { cell })
                    .collect();
                if joined.starts_with(needle) {
                    return screen.cell(row, col as u16).map(vt100::Cell::fgcolor);
                }
            }
        }
        None
    }

    /// Resizes the terminal the way a window resize does.
    pub fn resize(&mut self, rows: u16, cols: u16) {
        self.parser.lock().expect("parser").set_size(rows, cols);
        self.master
            .resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("resize the pty");
    }

    /// Waits for the process to end and says whether it ended.
    pub fn exited(&mut self, within: Duration) -> bool {
        let started = Instant::now();
        while started.elapsed() < within {
            if let Ok(Some(_)) = self.child.try_wait() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        false
    }

    /// Quits from the list and waits for the process to end.
    pub fn quit(&mut self) {
        self.key(b"q");
        assert!(self.exited(STEP), "ceiba did not quit\n{}", self.text());
    }
}

impl Drop for Ceiba {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
