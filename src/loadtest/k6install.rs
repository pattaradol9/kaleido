//! Installing a `k6` of Kaleido's own: the releases Kaleido downloaded into its folder, the ones
//! it can see on this machine, and the way to download one from github.com/grafana/k6, checked
//! against its published SHA-256.
//!
//! Preferences > Load testing lists what was found and installs what is missing. Unlike istioctl,
//! nothing outside Kaleido runs k6, so there is no `PATH` setup: Kaleido runs the program it picked
//! by its own path.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};

const REPO: &str = "grafana/k6";

fn program() -> &'static str {
    if cfg!(windows) { "k6.exe" } else { "k6" }
}

/// Where Kaleido keeps the k6 releases it installed: one folder per version.
pub fn managed_dir() -> PathBuf {
    dirs::data_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("kaleido")
        .join("k6")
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

/// Whether Kaleido installed `path` itself, into its own folder.
pub fn is_managed(path: &Path) -> bool {
    let base = std::fs::canonicalize(managed_dir()).unwrap_or_else(|_| managed_dir());
    std::fs::canonicalize(path).is_ok_and(|p| p.starts_with(&base))
}

/// The places a `k6` may be, in the order they are tried: Kaleido's own installs, `PATH`, and the
/// folders that Homebrew and an unpacked release usually leave it in. Preferences' configured path
/// comes first and is checked before this list.
pub fn candidates() -> Vec<PathBuf> {
    let mut places: Vec<PathBuf> = installed().into_iter().map(|(_, path)| path).collect();
    if let Some(path) = std::env::var_os("PATH") {
        places.extend(std::env::split_paths(&path).map(|dir| dir.join(program())));
    }
    for dir in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"] {
        places.push(Path::new(dir).join(program()));
    }
    if cfg!(windows) {
        places.push(PathBuf::from(r"C:\Program Files\k6").join(program()));
    }
    let mut seen = std::collections::HashSet::new();
    places
        .into_iter()
        .filter(|path| path.is_file())
        .filter(|path| seen.insert(std::fs::canonicalize(path).unwrap_or_else(|_| path.clone())))
        .collect()
}

/// A `k6` that runs on this machine, and the version it reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub path: PathBuf,
    pub version: String,
}

/// Reads the version out of `k6 version`'s answer, such as `2.4.0`.
fn version_from(stdout: &[u8]) -> Option<String> {
    String::from_utf8_lossy(stdout)
        .split_whitespace()
        .find_map(|word| word.strip_prefix('v'))
        .map(str::to_string)
}

/// Asks `path` for its own version. `None` when it doesn't run or answers with something else.
pub async fn probe(path: &Path) -> Option<String> {
    let run = tokio::process::Command::new(path)
        .arg("version")
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(Duration::from_secs(15), run).await.ok()?.ok()?;
    out.status.success().then(|| version_from(&out.stdout)).flatten()
}

/// Every `k6` on this machine that runs, with its version.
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

/// A version that can safely go into a URL and a folder name.
fn checked(version: &str) -> Result<&str> {
    let version = version.trim().trim_start_matches('v');
    semver::Version::parse(version).with_context(|| format!("{version:?} isn't a k6 version such as 2.4.0"))?;
    Ok(version)
}

/// The release archive of k6 for this machine: `(name, is_tarball)`.
fn archive(version: &str) -> Result<(String, bool)> {
    let (platform, tarball) = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => ("linux-amd64", true),
        ("linux", "aarch64") => ("linux-arm64", true),
        ("macos", "x86_64") => ("macos-amd64", false),
        ("macos", "aarch64") => ("macos-arm64", false),
        ("windows", "x86_64") => ("windows-amd64", false),
        (os, arch) => bail!(
            "Kaleido can't install k6 on {os} ({arch}) yet. Download it from github.com/{REPO}/releases \
             and set its path in Preferences > Load testing."
        ),
    };
    let extension = if tarball { "tar.gz" } else { "zip" };
    Ok((format!("k6-v{version}-{platform}.{extension}"), tarball))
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

/// The checksums file a release publishes beside its archives: one `hash  name` per line.
fn checksum_in(text: &str, name: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let mut words = line.split_whitespace();
        let hash = words.next()?;
        let file = words.next()?;
        let fit = file == name && hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit());
        fit.then(|| hash.to_ascii_lowercase())
    })
}

/// The newest stable k6 release.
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

/// The stable releases listed on github.com/grafana/k6/releases, newest first.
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

