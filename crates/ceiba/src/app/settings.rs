//! The view settings of the screen in `<data folder>/settings.toml`: where the pane list stands, how a working pane stands out, motion, blink and how Ceiba calls you. The same file keeps the folder new sessions start in.

use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Where the list of open panes stands on the session screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Navigator {
    #[default]
    Right,
    Left,
    Top,
}

/// How a pane shows its state around the part the CLI draws.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PaneStyle {
    /// A rail down the left edge in the state color.
    #[default]
    R3,
    /// A bright segment runs along the rule under the head line.
    N2,
    /// A faint background tint of the state color.
    N1,
}

/// How a request that waits for the user blinks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Blink {
    /// Yellow background and normal yellow text in turn.
    #[default]
    Reverse,
    /// The text shows and hides in turn.
    Fade,
    /// The mark stays still.
    None,
}

/// How Ceiba tells you that a session wants you while you look elsewhere.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Notify {
    /// The bell of the terminal.
    #[default]
    Bell,
    /// A notification of the terminal program (OSC 9), in a terminal that has them.
    System,
    /// Nothing.
    Off,
}

/// The whole file; a missing key takes its default.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub navigator: Navigator,
    pub pane: PaneStyle,
    pub motion: bool,
    pub blink: Blink,
    pub notify: Notify,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            navigator: Navigator::Right,
            pane: PaneStyle::R3,
            motion: true,
            blink: Blink::Reverse,
            notify: Notify::Bell,
        }
    }
}

/// The settings file of the data folder `home`.
pub fn path(home: &Path) -> PathBuf {
    home.join("settings.toml")
}

/// The key of the folder that new sessions start in.
const HOME_KEY: &str = "home";

/// The keys of the file of `dir`; a missing or broken file has none.
fn read_table(dir: &Path) -> toml::Table {
    std::fs::read_to_string(path(dir))
        .ok()
        .and_then(|text| text.parse::<toml::Table>().ok())
        .unwrap_or_default()
}

/// Writes `table` as the file of `dir`, readable by the owner only.
fn write_table(dir: &Path, table: &toml::Table) -> io::Result<()> {
    let text = toml::to_string(table).map_err(io::Error::other)?;
    ceiba_core::private::create_dir_private(dir)?;
    ceiba_core::private::write_atomic(&path(dir), text.as_bytes())
}

/// The folder that new sessions start in, and that the folder tree starts from: `home` in the file of `dir`, else `user_home`. A value that is not a folder is named in the warning, and `user_home` is used.
pub fn session_home(dir: &Path, user_home: &Path) -> (PathBuf, Option<String>) {
    let Some(value) = read_table(dir).get(HOME_KEY).cloned() else {
        return (user_home.to_path_buf(), None);
    };
    match value.as_str().map(|text| expand(text, user_home)) {
        Some(folder) if folder.is_dir() => (folder, None),
        _ => (
            user_home.to_path_buf(),
            Some(format!(
                "settings.toml: home = {value} is not a folder, so new sessions start in ~"
            )),
        ),
    }
}

/// Makes `folder` the folder that new sessions start in. `None` takes the key out, so they start in `user_home` again. The other keys stay.
pub fn save_session_home(dir: &Path, folder: Option<&Path>, user_home: &Path) -> io::Result<()> {
    let mut table = read_table(dir);
    match folder {
        Some(folder) => {
            table.insert(
                HOME_KEY.to_string(),
                toml::Value::String(tilde(folder, user_home)),
            );
        }
        None => {
            table.remove(HOME_KEY);
        }
    }
    write_table(dir, &table)
}

/// `text` with a leading `~` read as `user_home`.
fn expand(text: &str, user_home: &Path) -> PathBuf {
    match text.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => {
            user_home.join(rest.trim_start_matches('/'))
        }
        _ => PathBuf::from(text),
    }
}

/// `folder` as the file keeps it: with `~` for `user_home`, so the file still reads after the home folder moves.
fn tilde(folder: &Path, user_home: &Path) -> String {
    match folder.strip_prefix(user_home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".to_string(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => folder.display().to_string(),
    }
}

/// Puts the value of `key` into `slot` when it reads as one; otherwise notes the key and keeps the default.
fn take<T: serde::de::DeserializeOwned>(
    table: &toml::Table,
    key: &str,
    slot: &mut T,
    bad: &mut Vec<String>,
) {
    if let Some(value) = table.get(key) {
        match value.clone().try_into::<T>() {
            Ok(read) => *slot = read,
            Err(_) => bad.push(format!("{key} = {value}")),
        }
    }
}

impl Settings {
    /// Reads the settings of `home`; a missing file is the defaults, and a key that does not read keeps its default and is named.
    pub fn load(home: &Path) -> (Settings, Option<String>) {
        let Ok(text) = std::fs::read_to_string(path(home)) else {
            return (Settings::default(), None);
        };
        let table = match text.parse::<toml::Table>() {
            Ok(table) => table,
            Err(error) => {
                return (
                    Settings::default(),
                    Some(format!(
                        "settings.toml is not valid TOML, so the defaults are used: {}",
                        error.message()
                    )),
                )
            }
        };
        let mut settings = Settings::default();
        let mut bad = Vec::new();
        take(&table, "navigator", &mut settings.navigator, &mut bad);
        take(&table, "pane", &mut settings.pane, &mut bad);
        take(&table, "motion", &mut settings.motion, &mut bad);
        take(&table, "blink", &mut settings.blink, &mut bad);
        take(&table, "notify", &mut settings.notify, &mut bad);
        let warning = (!bad.is_empty()).then(|| {
            format!(
                "settings.toml: {} is not a known value, so its default is used",
                bad.join(", ")
            )
        });
        (settings, warning)
    }

