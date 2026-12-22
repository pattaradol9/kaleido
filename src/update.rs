//! Checks the project's GitHub releases for a newer version, downloads the file for this copy,
//! checks it against the release's signed manifest (see [`signed`]) and swaps it in: the app bundle
//! on macOS (see [`mac`]), the AppImage or the program itself on Linux and Windows. No installer
//! runs. A published build does this on its own wherever it takes no password; where it can't be
//! done at all, the file is saved to the Downloads folder and shown in the file manager. The program
//! replaced is kept until the new one has shown that it starts (see [`rollback`]).

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use anyhow::{Context, Result};
use eframe::egui;
use semver::Version;
use serde::Deserialize;

use crate::task::Task;

#[cfg(target_os = "macos")]
mod mac;
mod rollback;
mod signed;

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
    /// The new version is in place at this path; it runs after a restart.
    Installed(Release, PathBuf),
    Failed(String),
}

/// The program this process started from. First asked at startup: on Linux the system's answer
/// becomes "<path> (deleted)" once an update has replaced the file.
pub fn own_exe() -> Option<&'static Path> {
    static EXE: OnceLock<Option<PathBuf>> = OnceLock::new();
    EXE.get_or_init(|| std::env::current_exe().ok()).as_deref()
}

/// The AppImage this copy runs from.
pub fn appimage() -> Option<&'static Path> {
    static IMAGE: OnceLock<Option<PathBuf>> = OnceLock::new();
    IMAGE
        .get_or_init(|| {
            if !cfg!(target_os = "linux") {
                return None;
            }
            let var = |name| std::env::var_os(name).map(PathBuf::from);
            own_appimage(var("APPIMAGE"), var("APPDIR"), own_exe()?)
        })
        .as_deref()
}

/// Child processes inherit `APPIMAGE`, so a Kaleido started from another program's AppImage sees
/// that one. It is only ours when this program runs from the image's mount, `APPDIR`.
fn own_appimage(image: Option<PathBuf>, mount: Option<PathBuf>, exe: &Path) -> Option<PathBuf> {
    let mount = mount.filter(|mount| !mount.as_os_str().is_empty())?;
    image.filter(|image| exe.starts_with(&mount) && image.is_file())
}

/// What an update has to replace.
#[derive(Debug, PartialEq)]
#[allow(dead_code)] // Each platform builds only some of these.
enum Install {
    /// The macOS app bundle.
    Bundle(PathBuf),
    AppImage(PathBuf),
    /// The program itself. Not writable means root owns it, as a Linux package leaves it.
    Binary {
        exe: PathBuf,
        writable: bool,
    },
    /// Nothing Kaleido can replace.
    Manual,
}

impl Install {
    /// Whether the release file `name` is what goes here.
    fn takes(&self, name: &str) -> bool {
        match self {
            Install::Bundle(_) => name.ends_with(".dmg"),
            Install::AppImage(_) => name.ends_with(".AppImage"),
            Install::Binary { .. } => name.ends_with(if cfg!(windows) { ".zip" } else { ".tar.gz" }),
            Install::Manual => false,
        }
    }

    /// Whether replacing it asks nothing of anyone.
    fn silent(&self) -> bool {
        !matches!(self, Install::Manual | Install::Binary { writable: false, .. })
    }
}

fn install_method() -> &'static Install {
    static METHOD: OnceLock<Install> = OnceLock::new();
    METHOD.get_or_init(detect_install)
}

#[cfg(target_os = "macos")]
fn detect_install() -> Install {
    mac::installed_bundle().map_or(Install::Manual, |bundle| Install::Bundle(bundle.to_path_buf()))
}

#[cfg(not(target_os = "macos"))]
fn detect_install() -> Install {
    let in_writable_folder = |path: &Path| path.parent().is_some_and(is_writable);
    if let Some(image) = appimage() {
        return if in_writable_folder(image) {
            Install::AppImage(image.to_path_buf())
        } else {
            Install::Manual
        };
    }
    let Some(exe) = own_exe() else { return Install::Manual };
    let writable = in_writable_folder(exe);
    // Linux can ask for the password through pkexec; Windows has nothing of the kind here.
    if !cfg!(target_os = "linux") && !(cfg!(windows) && writable) {
        return Install::Manual;
    }
    Install::Binary {
        exe: exe.to_path_buf(),
        writable,
    }
}

