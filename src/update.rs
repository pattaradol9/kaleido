//! Checks the project's GitHub releases for a newer version, downloads its archive for this
//! platform, and on Linux installs it over the running binary after checking GitHub's checksum.
//! Elsewhere the archive is saved to the Downloads folder and shown in the file manager.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use eframe::egui;
use semver::Version;
use serde::Deserialize;

use crate::task::Task;

/// The GitHub repository whose releases are checked.
pub const REPO: &str = "pattaradol9/kaleido";
/// The Rust target this build was compiled for, such as `x86_64-unknown-linux-gnu`. Set by build.rs.
const TARGET: &str = env!("KALEIDO_TARGET");
const USER_AGENT: &str = concat!("kaleido/", env!("CARGO_PKG_VERSION"));

/// Prefer the native Apple Silicon package even when this copy is an Intel build under Rosetta.
fn update_target() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        let translated = if cfg!(target_arch = "x86_64") {
            unsafe extern "C" {
                fn sysctlbyname(
                    name: *const std::ffi::c_char,
                    old: *mut std::ffi::c_void,
                    len: *mut usize,
                    new: *mut std::ffi::c_void,
                    new_len: usize,
                ) -> std::ffi::c_int;
            }
            let mut value: std::ffi::c_int = 0;
            let mut len = std::mem::size_of_val(&value);
            // Apple's documented Rosetta check. Older Intel systems do not have this key.
            let result = unsafe {
                sysctlbyname(
                    c"sysctl.proc_translated".as_ptr(),
                    (&mut value as *mut std::ffi::c_int).cast(),
                    &mut len,
                    std::ptr::null_mut(),
                    0,
                )
            };
            result == 0 && value == 1
        } else {
            false
        };
        native_update_target(TARGET, translated)
    }
    #[cfg(not(target_os = "macos"))]
    {
        native_update_target(TARGET, false)
    }
}

fn native_update_target(build: &str, translated: bool) -> &str {
    if build == "x86_64-apple-darwin" && translated {
        "aarch64-apple-darwin"
    } else {
        build
    }
}

/// An HTTP client that gives up on a stalled network instead of leaving the About dialog
/// "Checking…" or "Downloading…" forever. `whole` bounds the entire exchange, body included.
fn agent(whole: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(whole))
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .build()
        .into()
}

/// A published release, reduced to what the About dialog shows.
#[derive(Clone, Debug)]
pub struct Release {
    pub version: Version,
    /// The release's page on GitHub.
    pub page: String,
    pub notes: String,
    /// The archive for this platform, when the release has one.
    pub archive: Option<Asset>,
}

#[derive(Clone, Debug)]
pub struct Asset {
    pub name: String,
    pub url: String,
    /// GitHub's checksum for the file, as `sha256:<hex>`. Installing needs it.
    pub digest: Option<String>,
}

/// Where the update flow stands. The app keeps it between openings of the About dialog, so a
/// check or download that finishes while the dialog is closed is still there when it reopens.
#[derive(Default)]
pub enum State {
    #[default]
    Idle,
    Checking(Task<Release>),
    UpToDate,
    Available(Release),
    Downloading(Release, Task<PathBuf>),
    Downloaded(PathBuf),
    Installing(Release, Task<PathBuf>),
    /// The new binary is in place at this path; it runs after a restart.
    Installed(Release, PathBuf),
    Failed(String),
}

/// Whether this copy can install `asset` itself, rather than only download it: Linux, a checksum to
/// check against, and not an AppImage. A copy in a folder it can't write to is refused when the
/// install starts, with the reason.
pub fn can_install(asset: &Asset) -> bool {
    cfg!(target_os = "linux") && asset.digest.is_some() && std::env::var_os("APPIMAGE").is_none()
}

/// The version this build was compiled from.
pub fn current() -> Version {
    Version::parse(env!("CARGO_PKG_VERSION")).expect("the package version is valid semver")
}

