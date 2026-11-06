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
        match private_file(&path, true) {
            Ok(mut file) => {
                use std::io::Write;
                file.write_all(text.as_bytes())?;
                return Ok(path);
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err.into()),
        }
    }
    unreachable!("exhausted kubeconfig file names")
}

/// Writes a file readable only by the current user, since kubeconfigs hold credentials.
pub fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let mut file = private_file(path, false)?;
    file.set_len(0)?;
    file.write_all(bytes)?;
    Ok(())
}

fn private_file(path: &Path, exclusive: bool) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(!exclusive).create_new(exclusive);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // OpenOptions::mode only applies to new files. Tighten an existing file before
        // writing credentials too.
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(file)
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

    fn temp_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "kaleido-catalog-{}-{}",
            std::process::id(),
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
        for path in paths {
            assert_eq!(std::fs::read_to_string(path).unwrap(), text);
        }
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
    fn context_files_stay_apart() {
        assert_ne!(context_file("prod.eu"), context_file("prod_eu"));
        assert_eq!(context_file("prod.eu"), context_file("prod.eu"));
        assert!(context_file("arn:aws:eks:eu-west-1:1:cluster/a").starts_with("arn_aws_eks_eu-west-1_1_cluster_a-"));
    }
}
