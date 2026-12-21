//! Finding an `istioctl` that matches the Istio version being installed, and installing one.
//!
//! An upgrade must run with the `istioctl` of the version it moves to, so there is rarely one
//! right binary on a machine. Unless the user named a path in Preferences, the wizard looks in the
//! usual places and takes the one whose version fits; and when none does, Preferences can download
//! the release from Istio's GitHub page into a folder of Kaleido's own.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};

const REPO: &str = "istio/istio";

fn program() -> &'static str {
    if cfg!(windows) { "istioctl.exe" } else { "istioctl" }
}

/// Where Kaleido keeps the istioctl releases it installed: one folder per version.
pub fn managed_dir() -> PathBuf {
    dirs::data_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("kaleido")
        .join("istioctl")
}

/// The releases Kaleido installed, as (version, program), newest first.
pub fn installed() -> Vec<(String, PathBuf)> {
    let Ok(entries) = std::fs::read_dir(managed_dir()) else {
        return Vec::new();
    };
    let mut found: Vec<(semver::Version, String, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_str()?.to_string();
            let version = semver::Version::parse(&name).ok()?;
            let path = entry.path().join(program());
            path.is_file().then_some((version, name, path))
        })
        .collect();
    found.sort_by(|a, b| b.0.cmp(&a.0));
    found.into_iter().map(|(_, name, path)| (name, path)).collect()
}

/// The places an `istioctl` may be, in the order they are tried: Kaleido's own installs, `PATH`,
/// and the folders that Istio's installer, Homebrew and an unpacked release usually leave it in.
pub fn candidates() -> Vec<PathBuf> {
    let mut places: Vec<PathBuf> = installed().into_iter().map(|(_, path)| path).collect();
    if let Some(path) = std::env::var_os("PATH") {
        places.extend(std::env::split_paths(&path).map(|dir| dir.join(program())));
    }
    if let Some(home) = dirs::home_dir() {
        places.push(home.join(".istioctl").join("bin").join(program()));
        places.push(home.join(".local").join("bin").join(program()));
        // An unpacked release (`istio-1.31.3/bin/istioctl`), newest name last so it sorts first.
        if let Ok(entries) = std::fs::read_dir(&home) {
            let mut unpacked: Vec<PathBuf> = entries
                .flatten()
                .filter(|e| e.file_name().to_str().is_some_and(|n| n.starts_with("istio-")))
                .map(|e| e.path().join("bin").join(program()))
                .collect();
            unpacked.sort();
            unpacked.reverse();
            places.extend(unpacked);
        }
    }
    for dir in [
        "/usr/local/bin",
        "/opt/homebrew/bin",
        "/usr/local/istioctl/bin",
        "/usr/bin",
    ] {
        places.push(Path::new(dir).join(program()));
    }
    let mut seen = std::collections::HashSet::new();
    places
        .into_iter()
        .filter(|path| path.is_file())
        .filter(|path| seen.insert(std::fs::canonicalize(path).unwrap_or_else(|_| path.clone())))
        .collect()
}

/// Where the active istioctl is linked, the one folder a shell's `PATH` needs: switching versions
/// only repoints the link, the way nvm does.
pub fn shim_dir() -> PathBuf {
    managed_dir().join("bin")
}

/// The link to the active istioctl.
pub fn shim() -> PathBuf {
    shim_dir().join(program())
}

/// The program the active link leads to, when there is one.
pub fn active() -> Option<PathBuf> {
    std::fs::canonicalize(shim()).ok()
}

/// What making a version active did.
#[derive(Debug, Clone)]
pub struct Applied {
    pub version: String,
    /// The stable path every shell and Kaleido use.
    pub shim: PathBuf,
    /// The shell startup files that got the `PATH` line this time.
    pub shells: Vec<PathBuf>,
    pub downloaded: bool,
}

const PATH_BEGIN: &str = "# >>> kaleido ivm (istioctl version manager) >>>";
const PATH_END: &str = "# <<< kaleido ivm <<<";

