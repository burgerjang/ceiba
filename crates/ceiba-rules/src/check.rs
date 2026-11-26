//! Finds what is wrong in merged rules before a session gets them.

use std::path::Path;

use regex::Regex;

use crate::layers::Rules;
use crate::pack::{Level, Problem};
use crate::router;

const NOMINAL_BASE: &str = "/home/user/.ceiba/cache/rules/0123456789abcdef";
const MENTION: &str = r"\b(?:playbooks/([A-Za-z0-9_.-]+?)\.md|skills/([A-Za-z0-9_-]+))";

fn file_name(path: &Path, folder: &str) -> String {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    format!("{folder}/{name}")
}

/// The playbooks and skills that `text` points to and that the merged rules do not have.
fn missing_mentions(rules: &Rules, text: &str) -> Vec<String> {
    let Ok(mention) = Regex::new(MENTION) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for found in mention.captures_iter(text) {
        let missing = match (found.get(1), found.get(2)) {
            (Some(name), _) => {
                let known = rules.playbooks.iter().any(|p| p.name == name.as_str());
                (!known).then(|| format!("playbooks/{}.md", name.as_str()))
            }
            (None, Some(name)) => {
                let known = rules.skills.iter().any(|s| s.name == name.as_str());
                (!known).then(|| format!("skills/{}", name.as_str()))
            }
            (None, None) => None,
        };
        if let Some(missing) = missing.filter(|missing| !out.contains(missing)) {
            out.push(missing);
        }
    }
    out
}

/// Every problem of the merged rules: the ones found while reading, then the ones between files.
pub fn check(rules: &Rules) -> Vec<Problem> {
    let mut out = rules.problems.clone();
    let mut add = |level: Level, layer: &str, file: String, message: String| {
        out.push(Problem {
            level,
            layer: layer.to_string(),
            file,
            message,
        });
    };
    if rules.layers.is_empty() {
        add(
            Level::Error,
            "",
            String::new(),
            "no pack was read".to_string(),
        );
    }
    match &rules.router {
        None => add(
            Level::Error,
            "",
            "router.md".to_string(),
            "no pack has a `router.md`; a session would start without instructions".to_string(),
        ),
        Some(doc) => {
            for missing in missing_mentions(rules, &doc.text) {
                add(
                    Level::Error,
                    &doc.layer,
                    "router.md".to_string(),
                    format!("the text points to `{missing}`, which no pack has"),
                );
            }
        }
    }
    for doc in &rules.instructions {
        for missing in missing_mentions(rules, &doc.text) {
            add(
                Level::Error,
                &doc.layer,
                file_name(&doc.path, "instructions"),
                format!("the text points to `{missing}`, which no pack has"),
            );
        }
    }
    for playbook in &rules.playbooks {
        let file = file_name(&playbook.path, "playbooks");
        if let Some(flow) = &playbook.flow {
            if !rules.flows.iter().any(|known| known.name == *flow) {
                add(
                    Level::Error,
                    &playbook.layer,
                    file.clone(),
                    format!("`flow: {flow}` names a flow that no pack has"),
                );
            }
        }
        for missing in missing_mentions(rules, &playbook.text) {
            add(
                Level::Warning,
                &playbook.layer,
                file.clone(),
                format!("the text points to `{missing}`, which no pack has"),
            );
        }
    }
    for proof in &rules.proofs {
        let file = "flows/_commands.toml".to_string();
        if !rules.groups.contains_key(&proof.group) {
            let text = format!(
                "a `[[proof]]` row asks for the command group `{}`, which no `_commands.toml` has",
                proof.group
            );
            add(Level::Error, "", file.clone(), text);
        }
        if proof.paths.is_empty() {
            let text = format!(
                "the `[[proof]]` row of the group `{}` names no path",
                proof.group
            );
            add(Level::Error, "", file, text);
        }
    }
    for flow in &rules.flows {
        let file = format!("flows/{}.toml", flow.name);
        for stage in &flow.stages {
            for group in stage.evidence.iter().filter_map(|want| want.group.as_ref()) {
                if !rules.groups.contains_key(group) {
                    add(
                        Level::Error,
                        &flow.layer,
                        file.clone(),
                        format!(
                            "stage `{}` asks for the command group `{group}`, which no `_commands.toml` has",
                            stage.name
                        ),
                    );
                }
            }
        }
        let used = rules
            .playbooks
            .iter()
            .any(|p| p.flow.as_ref() == Some(&flow.name))
            || rules.fallback_flow.as_ref() == Some(&flow.name);
        if !used {
            add(
                Level::Warning,
                &flow.layer,
                file,
                "no playbook names this flow, so no session turns it on".to_string(),
            );
        }
    }
    if let Some(flow) = &rules.fallback_flow {
        if !rules.flows.iter().any(|known| known.name == *flow) {
            add(
                Level::Error,
                "",
                "pack.toml".to_string(),
                format!("`fallback_flow = \"{flow}\"` names a flow that no pack has"),
            );
        }
    }
    let size = router::tokens(&router::render(rules, Path::new(NOMINAL_BASE)));
    if size > router::TOKEN_LIMIT {
        add(
            Level::Error,
            "",
            "router.md".to_string(),
            format!(
                "the session text is about {size} tokens and the limit is {}; shorten the router, the instructions or the `when` lines",
                router::TOKEN_LIMIT
            ),
        );
    }
    out
}

