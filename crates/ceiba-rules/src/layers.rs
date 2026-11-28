//! Merges packs in order; a later pack replaces or turns off what an earlier pack gave.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::flow::{Flow, ProofRule};
use crate::guard::Guard;
use crate::pack::{Doc, Layer, Level, Playbook, Problem, Skill};

/// Why the merge left an item out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum How {
    Replaced,
    TurnedOff,
}

/// An item of an earlier pack that a later pack removed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dropped {
    pub kind: &'static str,
    pub name: String,
    pub layer: String,
    pub by: String,
    pub how: How,
}

/// One pack in the merge order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LayerInfo {
    pub name: String,
    pub version: String,
    pub root: PathBuf,
}

/// The rules of a session after every pack is merged.
#[derive(Clone, Debug, Default)]
pub struct Rules {
    pub layers: Vec<LayerInfo>,
    pub router: Option<Doc>,
    pub instructions: Vec<Doc>,
    pub playbooks: Vec<Playbook>,
    pub skills: Vec<Skill>,
    pub agents: Vec<Doc>,
    pub guards: Vec<Guard>,
    pub flows: Vec<Flow>,
    pub groups: BTreeMap<String, Vec<String>>,
    pub docs: Vec<String>,
    /// Paths of code files from `[paths] code` of every pack.
    pub code: Vec<String>,
    /// The `[[proof]]` rows of every pack, in pack order.
    pub proofs: Vec<ProofRule>,
    pub fallback_flow: Option<String>,
    pub dropped: Vec<Dropped>,
    pub problems: Vec<Problem>,
}

trait Named {
    fn name(&self) -> &str;
    fn layer(&self) -> &str;
}

macro_rules! named {
    ($($kind:ty),*) => {
        $(impl Named for $kind {
            fn name(&self) -> &str {
                &self.name
            }
            fn layer(&self) -> &str {
                &self.layer
            }
        })*
    };
}

named!(Doc, Playbook, Skill, Guard, Flow);

/// Removes the items that `names` lists; returns the names that matched nothing.
fn remove<T: Named>(
    items: &mut Vec<T>,
    names: &[String],
    kind: &'static str,
    by: &str,
    how: How,
    dropped: &mut Vec<Dropped>,
) -> Vec<String> {
    let mut missing = Vec::new();
    for name in names {
        let before = dropped.len();
        items.retain(|item| {
            if item.name() != name {
                return true;
            }
            let entry = Dropped {
                kind,
                name: name.clone(),
                layer: item.layer().to_string(),
                by: by.to_string(),
                how,
            };
            if !dropped.contains(&entry) {
                dropped.push(entry);
            }
            false
        });
        if dropped.len() == before && !missing.contains(name) {
            missing.push(name.clone());
        }
    }
    missing
}

/// Adds the items of a later pack; an earlier item with the same name goes away.
fn replace<T: Named>(
    items: &mut Vec<T>,
    incoming: Vec<T>,
    kind: &'static str,
    by: &str,
    dropped: &mut Vec<Dropped>,
) {
    let mut names: Vec<String> = Vec::new();
    for item in &incoming {
        if !names.iter().any(|name| name == item.name()) {
            names.push(item.name().to_string());
        }
    }
    remove(items, &names, kind, by, How::Replaced, dropped);
    items.extend(incoming);
}

/// The pack folders in merge order: the built-in pack, then the user packs by name.
pub fn pack_dirs(builtin: &Path, packs_root: &Path) -> Vec<PathBuf> {
    let mut user: Vec<PathBuf> = fs::read_dir(packs_root)
        .map(|read| {
            read.flatten()
                .map(|entry| entry.path())
                .filter(|path| path.is_dir())
                .filter(|path| {
                    !path
                        .file_name()
                        .is_some_and(|name| name.to_string_lossy().starts_with('.'))
                })
                .collect()
        })
        .unwrap_or_default();
    user.sort();
    let mut out = vec![builtin.to_path_buf()];
    out.extend(user);
    out
}

/// Reads the pack folders and merges them in the order given.
pub fn load(dirs: &[PathBuf]) -> Rules {
    merge(dirs.iter().map(|dir| Layer::load(dir)).collect())
}

