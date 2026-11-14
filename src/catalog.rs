//! Discovers clusters from kubeconfig files: `$KUBECONFIG`, `~/.kube/config` and files the user added.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use kube::config::Kubeconfig;

/// One kubeconfig context, which is what Lens calls a cluster entity.
#[derive(Debug, Clone)]
pub struct ClusterEntry {
    /// Stable identity: kubeconfig path plus context name.
    pub id: String,
    pub kubeconfig: PathBuf,
    pub context: String,
    pub server: String,
    pub namespace: Option<String>,
}

#[derive(Debug, Default)]
pub struct Catalog {
    pub clusters: Vec<ClusterEntry>,
    /// Files that failed to parse, with the reason.
    pub errors: Vec<(PathBuf, String)>,
}

pub fn cluster_id(kubeconfig: &Path, context: &str) -> String {
    format!("{}#{context}", kubeconfig.display())
}

/// Every kubeconfig file the catalog reads, in priority order and without duplicates.
pub fn sources(extra: &[PathBuf]) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(env) = std::env::var_os("KUBECONFIG") {
        paths.extend(std::env::split_paths(&env).filter(|p| !p.as_os_str().is_empty()));
    }
    if let Some(home) = dirs::home_dir() {
        paths.push(home.join(".kube").join("config"));
    }
    for path in extra {
        if path.is_dir() {
            if let Ok(entries) = std::fs::read_dir(path) {
                let mut files: Vec<_> = entries.flatten().map(|e| e.path()).filter(|p| p.is_file()).collect();
                files.sort();
                paths.extend(files);
            }
        } else {
            paths.push(path.clone());
        }
    }
    let mut seen = BTreeSet::new();
    paths
        .into_iter()
        .filter(|p| p.exists())
        .filter(|p| seen.insert(std::fs::canonicalize(p).unwrap_or_else(|_| p.clone())))
        .collect()
}

pub fn load(extra: &[PathBuf]) -> Catalog {
    let mut catalog = Catalog::default();
    for path in sources(extra) {
        match Kubeconfig::read_from(&path) {
            Ok(config) => catalog.clusters.extend(entries(&path, &config)),
            Err(err) => catalog.errors.push((path, err.to_string())),
        }
    }
    catalog
}

fn entries(path: &Path, config: &Kubeconfig) -> Vec<ClusterEntry> {
    config
        .contexts
        .iter()
        .filter_map(|named| {
            let context = named.context.as_ref()?;
            let server = config
                .clusters
                .iter()
                .find(|c| c.name == context.cluster)
                .and_then(|c| c.cluster.as_ref())
                .and_then(|c| c.server.clone())
                .unwrap_or_default();
            Some(ClusterEntry {
                id: cluster_id(path, &named.name),
                kubeconfig: path.to_path_buf(),
                context: named.name.clone(),
                server,
                namespace: context.namespace.clone(),
            })
        })
        .collect()
}

/// Stores pasted kubeconfig text as a new file in the app's config directory and returns its path.
pub fn save_pasted(dir: &Path, text: &str) -> Result<PathBuf> {
    let parsed: Kubeconfig = serde_yaml_ng::from_str(text).context("not a valid kubeconfig")?;
    anyhow::ensure!(!parsed.contexts.is_empty(), "the kubeconfig has no contexts");
    let dir = dir.join("kubeconfigs");
    std::fs::create_dir_all(&dir)?;
    let stamp = jiff::Timestamp::now().as_second();
    for suffix in 0u64.. {
        let path = dir.join(format!("pasted-{stamp}-{suffix}.yaml"));
        // Exclusive creation protects previous imports, including simultaneous pastes.
        match private_file(&path) {
            Ok(mut file) => {
                use std::io::Write;
                if let Err(err) = file.write_all(text.as_bytes()) {
                    // A half-written file would show up in the catalog as a broken kubeconfig.
                    drop(file);
                    let _ = std::fs::remove_file(&path);
                    return Err(err.into());
                }
                return Ok(path);
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err.into()),
        }
    }
    unreachable!("exhausted kubeconfig file names")
}

/// Saves text edited in the app over the kubeconfig at `path`. The text must parse as a kubeconfig,
/// so a typo can't leave a file the catalog can't read. The previous file is kept as a backup in the
/// app's config directory, not beside it: a folder added as a source is read file by file, and a
/// backup there would show its clusters twice.
pub fn save_edited(path: &Path, text: &str) -> Result<()> {
    let _: Kubeconfig = serde_yaml_ng::from_str(text).context("not a valid kubeconfig")?;
    if path.exists() {
        let previous = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let dir = crate::settings::Settings::dir().join("backups");
        std::fs::create_dir_all(&dir)?;
        let stamp = jiff::Timestamp::now().as_nanosecond();
        write_private(&dir.join(format!("{name}-{stamp}.bak")), &previous)?;
    }
    write_private(path, text.as_bytes())
}

