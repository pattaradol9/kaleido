//! Kaleido's own copies of k6 scripts. A script is uploaded together with the files it asks for,
//! and everything after that, including every fix, happens to the copy: the original is never
//! written to. Each change is a version that can be gone back to.
//!
//! ```text
//! scripts/<id>/script.json      what is known about the script
//! scripts/<id>/work/…           the files k6 runs, laid out as they were found
//! scripts/<id>/history/<n>/…    the script files as of version n
//!
//! A script belongs to the cluster it was uploaded from. Scripts saved before they were tagged
//! have no cluster and belong to every one.
//! ```

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use super::analyze;

/// The most files and bytes one upload takes.
const MAX_FILES: usize = 500;
const MAX_BYTES: u64 = 500 * 1024 * 1024;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Author {
    #[default]
    Upload,
    Ai,
    You,
    Restore,
}

impl Author {
    pub fn label(self) -> &'static str {
        match self {
            Author::Upload => "Uploaded",
            Author::Ai => "Fixed by AI",
            Author::You => "Edited by you",
            Author::Restore => "Restored",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Version {
    pub number: u32,
    pub at_ms: i64,
    pub author: Author,
    pub note: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Script {
    pub id: String,
    /// The cluster the script was uploaded from. Empty marks scripts saved before they were
    /// tagged; they belong to every cluster.
    pub cluster_id: String,
    /// The main file's name.
    pub name: String,
    /// Where it was uploaded from.
    pub source: PathBuf,
    /// The main file's path inside `work`, with `/` between folders.
    pub entry: String,
    /// The files the script asks for that were not found, as paths inside `work`.
    pub missing: BTreeSet<String>,
    pub versions: Vec<Version>,
    /// The version `work` holds.
    pub current: u32,
    /// The last version that passed a trial run.
    pub verified: Option<u32>,
    /// Variable values worth keeping; the values of secret-looking names are never written.
    pub env: Vec<(String, String)>,
    pub updated_ms: i64,
}

/// Whether a file is one a person or the AI would edit, as against data.
pub fn is_code(path: &str) -> bool {
    [".js", ".ts", ".mjs", ".cjs"].iter().any(|end| path.ends_with(end))
}

/// `path` without `.` and `..`, resolved by its text alone.
fn tidy(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// A relative path inside a script's folder, or an error for anything that would leave it.
fn inside(relative: &str) -> Result<&Path> {
    let path = Path::new(relative);
    ensure!(
        !relative.is_empty() && path.components().all(|c| matches!(c, Component::Normal(_))),
        "not a path inside the script's folder: {relative:?}"
    );
    Ok(path)
}

fn slashed(path: &Path) -> String {
    path.components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

/// The files a script is made of, found by following what each one asks for.
struct Found {
    present: BTreeSet<PathBuf>,
    missing: BTreeSet<PathBuf>,
}

fn follow(entry: &Path) -> Result<Found> {
    let folder = entry.parent().context("the script has no folder")?;
    let mut found = Found {
        present: BTreeSet::from([entry.to_path_buf()]),
        missing: BTreeSet::new(),
    };
    let mut queue = VecDeque::from([entry.to_path_buf()]);
    let mut bytes = 0;
    while let Some(file) = queue.pop_front() {
        bytes += std::fs::metadata(&file)
            .with_context(|| format!("couldn't read {}", file.display()))?
            .len();
        ensure!(
            bytes <= MAX_BYTES,
            "the script's files are larger than 500 MiB together"
        );
        if !is_code(&file.to_string_lossy()) {
            continue;
        }
        let source = std::fs::read_to_string(&file).with_context(|| format!("couldn't read {}", file.display()))?;
        let here = file.parent().unwrap_or(folder);
        for reference in analyze::references(&source).0 {
            let written = Path::new(&reference.path);
            // k6 reads an absolute path where it is; there is nothing to copy.
            if written.is_absolute() {
                continue;
            }
            let mut places: Vec<PathBuf> = if reference.folders.is_empty() {
                vec![here.join(written), folder.join(written)]
            } else {
                reference.folders.iter().map(|f| here.join(f).join(written)).collect()
            };
            places.iter_mut().for_each(|p| *p = tidy(p));
            match places.iter().find(|p| p.is_file()) {
                Some(path) => {
                    if found.present.insert(path.clone()) {
                        queue.push_back(path.clone());
                    }
                }
                None => {
                    found.missing.extend(places.into_iter().next());
                }
            }
        }
        ensure!(
            found.present.len() <= MAX_FILES,
            "the script asks for more than {MAX_FILES} files"
        );
    }
    Ok(found)
}

/// The deepest folder holding every one of `paths`.
fn common_folder<'a>(paths: impl Iterator<Item = &'a PathBuf>) -> PathBuf {
    let mut common: Option<PathBuf> = None;
    for path in paths {
        let folder = path.parent().unwrap_or(path);
        common = Some(match common {
            None => folder.to_path_buf(),
            Some(so_far) => so_far
                .components()
                .zip(folder.components())
                .take_while(|(a, b)| a == b)
                .map(|(a, _)| a)
                .collect(),
        });
    }
    common.unwrap_or_default()
}

fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

fn create_private(path: &Path) -> Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder
        .create(path)
        .with_context(|| format!("couldn't create {}", path.display()))
}

fn write(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        create_private(parent)?;
    }
    std::fs::write(path, bytes).with_context(|| format!("couldn't write {}", path.display()))
}

#[derive(Debug, Clone)]
pub struct Library {
    root: PathBuf,
}

impl Library {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    /// The library in Kaleido's settings folder.
    pub fn standard() -> Self {
        Self::new(super::report::dir().join("scripts"))
    }

    fn folder(&self, id: &str) -> Result<PathBuf> {
        ensure!(
            !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'),
            "not a script id: {id:?}"
        );
        Ok(self.root.join(id))
    }

    /// The folder k6 runs the script in.
    pub fn work(&self, script: &Script) -> Result<PathBuf> {
        Ok(self.folder(&script.id)?.join("work"))
    }

    /// The main file k6 is given.
    pub fn entry(&self, script: &Script) -> Result<PathBuf> {
        Ok(self.work(script)?.join(inside(&script.entry)?))
    }

    /// Every script, the most recently changed first.
    pub fn list(&self) -> Vec<Script> {
        let mut scripts: Vec<Script> = std::fs::read_dir(&self.root)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| self.load(&e.file_name().to_string_lossy()).ok())
            .collect();
        scripts.sort_by_key(|s| std::cmp::Reverse(s.updated_ms));
        scripts
    }

    /// The scripts of one cluster, the most recently changed first. Scripts saved before they
    /// were tagged with a cluster belong to every cluster.
    pub fn list_in(&self, cluster_id: &str) -> Vec<Script> {
        self.list()
            .into_iter()
            .filter(|s| s.cluster_id.is_empty() || s.cluster_id == cluster_id)
            .collect()
    }

    pub fn load(&self, id: &str) -> Result<Script> {
        let path = self.folder(id)?.join("script.json");
        let bytes = std::fs::read(&path).with_context(|| format!("couldn't read {}", path.display()))?;
        let script: Script = serde_json::from_slice(&bytes).context("not a script record")?;
        ensure!(script.id == id, "the record belongs to another script");
        Ok(script)
    }

    pub fn save(&self, script: &Script) -> Result<()> {
        let folder = self.folder(&script.id)?;
        create_private(&folder)?;
        let mut kept = script.clone();
        for (name, value) in &mut kept.env {
            if super::is_secret_name(name) {
                value.clear();
            }
        }
        let staged = folder.join(".script.json.new");
        write(&staged, &serde_json::to_vec_pretty(&kept)?)?;
        std::fs::rename(&staged, folder.join("script.json")).context("couldn't save the script record")
    }

    /// Copies the script at `source` and the files it asks for into the library, as a script
    /// belonging to `cluster_id`.
    pub fn upload(&self, source: &Path, cluster_id: &str) -> Result<Script> {
        let source = std::path::absolute(source).context("couldn't read the script's path")?;
        let source = tidy(&source);
        ensure!(
            is_code(&source.to_string_lossy()),
            "choose a k6 script: a .js or .ts file"
        );
        let found = follow(&source)?;
        // A report id also names this script's folder; it is picked again if one exists, so an
        // upload can never land on the files of a script that is already in the library.
        let mut id = super::report::new_id();
        while self.folder(&id).is_ok_and(|folder| folder.exists()) {
            id = super::report::new_id();
        }
        let base = common_folder(found.present.iter().chain(&found.missing));
        let relative = |path: &Path| {
            path.strip_prefix(&base)
                .map(slashed)
                .context("a file is outside the folder")
        };
        let mut script = Script {
            id,
            cluster_id: cluster_id.to_string(),
            name: source
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            entry: relative(&source)?,
            source: source.clone(),
            updated_ms: now_ms(),
            ..Default::default()
        };
        let work = self.work(&script)?;
        create_private(&work)?;
        for path in &found.present {
            let to = work.join(inside(&relative(path)?)?);
            if let Some(parent) = to.parent() {
                create_private(parent)?;
            }
            std::fs::copy(path, &to).with_context(|| format!("couldn't copy {}", path.display()))?;
        }
        for path in &found.missing {
            script.missing.insert(relative(path)?);
        }
        self.record(&mut script, Author::Upload, format!("From {}", source.display()))?;
        Ok(script)
    }

    /// Adds the file at `source` where the script expects `relative`, then follows what it asks
    /// for in turn.
    pub fn add_file(&self, script: &mut Script, relative: &str, source: &Path) -> Result<()> {
        let to = self.work(script)?.join(inside(relative)?);
        let size = std::fs::metadata(source)
            .with_context(|| format!("couldn't read {}", source.display()))?
            .len();
        ensure!(size <= MAX_BYTES, "the file is larger than 500 MiB");
        if let Some(parent) = to.parent() {
            create_private(parent)?;
        }
        std::fs::copy(source, &to).with_context(|| format!("couldn't copy {}", source.display()))?;
        script.missing.remove(relative);
        if is_code(relative) {
            let text = std::fs::read_to_string(&to).context("couldn't read the added file")?;
            let here = Path::new(relative).parent().unwrap_or(Path::new(""));
            for reference in analyze::references(&text).0 {
                let wanted = slashed(&tidy(&here.join(&reference.path)));
                if inside(&wanted).is_ok() && !self.work(script)?.join(&wanted).is_file() {
                    script.missing.insert(wanted);
                }
            }
        }
        self.record(script, Author::You, format!("Added {relative}"))
    }

    /// The text of every script file in `work`, by its path there.
    pub fn sources(&self, script: &Script) -> Result<BTreeMap<String, String>> {
        let work = self.work(script)?;
        let mut out = BTreeMap::new();
        let mut folders = vec![work.clone()];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(&folder).context("couldn't read the script's folder")? {
                let path = entry?.path();
                if path.is_dir() {
                    folders.push(path);
                    continue;
                }
                let relative = slashed(path.strip_prefix(&work)?);
                if is_code(&relative)
                    && let Ok(text) = std::fs::read_to_string(&path)
                {
                    out.insert(relative, text);
                }
            }
        }
        Ok(out)
    }