/// Merges packs that are already read; the last pack wins.
pub fn merge(layers: Vec<Layer>) -> Rules {
    let mut rules = Rules::default();
    for layer in layers {
        let by = layer.name.clone();
        if rules.layers.iter().any(|earlier| earlier.name == by) {
            rules.problems.push(Problem {
                level: Level::Error,
                layer: by.clone(),
                file: "pack.toml".to_string(),
                message: format!("two packs are named `{by}`; give each pack its own name"),
            });
        }
        rules.problems.extend(layer.problems);
        let off = &layer.manifest.disable;
        let dropped = &mut rules.dropped;
        let how = How::TurnedOff;
        let missing = [
            (
                "instruction",
                remove(
                    &mut rules.instructions,
                    &off.instructions,
                    "instruction",
                    &by,
                    how,
                    dropped,
                ),
            ),
            (
                "playbook",
                remove(
                    &mut rules.playbooks,
                    &off.playbooks,
                    "playbook",
                    &by,
                    how,
                    dropped,
                ),
            ),
            (
                "skill",
                remove(&mut rules.skills, &off.skills, "skill", &by, how, dropped),
            ),
            (
                "agent",
                remove(&mut rules.agents, &off.agents, "agent", &by, how, dropped),
            ),
            (
                "guard",
                remove(&mut rules.guards, &off.guards, "guard", &by, how, dropped),
            ),
            (
                "flow",
                remove(&mut rules.flows, &off.flows, "flow", &by, how, dropped),
            ),
        ];
        for (kind, names) in missing {
            for name in names {
                rules.problems.push(Problem {
                    level: Level::Warning,
                    layer: by.clone(),
                    file: "pack.toml".to_string(),
                    message: format!(
                        "`[disable]` names the {kind} `{name}`, which no earlier pack has"
                    ),
                });
            }
        }
        if let Some(router) = layer.router {
            if let Some(old) = rules.router.replace(router) {
                rules.dropped.push(Dropped {
                    kind: "router",
                    name: "router".to_string(),
                    layer: old.layer,
                    by: by.clone(),
                    how: How::Replaced,
                });
            }
        }
        let dropped = &mut rules.dropped;
        replace(
            &mut rules.instructions,
            layer.instructions,
            "instruction",
            &by,
            dropped,
        );
        replace(
            &mut rules.playbooks,
            layer.playbooks,
            "playbook",
            &by,
            dropped,
        );
        replace(&mut rules.skills, layer.skills, "skill", &by, dropped);
        replace(&mut rules.agents, layer.agents, "agent", &by, dropped);
        replace(&mut rules.guards, layer.guards, "guard", &by, dropped);
        replace(&mut rules.flows, layer.flows, "flow", &by, dropped);
        rules.instructions.sort_by(|a, b| a.name.cmp(&b.name));
        for (group, entries) in layer.groups {
            let merged = rules.groups.entry(group).or_default();
            for entry in entries {
                if !merged.contains(&entry) {
                    merged.push(entry);
                }
            }
        }
        for doc in layer.docs {
            if !rules.docs.contains(&doc) {
                rules.docs.push(doc);
            }
        }
        for code in layer.code {
            if !rules.code.contains(&code) {
                rules.code.push(code);
            }
        }
        for proof in layer.proofs {
            if !rules.proofs.contains(&proof) {
                rules.proofs.push(proof);
            }
        }
        if layer.manifest.fallback_flow.is_some() {
            rules
                .fallback_flow
                .clone_from(&layer.manifest.fallback_flow);
        }
        rules.layers.push(LayerInfo {
            name: by,
            version: layer.manifest.version,
            root: layer.root,
        });
    }
    rules
}