impl State {
    /// Starts a check for the latest release.
    pub fn check(ctx: &egui::Context) -> State {
        State::Checking(Task::spawn(ctx, async {
            tokio::task::spawn_blocking(fetch_latest).await?
        }))
    }

    /// Starts downloading `asset` of `release` into the Downloads folder.
    pub fn download(ctx: &egui::Context, release: Release, asset: Asset) -> State {
        let dir = downloads_dir();
        State::Downloading(
            release,
            Task::spawn(ctx, async move {
                tokio::task::spawn_blocking(move || fetch(&asset, &dir)).await?
            }),
        )
    }

    /// Starts downloading `asset`, checking it against GitHub's checksum, and replacing the binary
    /// this copy runs from with it.
    pub fn install(ctx: &egui::Context, release: Release, asset: Asset) -> State {
        State::Installing(
            release,
            Task::spawn(ctx, async move {
                tokio::task::spawn_blocking(move || install_now(&asset)).await?
            }),
        )
    }

    /// Moves a finished check or download on to its next state. Call it once per frame.
    pub fn poll(&mut self) {
        *self = match std::mem::take(self) {
            State::Checking(task) => match task.take() {
                None => State::Checking(task),
                Some(Ok(release)) if release.version > current() => State::Available(release),
                Some(Ok(_)) => State::UpToDate,
                Some(Err(err)) => State::Failed(format!("{err:#}")),
            },
            State::Downloading(release, task) => match task.take() {
                None => State::Downloading(release, task),
                Some(Ok(path)) => State::Downloaded(path),
                Some(Err(err)) => State::Failed(format!("{err:#}")),
            },
            State::Installing(release, task) => match task.take() {
                None => State::Installing(release, task),
                Some(Ok(path)) => State::Installed(release, path),
                Some(Err(err)) => State::Failed(format!("{err:#}")),
            },
            other => other,
        };
    }
}

fn fetch_latest() -> Result<Release> {
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let response = agent(Duration::from_secs(60))
        .get(&url)
        .header("User-Agent", USER_AGENT)
        .header("Accept", "application/vnd.github+json")
        .call();
    let text = match response {
        Err(ureq::Error::StatusCode(404)) => anyhow::bail!("No release has been published at github.com/{REPO} yet"),
        other => other.context("couldn't reach GitHub")?,
    }
    .body_mut()
    .read_to_string()
    .context("couldn't read the release list from GitHub")?;
    parse(&text)
}

/// Reads GitHub's `releases/latest` response.
fn parse(text: &str) -> Result<Release> {
    parse_for_target(text, update_target())
}

fn parse_for_target(text: &str, target: &str) -> Result<Release> {
    #[derive(Deserialize)]
    struct Json {
        tag_name: String,
        html_url: String,
        body: Option<String>,
        assets: Vec<JsonAsset>,
    }
    #[derive(Deserialize)]
    struct JsonAsset {
        name: String,
        browser_download_url: String,
        digest: Option<String>,
    }

    let mut json: Json = serde_json::from_str(text).context("GitHub sent a release we can't read")?;
    let version = Version::parse(json.tag_name.trim_start_matches('v'))
        .with_context(|| format!("the release tag {} isn't a version", json.tag_name))?;
    // macOS users need an app bundle installer, rather than the bare executable in the tarball.
    // Match full release names so another architecture or an unrelated asset cannot win by order.
    let dmg_arch = match target {
        "aarch64-apple-darwin" => Some("aarch64"),
        "x86_64-apple-darwin" => Some("x64"),
        _ => None,
    };
    let dmg = dmg_arch.and_then(|arch| {
        json.assets
            .iter()
            .position(|a| a.name.eq_ignore_ascii_case(&format!("Kaleido_{version}_{arch}.dmg")))
    });
    let extension = if target.ends_with("windows-msvc") {
        "zip"
    } else {
        "tar.gz"
    };
    let archive_name = format!("kaleido-{}-{target}.{extension}", json.tag_name);
    let selected = dmg.or_else(|| json.assets.iter().position(|a| a.name == archive_name));
    let archive = selected.map(|i| json.assets.swap_remove(i)).map(|a| Asset {
        name: a.name,
        url: a.browser_download_url,
        digest: a.digest,
    });
    Ok(Release {
        version,
        page: json.html_url,
        notes: json.body.unwrap_or_default(),
        archive,
    })
}

