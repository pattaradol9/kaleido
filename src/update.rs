//! Checks the project's GitHub releases for a newer version and downloads its archive for this
//! platform. Kaleido never replaces its own binary: the archive is saved to the Downloads folder
//! and shown in the file manager, so the person installs it as they installed Kaleido first.

use std::path::{Path, PathBuf};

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
    Failed(String),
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
            other => other,
        };
    }
}

fn fetch_latest() -> Result<Release> {
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let response = ureq::get(&url)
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
    }

    let json: Json = serde_json::from_str(text).context("GitHub sent a release we can't read")?;
    let version = Version::parse(json.tag_name.trim_start_matches('v'))
        .with_context(|| format!("the release tag {} isn't a version", json.tag_name))?;
    let archive = json
        .assets
        .into_iter()
        .find(|a| a.name.contains(TARGET) && (a.name.ends_with(".tar.gz") || a.name.ends_with(".zip")))
        .map(|a| Asset {
            name: a.name,
            url: a.browser_download_url,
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
    let path = dir.join(name);
    let part = dir.join(format!("{name}.part"));
    let mut response = ureq::get(&asset.url)
        .header("User-Agent", USER_AGENT)
        .call()
        .context("couldn't download the release")?;
    let mut file = std::fs::File::create(&part).with_context(|| format!("couldn't write {}", part.display()))?;
    std::io::copy(&mut response.body_mut().as_reader(), &mut file).context("the download was interrupted")?;
    drop(file);
    std::fs::rename(&part, &path).with_context(|| format!("couldn't save {}", path.display()))?;
    Ok(path)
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
        format!(
            r#"{{
                "tag_name": "{tag}",
                "html_url": "https://github.com/{REPO}/releases/tag/{tag}",
                "body": "Faster logs.",
                "assets": [
                    {{ "name": "kaleido-{tag}-x86_64-pc-windows-msvc.zip", "browser_download_url": "https://example.test/win" }},
                    {{ "name": "kaleido-{tag}-{TARGET}.tar.gz", "browser_download_url": "https://example.test/mine" }}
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
        let text = release_json("v0.2.0").replace(TARGET, "riscv64gc-unknown-linux-gnu");
        assert!(parse(&text).unwrap().archive.is_none());
    }

    #[test]
    fn only_newer_versions_count_as_updates() {
        assert!(parse(&release_json("v99.0.0")).unwrap().version > current());
        assert!(parse(&release_json("v0.0.1")).unwrap().version <= current());
    }

    #[test]
    fn a_tag_that_is_not_a_version_is_an_error() {
        assert!(parse(&release_json("nightly")).is_err());
    }
}
