//! The folder tree of the new-session form. It reads a folder only when the user opens it, one level at a time; a filter searches every folder under one folder in a background thread.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Utc};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// How many folders that match a filter the picker shows; typing more narrows the rest.
pub const MATCHES: usize = 500;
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

/// What a background search of every folder under `root` found so far, as paths relative to `root`, shallow folders first.
#[derive(Debug, Default)]
struct Found {
    folders: Mutex<Vec<String>>,
    done: AtomicBool,
}

/// A search of every folder under one folder; the thread stops once no picker holds the search.
#[derive(Clone, Debug)]
struct Search {
    root: PathBuf,
    found: Arc<Found>,
}

impl PartialEq for Search {
    fn eq(&self, other: &Search) -> bool {
        Arc::ptr_eq(&self.found, &other.found)
    }
}

impl Eq for Search {}

impl Search {
    fn start(root: PathBuf) -> Search {
        let found = Arc::new(Found::default());
        let shared = Arc::clone(&found);
        let from = root.clone();
        std::thread::spawn(move || search(&from, &shared));
        Search { root, found }
    }

    fn done(&self) -> bool {
        self.found.done.load(Ordering::Acquire)
    }
}

/// Reads every folder under `root`, breadth first, with the folders `read_level` leaves out left out; a link to a folder is found but not entered.
fn search(root: &Path, found: &Arc<Found>) {
    let mut queue: VecDeque<(PathBuf, String)> =
        VecDeque::from([(root.to_path_buf(), String::new())]);
    while let Some((dir, rel)) = queue.pop_front() {
        if Arc::strong_count(found) == 1 {
            return;
        }
        let Ok(read) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut batch = Vec::new();
        for entry in read.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || SKIPPED.contains(&name.as_str()) {
                continue;
            }
            let (folder, enter) = match entry.file_type() {
                Ok(kind) if kind.is_dir() => (true, true),
                Ok(kind) if kind.is_symlink() => (entry.path().is_dir(), false),
                _ => (false, false),
            };
            if !folder {
                continue;
            }
            let path = if rel.is_empty() {
                name
            } else {
                format!("{rel}/{name}")
            };
            if enter {
                queue.push_back((entry.path(), path.clone()));
            }
            batch.push(path);
        }
        batch.sort_by_key(|path| path.to_lowercase());
        if let Ok(mut folders) = found.folders.lock() {
            folders.extend(batch);
        }
    }
    found.done.store(true, Ordering::Release);
}