/// Streams `asset` into `dir`. The bytes go to a `.part` file first, so an interrupted download
/// never leaves a file that looks complete.
fn fetch(asset: &Asset, dir: &Path) -> Result<PathBuf> {
    std::fs::create_dir_all(dir).with_context(|| format!("couldn't create {}", dir.display()))?;
    // The name comes from the network: keep only its last component, so it can't point outside
    // the Downloads folder.
    let name = Path::new(&asset.name)
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .with_context(|| format!("the release asset name {:?} isn't a file name", asset.name))?;
    #[cfg(not(test))]
    anyhow::ensure!(asset.url.starts_with("https://"), "release download must use HTTPS");
    let path = dir.join(name);
    let part = dir.join(format!("{name}.{}.part", rand::random::<u64>()));
    // Generous enough for the archive on a slow line, but a stalled transfer still ends.
    let mut response = agent(Duration::from_secs(30 * 60))
        .get(&asset.url)
        .header("User-Agent", USER_AGENT)
        .call()
        .context("couldn't download the release")?;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = options
        .open(&part)
        .with_context(|| format!("couldn't write {}", part.display()))?;
    let limit = MAX_BINARY + 1;
    let mut reader = std::io::Read::take(response.body_mut().as_reader(), limit);
    let copied = std::io::copy(&mut reader, &mut file)
        .context("the download was interrupted")
        .and_then(|bytes| {
            anyhow::ensure!(bytes <= MAX_BINARY, "the release download is too large");
            file.sync_all().context("couldn't finish writing the download")
        });
    drop(file);
    let copied = copied.and_then(|()| {
        if let Some(digest) = &asset.digest {
            let expected = digest
                .strip_prefix("sha256:")
                .context("unsupported download checksum")?;
            verify_checksum(&part, expected)?;
        }
        Ok(())
    });
    if let Err(err) = copied {
        // A partial file is of no use and would only collect in the Downloads folder.
        let _ = std::fs::remove_file(&part);
        return Err(err);
    }
    std::fs::rename(&part, &path).with_context(|| format!("couldn't save {}", path.display()))?;
    Ok(path)
}

/// Downloads `asset`, checks it against GitHub's checksum, and replaces the binary this copy runs
/// from with the one inside. The old file is swapped out by a rename, so a running copy keeps going
/// and the next start runs the new one.
///
/// Only Linux tarballs are installed this way, and only from a plain binary install. AppImages,
/// package-manager installs and other platforms are told to download instead.
fn install_now(asset: &Asset) -> Result<PathBuf> {
    if !cfg!(target_os = "linux") {
        anyhow::bail!("Installing the update is only supported on Linux for now. Download it instead.");
    }
    if std::env::var_os("APPIMAGE").is_some() {
        anyhow::bail!("This copy runs from an AppImage. Download the new AppImage instead.");
    }
    let expected = asset
        .digest
        .as_deref()
        .and_then(|d| d.strip_prefix("sha256:"))
        .context("GitHub has no checksum for this file, so Kaleido won't install it. Download it instead.")?;
    let exe = std::env::current_exe().context("couldn't find the running Kaleido")?;
    let dir = exe.parent().context("the running Kaleido has no folder")?.to_path_buf();
    let cache = dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("kaleido")
        .join("update");
    let archive = fetch(asset, &cache)?;
    let result = if is_writable(&dir) {
        verify_and_replace(&archive, expected, &dir, &exe)
    } else {
        // A package manager put this copy in a folder only root can write: ask for the password
        // through the system's own dialog, and let root put the new binary in place.
        install_as_root(&archive, expected, &cache, &exe)
    };
    let _ = std::fs::remove_file(&archive);
    result
}

