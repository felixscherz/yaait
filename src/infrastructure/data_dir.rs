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

use std::time::{Duration, Instant};

use fs2::{FileExt, lock_contended_error};

use crate::TrackerError;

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
    if same_dir(legacy, target) || !holds_data(legacy) {
        return (target.to_path_buf(), Vec::new());
    }
    if holds_data(target) {
        return (target.to_path_buf(), vec![ignored(legacy, target)]);
    }
    match migrate(legacy, target) {
        Ok(Moved::Now) => (
            target.to_path_buf(),
            vec![warning(
                "data_migrated",
                format!(
                    "moved application data from {} to {}",
                    legacy.display(),
                    target.display()
                ),
                legacy,
                target,
            )],
        ),
        Ok(Moved::ByAnotherProcess) => (target.to_path_buf(), Vec::new()),
        Ok(Moved::NotNeeded) => (target.to_path_buf(), vec![ignored(legacy, target)]),
        Err(Failure { reason, permanent }) => {
            let next = if permanent {
                format!("move {} to {} by hand", legacy.display(), target.display())
            } else {
                "a later command will try again".to_owned()
            };
            (
                legacy.to_path_buf(),
                vec![
                    warning(
                        "data_migration_failed",
                        format!(
                            "could not move application data from {} to {} ({reason}); using {} until then, {next}",
                            legacy.display(),
                            target.display(),
                            legacy.display()
                        ),
                        legacy,
                        target,
                    )
                    .detail("retries", !permanent),
                ],
            )
        }
    }
}

enum Moved {
    Now,
    ByAnotherProcess,
    /// The new directory gained data while waiting for the lock.
    NotNeeded,
}

struct Failure {
    reason: String,
    permanent: bool,
}

impl Failure {
    fn permanent(reason: &str) -> Self {
        Self {
            reason: reason.to_owned(),
            permanent: true,
        }
    }

    fn transient(reason: &str) -> Self {
        Self {
            reason: reason.to_owned(),
            permanent: false,
        }
    }
}

/// How long to wait for another yaait command to release the writer lock in
/// the former directory.
const LOCK_WAIT: Duration = Duration::from_secs(2);

/// Moves `legacy` to `target` while holding the writer lock in `legacy`, so
/// no state-changing yaait command writes there during the move.
fn migrate(legacy: &Path, target: &Path) -> Result<Moved, Failure> {
    if is_symlink(target) {
        return Err(Failure::permanent("the new directory is a symbolic link"));
    }
    if inside(target, legacy) {
        return Err(Failure::permanent(
            "the new directory is inside the former one",
        ));
    }
    let Some(lock) = lock_existing(legacy)? else {
        // The former directory vanished: another process moved it.
        return if holds_data(target) {
            Ok(Moved::ByAnotherProcess)
        } else {
            Err(Failure::transient("the former directory disappeared"))
        };
    };
    // Check again now that no other yaait command can change either side.
    if holds_data(target) {
        return Ok(Moved::NotNeeded);
    }
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)
            .map_err(|_| Failure::permanent("could not create the new parent directory"))?;
    }
    // An empty target, for example one created by hand, does not block the move.
    if target.is_dir() {
        fs::remove_dir(target)
            .map_err(|_| Failure::permanent("could not replace the empty new directory"))?;
    }
    let moved = fs::rename(legacy, target).map_err(|error| match error.kind() {
        io::ErrorKind::CrossesDevices => {
            Failure::permanent("the directories are on different volumes")
        }
        _ => Failure::transient("the directory could not be renamed"),
    });
    drop(lock);
    moved.map(|()| Moved::Now)
}

/// Takes the writer lock in `dir` without creating `dir`, waiting up to
/// [`LOCK_WAIT`] for another command to release it. `None` when `dir` no
/// longer exists.
fn lock_existing(dir: &Path) -> Result<Option<fs::File>, Failure> {
    let file = match fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join(LOCK_FILE))
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(Failure::transient("could not open the writer lock")),
    };
    let deadline = Instant::now() + LOCK_WAIT;
    loop {
        match file.try_lock_exclusive() {
            Ok(()) => break,
            Err(error) if error.raw_os_error() == lock_contended_error().raw_os_error() => {
                if Instant::now() >= deadline {
                    return Err(Failure::transient("another yaait operation is in progress"));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(_) => return Err(Failure::transient("could not lock the former directory")),
        }
    }
    // The directory may have been moved while waiting; the lock then guards
    // the moved copy, not `dir`.
    if !dir.join(LOCK_FILE).exists() {
        return Ok(None);
    }
    Ok(Some(file))
}

const LOCK_FILE: &str = ".write.lock";

fn ignored(legacy: &Path, target: &Path) -> TrackerError {
    warning(
        "legacy_data_ignored",
        format!(
            "application data exists in both {} and {}; using {}. Move or remove the former directory to silence this warning",
            legacy.display(),
            target.display(),
            target.display()
        ),
        legacy,
        target,
    )
}

fn warning(code: &str, message: String, legacy: &Path, target: &Path) -> TrackerError {
    TrackerError::new(code, message)
        .detail("legacy_dir", legacy.display().to_string())
        .detail("data_dir", target.display().to_string())
}

/// Whether `dir` holds anything but the writer lock file.
fn holds_data(dir: &Path) -> bool {
    fs::read_dir(dir).is_ok_and(|entries| {
        entries
            .flatten()
            .any(|entry| entry.file_name() != LOCK_FILE)
    })
}

fn is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_symlink())
}