impl Rules {
    /// Says which pack gives each rule and what was replaced or turned off.
    pub fn explain(&self) -> String {
        let mut out = vec!["Packs, in merge order".to_string()];
        for (index, layer) in self.layers.iter().enumerate() {
            let version = if layer.version.is_empty() {
                String::new()
            } else {
                format!(" {}", layer.version)
            };
            out.push(format!(
                "  {}. {}{version}  {}",
                index + 1,
                layer.name,
                layer.root.display()
            ));
        }
        let router = self
            .router
            .as_ref()
            .map_or("none".to_string(), |doc| doc.layer.clone());
        out.push(format!("Router: {router}"));
        let list = |title: &str, items: Vec<String>| {
            let body = if items.is_empty() {
                "none".to_string()
            } else {
                items.join(", ")
            };
            format!("{title}: {body}")
        };
        let from = |name: &str, layer: &str| format!("{name} ({layer})");
        out.push(list(
            "Instructions",
            self.instructions
                .iter()
                .map(|doc| from(&doc.name, &doc.layer))
                .collect(),
        ));
        out.push(list(
            "Playbooks",
            self.playbooks
                .iter()
                .map(|playbook| match &playbook.flow {
                    Some(flow) => format!("{} ({}, flow {flow})", playbook.name, playbook.layer),
                    None => from(&playbook.name, &playbook.layer),
                })
                .collect(),
        ));
        out.push(list(
            "Skills",
            self.skills
                .iter()
                .map(|skill| from(&skill.name, &skill.layer))
                .collect(),
        ));
        out.push(list(
            "Agents",
            self.agents
                .iter()
                .map(|doc| from(&doc.name, &doc.layer))
                .collect(),
        ));
        let mut guards: Vec<(String, String, usize)> = Vec::new();
        for row in &self.guards {
            match guards.iter_mut().find(|(name, _, _)| *name == row.name) {
                Some(entry) => entry.2 += 1,
                None => guards.push((row.name.clone(), row.layer.clone(), 1)),
            }
        }
        out.push(list(
            "Guards",
            guards
                .iter()
                .map(|(name, layer, rows)| {
                    let word = if *rows == 1 { "row" } else { "rows" };
                    format!("{name} ({layer}, {rows} {word})")
                })
                .collect(),
        ));
        out.push(list(
            "Flows",
            self.flows
                .iter()
                .map(|flow| {
                    let stages: Vec<&str> = flow
                        .stages
                        .iter()
                        .map(|stage| stage.name.as_str())
                        .collect();
                    format!("{} ({}: {})", flow.name, flow.layer, stages.join(" > "))
                })
                .collect(),
        ));
        for (group, entries) in &self.groups {
            out.push(format!("Command group {group}: {}", entries.join(", ")));
        }
        if let Some(flow) = &self.fallback_flow {
            out.push(format!("Fallback flow: {flow}"));
        }
        if !self.dropped.is_empty() {
            out.push("Replaced or turned off".to_string());
        }
        for dropped in &self.dropped {
            let how = match dropped.how {
                How::Replaced => "replaced",
                How::TurnedOff => "turned off",
            };
            out.push(format!(
                "  {} {} ({}): {how} by {}",
                dropped.kind, dropped.name, dropped.layer, dropped.by
            ));
        }
        out.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, file: &str, text: &str) {
        let path = root.join(file);
        fs::create_dir_all(path.parent().expect("the file has a folder")).expect("folder");
        fs::write(path, text).expect("file");
    }

    fn guard(name: &str, program: &str) -> String {
        format!("[[guard]]\nname = \"{name}\"\ntool = \"shell\"\nprogram = \"{program}\"\nreason = \"Ask the user.\"\n\n")
    }

    fn playbook(when: &str) -> String {
        format!("---\nwhen: {when}\n---\n# Steps\n")
    }

    fn two_packs(root: &Path) -> Vec<PathBuf> {
        let base = root.join("builtin");
        write(
            &base,
            "pack.toml",
            "name = \"ceiba\"\nversion = \"0.1.0\"\n",
        );
        write(&base, "router.md", "# Base router\n");
        write(&base, "instructions/10-rules.md", "Base rules.\n");
        write(&base, "playbooks/bug-fix.md", &playbook("A bug."));
        write(&base, "playbooks/prototype.md", &playbook("A prototype."));
        write(
            &base,
            "skills/verify/SKILL.md",
            "---\ndescription: Base verify.\n---\n",
        );
        write(
            &base,
            "guards/git.toml",
            &[
                guard("no-force-push", "git"),
                guard("no-force-push", "hg"),
                guard("no-hard-reset", "git"),
            ]
            .concat(),
        );
        write(
            &base,
            "flows/_commands.toml",
            "[group]\ntest = [\"cargo test\", \"pytest\"]\n\n[paths]\ncode = [\"*.rs\", \"*.py\"]\n",
        );
        let packs = root.join("packs");
        let mine = packs.join("mine");
        write(&mine, "pack.toml", "name = \"mine\"\nversion = \"1\"\nfallback_flow = \"feature\"\n\n[disable]\nplaybooks = [\"prototype\", \"ghost\"]\nguards = [\"no-hard-reset\"]\n");
        write(&mine, "instructions/05-first.md", "My rules.\n");
        write(&mine, "playbooks/bug-fix.md", &playbook("My kind of bug."));
        write(&mine, "playbooks/release.md", &playbook("A release."));
        write(&mine, "guards/mine.toml", &guard("no-force-push", "jj"));
        write(
            &mine,
            "flows/_commands.toml",
            "[group]\ntest = [\"pytest\", \"just test\"]\nlint = [\"just lint\"]\n\n[paths]\ncode = [\"*.py\", \"*.html\"]\n",
        );
        write(&packs.join(".hidden"), "pack.toml", "name = \"hidden\"\n");
        pack_dirs(&base, &packs)
    }

