//! Reads one pack folder into its parts and lists what is wrong with it.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::flow::{Flow, ProofRule};
use crate::guard::Guard;

/// How bad a problem is; an error makes `ceiba pack check` fail.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Error,
    Warning,
}

/// One thing that is wrong in a pack.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    pub level: Level,
    pub layer: String,
    pub file: String,
    pub message: String,
}

/// The names a pack turns off in the packs before it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Disable {
    #[serde(default)]
    pub instructions: Vec<String>,
    #[serde(default)]
    pub playbooks: Vec<String>,
    #[serde(default)]
    pub skills: Vec<String>,
    #[serde(default)]
    pub agents: Vec<String>,
    #[serde(default)]
    pub guards: Vec<String>,
    #[serde(default)]
    pub flows: Vec<String>,
}

/// The `pack.toml` of a pack.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub fallback_flow: Option<String>,
    #[serde(default)]
    pub disable: Disable,
}

/// A Markdown file of a pack: the router, an instruction or an agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Doc {
    pub name: String,
    pub path: PathBuf,
    pub text: String,
    pub layer: String,
}

/// A playbook: the steps for one kind of task.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Playbook {
    pub name: String,
    pub when: String,
    pub flow: Option<String>,
    pub path: PathBuf,
    pub text: String,
    pub layer: String,
}

/// A skill folder with its `SKILL.md`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub dir: PathBuf,
    pub layer: String,
}

