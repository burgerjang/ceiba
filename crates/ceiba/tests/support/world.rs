//! A temporary machine: a home with session stores, a data folder, a work folder and the fake CLIs.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde_json::{json, Value};

use super::fakes;

/// What one fake CLI recorded when a pane started it.
#[derive(Clone, Debug)]
pub struct Launch {
    pub pane: String,
    pub program: String,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
}

impl Launch {
    /// True when `words` appear in a row in the arguments.
    pub fn has(&self, words: &[&str]) -> bool {
        self.args
            .windows(words.len())
            .any(|window| window.iter().zip(words).all(|(arg, word)| arg == word))
    }

    /// The argument after `flag`.
    pub fn after(&self, flag: &str) -> Option<&str> {
        let at = self.args.iter().position(|arg| arg == flag)?;
        self.args.get(at + 1).map(String::as_str)
    }

    /// A value the fake wrote about itself, such as `pwd` or `CODEX_HOME`.
    pub fn get(&self, key: &str) -> &str {
        self.env.get(key).map_or("", String::as_str)
    }

    /// The process id of the `cat` that the fake became.
    pub fn pid(&self) -> i32 {
        self.get("pid").parse().expect("the fake wrote its pid")
    }

    /// True while the pane process runs.
    pub fn alive(&self) -> bool {
        // SAFETY: signal 0 only checks that the process exists.
        unsafe { libc::kill(self.pid(), 0) == 0 }
    }
}

/// One temporary machine for one test.
pub struct World {
    _dir: tempfile::TempDir,
    pub root: PathBuf,
    pub home: PathBuf,
    pub data: PathBuf,
    pub work: PathBuf,
    pub bin: PathBuf,
    pub markers: PathBuf,
    pub hooks: bool,
}

impl World {
    /// An empty machine: no session, no state, the fakes on the PATH.
    pub fn new() -> Self {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path().canonicalize().expect("a real path");
        let world = World {
            home: root.join("home"),
            data: root.join("data"),
            work: root.join("work"),
            bin: root.join("bin"),
            markers: root.join("markers"),
            root,
            hooks: false,
            _dir: dir,
        };
        for dir in [
            &world.home,
            &world.work,
            &world.markers,
            &world.root.join("tmp"),
        ] {
            std::fs::create_dir_all(dir).expect("folder");
        }
        fakes::install(&world.bin);
        world
    }

    /// The fakes run the `SessionStart` hook that Ceiba gives them.
    pub fn with_hooks(mut self) -> Self {
        self.hooks = true;
        self
    }

    /// The variables of the screen process; nothing comes from the real environment.
    pub fn env(&self) -> Vec<(String, String)> {
        let text = |path: &Path| path.to_string_lossy().into_owned();
        vec![
            ("HOME".into(), text(&self.home)),
            ("USER".into(), "smoke".into()),
            (
                "PATH".into(),
                format!("{}:/usr/bin:/bin", self.bin.display()),
            ),
            ("TERM".into(), "xterm-256color".into()),
            ("LANG".into(), "en_US.UTF-8".into()),
            ("TMPDIR".into(), text(&self.root.join("tmp"))),
            ("CEIBA_HOME".into(), text(&self.data)),
            ("CEIBA_STATE".into(), text(&self.data.join("state.json"))),
            (
                "CEIBA_CLAUDE_DIR".into(),
                text(&self.home.join(".claude/projects")),
            ),
            (
                "CEIBA_CODEX_DIR".into(),
                text(&self.home.join(".codex/sessions")),
            ),
            ("CEIBA_KEY_TRACE".into(), text(&self.root.join("keys.log"))),
            ("SMOKE_MARKERS".into(), text(&self.markers)),
            (
                "SMOKE_HOOKS".into(),
                if self.hooks { "1" } else { "0" }.into(),
            ),
        ]
    }

    /// A Claude Code transcript in `cwd` whose first prompt is `title`, last touched `age` ago.
    pub fn claude_session(&self, id: &str, title: &str, cwd: &Path, age: chrono::Duration) {
        let at = stamp(Utc::now() - age);
        let folder: String = cwd
            .to_string_lossy()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let lines = [
            json!({"type": "user", "timestamp": at, "cwd": cwd, "sessionId": id,
                   "message": {"role": "user", "content": title}}),
            json!({"type": "assistant", "timestamp": at, "sessionId": id,
                   "message": {"role": "assistant", "usage": {"input_tokens": 2, "output_tokens": 1080,
                   "cache_creation_input_tokens": 2209, "cache_read_input_tokens": 42463}}}),
        ];
        write_lines(
            &self
                .home
                .join(".claude/projects")
                .join(folder)
                .join(format!("{id}.jsonl")),
            &lines,
        );
    }

