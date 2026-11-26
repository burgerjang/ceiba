//! The folder tree of the new-session form. It reads a folder only when the user opens it, one level at a time, and shows a few rows of each folder, so the whole tree is never read or drawn.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// How many folders of one folder the tree shows; the rest fold into one row.
pub const SHOWN: usize = 8;
/// How many folders where sessions started the picker shows above the tree.
pub const RECENT: usize = 5;
/// How many rows `PageUp` and `PageDown` move.
const PAGE: usize = 10;
/// Folders the tree never shows, besides the ones whose name starts with a dot.
const SKIPPED: [&str; 2] = ["node_modules", "target"];

/// One folder inside an open folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub path: PathBuf,
    /// The git branch of the folder. It is read when the row is first shown, and stays `None` for a folder that is no repository.
    pub branch: Option<String>,
    checked: bool,
}

/// What reading one folder gave.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Level {
    pub entries: Vec<Entry>,
    pub error: Option<String>,
}

/// Reads the folders of `dir`, one level, in name order. Dot folders, `node_modules` and `target` are left out; a link counts when it leads to a folder.
pub fn read_level(dir: &Path) -> Level {
    let read = match std::fs::read_dir(dir) {
        Ok(read) => read,
        Err(error) => {
            return Level {
                entries: Vec::new(),
                error: Some(error.to_string()),
            }
        }
    };
    let mut entries: Vec<Entry> = read
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || SKIPPED.contains(&name.as_str()) {
                return None;
            }
            let folder = match entry.file_type() {
                Ok(kind) if kind.is_dir() => true,
                Ok(kind) if kind.is_symlink() => entry.path().is_dir(),
                _ => false,
            };
            folder.then(|| Entry {
                name,
                path: entry.path(),
                branch: None,
                checked: false,
            })
        })
        .collect();
    entries.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.name.cmp(&b.name))
    });
    Level {
        entries,
        error: None,
    }
}

/// The branch that the git repository at `dir` has checked out: `detached` for a commit, `None` when `dir` is no repository. A worktree, whose `.git` is a file, counts too.
pub fn branch_of(dir: &Path) -> Option<String> {
    let git = dir.join(".git");
    let meta = std::fs::metadata(&git).ok()?;
    let head_dir = if meta.is_dir() {
        git
    } else {
        let text = std::fs::read_to_string(&git).ok()?;
        let target = PathBuf::from(text.trim().strip_prefix("gitdir:")?.trim());
        if target.is_absolute() {
            target
        } else {
            dir.join(target)
        }
    };
    let head = std::fs::read_to_string(head_dir.join("HEAD")).ok()?;
    Some(match head.trim().strip_prefix("ref: refs/heads/") {
        Some(branch) => branch.to_string(),
        None => "detached".to_string(),
    })
}

/// A folder where sessions started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recent {
    pub path: PathBuf,
    pub sessions: usize,
    pub last: Option<DateTime<Utc>>,
}

/// The folders where sessions started, newest first, at most `RECENT`. `starts` gives the folder of each session and when it was last used; a folder that is gone is left out.
pub fn recent(starts: impl IntoIterator<Item = (PathBuf, Option<DateTime<Utc>>)>) -> Vec<Recent> {
    let mut by: HashMap<PathBuf, (usize, Option<DateTime<Utc>>)> = HashMap::new();
    for (path, last) in starts {
        if path.as_os_str().is_empty() {
            continue;
        }
        let seen = by.entry(path).or_default();
        seen.0 += 1;
        seen.1 = seen.1.max(last);
    }
    let mut all: Vec<Recent> = by
        .into_iter()
        .map(|(path, (sessions, last))| Recent {
            path,
            sessions,
            last,
        })
        .collect();
    all.sort_by(|a, b| b.last.cmp(&a.last).then_with(|| a.path.cmp(&b.path)));
    all.into_iter()
        .filter(|found| found.path.is_dir())
        .take(RECENT)
        .collect()
}