    #[test]
    fn the_built_in_pack_comes_first_and_user_packs_follow_by_name() {
        let dir = tempfile::tempdir().expect("temp dir");
        let dirs = two_packs(dir.path());
        write(
            &dir.path().join("packs/alpha"),
            "pack.toml",
            "name = \"alpha\"\n",
        );
        let dirs_again = pack_dirs(&dirs[0], &dir.path().join("packs"));
        let names: Vec<String> = dirs_again
            .iter()
            .map(|path| {
                path.file_name()
                    .expect("name")
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(names, ["builtin", "alpha", "mine"]);
        assert_eq!(pack_dirs(&dirs[0], Path::new("/nonexistent")).len(), 1);
    }

    #[test]
    fn a_later_pack_replaces_adds_and_turns_off() {
        let dir = tempfile::tempdir().expect("temp dir");
        let rules = load(&two_packs(dir.path()));
        let layers: Vec<&str> = rules
            .layers
            .iter()
            .map(|layer| layer.name.as_str())
            .collect();
        assert_eq!(layers, ["ceiba", "mine"]);
        let playbooks: Vec<(&str, &str, &str)> = rules
            .playbooks
            .iter()
            .map(|p| (p.name.as_str(), p.layer.as_str(), p.when.as_str()))
            .collect();
        assert_eq!(
            playbooks,
            [
                ("bug-fix", "mine", "My kind of bug."),
                ("release", "mine", "A release."),
            ]
        );
        let guards: Vec<(&str, &str, &str)> = rules
            .guards
            .iter()
            .map(|g| (g.name.as_str(), g.layer.as_str(), g.program[0].as_str()))
            .collect();
        assert_eq!(guards, [("no-force-push", "mine", "jj")]);
        let instructions: Vec<&str> = rules
            .instructions
            .iter()
            .map(|doc| doc.name.as_str())
            .collect();
        assert_eq!(instructions, ["05-first", "10-rules"]);
        assert_eq!(
            rules.router.as_ref().map(|doc| doc.layer.as_str()),
            Some("ceiba")
        );
        assert_eq!(rules.skills[0].layer, "ceiba");
        assert_eq!(rules.groups["test"], ["cargo test", "pytest", "just test"]);
        assert_eq!(rules.groups["lint"], ["just lint"]);
        assert_eq!(rules.code, ["*.rs", "*.py", "*.html"]);
        assert_eq!(rules.fallback_flow.as_deref(), Some("feature"));
        let dropped: Vec<String> = rules
            .dropped
            .iter()
            .map(|d| format!("{} {} {:?}", d.kind, d.name, d.how))
            .collect();
        assert_eq!(
            dropped,
            [
                "playbook prototype TurnedOff",
                "guard no-hard-reset TurnedOff",
                "playbook bug-fix Replaced",
                "guard no-force-push Replaced",
            ]
        );
        let warnings: Vec<&str> = rules.problems.iter().map(|p| p.message.as_str()).collect();
        assert_eq!(
            warnings,
            ["`[disable]` names the playbook `ghost`, which no earlier pack has"]
        );
    }

    #[test]
    fn explain_names_the_pack_of_every_rule() {
        let dir = tempfile::tempdir().expect("temp dir");
        let text = load(&two_packs(dir.path())).explain();
        for line in [
            "  1. ceiba 0.1.0  ",
            "Router: ceiba",
            "Instructions: 05-first (mine), 10-rules (ceiba)",
            "Playbooks: bug-fix (mine), release (mine)",
            "Guards: no-force-push (mine, 1 row)",
            "Command group test: cargo test, pytest, just test",
            "Fallback flow: feature",
            "  playbook prototype (ceiba): turned off by mine",
            "  guard no-force-push (ceiba): replaced by mine",
        ] {
            assert!(text.contains(line), "missing `{line}` in\n{text}");
        }
    }

    #[test]
    fn two_packs_with_one_name_are_an_error() {
        let dir = tempfile::tempdir().expect("temp dir");
        write(&dir.path().join("a"), "pack.toml", "name = \"same\"\n");
        write(&dir.path().join("b"), "pack.toml", "name = \"same\"\n");
        let rules = load(&[dir.path().join("a"), dir.path().join("b")]);
        assert_eq!(rules.problems.len(), 1);
        assert!(rules.problems[0]
            .message
            .contains("two packs are named `same`"));
    }
}