/// Puts [`shim_dir`] first on `PATH` in the user's shells, once: a marked block in `.zshrc` and
/// `.bashrc` (whichever exist, else the one for `$SHELL`) and a file in fish's `conf.d`. Returns
/// the files it wrote.
pub fn ensure_path() -> Result<Vec<PathBuf>> {
    let home = dirs::home_dir().context("couldn't find the home folder")?;
    let dir = shim_dir();
    let shown = match dir.strip_prefix(&home) {
        Ok(rel) => format!("$HOME/{}", rel.display()),
        Err(_) => dir.display().to_string(),
    };
    let block = format!("{PATH_BEGIN}\nexport PATH=\"{shown}:$PATH\"\n{PATH_END}\n");
    let mut rcs: Vec<PathBuf> = [".zshrc", ".bashrc"]
        .iter()
        .map(|n| home.join(n))
        .filter(|p| p.is_file())
        .collect();
    let fish = home.join(".config").join("fish");
    if rcs.is_empty() && !fish.is_dir() {
        let zsh = std::env::var("SHELL").is_ok_and(|s| s.ends_with("zsh"));
        rcs.push(home.join(if zsh { ".zshrc" } else { ".bashrc" }));
    }
    let mut written = Vec::new();
    for rc in rcs {
        let text = std::fs::read_to_string(&rc).unwrap_or_default();
        if text.contains(PATH_BEGIN) {
            continue;
        }
        let sep = if text.is_empty() || text.ends_with('\n') {
            ""
        } else {
            "\n"
        };
        std::fs::write(&rc, format!("{text}{sep}\n{block}"))
            .with_context(|| format!("couldn't update {}", rc.display()))?;
        written.push(rc);
    }
    if fish.is_dir() {
        let file = fish.join("conf.d").join("kaleido-ivm.fish");
        if !file.exists() {
            std::fs::create_dir_all(fish.join("conf.d")).ok();
            std::fs::write(&file, format!("fish_add_path -g -p \"{}\"\n", dir.display()))
                .with_context(|| format!("couldn't write {}", file.display()))?;
            written.push(file);
        }
    }
    Ok(written)
}

/// Makes `path` the active istioctl: repoints the link, and sets up `PATH` for new shells.
pub fn activate(path: &Path) -> Result<Applied> {
    let target = std::fs::canonicalize(path).with_context(|| format!("{} doesn't exist", path.display()))?;
    let out = std::process::Command::new(&target)
        .args(["version", "--remote=false", "-o", "json"])
        .output()
        .context("that istioctl doesn't run")?;
    let version = super::istio::client_version_from(&String::from_utf8_lossy(&out.stdout))
        .filter(|_| out.status.success())
        .context("that istioctl doesn't run on this machine")?;
    std::fs::create_dir_all(shim_dir()).context("couldn't create Kaleido's istioctl folder")?;
    let link = shim();
    let staged = shim_dir().join(format!(".{}.new", program()));
    let _ = std::fs::remove_file(&staged);
    #[cfg(unix)]
    std::os::unix::fs::symlink(&target, &staged).context("couldn't create the link")?;
    #[cfg(not(unix))]
    std::fs::copy(&target, &staged).context("couldn't copy istioctl")?;
    std::fs::rename(&staged, &link).context("couldn't switch the active istioctl")?;
    let shells = ensure_path()?;
    Ok(Applied {
        version,
        shim: link,
        shells,
        downloaded: false,
    })
}

/// Downloads a release and makes it the active one.
pub fn install_and_activate(version: &str) -> Result<Applied> {
    let (_, path) = install(version)?;
    Ok(Applied {
        downloaded: true,
        ..activate(&path)?
    })
}

/// The stable releases listed on github.com/istio/istio/releases, newest first.
pub fn releases() -> Result<Vec<String>> {
    let url = format!("https://api.github.com/repos/{REPO}/releases?per_page=100");
    let text = agent(Duration::from_secs(60))
        .get(&url)
        .header("User-Agent", USER_AGENT)
        .header("Accept", "application/vnd.github+json")
        .call()
        .context("couldn't reach GitHub")?
        .body_mut()
        .read_to_string()
        .context("couldn't read the releases from GitHub")?;
    let json: serde_json::Value = serde_json::from_str(&text).context("GitHub sent releases we can't read")?;
    let mut versions: Vec<semver::Version> = json
        .as_array()
        .context("GitHub sent releases we can't read")?
        .iter()
        .filter(|r| r["draft"] != true && r["prerelease"] != true)
        .filter_map(|r| r["tag_name"].as_str())
        .filter_map(|tag| semver::Version::parse(tag.trim_start_matches('v')).ok())
        .filter(|v| v.pre.is_empty())
        .collect();
    versions.sort_by(|a, b| b.cmp(a));
    versions.dedup();
    Ok(versions.iter().map(ToString::to_string).collect())
}