/// Compares directories after resolving symbolic links; a missing directory
/// is compared by its path.
fn same_dir(a: &Path, b: &Path) -> bool {
    canonical(a) == canonical(b)
}

/// Whether `path` lies inside `dir`, resolving the deepest existing ancestor.
fn inside(path: &Path, dir: &Path) -> bool {
    canonical(path).starts_with(canonical(dir))
}

/// Resolves symbolic links in the deepest existing ancestor of `path`.
fn canonical(path: &Path) -> PathBuf {
    let mut existing = path;
    let mut rest = Vec::new();
    while !existing.exists() {
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_owned());
                existing = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
    let mut resolved = existing
        .canonicalize()
        .unwrap_or_else(|_| existing.to_path_buf());
    resolved.extend(rest.iter().rev());
    resolved
}

// The move only runs on macOS, and Windows cannot rename a directory while
// its lock file is open, so these tests use Unix paths and semantics.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::infrastructure::WriterLock;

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
        assert!(warnings[0].message.contains("try again"));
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

    #[test]
    fn a_former_directory_with_only_the_lock_file_is_ignored_quietly() {
        let temp = tempfile::tempdir().unwrap();
        let legacy = temp.path().join("legacy/yaait");
        let target = temp.path().join("xdg/yaait");
        fs::create_dir_all(&legacy).unwrap();
        fs::write(legacy.join(LOCK_FILE), "").unwrap();
        seed(&target);
        let (dir, warnings) = resolve(&legacy, &target);
        assert_eq!(dir, target);
        assert!(warnings.is_empty());
    }

    #[test]
    fn a_lock_on_a_missing_directory_does_not_create_it() {
        let temp = tempfile::tempdir().unwrap();
        let gone = temp.path().join("gone");
        assert!(lock_existing(&gone).ok().unwrap().is_none());
        assert!(!gone.exists());
    }

    #[test]
    fn the_same_directory_through_a_symlink_is_not_moved() {
        let temp = tempfile::tempdir().unwrap();
        let real = temp.path().join("support");
        let legacy = real.join("yaait");
        seed(&legacy);
        let alias = temp.path().join("alias");
        std::os::unix::fs::symlink(&real, &alias).unwrap();
        let (dir, warnings) = resolve(&legacy, &alias.join("yaait"));
        assert!(warnings.is_empty());
        assert!(same_dir(&dir, &legacy));
        assert!(legacy.join("trackers/work/tracker.json").is_file());
    }

    #[test]
    fn a_new_directory_inside_the_former_one_is_refused_for_good() {
        let temp = tempfile::tempdir().unwrap();
        let legacy = temp.path().join("legacy/yaait");
        let target = legacy.join("sub/yaait");
        seed(&legacy);
        let (dir, warnings) = resolve(&legacy, &target);
        assert_eq!(dir, legacy);
        assert_eq!(warnings[0].code, "data_migration_failed");
        assert!(warnings[0].message.contains("by hand"));
        assert_eq!(warnings[0].details["retries"], false);
        assert!(!legacy.join("sub").exists());
    }

    #[test]
    fn a_symlinked_new_directory_is_refused_for_good() {
        let temp = tempfile::tempdir().unwrap();
        let legacy = temp.path().join("legacy/yaait");
        seed(&legacy);
        let elsewhere = temp.path().join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        fs::create_dir_all(temp.path().join("xdg")).unwrap();
        let target = temp.path().join("xdg/yaait");
        std::os::unix::fs::symlink(&elsewhere, &target).unwrap();
        let (dir, warnings) = resolve(&legacy, &target);
        assert_eq!(dir, legacy);
        assert!(warnings[0].message.contains("symbolic link"));
        assert!(warnings[0].message.contains("by hand"));
    }
}
