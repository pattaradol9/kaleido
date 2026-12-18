//! Persistent, fail-closed access policy for MCP clients.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::{catalog, settings::Settings};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub version: u32,
    pub mode: Mode,
    pub allowed_clusters: BTreeSet<String>,
    pub namespaces: BTreeMap<String, BTreeSet<String>>,
    pub disabled_tools: BTreeSet<String>,
    pub reveal_secrets: bool,
    /// Word prefixes that `kaleido_run_shell` may run on the local machine without any
    /// confirmation, for example "kubectl get" or "helm list". Empty denies every command.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub shell_allowlist: BTreeSet<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    ReadOnly,
    ReadWrite,
    Full,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            version: 1,
            mode: Mode::ReadOnly,
            allowed_clusters: BTreeSet::new(),
            namespaces: BTreeMap::new(),
            disabled_tools: BTreeSet::new(),
            reveal_secrets: false,
            shell_allowlist: BTreeSet::new(),
        }
    }
}

impl Policy {
    pub fn load() -> Result<Self> {
        Self::load_from(&Settings::dir().join("mcp.json"))
    }

    pub fn load_from(path: &Path) -> Result<Self> {
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(err) => return Err(err).with_context(|| format!("reading {}", path.display())),
        };
        let policy: Self = serde_json::from_slice(&bytes).with_context(|| format!("invalid {}", path.display()))?;
        if policy.version != 1 {
            bail!("unsupported MCP policy version {}", policy.version);
        }
        Ok(policy)
    }

    pub fn save(&self) -> Result<()> {
        let dir = Settings::dir();
        std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        catalog::write_private(&dir.join("mcp.json"), &serde_json::to_vec_pretty(self)?)
    }

    pub fn permits_write(&self, tool: &str, cluster: &str, namespace: &str) -> bool {
        let namespaced = !namespace.is_empty();
        let mode_allowed = match tool {
            "kaleido_scale_resource" | "kaleido_restart_resource" => {
                namespaced && matches!(self.mode, Mode::ReadWrite | Mode::Full)
            }
            "kaleido_patch_resource" | "kaleido_apply_resource" => {
                (namespaced && matches!(self.mode, Mode::ReadWrite | Mode::Full))
                    || (!namespaced && self.mode == Mode::Full)
            }
            "kaleido_delete_resource" | "kaleido_exec_pod" | "kaleido_port_forward" => {
                namespaced && self.mode == Mode::Full
            }
            "kaleido_cordon_node" | "kaleido_uncordon_node" | "kaleido_drain_node" => {
                !namespaced && self.mode == Mode::Full
            }
            _ => false,
        };
        mode_allowed && self.permits(tool, cluster, namespaced.then_some(namespace))
    }

    pub fn permits(&self, tool: &str, cluster: &str, namespace: Option<&str>) -> bool {
        if self.disabled_tools.contains(tool) || !self.allowed_clusters.contains(cluster) {
            return false;
        }
        match self.namespaces.get(cluster) {
            None => true,
            Some(allowed) => namespace.is_some_and(|name| allowed.contains(name)),
        }
    }

    /// Local shell commands bypass the cluster checks, so the allowlist is their only gate:
    /// every pipe segment of a command must start with one entry's words. A blank entry would
    /// otherwise match anything, so it counts as nothing.
    pub fn permits_shell(&self, tool: &str, segments: &[Vec<String>]) -> bool {
        if self.disabled_tools.contains(tool) || self.shell_allowlist.is_empty() {
            return false;
        }
        segments.iter().all(|words| {
            self.shell_allowlist.iter().any(|entry| {
                let entry = crate::ai::tools::shell_split(entry);
                !entry.is_empty()
                    && entry.len() <= words.len()
                    && entry.iter().zip(words).all(|(expected, given)| expected == given)
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_denies_every_cluster() {
        assert!(!Policy::default().permits("kaleido_get_resource", "cluster", Some("shop")));
    }

    #[test]
    fn restricted_namespaces_never_allow_an_unscoped_request() {
        let mut policy = Policy::default();
        policy.allowed_clusters.insert("cluster".into());
        policy.namespaces.insert("cluster".into(), ["shop".into()].into());
        assert!(policy.permits("tool", "cluster", Some("shop")));
        assert!(!policy.permits("tool", "cluster", None));
        assert!(!policy.permits("tool", "cluster", Some("other")));
        policy.disabled_tools.insert("tool".into());
        assert!(!policy.permits("tool", "cluster", Some("shop")));
    }

    #[test]
    fn new_operations_respect_mode_scope_and_disabled_tools() {
        let mut policy = Policy::default();
        policy.allowed_clusters.insert("cluster".into());
        for tool in [
            "kaleido_patch_resource",
            "kaleido_restart_resource",
            "kaleido_drain_node",
            "kaleido_exec_pod",
            "kaleido_port_forward",
        ] {
            assert!(!policy.permits_write(tool, "cluster", "shop"));
        }
        policy.mode = Mode::ReadWrite;
        assert!(policy.permits_write("kaleido_patch_resource", "cluster", "shop"));
        assert!(policy.permits_write("kaleido_restart_resource", "cluster", "shop"));
        assert!(!policy.permits_write("kaleido_patch_resource", "cluster", ""));
        assert!(!policy.permits_write("kaleido_exec_pod", "cluster", "shop"));
        policy.mode = Mode::Full;
        assert!(policy.permits_write("kaleido_drain_node", "cluster", ""));
        assert!(policy.permits_write("kaleido_port_forward", "cluster", "shop"));
        policy.namespaces.insert("cluster".into(), ["shop".into()].into());
        assert!(!policy.permits_write("kaleido_drain_node", "cluster", ""));
        assert!(!policy.permits_write("kaleido_exec_pod", "cluster", "other"));
        policy.disabled_tools.insert("kaleido_exec_pod".into());
        assert!(!policy.permits_write("kaleido_exec_pod", "cluster", "shop"));
    }

    #[test]
    fn writes_require_the_right_mode_and_scope() {
        let mut policy = Policy::default();
        policy.allowed_clusters.insert("cluster".into());
        assert!(!policy.permits_write("kaleido_scale_resource", "cluster", "shop"));
        policy.mode = Mode::ReadWrite;
        assert!(policy.permits_write("kaleido_scale_resource", "cluster", "shop"));
        assert!(!policy.permits_write("kaleido_delete_resource", "cluster", "shop"));
        policy.namespaces.insert("cluster".into(), ["shop".into()].into());
        policy.mode = Mode::Full;
        assert!(policy.permits_write("kaleido_delete_resource", "cluster", "shop"));
        assert!(!policy.permits_write("kaleido_delete_resource", "cluster", "other"));
        assert!(!policy.permits_write("unknown", "cluster", "shop"));
    }

    #[test]
    fn invalid_and_unknown_policies_fail_closed() {
        assert!(serde_json::from_str::<Policy>("{}").is_err());
        let mut value = serde_json::to_value(Policy::default()).unwrap();
        value["mode"] = "unsupported".into();
        assert!(serde_json::from_value::<Policy>(value).is_err());
    }

    #[test]
    fn shell_allowlist_gates_every_pipe_segment() {
        let mut policy = Policy::default();
        let get_pods = vec!["kubectl".into(), "get".into(), "pods".into()];
        assert!(!policy.permits_shell("kaleido_run_shell", std::slice::from_ref(&get_pods)));
        policy.shell_allowlist.insert("kubectl get".into());
        assert!(policy.permits_shell("kaleido_run_shell", std::slice::from_ref(&get_pods)));
        assert!(!policy.permits_shell(
            "kaleido_run_shell",
            &[vec!["kubectl".into(), "delete".into(), "pod".into()]]
        ));
        policy.shell_allowlist.insert("grep".into());
        assert!(policy.permits_shell(
            "kaleido_run_shell",
            &[get_pods.clone(), vec!["grep".into(), "err".into()]]
        ));
        assert!(!policy.permits_shell("kaleido_run_shell", &[get_pods.clone(), vec!["rm".into()]]));
        policy.disabled_tools.insert("kaleido_run_shell".into());
        assert!(!policy.permits_shell("kaleido_run_shell", &[get_pods]));
    }

    #[test]
    fn shell_allowlist_is_optional_and_blank_entries_never_match() {
        // An older policy file without the field still loads, and denies local commands.
        let policy: Policy = serde_json::from_str(
            r#"{"version":1,"mode":"read_only","allowed_clusters":[],"namespaces":{},"disabled_tools":[],"reveal_secrets":false}"#,
        )
        .unwrap();
        assert!(!policy.permits_shell("kaleido_run_shell", &[vec!["echo".into()]]));
        let mut blank = policy.clone();
        blank.shell_allowlist.insert("   ".into());
        assert!(!blank.permits_shell("kaleido_run_shell", &[vec!["echo".into()]]));
        // A saved policy with an empty allowlist omits the key again.
        assert!(
            !serde_json::to_value(&policy)
                .unwrap()
                .as_object()
                .unwrap()
                .contains_key("shell_allowlist")
        );
    }

    #[test]
    fn loading_fails_closed_on_every_bad_file() {
        let dir = std::env::temp_dir().join(format!("kaleido-policy-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // No file yet: the safe default, which allows nothing.
        let missing = dir.join("missing.json");
        assert!(
            !Policy::load_from(&missing)
                .unwrap()
                .permits_shell("kaleido_run_shell", &[vec!["ls".into()]])
        );
        // A file that can't be read at all is an error, not a silent default.
        assert!(Policy::load_from(&dir).is_err());
        // A future policy version is refused rather than half understood.
        let future = dir.join("future.json");
        let mut value = serde_json::to_value(Policy::default()).unwrap();
        value["version"] = 2.into();
        std::fs::write(&future, value.to_string()).unwrap();
        assert!(
            Policy::load_from(&future)
                .unwrap_err()
                .to_string()
                .contains("unsupported")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