/// One row of the picker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Row {
    /// The heading over the recent folders.
    Heading,
    Recent(usize),
    Gap,
    /// The folder the tree starts from.
    Root,
    Folder {
        path: PathBuf,
        name: String,
        /// The tree lines in front of the name, such as `│  ├─ `.
        guide: String,
        open: bool,
        branch: Option<String>,
    },
    /// The folders of `parent` that the tree does not show.
    More {
        parent: PathBuf,
        guide: String,
        hidden: usize,
        filtered: bool,
    },
    /// A line that cannot be chosen: why a folder could not be read, or that it has no folder to show.
    Note {
        guide: String,
        text: String,
    },
}

impl Row {
    fn selectable(&self) -> bool {
        !matches!(self, Row::Heading | Row::Gap | Row::Note { .. })
    }
}

/// What a key in the picker asks the screen to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Picked {
    /// Start the session in this folder.
    Folder(PathBuf),
    /// Make this folder the folder that new sessions start in.
    Home(PathBuf),
    /// Back to the form, with nothing picked.
    Back,
}

/// The folder tree and the cursor in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Picker {
    /// The folder the tree starts from.
    pub root: PathBuf,
    /// The folder that new sessions start in; the tree marks it.
    pub home: PathBuf,
    pub recent: Vec<Recent>,
    /// Every folder that is open, and what reading it gave.
    open: BTreeMap<PathBuf, Level>,
    /// The index of the row under the cursor.
    pub cursor: usize,
    /// The folder whose folders are filtered, and the text typed after `/`.
    pub filter: Option<(PathBuf, String)>,
    /// True while typed keys go to the filter.
    pub typing: bool,
}

impl Picker {
    /// A tree that starts from `root` with only `root` open, and the cursor on `focus` when the tree can show it. The folders between `root` and `focus` are opened for that.
    pub fn new(root: PathBuf, home: PathBuf, recent: Vec<Recent>, focus: &Path) -> Picker {
        let mut picker = Picker {
            root: root.clone(),
            home,
            recent,
            open: BTreeMap::new(),
            cursor: 0,
            filter: None,
            typing: false,
        };
        picker.open_folder(&root);
        let parts: Vec<PathBuf> = focus
            .strip_prefix(&root)
            .map(|inside| {
                inside
                    .components()
                    .map(|part| PathBuf::from(part.as_os_str()))
                    .collect()
            })
            .unwrap_or_default();
        let mut at = root;
        for part in parts.iter().take(parts.len().saturating_sub(1)) {
            at = at.join(part);
            picker.open_folder(&at);
        }
        picker.cursor = picker.row_of(focus).unwrap_or_else(|| picker.root_row());
        picker.settle();
        picker
    }

    /// The rows the picker shows, top to bottom: the recent folders, then the tree.
    pub fn rows(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        if !self.recent.is_empty() {
            rows.push(Row::Heading);
            rows.extend((0..self.recent.len()).map(Row::Recent));
            rows.push(Row::Gap);
        }
        rows.push(Row::Root);
        self.walk(&self.root, "", &mut rows);
        rows
    }

    fn walk(&self, folder: &Path, prefix: &str, rows: &mut Vec<Row>) {
        let Some(level) = self.open.get(folder) else {
            return;
        };
        let end = format!("{prefix}└─ ");
        if let Some(error) = &level.error {
            rows.push(Row::Note {
                guide: end,
                text: format!("cannot read it: {error}"),
            });
            return;
        }
        let typed = self
            .filter
            .as_ref()
            .filter(|(at, text)| at == folder && !text.is_empty())
            .map(|(_, text)| text.to_lowercase());
        let matching: Vec<&Entry> = level
            .entries
            .iter()
            .filter(|entry| {
                typed
                    .as_ref()
                    .is_none_or(|text| entry.name.to_lowercase().contains(text.as_str()))
            })
            .collect();
        if matching.is_empty() {
            rows.push(Row::Note {
                guide: end,
                text: match &typed {
                    Some(text) => format!("no folder matches `{text}`"),
                    None => "no folders".to_string(),
                },
            });
            return;
        }
        let shown = matching.len().min(SHOWN);
        let hidden = matching.len() - shown;
        for (index, entry) in matching.iter().take(shown).enumerate() {
            let last = index + 1 == shown && hidden == 0;
            let open = self.open.contains_key(&entry.path);
            rows.push(Row::Folder {
                path: entry.path.clone(),
                name: entry.name.clone(),
                guide: format!("{prefix}{}", if last { "└─ " } else { "├─ " }),
                open,
                branch: entry.branch.clone(),
            });
            if open {
                let deeper = format!("{prefix}{}", if last { "   " } else { "│  " });
                self.walk(&entry.path, &deeper, rows);
            }
        }
        if hidden > 0 {
            rows.push(Row::More {
                parent: folder.to_path_buf(),
                guide: end,
                hidden,
                filtered: typed.is_some(),
            });
        }
    }