    /// Writes new text to script files and records it as a new version.
    pub fn change(
        &self,
        script: &mut Script,
        files: &BTreeMap<String, String>,
        author: Author,
        note: impl Into<String>,
    ) -> Result<()> {
        let work = self.work(script)?;
        for (relative, text) in files {
            ensure!(is_code(relative), "only script files are changed: {relative}");
            let path = work.join(inside(relative)?);
            ensure!(path.is_file(), "the script has no file {relative}");
            write(&path, text.as_bytes())?;
        }
        self.record(script, author, note.into())
    }

    /// Takes a snapshot of the script files as the next version.
    fn record(&self, script: &mut Script, author: Author, note: String) -> Result<()> {
        let number = script.versions.iter().map(|v| v.number).max().unwrap_or(0) + 1;
        let snapshot = self.folder(&script.id)?.join("history").join(number.to_string());
        for (relative, text) in self.sources(script)? {
            write(&snapshot.join(inside(&relative)?), text.as_bytes())?;
        }
        script.updated_ms = now_ms();
        script.versions.push(Version {
            number,
            at_ms: script.updated_ms,
            author,
            note,
        });
        script.current = number;
        self.save(script)
    }

    /// The script files as of version `number`.
    pub fn version_sources(&self, script: &Script, number: u32) -> Result<BTreeMap<String, String>> {
        let snapshot = self.folder(&script.id)?.join("history").join(number.to_string());
        ensure!(snapshot.is_dir(), "there is no version {number}");
        let mut out = BTreeMap::new();
        for relative in self.sources(script)?.into_keys() {
            if let Ok(text) = std::fs::read_to_string(snapshot.join(&relative)) {
                out.insert(relative, text);
            }
        }
        Ok(out)
    }