/// Whether this process can create files in `dir`.
fn is_writable(dir: &Path) -> bool {
    let probe = dir.join(".kaleido-update-probe");
    match std::fs::File::create(&probe) {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// Replaces `exe` (in a root-owned folder) with the binary from `archive`, through `pkexec`, which
/// shows the system's password dialog. The archive is checked first; the script run as root is
/// fixed, and the paths are passed as arguments rather than spliced into it.
fn install_as_root(archive: &Path, expected: &str, cache: &Path, exe: &Path) -> Result<PathBuf> {
    use sha2::{Digest, Sha256};
    let binary = kaleido_from_archive(&read_verified_archive(archive, expected)?, MAX_BINARY)?;
    // The root step can't trust this file: the same user can rewrite it until root reads it. So
    // the binary's own hash goes with it, and root checks the copy it made before moving it in.
    let staged = cache.join(format!("kaleido-new-{}", rand::random::<u64>()));
    write_executable(&staged, &binary)?;
    let binary_sha256 = hex::encode(Sha256::digest(&binary));
    let status = std::process::Command::new("pkexec")
        .arg("sh")
        .arg("-c")
        .arg(ROOT_INSTALL)
        .arg("kaleido-update")
        .arg(&staged)
        .arg(exe)
        .arg(&binary_sha256)
        .status();
    let _ = std::fs::remove_file(&staged);
    let status = status.context("couldn't ask for permission to update Kaleido (is pkexec installed?)")?;
    match status.code() {
        Some(0) => Ok(exe.to_path_buf()),
        // pkexec exits with 126 when the password dialog is dismissed or refused.
        Some(126) => anyhow::bail!("The update was cancelled, so Kaleido is unchanged."),
        Some(127) => anyhow::bail!("Couldn't get permission to update Kaleido. Download it instead."),
        Some(ROOT_MISMATCH) => {
            anyhow::bail!("The new Kaleido changed while it was being installed, so Kaleido is unchanged.")
        }
        _ => anyhow::bail!(
            "Couldn't put the new Kaleido in {}. Download it instead.",
            exe.display()
        ),
    }
}

/// Run as root with `$1` the staged file, `$2` the installed path and `$3` the binary's SHA-256.
/// It copies the file into the target's folder, hashes that copy, and moves it in only on a match.
const ROOT_INSTALL: &str = r#"set -eu
install -m 0755 "$1" "$2.new"
got=$(sha256sum "$2.new" | cut -d' ' -f1)
if [ "$got" != "$3" ]; then rm -f "$2.new"; exit 3; fi
mv -f "$2.new" "$2""#;

/// The exit status `ROOT_INSTALL` uses when the copy doesn't match.
const ROOT_MISMATCH: i32 = 3;

fn verify_and_replace(archive: &Path, expected: &str, dir: &Path, exe: &Path) -> Result<PathBuf> {
    let binary = kaleido_from_archive(&read_verified_archive(archive, expected)?, MAX_BINARY)?;
    // Next to the running one, so the rename stays on one filesystem.
    let staged = dir.join(format!(".kaleido-update-{}", rand::random::<u64>()));
    write_executable(&staged, &binary)?;
    std::fs::rename(&staged, exe).with_context(|| format!("couldn't replace {}", exe.display()))?;
    Ok(exe.to_path_buf())
}

/// Reads the whole archive once and checks those exact bytes. Callers unpack these bytes, never
/// the file again, so nothing can swap the download between the check and the unpack.
fn read_verified_archive(archive: &Path, expected: &str) -> Result<Vec<u8>> {
    use sha2::{Digest, Sha256};
    let bytes = std::fs::read(archive).context("couldn't read the download")?;
    let actual = hex::encode(Sha256::digest(&bytes));
    if !actual.eq_ignore_ascii_case(expected) {
        anyhow::bail!("the download doesn't match GitHub's checksum, so it was thrown away");
    }
    Ok(bytes)
}

/// Largest `kaleido` binary accepted from an archive. A bigger one is a bomb, not a release.
const MAX_BINARY: u64 = 512 * 1024 * 1024;

/// The `kaleido` binary inside a verified tarball, checked to be a Linux program.
fn kaleido_from_archive(archive: &[u8], max: u64) -> Result<Vec<u8>> {
    let mut tarball = tar::Archive::new(flate2::read::GzDecoder::new(archive));
    for entry in tarball.entries().context("the download isn't a tarball")? {
        let mut entry = entry.context("the download isn't a tarball")?;
        let is_binary = entry.header().entry_type().is_file()
            && entry
                .path()
                .ok()
                .and_then(|p| p.file_name().map(|n| n == "kaleido"))
                .unwrap_or(false);
        if is_binary {
            let mut binary = Vec::new();
            std::io::Read::read_to_end(&mut std::io::Read::take(&mut entry, max + 1), &mut binary)
                .context("couldn't unpack the new Kaleido")?;
            anyhow::ensure!(
                binary.len() as u64 <= max,
                "the kaleido binary in the download is too large"
            );
            if !binary.starts_with(b"\x7fELF") {
                anyhow::bail!("the file in the download isn't a Linux program");
            }
            return Ok(binary);
        }
    }
    anyhow::bail!("the download has no kaleido binary in it");
}

/// Writes `bytes` to `path` and makes the file runnable. Only Linux gets here (see `install_now`).
fn write_executable(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o700).custom_flags(libc::O_NOFOLLOW);
    }
    let mut out = options.open(path).context("couldn't write the new Kaleido")?;
    std::io::Write::write_all(&mut out, bytes).context("couldn't unpack the new Kaleido")?;
    out.sync_all().context("couldn't finish writing the new Kaleido")?;
    drop(out);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
            .context("couldn't make the new Kaleido runnable")?;
    }
    Ok(())
}