/// Whether this copy can install `asset` itself, rather than only download it. It needs a checksum
/// to check against, and something here the file can replace.
pub fn can_install(asset: &Asset) -> bool {
    asset.digest.is_some() && install_method().takes(&asset.name)
}

/// Whether `asset` is installed as soon as it is found: nothing has to be asked, and this is a
/// published build. A development build is never replaced on its own.
pub fn installs_unattended(asset: &Asset) -> bool {
    option_env!("KALEIDO_BUILD_ID").is_none() && install_method().silent() && can_install(asset)
}

/// Starts the installed version at `path`. The caller quits afterwards.
pub fn relaunch(path: &Path) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    if path.extension().is_some_and(|ext| ext == "app") {
        return mac::open_after_exit(path);
    }
    std::process::Command::new(path).spawn().map(drop)
}

/// What this copy can replace without a password, and so can also put back.
fn restorable() -> Option<&'static Path> {
    match install_method() {
        Install::Bundle(path)
        | Install::AppImage(path)
        | Install::Binary {
            exe: path,
            writable: true,
        } => Some(path),
        _ => None,
    }
}

/// Call first thing when the app starts. When the installed version has repeatedly failed to get
/// going, puts the previous one back, starts it and returns true: the caller exits.
pub fn guard_start() -> bool {
    let Some(target) = restorable() else { return false };
    // Both a file and a macOS bundle are moved aside and the previous one moved in.
    let restored = rollback::starting(&rollback::state_file(), target, &current(), |backup, target| {
        swap_aside(backup, target)
    });
    if restored {
        tracing::warn!("Kaleido {} didn't start; the previous version is back", current());
        if let Err(err) = relaunch(target) {
            tracing::warn!("couldn't start the previous Kaleido: {err}");
        }
    }
    restored
}

/// How long the app has to stay up for its version to count as working.
const PROVEN_AFTER: Duration = Duration::from_secs(10);

/// Confirms the running version once it has stayed up a while. Call it when the window is made.
pub fn confirm_start_later() {
    std::thread::spawn(|| {
        std::thread::sleep(PROVEN_AFTER);
        confirm_start();
    });
}

/// The running version works: it stayed up, or the user closed it in the ordinary way.
pub fn confirm_start() {
    if let Some(target) = restorable() {
        rollback::proven(&rollback::state_file(), target, &current());
    }
}

/// Whether `version` was installed here before and never got going.
pub fn failed_to_start(version: &Version) -> bool {
    static SKIPPED: OnceLock<Option<String>> = OnceLock::new();
    SKIPPED
        .get_or_init(|| rollback::skipped(&rollback::state_file()))
        .as_deref()
        .is_some_and(|skipped| skipped == version.to_string())
}

/// What `kaleido --self-check` prints.
pub fn self_check_line() -> String {
    format!("kaleido {}", current())
}

/// Says whether a new program, written but not yet in place, may replace this one.
type Check<'a> = &'a dyn Fn(&Path) -> Result<()>;