/// True when the folder at `rel` matches the lowercase `text`: its name holds the text; a text with slashes must be in its path and end in its name.
fn matches(rel: &str, text: &str) -> bool {
    let rel = rel.to_lowercase();
    let name = rel.rsplit('/').next().unwrap_or_default();
    let last = text.rsplit('/').next().unwrap_or_default();
    name.contains(last) && rel.contains(text)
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
    /// A folder that the filter found under its folder; `name` is its path from that folder.
    Found {
        path: PathBuf,
        name: String,
        guide: String,
        branch: Option<String>,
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
    /// The search of the folder that the filter is for.
    search: Option<Search>,
    /// How many found folders the matches have looked at, and the found folders that match the filter.
    seen: usize,
    matched: Vec<String>,
    /// The branch of each found folder shown so far.
    branches: HashMap<PathBuf, Option<String>>,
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
            search: None,
            seen: 0,
            matched: Vec::new(),
            branches: HashMap::new(),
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
        if let Some((at, text)) = &self.filter {
            if at == folder && !text.is_empty() {
                self.walk_found(folder, prefix, &text.to_lowercase(), rows);
                return;
            }
        }
        if level.entries.is_empty() {
            rows.push(Row::Note {
                guide: end,
                text: "no folders".to_string(),
            });
            return;
        }
        for (index, entry) in level.entries.iter().enumerate() {
            let last = index + 1 == level.entries.len();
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
    }

    /// The rows of the folders that the filter `text` matches under `folder`, and a note while the search runs or when more match than it shows.
    fn walk_found(&self, folder: &Path, prefix: &str, text: &str, rows: &mut Vec<Row>) {
        let searching = self.search.as_ref().is_some_and(|search| !search.done());
        let shown = self.matched.len().min(MATCHES);
        let hidden = self.matched.len() - shown;
        let note = if searching {
            Some(format!("searching… {} folders read", self.seen))
        } else if hidden > 0 {
            Some(format!("… {hidden} more match · type more"))
        } else if shown == 0 {
            Some(format!("no folder matches `{text}`"))
        } else {
            None
        };
        for (index, rel) in self.matched.iter().take(shown).enumerate() {
            let last = index + 1 == shown && note.is_none();
            let path = folder.join(rel);
            rows.push(Row::Found {
                branch: self.branches.get(&path).cloned().flatten(),
                path,
                name: rel.clone(),
                guide: format!("{prefix}{}", if last { "└─ " } else { "├─ " }),
            });
        }
        if let Some(text) = note {
            rows.push(Row::Note {
                guide: format!("{prefix}└─ "),
                text,
            });
        }
    }

    /// Takes in what the search found since the last call; true when the rows changed.
    pub fn poll(&mut self) -> bool {
        let Some(search) = self.search.clone() else {
            return false;
        };
        let before = (self.seen, self.matched.len());
        let done = search.done();
        let text = match &self.filter {
            Some((at, text)) if *at == search.root && !text.is_empty() => text.to_lowercase(),
            _ => return false,
        };
        if let Ok(folders) = search.found.folders.lock() {
            self.matched.extend(
                folders[self.seen..]
                    .iter()
                    .filter(|rel| matches(rel, &text))
                    .cloned(),
            );
            self.seen = folders.len();
        }
        let first = before.1 == 0 && !self.matched.is_empty();
        if first {
            self.jump_to_first_match();
        }
        self.settle();
        (self.seen, self.matched.len()) != before || done
    }

    /// Matches the filter again from the first found folder, after the text changed.
    fn refilter(&mut self) {
        self.seen = 0;
        self.matched.clear();
        self.poll();
        self.jump_to_first_match();
    }

    /// Applies one key; returns what the screen must do, if anything.
    pub fn key(&mut self, key: KeyEvent) -> Option<Picked> {
        if self.typing {
            let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
            match key.code {
                KeyCode::Esc => {
                    self.end_filter();
                    self.typing = false;
                }
                KeyCode::Enter => return self.choose(),
                KeyCode::Right => {
                    self.typing = false;
                    self.open_or_enter();
                }
                KeyCode::Up => self.step(false, 1),
                KeyCode::Down => self.step(true, 1),
                KeyCode::Backspace => {
                    if let Some((_, text)) = &mut self.filter {
                        text.pop();
                    }
                    self.refilter();
                }
                KeyCode::Char(c) if !ctrl => {
                    if let Some((_, text)) = &mut self.filter {
                        text.push(c);
                    }
                    self.refilter();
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
                if self.filter.is_none() {
                    return Some(Picked::Back);
                }
                self.end_filter();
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
            Row::Folder { path, .. } | Row::Found { path, .. } => Some(path.clone()),
            _ => None,
        }
    }

    fn choose(&mut self) -> Option<Picked> {
        self.under_cursor().map(Picked::Folder)
    }

    /// Leaves the filter and opens the tree down to `found`, with the cursor on it.
    fn reveal(&mut self, found: &Path) {
        self.end_filter();
        let Ok(inside) = found.strip_prefix(&self.root).map(Path::to_path_buf) else {
            return;
        };
        let mut at = self.root.clone();
        for part in inside.parent().into_iter().flat_map(Path::components) {
            at = at.join(part);
            self.open_folder(&at);
        }
        if let Some(row) = self.row_of(found) {
            self.cursor = row;
        }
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
            self.end_filter();
        }
    }

    /// Drops the filter and stops its search.
    fn end_filter(&mut self) {
        self.filter = None;
        self.search = None;
        self.seen = 0;
        self.matched.clear();
    }

    fn open_or_enter(&mut self) {
        match self.rows().get(self.cursor).cloned() {
            Some(Row::Folder {
                path, open: false, ..
            }) => self.open_folder(&path),
            Some(Row::Folder { open: true, .. }) | Some(Row::Root) => self.step(true, 1),
            Some(Row::Found { path, .. }) => self.reveal(&path),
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
            Some(Row::Found { .. }) => {
                if let Some((folder, _)) = self.filter.clone() {
                    self.cursor = self.row_of(&folder).unwrap_or_else(|| self.root_row());
                }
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

    /// Starts typing a filter for every folder under the folder that holds the row under the cursor, and starts searching that folder unless a search of it ran already.
    fn start_filter(&mut self) {
        let folder = match self.rows().get(self.cursor) {
            Some(Row::Folder { path, .. }) => path.parent().map(Path::to_path_buf),
            Some(Row::Found { .. }) => self.filter.as_ref().map(|(at, _)| at.clone()),
            Some(Row::Root) => Some(self.root.clone()),
            _ => None,
        };
        let Some(folder) = folder else {
            return;
        };
        if self
            .search
            .as_ref()
            .is_none_or(|search| search.root != folder)
        {
            self.search = Some(Search::start(folder.clone()));
        }
        self.filter = Some((folder, String::new()));
        self.typing = true;
        self.seen = 0;
        self.matched.clear();
    }

    /// Puts the cursor on the first folder the filter found.
    fn jump_to_first_match(&mut self) {
        if let Some(index) = self
            .rows()
            .iter()
            .position(|row| matches!(row, Row::Found { .. }))
        {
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
            if let Row::Found { path, .. } = &row {
                if !self.branches.contains_key(path) {
                    self.branches.insert(path.clone(), branch_of(path));
                }
                continue;
            }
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
                Row::Found { name, guide, .. } => Some(format!("{guide}{name}")),
                Row::Note { guide, text } => Some(format!("{guide}{text}")),
                _ => None,
            })
            .collect()
    }

    fn under(picker: &Picker) -> Option<PathBuf> {
        picker.under_cursor()
    }

    fn finish_search(picker: &mut Picker) {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while picker.search.as_ref().is_some_and(|search| !search.done())
            && std::time::Instant::now() < until
        {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        picker.poll();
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
    fn a_folder_shows_all_of_its_folders() {
        let dir = tempfile::tempdir().expect("temp dir");
        let root = dir.path().canonicalize().expect("a real path");
        for index in 1..=12 {
            std::fs::create_dir_all(root.join(format!("f{index:02}"))).expect("folder");
        }
        let mut picker = Picker::new(root.clone(), root.clone(), Vec::new(), &root);
        let shown = names(&picker);
        assert_eq!(shown.len(), 12, "{shown:?}");
        assert_eq!(shown.last().map(String::as_str), Some("└─ f12"));
        for _ in 0..12 {
            press(&mut picker, KeyCode::Down);
        }
        assert_eq!(
            under(&picker),
            Some(root.join("f12")),
            "the cursor reaches the last folder"
        );
    }

    #[test]
    fn a_filter_finds_folders_at_every_depth_of_its_folder() {
        let (_dir, root) = tree();
        std::fs::create_dir_all(root.join("work/shop/api/v1/handlers")).expect("folder");
        let mut picker = Picker::new(root.clone(), root.clone(), Vec::new(), &root);
        press(&mut picker, KeyCode::Char('/'));
        for c in "hand".chars() {
            press(&mut picker, KeyCode::Char(c));
        }
        finish_search(&mut picker);
        assert_eq!(names(&picker), ["└─ work/shop/api/v1/handlers"]);
        assert_eq!(under(&picker), Some(root.join("work/shop/api/v1/handlers")));
        press(&mut picker, KeyCode::Backspace);
        press(&mut picker, KeyCode::Backspace);
        press(&mut picker, KeyCode::Backspace);
        press(&mut picker, KeyCode::Backspace);
        for c in "shop/ap".chars() {
            press(&mut picker, KeyCode::Char(c));
        }
        finish_search(&mut picker);
        assert_eq!(
            names(&picker),
            ["└─ work/shop/api"],
            "a typed slash matches the path"
        );
        press(&mut picker, KeyCode::Right);
        assert_eq!(picker.filter, None, "→ leaves the filter");
        assert_eq!(
            under(&picker),
            Some(root.join("work/shop/api")),
            "→ shows the folder in the tree"
        );
        assert!(
            names(&picker).contains(&"      ├─ api".to_string()),
            "{:?}",
            names(&picker)
        );
        press(&mut picker, KeyCode::Char('/'));
        for c in "zzz".chars() {
            press(&mut picker, KeyCode::Char(c));
        }
        finish_search(&mut picker);
        assert_eq!(
            names(&picker),
            [
                "├─ Documents",
                "├─ side",
                "└─ work",
                "   ├─ infra",
                "   └─ shop",
                "      └─ no folder matches `zzz`"
            ],
            "/ on a folder in the tree searches the folder that holds it"
        );
        let found = picker
            .search
            .as_ref()
            .map(|search| Arc::clone(&search.found));
        press(&mut picker, KeyCode::Esc);
        assert_eq!(picker.filter, None);
        assert_eq!(picker.search, None, "esc stops the search");
        assert_eq!(
            found.map(|found| Arc::strong_count(&found)),
            Some(1),
            "no picker holds the search"
        );
    }

    #[test]
    fn a_filter_inside_a_folder_searches_only_under_that_folder() {
        let (_dir, root) = tree();
        let mut picker = Picker::new(
            root.clone(),
            root.clone(),
            Vec::new(),
            &root.join("work/infra"),
        );
        press(&mut picker, KeyCode::Char('/'));
        assert_eq!(
            picker.filter.as_ref().map(|(at, _)| at.clone()),
            Some(root.join("work"))
        );
        press(&mut picker, KeyCode::Char('i'));
        finish_search(&mut picker);
        assert_eq!(
            names(&picker),
            [
                "├─ Documents",
                "├─ side",
                "└─ work",
                "   ├─ infra",
                "   └─ shop/api"
            ]
        );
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