fn verify_checksum(archive: &Path, expected: &str) -> Result<()> {
    use sha2::{Digest, Sha256};
    let mut file = std::fs::File::open(archive).context("couldn't read the download")?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let n = std::io::Read::read(&mut file, &mut buffer).context("couldn't read the download")?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
    }
    let actual = hex::encode(hasher.finalize());
    if !actual.eq_ignore_ascii_case(expected) {
        anyhow::bail!("the download doesn't match GitHub's checksum, so it was thrown away");
    }
    Ok(())
}

fn downloads_dir() -> PathBuf {
    dirs::download_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release_json(tag: &str) -> String {
        let target = update_target();
        let extension = if target.ends_with("windows-msvc") {
            "zip"
        } else {
            "tar.gz"
        };
        format!(
            r#"{{
                "tag_name": "{tag}",
                "html_url": "https://github.com/{REPO}/releases/tag/{tag}",
                "body": "Faster logs.",
                "assets": [
                    {{ "name": "kaleido-{tag}-unsupported-target.zip", "browser_download_url": "https://example.test/other" }},
                    {{ "name": "kaleido-{tag}-{target}.{extension}", "browser_download_url": "https://example.test/mine" }}
                ]
            }}"#
        )
    }

    #[test]
    fn parses_the_release_and_picks_this_platforms_archive() {
        let release = parse(&release_json("v0.2.0")).unwrap();
        assert_eq!(release.version, Version::new(0, 2, 0));
        assert_eq!(release.notes, "Faster logs.");
        let archive = release.archive.expect("an archive for this target");
        assert_eq!(archive.url, "https://example.test/mine");
    }

    #[test]
    fn a_release_without_this_platform_has_no_archive() {
        let text = release_json("v0.2.0").replace(update_target(), "riscv64gc-unknown-linux-gnu");
        assert!(parse(&text).unwrap().archive.is_none());
    }

    #[test]
    fn only_newer_versions_count_as_updates() {
        assert!(parse(&release_json("v99.0.0")).unwrap().version > current());
        assert!(parse(&release_json("v0.0.0")).unwrap().version <= current());
        assert!(parse(&release_json(&format!("v{}", current()))).unwrap().version <= current());
    }

    #[test]
    fn a_tag_that_is_not_a_version_is_an_error() {
        assert!(parse(&release_json("nightly")).is_err());
    }

    fn packages(names: &[&str]) -> String {
        serde_json::json!({
            "tag_name": "v1.0.32", "html_url": "https://example.test/release", "body": null,
            "assets": names.iter().map(|name| serde_json::json!({
                "name": name, "browser_download_url": format!("https://example.test/{name}")
            })).collect::<Vec<_>>()
        })
        .to_string()
    }

    #[test]
    fn mac_updates_pick_the_matching_dmg_regardless_of_asset_order() {
        let mut names = [
            "Kaleido_1.0.32_x64.dmg",
            "kaleido-v1.0.32-aarch64-apple-darwin.tar.gz",
            "Kaleido_1.0.32_aarch64.dmg",
            "kaleido-v1.0.32-x86_64-apple-darwin.tar.gz",
        ];
        for _ in 0..names.len() {
            for (target, expected) in [
                ("aarch64-apple-darwin", "Kaleido_1.0.32_aarch64.dmg"),
                ("x86_64-apple-darwin", "Kaleido_1.0.32_x64.dmg"),
            ] {
                assert_eq!(
                    parse_for_target(&packages(&names), target)
                        .unwrap()
                        .archive
                        .unwrap()
                        .name,
                    expected
                );
            }
            names.rotate_left(1);
        }
    }

    #[test]
    fn rosetta_updates_migrate_to_apple_silicon() {
        assert_eq!(
            native_update_target("x86_64-apple-darwin", true),
            "aarch64-apple-darwin"
        );
        assert_eq!(
            native_update_target("x86_64-apple-darwin", false),
            "x86_64-apple-darwin"
        );
        assert_eq!(
            native_update_target("aarch64-apple-darwin", false),
            "aarch64-apple-darwin"
        );
        assert_eq!(
            native_update_target("x86_64-unknown-linux-gnu", true),
            "x86_64-unknown-linux-gnu"
        );
    }

    #[test]
    fn mac_updates_never_fall_back_to_another_architecture() {
        assert!(
            parse_for_target(
                &packages(&["Kaleido_1.0.32_x64.dmg", "kaleido-v1.0.32-x86_64-apple-darwin.tar.gz"]),
                "aarch64-apple-darwin"
            )
            .unwrap()
            .archive
            .is_none()
        );
        let legacy = "kaleido-v1.0.32-aarch64-apple-darwin.tar.gz";
        assert_eq!(
            parse_for_target(&packages(&[legacy]), "aarch64-apple-darwin")
                .unwrap()
                .archive
                .unwrap()
                .name,
            legacy
        );
    }

    #[test]
    fn windows_and_linux_keep_their_matching_archives() {
        let names = [
            "kaleido-v1.0.32-x86_64-pc-windows-msvc.zip",
            "kaleido-v1.0.32-aarch64-pc-windows-msvc.zip",
            "kaleido-v1.0.32-x86_64-unknown-linux-gnu.tar.gz",
            "kaleido-v1.0.32-aarch64-unknown-linux-gnu.tar.gz",
        ];
        for (target, name) in [
            "x86_64-pc-windows-msvc",
            "aarch64-pc-windows-msvc",
            "x86_64-unknown-linux-gnu",
            "aarch64-unknown-linux-gnu",
        ]
        .iter()
        .zip(names)
        {
            assert_eq!(
                parse_for_target(&packages(&names), target)
                    .unwrap()
                    .archive
                    .unwrap()
                    .name,
                name
            );
        }
    }
}