    /// Applies one key; returns what the screen must do, if anything.
    pub fn key(&mut self, key: KeyEvent) -> Option<Picked> {
        if self.typing {
            let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
            match key.code {
                KeyCode::Esc => {
                    self.filter = None;
                    self.typing = false;
                }
                KeyCode::Enter => return self.choose(),
                KeyCode::Up => self.step(false, 1),
                KeyCode::Down => self.step(true, 1),
                KeyCode::Backspace => {
                    if let Some((_, text)) = &mut self.filter {
                        text.pop();
                    }
                    self.jump_to_first_match();
                }
                KeyCode::Char(c) if !ctrl => {
                    if let Some((_, text)) = &mut self.filter {
                        text.push(c);
                    }
                    self.jump_to_first_match();
                }
                _ => {
                    self.typing = false;
                    return self.key(key);
                }
            }
            self.settle();
            return None;
        }
        let key = super::keys::shortcut(key);
        match key.code {
            KeyCode::Esc => {
                if self.filter.take().is_none() {
                    return Some(Picked::Back);
                }
            }
            KeyCode::Up | KeyCode::Char('k') => self.step(false, 1),
            KeyCode::Down | KeyCode::Char('j') => self.step(true, 1),
            KeyCode::PageUp => self.step(false, PAGE),
            KeyCode::PageDown => self.step(true, PAGE),
            KeyCode::Right | KeyCode::Char('l') => self.open_or_enter(),
            KeyCode::Left => self.close_or_up(),
            KeyCode::Enter => return self.choose(),
            KeyCode::Char('/') => self.start_filter(),
            KeyCode::Char('~') => return self.under_cursor().map(Picked::Home),
            _ => {}
        }
        self.settle();
        None
    }

    /// The folder of the row under the cursor, if the row is a folder.
    fn under_cursor(&self) -> Option<PathBuf> {
        match self.rows().get(self.cursor)? {
            Row::Recent(index) => self.recent.get(*index).map(|found| found.path.clone()),
            Row::Root => Some(self.root.clone()),
            Row::Folder { path, .. } => Some(path.clone()),
            _ => None,
        }
    }

    fn choose(&mut self) -> Option<Picked> {
        if let Some(Row::More { .. }) = self.rows().get(self.cursor) {
            self.start_filter();
            return None;
        }
        self.under_cursor().map(Picked::Folder)
    }

    fn open_folder(&mut self, folder: &Path) {
        if !self.open.contains_key(folder) {
            self.open.insert(folder.to_path_buf(), read_level(folder));
        }
    }

    /// Closes `folder` and every folder open under it; a filter inside it goes too.
    fn close_folder(&mut self, folder: &Path) {
        self.open.retain(|path, _| !path.starts_with(folder));
        if self
            .filter
            .as_ref()
            .is_some_and(|(at, _)| at.starts_with(folder))
        {
            self.filter = None;
        }
    }

    fn open_or_enter(&mut self) {
        match self.rows().get(self.cursor).cloned() {
            Some(Row::Folder {
                path, open: false, ..
            }) => self.open_folder(&path),
            Some(Row::Folder { open: true, .. }) | Some(Row::Root) => self.step(true, 1),
            Some(Row::More { .. }) => self.start_filter(),
            _ => {}
        }
    }

