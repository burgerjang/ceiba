//! Guards: rows that refuse one tool call before it runs.

use std::io::Write;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use regex::Regex;
use serde::{Deserialize, Deserializer, Serialize};

use crate::event::{excerpt, Tool, ToolCall, MATCHED_CHARS};
use crate::glob;
use crate::path::{expand, is_under, Place};
use crate::shell::{self, Parsed, Simple};

const EXEC_TIMEOUT: Duration = Duration::from_secs(5);
const HOME_GUARD: &str = "ceiba-home";
const HOME_REASON: &str = "Files under the Ceiba data folder hold the rules and the state of every session. Only the user changes them. Tell the user what you wanted to change.";
/// The folder under the data folder that holds the homes of the logins Ceiba made. A home is the CLI's own: its memory, its settings and its transcripts.
const LOGIN_HOMES: &str = "accounts";
const CHANGERS: [&str; 15] = [
    "rm", "rmdir", "mv", "cp", "tee", "sed", "touch", "mkdir", "ln", "chmod", "chown", "truncate",
    "dd", "install", "rsync",
];
const LAST_ONLY: [&str; 4] = ["cp", "ln", "install", "rsync"];

/// The tools a guard row looks at.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolMatch {
    Any,
    Shell,
    Write,
    Edit,
    Read,
    Web,
}

impl ToolMatch {
    fn covers(self, tool: Tool) -> bool {
        matches!(
            (self, tool),
            (ToolMatch::Any, _)
                | (ToolMatch::Shell, Tool::Shell)
                | (ToolMatch::Write, Tool::Write)
                | (ToolMatch::Edit, Tool::Edit)
                | (ToolMatch::Read, Tool::Read)
                | (ToolMatch::Web, Tool::Web)
        )
    }
}

fn one_or_many<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OneOrMany<T> {
        One(T),
        Many(Vec<T>),
    }
    Ok(match OneOrMany::deserialize(deserializer)? {
        OneOrMany::One(one) => vec![one],
        OneOrMany::Many(many) => many,
    })
}

fn deny() -> String {
    "deny".to_string()
}

/// One row of a guard file; rows that share a name are alternatives of one guard.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Guard {
    #[serde(default)]
    pub name: String,
    #[serde(default, deserialize_with = "one_or_many")]
    pub tool: Vec<ToolMatch>,
    #[serde(default, deserialize_with = "one_or_many")]
    pub program: Vec<String>,
    #[serde(default, deserialize_with = "one_or_many")]
    pub subcommand: Vec<String>,
    #[serde(default)]
    pub flags_all: Vec<String>,
    #[serde(default)]
    pub flags_any: Vec<String>,
    #[serde(default)]
    pub flags_none: Vec<String>,
    #[serde(default)]
    pub args_glob: Vec<String>,
    #[serde(default)]
    pub redirect_glob: Vec<String>,
    #[serde(default)]
    pub bare: bool,
    #[serde(default)]
    pub unjudged: bool,
    #[serde(default, deserialize_with = "one_or_many")]
    pub path_glob: Vec<String>,
    #[serde(default)]
    pub regex: Option<String>,
    #[serde(default = "deny")]
    pub decision: String,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub exec: Vec<String>,
    #[serde(default)]
    pub layer: String,
    #[serde(default)]
    pub file: String,
    /// The line of the `[[guard]]` header of this row in `file`; 0 when unknown. It is not a pack key.
    #[serde(skip)]
    pub line: usize,
}

impl Guard {
    /// Where the row is defined: the pack, the file and line, and the guard name.
    pub fn source(&self) -> String {
        let place = match (self.file.is_empty(), self.line) {
            (true, _) => "built in".to_string(),
            (false, 0) => self.file.clone(),
            (false, line) => format!("{}:{line}", self.file),
        };
        let layer = if self.layer.is_empty() {
            String::new()
        } else {
            format!("{} ", self.layer)
        };
        format!("{layer}{place} guard `{}`", self.name)
    }

    fn command_conditions(&self) -> bool {
        !self.program.is_empty()
            || !self.subcommand.is_empty()
            || !self.flags_all.is_empty()
            || !self.flags_any.is_empty()
            || !self.flags_none.is_empty()
            || !self.args_glob.is_empty()
            || !self.redirect_glob.is_empty()
            || self.bare
    }

    fn shell_conditions(&self) -> bool {
        self.command_conditions() || self.unjudged
    }

    fn covers(&self, tool: Tool) -> bool {
        self.tool.is_empty() || self.tool.iter().any(|wanted| wanted.covers(tool))
    }

