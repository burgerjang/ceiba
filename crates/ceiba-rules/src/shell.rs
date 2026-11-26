//! Splits a shell command line into simple commands that a guard and a flow can judge.

use crate::path::Place;

const MAX_DEPTH: usize = 4;
const SHELLS: [&str; 6] = ["sh", "bash", "zsh", "dash", "ksh", "fish"];
const KEYWORDS: [&str; 9] = [
    "do", "then", "else", "elif", "if", "while", "until", "!", "{",
];

/// What joins a simple command to the one after it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Link {
    End,
    Pipe,
    And,
    Or,
    Seq,
    Background,
}

/// One simple command after wrappers such as `sudo` and `env` are removed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Simple {
    pub program: String,
    pub args: Vec<String>,
    pub redirects: Vec<String>,
    pub inputs: Vec<String>,
    pub link: Link,
    pub depth: usize,
}

impl Simple {
    /// The program without its folder, so `/bin/rm` reads as `rm`.
    pub fn name(&self) -> &str {
        base(&self.program)
    }

    /// The arguments that are not flags; everything after `--` counts.
    pub fn positional(&self) -> Vec<&str> {
        let mut seen_end = false;
        let mut out = Vec::new();
        for arg in &self.args {
            if !seen_end && arg == "--" {
                seen_end = true;
            } else if seen_end || !arg.starts_with('-') || arg == "-" {
                out.push(arg.as_str());
            }
        }
        out
    }

    /// Returns true for `-x` inside any short group such as `-rf`, or for `--name` and `--name=value`.
    pub fn has_flag(&self, flag: &str) -> bool {
        let long = flag.starts_with("--");
        let letter = flag.trim_start_matches('-').chars().next();
        for arg in &self.args {
            if arg == "--" {
                break;
            }
            if long {
                let with_value = arg
                    .strip_prefix(flag)
                    .is_some_and(|rest| rest.starts_with('='));
                if arg == flag || with_value {
                    return true;
                }
            } else if let Some(letter) = letter {
                let group = arg
                    .strip_prefix('-')
                    .filter(|rest| !rest.is_empty() && !rest.starts_with('-'));
                let found = group
                    .is_some_and(|group| group.split('=').next().unwrap_or("").contains(letter));
                if found {
                    return true;
                }
            }
        }
        false
    }

    /// The first argument that is not an option or the value of an option.
    pub fn subcommand(&self) -> Option<&str> {
        self.operands().into_iter().next()
    }

    /// Every argument that is not an option or the value of an option, in order.
    pub fn operands(&self) -> Vec<&str> {
        let with_value = value_options(self.name());
        let mut out = Vec::new();
        let mut at = 0;
        while let Some(arg) = self.args.get(at) {
            if arg == "--" {
                out.extend(self.args[at + 1..].iter().map(String::as_str));
                break;
            }
            if with_value.contains(&arg.as_str()) {
                at += 2;
            } else if arg.starts_with('-') || (self.name() == "cargo" && arg.starts_with('+')) {
                at += 1;
            } else {
                out.push(arg);
                at += 1;
            }
        }
        out
    }

    /// The command as one line of text.
    pub fn text(&self) -> String {
        let mut words = vec![self.program.as_str()];
        words.extend(self.args.iter().map(String::as_str));
        words.join(" ")
    }
}

/// The simple commands of a command line, and the first reason it cannot be judged.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Parsed {
    pub commands: Vec<Simple>,
    pub unjudged: Option<String>,
    literals: Vec<(String, String)>,
    /// The plain words that each `for NAME in …` of the line gives its variable.
    loops: Vec<(String, Vec<String>)>,
}

impl Parsed {
    fn doubt(&mut self, reason: &str) {
        if self.unjudged.is_none() {
            self.unjudged = Some(reason.to_string());
        }
    }

    /// `path` with a leading `$NAME/` or `${NAME}/` replaced by the one literal value the line gives that variable.
    pub fn expand(&self, path: &str) -> String {
        let (head, tail) = match path.find('/') {
            Some(at) => path.split_at(at),
            None => (path, ""),
        };
        match resolve(head, &self.literals) {
            Some(value) => format!("{value}{tail}"),
            None => path.to_string(),
        }
    }

    /// The folder each simple command runs in. A `cd` moves the commands after it only while `&&` joins them at its own depth: after `;`, `||`, a pipe or `&` the `cd` may not have run, so the folder is the one of `place` again. A `cd` whose target the line does not name moves nothing.
    pub fn folders(&self, place: &Place) -> Vec<String> {
        let mut out = Vec::with_capacity(self.commands.len());
        let mut cwd = place.cwd.to_string();
        let mut moved_at = None;
        for simple in &self.commands {
            if moved_at.is_some_and(|depth| depth != simple.depth) {
                cwd = place.cwd.to_string();
                moved_at = None;
            }
            out.push(cwd.clone());
            let joined = simple.link == Link::And;
            let target = (simple.name() == "cd" && joined)
                .then(|| {
                    simple
                        .positional()
                        .first()
                        .map(|target| self.expand(target))
                })
                .flatten()
                .filter(|target| target != "-")
                .map(|target| {
                    Place {
                        cwd: &cwd,
                        home: place.home,
                    }
                    .absolute(&target)
                })
                .filter(|folder| !folder.contains(['$', '`']));
            match target {
                Some(folder) => {
                    cwd = folder;
                    moved_at = Some(simple.depth);
                }
                None if !joined || simple.name() == "cd" => {
                    cwd = place.cwd.to_string();
                    moved_at = None;
                }
                None => {}
            }
        }
        out
    }