/// Downloads k6 `version` (the newest release when it is empty) into [`managed_dir`], after
/// checking the archive against the checksum k6 publishes beside it. Returns the version and the
/// path of the program.
pub fn install(version: &str) -> Result<(String, PathBuf)> {
    let version = if version.trim().is_empty() {
        latest_version()?
    } else {
        checked(version)?.to_string()
    };
    let (name, tarball) = archive(&version)?;
    let base = format!("https://github.com/{REPO}/releases/download/v{version}");
    let get = |url: &str, whole| {
        agent(whole)
            .get(url)
            .header("User-Agent", USER_AGENT)
            .call()
            .with_context(|| format!("couldn't download {url}"))
    };

    let list = get(&format!("{base}/k6-v{version}-checksums.txt"), Duration::from_secs(60))?
        .body_mut()
        .read_to_string()
        .context("couldn't read the checksums")?;
    let expected = checksum_in(&list, &name)
        .context("k6's checksums have no entry for this machine's archive, so Kaleido won't install the download")?;

    let dir = managed_dir().join(&version);
    std::fs::create_dir_all(&dir).with_context(|| format!("couldn't create {}", dir.display()))?;
    let archive_path = dir.join(format!("{name}.part"));
    let response = get(&format!("{base}/{name}"), Duration::from_secs(30 * 60))?;
    let outcome = download_and_unpack(response, &archive_path, &expected, &dir, tarball);
    let _ = std::fs::remove_file(&archive_path);
    let path = outcome?;

    // Run it once: a file that doesn't start is not an install.
    let out = std::process::Command::new(&path)
        .arg("version")
        .output()
        .context("the downloaded k6 doesn't run")?;
    if !out.status.success() || version_from(&out.stdout).is_none() {
        let _ = std::fs::remove_file(&path);
        bail!("the downloaded k6 doesn't run on this machine");
    }
    Ok((version, path))
}

/// Downloads the response into `archive`, checking it against `expected`, then unpacks the one
/// program it holds into `dir`.
fn download_and_unpack(
    mut response: ureq::http::Response<ureq::Body>,
    archive: &Path,
    expected: &str,
    dir: &Path,
    tarball: bool,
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
            bail!("the k6 download is larger than expected, so it was thrown away");
        }
        hasher.update(&buffer[..n]);
        std::io::Write::write_all(&mut file, &buffer[..n]).context("couldn't write the download")?;
    }
    file.sync_all().context("couldn't finish writing the download")?;
    if hex::encode(hasher.finalize()) != expected {
        bail!("the download doesn't match k6's checksum, so it was thrown away");
    }

    let unpacked = if tarball {
        unpack_tarball(archive, dir)
    } else {
        unpack_zip(archive, dir)
    }?;
    unpacked.with_context(|| "the download has no k6 in it".to_string())
}

/// Writes the archive entry named `program` to `dir`, runnable, and returns where it went.
fn save_program(dir: &Path, source: &mut impl std::io::Read) -> Result<PathBuf> {
    let target = dir.join(program());
    let staged = dir.join(format!("{}.part", program()));
    let mut out = std::fs::File::create(&staged).context("couldn't write k6")?;
    std::io::copy(source, &mut out).context("couldn't unpack k6")?;
    out.sync_all().context("couldn't finish writing k6")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755))
            .context("couldn't make k6 runnable")?;
    }
    std::fs::rename(&staged, &target).with_context(|| format!("couldn't save {}", target.display()))?;
    Ok(target)
}

/// The one `program` inside a `.tar.gz`.
fn unpack_tarball(archive: &Path, dir: &Path) -> Result<Option<PathBuf>> {
    let tarball = std::fs::File::open(archive).context("couldn't read the download")?;
    let mut tarball = tar::Archive::new(flate2::read::GzDecoder::new(tarball));
    for entry in tarball.entries().context("the download isn't a tarball")? {
        let mut entry = entry.context("the download isn't a tarball")?;
        let is_program = entry.header().entry_type().is_file()
            && entry
                .path()
                .ok()
                .and_then(|p| p.file_name().map(|n| n == program()))
                .unwrap_or(false);
        if is_program {
            return Ok(Some(save_program(dir, &mut entry)?));
        }
    }
    Ok(None)
}

/// The one `program` inside a `.zip`.
fn unpack_zip(archive: &Path, dir: &Path) -> Result<Option<PathBuf>> {
    let file = std::fs::File::open(archive).context("couldn't read the download")?;
    let mut zip = zip::ZipArchive::new(file).context("the download isn't a zip")?;
    for index in 0..zip.len() {
        let mut entry = zip.by_index(index).context("the download isn't a zip")?;
        let is_program = entry.is_file()
            && Path::new(entry.name()?.as_ref())
                .file_name()
                .is_some_and(|n| n == program());
        if is_program {
            return Ok(Some(save_program(dir, &mut entry)?));
        }
    }
    Ok(None)
}