    /// Puts the script files back as they were at `number`, as a new version.
    pub fn restore(&self, script: &mut Script, number: u32) -> Result<()> {
        let files = self.version_sources(script, number)?;
        self.change(script, &files, Author::Restore, format!("Version {number} again"))
    }

    /// Reads the original again, as a new version of the copy.
    pub fn refresh(&self, script: &mut Script) -> Result<()> {
        let found = follow(&script.source)?;
        // The layout stays the one chosen at upload, so the same files land in the same places.
        let depth = script.entry.split('/').count();
        let base = script
            .source
            .ancestors()
            .nth(depth)
            .context("the original's folder can't be worked out")?
            .to_path_buf();
        let work = self.work(script)?;
        for path in &found.present {
            let relative = path
                .strip_prefix(&base)
                .map(slashed)
                .context("the original now asks for files outside its folder; upload it again")?;
            let to = work.join(inside(&relative)?);
            if let Some(parent) = to.parent() {
                create_private(parent)?;
            }
            std::fs::copy(path, &to).with_context(|| format!("couldn't copy {}", path.display()))?;
        }
        script.missing = found
            .missing
            .iter()
            .filter_map(|p| p.strip_prefix(&base).ok().map(slashed))
            .filter(|relative| !work.join(relative).is_file())
            .collect();
        self.record(script, Author::Upload, "Read from the original again".into())
    }