    /// What the exit status of the whole line proves for each command: `Some(true)` passed, `Some(false)` failed.
    pub fn statuses(&self, line_passed: bool) -> Vec<Option<bool>> {
        let mut out = vec![None; self.commands.len()];
        let top: Vec<usize> = (0..self.commands.len())
            .filter(|index| self.commands[*index].depth == 0)
            .collect();
        self.decide(&top, line_passed, false, &mut out);
        out
    }

    /// Gives the status of one command line to the commands of `line` that decide it, then to the line a shell `-c` ran.
    fn decide(&self, line: &[usize], passed: bool, pipefail_given: bool, out: &mut [Option<bool>]) {
        let Some(&last) = line.last() else {
            return;
        };
        let pipefail = line.iter().position(|index| {
            let command = &self.commands[*index];
            command.name() == "set" && command.args.iter().any(|arg| arg.contains("pipefail"))
        });
        let piped_with_pipefail = |position: usize| {
            self.commands[line[position]].link == Link::Pipe
                && (pipefail_given || pipefail.is_some_and(|from| from < position))
        };
        let mut decided = Vec::new();
        if passed {
            if line.len() >= 2 && self.commands[line[line.len() - 2]].link == Link::Or {
                return;
            }
            decided.push(last);
            for position in (0..line.len() - 1).rev() {
                let joined = self.commands[line[position]].link == Link::And;
                if !joined && !piped_with_pipefail(position) {
                    break;
                }
                decided.push(line[position]);
            }
        } else {
            decided.push(last);
            for position in (0..line.len() - 1).rev() {
                if !piped_with_pipefail(position) {
                    break;
                }
                decided.push(line[position]);
            }
        }
        for index in decided {
            out[index] = Some(passed);
            let command = &self.commands[index];
            if !SHELLS.contains(&command.name()) && command.name() != "eval" {
                continue;
            }
            let depth = command.depth + 1;
            let inner: Vec<usize> = (0..index)
                .rev()
                .take_while(|before| self.commands[*before].depth >= depth)
                .filter(|before| self.commands[*before].depth == depth)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            let given = command.args.iter().any(|arg| arg.contains("pipefail"));
            self.decide(&inner, passed, given, out);
        }
    }
}

/// The variables that a line sets to a literal value as a statement of its own, such as `C="/bin/tool";`; the last value of a name counts.
fn literal_assignments(line: &str) -> Vec<(String, String)> {
    let pattern = regex::Regex::new(
        r#"(?m)(?:^|[;&|]\s*|\bexport\s+)([A-Za-z_][A-Za-z0-9_]*)=(?:"([^"$`\\]*)"|'([^']*)'|([^\s;&|$`"'\\()]+))(\s*(?:;|&&|\n|$))"#,
    );
    let Ok(pattern) = pattern else {
        return Vec::new();
    };
    let mut out: Vec<(String, String)> = Vec::new();
    let mut from = 0;
    // The separator that ends one assignment starts the next one, so the search goes on from it.
    while let Some(found) = pattern.captures_at(line, from) {
        let name = found[1].to_string();
        let value = [2, 3, 4]
            .iter()
            .find_map(|index| found.get(*index))
            .map_or(String::new(), |value| value.as_str().to_string());
        out.retain(|(known, _)| *known != name);
        out.push((name, value));
        let Some(end) = found
            .get(5)
            .map(|end| end.start())
            .filter(|end| *end > from)
        else {
            break;
        };
        from = end;
    }
    out
}

/// The variables that a `for NAME in a b c` of the line walks over plain words, with those words. A name is left out when a word is quoted, a glob, a variable or a substitution, when the line has two loops over it, or when the line also assigns to it: its value is then not known.
fn loop_values(line: &str) -> Vec<(String, Vec<String>)> {
    let pattern = regex::Regex::new(
        r#"(?m)(?:^|[;&|(]\s*|\b(?:do|then|else)\s+)for\s+([A-Za-z_][A-Za-z0-9_]*)\s+in((?:[ \t]+[^\s;&|$`"'\\()<>{}*?\[\]~!#]+)+)[ \t]*(?:;|\n)\s*do\b"#,
    );
    let Ok(pattern) = pattern else {
        return Vec::new();
    };
    let mut out: Vec<(String, Vec<String>)> = pattern
        .captures_iter(line)
        .map(|found| {
            let values = found[2].split_whitespace().map(str::to_string).collect();
            (found[1].to_string(), values)
        })
        .collect();
    out.retain(|(name, _)| {
        let count = |pattern: String| {
            regex::Regex::new(&pattern).map_or(usize::MAX, |found| found.find_iter(line).count())
        };
        count(format!(r"\b{name}=")) == 0 && count(format!(r"\bfor\s+{name}\s+in\b")) == 1
    });
    out
}