/// Whether Kaleido installed `path` itself, into its own folder.
pub fn is_managed(path: &Path) -> bool {
    let base = std::fs::canonicalize(managed_dir()).unwrap_or_else(|_| managed_dir());
    std::fs::canonicalize(path).is_ok_and(|p| p.starts_with(&base))
}

/// What else points at `path`: Preferences, when it names this program as the istioctl binary, and
/// any `istioctl` link in a folder on `PATH` or the usual places that leads to it.
pub fn references(path: &Path, configured: &str) -> Vec<String> {
    let canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let same = |other: &Path| std::fs::canonicalize(other).is_ok_and(|c| c == canon);
    let mut found = Vec::new();
    let configured = configured.trim();
    if !configured.is_empty() {
        let named = Path::new(configured);
        let hit = if named.components().count() > 1 {
            named == path || same(named)
        } else {
            std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|dir| same(&dir.join(configured))))
        };
        if hit {
            found.push("Preferences > Istio uses it as the istioctl binary".to_string());
        }
    }
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    if let Some(home) = dirs::home_dir() {
        dirs.push(home.join(".local").join("bin"));
        dirs.push(home.join(".istioctl").join("bin"));
    }
    dirs.extend(["/usr/local/bin", "/opt/homebrew/bin", "/usr/bin"].map(PathBuf::from));
    dirs.push(shim_dir());
    let mut seen = std::collections::HashSet::new();
    for dir in dirs {
        let link = dir.join(program());
        if link != path && seen.insert(link.clone()) && link.is_symlink() && same(&link) {
            found.push(format!("{} is a link to it", link.display()));
        }
    }
    found
}

/// Deletes an istioctl. Refused while something still points at it. One Kaleido installed goes
/// with its whole version folder; any other only loses the program itself.
pub fn remove(path: &Path, configured: &str) -> Result<String> {
    let refs = references(path, configured);
    if !refs.is_empty() {
        bail!("{} is still in use: {}", path.display(), refs.join("; "));
    }
    let managed = path
        .parent()
        .filter(|dir| dir.parent().is_some_and(|up| up == managed_dir()))
        .filter(|_| is_managed(path));
    match managed {
        Some(dir) => {
            std::fs::remove_dir_all(dir).with_context(|| format!("couldn't remove {}", dir.display()))?;
        }
        None => match std::fs::remove_file(path) {
            Ok(()) => {}
            // A program in a folder like /usr/local/bin belongs to root: the system asks for the
            // password in its own dialog, and Kaleido never sees it.
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => remove_as_admin(path)?,
            Err(e) => return Err(e).with_context(|| format!("couldn't remove {}", path.display())),
        },
    }
    Ok(format!("Removed {}", path.display()))
}

/// The macOS script that removes the file named by its first argument, with administrator rights.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const ADMIN_REMOVE_SCRIPT: &str = "on run argv\n\
do shell script \"rm -f -- \" & quoted form of (item 1 of argv) with administrator privileges\n\
end run";

/// Deletes a file with administrator rights, through the system's own password dialog: polkit's
/// `pkexec` on Linux, the standard authorisation prompt of `osascript` on macOS.
fn remove_as_admin(path: &Path) -> Result<()> {
    let text = path.to_str().context("the path isn't text")?;
    let status = if cfg!(target_os = "macos") {
        // The path goes in as an argument, never into the script text, so no quote or newline in
        // a file name can change what AppleScript runs.
        std::process::Command::new("osascript")
            .args(["-e", ADMIN_REMOVE_SCRIPT, text])
            .output()
    } else if cfg!(target_os = "linux") {
        std::process::Command::new("pkexec")
            .args(["rm", "-f", "--", text])
            .output()
    } else {
        bail!(
            "{} needs administrator rights to remove; delete it yourself",
            path.display()
        );
    }
    .context("couldn't ask for administrator rights (is pkexec installed?)")?;
    if !status.status.success() {
        bail!(
            "{} wasn't removed: administrator rights were refused or the password dialog was closed",
            path.display()
        );
    }
    Ok(())
}

/// A usable `istioctl` and the version it reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub path: PathBuf,
    pub version: String,
}

/// Asks `path` for its own version. `None` when it doesn't run or answers with something else.
pub async fn probe(path: &Path) -> Option<String> {
    let run = tokio::process::Command::new(path)
        .args(["version", "--remote=false", "-o", "json"])
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(Duration::from_secs(10), run).await.ok()?.ok()?;
    out.status
        .success()
        .then(|| super::istio::client_version_from(&String::from_utf8_lossy(&out.stdout)))
        .flatten()
}

