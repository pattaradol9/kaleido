//! Keeps the program an update replaced until the new one has shown that it starts. A release that
//! crashes on startup can't update itself away, so each start of a new version counts itself, and
//! after [`ATTEMPTS`] that never got going the next one puts the old program back.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result};
use semver::Version;
use serde::{Deserialize, Serialize};

/// How many starts a new version gets to prove itself.
const ATTEMPTS: u32 = 2;

#[derive(Default, Serialize, Deserialize)]
struct State {
    /// An installed version that hasn't yet run for long.
    pending: Option<Pending>,
    /// A version that didn't start here: not to be installed again unasked.
    skip: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Pending {
    version: String,
    /// What the update replaced: the program, AppImage or app bundle.
    target: PathBuf,
    starts: u32,
}

/// The install thread and the one that confirms a start both rewrite the state file.
static LOCK: Mutex<()> = Mutex::new(());

pub(super) fn state_file() -> PathBuf {
    crate::settings::Settings::dir().join("update-state.json")
}

/// Where the program that was at `target` is kept.
pub(super) fn previous(target: &Path) -> PathBuf {
    let name = target.file_name().unwrap_or_default().to_string_lossy();
    target.with_file_name(format!(".{name}.previous"))
}

fn load(file: &Path) -> State {
    std::fs::read(file)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn save(file: &Path, state: &State) -> Result<()> {
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    crate::catalog::write_private(file, &serde_json::to_vec(state)?).context("couldn't save the update state")
}

fn remove(path: &Path) {
    let _ = if path.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    };
}

/// Sets aside the program now at `target`, by having `put` place it at the path it is given. While
/// a version hasn't proven itself, the one kept before it stays: that one is known to run.
pub(super) fn keep(file: &Path, target: &Path, put: impl FnOnce(&Path) -> std::io::Result<()>) -> Result<()> {
    let _lock = LOCK.lock();
    let backup = previous(target);
    if load(file).pending.is_some_and(|p| p.target == target) && backup.exists() {
        return Ok(());
    }
    remove(&backup);
    put(&backup).context("couldn't keep the current Kaleido to go back to")
}

/// Notes that `version` was just put at `target`.
pub(super) fn installed(file: &Path, target: &Path, version: &Version) -> Result<()> {
    let _lock = LOCK.lock();
    let mut state = load(file);
    state.pending = Some(Pending {
        version: version.to_string(),
        target: target.to_path_buf(),
        starts: 0,
    });
    save(file, &state)
}

/// Counts a start of the program at `target`, which is `current`. Returns true when that version
/// has had its chances and `restore` put the previous one back.
pub(super) fn starting(
    file: &Path,
    target: &Path,
    current: &Version,
    restore: impl FnOnce(&Path, &Path) -> std::io::Result<()>,
) -> bool {
    let _lock = LOCK.lock();
    let mut state = load(file);
    let Some(pending) = state.pending.as_mut().filter(|p| p.target == target) else {
        return false;
    };
    let backup = previous(target);
    let mut restored = false;
    if pending.version != current.to_string() {
        // Replaced since by other means, such as a download installed by hand.
        remove(&backup);
        state.pending = None;
    } else if pending.starts < ATTEMPTS {
        pending.starts += 1;
    } else if backup.exists() && restore(&backup, target).is_ok() {
        state.skip = state.pending.take().map(|p| p.version);
        restored = true;
    } else {
        state.pending = None;
    }
    if let Err(err) = save(file, &state) {
        tracing::warn!("{err:#}");
    }
    restored
}

/// `current` at `target` has run for long enough: the old program can go.
pub(super) fn proven(file: &Path, target: &Path, current: &Version) {
    let _lock = LOCK.lock();
    let mut state = load(file);
    let ours = |p: &Pending| p.target == target && p.version == current.to_string();
    if !state.pending.as_ref().is_some_and(ours) {
        return;
    }
    remove(&previous(target));
    state.pending = None;
    if let Err(err) = save(file, &state) {
        tracing::warn!("{err:#}");
    }
}

/// The version that didn't start here, if one didn't.
pub(super) fn skipped(file: &Path) -> Option<String> {
    load(file).skip
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Install {
        dir: tempfile::TempDir,
        file: PathBuf,
        target: PathBuf,
    }

    /// Version 2 put where version 1 was, as an update does it.
    fn updated() -> Install {
        let dir = tempfile::tempdir().unwrap();
        let (file, target) = (dir.path().join("state.json"), dir.path().join("kaleido"));
        std::fs::write(&target, "1").unwrap();
        keep(&file, &target, |backup| std::fs::copy(&target, backup).map(drop)).unwrap();
        std::fs::write(&target, "2").unwrap();
        installed(&file, &target, &version(2)).unwrap();
        Install { dir, file, target }
    }

    fn version(major: u64) -> Version {
        Version::new(major, 0, 0)
    }

    fn start(install: &Install, current: u64) -> bool {
        starting(&install.file, &install.target, &version(current), |backup, target| {
            std::fs::rename(backup, target)
        })
    }

    fn program(install: &Install) -> String {
        std::fs::read_to_string(&install.target).unwrap()
    }

    #[test]
    fn a_version_that_never_gets_going_is_replaced_by_the_previous_one() {
        let install = updated();
        assert!(!start(&install, 2));
        assert!(!start(&install, 2));
        assert_eq!(program(&install), "2");
        assert!(start(&install, 2), "the third start goes back");
        assert_eq!(program(&install), "1");
        assert_eq!(skipped(&install.file).as_deref(), Some("2.0.0"));
        // The restored version starts normally.
        assert!(!start(&install, 1));
    }

    #[test]
    fn a_version_that_ran_keeps_its_place_and_the_old_one_goes() {
        let install = updated();
        assert!(!start(&install, 2));
        proven(&install.file, &install.target, &version(2));
        assert!(!previous(&install.target).exists());
        for _ in 0..5 {
            assert!(!start(&install, 2));
        }
        assert_eq!(program(&install), "2");
        assert_eq!(skipped(&install.file), None);
    }

    #[test]
    fn a_second_update_before_the_first_proved_itself_keeps_the_version_known_to_run() {
        let install = updated();
        keep(&install.file, &install.target, |_| panic!("version 2 never ran")).unwrap();
        installed(&install.file, &install.target, &version(3)).unwrap();
        // Version 2, still running, says it is fine: that says nothing about version 3.
        proven(&install.file, &install.target, &version(2));
        assert_eq!(std::fs::read_to_string(previous(&install.target)).unwrap(), "1");
    }

    #[test]
    fn another_copy_is_left_alone() {
        let install = updated();
        let other = install.dir.path().join("debug-kaleido");
        for _ in 0..5 {
            assert!(!starting(&install.file, &other, &version(2), |_, _| panic!("not ours")));
        }
        assert!(previous(&install.target).exists());
    }
}