/// The values of a program word that is exactly `$NAME` or `${NAME}` of a loop over plain words.
fn resolve_loop(word: &str, loops: &[(String, Vec<String>)]) -> Option<Vec<String>> {
    let name = word
        .strip_prefix("${")
        .and_then(|rest| rest.strip_suffix('}'))
        .or_else(|| word.strip_prefix('$'))?;
    let (_, values) = loops.iter().find(|(known, _)| known == name)?;
    (!values.is_empty()).then(|| values.clone())
}

/// The value of a program word that is exactly `$NAME` or `${NAME}` of a literal assignment.
fn resolve(word: &str, literals: &[(String, String)]) -> Option<String> {
    let name = word
        .strip_prefix("${")
        .and_then(|rest| rest.strip_suffix('}'))
        .or_else(|| word.strip_prefix('$'))?;
    let mut values = literals.iter().filter(|(known, _)| known == name);
    let (_, value) = values.next()?;
    (values.next().is_none() && !value.is_empty()).then(|| value.clone())
}

/// Parses a command line; commands inside `$( )`, backticks, `sh -c` and `find -exec` are included.
pub fn parse(line: &str) -> Parsed {
    let mut parsed = Parsed {
        literals: literal_assignments(line),
        loops: loop_values(line),
        ..Parsed::default()
    };
    parse_into(line, 0, &mut parsed);
    parsed
}

#[derive(Clone, Copy)]
enum Target {
    Write,
    Read,
    Text,
}

enum Token {
    Word { text: String, dynamic: bool },
    Break(Link),
    Redirect(Target),
}

#[derive(Default)]
struct Word {
    text: String,
    dynamic: bool,
    open: bool,
}

impl Word {
    fn end(&mut self, out: &mut Vec<Token>) {
        if self.open {
            out.push(Token::Word {
                text: std::mem::take(&mut self.text),
                dynamic: self.dynamic,
            });
            self.dynamic = false;
            self.open = false;
        }
    }
}

#[derive(Default)]
struct Pending {
    words: Vec<(String, bool)>,
    redirects: Vec<String>,
    inputs: Vec<String>,
}

struct Heredoc {
    mark: String,
    strip_tabs: bool,
    quoted: bool,
}

fn base(program: &str) -> &str {
    program.rsplit('/').next().unwrap_or(program)
}

fn value_options(program: &str) -> &'static [&'static str] {
    match program {
        "git" => &[
            "-C",
            "-c",
            "--git-dir",
            "--work-tree",
            "--namespace",
            "--exec-path",
            "--config-env",
        ],
        "kubectl" | "helm" => &[
            "-n",
            "--namespace",
            "--context",
            "--kube-context",
            "--kubeconfig",
            "-s",
            "--server",
            "--cluster",
            "--user",
            "--as",
        ],
        "docker" => &["-H", "--host", "--context", "--config", "-l", "--log-level"],
        "gh" => &["-R", "--repo"],
        "cargo" => &["--color", "--config", "-Z", "-C", "--manifest-path"],
        "xcodebuild" => &[
            "-project",
            "-workspace",
            "-scheme",
            "-target",
            "-configuration",
            "-sdk",
            "-arch",
            "-destination",
            "-destination-timeout",
            "-derivedDataPath",
            "-resultBundlePath",
            "-xcconfig",
            "-toolchain",
            "-testPlan",
            "-only-testing",
            "-skip-testing",
            "-only-test-configuration",
            "-skip-test-configuration",
            "-xctestrun",
            "-testProductsPath",
            "-test-iterations",
            "-parallel-testing-enabled",
            "-parallel-testing-worker-count",
            "-maximum-parallel-testing-workers",
            "-enableCodeCoverage",
            "-jobs",
        ],
        _ => &[],
    }
}

fn is_descriptor(target: &str) -> bool {
    target == "-" || (!target.is_empty() && target.chars().all(|c| c.is_ascii_digit()))
}

fn parse_into(line: &str, depth: usize, parsed: &mut Parsed) {
    if depth > MAX_DEPTH {
        parsed.doubt("the command is nested too deep");
        return;
    }
    let mut pending = Pending::default();
    let mut target = None;
    for token in tokens(line, depth, parsed) {
        match token {
            Token::Word { text, dynamic } => match target.take() {
                Some(Target::Write) => {
                    if !is_descriptor(&text) {
                        pending.redirects.push(text);
                    }
                }
                Some(Target::Read) => pending.inputs.push(text),
                Some(Target::Text) => {}
                None => pending.words.push((text, dynamic)),
            },
            Token::Redirect(kind) => target = Some(kind),
            Token::Break(link) => {
                target = None;
                finish(std::mem::take(&mut pending), link, depth, parsed);
            }
        }
    }
    finish(pending, Link::End, depth, parsed);
}