/// Every `istioctl` on this machine that runs, with its version.
pub async fn scan() -> Vec<Found> {
    scan_in(candidates()).await
}

async fn scan_in(places: Vec<PathBuf>) -> Vec<Found> {
    let mut found = Vec::new();
    for path in places {
        if let Some(version) = probe(&path).await {
            found.push(Found { path, version });
        }
    }
    found
}

/// The `istioctl` for installing `target`: the first one of the same minor version, or failing
/// that the first one that runs, so the error can say which version it found.
pub async fn find(target: &str) -> Option<Found> {
    find_in(candidates(), target).await
}

async fn find_in(places: Vec<PathBuf>, target: &str) -> Option<Found> {
    let mut first = None;
    for path in places {
        let Some(version) = probe(&path).await else { continue };
        let found = Found { path, version };
        if super::istio::client_mismatch(&found.version, target).is_none() {
            return Some(found);
        }
        first.get_or_insert(found);
    }
    first
}

/// A version that can safely go into a URL and a folder name.
fn checked(version: &str) -> Result<&str> {
    let version = version.trim().trim_start_matches('v');
    semver::Version::parse(version).with_context(|| format!("{version:?} isn't an Istio version such as 1.31.3"))?;
    Ok(version)
}

/// The release archive of `istioctl` for this machine.
fn archive_name(version: &str) -> Result<String> {
    let platform = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => "linux-amd64",
        ("linux", "aarch64") => "linux-arm64",
        ("macos", "x86_64") => "osx",
        ("macos", "aarch64") => "osx-arm64",
        (os, arch) => bail!(
            "Kaleido can't install istioctl on {os} ({arch}) yet. Download it from github.com/{REPO}/releases/tag/{version} \
             and set its path above."
        ),
    };
    Ok(format!("istioctl-{version}-{platform}.tar.gz"))
}

fn agent(whole: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(whole))
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .build()
        .into()
}

const USER_AGENT: &str = concat!("kaleido/", env!("CARGO_PKG_VERSION"));

/// The newest stable Istio release.
pub fn latest_version() -> Result<String> {
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let text = agent(Duration::from_secs(60))
        .get(&url)
        .header("User-Agent", USER_AGENT)
        .header("Accept", "application/vnd.github+json")
        .call()
        .context("couldn't reach GitHub")?
        .body_mut()
        .read_to_string()
        .context("couldn't read the release from GitHub")?;
    let json: serde_json::Value = serde_json::from_str(&text).context("GitHub sent a release we can't read")?;
    let tag = json["tag_name"].as_str().context("GitHub's release has no version")?;
    Ok(checked(tag)?.to_string())
}

/// Downloads `istioctl` `version` (the newest release when it is empty) into [`managed_dir`],
/// after checking the archive against the checksum Istio publishes beside it. Returns the version
/// and the path of the program.
pub fn install(version: &str) -> Result<(String, PathBuf)> {
    let version = if version.trim().is_empty() {
        latest_version()?
    } else {
        checked(version)?.to_string()
    };
    let name = archive_name(&version)?;
    let base = format!("https://github.com/{REPO}/releases/download/{version}/{name}");
    let get = |url: &str, whole| {
        agent(whole)
            .get(url)
            .header("User-Agent", USER_AGENT)
            .call()
            .with_context(|| format!("couldn't download {url}"))
    };

    let expected = get(&format!("{base}.sha256"), Duration::from_secs(60))?
        .body_mut()
        .read_to_string()
        .context("couldn't read the checksum")?;
    let expected = expected
        .split_whitespace()
        .next()
        .filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()))
        .context("Istio's checksum file isn't a SHA-256 hash, so Kaleido won't install the download")?
        .to_ascii_lowercase();

    let dir = managed_dir().join(&version);
    std::fs::create_dir_all(&dir).with_context(|| format!("couldn't create {}", dir.display()))?;
    let archive = dir.join(format!("{name}.part"));
    let outcome = download_and_unpack(get(&base, Duration::from_secs(30 * 60))?, &archive, &expected, &dir);
    let _ = std::fs::remove_file(&archive);
    let path = outcome?;

    // Run it once: a file that doesn't start is not an install.
    let out = std::process::Command::new(&path)
        .args(["version", "--remote=false", "-o", "json"])
        .output()
        .context("the downloaded istioctl doesn't run")?;
    let reported = super::istio::client_version_from(&String::from_utf8_lossy(&out.stdout));
    if !out.status.success() || reported.is_none() {
        let _ = std::fs::remove_file(&path);
        bail!("the downloaded istioctl doesn't run on this machine");
    }
    Ok((version, path))
}

