//! Resolves the application data directory on macOS from the XDG base
//! directory variables and moves data from the former location there.
//!
//! On macOS yaait used to keep its data in `~/Library/Application
//! Support/yaait`. It now follows `XDG_DATA_HOME`, like on Linux. The first
//! run that finds data only in the former location moves it. When the move
//! is not possible, yaait keeps using the former location and says why.

use std::{
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
};

use crate::TrackerError;

use super::lock::WriterLock;

/// The XDG data directory for yaait: `$XDG_DATA_HOME/yaait`, or
/// `~/.local/share/yaait` when the variable is unset, empty, or relative, as
/// the XDG base directory specification requires.
pub fn xdg_data_root(home: &Path, xdg_data_home: Option<&OsStr>) -> PathBuf {
    xdg_data_home
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| home.join(".local").join("share"))
        .join("yaait")
}

/// Picks the data directory, moving data from `legacy` to `target` when only
/// `legacy` holds any. Returns the directory to use and warnings for the
/// response.
pub fn resolve(legacy: &Path, target: &Path) -> (PathBuf, Vec<TrackerError>) {
    if legacy == target || !exists(legacy) {
        return (target.to_path_buf(), Vec::new());
    }
    if has_entries(target) {
        return (
            target.to_path_buf(),
            vec![
                TrackerError::new(
                    "legacy_data_ignored",
                    format!(
                        "application data exists in both {} and {}; using {}. Move or remove the former directory to silence this warning",
                        legacy.display(),
                        target.display(),
                        target.display()
                    ),
                )
                .detail("legacy_dir", legacy.display().to_string())
                .detail("data_dir", target.display().to_string()),
            ],
        );
    }
    match migrate(legacy, target) {
        Ok(()) => (
            target.to_path_buf(),
            vec![
                TrackerError::new(
                    "data_migrated",
                    format!(
                        "moved application data from {} to {}",
                        legacy.display(),
                        target.display()
                    ),
                )
                .detail("legacy_dir", legacy.display().to_string())
                .detail("data_dir", target.display().to_string()),
            ],
        ),
        // Another process moved it first.
        Err(_) if !exists(legacy) && has_entries(target) => (target.to_path_buf(), Vec::new()),
        Err(reason) => (
            legacy.to_path_buf(),
            vec![
                TrackerError::new(
                    "data_migration_failed",
                    format!(
                        "could not move application data from {} to {} ({reason}); using {} for now",
                        legacy.display(),
                        target.display(),
                        legacy.display()
                    ),
                )
                .detail("legacy_dir", legacy.display().to_string())
                .detail("data_dir", target.display().to_string()),
            ],
        ),
    }
}

/// Moves `legacy` to `target` while holding the writer lock in `legacy`, so
/// no state-changing yaait command writes there during the move.
fn migrate(legacy: &Path, target: &Path) -> Result<(), String> {
    let lock = WriterLock::acquire(legacy).map_err(|error| {
        if error.code == "operation_in_progress" {
            "another yaait operation is in progress".to_owned()
        } else {
            "could not lock the former directory".to_owned()
        }
    })?;
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|_| "could not create the new parent directory")?;
    }
    // An empty target, for example one created by hand, does not block the move.
    if target.is_dir() {
        fs::remove_dir(target).map_err(|_| "the new directory is not empty")?;
    }
    let moved = fs::rename(legacy, target).map_err(|error| match error.kind() {
        io::ErrorKind::CrossesDevices => "the directories are on different volumes".to_owned(),
        _ => "the directory could not be renamed".to_owned(),
    });
    drop(lock);
    moved
}

fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

fn has_entries(path: &Path) -> bool {
    fs::read_dir(path).is_ok_and(|mut entries| entries.next().is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seed(dir: &Path) {
        fs::create_dir_all(dir.join("trackers").join("work")).unwrap();
        fs::write(dir.join("trackers").join("work").join("tracker.json"), "{}").unwrap();
        fs::write(dir.join("history.sqlite3"), "db").unwrap();
    }

    #[test]
    fn xdg_data_home_is_used_when_absolute() {
        let home = Path::new("/home/me");
        assert_eq!(
            xdg_data_root(home, Some(OsStr::new("/data"))),
            Path::new("/data/yaait")
        );
        for unset in [None, Some(OsStr::new("")), Some(OsStr::new("relative/dir"))] {
            assert_eq!(
                xdg_data_root(home, unset),
                Path::new("/home/me/.local/share/yaait")
            );
        }
    }

    #[test]
    fn data_only_in_the_former_location_is_moved() {
        let temp = tempfile::tempdir().unwrap();
        let legacy = temp.path().join("Library/Application Support/yaait");
        let target = temp.path().join(".local/share/yaait");
        seed(&legacy);
        let (dir, warnings) = resolve(&legacy, &target);
        assert_eq!(dir, target);
        assert_eq!(warnings[0].code, "data_migrated");
        assert!(!legacy.exists());
        assert!(target.join("trackers/work/tracker.json").is_file());
        assert!(target.join("history.sqlite3").is_file());
        // The next run finds nothing to move and stays quiet.
        let (dir, warnings) = resolve(&legacy, &target);
        assert_eq!(dir, target);
        assert!(warnings.is_empty());
    }

    #[test]
    fn an_empty_new_directory_does_not_block_the_move() {
        let temp = tempfile::tempdir().unwrap();
        let legacy = temp.path().join("legacy/yaait");
        let target = temp.path().join("xdg/yaait");
        seed(&legacy);
        fs::create_dir_all(&target).unwrap();
        let (dir, warnings) = resolve(&legacy, &target);
        assert_eq!(dir, target);
        assert_eq!(warnings[0].code, "data_migrated");
        assert!(target.join("trackers/work/tracker.json").is_file());
    }

    #[test]
    fn data_in_both_locations_uses_the_new_one_and_warns() {
        let temp = tempfile::tempdir().unwrap();
        let legacy = temp.path().join("legacy/yaait");
        let target = temp.path().join("xdg/yaait");
        seed(&legacy);
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("history.sqlite3"), "new").unwrap();
        let (dir, warnings) = resolve(&legacy, &target);
        assert_eq!(dir, target);
        assert_eq!(warnings[0].code, "legacy_data_ignored");
        assert!(legacy.join("trackers/work/tracker.json").is_file());
        assert_eq!(
            fs::read_to_string(target.join("history.sqlite3")).unwrap(),
            "new"
        );
    }

    #[test]
    fn a_locked_former_directory_is_used_until_it_can_move() {
        let temp = tempfile::tempdir().unwrap();
        let legacy = temp.path().join("legacy/yaait");
        let target = temp.path().join("xdg/yaait");
        seed(&legacy);
        let held = WriterLock::acquire(&legacy).unwrap();
        let (dir, warnings) = resolve(&legacy, &target);
        assert_eq!(dir, legacy);
        assert_eq!(warnings[0].code, "data_migration_failed");
        assert!(warnings[0].message.contains("in progress"));
        assert!(!target.exists());
        drop(held);
        let (dir, warnings) = resolve(&legacy, &target);
        assert_eq!(dir, target);
        assert_eq!(warnings[0].code, "data_migrated");
    }

    #[test]
    fn nothing_to_move_uses_the_new_directory_quietly() {
        let temp = tempfile::tempdir().unwrap();
        let legacy = temp.path().join("legacy/yaait");
        let target = temp.path().join("xdg/yaait");
        let (dir, warnings) = resolve(&legacy, &target);
        assert_eq!(dir, target);
        assert!(warnings.is_empty());
        assert!(!target.exists());
    }
}