    /// What is wrong with this row; an empty list means the row can run.
    pub fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.name.trim().is_empty() {
            out.push("the row has no `name`".to_string());
        }
        if self.decision != "deny" {
            out.push(format!(
                "`decision` is `{}`; a guard can only `deny`",
                self.decision
            ));
        }
        if self.reason.trim().is_empty() {
            out.push(
                "the row has no `reason`; the model needs to know what to do next".to_string(),
            );
        }
        if let Some(pattern) = &self.regex {
            if let Err(error) = Regex::new(pattern) {
                out.push(format!("`regex` does not compile: {error}"));
            }
        }
        let any_tool = self.tool.is_empty() || self.tool.contains(&ToolMatch::Any);
        let no_condition = !self.shell_conditions()
            && self.path_glob.is_empty()
            && self.regex.is_none()
            && self.exec.is_empty();
        if any_tool && no_condition {
            out.push("the row has no condition; it would refuse every tool call".to_string());
        }
        if self.shell_conditions() && !self.covers(Tool::Shell) {
            out.push(
                "the command fields work on shell calls only; set `tool = \"shell\"`".to_string(),
            );
        }
        if self.shell_conditions() && !self.path_glob.is_empty() {
            out.push("`path_glob` works on write, edit and read calls; put the command fields in a row of their own".to_string());
        }
        out
    }

    fn matches_command(&self, simple: &Simple) -> bool {
        let has = |spec: &String| spec.split('|').any(|flag| simple.has_flag(flag.trim()));
        let program = self.program.is_empty() || self.program.iter().any(|p| p == simple.name());
        let subcommand = self.subcommand.is_empty()
            || simple
                .subcommand()
                .is_some_and(|found| self.subcommand.iter().any(|wanted| wanted == found));
        let flags = self.flags_all.iter().all(has)
            && (self.flags_any.is_empty() || self.flags_any.iter().any(has))
            && !self.flags_none.iter().any(has);
        let args = self.args_glob.is_empty()
            || simple
                .positional()
                .into_iter()
                .chain(simple.inputs.iter().map(String::as_str))
                .any(|arg| glob::any(&self.args_glob, arg));
        let redirects = self.redirect_glob.is_empty()
            || simple
                .redirects
                .iter()
                .any(|target| glob::any(&self.redirect_glob, target));
        let bare = !self.bare || simple.positional().is_empty();
        program && subcommand && flags && args && redirects && bare
    }

    /// The part of one simple command that the command fields matched: the redirect, the argument, or the command.
    fn command_hit(&self, simple: &Simple) -> Option<String> {
        if !self.matches_command(simple) {
            return None;
        }
        if !self.redirect_glob.is_empty() {
            if let Some(target) = simple
                .redirects
                .iter()
                .find(|target| glob::any(&self.redirect_glob, target))
            {
                return Some(format!("> {target}"));
            }
        }
        if !self.args_glob.is_empty() {
            if let Some(arg) = simple
                .positional()
                .into_iter()
                .chain(simple.inputs.iter().map(String::as_str))
                .find(|arg| glob::any(&self.args_glob, arg))
            {
                return Some(arg.to_string());
            }
        }
        Some(simple.text())
    }

    /// The part of the call that made this row match, or `None` when it does not match.
    fn hit(
        &self,
        regex: Option<&Regex>,
        call: &ToolCall,
        parsed: Option<&Parsed>,
    ) -> Option<String> {
        if !self.covers(call.tool) {
            return None;
        }
        match call.tool {
            Tool::Shell => {
                let (Some(line), Some(parsed)) = (call.command.as_deref(), parsed) else {
                    return None;
                };
                if !self.path_glob.is_empty() {
                    return None;
                }
                if self.unjudged && parsed.unjudged.is_none() {
                    return None;
                }
                let found = match regex {
                    Some(regex) => Some(regex.find(line)?.as_str().to_string()),
                    None => None,
                };
                if self.command_conditions() {
                    return parsed
                        .commands
                        .iter()
                        .find_map(|simple| self.command_hit(simple));
                }
                Some(match (&parsed.unjudged, found) {
                    (Some(reason), _) if self.unjudged => format!("cannot judge: {reason}"),
                    (_, Some(found)) => found,
                    _ => line.to_string(),
                })
            }
            Tool::Write | Tool::Edit | Tool::Read => {
                if self.shell_conditions() {
                    return None;
                }
                let globbed = self.path_glob.is_empty()
                    || call
                        .paths
                        .iter()
                        .any(|path| glob::any(&self.path_glob, path));
                let matched =
                    regex.is_none_or(|regex| call.paths.iter().any(|path| regex.is_match(path)));
                if !(globbed && matched) {
                    return None;
                }
                let decisive = call.paths.iter().find(|path| {
                    if self.path_glob.is_empty() {
                        regex.is_some_and(|regex| regex.is_match(path))
                    } else {
                        glob::any(&self.path_glob, path)
                    }
                });
                Some(
                    decisive
                        .or(call.paths.first())
                        .cloned()
                        .unwrap_or_else(|| call.subject()),
                )
            }
            Tool::Web => {
                if self.shell_conditions() || !self.path_glob.is_empty() {
                    return None;
                }
                let url = call.url.clone().unwrap_or_default();
                match (regex, call.url.as_deref()) {
                    (Some(regex), Some(url)) => {
                        regex.find(url).map(|found| found.as_str().to_string())
                    }
                    (Some(_), None) => None,
                    (None, _) => Some(url),
                }
            }
            Tool::Other => (!self.shell_conditions()
                && self.path_glob.is_empty()
                && self.regex.is_none()
                && !self.exec.is_empty())
            .then(|| call.native.clone()),
        }
    }
}

/// A refused tool call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Denial {
    pub guard: String,
    pub layer: String,
    pub reason: String,
    pub subject: String,
    /// The part of the call that decided the refusal, such as `> ../out.html`.
    pub matched: Option<String>,
    /// Where the rule is defined, such as ``ceiba guards/files.toml:14 guard `no-rc-edit` ``.
    pub source: String,
}