/// One pack folder after it is read.
#[derive(Clone, Debug, Default)]
pub struct Layer {
    pub name: String,
    pub root: PathBuf,
    pub manifest: Manifest,
    pub router: Option<Doc>,
    pub instructions: Vec<Doc>,
    pub playbooks: Vec<Playbook>,
    pub skills: Vec<Skill>,
    pub agents: Vec<Doc>,
    pub guards: Vec<Guard>,
    pub flows: Vec<Flow>,
    pub groups: BTreeMap<String, Vec<String>>,
    /// Paths of documents from `[paths] docs` of `_commands.toml`.
    pub docs: Vec<String>,
    /// Paths of code files from `[paths] code` of `_commands.toml`.
    pub code: Vec<String>,
    /// The `[[proof]]` rows of `_commands.toml`.
    pub proofs: Vec<ProofRule>,
    pub problems: Vec<Problem>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GuardFile {
    #[serde(default)]
    guard: Vec<Guard>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CommandsFile {
    #[serde(default)]
    group: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    paths: PathsTable,
    #[serde(default)]
    proof: Vec<ProofRule>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct PathsTable {
    #[serde(default)]
    docs: Vec<String>,
    #[serde(default)]
    code: Vec<String>,
}

/// Splits a Markdown file into the keys of its front matter and its body.
pub fn front_matter(text: &str) -> (BTreeMap<String, String>, &str) {
    let mut keys = BTreeMap::new();
    let Some(rest) = text.strip_prefix("---\n") else {
        return (keys, text);
    };
    let Some(end) = rest.find("\n---") else {
        return (keys, text);
    };
    let mut last: Option<String> = None;
    for line in rest[..end].lines() {
        let continues = line.starts_with(' ') || line.starts_with('\t');
        if let (true, Some(key)) = (continues, &last) {
            let value: &mut String = keys.entry(key.clone()).or_default();
            if !value.is_empty() {
                value.push(' ');
            }
            value.push_str(line.trim());
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim().trim_matches(|c| c == '"' || c == '\'');
        let value = if matches!(value, ">" | "|" | ">-" | "|-") {
            ""
        } else {
            value
        };
        keys.insert(key.trim().to_string(), value.to_string());
        last = Some(key.trim().to_string());
    }
    let body = rest[end + 4..].trim_start_matches('\n');
    (keys, body)
}

fn stem(path: &Path) -> String {
    path.file_stem()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn toml_message(text: &str, error: &toml::de::Error) -> String {
    match error.span() {
        Some(span) => {
            let line = text[..span.start.min(text.len())].matches('\n').count() + 1;
            format!("line {line}: {}", error.message())
        }
        None => error.message().to_string(),
    }
}

impl Layer {
    /// Reads the pack folder at `root`; what cannot be read becomes a problem and the rest still loads.
    pub fn load(root: &Path) -> Layer {
        let mut layer = Layer {
            name: stem(root),
            root: root.to_path_buf(),
            ..Layer::default()
        };
        if !root.is_dir() {
            layer.problem(Level::Error, root, "the pack folder does not exist");
            return layer;
        }
        layer.read_manifest();
        layer.router = layer.read_doc(&root.join("router.md"));
        layer.instructions = layer.read_docs("instructions");
        layer.read_playbooks();
        layer.read_skills();
        layer.agents = layer.read_docs("agents");
        layer.read_guards();
        layer.read_flows();
        layer
    }

    fn relative(&self, path: &Path) -> String {
        path.strip_prefix(&self.root)
            .unwrap_or(path)
            .to_string_lossy()
            .into_owned()
    }

    fn problem(&mut self, level: Level, file: &Path, message: impl Into<String>) {
        self.problems.push(Problem {
            level,
            layer: self.name.clone(),
            file: self.relative(file),
            message: message.into(),
        });
    }

    fn read(&mut self, file: &Path) -> Option<String> {
        match fs::read_to_string(file) {
            Ok(text) => Some(text),
            Err(error) => {
                self.problem(Level::Error, file, format!("cannot be read: {error}"));
                None
            }
        }
    }

    /// The entries of a folder of the pack in name order; `extension` of `None` lists folders.
    fn entries(&self, folder: &str, extension: Option<&str>) -> Vec<PathBuf> {
        let Ok(read) = fs::read_dir(self.root.join(folder)) else {
            return Vec::new();
        };
        let mut out: Vec<PathBuf> = read
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| match extension {
                Some(wanted) => {
                    path.is_file() && path.extension().is_some_and(|found| found == wanted)
                }
                None => path.is_dir(),
            })
            .collect();
        out.sort();
        out
    }

    fn read_manifest(&mut self) {
        let file = self.root.join("pack.toml");
        if !file.is_file() {
            self.problem(
                Level::Warning,
                &file,
                "the file is missing; the folder name is the pack name",
            );
            return;
        }
        let Some(text) = self.read(&file) else {
            return;
        };
        match toml::from_str::<Manifest>(&text) {
            Ok(manifest) => {
                if !manifest.name.trim().is_empty() {
                    self.name = manifest.name.trim().to_string();
                }
                self.manifest = manifest;
            }
            Err(error) => self.problem(Level::Error, &file, toml_message(&text, &error)),
        }
    }

    fn read_doc(&mut self, file: &Path) -> Option<Doc> {
        if !file.is_file() {
            return None;
        }
        let text = self.read(file)?;
        Some(Doc {
            name: stem(file),
            path: file.to_path_buf(),
            text,
            layer: self.name.clone(),
        })
    }

    fn read_docs(&mut self, folder: &str) -> Vec<Doc> {
        let mut out = Vec::new();
        for file in self.entries(folder, Some("md")) {
            out.extend(self.read_doc(&file));
        }
        out
    }

    fn read_playbooks(&mut self) {
        for file in self.entries("playbooks", Some("md")) {
            let Some(text) = self.read(&file) else {
                continue;
            };
            let (keys, _) = front_matter(&text);
            let name = keys
                .get("name")
                .filter(|name| !name.is_empty())
                .cloned()
                .unwrap_or_else(|| stem(&file));
            let Some(when) = keys.get("when").filter(|when| !when.is_empty()).cloned() else {
                self.problem(
                    Level::Error,
                    &file,
                    "the front matter has no `when`; the router cannot list this playbook",
                );
                continue;
            };
            if self.playbooks.iter().any(|playbook| playbook.name == name) {
                self.problem(
                    Level::Error,
                    &file,
                    format!("another playbook of this pack is named `{name}`"),
                );
                continue;
            }
            let flow = keys.get("flow").filter(|flow| !flow.is_empty()).cloned();
            self.playbooks.push(Playbook {
                name,
                when,
                flow,
                path: file,
                text,
                layer: self.name.clone(),
            });
        }
    }

    fn read_skills(&mut self) {
        for dir in self.entries("skills", None) {
            let file = dir.join("SKILL.md");
            if !file.is_file() {
                self.problem(Level::Error, &dir, "the skill folder has no SKILL.md");
                continue;
            }
            let Some(text) = self.read(&file) else {
                continue;
            };
            let (keys, _) = front_matter(&text);
            let name = stem(&dir);
            if keys.get("name").is_some_and(|found| *found != name) {
                self.problem(
                    Level::Warning,
                    &file,
                    format!("`name` in the front matter is not the folder name `{name}`"),
                );
            }
            let description = keys.get("description").cloned().unwrap_or_default();
            if description.is_empty() {
                self.problem(
                    Level::Warning,
                    &file,
                    "the front matter has no `description`; the router lists the skill without one",
                );
            }
            self.skills.push(Skill {
                name,
                description,
                dir,
                layer: self.name.clone(),
            });
        }
    }

    fn read_guards(&mut self) {
        for file in self.entries("guards", Some("toml")) {
            let Some(text) = self.read(&file) else {
                continue;
            };
            let parsed: GuardFile = match toml::from_str(&text) {
                Ok(parsed) => parsed,
                Err(error) => {
                    self.problem(Level::Error, &file, toml_message(&text, &error));
                    continue;
                }
            };
            let file_name = self.relative(&file);
            let lines = row_lines(&text, Rows::guards, parsed.guard.len());
            for (index, mut row) in parsed.guard.into_iter().enumerate() {
                row.layer.clone_from(&self.name);
                row.file.clone_from(&file_name);
                row.line = lines.get(index).copied().unwrap_or(0);
                if row
                    .exec
                    .first()
                    .is_some_and(|program| program.contains('/') && !program.starts_with('/'))
                {
                    row.exec[0] = self.root.join(&row.exec[0]).to_string_lossy().into_owned();
                }
                let problems = row.problems();
                for message in &problems {
                    self.problem(
                        Level::Error,
                        &file,
                        format!("guard row {} `{}`: {message}", index + 1, row.name),
                    );
                }
                if !problems.is_empty() {
                    continue;
                }
                let elsewhere = self
                    .guards
                    .iter()
                    .find(|other| other.name == row.name && other.file != row.file)
                    .map(|other| other.file.clone());
                if let Some(other) = elsewhere {
                    self.problem(
                        Level::Error,
                        &file,
                        format!(
                            "guard `{}` is also in {other}; keep the rows of one guard in one file",
                            row.name
                        ),
                    );
                    continue;
                }
                self.guards.push(row);
            }
        }
    }

    fn read_flows(&mut self) {
        for file in self.entries("flows", Some("toml")) {
            let Some(text) = self.read(&file) else {
                continue;
            };
            let name = stem(&file);
            if name == "_commands" {
                match toml::from_str::<CommandsFile>(&text) {
                    Ok(parsed) => {
                        self.groups = parsed.group;
                        self.docs = parsed.paths.docs;
                        self.code = parsed.paths.code;
                        self.proofs = parsed.proof;
                    }
                    Err(error) => self.problem(Level::Error, &file, toml_message(&text, &error)),
                }
                continue;
            }
            if name.starts_with('_') {
                self.problem(
                    Level::Warning,
                    &file,
                    "a file that starts with `_` is not a flow; only `_commands.toml` is read",
                );
                continue;
            }
            let mut flow: Flow = match toml::from_str(&text) {
                Ok(flow) => flow,
                Err(error) => {
                    self.problem(Level::Error, &file, toml_message(&text, &error));
                    continue;
                }
            };
            if flow.name.trim().is_empty() {
                flow.name = name;
            }
            flow.layer.clone_from(&self.name);
            flow.file = self.relative(&file);
            let lines = row_lines(&text, Rows::stages, flow.stages.len());
            for (index, stage) in flow.stages.iter_mut().enumerate() {
                stage.line = lines.get(index).copied().unwrap_or(0);
            }
            let mut problems = flow.problems();
            if self.flows.iter().any(|other| other.name == flow.name) {
                problems.push(format!(
                    "another flow of this pack is named `{}`",
                    flow.name
                ));
            }
            for message in &problems {
                self.problem(Level::Error, &file, message.clone());
            }
            if problems.is_empty() {
                self.flows.push(flow);
            }
        }
    }
}

/// The rows of a guard or flow file with where the TOML parser found each one.
#[derive(Deserialize, Default)]
#[serde(default)]
struct Rows {
    guard: Vec<toml::Spanned<serde::de::IgnoredAny>>,
    stage: Vec<toml::Spanned<serde::de::IgnoredAny>>,
}

impl Rows {
    fn guards(self) -> Vec<toml::Spanned<serde::de::IgnoredAny>> {
        self.guard
    }

    fn stages(self) -> Vec<toml::Spanned<serde::de::IgnoredAny>> {
        self.stage
    }
}

/// The line of each row's `[[…]]` header from the parser's spans; empty unless there is one span for each of the `count` rows.
fn row_lines(
    text: &str,
    rows: fn(Rows) -> Vec<toml::Spanned<serde::de::IgnoredAny>>,
    count: usize,
) -> Vec<usize> {
    let Ok(parsed) = toml::from_str::<Rows>(text) else {
        return Vec::new();
    };
    let spans = rows(parsed);
    if spans.len() != count {
        return Vec::new();
    }
    spans
        .iter()
        .map(|row| {
            text[..row.span().start.min(text.len())]
                .matches('\n')
                .count()
                + 1
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, file: &str, text: &str) {
        let path = root.join(file);
        fs::create_dir_all(path.parent().expect("the file has a folder")).expect("folder");
        fs::write(path, text).expect("file");
    }

    #[test]
    fn front_matter_gives_keys_and_the_body() {
        let text = "---\nname: bug-fix\nwhen: \"The user reports wrong behaviour.\"\ndescription: >\n  first line\n  second line\n---\n\n# Bug fix\n";
        let (keys, body) = front_matter(text);
        assert_eq!(keys["name"], "bug-fix");
        assert_eq!(keys["when"], "The user reports wrong behaviour.");
        assert_eq!(keys["description"], "first line second line");
        assert_eq!(body, "# Bug fix\n");
        let (keys, body) = front_matter("# No front matter\n");
        assert!(keys.is_empty());
        assert_eq!(body, "# No front matter\n");
    }

    #[test]
    fn a_pack_folder_loads_every_kind_of_rule() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path().join("mine");
        write(&root, "pack.toml", "name = \"team\"\nversion = \"3\"\nfallback_flow = \"feature\"\n\n[disable]\nguards = [\"no-force-push\"]\n");
        write(&root, "router.md", "# Rules\n");
        write(
            &root,
            "instructions/20-style.md",
            "Write short sentences.\n",
        );
        write(&root, "instructions/10-language.md", "Answer in English.\n");
        write(&root, "playbooks/bug-fix.md", "---\nname: bug-fix\nwhen: The user reports wrong behaviour.\nflow: bug-fix\n---\n# Bug fix\n");
        write(
            &root,
            "skills/verify/SKILL.md",
            "---\nname: verify\ndescription: Prove that a change works.\n---\n# Verify\n",
        );
        write(&root, "skills/verify/tools/run.md", "Run it.\n");
        write(
            &root,
            "agents/reviewer.md",
            "---\nname: reviewer\n---\nReview.\n",
        );
        write(&root, "guards/git.toml", "[[guard]]\nname = \"no-hard-reset\"\ntool = \"shell\"\nprogram = \"git\"\nsubcommand = \"reset\"\nflags_any = [\"--hard\"]\nreason = \"Ask the user.\"\n");
        write(&root, "flows/bug-fix.toml", "[[stage]]\nname = \"verify\"\nrequired = true\nevidence = [{ kind = \"command\", group = \"test\", result = \"passed\", after = \"last-edit\" }]\n");
        write(
            &root,
            "flows/_commands.toml",
            "[group]\ntest = [\"cargo test\"]\n\n[paths]\ndocs = [\"notes/**\"]\ncode = [\"*.rs\", \"*.py\"]\n",
        );
        let layer = Layer::load(&root);
        assert_eq!(layer.problems, Vec::<Problem>::new());
        assert_eq!(layer.docs, ["notes/**"]);
        assert_eq!(layer.code, ["*.rs", "*.py"]);
        assert_eq!(layer.name, "team");
        assert_eq!(layer.manifest.version, "3");
        assert_eq!(layer.manifest.fallback_flow.as_deref(), Some("feature"));
        assert_eq!(layer.manifest.disable.guards, ["no-force-push"]);
        assert_eq!(
            layer.router.as_ref().map(|doc| doc.text.as_str()),
            Some("# Rules\n")
        );
        let instructions: Vec<&str> = layer
            .instructions
            .iter()
            .map(|doc| doc.name.as_str())
            .collect();
        assert_eq!(instructions, ["10-language", "20-style"]);
        assert_eq!(layer.playbooks[0].when, "The user reports wrong behaviour.");
        assert_eq!(layer.playbooks[0].flow.as_deref(), Some("bug-fix"));
        assert_eq!(layer.skills[0].description, "Prove that a change works.");
        assert_eq!(layer.agents[0].name, "reviewer");
        assert_eq!(layer.guards[0].layer, "team");
        assert_eq!(layer.guards[0].file, "guards/git.toml");
        assert_eq!(layer.guards[0].line, 1);
        assert_eq!(
            layer.guards[0].source(),
            "team guards/git.toml:1 guard `no-hard-reset`"
        );
        assert_eq!(layer.flows[0].name, "bug-fix");
        assert_eq!(layer.flows[0].file, "flows/bug-fix.toml");
        assert_eq!(layer.flows[0].stages[0].line, 1);
        assert_eq!(layer.groups["test"], ["cargo test"]);
    }

    #[test]
    fn rule_lines_come_from_the_toml_parser_and_a_pack_cannot_set_them() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path().join("lines");
        write(&root, "pack.toml", "name = \"lines\"\n");
        write(
            &root,
            "guards/a.toml",
            "# guards\n[[ guard ]]\nname = \"first\"\ntool = \"shell\"\nprogram = \"a\"\nreason = \"\"\"\n[[guard]]\n\"\"\"\n\n[[guard]]\nname = \"second\"\ntool = \"shell\"\nprogram = \"b\"\nreason = \"x\"\n",
        );
        write(
            &root,
            "guards/b.toml",
            "[[guard]]\nname = \"third\"\ntool = \"shell\"\nprogram = \"c\"\nreason = \"x\"\nline = 99\n",
        );
        let layer = Layer::load(&root);
        let lines: Vec<(&str, usize)> = layer
            .guards
            .iter()
            .map(|guard| (guard.name.as_str(), guard.line))
            .collect();
        assert_eq!(lines, [("first", 2), ("second", 10)]);
        assert!(
            layer
                .problems
                .iter()
                .any(|problem| problem.file == "guards/b.toml" && problem.message.contains("line")),
            "{:?}",
            layer.problems
        );
    }

    #[test]
    fn what_is_wrong_becomes_a_problem_and_the_rest_still_loads() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path().join("broken");
        write(
            &root,
            "playbooks/no-when.md",
            "---\nname: no-when\n---\n# X\n",
        );
        write(&root, "playbooks/ok.md", "---\nwhen: Always.\n---\n# OK\n");
        write(&root, "skills/empty/notes.md", "x\n");
        write(&root, "guards/a.toml", "[[guard]]\nname = \"dup\"\ntool = \"shell\"\nprogram = \"a\"\nreason = \"x\"\n\n[[guard]]\nname = \"allows\"\ntool = \"shell\"\nprogram = \"b\"\ndecision = \"allow\"\nreason = \"x\"\n");
        write(
            &root,
            "guards/b.toml",
            "[[guard]]\nname = \"dup\"\ntool = \"shell\"\nprogram = \"c\"\nreason = \"x\"\n",
        );
        write(
            &root,
            "guards/c.toml",
            "[[guard]]\nname = \"typo\"\ntool = \"shell\"\nprogam = \"c\"\nreason = \"x\"\n",
        );
        write(&root, "flows/empty.toml", "name = \"empty\"\n");
        write(&root, "flows/_other.toml", "x = 1\n");
        let layer = Layer::load(&root);
        let found: Vec<String> = layer
            .problems
            .iter()
            .map(|problem| format!("{:?} {}: {}", problem.level, problem.file, problem.message))
            .collect();
        let has = |part: &str| found.iter().any(|line| line.contains(part));
        assert!(has("Warning pack.toml: the file is missing"), "{found:#?}");
        assert!(
            has("Error playbooks/no-when.md: the front matter has no `when`"),
            "{found:#?}"
        );
        assert!(
            has("Error skills/empty: the skill folder has no SKILL.md"),
            "{found:#?}"
        );
        assert!(
            has("Error guards/a.toml: guard row 2 `allows`"),
            "{found:#?}"
        );
        assert!(
            has("Error guards/b.toml: guard `dup` is also in guards/a.toml"),
            "{found:#?}"
        );
        assert!(
            has("Error guards/c.toml: line 4: unknown field `progam`"),
            "{found:#?}"
        );
        assert!(
            has("Error flows/empty.toml: the flow has no `[[stage]]`"),
            "{found:#?}"
        );
        assert!(has("Warning flows/_other.toml"), "{found:#?}");
        assert_eq!(found.len(), 8, "{found:#?}");
        assert_eq!(layer.name, "broken");
        assert_eq!(layer.playbooks.len(), 1);
        assert_eq!(layer.playbooks[0].name, "ok");
        assert_eq!(layer.guards.len(), 1);
        assert!(layer.flows.is_empty());
    }

    #[test]
    fn a_missing_folder_is_one_error() {
        let layer = Layer::load(Path::new("/nonexistent/ceiba-pack"));
        assert_eq!(layer.problems.len(), 1);
        assert_eq!(layer.problems[0].level, Level::Error);
    }
}
