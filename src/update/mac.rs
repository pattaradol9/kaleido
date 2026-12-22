//! Replaces the installed Kaleido.app with the one on a downloaded disk image: no Finder window,
//! nothing to drag and no password. The running copy keeps going, and the next start is the new one.
//!
//! The download is made by Kaleido itself, so it carries no quarantine mark and Gatekeeper has
//! nothing to ask about on that next start.

use std::ffi::{CString, OsStr};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

use anyhow::{Context, Result};

/// The bundle this copy runs from, when Kaleido can replace it without asking for anything.
pub fn installed_bundle() -> Option<&'static Path> {
    static BUNDLE: OnceLock<Option<PathBuf>> = OnceLock::new();
    BUNDLE
        .get_or_init(|| {
            let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
            bundle_of(&exe).filter(|bundle| replaceable(bundle))
        })
        .as_deref()
}

/// The `.app` holding `exe`. None for a bare binary, and for a copy macOS runs from a throwaway
/// read-only mount (App Translocation), where replacing it would not reach the installed one.
fn bundle_of(exe: &Path) -> Option<PathBuf> {
    let macos = exe.parent()?;
    let contents = macos.parent()?;
    let bundle = contents.parent()?;
    let translocated = bundle
        .components()
        .any(|part| part == Component::Normal(OsStr::new("AppTranslocation")));
    (macos.file_name()? == "MacOS"
        && contents.file_name()? == "Contents"
        && bundle.extension()? == "app"
        && !translocated)
        .then(|| bundle.to_path_buf())
}

/// Whether this user can swap the bundle: not on a mounted disk image, and not installed by
/// another account.
fn replaceable(bundle: &Path) -> bool {
    let writable = |path: &Path| {
        // Safe: `access` only reads the NUL-terminated path it is given.
        c_path(path).is_ok_and(|path| unsafe { libc::access(path.as_ptr(), libc::W_OK) } == 0)
    };
    writable(bundle) && bundle.parent().is_some_and(writable)
}

fn c_path(path: &Path) -> Result<CString> {
    CString::new(path.as_os_str().as_bytes()).context("the path holds a NUL byte")
}

/// Puts the Kaleido on the disk image `dmg` where `bundle` is, once `check` accepts its program,
/// and hands the replaced bundle to `keep`. `dmg` must already be verified. On any failure `bundle`
/// is left as it was.
pub fn install(dmg: &Path, bundle: &Path, check: super::Check, keep: impl FnOnce(&Path)) -> Result<()> {
    let folder = bundle.parent().context("Kaleido.app has no folder")?;
    // Beside the installed bundle, so the swap stays on one volume.
    let staging = folder.join(format!(".kaleido-update-{}", rand::random::<u64>()));
    std::fs::create_dir(&staging).with_context(|| format!("couldn't write in {}", folder.display()))?;
    let result = stage_and_swap(dmg, &staging, bundle, check);
    // After a swap this holds the old version.
    if result.is_ok() {
        keep(&staging.join("Kaleido.app"));
    }
    let _ = std::fs::remove_dir_all(&staging);
    result
}

fn stage_and_swap(dmg: &Path, staging: &Path, bundle: &Path, check: super::Check) -> Result<()> {
    let staged = staging.join("Kaleido.app");
    let mount = std::env::temp_dir().join(format!("kaleido-update-{}", rand::random::<u64>()));
    std::fs::create_dir(&mount).context("couldn't prepare to open the disk image")?;
    let copied = run(
        "open the disk image",
        Command::new("/usr/bin/hdiutil")
            .args(["attach", "-nobrowse", "-readonly", "-noautoopen", "-mountpoint"])
            .arg(&mount)
            .arg(dmg),
    )
    .and_then(|()| {
        let copied = run(
            "copy the new Kaleido",
            Command::new("/usr/bin/ditto")
                .arg(mount.join("Kaleido.app"))
                .arg(&staged),
        );
        let _ = run(
            "close the disk image",
            Command::new("/usr/bin/hdiutil").args(["detach", "-force"]).arg(&mount),
        );
        copied
    });
    // Only an empty folder goes: never the contents of an image that failed to detach.
    let _ = std::fs::remove_dir(&mount);
    copied?;
    let program = staged.join("Contents/MacOS/kaleido");
    anyhow::ensure!(program.is_file(), "the disk image has no Kaleido in it");
    check(&program)?;
    swap(&staged, bundle)
}