fn tokens(line: &str, depth: usize, parsed: &mut Parsed) -> Vec<Token> {
    let chars: Vec<char> = line.chars().collect();
    let mut out = Vec::new();
    let mut word = Word::default();
    let mut heredocs: Vec<Heredoc> = Vec::new();
    let mut at = 0;
    while at < chars.len() {
        let c = chars[at];
        match c {
            ' ' | '\t' => word.end(&mut out),
            '\n' => {
                word.end(&mut out);
                out.push(Token::Break(Link::Seq));
                for heredoc in heredocs.drain(..) {
                    at = skip_heredoc(&chars, at + 1, &heredoc, depth, parsed);
                }
            }
            ';' => {
                word.end(&mut out);
                out.push(Token::Break(Link::Seq));
                if chars.get(at + 1) == Some(&';') {
                    at += 1;
                }
            }
            '(' | ')' => {
                word.end(&mut out);
                out.push(Token::Break(Link::Seq));
            }
            '&' => {
                word.end(&mut out);
                match chars.get(at + 1) {
                    Some('>') => {
                        out.push(Token::Redirect(Target::Write));
                        at += 1;
                        if chars.get(at + 1) == Some(&'>') {
                            at += 1;
                        }
                    }
                    Some('&') => {
                        out.push(Token::Break(Link::And));
                        at += 1;
                    }
                    _ => out.push(Token::Break(Link::Background)),
                }
            }
            '|' => {
                word.end(&mut out);
                match chars.get(at + 1) {
                    Some('|') => {
                        out.push(Token::Break(Link::Or));
                        at += 1;
                    }
                    Some('&') => {
                        out.push(Token::Break(Link::Pipe));
                        at += 1;
                    }
                    _ => out.push(Token::Break(Link::Pipe)),
                }
            }
            '>' | '<' => {
                if word.open && !word.dynamic && is_descriptor(&word.text) {
                    word.text.clear();
                    word.open = false;
                }
                word.end(&mut out);
                if c == '<' && chars.get(at + 1) == Some(&'<') {
                    if chars.get(at + 2) == Some(&'<') {
                        out.push(Token::Redirect(Target::Text));
                        at += 2;
                    } else {
                        let (heredoc, next) = heredoc_mark(&chars, at + 2);
                        heredocs.push(heredoc);
                        at = next;
                        continue;
                    }
                } else {
                    while matches!(chars.get(at + 1), Some('>') | Some('&') | Some('|')) {
                        at += 1;
                    }
                    let kind = if c == '>' {
                        Target::Write
                    } else {
                        Target::Read
                    };
                    out.push(Token::Redirect(kind));
                }
            }
            '#' if !word.open => {
                while at < chars.len() && chars[at] != '\n' {
                    at += 1;
                }
                continue;
            }
            '\'' => {
                word.open = true;
                let start = at + 1;
                at = start;
                while at < chars.len() && chars[at] != '\'' {
                    at += 1;
                }
                if at >= chars.len() {
                    parsed.doubt("a quote is not closed");
                }
                word.text
                    .extend(&chars[start.min(chars.len())..at.min(chars.len())]);
            }
            '"' => {
                word.open = true;
                at += 1;
                let mut closed = false;
                while at < chars.len() {
                    match chars[at] {
                        '"' => {
                            closed = true;
                            break;
                        }
                        '\\' if at + 1 < chars.len() => {
                            word.text.push(chars[at + 1]);
                            at += 1;
                        }
                        '$' | '`' => at = substitution(&chars, at, depth, parsed, &mut word),
                        other => word.text.push(other),
                    }
                    at += 1;
                }
                if !closed {
                    parsed.doubt("a quote is not closed");
                }
            }
            '\\' => {
                word.open = true;
                if let Some(next) = chars.get(at + 1) {
                    if *next != '\n' {
                        word.text.push(*next);
                    }
                    at += 1;
                }
            }
            '$' | '`' => {
                word.open = true;
                at = substitution(&chars, at, depth, parsed, &mut word);
            }
            other => {
                word.open = true;
                word.text.push(other);
            }
        }
        at += 1;
    }
    word.end(&mut out);
    out
}

/// Reads the end mark of a heredoc that starts at `start`; returns the mark and the index after it.
fn heredoc_mark(chars: &[char], start: usize) -> (Heredoc, usize) {
    let mut at = start;
    let strip_tabs = chars.get(at) == Some(&'-');
    if strip_tabs {
        at += 1;
    }
    while matches!(chars.get(at), Some(' ') | Some('\t')) {
        at += 1;
    }
    let mut mark = String::new();
    let mut quoted = false;
    while let Some(c) = chars.get(at) {
        if c.is_whitespace() || matches!(c, ';' | '&' | '|' | '<' | '>' | '(' | ')') {
            break;
        }
        if matches!(c, '\'' | '"' | '\\') {
            quoted = true;
        } else {
            mark.push(*c);
        }
        at += 1;
    }
    let heredoc = Heredoc {
        mark,
        strip_tabs,
        quoted,
    };
    (heredoc, at)
}

/// Skips the body of a heredoc from `start`; returns the index of the line end after the end mark.
fn skip_heredoc(
    chars: &[char],
    start: usize,
    heredoc: &Heredoc,
    depth: usize,
    parsed: &mut Parsed,
) -> usize {
    let mut line_start = start;
    while line_start <= chars.len() {
        let line_end = (line_start..chars.len())
            .find(|index| chars[*index] == '\n')
            .unwrap_or(chars.len());
        let text: String = chars[line_start..line_end].iter().collect();
        let text = if heredoc.strip_tabs {
            text.trim_start_matches('\t')
        } else {
            text.as_str()
        };
        if text == heredoc.mark || line_end == chars.len() {
            return line_end;
        }
        if !heredoc.quoted {
            let mut at = line_start;
            let mut scratch = Word::default();
            while at < line_end {
                let dollar = chars[at] == '$' && chars.get(at + 1) == Some(&'(');
                if dollar || chars[at] == '`' {
                    at = substitution(chars, at, depth, parsed, &mut scratch);
                }
                at += 1;
            }
        }
        line_start = line_end + 1;
    }
    chars.len()
}