/// What else points at `path`: the one Preferences names as the k6 binary.
fn in_use(path: &Path, configured: &str) -> Option<&'static str> {
    let configured = configured.trim();
    if configured.is_empty() {
        return None;
    }
    let canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let named = Path::new(configured);
    let hit = if named.components().count() > 1 {
        named == path || std::fs::canonicalize(named).is_ok_and(|c| c == canon)
    } else {
        std::env::var_os("PATH").is_some_and(|paths| {
            std::env::split_paths(&paths)
                .any(|dir| std::fs::canonicalize(dir.join(configured)).is_ok_and(|c| c == canon))
        })
    };
    hit.then_some("Preferences > Load testing uses it as the k6 binary")
}

/// Deletes a k6. Refused while Preferences still names it. One Kaleido installed goes with its
/// whole version folder; any other only loses the program itself.
pub fn remove(path: &Path, configured: &str) -> Result<String> {
    if let Some(why) = in_use(path, configured) {
        bail!("{} is still in use: {}", path.display(), why);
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
            // The system's own programs belong to root: Kaleido never asks for a password itself.
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                bail!(
                    "{} needs administrator rights to remove; delete it yourself",
                    path.display()
                );
            }
            Err(e) => return Err(e).with_context(|| format!("couldn't remove {}", path.display())),
        },
    }
    Ok(format!("Removed {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_version_can_name_a_release() {
        assert_eq!(checked("2.4.0").unwrap(), "2.4.0");
        assert_eq!(checked(" v2.4.0 ").unwrap(), "2.4.0");
        // Goes into a URL and a folder name: anything else is refused.
        assert!(checked("../../etc").is_err());
        assert!(checked("2.4.0/../x").is_err());
        assert!(checked("2.4").is_err());
        assert!(checked("").is_err());
    }

    #[test]
    fn archives_are_named_as_k6_names_them() {
        let (name, tarball) = archive("2.4.0").unwrap();
        if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
            assert_eq!((name.as_str(), tarball), ("k6-v2.4.0-linux-amd64.tar.gz", true));
        } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
            assert_eq!((name.as_str(), tarball), ("k6-v2.4.0-linux-arm64.tar.gz", true));
        } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            assert_eq!((name.as_str(), tarball), ("k6-v2.4.0-macos-arm64.zip", false));
        } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
            assert_eq!((name.as_str(), tarball), ("k6-v2.4.0-macos-amd64.zip", false));
        } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
            assert_eq!((name.as_str(), tarball), ("k6-v2.4.0-windows-amd64.zip", false));
        }
    }

    #[test]
    fn the_checksum_of_this_machines_archive_is_found() {
        let text = "abc  k6-v2.4.0-linux-amd64.deb\n\
                    25f2817218a45f3d9182e3302b09fb0fc1c138811b1314b36549121f1c79b84f  k6-v2.4.0-linux-amd64.tar.gz\n\
                    7bb415f59d81ad649a86f6da6b3e1bd2e4e64e84909deef13e9bca70608abccb  k6-v2.4.0-linux-arm64.tar.gz\n";
        assert_eq!(
            checksum_in(text, "k6-v2.4.0-linux-amd64.tar.gz").as_deref(),
            Some("25f2817218a45f3d9182e3302b09fb0fc1c138811b1314b36549121f1c79b84f")
        );
        assert_eq!(checksum_in(text, "k6-v2.4.0-windows-amd64.zip"), None);
        // A hash that isn't SHA-256 is not trusted.
        assert_eq!(
            checksum_in("short  k6-v2.4.0-linux-amd64.tar.gz", "k6-v2.4.0-linux-amd64.tar.gz"),
            None
        );
    }

    /// A program that answers `k6 version` as `version` would.
    #[cfg(unix)]
    fn fake(dir: &Path, name: &str, version: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        let script = format!("#!/bin/sh\necho 'k6 v{version} (go1.24.x, linux/amd64)'\n");
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_versions_of_every_k6_that_runs_are_scanned() {
        let dir = std::env::temp_dir().join(format!("kaleido-k6-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let good = fake(&dir, "good", "2.4.0");
        let broken = dir.join("missing");
        assert_eq!(
            probe(&good).await.as_deref(),
            Some("2.4.0"),
            "the version is read out of `k6 version`"
        );
        assert_eq!(probe(&broken).await, None);
        let scanned = scan_in(vec![broken.clone(), good.clone()]).await;
        assert_eq!(
            scanned,
            [Found {
                path: good,
                version: "2.4.0".into()
            }],
            "a missing file is passed over"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