/// Returns true when at least one problem is an error.
pub fn has_errors(problems: &[Problem]) -> bool {
    problems.iter().any(|problem| problem.level == Level::Error)
}

/// One line for each problem: the level, the pack, the file and the message.
pub fn report(problems: &[Problem]) -> String {
    problems
        .iter()
        .map(|problem| {
            let level = match problem.level {
                Level::Error => "error",
                Level::Warning => "warning",
            };
            let place: Vec<&str> = [problem.layer.as_str(), problem.file.as_str()]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect();
            if place.is_empty() {
                format!("{level}: {}", problem.message)
            } else {
                format!("{level}: {}: {}", place.join(" "), problem.message)
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layers::load;
    use std::fs;

    fn write(root: &Path, file: &str, text: &str) {
        let path = root.join(file);
        fs::create_dir_all(path.parent().expect("the file has a folder")).expect("folder");
        fs::write(path, text).expect("file");
    }

    const VERIFY: &str = "[[stage]]\nname = \"verify\"\nrequired = true\nevidence = [{ kind = \"command\", group = \"test\", result = \"passed\", after = \"last-edit\" }]\n";

    fn good(root: &Path) {
        write(root, "pack.toml", "name = \"ceiba\"\n");
        write(
            root,
            "router.md",
            "# Router\n\nUse `skills/verify` when `playbooks/bug-fix.md` says so.\n",
        );
        write(
            root,
            "playbooks/bug-fix.md",
            "---\nwhen: A bug.\nflow: bug-fix\n---\nSee skills/verify.\n",
        );
        write(
            root,
            "skills/verify/SKILL.md",
            "---\ndescription: Prove it.\n---\n",
        );
        write(root, "flows/bug-fix.toml", VERIFY);
        write(
            root,
            "flows/_commands.toml",
            "[group]\ntest = [\"cargo test\"]\n",
        );
    }

    #[test]
    fn rules_that_fit_together_have_no_problem() {
        let dir = tempfile::tempdir().expect("temp dir");
        good(dir.path());
        let problems = check(&load(&[dir.path().to_path_buf()]));
        assert_eq!(problems, Vec::<Problem>::new());
        assert!(!has_errors(&problems));
    }

    #[test]
    fn what_does_not_fit_together_is_found() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path();
        good(root);
        write(
            root,
            "pack.toml",
            "name = \"ceiba\"\nfallback_flow = \"ghost\"\n",
        );
        write(
            root,
            "router.md",
            "Read playbooks/ghost.md and skills/ghost first.\n",
        );
        write(root, "instructions/10-big.md", &"word ".repeat(2000));
        write(
            root,
            "playbooks/release.md",
            "---\nwhen: A release.\nflow: release\n---\nSee skills/changelog.\n",
        );
        write(root, "flows/lint.toml", &VERIFY.replace("test", "lint"));
        let problems = check(&load(&[root.to_path_buf()]));
        let text = report(&problems);
        for line in [
            "error: ceiba router.md: the text points to `playbooks/ghost.md`, which no pack has",
            "error: ceiba router.md: the text points to `skills/ghost`, which no pack has",
            "error: ceiba playbooks/release.md: `flow: release` names a flow that no pack has",
            "warning: ceiba playbooks/release.md: the text points to `skills/changelog`, which no pack has",
            "error: ceiba flows/lint.toml: stage `verify` asks for the command group `lint`, which no `_commands.toml` has",
            "warning: ceiba flows/lint.toml: no playbook names this flow, so no session turns it on",
            "error: pack.toml: `fallback_flow = \"ghost\"` names a flow that no pack has",
            "tokens and the limit is 2000",
        ] {
            assert!(text.contains(line), "missing `{line}` in\n{text}");
        }
        assert_eq!(problems.len(), 8, "{text}");
        assert!(has_errors(&problems));
    }

    #[test]
    fn rules_with_no_pack_and_no_router_are_errors() {
        let problems = check(&Rules::default());
        let text = report(&problems);
        assert!(text.contains("error: no pack was read"), "{text}");
        assert!(
            text.contains("error: router.md: no pack has a `router.md`"),
            "{text}"
        );
    }
}