/// Runs the new program far enough to know that it starts on this computer and is `version`.
fn self_check(program: &Path, version: &Version) -> Result<()> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    const FAILED: &str = "The new Kaleido doesn't start on this computer, so Kaleido is unchanged.";
    let start = || {
        Command::new(program)
            .arg("--self-check")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
    };
    let mut tries = 0;
    let mut child = loop {
        match start() {
            // Just written: a process another thread is starting may hold it open for a moment.
            Err(err) if err.kind() == std::io::ErrorKind::ExecutableFileBusy && tries < 20 => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(50));
            }
            started => break started.context(FAILED)?,
        }
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    let status = loop {
        if let Some(status) = child.try_wait().context(FAILED)? {
            break status;
        }
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!(FAILED);
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let mut said = String::new();
    if let Some(out) = child.stdout.take() {
        out.take(256).read_to_string(&mut said).context(FAILED)?;
    }
    anyhow::ensure!(status.success() && said.trim() == format!("kaleido {version}"), FAILED);
    Ok(())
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

    /// Starts downloading `asset`, checking it against the release's signature, and replacing this
    /// copy with it.
    pub fn install(ctx: &egui::Context, release: Release, asset: Asset) -> State {
        let version = release.version.clone();
        State::Installing(
            release,
            Task::spawn(ctx, async move {
                tokio::task::spawn_blocking(move || install_now(&asset, &version)).await?
            }),
        )
    }

    /// Whether a release is being fetched or put in place, or waits for a restart.
    pub fn is_installing(&self) -> bool {
        matches!(
            self,
            State::Downloading(..) | State::Installing(..) | State::Installed(..)
        )
    }

    /// Starts the install of a release that was found and needs nothing from the user. Returns
    /// whether it did.
    pub fn install_unattended(&mut self, ctx: &egui::Context) -> bool {
        let State::Available(release) = self else { return false };
        if failed_to_start(&release.version) {
            return false;
        }
        let Some(asset) = release.archive.clone().filter(installs_unattended) else {
            return false;
        };
        *self = State::install(ctx, release.clone(), asset);
        true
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
    parse_for_target(text, update_target(), appimage().is_some())
}

fn parse_for_target(text: &str, target: &str, as_appimage: bool) -> Result<Release> {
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
    let image_name = as_appimage.then(|| {
        let arch = target.split('-').next().unwrap_or_default();
        format!("kaleido_{version}_{arch}.AppImage")
    });
    let image = image_name.and_then(|name| json.assets.iter().position(|a| a.name.eq_ignore_ascii_case(&name)));
    let selected = dmg
        .or(image)
        .or_else(|| json.assets.iter().position(|a| a.name == archive_name));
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

/// Downloads `asset`, checks it against the release's signed manifest, and replaces this copy with
/// what is inside once that has shown it runs. The old program is moved out of the way rather than
/// written over, so the running copy keeps going and the next start runs the new one.
fn install_now(asset: &Asset, version: &Version) -> Result<PathBuf> {
    let method = install_method();
    anyhow::ensure!(
        method.takes(&asset.name),
        "Kaleido can't replace itself here. Download the update instead."
    );
    let expected = signed::sha256_of(asset, version)?;
    let asset = Asset {
        digest: Some(format!("sha256:{expected}")),
        ..asset.clone()
    };
    let cache = update_cache_dir();
    // `fetch` refuses a download that doesn't match the checksum.
    let download = fetch(&asset, &cache)?;
    let state = rollback::state_file();
    let check = |new: &Path| self_check(new, version);
    // For a single file, the running one is copied aside just before the new one takes its name.
    let check_and_keep = |target: &Path, new: &Path| {
        self_check(new, version)?;
        let keep = rollback::keep(&state, target, |backup| {
            std::fs::hard_link(target, backup).or_else(|_| std::fs::copy(target, backup).map(drop))
        });
        // Without a copy to go back to, the update is still worth having.
        if let Err(err) = keep {
            tracing::warn!("{err:#}");
        }
        Ok(())
    };
    let result = match method {
        #[cfg(target_os = "macos")]
        Install::Bundle(bundle) => mac::install(&download, bundle, &check, |old| {
            if let Err(err) = rollback::keep(&state, bundle, |backup| std::fs::rename(old, backup)) {
                tracing::warn!("{err:#}");
            }
        })
        .map(|()| bundle.clone()),
        Install::AppImage(image) => replace_appimage(&download, &expected, image, &|new| check_and_keep(image, new)),
        Install::Binary { exe, writable: true } => {
            replace_from_archive(&download, &expected, exe, &|new| check_and_keep(exe, new))
        }
        // A package manager put this copy in a folder only root can write: ask for the password
        // through the system's own dialog, and let root put the new binary in place.
        Install::Binary { exe, writable: false } => install_as_root(&download, &expected, &cache, exe, &check),
        _ => Err(anyhow::anyhow!(
            "Kaleido can't replace itself here. Download the update instead."
        )),
    };
    if result.is_ok()
        && let Some(target) = restorable()
        && let Err(err) = rollback::installed(&state, target, version)
    {
        tracing::warn!("{err:#}");
    }
    let _ = std::fs::remove_file(&download);
    // Only when empty. On Windows it lies inside the installer's folder.
    let _ = std::fs::remove_dir(&cache);
    result
}

fn update_cache_dir() -> PathBuf {
    dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("kaleido")
        .join("update")
}

/// Whether this process can create files in `dir`.
#[cfg(not(target_os = "macos"))]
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
fn install_as_root(archive: &Path, expected: &str, cache: &Path, exe: &Path, check: Check) -> Result<PathBuf> {
    use sha2::{Digest, Sha256};
    let binary = kaleido_from_archive(&read_verified_archive(archive, expected)?, MAX_BINARY)?;
    // The root step can't trust this file: the same user can rewrite it until root reads it. So
    // the binary's own hash goes with it, and root checks the copy it made before moving it in.
    let staged = cache.join(format!("kaleido-new-{}", rand::random::<u64>()));
    write_executable(&staged, &binary)?;
    check(&staged).inspect_err(|_| {
        let _ = std::fs::remove_file(&staged);
    })?;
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

/// Puts the program in the verified archive where `exe` is.
fn replace_from_archive(archive: &Path, expected: &str, exe: &Path, check: Check) -> Result<PathBuf> {
    let bytes = read_verified_archive(archive, expected)?;
    // Windows releases are zips, the others tarballs.
    let program = if archive.extension().is_some_and(|ext| ext == "zip") {
        kaleido_from_zip(&bytes, MAX_BINARY)?
    } else {
        kaleido_from_archive(&bytes, MAX_BINARY)?
    };
    replace_program(exe, &program, check)
}

/// Puts the verified AppImage where the running one is, under the same name, so launchers keep
/// finding it.
fn replace_appimage(download: &Path, expected: &str, image: &Path, check: Check) -> Result<PathBuf> {
    let bytes = read_verified_archive(download, expected)?;
    anyhow::ensure!(bytes.starts_with(b"\x7fELF"), "the download isn't a Linux program");
    replace_program(image, &bytes, check)
}

/// Replaces the runnable file at `path` with `program`.
fn replace_program(path: &Path, program: &[u8], check: Check) -> Result<PathBuf> {
    // Next to the running one, so the rename stays on one filesystem.
    let staged = beside(path, "new")?;
    write_executable(&staged, program)?;
    check(&staged).inspect_err(|_| {
        let _ = std::fs::remove_file(&staged);
    })?;
    // Windows won't write over a running program, but does let it be renamed.
    let swapped = if cfg!(windows) {
        swap_aside(&staged, path)
    } else {
        std::fs::rename(&staged, path)
    };
    if swapped.is_err() {
        let _ = std::fs::remove_file(&staged);
    }
    swapped.with_context(|| format!("couldn't replace {}", path.display()))?;
    Ok(path.to_path_buf())
}

/// A new hidden file name in the folder of `path`.
fn beside(path: &Path, kind: &str) -> Result<PathBuf> {
    let dir = path.parent().context("the running Kaleido has no folder")?;
    Ok(dir.join(format!(".kaleido-{kind}-{}", rand::random::<u64>())))
}

/// Moves `path` out of the way, then `staged` into its place; puts `path` back if that fails.
fn swap_aside(staged: &Path, path: &Path) -> std::io::Result<()> {
    let old = beside(path, "old").map_err(std::io::Error::other)?;
    std::fs::rename(path, &old)?;
    std::fs::rename(staged, path).inspect_err(|_| {
        let _ = std::fs::rename(&old, path);
    })
}

/// How old a leftover must be before it is deleted, so another copy's running update is left alone.
const STALE: Duration = Duration::from_secs(60 * 60);

/// Deletes, in the background, what an update cut short by a quit left behind, and the programs
/// Windows couldn't delete while they still ran.
pub fn remove_leftovers() {
    std::thread::spawn(|| {
        sweep(&update_cache_dir(), |_| true, STALE);
        match install_method() {
            Install::Bundle(bundle) => {
                if let Some(dir) = bundle.parent() {
                    sweep(dir, |name| numbered(name, ".kaleido-update-"), STALE);
                    sweep(dir, |name| numbered(name, ".kaleido-old-"), Duration::ZERO);
                }
            }
            Install::AppImage(path)
            | Install::Binary {
                exe: path,
                writable: true,
            } => {
                if let Some(dir) = path.parent() {
                    sweep(dir, |name| numbered(name, ".kaleido-new-"), STALE);
                    sweep(dir, |name| numbered(name, ".kaleido-old-"), Duration::ZERO);
                }
            }
            _ => {}
        }
    });
}

/// Whether `name` is `prefix` and a number, as updates name their files.
fn numbered(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix)
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
}

/// Deletes the entries of `dir` that are `ours` and at least `age` old.
fn sweep(dir: &Path, ours: impl Fn(&str) -> bool, age: Duration) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if !ours(&entry.file_name().to_string_lossy()) {
            continue;
        }
        // The entry itself, not what a link points to.
        let Ok(meta) = entry.metadata() else { continue };
        if meta.modified().is_ok_and(|at| at.elapsed().is_ok_and(|old| old >= age)) {
            let _ = if meta.is_dir() {
                std::fs::remove_dir_all(entry.path())
            } else {
                std::fs::remove_file(entry.path())
            };
        }
    }
}