    fn close_or_up(&mut self) {
        match self.rows().get(self.cursor).cloned() {
            Some(Row::Folder {
                path, open: true, ..
            }) => self.close_folder(&path),
            Some(Row::Folder { path, .. }) => {
                if let Some(parent) = path.parent() {
                    self.cursor = self.row_of(parent).unwrap_or_else(|| self.root_row());
                }
            }
            Some(Row::More { parent, .. }) => {
                self.cursor = self.row_of(&parent).unwrap_or_else(|| self.root_row());
            }
            Some(Row::Root) => {
                if let Some(parent) = self.root.parent().map(Path::to_path_buf) {
                    self.root = parent.clone();
                    self.open_folder(&parent);
                    self.cursor = self.root_row();
                }
            }
            _ => {}
        }
    }

    /// Starts typing a filter for the folders of the folder that holds the row under the cursor.
    fn start_filter(&mut self) {
        let folder = match self.rows().get(self.cursor) {
            Some(Row::Folder { path, .. }) => path.parent().map(Path::to_path_buf),
            Some(Row::More { parent, .. }) => Some(parent.clone()),
            Some(Row::Root) => Some(self.root.clone()),
            _ => None,
        };
        if let Some(folder) = folder {
            self.filter = Some((folder, String::new()));
            self.typing = true;
        }
    }

    /// Puts the cursor on the first folder the filter shows.
    fn jump_to_first_match(&mut self) {
        let Some((folder, _)) = self.filter.clone() else {
            return;
        };
        if let Some(index) = self.rows().iter().position(|row| match row {
            Row::Folder { path, .. } => path.parent() == Some(folder.as_path()),
            _ => false,
        }) {
            self.cursor = index;
        }
    }

    /// Moves the cursor `count` selectable rows down or up.
    fn step(&mut self, down: bool, count: usize) {
        let rows = self.rows();
        for _ in 0..count {
            let next = if down {
                (self.cursor + 1..rows.len()).find(|&index| rows[index].selectable())
            } else {
                (0..self.cursor)
                    .rev()
                    .find(|&index| rows[index].selectable())
            };
            match next {
                Some(index) => self.cursor = index,
                None => break,
            }
        }
    }

    fn row_of(&self, folder: &Path) -> Option<usize> {
        if folder == self.root {
            return Some(self.root_row());
        }
        self.rows()
            .iter()
            .position(|row| matches!(row, Row::Folder { path, .. } if path == folder))
    }

    fn root_row(&self) -> usize {
        self.rows()
            .iter()
            .position(|row| *row == Row::Root)
            .unwrap_or(0)
    }

