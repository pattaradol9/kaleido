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
    let mut file = std::fs::File::create(archive).with_context(|| format!("couldn't write {}", archive.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    let mut reader = response.body_mut().as_reader();
    loop {
        let n = std::io::Read::read(&mut reader, &mut buffer).context("the download was interrupted")?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
        std::io::Write::write_all(&mut file, &buffer[..n]).context("couldn't write the download")?;
    }
    file.sync_all().context("couldn't finish writing the download")?;
    if format!("{:x}", hasher.finalize()) != expected {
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
}