impl Denial {
    /// The text the model gets: what was blocked, why, and what to do next.
    pub fn message(&self) -> String {
        format!(
            "Ceiba guard `{}` blocked this call: {}\n{}",
            self.guard, self.subject, self.reason
        )
    }
}

/// Guard rows ready to judge calls.
#[derive(Debug, Default)]
pub struct Guards {
    rows: Vec<(Guard, Option<Regex>)>,
}

impl Guards {
    /// Takes the rows that can run; a row with a problem is left out.
    pub fn new(rows: Vec<Guard>) -> Self {
        let rows = rows
            .into_iter()
            .filter(|row| row.problems().is_empty())
            .map(|row| {
                let regex = row
                    .regex
                    .as_deref()
                    .and_then(|pattern| Regex::new(pattern).ok());
                (row, regex)
            })
            .collect();
        Guards { rows }
    }

    /// The number of rows that can run.
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    /// Returns true when there is no row that can run.
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// The first guard that refuses `call`, or `None` when no guard does; a guard whose check fails refuses.
    pub fn judge(&self, call: &ToolCall, place: &Place<'_>) -> Option<Denial> {
        self.refusals(call, place, true).into_iter().next()
    }

    /// The first guard that refuses `call`; a check that fails or runs past `deadline` is an error.
    pub fn check(
        &self,
        call: &ToolCall,
        place: &Place<'_>,
        deadline: Instant,
    ) -> Result<Option<Denial>, String> {
        let parsed = parse_shell(call);
        for (row, regex) in &self.rows {
            let Some(matched) = row.hit(regex.as_ref(), call, parsed.as_ref()) else {
                continue;
            };
            if let Some(reason) = row.reason_for(call, place, deadline)? {
                return Ok(Some(row.denial(call, &matched, reason)));
            }
        }
        Ok(None)
    }

    /// Every guard that refuses `call`, one entry for each guard name; a guard whose check fails is listed as refusing.
    pub fn matching(&self, call: &ToolCall, place: &Place<'_>) -> Vec<Denial> {
        self.refusals(call, place, false)
    }

    fn refusals(&self, call: &ToolCall, place: &Place<'_>, first: bool) -> Vec<Denial> {
        let parsed = parse_shell(call);
        let mut out: Vec<Denial> = Vec::new();
        for (row, regex) in &self.rows {
            if out.iter().any(|denial| denial.guard == row.name) {
                continue;
            }
            let Some(matched) = row.hit(regex.as_ref(), call, parsed.as_ref()) else {
                continue;
            };
            let reason = row
                .reason_for(call, place, Instant::now() + EXEC_TIMEOUT)
                .unwrap_or_else(|error| {
                    Some(format!(
                        "Ceiba could not run the check of this guard: {error}"
                    ))
                });
            if let Some(reason) = reason {
                out.push(row.denial(call, &matched, reason));
                if first {
                    break;
                }
            }
        }
        out
    }
}

fn parse_shell(call: &ToolCall) -> Option<Parsed> {
    match (call.tool, call.command.as_deref()) {
        (Tool::Shell, Some(line)) => Some(shell::parse(line)),
        _ => None,
    }
}

impl Guard {
    /// Why this matching row refuses the call: its reason, or what its `exec` program says; `None` when the program allows it.
    fn reason_for(
        &self,
        call: &ToolCall,
        place: &Place<'_>,
        deadline: Instant,
    ) -> Result<Option<String>, String> {
        if self.exec.is_empty() {
            return Ok(Some(self.reason.clone()));
        }
        exec_denies(self, call, place, deadline)
    }

    fn denial(&self, call: &ToolCall, matched: &str, reason: String) -> Denial {
        Denial {
            guard: self.name.clone(),
            layer: self.layer.clone(),
            reason,
            subject: call.subject(),
            matched: Some(excerpt(matched, MATCHED_CHARS)),
            source: self.source(),
        }
    }
}