    /// Keeps the cursor on a row that can be chosen, and reads the branch of each folder row shown for the first time.
    fn settle(&mut self) {
        let rows = self.rows();
        if self.cursor >= rows.len() || !rows[self.cursor].selectable() {
            self.cursor = (0..rows.len().min(self.cursor + 1))
                .rev()
                .find(|&index| rows[index].selectable())
                .unwrap_or_else(|| self.root_row());
        }
        for row in rows {
            let Row::Folder { path, .. } = row else {
                continue;
            };
            let Some(entry) = path.parent().and_then(|parent| {
                self.open
                    .get_mut(parent)
                    .and_then(|level| level.entries.iter_mut().find(|entry| entry.path == path))
            }) else {
                continue;
            };
            if !entry.checked {
                entry.branch = branch_of(&path);
                entry.checked = true;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path().canonicalize().expect("a real path");
        for folder in [
            "work/shop/api",
            "work/shop/web",
            "work/infra",
            "side",
            ".cache/x",
            "node_modules/x",
            "target/debug",
            "Documents",
        ] {
            std::fs::create_dir_all(root.join(folder)).expect("folder");
        }
        std::fs::write(root.join("notes.md"), "a file is no folder\n").expect("file");
        (dir, root)
    }

    fn press(picker: &mut Picker, code: KeyCode) -> Option<Picked> {
        picker.key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn names(picker: &Picker) -> Vec<String> {
        picker
            .rows()
            .iter()
            .filter_map(|row| match row {
                Row::Folder { name, guide, .. } => Some(format!("{guide}{name}")),
                Row::More { guide, hidden, .. } => Some(format!("{guide}… {hidden} more")),
                Row::Note { guide, text } => Some(format!("{guide}{text}")),
                _ => None,
            })
            .collect()
    }

    fn under(picker: &Picker) -> Option<PathBuf> {
        picker.under_cursor()
    }

    #[test]
    fn a_folder_shows_its_folders_without_dot_folders_node_modules_target_or_files() {
        let (_dir, root) = tree();
        let level = read_level(&root);
        let shown: Vec<&str> = level
            .entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect();
        assert_eq!(shown, ["Documents", "side", "work"]);
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("work/shop"), root.join("shop-link"))
                .expect("link");
            let linked = read_level(&root);
            assert!(linked.entries.iter().any(|entry| entry.name == "shop-link"));
        }
        let gone = read_level(&root.join("no-such-folder"));
        assert!(gone.entries.is_empty() && gone.error.is_some());
    }

    #[test]
    fn the_tree_opens_one_folder_at_a_time_and_enter_picks_the_folder_under_the_cursor() {
        let (_dir, root) = tree();
        let mut picker = Picker::new(root.clone(), root.clone(), Vec::new(), &root);
        assert_eq!(names(&picker), ["├─ Documents", "├─ side", "└─ work"]);
        assert_eq!(
            under(&picker),
            Some(root.clone()),
            "the cursor starts on the first row"
        );
        for _ in 0..3 {
            press(&mut picker, KeyCode::Down);
        }
        assert_eq!(under(&picker), Some(root.join("work")));
        press(&mut picker, KeyCode::Right);
        assert_eq!(
            names(&picker),
            [
                "├─ Documents",
                "├─ side",
                "└─ work",
                "   ├─ infra",
                "   └─ shop"
            ]
        );
        press(&mut picker, KeyCode::Right);
        assert_eq!(under(&picker), Some(root.join("work/infra")));
        press(&mut picker, KeyCode::Down);
        press(&mut picker, KeyCode::Right);
        assert!(names(&picker).contains(&"      ├─ api".to_string()));
        press(&mut picker, KeyCode::Left);
        assert!(!names(&picker).contains(&"      ├─ api".to_string()));
        press(&mut picker, KeyCode::Left);
        assert_eq!(
            under(&picker),
            Some(root.join("work")),
            "← goes to the parent"
        );
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            Some(Picked::Folder(root.join("work")))
        );
        assert_eq!(press(&mut picker, KeyCode::Esc), Some(Picked::Back));
    }