    /// Writes the copy, with every fix, into a new folder inside `into`.
    pub fn export(&self, script: &Script, into: &Path) -> Result<PathBuf> {
        let stem = Path::new(&script.name)
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "script".into());
        let target = (1..1000)
            .map(|n| match n {
                1 => into.join(format!("{stem}-kaleido")),
                n => into.join(format!("{stem}-kaleido-{n}")),
            })
            .find(|path| !path.exists())
            .context("there are too many exported copies here")?;
        let work = self.work(script)?;
        let mut folders = vec![work.clone()];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(&folder).context("couldn't read the script's folder")? {
                let path = entry?.path();
                if path.is_dir() {
                    folders.push(path);
                    continue;
                }
                let to = target.join(path.strip_prefix(&work)?);
                if let Some(parent) = to.parent() {
                    std::fs::create_dir_all(parent).context("couldn't create the folder")?;
                }
                std::fs::copy(&path, &to).with_context(|| format!("couldn't write {}", to.display()))?;
            }
        }
        Ok(target)
    }

    pub fn remove(&self, id: &str) -> Result<()> {
        let folder = self.folder(id)?;
        if !folder.join("script.json").is_file() {
            bail!("there is no script {id}");
        }
        std::fs::remove_dir_all(folder).context("couldn't delete the script")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project() -> (tempfile::TempDir, Library) {
        let dir = tempfile::tempdir().unwrap();
        let at = |p: &str| dir.path().join("project").join(p);
        std::fs::create_dir_all(at("tests")).unwrap();
        std::fs::create_dir_all(at("lib")).unwrap();
        std::fs::create_dir_all(at("data")).unwrap();
        std::fs::write(
            at("tests/main.js"),
            "import { a } from '../lib/a.js';\nconst d = open('../data/users.csv');\nopen('./absent.json');\nexport default function () {}\n",
        )
        .unwrap();
        std::fs::write(at("lib/a.js"), "import './b.js';\nexport const a = 1;\n").unwrap();
        std::fs::write(at("lib/b.js"), "export const b = 2;\n").unwrap();
        std::fs::write(at("data/users.csv"), "u\n").unwrap();
        std::fs::write(at("lib/unused.js"), "// never imported\n").unwrap();
        let library = Library::new(dir.path().join("library"));
        (dir, library)
    }

    #[test]
    fn an_upload_brings_the_files_the_script_asks_for() {
        let (dir, library) = project();
        let script = library
            .upload(&dir.path().join("project/tests/main.js"), "one")
            .unwrap();
        assert_eq!(
            (script.name.as_str(), script.entry.as_str()),
            ("main.js", "tests/main.js")
        );
        assert_eq!(script.missing, BTreeSet::from(["tests/absent.json".to_string()]));
        let sources: Vec<String> = library.sources(&script).unwrap().into_keys().collect();
        assert_eq!(sources, ["lib/a.js", "lib/b.js", "tests/main.js"]);
        assert!(library.work(&script).unwrap().join("data/users.csv").is_file());
        assert!(library.entry(&script).unwrap().is_file());
        assert_eq!(library.list(), std::slice::from_ref(&script));
    }

    #[test]
    fn changes_are_versions_of_the_copy_and_the_original_is_untouched() {
        let (dir, library) = project();
        let original = dir.path().join("project/tests/main.js");
        let before = std::fs::read_to_string(&original).unwrap();
        let mut script = library.upload(&original, "one").unwrap();
        let change = BTreeMap::from([(
            "tests/main.js".to_string(),
            "export default function () { 1 }\n".to_string(),
        )]);
        library.change(&mut script, &change, Author::Ai, "fix").unwrap();
        assert_eq!(script.current, 2);
        assert_eq!(
            library.sources(&script).unwrap()["tests/main.js"],
            change["tests/main.js"]
        );
        assert_eq!(std::fs::read_to_string(&original).unwrap(), before);

        library.restore(&mut script, 1).unwrap();
        assert_eq!(script.current, 3);
        assert_eq!(library.sources(&script).unwrap()["tests/main.js"], before);
        assert_eq!(library.load(&script.id).unwrap(), script);
    }

    #[test]
    fn the_original_can_be_read_again_and_the_copy_written_out() {
        let (dir, library) = project();
        let original = dir.path().join("project/tests/main.js");
        let mut script = library.upload(&original, "one").unwrap();
        std::fs::write(dir.path().join("project/tests/absent.json"), "{}").unwrap();
        std::fs::write(
            dir.path().join("project/lib/a.js"),
            "import './b.js';\nexport const a = 3;\n",
        )
        .unwrap();
        library.refresh(&mut script).unwrap();
        assert_eq!(script.current, 2);
        assert!(script.missing.is_empty(), "{:?}", script.missing);
        assert!(library.sources(&script).unwrap()["lib/a.js"].contains("a = 3"));

        let out = library.export(&script, dir.path()).unwrap();
        assert!(out.ends_with("main-kaleido") && out.join("tests/main.js").is_file());
        assert!(out.join("data/users.csv").is_file());
        assert!(library.export(&script, dir.path()).unwrap().ends_with("main-kaleido-2"));
    }

    #[test]
    fn nothing_can_be_written_outside_the_scripts_folder() {
        let (dir, library) = project();
        let mut script = library
            .upload(&dir.path().join("project/tests/main.js"), "one")
            .unwrap();
        for path in ["../x.js", "/tmp/x.js", "tests/../../x.js", ""] {
            let change = BTreeMap::from([(path.to_string(), "x".to_string())]);
            assert!(library.change(&mut script, &change, Author::Ai, "").is_err(), "{path}");
            assert!(
                library
                    .add_file(&mut script, path, &dir.path().join("project/lib/b.js"))
                    .is_err()
            );
        }
        let data = BTreeMap::from([("data/users.csv".to_string(), "x".to_string())]);
        assert!(library.change(&mut script, &data, Author::Ai, "").is_err());
        assert!(library.load("../x").is_err());
        assert!(library.remove("..").is_err());
    }

    #[test]
    fn a_missing_file_can_be_added_and_secret_values_are_not_saved() {
        let (dir, library) = project();
        let mut script = library
            .upload(&dir.path().join("project/tests/main.js"), "one")
            .unwrap();
        library
            .add_file(
                &mut script,
                "tests/absent.json",
                &dir.path().join("project/data/users.csv"),
            )
            .unwrap();
        assert!(script.missing.is_empty());
        script.env = vec![("BASE_URL".into(), "u".into()), ("API_TOKEN".into(), "zzz".into())];
        library.save(&script).unwrap();
        assert_eq!(
            library.load(&script.id).unwrap().env,
            [
                ("BASE_URL".to_string(), "u".to_string()),
                ("API_TOKEN".to_string(), String::new())
            ]
        );
        library.remove(&script.id).unwrap();
        assert!(library.list().is_empty());
    }

    #[test]
    fn scripts_are_listed_per_cluster_and_untagged_ones_belong_to_every_cluster() {
        let (dir, library) = project();
        let script = library
            .upload(&dir.path().join("project/tests/main.js"), "one")
            .unwrap();
        assert_eq!(library.list_in("one"), std::slice::from_ref(&script));
        assert!(library.list_in("two").is_empty());
        // A script saved before scripts were tagged has no cluster and is listed everywhere.
        let mut untagged = script;
        untagged.id = crate::loadtest::report::new_id();
        untagged.cluster_id = String::new();
        library.save(&untagged).unwrap();
        assert_eq!(library.list_in("two"), std::slice::from_ref(&untagged));
    }
}