/// Runs the program of a row; exit code 2 refuses the call and standard error is the reason, exit 0 allows it, anything else is an error.
fn exec_denies(
    row: &Guard,
    call: &ToolCall,
    place: &Place<'_>,
    deadline: Instant,
) -> Result<Option<String>, String> {
    let program = &row.exec[0];
    let budget = deadline.saturating_duration_since(Instant::now());
    if budget.is_zero() {
        return Err("the time to check the call ran out".to_string());
    }
    let wait = budget.min(EXEC_TIMEOUT);
    let mut input = serde_json::to_value(call).map_err(|error| error.to_string())?;
    input["cwd"] = serde_json::Value::String(place.cwd.to_string());
    let mut command = Command::new(program);
    command
        .args(&row.exec[1..])
        .current_dir(place.cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let mut child = command.spawn().map_err(|error| {
        format!(
            "the judge `{program}` of guard `{}` did not start: {error}",
            row.name
        )
    })?;
    let group = libc::pid_t::try_from(child.id()).expect("a process ID fits pid_t");
    let end_group = || {
        // SAFETY: `kill` takes plain integers; a negative pid names the process group of the judge.
        unsafe { libc::kill(-group, libc::SIGKILL) };
    };
    if let Some(mut stdin) = child.stdin.take() {
        let bytes = input.to_string().into_bytes();
        std::thread::spawn(move || {
            let _ = stdin.write_all(&bytes);
        });
    }
    let (send, said) = std::sync::mpsc::channel();
    if let Some(mut stderr) = child.stderr.take() {
        std::thread::spawn(move || {
            let mut text = String::new();
            let _ = std::io::Read::read_to_string(&mut stderr, &mut text);
            let _ = send.send(text);
        });
    }
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() < wait => std::thread::sleep(Duration::from_millis(10)),
            Ok(None) => {
                end_group();
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "the judge `{program}` of guard `{}` ran out of time after {} s",
                    row.name,
                    wait.as_secs_f32()
                ));
            }
            Err(error) => {
                end_group();
                let _ = child.kill();
                return Err(format!(
                    "the judge `{program}` of guard `{}` failed: {error}",
                    row.name
                ));
            }
        }
    };
    end_group();
    let left = wait
        .saturating_sub(started.elapsed())
        .max(Duration::from_millis(100));
    let said = said.recv_timeout(left).unwrap_or_default();
    let said = said.trim();
    match status.code() {
        Some(0) => Ok(None),
        Some(2) => Ok(Some(if said.is_empty() {
            row.reason.clone()
        } else {
            said.to_string()
        })),
        code => Err(format!(
            "the judge `{program}` of guard `{}` ended with {}{}",
            row.name,
            code.map_or("a signal".to_string(), |code| format!("exit {code}")),
            if said.is_empty() {
                String::new()
            } else {
                format!(": {}", excerpt(said, MATCHED_CHARS))
            }
        )),
    }
}

/// Refuses a call whose command text changes a file under the Ceiba data folder, after any `cd` earlier in the line; no pack can turn this off. A file inside the home of a login is not refused: the machine login has its home outside the data folder, and a login that Ceiba made gets the same.
pub fn protect_home(call: &ToolCall, place: &Place<'_>, ceiba_home: &str) -> Option<Denial> {
    let named = |target: &str| {
        expand(target, "$CEIBA_HOME", ceiba_home)
            .or_else(|| expand(target, "${CEIBA_HOME}", ceiba_home))
            .unwrap_or_else(|| target.to_string())
    };
    let homes = format!("{}/{LOGIN_HOMES}", ceiba_home.trim_end_matches('/'));
    let inside = |at: &Place<'_>, target: &str| {
        let path = at.absolute(&named(target));
        is_under(&path, ceiba_home) && !inside_of(&path, &homes)
    };
    let hit: Option<String> = match call.tool {
        Tool::Write | Tool::Edit => call.paths.iter().find(|path| inside(place, path)).cloned(),
        Tool::Shell => {
            let parsed = shell::parse(call.command.as_deref().unwrap_or(""));
            let mut cwd = place.cwd.to_string();
            let mut found = None;
            for simple in &parsed.commands {
                let here = Place {
                    cwd: &cwd,
                    home: place.home,
                };
                found = simple
                    .redirects
                    .iter()
                    .find(|target| inside(&here, target))
                    .map(|target| format!("> {target}"))
                    .or_else(|| {
                        changed_by(simple)
                            .into_iter()
                            .find(|target| inside(&here, target))
                            .map(str::to_string)
                    });
                if found.is_some() {
                    break;
                }
                if simple.name() == "cd" {
                    let target = simple.positional().first().copied().unwrap_or("~");
                    cwd = here.absolute(&named(target));
                }
            }
            found.map(|matched| match cwd.as_str() {
                folder if folder == place.cwd => matched,
                folder => format!("{matched} (in {folder})"),
            })
        }
        _ => None,
    };
    hit.map(|matched| Denial {
        guard: HOME_GUARD.to_string(),
        layer: String::new(),
        reason: HOME_REASON.to_string(),
        subject: call.subject(),
        matched: Some(excerpt(&matched, MATCHED_CHARS)),
        source: format!("built in guard `{HOME_GUARD}`, which no pack can turn off"),
    })
}

/// True when `path` is a file or a folder inside `folder`, and not `folder` itself.
fn inside_of(path: &str, folder: &str) -> bool {
    path.strip_prefix(folder)
        .is_some_and(|rest| rest.len() > 1 && rest.starts_with('/'))
}