    #[test]
    fn a_folder_with_many_folders_shows_eight_and_a_filter_finds_the_rest() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path().canonicalize().expect("a real path");
        for index in 1..=12 {
            std::fs::create_dir_all(root.join(format!("f{index:02}"))).expect("folder");
        }
        let mut picker = Picker::new(root.clone(), root.clone(), Vec::new(), &root);
        let shown = names(&picker);
        assert_eq!(shown.len(), SHOWN + 1, "{shown:?}");
        assert_eq!(shown.last().map(String::as_str), Some("└─ … 4 more"));
        press(&mut picker, KeyCode::Char('/'));
        assert!(picker.typing);
        press(&mut picker, KeyCode::Char('1'));
        assert_eq!(
            names(&picker),
            ["├─ f01", "├─ f10", "├─ f11", "└─ f12"],
            "the filter finds the folders that did not show"
        );
        assert_eq!(under(&picker), Some(root.join("f01")));
        press(&mut picker, KeyCode::Char('2'));
        assert_eq!(names(&picker), ["└─ f12"]);
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            Some(Picked::Folder(root.join("f12")))
        );
        press(&mut picker, KeyCode::Char('x'));
        assert_eq!(names(&picker), ["└─ no folder matches `12x`"]);
        press(&mut picker, KeyCode::Esc);
        assert_eq!(picker.filter, None);
        assert_eq!(names(&picker).len(), SHOWN + 1);
    }

    #[test]
    fn left_on_the_first_row_goes_up_and_keeps_the_folder_it_came_from_open() {
        let (_dir, root) = tree();
        let work = root.join("work");
        let mut picker = Picker::new(work.clone(), work.clone(), Vec::new(), &work);
        assert_eq!(names(&picker), ["├─ infra", "└─ shop"]);
        press(&mut picker, KeyCode::Left);
        assert_eq!(picker.root, root);
        assert_eq!(under(&picker), Some(root.clone()));
        assert_eq!(
            names(&picker),
            [
                "├─ Documents",
                "├─ side",
                "└─ work",
                "   ├─ infra",
                "   └─ shop"
            ]
        );
    }

    #[test]
    fn the_tree_opens_the_way_to_the_folder_picked_before() {
        let (_dir, root) = tree();
        let api = root.join("work/shop/api");
        let picker = Picker::new(root.clone(), root.clone(), Vec::new(), &api);
        assert_eq!(under(&picker), Some(api));
        assert!(names(&picker).contains(&"      ├─ api".to_string()));
        let outside = Picker::new(
            root.join("side"),
            root.clone(),
            Vec::new(),
            &root.join("work"),
        );
        assert_eq!(under(&outside), Some(root.join("side")));
    }

    #[test]
    fn a_repository_shows_its_branch_and_a_worktree_too() {
        let (_dir, root) = tree();
        let shop = root.join("work/shop");
        std::fs::create_dir_all(shop.join(".git")).expect("git folder");
        std::fs::write(shop.join(".git/HEAD"), "ref: refs/heads/main\n").expect("head");
        let infra = root.join("work/infra");
        let gitdir = root.join("gitdirs/infra");
        std::fs::create_dir_all(&gitdir).expect("gitdir");
        std::fs::write(gitdir.join("HEAD"), "0123456789abcdef\n").expect("head");
        std::fs::write(
            infra.join(".git"),
            format!("gitdir: {}\n", gitdir.display()),
        )
        .expect("worktree file");
        assert_eq!(branch_of(&shop).as_deref(), Some("main"));
        assert_eq!(branch_of(&infra).as_deref(), Some("detached"));
        assert_eq!(branch_of(&root.join("side")), None);
        let mut picker = Picker::new(root.clone(), root.clone(), Vec::new(), &shop);
        let branches: Vec<(String, Option<String>)> = picker
            .rows()
            .into_iter()
            .filter_map(|row| match row {
                Row::Folder { name, branch, .. } => Some((name, branch)),
                _ => None,
            })
            .collect();
        assert!(branches.contains(&("shop".to_string(), Some("main".to_string()))));
        assert!(branches.contains(&("infra".to_string(), Some("detached".to_string()))));
        assert_eq!(
            press(&mut picker, KeyCode::Char('~')),
            Some(Picked::Home(shop)),
            "~ makes the folder under the cursor the home"
        );
    }

    #[test]
    fn the_recent_folders_are_the_newest_folders_where_sessions_started() {
        let (_dir, root) = tree();
        let at = |minutes: i64| Some(Utc::now() - chrono::Duration::minutes(minutes));
        let found = recent([
            (root.join("work"), at(30)),
            (root.join("work"), at(5)),
            (root.join("side"), at(10)),
            (root.join("gone"), at(1)),
            (PathBuf::new(), at(0)),
            (root.join("Documents"), None),
        ]);
        let shown: Vec<(PathBuf, usize)> = found
            .iter()
            .map(|folder| (folder.path.clone(), folder.sessions))
            .collect();
        assert_eq!(
            shown,
            [
                (root.join("work"), 2),
                (root.join("side"), 1),
                (root.join("Documents"), 1)
            ]
        );
        let many = recent((0..9).map(|index| {
            let folder = root.join(format!("r{index}"));
            std::fs::create_dir_all(&folder).expect("folder");
            (folder, at(index))
        }));
        assert_eq!(many.len(), RECENT);
        let mut picker = Picker::new(root.clone(), root.clone(), found, &root);
        assert_eq!(
            under(&picker),
            Some(root.clone()),
            "the cursor starts in the tree"
        );
        press(&mut picker, KeyCode::Up);
        assert_eq!(under(&picker), Some(root.join("Documents")));
        press(&mut picker, KeyCode::PageUp);
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            Some(Picked::Folder(root.join("work")))
        );
    }
}