    /// Writes the settings of `home` over the file's own keys, which stay; readable by the owner only.
    pub fn save(&self, home: &Path) -> io::Result<()> {
        let mut table = read_table(home);
        if let toml::Value::Table(mine) = toml::Value::try_from(self).map_err(io::Error::other)? {
            table.extend(mine);
        }
        write_table(home, &table)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_defaults_are_right_r3_motion_on_and_reverse() {
        let dir = tempfile::tempdir().expect("temp dir");
        assert_eq!(
            Settings::load(dir.path()),
            (
                Settings {
                    navigator: Navigator::Right,
                    pane: PaneStyle::R3,
                    motion: true,
                    blink: Blink::Reverse,
                    notify: Notify::Bell,
                },
                None
            )
        );
    }

    #[test]
    fn saved_settings_read_back_and_a_missing_key_takes_its_default() {
        let dir = tempfile::tempdir().expect("temp dir");
        let chosen = Settings {
            navigator: Navigator::Left,
            pane: PaneStyle::N2,
            motion: false,
            blink: Blink::Fade,
            notify: Notify::System,
        };
        chosen.save(dir.path()).expect("saved");
        let text = std::fs::read_to_string(path(dir.path())).expect("file");
        assert!(text.contains("navigator = \"left\""), "{text}");
        assert!(text.contains("pane = \"n2\""), "{text}");
        assert!(text.contains("notify = \"system\""), "{text}");
        assert_eq!(Settings::load(dir.path()), (chosen, None));
        std::fs::write(path(dir.path()), "navigator = \"top\"\n").expect("file");
        assert_eq!(
            Settings::load(dir.path()).0,
            Settings {
                navigator: Navigator::Top,
                ..Settings::default()
            }
        );
        std::fs::write(path(dir.path()), "navigator = [\n").expect("file");
        let (settings, warning) = Settings::load(dir.path());
        assert_eq!(settings, Settings::default());
        assert!(warning.is_some_and(|text| text.contains("not valid TOML")));
    }
    #[test]
    fn one_bad_value_keeps_the_other_values_and_saving_keeps_unknown_keys() {
        let dir = tempfile::tempdir().expect("temp dir");
        std::fs::write(
            path(dir.path()),
            "navigator = \"middle\"\npane = \"n1\"\nmotion = false\nfuture = 3\n",
        )
        .expect("file");
        let (settings, warning) = Settings::load(dir.path());
        assert_eq!(
            settings,
            Settings {
                navigator: Navigator::Right,
                pane: PaneStyle::N1,
                motion: false,
                blink: Blink::Reverse,
                notify: Notify::Bell,
            }
        );
        assert!(
            warning
                .as_deref()
                .is_some_and(|text| text.contains("navigator")),
            "{warning:?}"
        );
        Settings {
            navigator: Navigator::Top,
            ..settings
        }
        .save(dir.path())
        .expect("saved");
        let text = std::fs::read_to_string(path(dir.path())).expect("file");
        assert!(text.contains("future = 3"), "{text}");
        assert_eq!(
            Settings::load(dir.path()),
            (
                Settings {
                    navigator: Navigator::Top,
                    pane: PaneStyle::N1,
                    motion: false,
                    blink: Blink::Reverse,
                    notify: Notify::Bell,
                },
                None
            )
        );
    }

    #[test]
    fn new_sessions_start_in_the_home_folder_unless_the_file_names_another_folder() {
        let dir = tempfile::tempdir().expect("temp dir");
        let data = dir.path().join("data");
        let user = dir.path().join("user");
        std::fs::create_dir_all(user.join("work")).expect("folders");
        assert_eq!(session_home(&data, &user), (user.clone(), None));
        save_session_home(&data, Some(&user.join("work")), &user).expect("saved");
        let text = std::fs::read_to_string(path(&data)).expect("file");
        assert!(text.contains("home = \"~/work\""), "{text}");
        assert_eq!(session_home(&data, &user), (user.join("work"), None));
        Settings {
            navigator: Navigator::Left,
            ..Settings::default()
        }
        .save(&data)
        .expect("the screen settings");
        assert_eq!(
            session_home(&data, &user).0,
            user.join("work"),
            "saving the screen settings keeps the home"
        );
        save_session_home(&data, None, &user).expect("taken out");
        assert_eq!(session_home(&data, &user), (user.clone(), None));
        assert_eq!(
            Settings::load(&data).0.navigator,
            Navigator::Left,
            "saving the home keeps the screen settings"
        );
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&outside).expect("folder");
        save_session_home(&data, Some(&outside), &user).expect("saved");
        assert_eq!(session_home(&data, &user), (outside, None));
    }

    #[test]
    fn a_home_that_is_not_a_folder_falls_back_to_the_home_folder_and_says_so() {
        let dir = tempfile::tempdir().expect("temp dir");
        let data = dir.path().join("data");
        let user = dir.path().join("user");
        std::fs::create_dir_all(&data).expect("data");
        std::fs::create_dir_all(&user).expect("user");
        std::fs::write(path(&data), "home = \"/no/such/folder\"\n").expect("file");
        let (home, warning) = session_home(&data, &user);
        assert_eq!(home, user);
        assert!(
            warning
                .as_deref()
                .is_some_and(|text| text.contains("/no/such/folder")),
            "{warning:?}"
        );
        std::fs::write(path(&data), "home = 3\n").expect("file");
        assert_eq!(session_home(&data, &user).0, user);
        assert!(session_home(&data, &user).1.is_some());
    }
}