/// The arguments that a file-changing program writes to.
fn changed_by(simple: &Simple) -> Vec<&str> {
    let name = simple.name();
    if !CHANGERS.contains(&name) || (name == "sed" && !simple.has_flag("-i")) {
        return Vec::new();
    }
    let positional = simple.positional();
    let targets: Vec<&str> = if LAST_ONLY.contains(&name) {
        positional.last().copied().into_iter().collect()
    } else {
        positional
    };
    targets
        .into_iter()
        .map(|target| target.split_once('=').map_or(target, |(_, value)| value))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLACE: Place<'_> = Place {
        cwd: "/work/app",
        home: Some("/home/jane"),
    };

    #[derive(Debug, Deserialize)]
    struct File {
        guard: Vec<Guard>,
    }

    fn guards(text: &str) -> Guards {
        let file: File = toml::from_str(text).expect("the guard text parses");
        Guards::new(file.guard)
    }

    fn denied(guards: &Guards, command: &str) -> Option<String> {
        guards
            .judge(&ToolCall::shell(command), &PLACE)
            .map(|denial| denial.guard)
    }

    #[test]
    fn a_redirect_out_of_the_project_is_refused_with_the_redirect_and_a_pipe_inside_is_not() {
        let file: File = toml::from_str(
            r#"
[[guard]]
name = "no-write-outside"
tool = "shell"
redirect_glob = ["../**", "/tmp/**"]
reason = "Write inside the project."

[[guard]]
name = "no-write-outside"
tool = "shell"
program = "tee"
args_glob = ["../**"]
reason = "Write inside the project."
"#,
        )
        .expect("the guard text parses");
        let mut rows = file.guard;
        for (row, line) in rows.iter_mut().zip([2, 8]) {
            row.layer = "linkshelf".to_string();
            row.file = "guards/outside.toml".to_string();
            row.line = line;
        }
        let guards = Guards::new(rows);
        let out = guards
            .judge(
                &ToolCall::shell("npx vite build --outDir dist > ../out.html"),
                &PLACE,
            )
            .expect("a redirect out of the project is refused");
        assert_eq!(out.guard, "no-write-outside");
        assert_eq!(out.matched.as_deref(), Some("> ../out.html"));
        assert_eq!(
            out.source,
            "linkshelf guards/outside.toml:2 guard `no-write-outside`"
        );
        assert_eq!(
            denied(&guards, "npx vite build --outDir dist | tee build.log"),
            None,
            "a pipe into a file inside the project is not refused"
        );
        let tee = guards
            .judge(&ToolCall::shell("npm test | tee ../report.txt"), &PLACE)
            .expect("tee out of the project is refused");
        assert_eq!(tee.matched.as_deref(), Some("../report.txt"));
        assert!(tee
            .source
            .ends_with("outside.toml:8 guard `no-write-outside`"));
        let long = format!("echo {} > ../{}.html", "x".repeat(40), "y".repeat(200));
        let cut = guards
            .judge(&ToolCall::shell(&long), &PLACE)
            .and_then(|denial| denial.matched)
            .expect("matched");
        assert_eq!(cut.chars().count(), crate::event::MATCHED_CHARS);
        let unjudged = Guards::new(
            toml::from_str::<File>(
                "[[guard]]\nname = \"unjudged-shell\"\ntool = \"shell\"\nunjudged = true\nreason = \"x\"\n",
            )
            .expect("parses")
            .guard,
        );
        let why = unjudged
            .judge(&ToolCall::shell("$(cat cmd.txt)"), &PLACE)
            .and_then(|denial| denial.matched)
            .expect("an unjudged line says why");
        assert!(why.starts_with("cannot judge: "), "{why}");
        let home = protect_home(
            &ToolCall::shell("echo x > /home/jane/.ceiba/state.json"),
            &PLACE,
            "/home/jane/.ceiba",
        )
        .expect("the data folder is protected");
        assert_eq!(
            home.matched.as_deref(),
            Some("> /home/jane/.ceiba/state.json")
        );
        assert!(home.source.starts_with("built in"), "{}", home.source);
    }

    #[test]
    fn a_row_matches_a_program_its_subcommand_and_its_flags() {
        let guards = guards(
            r#"
            [[guard]]
            name = "no-force-push"
            tool = "shell"
            program = "git"
            subcommand = "push"
            flags_any = ["--force", "-f"]
            reason = "Ask the user to run it."

            [[guard]]
            name = "no-force-push"
            tool = "shell"
            program = "git"
            subcommand = "push"
            args_glob = ["+*"]
            reason = "Ask the user to run it."

            [[guard]]
            name = "no-recursive-force-delete"
            tool = "shell"
            program = "rm"
            flags_all = ["-r|-R|--recursive", "-f|--force"]
            reason = "Delete named files."
            "#,
        );
        assert_eq!(guards.len(), 3);
        for command in [
            "git push --force",
            "git push -f origin main",
            "cd app && git -C /repo push origin +main",
            "sudo git push -fu origin main",
        ] {
            assert_eq!(
                denied(&guards, command).as_deref(),
                Some("no-force-push"),
                "{command}"
            );
        }
        for command in [
            "git push --force-with-lease origin main",
            "git push origin main",
            "git commit -m 'push --force'",
            "rm -r build",
            "rm -f a.txt",
        ] {
            assert_eq!(denied(&guards, command), None, "{command}");
        }
        for command in ["rm -rf build", "rm -f -R build", "rm --recursive --force x"] {
            assert_eq!(
                denied(&guards, command).as_deref(),
                Some("no-recursive-force-delete"),
                "{command}"
            );
        }
    }

    #[test]
    fn a_row_matches_paths_of_file_tools_only() {
        let guards = guards(
            r#"
            [[guard]]
            name = "no-secret-read"
            tool = "read"
            path_glob = [".env", "*.pem"]
            reason = "Ask the user for the value you need."

            [[guard]]
            name = "no-rc-edit"
            tool = ["write", "edit"]
            path_glob = [".zshrc", "**/.git/config"]
            reason = "Ask the user to edit it."
            "#,
        );
        let judge = |tool, path: &str| {
            guards
                .judge(&ToolCall::file(tool, path), &PLACE)
                .map(|denial| denial.guard)
        };
        assert_eq!(
            judge(Tool::Read, "/work/app/.env").as_deref(),
            Some("no-secret-read")
        );
        assert_eq!(judge(Tool::Read, "/work/app/src/main.rs"), None);
        assert_eq!(judge(Tool::Write, "/work/app/.env"), None);
        assert_eq!(
            judge(Tool::Edit, "/home/jane/.zshrc").as_deref(),
            Some("no-rc-edit")
        );
        assert_eq!(
            judge(Tool::Write, "/work/app/.git/config").as_deref(),
            Some("no-rc-edit")
        );
        assert_eq!(judge(Tool::Read, "/home/jane/.zshrc"), None);
        assert_eq!(denied(&guards, "cat .env"), None);
    }

    #[test]
    fn bare_unjudged_redirect_and_regex_conditions_work() {
        let guards = guards(
            r#"
            [[guard]]
            name = "no-env-dump"
            tool = "shell"
            program = ["env", "printenv"]
            bare = true
            reason = "Print one named variable."

            [[guard]]
            name = "unjudged-shell"
            tool = "shell"
            unjudged = true
            reason = "Write the program name in the command."

            [[guard]]
            name = "no-rc-append"
            tool = "shell"
            redirect_glob = [".zshrc"]
            reason = "Ask the user to edit it."

            [[guard]]
            name = "no-global-config"
            tool = "shell"
            program = "git"
            subcommand = "config"
            flags_any = ["--global"]
            flags_none = ["--get", "--list", "-l"]
            reason = "Ask the user to set it."

            [[guard]]
            name = "no-prod"
            tool = "shell"
            regex = 'kubectl .*--context[= ]prod'
            reason = "Production is read-only."
            "#,
        );
        assert_eq!(
            denied(&guards, "env | grep KEY").as_deref(),
            Some("no-env-dump")
        );
        assert_eq!(denied(&guards, "printenv HOME"), None);
        assert_eq!(denied(&guards, "env FOO=1 cargo build"), None);
        assert_eq!(
            denied(&guards, "$TOOL --all").as_deref(),
            Some("unjudged-shell")
        );
        assert_eq!(
            denied(&guards, "echo x >> ~/.zshrc").as_deref(),
            Some("no-rc-append")
        );
        assert_eq!(denied(&guards, "cat ~/.zshrc"), None);
        assert_eq!(
            denied(&guards, "kubectl get pods --context prod").as_deref(),
            Some("no-prod")
        );
        assert_eq!(denied(&guards, "kubectl get pods --context dev"), None);
        assert_eq!(
            denied(&guards, "git config --global user.name x").as_deref(),
            Some("no-global-config")
        );
        assert_eq!(denied(&guards, "git config --global --get user.name"), None);
        assert_eq!(denied(&guards, "git config --global -l"), None);
    }

    #[test]
    fn a_row_with_a_problem_does_not_run_and_says_why() {
        let file: File = toml::from_str(
            r#"
            [[guard]]
            name = "allows"
            tool = "shell"
            program = "ls"
            decision = "allow"
            reason = "x"

            [[guard]]
            name = "everything"
            reason = "x"

            [[guard]]
            name = "bad-regex"
            tool = "shell"
            regex = "("
            reason = "x"

            [[guard]]
            name = "no-reason"
            tool = "shell"
            program = "ls"

            [[guard]]
            name = "wrong-tool"
            tool = "read"
            program = "cat"
            reason = "x"
            "#,
        )
        .expect("the guard text parses");
        let problems: Vec<String> = file
            .guard
            .iter()
            .map(|row| row.problems().join(" | "))
            .collect();
        assert!(problems[0].contains("can only `deny`"), "{}", problems[0]);
        assert!(problems[1].contains("no condition"), "{}", problems[1]);
        assert!(problems[2].contains("does not compile"), "{}", problems[2]);
        assert!(problems[3].contains("no `reason`"), "{}", problems[3]);
        assert!(problems[4].contains("shell calls only"), "{}", problems[4]);
        assert!(Guards::new(file.guard).is_empty());
    }

    #[test]
    fn an_unknown_field_is_a_parse_error() {
        let parsed: Result<File, _> = toml::from_str(
            "[[guard]]\nname = \"x\"\ntool = \"shell\"\nflag_any = [\"-f\"]\nreason = \"x\"\n",
        );
        assert!(parsed.unwrap_err().to_string().contains("flag_any"));
    }

    #[test]
    fn an_exec_row_refuses_only_on_exit_code_two() {
        let guards = guards(
            r#"
            [[guard]]
            name = "refuses"
            tool = "shell"
            program = "deploy"
            exec = ["/bin/sh", "-c", "echo 'The tree has changes.' >&2; exit 2"]
            reason = "fallback"

            [[guard]]
            name = "passes"
            tool = "shell"
            program = "build"
            exec = ["/bin/sh", "-c", "exit 0"]
            reason = "fallback"

            [[guard]]
            name = "silent"
            tool = "shell"
            program = "ship"
            exec = ["/bin/sh", "-c", "exit 2"]
            reason = "Ship is blocked."

            [[guard]]
            name = "missing"
            tool = "shell"
            program = "lost"
            exec = ["/nonexistent/ceiba-judge"]
            reason = "fallback"
            "#,
        );
        let place = Place {
            cwd: "/",
            home: None,
        };
        let judge = |command: &str| guards.judge(&ToolCall::shell(command), &place);
        assert_eq!(
            judge("deploy now").map(|denial| denial.reason).as_deref(),
            Some("The tree has changes.")
        );
        assert_eq!(judge("build now"), None);
        assert_eq!(
            judge("ship now").map(|denial| denial.reason).as_deref(),
            Some("Ship is blocked.")
        );
        assert!(
            judge("lost now").is_some_and(|denial| denial.reason.contains("did not start")),
            "a judge that cannot start refuses the call"
        );
    }

    #[test]
    fn an_exec_guard_that_fails_refuses_the_call_instead_of_allowing_it() {
        let guards = guards(
            r#"
            [[guard]]
            name = "missing"
            tool = "shell"
            program = "lost"
            exec = ["/nonexistent/ceiba-judge"]
            reason = "fallback"

            [[guard]]
            name = "broken"
            tool = "shell"
            program = "crash"
            exec = ["/bin/sh", "-c", "echo 'judge crashed' >&2; exit 1"]
            reason = "fallback"

            [[guard]]
            name = "killed"
            tool = "shell"
            program = "die"
            exec = ["/bin/sh", "-c", "kill -9 $$"]
            reason = "fallback"
            "#,
        );
        let place = Place {
            cwd: "/",
            home: None,
        };
        for (command, guard) in [
            ("lost now", "missing"),
            ("crash now", "broken"),
            ("die now", "killed"),
        ] {
            let denial = guards
                .judge(&ToolCall::shell(command), &place)
                .unwrap_or_else(|| panic!("a failed check of `{guard}` refuses `{command}`"));
            assert_eq!(denial.guard, guard);
            assert!(
                denial
                    .reason
                    .starts_with("Ceiba could not run the check of this guard"),
                "{}",
                denial.reason
            );
        }
    }

    #[test]
    fn judging_stops_at_the_first_refusal_and_a_slow_judge_runs_out_of_time() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mark = dir.path().join("second-ran");
        let guards = guards(&format!(
            r#"
            [[guard]]
            name = "first"
            tool = "shell"
            program = "deploy"
            reason = "No deploy."

            [[guard]]
            name = "second"
            tool = "shell"
            program = "deploy"
            exec = ["/bin/sh", "-c", "touch '{}'; exit 2"]
            reason = "No deploy."

            [[guard]]
            name = "slow"
            tool = "shell"
            program = "wait"
            exec = ["/bin/sh", "-c", "sleep 3; exit 0"]
            reason = "x"
            "#,
            mark.display()
        ));
        let place = Place {
            cwd: "/",
            home: None,
        };
        let found = guards
            .judge(&ToolCall::shell("deploy now"), &place)
            .expect("refused");
        assert_eq!(found.guard, "first");
        assert!(
            !mark.exists(),
            "a later row does not run after the first refusal"
        );
        let started = Instant::now();
        let deadline = started + Duration::from_millis(500);
        let late = guards.check(&ToolCall::shell("wait now"), &place, deadline);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
        let error = late.expect_err("a judge past the deadline is an error");
        assert!(error.contains("time"), "{error}");
    }

    #[test]
    fn the_message_says_what_was_blocked_and_what_to_do() {
        let guards = guards(
            "[[guard]]\nname = \"no-hard-reset\"\ntool = \"shell\"\nprogram = \"git\"\nsubcommand = \"reset\"\nflags_any = [\"--hard\"]\nreason = \"Hard reset drops work. Ask the user to run it.\"\n",
        );
        let denial = guards
            .judge(&ToolCall::shell("git reset --hard HEAD~1"), &PLACE)
            .expect("the call is refused");
        assert_eq!(
            denial.message(),
            "Ceiba guard `no-hard-reset` blocked this call: git reset --hard HEAD~1\nHard reset drops work. Ask the user to run it."
        );
    }

    #[test]
    fn the_data_folder_cannot_be_changed_by_a_tool_call() {
        let home = "/home/jane/.ceiba";
        let shell = |command: &str| protect_home(&ToolCall::shell(command), &PLACE, home).is_some();
        let file =
            |tool, path: &str| protect_home(&ToolCall::file(tool, path), &PLACE, home).is_some();
        assert!(file(Tool::Write, "/home/jane/.ceiba/state.json"));
        assert!(file(Tool::Edit, "~/.ceiba/packs/mine/router.md"));
        assert!(!file(
            Tool::Read,
            "/home/jane/.ceiba/cache/rules/ab/router.txt"
        ));
        assert!(!file(Tool::Write, "/home/jane/.ceiba-notes/x.md"));
        assert!(shell("rm ~/.ceiba/state.json"));
        assert!(shell("echo x > $CEIBA_HOME/packs/mine/router.md"));
        assert!(shell(
            "cd /tmp && sed -i '' 's/a/b/' $HOME/.ceiba/state.json"
        ));
        assert!(shell("cp a.md ~/.ceiba/packs/mine/a.md"));
        assert!(shell("dd if=/dev/zero of=/home/jane/.ceiba/state.json"));
        assert!(!shell("cp ~/.ceiba/packs/mine/a.md ./a.md"));
        assert!(!shell("cat ~/.ceiba/cache/rules/ab/playbooks/bug-fix.md"));
        assert!(!shell("sed -n 1p ~/.ceiba/state.json"));
        assert!(!shell("rm -r build"));
    }

    #[test]
    fn the_home_of_a_login_belongs_to_its_cli_and_can_be_changed() {
        let home = "/home/jane/.ceiba";
        let shell = |command: &str| protect_home(&ToolCall::shell(command), &PLACE, home).is_some();
        let file =
            |tool, path: &str| protect_home(&ToolCall::file(tool, path), &PLACE, home).is_some();
        assert!(!file(
            Tool::Write,
            "/home/jane/.ceiba/accounts/claude/work/projects/-w-app/memory/MEMORY.md"
        ));
        assert!(!file(Tool::Edit, "~/.ceiba/accounts/claude/work/CLAUDE.md"));
        assert!(!shell("mkdir -p ~/.ceiba/accounts/claude/work/skills/mine"));
        assert!(!shell(
            "cd ~/.ceiba/accounts/codex/side && echo x > notes.md"
        ));
        // The list of the logins, and everything else in the data folder, stays Ceiba's.
        assert!(file(Tool::Write, "/home/jane/.ceiba/accounts.json"));
        assert!(file(Tool::Write, "/home/jane/.ceiba/accounts-old/x.md"));
        assert!(file(
            Tool::Write,
            "/home/jane/.ceiba/accounts/claude/work/../../../state.json"
        ));
        assert!(shell(
            "cd ~/.ceiba/accounts/claude/work && echo x > ../../../state.json"
        ));
        assert!(shell("rm -r ~/.ceiba/accounts"));
    }

    #[test]
    fn a_write_after_cd_into_the_data_folder_is_refused_like_a_direct_one() {
        let home = "/home/jane/.ceiba";
        let shell = |command: &str| protect_home(&ToolCall::shell(command), &PLACE, home).is_some();
        assert!(shell(
            "cd ~/.ceiba/sessions/claude/s1 && echo x > flow.json"
        ));
        assert!(shell("cd $CEIBA_HOME/sessions/claude/s1; rm flow.json"));
        assert!(shell("cd /home/jane/.ceiba && cp /tmp/x state.json"));
        assert!(shell(
            "cd ~/.ceiba && cd sessions/claude/s1 && echo '{}' > flow.json"
        ));
        assert!(shell("cd ~ && echo x > .ceiba/state.json"));
        assert!(!shell("cd ~/.ceiba/cache && cat router.txt > /tmp/y"));
        assert!(!shell("cd /tmp && echo x > flow.json"));
        assert!(!shell("cd ~/.ceiba && cd /tmp && echo x > flow.json"));
    }

    /// Runs `work` on a thread and fails when it takes longer than `limit`.
    fn within<T: Send + 'static>(limit: Duration, work: impl FnOnce() -> T + Send + 'static) -> T {
        let (send, receive) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = send.send(work());
        });
        receive
            .recv_timeout(limit)
            .unwrap_or_else(|_| panic!("did not finish in {limit:?}"))
    }

    #[test]
    fn a_judge_that_does_not_read_a_large_input_runs_out_of_time() {
        let guards = guards(
            r#"
            [[guard]]
            name = "deaf"
            tool = "shell"
            program = "deploy"
            exec = ["/bin/sh", "-c", "sleep 30"]
            reason = "x"
            "#,
        );
        let command = format!("deploy {}", "x".repeat(400_000));
        let started = Instant::now();
        let result = within(Duration::from_secs(10), move || {
            let place = Place {
                cwd: "/",
                home: None,
            };
            guards.check(
                &ToolCall::shell(&command),
                &place,
                Instant::now() + Duration::from_millis(700),
            )
        });
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "{:?}",
            started.elapsed()
        );
        assert!(result.expect_err("out of time").contains("time"));
    }

    #[test]
    fn a_judge_whose_child_keeps_standard_error_open_does_not_hold_the_hook() {
        let guards = guards(
            r#"
            [[guard]]
            name = "spawns"
            tool = "shell"
            program = "build"
            exec = ["/bin/sh", "-c", "sleep 30 & exit 0"]
            reason = "x"

            [[guard]]
            name = "spawns-and-refuses"
            tool = "shell"
            program = "ship"
            exec = ["/bin/sh", "-c", "echo 'Ship waits.' >&2; sleep 30 & exit 2"]
            reason = "fallback"
            "#,
        );
        let started = Instant::now();
        let (build, ship) = within(Duration::from_secs(10), move || {
            let place = Place {
                cwd: "/",
                home: None,
            };
            let judge = |command: &str| {
                guards
                    .check(
                        &ToolCall::shell(command),
                        &place,
                        Instant::now() + Duration::from_secs(3),
                    )
                    .map(|found| found.map(|denial| denial.reason))
            };
            (judge("build now"), judge("ship now"))
        });
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(build, Ok(None));
        assert_eq!(ship, Ok(Some("Ship waits.".to_string())));
    }
}