#[cfg(test)]
mod install_tests {
    use super::*;
    use sha2::{Digest, Sha256};

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("kaleido-update-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn download_asset(
        body: &'static [u8],
        declared_len: usize,
        digest: String,
    ) -> (Asset, std::thread::JoinHandle<()>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/update", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut request = Vec::new();
            let mut byte = [0];
            while !request.ends_with(b"\r\n\r\n") {
                socket.read_exact(&mut byte).unwrap();
                request.push(byte[0]);
            }
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Length: {declared_len}\r\nConnection: close\r\n\r\n"
            )
            .unwrap();
            socket.write_all(body).unwrap();
        });
        (
            Asset {
                name: "Kaleido_1.0.32_aarch64.dmg".into(),
                url,
                digest: Some(format!("sha256:{digest}")),
            },
            server,
        )
    }

    #[test]
    fn downloads_verify_the_checksum_before_saving_the_installer() {
        let dir = scratch("download-good");
        let body = b"installer";
        let (asset, server) = download_asset(body, body.len(), hex::encode(Sha256::digest(body)));
        let path = fetch(&asset, &dir).unwrap();
        server.join().unwrap();
        assert_eq!(std::fs::read(path).unwrap(), body);
        assert!(!dir.join(format!("{}.part", asset.name)).exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn corrupt_downloads_keep_the_previous_installer_and_remove_the_partial_file() {
        let dir = scratch("download-bad");
        let (asset, server) = download_asset(b"corrupt", 7, "0".repeat(64));
        std::fs::write(dir.join(&asset.name), b"previous").unwrap();
        assert!(fetch(&asset, &dir).unwrap_err().to_string().contains("checksum"));
        server.join().unwrap();
        assert_eq!(std::fs::read(dir.join(&asset.name)).unwrap(), b"previous");
        assert!(!dir.join(format!("{}.part", asset.name)).exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn interrupted_downloads_never_look_complete() {
        let dir = scratch("download-interrupted");
        let (asset, server) = download_asset(b"partial", 100, "0".repeat(64));
        assert!(fetch(&asset, &dir).is_err());
        server.join().unwrap();
        assert!(!dir.join(&asset.name).exists());
        assert!(!dir.join(format!("{}.part", asset.name)).exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Writes a gzipped tarball holding one file, and returns its SHA-256.
    fn tarball(path: &Path, member: &str, body: &[u8]) -> String {
        let file = std::fs::File::create(path).unwrap();
        let gz = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
        let mut builder = tar::Builder::new(gz);
        let mut header = tar::Header::new_gnu();
        header.set_size(body.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        builder.append_data(&mut header, member, body).unwrap();
        builder.into_inner().unwrap().finish().unwrap();
        hex::encode(Sha256::digest(std::fs::read(path).unwrap()))
    }

    fn elf() -> Vec<u8> {
        let mut bytes = b"\x7fELF".to_vec();
        bytes.extend_from_slice(&[0u8; 64]);
        bytes
    }

    /// Runs the root step's script exactly as pkexec would, minus the password dialog.
    fn run_root_install(staged: &Path, exe: &Path, sha256: &str) -> std::process::ExitStatus {
        std::process::Command::new("sh")
            .arg("-c")
            .arg(ROOT_INSTALL)
            .arg("kaleido-update")
            .arg(staged)
            .arg(exe)
            .arg(sha256)
            .status()
            .unwrap()
    }

    #[test]
    fn the_root_step_only_installs_the_copy_it_was_given() {
        let dir = scratch("root-install");
        let staged = dir.join("staged");
        let exe = dir.join("kaleido");
        std::fs::write(&exe, b"old").unwrap();
        std::fs::write(&staged, b"new-binary").unwrap();
        // A file swapped after it was hashed must never reach the install path.
        let expected = hex::encode(Sha256::digest(b"the-binary-we-checked"));
        assert_eq!(run_root_install(&staged, &exe, &expected).code(), Some(ROOT_MISMATCH));
        assert_eq!(std::fs::read(&exe).unwrap(), b"old");
        assert!(!dir.join("kaleido.new").exists());
        let expected = hex::encode(Sha256::digest(b"new-binary"));
        assert!(run_root_install(&staged, &exe, &expected).success());
        assert_eq!(std::fs::read(&exe).unwrap(), b"new-binary");
    }

    #[test]
    fn a_checked_tarball_replaces_the_binary() {
        let dir = scratch("replace");
        let exe = dir.join("kaleido");
        std::fs::write(&exe, b"old").unwrap();
        let archive = dir.join("a.tar.gz");
        let sum = tarball(&archive, "kaleido", &elf());
        assert_eq!(verify_and_replace(&archive, &sum, &dir, &exe).unwrap(), exe);
        assert_eq!(std::fs::read(&exe).unwrap(), elf());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&exe).unwrap().permissions().mode() & 0o777, 0o755);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_download_that_fails_its_checksum_changes_nothing() {
        let dir = scratch("checksum");
        let exe = dir.join("kaleido");
        std::fs::write(&exe, b"old").unwrap();
        let archive = dir.join("a.tar.gz");
        tarball(&archive, "kaleido", &elf());
        assert!(verify_and_replace(&archive, &"0".repeat(64), &dir, &exe).is_err());
        assert_eq!(std::fs::read(&exe).unwrap(), b"old");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_tarball_without_the_binary_is_refused() {
        let dir = scratch("member");
        let exe = dir.join("kaleido");
        std::fs::write(&exe, b"old").unwrap();
        let archive = dir.join("a.tar.gz");
        let sum = tarball(&archive, "README", b"hello");
        assert!(verify_and_replace(&archive, &sum, &dir, &exe).is_err());
        assert_eq!(std::fs::read(&exe).unwrap(), b"old");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unreadable_and_oversized_downloads_are_refused_before_anything_is_written() {
        let dir = scratch("refuse");
        assert!(read_verified_archive(&dir.join("missing.tar.gz"), &"0".repeat(64)).is_err());
        // Not a tarball at all.
        assert!(kaleido_from_archive(b"plain text", MAX_BINARY).is_err());
        // A binary over the cap is refused, not truncated and installed.
        let archive = dir.join("a.tar.gz");
        let sum = tarball(&archive, "kaleido", &elf());
        let bytes = read_verified_archive(&archive, &sum).unwrap();
        assert!(
            kaleido_from_archive(&bytes, 8)
                .unwrap_err()
                .to_string()
                .contains("too large")
        );
        assert_eq!(kaleido_from_archive(&bytes, MAX_BINARY).unwrap(), elf());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_that_is_not_a_program_is_refused() {
        let dir = scratch("elf");
        let exe = dir.join("kaleido");
        std::fs::write(&exe, b"old").unwrap();
        let archive = dir.join("a.tar.gz");
        let sum = tarball(&archive, "kaleido", b"#!/bin/sh\necho hi\n");
        assert!(verify_and_replace(&archive, &sum, &dir, &exe).is_err());
        assert_eq!(std::fs::read(&exe).unwrap(), b"old");
        assert!(!dir.join(".kaleido-update").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_asset_without_a_checksum_is_only_downloaded() {
        let asset = Asset {
            name: "kaleido-1.0.31-x86_64-unknown-linux-gnu.tar.gz".into(),
            url: "https://example.invalid/a".into(),
            digest: None,
        };
        assert!(!can_install(&asset));
    }
}