/// Whether `path` is a kubeconfig that [`save_pasted`] stored under `dir`, which only Kaleido made
/// and so may delete.
pub fn is_pasted(dir: &Path, path: &Path) -> bool {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    path.parent() == Some(dir.join("kubeconfigs").as_path()) && name.starts_with("pasted-") && name.ends_with(".yaml")
}

/// Writes a file readable only by the current user, since kubeconfigs hold credentials.
///
/// The bytes go to a new file next to `path` that is then renamed over it, so a reader never sees
/// the file half written. That matters for the terminals' context override files: a `kubectl` that
/// read an empty one would fall back to the kubeconfig's own `current-context`, another cluster.
pub fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let dir = path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let name = path
        .file_name()
        .with_context(|| format!("{} is not a file path", path.display()))?
        .to_string_lossy();
    for attempt in 0u32.. {
        let tmp = dir.join(format!(".{name}.{}-{attempt}.tmp", std::process::id()));
        let mut file = match private_file(&tmp) {
            Ok(file) => file,
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists && attempt < 1000 => continue,
            Err(err) => return Err(err).with_context(|| format!("creating {}", tmp.display())),
        };
        let written = file.write_all(bytes).and_then(|()| file.sync_all()).and_then(|()| {
            drop(file);
            std::fs::rename(&tmp, path)
        });
        if let Err(err) = written {
            let _ = std::fs::remove_file(&tmp);
            return Err(err).with_context(|| format!("writing {}", path.display()));
        }
        return Ok(());
    }
    unreachable!("exhausted temporary file names")
}

/// Creates `path`, which must not exist yet, readable only by the current user. Never opening an
/// existing file also means never following a link someone left at that path.
fn private_file(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

/// A `KUBECONFIG` value that selects `entry`'s context for kubectl and helm run in a terminal.
///
/// kubectl takes `current-context` from the first file in the list that sets it, so a tiny
/// override file goes first and the original file supplies clusters, users and contexts.
pub fn kubeconfig_env(entry: &ClusterEntry) -> Result<String> {
    let dir = crate::settings::Settings::dir().join("contexts");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(context_file(&entry.context));
    let body = format!(
        "apiVersion: v1\nkind: Config\ncurrent-context: {}\n",
        serde_json::to_string(&entry.context)?
    );
    write_private(&path, body.as_bytes())?;
    let paths = [path, entry.kubeconfig.clone()];
    Ok(std::env::join_paths(paths)?.to_string_lossy().into_owned())
}

/// The override file for `context`: its name made safe for a path, plus a hash of the real name,
/// so contexts that differ only in punctuation (`prod.eu`, `prod_eu`) don't share a file and
/// retarget each other's open terminals.
fn context_file(context: &str) -> String {
    let safe: String = context
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' })
        .collect();
    let hash = context.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    });
    format!("{safe}-{:08x}.yaml", hash as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh folder per call. The clock alone isn't enough: on macOS it ticks in microseconds,
    /// and tests running in parallel would share (and delete) each other's folder.
    fn temp_dir() -> PathBuf {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "kaleido-catalog-{}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            jiff::Timestamp::now().as_nanosecond()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn rapid_pastes_keep_each_import() {
        let dir = temp_dir();
        let text = "apiVersion: v1\nkind: Config\ncontexts:\n- name: test\n  context: {cluster: test}\n";
        let paths: BTreeSet<_> = (0..20).map(|_| save_pasted(&dir, text).unwrap()).collect();
        assert_eq!(paths.len(), 20);
        for path in &paths {
            assert_eq!(std::fs::read_to_string(path).unwrap(), text);
            assert!(is_pasted(&dir, path));
        }
        assert!(!is_pasted(&dir, &dir.join("kubeconfigs").join("config")));
        assert!(!is_pasted(&dir, &dir.join("pasted-1-0.yaml")));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn rewriting_credentials_restricts_existing_permissions_and_truncates() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir();
        let path = dir.join("config");
        std::fs::write(&path, "old credentials").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        write_private(&path, b"new").unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rewriting_replaces_the_file_whole_and_leaves_no_temporary_behind() {
        let dir = temp_dir();
        let path = dir.join("override.yaml");
        for body in ["current-context: \"a\"\n", "current-context: \"b\"\n"] {
            write_private(&path, body.as_bytes()).unwrap();
            assert_eq!(std::fs::read_to_string(&path).unwrap(), body);
        }
        let names: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["override.yaml"]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn rewriting_never_writes_through_a_link_at_the_path() {
        let dir = temp_dir();
        let target = dir.join("elsewhere");
        std::fs::write(&target, "keep me").unwrap();
        let path = dir.join("override.yaml");
        std::os::unix::fs::symlink(&target, &path).unwrap();
        write_private(&path, b"new").unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"keep me");
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn context_files_stay_apart() {
        assert_ne!(context_file("prod.eu"), context_file("prod_eu"));
        assert_eq!(context_file("prod.eu"), context_file("prod.eu"));
        assert!(context_file("arn:aws:eks:eu-west-1:1:cluster/a").starts_with("arn_aws_eks_eu-west-1_1_cluster_a-"));
    }
}
