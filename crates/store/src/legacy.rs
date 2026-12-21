//! Takes over the files of SnapIt, the name of the app before Screencoat.

use std::fmt;
use std::fs::{self, File, TryLockError};
use std::path::{Path, PathBuf};

use anyhow::Result;

use crate::AppDirs;

/// Lock and spool names inside the old data directory.
const LOCK_FILE: &str = "snapit.lock";
const LEFTOVERS: [&str; 2] = [LOCK_FILE, "snapit.requests.lock"];

/// SnapIt is still open, so its files cannot move, and two running copies
/// would fight over the global shortcuts.
#[derive(Debug)]
pub struct LegacyRunning;

impl fmt::Display for LegacyRunning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SnapIt, the previous version of Screencoat, is still running")
    }
}

impl std::error::Error for LegacyRunning {}

/// Move the old directories to the new place on the first launch. A directory
/// that cannot move is used where it is, and the next launch tries again:
/// starting empty would hide the user's history for good. The second value tells
/// whether this call moved anything.
pub(crate) fn adopt(old: AppDirs, new: AppDirs) -> Result<(AppDirs, bool)> {
    let pending = [
        (&old.config_dir, &new.config_dir),
        (&old.data_dir, &new.data_dir),
    ]
    .iter()
    .any(|(old, new)| old.is_dir() && !new.exists());
    if !pending {
        return Ok((new, false));
    }
    if is_locked(&old.data_dir.join(LOCK_FILE)) {
        return Err(LegacyRunning.into());
    }
    // One directory holds both on macOS; the second move then finds it in place.
    let config_dir = take_over(&old.config_dir, new.config_dir);
    let data_dir = take_over(&old.data_dir, new.data_dir);
    for name in LEFTOVERS {
        let _ = fs::remove_file(data_dir.join(name));
    }
    let moved = config_dir != old.config_dir || data_dir != old.data_dir;
    let dirs = AppDirs {
        config_dir,
        data_dir,
    };
    Ok((dirs, moved))
}

fn is_locked(path: &Path) -> bool {
    // The handle must close before the move: Windows refuses to rename a
    // directory that holds an open file.
    File::open(path).is_ok_and(|file| matches!(file.try_lock(), Err(TryLockError::WouldBlock)))
}

fn take_over(old: &Path, new: PathBuf) -> PathBuf {
    if new.exists() || !old.is_dir() {
        return new;
    }
    let moved = new
        .parent()
        .map_or(Ok(()), fs::create_dir_all)
        .and_then(|()| fs::rename(old, &new));
    match moved {
        Ok(()) => {
            // Windows nests the directories; only empty parents go away.
            for parent in old.ancestors().skip(1).take(2) {
                if fs::remove_dir(parent).is_err() {
                    break;
                }
            }
            new
        }
        Err(err) => {
            // The logger needs these directories, so it is not up yet.
            eprintln!("cannot move {} to {}: {err}", old.display(), new.display());
            old.to_path_buf()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Windows layout: config and data under two nested directories.
    fn dirs(root: &Path, name: &str) -> AppDirs {
        let base = root.join(name).join(name);
        AppDirs {
            config_dir: base.join("config"),
            data_dir: base.join("data"),
        }
    }

    fn fill(dirs: &AppDirs) {
        fs::create_dir_all(&dirs.config_dir).unwrap();
        fs::create_dir_all(dirs.history_dir()).unwrap();
        fs::write(dirs.config_file(), "old").unwrap();
        fs::write(dirs.history_dir().join("index.json"), "[]").unwrap();
        fs::write(dirs.data_dir.join(LOCK_FILE), "").unwrap();
    }

    #[test]
    fn the_first_launch_moves_config_and_history() {
        let root = tempfile::tempdir().unwrap();
        let (old, new) = (dirs(root.path(), "SnapIt"), dirs(root.path(), "Screencoat"));
        fill(&old);
        let (found, moved) = adopt(old.clone(), new.clone()).unwrap();
        assert!(moved);
        assert_eq!(found.config_dir, new.config_dir);
        assert_eq!(fs::read_to_string(found.config_file()).unwrap(), "old");
        assert!(found.history_dir().join("index.json").is_file());
        assert!(!found.data_dir.join(LOCK_FILE).exists());
        assert!(!root.path().join("SnapIt").exists());

        // A SnapIt installed again later keeps its own files.
        fill(&old);
        let (_, moved) = adopt(old.clone(), new).unwrap();
        assert!(!moved && old.config_file().is_file());
    }

    #[test]
    fn one_shared_directory_moves_once() {
        let root = tempfile::tempdir().unwrap();
        let old = AppDirs::at(root.path().join("dev.SnapIt.SnapIt"));
        let new = AppDirs::at(root.path().join("dev.Screencoat.Screencoat"));
        fill(&old);
        let (found, moved) = adopt(old, new.clone()).unwrap();
        assert!(moved);
        assert_eq!(found.data_dir, new.data_dir);
        assert_eq!(fs::read_to_string(new.config_file()).unwrap(), "old");
        assert!(new.history_dir().is_dir());
        // The temp root is not empty, so it stays.
        assert!(root.path().is_dir());
    }

    #[test]
    fn existing_data_is_never_overwritten() {
        let root = tempfile::tempdir().unwrap();
        let (old, new) = (dirs(root.path(), "SnapIt"), dirs(root.path(), "Screencoat"));
        fill(&old);
        fs::create_dir_all(&new.config_dir).unwrap();
        fs::create_dir_all(&new.data_dir).unwrap();
        fs::write(new.config_file(), "new").unwrap();
        let (found, moved) = adopt(old.clone(), new).unwrap();
        assert!(!moved);
        assert_eq!(fs::read_to_string(found.config_file()).unwrap(), "new");
        assert!(old.config_file().is_file());
    }

    #[test]
    fn nothing_moves_while_the_old_app_runs() {
        let root = tempfile::tempdir().unwrap();
        let (old, new) = (dirs(root.path(), "SnapIt"), dirs(root.path(), "Screencoat"));
        fill(&old);
        let lock = File::options()
            .write(true)
            .open(old.data_dir.join(LOCK_FILE))
            .unwrap();
        lock.lock().unwrap();
        let err = adopt(old.clone(), new.clone()).unwrap_err();
        assert!(err.is::<LegacyRunning>());
        assert!(old.config_file().is_file() && !new.config_dir.exists());
        drop(lock);
        assert!(adopt(old, new).is_ok());
    }
}