    /// A Codex rollout in `cwd` whose first prompt is `title`, last touched `age` ago.
    pub fn codex_session(&self, id: &str, title: &str, cwd: &Path, age: chrono::Duration) {
        let when = Utc::now() - age;
        let at = stamp(when);
        let lines = [
            json!({"timestamp": at, "type": "session_meta",
                   "payload": {"id": id, "timestamp": at, "cwd": cwd}}),
            json!({"timestamp": at, "type": "response_item",
                   "payload": {"type": "message", "role": "user",
                   "content": [{"type": "input_text", "text": title}]}}),
            json!({"timestamp": at, "type": "event_msg",
                   "payload": {"type": "token_count", "info": {"total_token_usage": {
                   "input_tokens": 600, "cached_input_tokens": 100, "output_tokens": 400, "total_tokens": 1000}}}}),
        ];
        let day = when.format("%Y/%m/%d").to_string();
        let name = format!("rollout-{}-{id}.jsonl", when.format("%Y-%m-%dT%H-%M-%S"));
        write_lines(
            &self.home.join(".codex/sessions").join(day).join(name),
            &lines,
        );
    }

    /// A user pack that makes `flow` the flow of every session.
    pub fn fallback_flow(&self, flow: &str) {
        let dir = self.data.join("packs/smoke");
        std::fs::create_dir_all(&dir).expect("pack folder");
        std::fs::write(
            dir.join("pack.toml"),
            format!("name = \"smoke\"\nversion = \"1\"\nfallback_flow = \"{flow}\"\n"),
        )
        .expect("pack.toml");
    }

    /// Every pane the fakes reported so far, oldest first.
    pub fn launches(&self) -> Vec<Launch> {
        let mut out = Vec::new();
        let Ok(read) = std::fs::read_dir(&self.markers) else {
            return out;
        };
        for entry in read.flatten() {
            let path = entry.path();
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            let Some(pane) = name.strip_suffix(".env") else {
                continue;
            };
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let env: HashMap<String, String> = text
                .lines()
                .filter_map(|line| line.split_once('='))
                .map(|(key, value)| (key.to_string(), value.to_string()))
                .collect();
            if env.get("done").map(String::as_str) != Some("1") {
                continue;
            }
            let args: Vec<String> =
                std::fs::read_to_string(self.markers.join(format!("{pane}.args")))
                    .unwrap_or_default()
                    .lines()
                    .map(str::to_string)
                    .collect();
            let program = if args.iter().any(|arg| arg.starts_with("hooks.")) {
                "codex"
            } else {
                "claude"
            };
            out.push(Launch {
                pane: pane.to_string(),
                program: program.to_string(),
                args,
                env,
            });
        }
        out.sort_by_key(|launch| pane_number(&launch.pane));
        out
    }

    /// Waits until `count` panes have started and returns them.
    pub fn wait_launches(&self, count: usize) -> Vec<Launch> {
        let started = Instant::now();
        loop {
            let launches = self.launches();
            if launches.len() >= count {
                return launches;
            }
            assert!(
                started.elapsed() < super::screen::STEP,
                "expected {count} launches, saw {launches:?}"
            );
            std::thread::sleep(Duration::from_millis(30));
        }
    }

    /// The status file that the hooks of `pane` wrote, once it exists.
    pub fn wait_status(&self, pane: &str, done: impl Fn(&Value) -> bool) -> Value {
        let path = self.data.join("run").join(pane).join("status.json");
        let started = Instant::now();
        loop {
            if let Some(value) = std::fs::read(&path)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .filter(|value| done(value))
            {
                return value;
            }
            assert!(
                started.elapsed() < super::screen::STEP,
                "no status file at {} that passes the check",
                path.display()
            );
            std::thread::sleep(Duration::from_millis(30));
        }
    }

    /// Runs the hook link the way a CLI runs it, for one event of the session in `launch`.
    pub fn hook(&self, launch: &Launch, event: &str) {
        let program = self.data.join("bin/ceiba-hook");
        let input = json!({
            "session_id": launch.get("session"),
            "cwd": launch.get("pwd"),
            "hook_event_name": event,
        });
        let mut child = Command::new(&program)
            .args([launch.program.as_str(), event])
            .env_clear()
            .envs(self.env())
            .env("CEIBA_PANE", &launch.pane)
            .env("CEIBA_RULES", launch.get("CEIBA_RULES"))
            .current_dir(launch.get("pwd"))
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("the hook link runs");
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(input.to_string().as_bytes())
            .expect("hook input");
        let status = child.wait().expect("the hook ends");
        assert!(status.success(), "the hook {event} failed: {status}");
    }
}

fn stamp(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn write_lines(path: &Path, lines: &[Value]) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("store folder");
    let text: Vec<String> = lines.iter().map(Value::to_string).collect();
    std::fs::write(path, format!("{}\n", text.join("\n"))).expect("transcript");
}

fn pane_number(pane: &str) -> u32 {
    pane.rsplit('-')
        .next()
        .and_then(|number| number.parse().ok())
        .unwrap_or(0)
}