/// Handles `$name`, `${name}`, `$( … )` and backticks at `at`; returns the index of the last char it used.
fn substitution(
    chars: &[char],
    at: usize,
    depth: usize,
    parsed: &mut Parsed,
    word: &mut Word,
) -> usize {
    if chars[at] == '`' {
        let close = (at + 1..chars.len()).find(|index| chars[*index] == '`');
        let stop = close.unwrap_or(chars.len());
        let inner: String = chars[at + 1..stop].iter().collect();
        parse_into(&inner, depth + 1, parsed);
        if close.is_none() {
            parsed.doubt("a backtick is not closed");
        }
        word.text.push_str("`…`");
        word.dynamic = true;
        return stop.min(chars.len() - 1);
    }
    match chars.get(at + 1) {
        Some('(') => {
            let mut level = 1;
            let mut close = None;
            for (index, c) in chars.iter().enumerate().skip(at + 2) {
                match c {
                    '(' => level += 1,
                    ')' => level -= 1,
                    _ => {}
                }
                if level == 0 {
                    close = Some(index);
                    break;
                }
            }
            let stop = close.unwrap_or(chars.len());
            let inner: String = chars[(at + 2).min(stop)..stop].iter().collect();
            parse_into(&inner, depth + 1, parsed);
            if close.is_none() {
                parsed.doubt("a substitution is not closed");
            }
            word.text.push_str("$(…)");
            word.dynamic = true;
            stop.min(chars.len() - 1)
        }
        Some(next) if next.is_ascii_alphabetic() || *next == '_' || *next == '{' => {
            word.text.push('$');
            word.dynamic = true;
            at
        }
        _ => {
            word.text.push('$');
            at
        }
    }
}

fn is_assignment(word: &str) -> bool {
    match word.split_once('=') {
        Some((name, _)) => {
            !name.is_empty()
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                && !name.starts_with(|c: char| c.is_ascii_digit())
        }
        None => false,
    }
}

/// Drops the options of a wrapper; `takes_value` lists the options that own the next word.
fn skip_options(words: &[(String, bool)], mut at: usize, takes_value: &[&str]) -> usize {
    while let Some((word, _)) = words.get(at) {
        if !word.starts_with('-') || word == "-" {
            break;
        }
        at += if takes_value.contains(&word.as_str()) {
            2
        } else {
            1
        };
    }
    at
}

fn finish(pending: Pending, link: Link, depth: usize, parsed: &mut Parsed) {
    if depth > MAX_DEPTH {
        parsed.doubt("the command is nested too deep");
        return;
    }
    let all = pending.words;
    let mut at = 0;
    let mut wrapper = None;
    loop {
        while all.get(at).is_some_and(|(word, _)| is_assignment(word)) {
            at += 1;
        }
        let Some((word, dynamic)) = all.get(at) else {
            break;
        };
        if *dynamic {
            break;
        }
        let next = match base(word) {
            "sudo" => skip_options(
                &all,
                at + 1,
                &["-u", "-g", "-h", "-p", "-C", "-T", "-r", "-t"],
            ),
            "env" => skip_options(&all, at + 1, &["-u", "-C", "-S"]),
            "command" | "nohup" | "exec" | "time" | "builtin" => skip_options(&all, at + 1, &[]),
            "nice" => skip_options(&all, at + 1, &["-n"]),
            "timeout" => skip_options(&all, at + 1, &["-s", "-k"]) + 1,
            "xargs" => skip_options(&all, at + 1, &["-n", "-I", "-P", "-L", "-s", "-d", "-E"]),
            keyword if KEYWORDS.contains(&keyword) => at + 1,
            _ => break,
        };
        wrapper = Some(at);
        at = next;
    }
    let start = match (at < all.len(), wrapper) {
        (true, _) => at,
        (false, Some(wrapper)) => wrapper,
        (false, None) => return,
    };
    let (program, dynamic) = &all[start];
    let resolved = dynamic
        .then(|| resolve(program, &parsed.literals))
        .flatten();
    let (program, dynamic) = match &resolved {
        Some(value) => (value, &false),
        None => (program, dynamic),
    };
    let rest = &all[start + 1..];
    // A program in the variable of a loop over plain words runs once with each word, so each word is a command of its own.
    let programs = match dynamic
        .then(|| resolve_loop(program, &parsed.loops))
        .flatten()
    {
        Some(values) => values,
        None => {
            if *dynamic {
                parsed.doubt("the command name is a variable or a substitution");
            }
            vec![program.clone()]
        }
    };
    for program in programs {
        let simple = Simple {
            program,
            args: rest.iter().map(|(word, _)| word.clone()).collect(),
            redirects: pending.redirects.clone(),
            inputs: pending.inputs.clone(),
            link,
            depth,
        };
        inner_commands(&simple, rest, depth, parsed);
        parsed.commands.push(simple);
    }
}

