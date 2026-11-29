//! Small UI state kept between runs: the sidebar groups that are collapsed.
//! Sessions themselves are not saved or restored. Files written by older
//! versions may still hold a `sessions` list: it is ignored when read and
//! dropped at the next save.

use std::fs;
use std::io::{self, Write as _};
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Longest session name kept, in characters.
const MAX_TITLE_CHARS: usize = 200;
const FILE_NAME: &str = "sessions.json";

/// Everything in the file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedState {
    /// Projects whose sidebar group is collapsed.
    #[serde(default)]
    pub collapsed: Vec<String>,
}

/// `$XDG_STATE_HOME/my-terminal/sessions.json`, defaulting to
/// `~/.local/state/my-terminal/sessions.json`.
pub fn default_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/state"))
        })?;
    Some(base.join("my-terminal").join(FILE_NAME))
}

/// Reads the file. A missing file is an empty state. A file that cannot be
/// parsed is renamed to `sessions.json.corrupt` (so the next save does not
/// destroy it) and the reason is returned with an empty state.
pub fn load(path: &Path) -> (SavedState, Option<String>) {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return (SavedState::default(), None),
        Err(err) => {
            return (
                SavedState::default(),
                Some(format!("{}: {err}", path.display())),
            );
        }
    };
    match serde_json::from_str::<SavedState>(&text) {
        Ok(state) => (state, None),
        Err(err) => {
            let mut corrupt = path.as_os_str().to_owned();
            corrupt.push(".corrupt");
            let moved = fs::rename(path, &corrupt).map_or_else(
                |rename| format!(" (could not move it aside: {rename})"),
                |()| format!(" (moved to {})", Path::new(&corrupt).display()),
            );
            (
                SavedState::default(),
                Some(format!("{}: {err}{moved}", path.display())),
            )
        }
    }
}

/// Writes `state` to `path` (mode 0600, directory 0700) through a temporary
/// file, so a crash never leaves a half-written file.
pub fn save(path: &Path, state: &SavedState) -> io::Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no parent directory"))?;
    fs::create_dir_all(dir)?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    let text = serde_json::to_string_pretty(state).map_err(io::Error::other)?;
    let mut temp = path.as_os_str().to_owned();
    temp.push(format!(".tmp-{}", std::process::id()));
    let temp = PathBuf::from(temp);
    let written = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&temp)
        .and_then(|mut file| {
            file.write_all(text.as_bytes())?;
            file.sync_all()
        })
        .and_then(|()| fs::rename(&temp, path));
    if written.is_err() {
        let _ = fs::remove_file(&temp);
    }
    written
}

/// A user-given session name: trimmed, first line only, cut like titles;
/// `None` when blank (the session goes back to its automatic title).
pub fn clean_name(name: &str) -> Option<String> {
    let line = name.lines().find(|l| !l.trim().is_empty())?.trim();
    let clean: String = line
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_TITLE_CHARS)
        .collect();
    let clean = clean.trim();
    (!clean.is_empty()).then(|| clean.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "my-terminal-saved-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn save_then_load_round_trips_privately() {
        let dir = temp_dir();
        let path = dir.join("state").join(FILE_NAME);
        let state = SavedState {
            collapsed: vec!["midterm".into()],
        };
        save(&path, &state).unwrap();
        assert_eq!(load(&path), (state, None));
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(path.parent().unwrap()), 0o700);
        // No temporary file is left behind.
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn missing_file_is_empty() {
        let dir = temp_dir();
        assert_eq!(load(&dir.join(FILE_NAME)), (SavedState::default(), None));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn corrupt_file_is_moved_aside() {
        let dir = temp_dir();
        let path = dir.join(FILE_NAME);
        fs::write(&path, "{not json").unwrap();
        let (state, error) = load(&path);
        assert_eq!(state, SavedState::default());
        assert!(error.unwrap().contains("sessions.json.corrupt"));
        assert!(!path.exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn old_files_with_saved_sessions_keep_only_collapsed_groups() {
        let dir = temp_dir();
        let path = dir.join(FILE_NAME);
        fs::write(
            &path,
            r#"{"sessions":[{"title":"t","agent":"claude","claude_session":"abc"}],"collapsed":["midterm"]}"#,
        )
        .unwrap();
        let (state, error) = load(&path);
        assert_eq!(error, None);
        assert_eq!(
            state,
            SavedState {
                collapsed: vec!["midterm".into()]
            }
        );
        save(&path, &state).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.contains("sessions"), "{text}");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn names_are_one_clean_line() {
        assert_eq!(
            clean_name("\n\n  hi \u{1b}[31m").as_deref(),
            Some("hi [31m")
        );
        assert_eq!(clean_name("   ").as_deref(), None);
        assert_eq!(
            clean_name(&"n".repeat(MAX_TITLE_CHARS + 9)).map(|n| n.chars().count()),
            Some(MAX_TITLE_CHARS)
        );
    }
}