fn download_and_unpack(
    mut response: ureq::http::Response<ureq::Body>,
    archive: &Path,
    expected: &str,
    dir: &Path,
) -> Result<PathBuf> {
    use sha2::{Digest, Sha256};
    const MAX_ARCHIVE_BYTES: u64 = 512 * 1024 * 1024;
    let mut file = std::fs::File::create(archive).with_context(|| format!("couldn't write {}", archive.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    let mut reader = response.body_mut().as_reader();
    let mut total = 0u64;
    loop {
        let n = std::io::Read::read(&mut reader, &mut buffer).context("the download was interrupted")?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > MAX_ARCHIVE_BYTES {
            bail!("the istioctl download is larger than expected, so it was thrown away");
        }
        hasher.update(&buffer[..n]);
        std::io::Write::write_all(&mut file, &buffer[..n]).context("couldn't write the download")?;
    }
    file.sync_all().context("couldn't finish writing the download")?;
    if hex::encode(hasher.finalize()) != expected {
        bail!("the download doesn't match Istio's checksum, so it was thrown away");
    }

    let tarball = std::fs::File::open(archive).context("couldn't read the download")?;
    let mut tarball = tar::Archive::new(flate2::read::GzDecoder::new(tarball));
    let target = dir.join(program());
    let staged = dir.join(format!("{}.part", program()));
    for entry in tarball.entries().context("the download isn't a tarball")? {
        let mut entry = entry.context("the download isn't a tarball")?;
        let is_program = entry.header().entry_type().is_file()
            && entry
                .path()
                .ok()
                .and_then(|p| p.file_name().map(|n| n == program()))
                .unwrap_or(false);
        if !is_program {
            continue;
        }
        let mut out = std::fs::File::create(&staged).context("couldn't write istioctl")?;
        std::io::copy(&mut entry, &mut out).context("couldn't unpack istioctl")?;
        out.sync_all().context("couldn't finish writing istioctl")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755))
                .context("couldn't make istioctl runnable")?;
        }
        std::fs::rename(&staged, &target).with_context(|| format!("couldn't save {}", target.display()))?;
        return Ok(target);
    }
    bail!("the download has no istioctl in it")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_admin_removal_script_takes_the_path_as_an_argument() {
        // A file name with quotes or a newline must never be spliced into the script text.
        assert!(ADMIN_REMOVE_SCRIPT.contains("(item 1 of argv)"));
        assert!(ADMIN_REMOVE_SCRIPT.contains("with administrator privileges"));
    }

    #[test]
    fn only_a_version_can_name_a_release() {
        assert_eq!(checked("1.31.3").unwrap(), "1.31.3");
        assert_eq!(checked(" v1.31.3 ").unwrap(), "1.31.3");
        assert_eq!(checked("1.32.0-beta.1").unwrap(), "1.32.0-beta.1");
        // Goes into a URL and a folder name: anything else is refused.
        assert!(checked("../../etc").is_err());
        assert!(checked("1.31.3/../x").is_err());
        assert!(checked("1.31").is_err());
        assert!(checked("").is_err());
    }

    #[test]
    fn archives_are_named_as_istio_names_them() {
        let name = archive_name("1.31.3");
        if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
            assert_eq!(name.unwrap(), "istioctl-1.31.3-linux-amd64.tar.gz");
        } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
            assert_eq!(name.unwrap(), "istioctl-1.31.3-linux-arm64.tar.gz");
        } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            assert_eq!(name.unwrap(), "istioctl-1.31.3-osx-arm64.tar.gz");
        }
    }

    /// A program that answers `istioctl version` as `version` would.
    #[cfg(unix)]
    fn fake(dir: &Path, name: &str, version: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        let script = format!("#!/bin/sh\necho '{{\"clientVersion\":{{\"version\":\"{version}\"}}}}'\n");
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_istioctl_that_fits_the_target_is_taken() {
        let dir = std::env::temp_dir().join(format!("kaleido-istioctl-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let old = fake(&dir, "old", "1.30.4");
        let new = fake(&dir, "new", "1.31.0");
        let broken = dir.join("missing");
        let places = vec![broken.clone(), old.clone(), new.clone()];

        // The 1.31 one, though a 1.30 one comes first, and a missing file is passed over.
        let found = find_in(places.clone(), "1.31.3").await.unwrap();
        assert_eq!((found.path, found.version), (new.clone(), "1.31.0".to_string()));
        // None fits: the first that runs is returned, so the error can name its version.
        let found = find_in(places.clone(), "1.32.1").await.unwrap();
        assert_eq!((found.path, found.version), (old.clone(), "1.30.4".to_string()));
        assert!(find_in(vec![broken], "1.31.3").await.is_none());
        assert_eq!(scan_in(places).await.len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn managed_paths_and_program_name_are_under_kaleido_istioctl() {
        assert!(managed_dir().ends_with("kaleido/istioctl"));
        assert!(shim_dir().ends_with("kaleido/istioctl/bin"));
        assert!(shim().ends_with(format!("kaleido/istioctl/bin/{}", program())));
        let _ = installed();
        let _ = active();
        let _ = candidates();
    }

    #[cfg(unix)]
    #[test]
    fn references_and_remove_protect_pointed_binaries_and_delete_unreferenced_files() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("kaleido-istioctl-ref-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join(program());
        std::fs::write(&bin, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();

        assert!(!is_managed(&bin));
        let refs = references(&bin, &bin.to_string_lossy());
        assert!(refs.iter().any(|r| r.contains("Preferences")));
        assert!(remove(&bin, &bin.to_string_lossy()).is_err());

        assert!(references(&bin, "").is_empty());
        let msg = remove(&bin, "").unwrap();
        assert!(msg.contains("Removed"));
        assert!(!bin.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn download_and_unpack_verifies_checksum_and_extracts_istioctl() {
        use sha2::{Digest, Sha256};
        let dir = std::env::temp_dir().join(format!("kaleido-istioctl-unpack-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let make_tarball = |entry_name: &str, payload: &[u8]| -> Vec<u8> {
            let gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            let mut tar = tar::Builder::new(gz);
            let mut header = tar::Header::new_gnu();
            header.set_size(payload.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            tar.append_data(&mut header, entry_name, payload).unwrap();
            let gz = tar.into_inner().unwrap();
            gz.finish().unwrap()
        };

        let archive = dir.join("istioctl.tar.gz.part");
        let payload = b"#!/bin/sh\necho ok\n";
        let bytes = make_tarball("istio-1.31.3/bin/istioctl", payload);
        let expected = hex::encode(Sha256::digest(&bytes));

        // Checksum mismatch fails and does not create target binary.
        let bad_resp = ureq::http::Response::new(ureq::Body::builder().data(bytes.clone()));
        let err = download_and_unpack(bad_resp, &archive, &"0".repeat(64), &dir).unwrap_err();
        assert!(err.to_string().contains("checksum"));
        assert!(!dir.join(program()).exists());

        // Matching checksum extracts istioctl with runnable permissions.
        let ok_resp = ureq::http::Response::new(ureq::Body::builder().data(bytes));
        let out = download_and_unpack(ok_resp, &archive, &expected, &dir).unwrap();
        assert_eq!(out, dir.join(program()));
        assert_eq!(std::fs::read(&out).unwrap(), payload);

        // Tarball without istioctl returns a clear error.
        let empty_tar = make_tarball("README.md", b"hello");
        let empty_hash = hex::encode(Sha256::digest(&empty_tar));
        let empty_resp = ureq::http::Response::new(ureq::Body::builder().data(empty_tar));
        let err = download_and_unpack(empty_resp, &archive, &empty_hash, &dir).unwrap_err();
        assert!(err.to_string().contains("no istioctl"));

        // Non-tarball bytes return a clear error.
        let garbage = b"not a tarball".to_vec();
        let garbage_hash = hex::encode(Sha256::digest(&garbage));
        let garbage_resp = ureq::http::Response::new(ureq::Body::builder().data(garbage));
        assert!(download_and_unpack(garbage_resp, &archive, &garbage_hash, &dir).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn probe_handles_failing_and_invalid_json_binaries() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("kaleido-istioctl-probe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let fail_bin = dir.join("fail");
        std::fs::write(&fail_bin, "#!/bin/sh\nexit 1\n").unwrap();
        std::fs::set_permissions(&fail_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(probe(&fail_bin).await.is_none());

        let bad_json = dir.join("badjson");
        std::fs::write(&bad_json, "#!/bin/sh\necho 'not-json'\n").unwrap();
        std::fs::set_permissions(&bad_json, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(probe(&bad_json).await.is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