/// Exchanges the two folders in one step, so there is never a moment without an installed app.
fn swap(staged: &Path, bundle: &Path) -> Result<()> {
    let (from, to) = (c_path(staged)?, c_path(bundle)?);
    // Safe: both are NUL-terminated paths that outlive the call.
    let done = unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_SWAP) };
    if done != 0 {
        return Err(std::io::Error::last_os_error()).with_context(|| format!("couldn't replace {}", bundle.display()));
    }
    Ok(())
}

fn run(what: &str, command: &mut Command) -> Result<()> {
    let output = command
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("couldn't {what}"))?;
    anyhow::ensure!(
        output.status.success(),
        "couldn't {what}: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(())
}

/// Opens `bundle` once this process has exited, so the old copy has saved its settings and window
/// before the new one reads them.
pub fn open_after_exit(bundle: &Path) -> std::io::Result<()> {
    Command::new("/bin/sh")
        .arg("-c")
        .arg(r#"while kill -0 "$1" 2>/dev/null; do sleep 0.1; done; exec /usr/bin/open -n "$2""#)
        .arg("kaleido-restart")
        .arg(std::process::id().to_string())
        .arg(bundle)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stand-in bundle whose program is `body`.
    fn bundle(dir: &Path, body: &str) -> PathBuf {
        let bundle = dir.join("Kaleido.app");
        std::fs::create_dir_all(bundle.join("Contents/MacOS")).unwrap();
        std::fs::write(bundle.join("Contents/MacOS/kaleido"), body).unwrap();
        bundle
    }

    fn program(bundle: &Path) -> String {
        std::fs::read_to_string(bundle.join("Contents/MacOS/kaleido")).unwrap()
    }

    fn disk_image(source: &Path, dmg: &Path) {
        run(
            "make a disk image",
            Command::new("/usr/bin/hdiutil")
                .args(["create", "-quiet", "-srcfolder"])
                .arg(source)
                .arg(dmg),
        )
        .unwrap();
    }

    #[test]
    fn only_a_bundled_program_that_is_not_translocated_has_a_bundle() {
        assert_eq!(
            bundle_of(Path::new("/Applications/Kaleido.app/Contents/MacOS/kaleido")),
            Some(PathBuf::from("/Applications/Kaleido.app"))
        );
        assert_eq!(bundle_of(Path::new("/code/target/debug/kaleido")), None);
        assert_eq!(
            bundle_of(Path::new(
                "/private/var/folders/x/AppTranslocation/1/d/Kaleido.app/Contents/MacOS/kaleido"
            )),
            None
        );
    }

    #[test]
    fn the_disk_image_replaces_the_installed_bundle_and_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        bundle(&dir.path().join("image"), "new");
        let installed = bundle(&dir.path().join("Applications"), "old");
        let dmg = dir.path().join("Kaleido.dmg");
        disk_image(&dir.path().join("image"), &dmg);

        let mut kept = None;
        install(&dmg, &installed, &|_| Ok(()), |old| {
            kept = Some(std::fs::read_to_string(old.join("Contents/MacOS/kaleido")).unwrap());
        })
        .unwrap();

        assert_eq!(program(&installed), "new");
        assert_eq!(kept.as_deref(), Some("old"));
        let left: Vec<_> = std::fs::read_dir(dir.path().join("Applications"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(left, ["Kaleido.app"]);
    }

    #[test]
    fn a_new_program_that_fails_its_check_is_not_installed() {
        let dir = tempfile::tempdir().unwrap();
        bundle(&dir.path().join("image"), "broken");
        let installed = bundle(&dir.path().join("Applications"), "old");
        let dmg = dir.path().join("Kaleido.dmg");
        disk_image(&dir.path().join("image"), &dmg);

        let refuse = |_: &Path| anyhow::bail!("doesn't start");
        assert!(install(&dmg, &installed, &refuse, |_| panic!("nothing was replaced")).is_err());

        assert_eq!(program(&installed), "old");
        assert_eq!(std::fs::read_dir(dir.path().join("Applications")).unwrap().count(), 1);
    }

    #[test]
    fn a_disk_image_without_kaleido_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("image")).unwrap();
        std::fs::write(dir.path().join("image/README"), "hello").unwrap();
        let installed = bundle(&dir.path().join("Applications"), "old");
        let dmg = dir.path().join("Kaleido.dmg");
        disk_image(&dir.path().join("image"), &dmg);

        assert!(install(&dmg, &installed, &|_| Ok(()), |_| panic!("nothing was replaced")).is_err());

        assert_eq!(program(&installed), "old");
        assert_eq!(std::fs::read_dir(dir.path().join("Applications")).unwrap().count(), 1);
    }
}
