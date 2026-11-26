//! Builds the text every session gets at its start: the router, the playbook list, the skill list and the instructions.

use std::path::{Path, PathBuf};

use crate::layers::Rules;

/// The size the session text must stay under; a CLI moves a longer hook output to a file.
pub const TOKEN_LIMIT: usize = 2000;
const PLAYBOOK_MARK: &str = "{{playbooks}}";
/// Where the router names the pack folder; with it, the lists name files by their path inside that folder.
const PACK_MARK: &str = "{{pack}}";
const SKILL_MARK: &str = "{{skills}}";
const PLAYBOOK_HEADING: &str =
    "## Playbooks\n\nBefore you start a task, find the line that matches it. Read that file and follow it.\n";
const SKILL_HEADING: &str = "## Skills\n\nRead a skill file when a playbook names the skill.\n";

/// Where the playbook `name` lies inside the snapshot folder `base`.
pub fn playbook_path(base: &Path, name: &str) -> PathBuf {
    base.join("playbooks").join(format!("{name}.md"))
}

/// Where the `SKILL.md` of the skill `name` lies inside the snapshot folder `base`.
pub fn skill_path(base: &Path, name: &str) -> PathBuf {
    base.join("skills").join(name).join("SKILL.md")
}

/// An estimate of the tokens of `text`: one token for every four bytes.
pub fn tokens(text: &str) -> usize {
    text.len().div_ceil(4)
}

fn sentence(text: &str) -> String {
    let text = text.trim();
    if text.is_empty() || text.ends_with(['.', '!', '?']) {
        text.to_string()
    } else {
        format!("{text}.")
    }
}

fn place(text: String, mark: &str, heading: &str, lines: &[String]) -> String {
    let list = lines.join("\n");
    if text.contains(mark) {
        return text.replace(mark, &list);
    }
    if lines.is_empty() {
        return text;
    }
    format!("{text}\n\n{heading}\n{list}")
        .trim_start()
        .to_string()
}

/// The session text for the snapshot folder `base`; a mark in the router sets where a list goes.
pub fn render(rules: &Rules, base: &Path) -> String {
    let router = rules
        .router
        .as_ref()
        .map(|doc| doc.text.trim().to_string())
        .unwrap_or_default();
    let named = router.contains(PACK_MARK);
    let shown = |path: PathBuf| match path.strip_prefix(base) {
        Ok(inside) if named => inside.display().to_string(),
        _ => path.display().to_string(),
    };
    let playbooks: Vec<String> = rules
        .playbooks
        .iter()
        .map(|playbook| {
            let path = shown(playbook_path(base, &playbook.name));
            format!("- {} Read `{path}`", sentence(&playbook.when))
        })
        .collect();
    let skills: Vec<String> = rules
        .skills
        .iter()
        .map(|skill| {
            let path = shown(skill_path(base, &skill.name));
            let about = sentence(&skill.description);
            let gap = if about.is_empty() { "" } else { " " };
            format!("- `{}`: {about}{gap}Read `{path}`", skill.name)
        })
        .collect();
    let router = router.replace(PACK_MARK, &format!("{}/", base.display()));
    let mut text = place(router, PLAYBOOK_MARK, PLAYBOOK_HEADING, &playbooks);
    text = place(text, SKILL_MARK, SKILL_HEADING, &skills);
    for doc in &rules.instructions {
        text.push_str("\n\n");
        text.push_str(doc.text.trim());
    }
    text.push('\n');
    text.trim_start().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pack::{Doc, Playbook, Skill};

    fn doc(name: &str, text: &str) -> Doc {
        Doc {
            name: name.to_string(),
            path: PathBuf::new(),
            text: text.to_string(),
            layer: "ceiba".to_string(),
        }
    }

    fn rules(router: &str) -> Rules {
        Rules {
            router: Some(doc("router", router)),
            instructions: vec![doc("10-rules", "Do not guess.\n")],
            playbooks: vec![Playbook {
                name: "bug-fix".to_string(),
                when: "The user reports wrong behaviour".to_string(),
                flow: None,
                path: PathBuf::new(),
                text: String::new(),
                layer: "ceiba".to_string(),
            }],
            skills: vec![Skill {
                name: "verify".to_string(),
                description: "Prove that a change works.".to_string(),
                dir: PathBuf::new(),
                layer: "ceiba".to_string(),
            }],
            ..Rules::default()
        }
    }

    #[test]
    fn the_lists_follow_the_router_and_the_instructions_come_last() {
        let text = render(
            &rules("# How to work\n\nPick a playbook.\n"),
            Path::new("/snap"),
        );
        assert_eq!(
            text,
            "# How to work\n\nPick a playbook.\n\n## Playbooks\n\nBefore you start a task, find the line that matches it. Read that file and follow it.\n\n- The user reports wrong behaviour. Read `/snap/playbooks/bug-fix.md`\n\n## Skills\n\nRead a skill file when a playbook names the skill.\n\n- `verify`: Prove that a change works. Read `/snap/skills/verify/SKILL.md`\n\nDo not guess.\n"
        );
    }

    #[test]
    fn a_mark_in_the_router_sets_where_a_list_goes() {
        let router = "# Mine\n\nTasks:\n{{playbooks}}\n\nHelpers:\n{{skills}}\n\nEnd.\n";
        let text = render(&rules(router), Path::new("/snap"));
        assert_eq!(
            text,
            "# Mine\n\nTasks:\n- The user reports wrong behaviour. Read `/snap/playbooks/bug-fix.md`\n\nHelpers:\n- `verify`: Prove that a change works. Read `/snap/skills/verify/SKILL.md`\n\nEnd.\n\nDo not guess.\n"
        );
        assert!(!text.contains("## Playbooks"));
    }

    #[test]
    fn a_router_that_names_the_pack_folder_gets_lists_with_paths_inside_it() {
        let router = "Pack: `{{pack}}`\n\n{{playbooks}}\n\n{{skills}}\n";
        let text = render(&rules(router), Path::new("/snap"));
        assert_eq!(
            text,
            "Pack: `/snap/`\n\n- The user reports wrong behaviour. Read `playbooks/bug-fix.md`\n\n- `verify`: Prove that a change works. Read `skills/verify/SKILL.md`\n\nDo not guess.\n"
        );
    }

    #[test]
    fn rules_without_a_router_still_list_the_playbooks() {
        let mut rules = rules("");
        rules.router = None;
        rules.skills.clear();
        rules.instructions.clear();
        let text = render(&rules, Path::new("/snap"));
        assert!(text.starts_with("## Playbooks\n"), "{text}");
        assert!(!text.contains("## Skills"));
        assert_eq!(tokens("12345678"), 2);
        assert_eq!(tokens("123456789"), 3);
    }
}