/// Reads the whole archive once and checks those exact bytes. Callers unpack these bytes, never
/// the file again, so nothing can swap the download between the check and the unpack.
fn read_verified_archive(archive: &Path, expected: &str) -> Result<Vec<u8>> {
    use sha2::{Digest, Sha256};
    let bytes = std::fs::read(archive).context("couldn't read the download")?;
    let actual = hex::encode(Sha256::digest(&bytes));
    if !actual.eq_ignore_ascii_case(expected) {
        anyhow::bail!("the download doesn't match the release's checksum, so it was thrown away");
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

/// The `kaleido.exe` inside a verified zip, checked to be a Windows program.
fn kaleido_from_zip(archive: &[u8], max: u64) -> Result<Vec<u8>> {
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(archive)).context("the download isn't a zip")?;
    let mut entry = zip
        .by_name("kaleido.exe")
        .context("the download has no kaleido.exe in it")?;
    let mut program = Vec::new();
    std::io::Read::read_to_end(&mut std::io::Read::take(&mut entry, max + 1), &mut program)
        .context("couldn't unpack the new Kaleido")?;
    anyhow::ensure!(
        program.len() as u64 <= max,
        "the kaleido program in the download is too large"
    );
    anyhow::ensure!(
        program.starts_with(b"MZ"),
        "the file in the download isn't a Windows program"
    );
    Ok(program)
}

/// Writes `bytes` to `path` and makes the file runnable.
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
        anyhow::bail!("the download doesn't match the release's checksum, so it was thrown away");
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
                    parse_for_target(&packages(&names), target, false)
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
    fn an_appimage_is_updated_with_an_appimage_of_its_architecture() {
        let names = [
            "kaleido-v1.0.32-x86_64-unknown-linux-gnu.tar.gz",
            "kaleido_1.0.32_aarch64.AppImage",
            "kaleido_1.0.32_x86_64.AppImage",
        ];
        for (target, expected) in [
            ("x86_64-unknown-linux-gnu", "kaleido_1.0.32_x86_64.AppImage"),
            ("aarch64-unknown-linux-gnu", "kaleido_1.0.32_aarch64.AppImage"),
        ] {
            let release = parse_for_target(&packages(&names), target, true).unwrap();
            assert_eq!(release.archive.unwrap().name, expected);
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
                "aarch64-apple-darwin",
                false
            )
            .unwrap()
            .archive
            .is_none()
        );
        let legacy = "kaleido-v1.0.32-aarch64-apple-darwin.tar.gz";
        assert_eq!(
            parse_for_target(&packages(&[legacy]), "aarch64-apple-darwin", false)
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
                parse_for_target(&packages(&names), target, false)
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
            .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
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
        assert_eq!(replace_from_archive(&archive, &sum, &exe, &|_| Ok(())).unwrap(), exe);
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
        assert!(replace_from_archive(&archive, &"0".repeat(64), &exe, &|_| Ok(())).is_err());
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
        assert!(replace_from_archive(&archive, &sum, &exe, &|_| Ok(())).is_err());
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
        assert!(replace_from_archive(&archive, &sum, &exe, &|_| Ok(())).is_err());
        assert_eq!(std::fs::read(&exe).unwrap(), b"old");
        assert!(!dir.join(".kaleido-update").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn zip_of(path: &Path, member: &str, body: &[u8]) -> String {
        let mut writer = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        writer
            .start_file(member, zip::write::SimpleFileOptions::default())
            .unwrap();
        std::io::Write::write_all(&mut writer, body).unwrap();
        writer.finish().unwrap();
        hex::encode(Sha256::digest(std::fs::read(path).unwrap()))
    }

    #[test]
    fn a_checked_zip_replaces_the_program() {
        let dir = scratch("zip");
        let exe = dir.join("kaleido.exe");
        std::fs::write(&exe, b"old").unwrap();
        let archive = dir.join("a.zip");
        let sum = zip_of(&archive, "kaleido.exe", b"MZ-new");
        replace_from_archive(&archive, &sum, &exe, &|_| Ok(())).unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"MZ-new");
        let sum = zip_of(&archive, "kaleido.exe", b"not a program");
        assert!(replace_from_archive(&archive, &sum, &exe, &|_| Ok(())).is_err());
        let sum = zip_of(&archive, "README", b"MZ");
        assert!(replace_from_archive(&archive, &sum, &exe, &|_| Ok(())).is_err());
        assert_eq!(std::fs::read(&exe).unwrap(), b"MZ-new");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_program_moved_aside_is_deleted_later_and_put_back_when_the_swap_fails() {
        let dir = scratch("aside");
        let exe = dir.join("kaleido.exe");
        std::fs::write(&exe, b"old").unwrap();
        assert!(swap_aside(&dir.join("missing"), &exe).is_err());
        assert_eq!(std::fs::read(&exe).unwrap(), b"old");
        let staged = dir.join("staged");
        std::fs::write(&staged, b"new").unwrap();
        swap_aside(&staged, &exe).unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"new");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        sweep(&dir, |name| numbered(name, ".kaleido-old-"), Duration::ZERO);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_old_leftovers_of_an_update_are_swept() {
        let dir = scratch("sweep");
        std::fs::create_dir(dir.join(".kaleido-update-7")).unwrap();
        std::fs::write(dir.join(".kaleido-update-7/old"), b"x").unwrap();
        std::fs::write(dir.join(".kaleido-update-notes"), b"someone's own").unwrap();
        std::fs::write(dir.join("kaleido"), b"program").unwrap();
        let ours = |name: &str| numbered(name, ".kaleido-update-");
        sweep(&dir, ours, STALE);
        assert!(dir.join(".kaleido-update-7").exists(), "still fresh");
        sweep(&dir, ours, Duration::ZERO);
        assert!(!dir.join(".kaleido-update-7").exists());
        assert!(dir.join(".kaleido-update-notes").exists());
        assert!(dir.join("kaleido").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_check_does_not_replace_an_install_in_progress() {
        assert!(!State::Idle.is_installing());
        assert!(!State::UpToDate.is_installing());
        let release = parse_for_target(
            r#"{"tag_name":"v9.0.0","html_url":"","body":null,"assets":[]}"#,
            "x86_64-unknown-linux-gnu",
            false,
        )
        .unwrap();
        assert!(State::Installed(release, "kaleido".into()).is_installing());
    }

    #[test]
    fn a_checked_appimage_replaces_the_running_one() {
        let dir = scratch("appimage");
        let image = dir.join("kaleido.AppImage");
        std::fs::write(&image, b"old").unwrap();
        let download = dir.join("new.AppImage");
        std::fs::write(&download, elf()).unwrap();
        let sum = hex::encode(Sha256::digest(elf()));
        assert!(replace_appimage(&download, &"0".repeat(64), &image, &|_| Ok(())).is_err());
        assert_eq!(std::fs::read(&image).unwrap(), b"old");
        replace_appimage(&download, &sum, &image, &|_| Ok(())).unwrap();
        assert_eq!(std::fs::read(&image).unwrap(), elf());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn another_programs_appimage_is_never_taken_for_ours() {
        let dir = scratch("foreign");
        let image = dir.join("terminal.AppImage");
        std::fs::write(&image, b"not ours").unwrap();
        let mount = Some(PathBuf::from("/tmp/.mount_term"));
        let found = |exe: &str, mount| own_appimage(Some(image.clone()), mount, Path::new(exe));
        assert_eq!(found("/usr/bin/kaleido", mount.clone()), None);
        assert_eq!(found("/usr/bin/kaleido", None), None);
        assert_eq!(found("/usr/bin/kaleido", Some(PathBuf::new())), None);
        assert_eq!(found("/tmp/.mount_term/usr/bin/kaleido", mount), Some(image.clone()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_what_needs_no_password_is_installed_silently() {
        let binary = |writable| Install::Binary {
            exe: "kaleido".into(),
            writable,
        };
        assert!(binary(true).silent());
        assert!(Install::AppImage("a".into()).silent());
        assert!(!binary(false).silent());
        assert!(!Install::Manual.silent());
        assert!(!Install::AppImage("a".into()).takes("kaleido-v1-x86_64-unknown-linux-gnu.tar.gz"));
    }

    #[test]
    fn a_program_is_replaced_while_it_runs() {
        const WAIT: &str = "KALEIDO_UPDATE_TEST_WAIT";
        // The second process: this test binary, only staying alive.
        if std::env::var_os(WAIT).is_some() {
            std::thread::sleep(Duration::from_secs(30));
            return;
        }
        let dir = scratch("running");
        let exe = dir.join(format!("kaleido{}", std::env::consts::EXE_SUFFIX));
        std::fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
        let mut running = std::process::Command::new(&exe)
            .args(["--exact", "update::install_tests::a_program_is_replaced_while_it_runs"])
            .env(WAIT, "1")
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(500));
        let replaced = replace_program(&exe, b"new", &|_| Ok(()));
        let alive = running.try_wait().unwrap().is_none();
        running.kill().unwrap();
        running.wait().unwrap();
        replaced.unwrap();
        assert!(alive, "the old copy stopped");
        assert_eq!(std::fs::read(&exe).unwrap(), b"new");
        sweep(&dir, |name| numbered(name, ".kaleido-old-"), Duration::ZERO);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn only_a_program_that_starts_as_the_expected_version_passes_the_self_check() {
        let dir = scratch("self-check");
        let version = Version::new(2, 0, 0);
        let check = |name: &str, script: &str| {
            let path = dir.join(name);
            write_executable(&path, format!("#!/bin/sh\n{script}\n").as_bytes()).unwrap();
            self_check(&path, &version)
        };
        check("good", r#"[ "$1" = --self-check ] && echo "kaleido 2.0.0""#).unwrap();
        assert!(check("older", "echo 'kaleido 1.0.0'").is_err());
        assert!(check("crashes", "echo 'kaleido 2.0.0'; exit 1").is_err());
        assert!(self_check(&dir.join("missing"), &version).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_new_program_that_fails_its_check_is_not_put_in_place() {
        let dir = scratch("refused");
        let exe = dir.join("kaleido");
        std::fs::write(&exe, "old").unwrap();
        let refuse = |_: &Path| anyhow::bail!("doesn't start");
        assert!(replace_program(&exe, b"new", &refuse).is_err());
        assert_eq!(std::fs::read(&exe).unwrap(), b"old");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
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