enum Script<'a> {
    Text(&'a str),
    Dynamic,
    File,
    Stdin,
}

fn shell_script(rest: &[(String, bool)]) -> Script<'_> {
    let mut at = 0;
    while let Some((word, _)) = rest.get(at) {
        if !word.starts_with('-') && !word.starts_with('+') {
            return Script::File;
        }
        if word == "--version" || word == "--help" {
            return Script::File;
        }
        if word == "-o" || word == "+o" {
            at += 2;
            continue;
        }
        if word.starts_with('-') && !word.starts_with("--") && word.contains('c') {
            return match rest.get(at + 1) {
                Some((text, false)) => Script::Text(text),
                Some((_, true)) => Script::Dynamic,
                None => Script::Stdin,
            };
        }
        at += 1;
    }
    Script::Stdin
}

fn inner_commands(simple: &Simple, rest: &[(String, bool)], depth: usize, parsed: &mut Parsed) {
    match simple.name() {
        name if SHELLS.contains(&name) => match shell_script(rest) {
            Script::Text(text) => parse_into(text, depth + 1, parsed),
            Script::Dynamic => {
                parsed.doubt("a shell runs text that holds a variable or a substitution")
            }
            Script::Stdin => parsed.doubt("a shell reads commands from standard input"),
            Script::File => {}
        },
        "eval" => {
            if rest.iter().any(|(_, dynamic)| *dynamic) {
                parsed.doubt("eval runs text that holds a variable or a substitution");
            } else {
                let text: Vec<&str> = rest.iter().map(|(word, _)| word.as_str()).collect();
                parse_into(&text.join(" "), depth + 1, parsed);
            }
        }
        "source" | "." => {
            let from_stdin = rest
                .first()
                .is_some_and(|(word, _)| word == "/dev/stdin" || word == "-");
            if from_stdin {
                parsed.doubt("source reads commands from standard input");
            }
        }
        "find" => {
            let mut at = 0;
            while at < rest.len() {
                if matches!(rest[at].0.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir") {
                    let end = (at + 1..rest.len())
                        .find(|index| matches!(rest[*index].0.as_str(), ";" | "+"))
                        .unwrap_or(rest.len());
                    let inner = Pending {
                        words: rest[at + 1..end].to_vec(),
                        ..Pending::default()
                    };
                    finish(inner, Link::End, depth + 1, parsed);
                    at = end;
                }
                at += 1;
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(line: &str) -> Vec<String> {
        parse(line)
            .commands
            .iter()
            .map(|simple| simple.name().to_string())
            .collect()
    }

    #[test]
    fn operators_split_a_line_into_simple_commands() {
        assert_eq!(
            names("cargo test && git push; ls | wc -l"),
            ["cargo", "git", "ls", "wc"]
        );
        assert_eq!(
            names("make build || echo failed\nrm -rf target"),
            ["make", "echo", "rm"]
        );
        assert_eq!(names("(cd app && npm test) & wait"), ["cd", "npm", "wait"]);
    }

    #[test]
    fn quotes_keep_operators_inside_one_word() {
        let parsed = parse("git commit -m 'fix; do not && split' \"second | part\"");
        assert_eq!(parsed.commands.len(), 1);
        assert_eq!(
            parsed.commands[0].args,
            ["commit", "-m", "fix; do not && split", "second | part"]
        );
        assert_eq!(parsed.unjudged, None);
    }

    #[test]
    fn wrappers_assignments_and_keywords_are_removed() {
        assert_eq!(names("sudo -u root rm -rf /tmp/x"), ["rm"]);
        assert_eq!(
            names("FOO=1 BAR=2 env -i PATH=/bin timeout -s KILL 5 git push --force"),
            ["git"]
        );
        assert_eq!(names("nohup nice -n 5 /usr/bin/cargo build"), ["cargo"]);
        assert_eq!(
            names("find . -name '*.tmp' | xargs -n 1 rm -f"),
            ["find", "rm"]
        );
        assert_eq!(
            names("for f in a b; do rm -rf \"$f\"; done"),
            ["for", "rm", "done"]
        );
        assert_eq!(
            names("if [ -d x ]; then git reset --hard; fi"),
            ["[", "git", "fi"]
        );
        let parsed = parse("PATH=$HOME/bin:$PATH cargo build");
        assert_eq!(parsed.commands[0].name(), "cargo");
        assert_eq!(parsed.unjudged, None);
    }

    #[test]
    fn a_wrapper_with_no_command_is_the_command() {
        let parsed = parse("env | grep TOKEN");
        assert_eq!(parsed.commands[0].name(), "env");
        assert!(parsed.commands[0].positional().is_empty());
        assert_eq!(parsed.commands[0].link, Link::Pipe);
        assert_eq!(names("sudo env"), ["env"]);
    }

    #[test]
    fn redirect_targets_are_kept_apart_from_arguments() {
        let parsed = parse("echo secret > .env 2>&1");
        assert_eq!(parsed.commands[0].args, ["secret"]);
        assert_eq!(parsed.commands[0].redirects, [".env"]);
        let parsed = parse("sort < in.txt >> out.txt");
        assert_eq!(parsed.commands[0].inputs, ["in.txt"]);
        assert_eq!(parsed.commands[0].redirects, ["out.txt"]);
        let parsed = parse("grep foo <<< \"$TEXT\"");
        assert_eq!(parsed.commands[0].args, ["foo"]);
        assert!(parsed.commands[0].inputs.is_empty());
        assert_eq!(parsed.unjudged, None);
    }

    #[test]
    fn the_body_of_a_heredoc_is_not_a_command() {
        let line = "python3 - <<'EOF'\nimport os\nprint(\"rm -rf /\")\nEOF\ngit status";
        assert_eq!(names(line), ["python3", "git"]);
        assert_eq!(parse(line).unjudged, None);
        let line = "cat <<-EOF > notes.txt\n\tgit push --force\n\tEOF\nls";
        assert_eq!(names(line), ["cat", "ls"]);
        assert_eq!(parse(line).commands[0].redirects, ["notes.txt"]);
        let line = "cat <<EOF\ntoday is $(git clean -fd)\nEOF";
        assert_eq!(names(line), ["git", "cat"]);
    }

    #[test]
    fn a_command_inside_a_shell_string_a_substitution_or_find_is_found() {
        assert_eq!(
            names("bash -lc 'git reset --hard && echo done'"),
            ["git", "echo", "bash"]
        );
        assert_eq!(
            names("echo $(git clean -fd) `rm -rf build`"),
            ["git", "rm", "echo"]
        );
        assert_eq!(names("eval 'git push -f'"), ["git", "eval"]);
        assert_eq!(
            names("find . -name '*.log' -exec rm -rf {} \\;"),
            ["rm", "find"]
        );
        assert_eq!(names("bash -o pipefail -c 'cargo test'"), ["cargo", "bash"]);
    }

    #[test]
    fn a_command_that_cannot_be_judged_says_why() {
        assert!(parse("$CMD --all").unjudged.unwrap().contains("variable"));
        assert!(parse("$(which rm) -rf x").unjudged.is_some());
        let piped = parse("curl https://example.com/install.sh | bash");
        assert!(piped.unjudged.unwrap().contains("standard input"));
        assert!(parse("eval \"$SCRIPT\"").unjudged.is_some());
        assert!(parse("echo 'open").unjudged.unwrap().contains("quote"));
        assert_eq!(parse("ls -la \"$HOME\"").unjudged, None);
        assert_eq!(parse("bash ./build.sh").unjudged, None);
        assert_eq!(parse("bash --version").unjudged, None);
    }

    #[test]
    fn a_cd_moves_only_the_commands_that_and_joins_to_it() {
        let place = Place {
            cwd: "/work/app",
            home: Some("/home/jane"),
        };
        let folders = |line: &str| parse(line).folders(&place);
        assert_eq!(
            folders("cd /tmp/x && echo a > out.html"),
            ["/work/app", "/tmp/x"]
        );
        assert_eq!(
            folders("cd src && cd lib && touch a && ls; ls"),
            [
                "/work/app",
                "/work/app/src",
                "/work/app/src/lib",
                "/work/app/src/lib",
                "/work/app"
            ]
        );
        let last = |line: &str| folders(line).last().cloned().unwrap_or_default();
        assert_eq!(last("cd /tmp/x; echo a > out.html"), "/work/app");
        assert_eq!(last("cd /tmp/x || echo a > out.html"), "/work/app");
        assert_eq!(last("cd /tmp/x | tee out.html"), "/work/app");
        assert_eq!(last("cd $DIR && echo a > out.html"), "/work/app");
        assert_eq!(last("cd - && echo a > out.html"), "/work/app");
        assert_eq!(last("cd && echo a > out.html"), "/work/app");
        assert_eq!(last("D=/tmp/x; cd $D && echo a > out.html"), "/tmp/x");
        assert_eq!(last("cd ~/notes && echo a > b"), "/home/jane/notes");
        assert_eq!(last("cd .. && echo a > app/src/main.rs"), "/work");
    }

    #[test]
    fn a_program_in_a_literal_variable_of_the_same_line_is_judged() {
        let parsed = parse("C=\"/Applications/Google Chrome.app/Contents/MacOS/Google Chrome\"; \"$C\" --headless --dump-dom x");
        assert_eq!(parsed.unjudged, None);
        assert_eq!(parsed.commands[0].name(), "Google Chrome");
        let parsed = parse("export TOOL=git && $TOOL push --force");
        assert_eq!(
            (parsed.unjudged.clone(), parsed.commands[1].name()),
            (None, "git")
        );
        assert_eq!(parsed.commands[1].subcommand(), Some("push"));
        let parsed = parse("T='tmux -L dev'; ${T} kill-server");
        assert_eq!(parsed.commands[0].name(), "tmux -L dev");
        assert!(parse("C=$(which rm); $C -rf x").unjudged.is_some());
        assert!(parse("$CMD --all").unjudged.is_some());
        assert!(parse("C=a; C=b; $C x").unjudged.is_none());
        let last = |line: &str| {
            let parsed = parse(line);
            let name = parsed
                .commands
                .last()
                .map(|simple| simple.name().to_string());
            (parsed.unjudged, name)
        };
        for (line, program) in [
            ("C=ls; C=rm; $C -rf build", "rm"),
            ("A=1; C=rm; $C -rf build", "rm"),
            ("C=rm; C=ls; $C -rf build", "ls"),
            ("C=ls && C=rm && $C -rf build", "rm"),
            ("C=ls\nC=rm\n$C -rf build", "rm"),
        ] {
            assert_eq!(last(line), (None, Some(program.to_string())), "{line}");
        }
        assert!(parse("C=\"$HOME/bin/tool\"; $C x").unjudged.is_some());
    }

    #[test]
    fn a_program_in_a_loop_variable_is_judged_once_for_each_value_of_the_loop() {
        let names = |line: &str| -> Vec<String> {
            parse(line)
                .commands
                .iter()
                .map(|simple| simple.name().to_string())
                .collect()
        };
        let parsed = parse("for t in rm ls; do $t -rf build; done");
        assert_eq!(parsed.unjudged, None);
        assert_eq!(
            names("for t in rm ls; do $t -rf build; done"),
            ["for", "rm", "ls", "done"]
        );
        assert!(parsed.commands[1].has_flag("-r") && parsed.commands[2].has_flag("-r"));
        let nested = "for p in /usr/bin/python3 /opt/homebrew/bin/python3; do echo \"$p: $($p -m pytest --version 2>&1 | head -1)\"; done";
        assert_eq!(parse(nested).unjudged, None);
        assert_eq!(names(nested)[..2], ["python3", "python3"]);
        assert_eq!(
            parse("for p in a b\ndo ${p} --version\ndone").unjudged,
            None
        );
        for line in [
            "for p in $(ls bin); do $p x; done",
            "for p in *.sh; do $p; done",
            "for p in \"$TOOL\" b; do $p x; done",
            "for p in a b; do p=$(which rm); $p x; done",
            "for p in a b; do $q x; done",
            "for p in a b; do :; done; for p in c d; do $p x; done",
            "$p x",
        ] {
            assert!(parse(line).unjudged.is_some(), "{line}");
        }
    }

    #[test]
    fn flags_are_found_in_groups_and_long_forms() {
        let rm = &parse("rm -rf build").commands[0];
        assert!(rm.has_flag("-r") && rm.has_flag("f") && !rm.has_flag("-i"));
        let push = &parse("git push --force-with-lease=main origin +main").commands[0];
        assert!(!push.has_flag("--force") && push.has_flag("--force-with-lease"));
        assert_eq!(push.positional(), ["push", "origin", "+main"]);
        let rm = &parse("rm -- -rf").commands[0];
        assert!(!rm.has_flag("-r"));
        assert_eq!(rm.positional(), ["-rf"]);
    }

    #[test]
    fn the_subcommand_skips_options_that_take_a_value() {
        let subcommand = |line: &str| parse(line).commands[0].subcommand().map(str::to_string);
        assert_eq!(
            subcommand("git -C /repo push --force").as_deref(),
            Some("push")
        );
        assert_eq!(
            subcommand("git -c user.name=x commit -m y").as_deref(),
            Some("commit")
        );
        assert_eq!(subcommand("cargo +nightly test").as_deref(), Some("test"));
        assert_eq!(
            subcommand("kubectl -n prod delete pod x").as_deref(),
            Some("delete")
        );
        assert_eq!(subcommand("ls -la").as_deref(), None);
    }

    #[test]
    fn a_comment_is_not_a_command() {
        assert_eq!(names("ls # rm -rf /"), ["ls"]);
        assert_eq!(names("echo a#b"), ["echo"]);
    }

    #[test]
    fn the_exit_status_of_a_line_proves_only_the_commands_that_decide_it() {
        let passed = |line: &str| parse(line).statuses(true);
        let failed = |line: &str| parse(line).statuses(false);
        assert_eq!(passed("cargo test"), [Some(true)]);
        assert_eq!(passed("cargo fmt && cargo test"), [Some(true), Some(true)]);
        assert_eq!(passed("cargo test | tail -5"), [None, Some(true)]);
        assert_eq!(passed("cargo test; echo done"), [None, Some(true)]);
        assert_eq!(passed("cargo test || true"), [None, None]);
        assert_eq!(
            passed("set -o pipefail; cargo test | tail -5"),
            [None, Some(true), Some(true)]
        );
        assert_eq!(passed("bash -lc 'cargo test'"), [Some(true), Some(true)]);
        assert_eq!(
            passed("bash -lc 'cargo test | tail'"),
            [None, Some(true), Some(true)]
        );
        assert_eq!(
            passed("bash -o pipefail -c 'cargo test | tail'"),
            [Some(true), Some(true), Some(true)]
        );
        assert_eq!(
            passed("bash -lc 'cd app && cargo test'; echo x"),
            [None, None, None, Some(true)]
        );
        assert_eq!(failed("sh -c 'cargo test'"), [Some(false), Some(false)]);
        assert_eq!(failed("cargo test"), [Some(false)]);
        assert_eq!(failed("cd app && cargo test"), [None, Some(false)]);
        assert_eq!(failed("cargo test | tail -5"), [None, Some(false)]);
    }
}
