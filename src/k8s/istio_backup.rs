//! Snapshots of the currently installed Istio control planes, revision tags, namespace injection
//! labels, Helm release values, and `IstioOperator` overlay. Saved before upgrades (and on demand)
//! so the pre-upgrade state can be inspected, exported, or compared later.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Result;
use serde::{Deserialize, Serialize};

use super::conn::Connection;
use super::helm::{Helm, Release, split_chart};
use super::istio::{
    self, Action, DEFAULT_REVISION, Driver, INJECTION_LABEL, Issue, Mesh, Planned, REVISION_LABEL, ReleaseRef,
    Severity, Step, Tool,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaneBackup {
    pub revision: String,
    pub namespace: String,
    pub version: String,
    pub release: Option<ReleaseRef>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NamespaceBackup {
    pub name: String,
    pub binding: String,
    pub revision: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseBackup {
    pub name: String,
    pub namespace: String,
    pub chart: String,
    pub app_version: String,
    /// User-supplied values from `helm get values`.
    pub values: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub id: String,
    /// Cluster id (`ClusterEntry::id`).
    pub cluster: String,
    /// RFC 3339 timestamp when taken.
    pub created: String,
    /// Short label, e.g. `"Before canary upgrade to 1.31.4"` or `"Manual backup"`.
    pub reason: String,
    /// Linked upgrade run id when taken automatically for an upgrade.
    #[serde(default)]
    pub upgrade_id: Option<String>,
    pub planes: Vec<PlaneBackup>,
    pub tags: BTreeMap<String, String>,
    pub namespaces: Vec<NamespaceBackup>,
    pub releases: Vec<ReleaseBackup>,
    /// `IstioOperator` overlay YAML when present (`istioctl` installs).
    #[serde(default)]
    pub overlay: String,
}

impl Snapshot {
    /// Short summary of control plane versions, e.g. `default: 1.30.3, 1-31-4: 1.31.4`.
    pub fn versions_summary(&self) -> String {
        if self.planes.is_empty() {
            return "—".into();
        }
        self.planes
            .iter()
            .map(|p| {
                if p.version.is_empty() {
                    format!("{}: unknown", p.revision)
                } else {
                    format!("{}: {}", p.revision, p.version)
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    pub fn driver(&self) -> Driver {
        if self.planes.iter().any(|p| p.release.is_some()) || !self.releases.is_empty() {
            Driver::Helm
        } else {
            Driver::Istioctl
        }
    }

    pub fn primary_plane(&self) -> Option<&PlaneBackup> {
        self.planes
            .iter()
            .find(|p| p.revision == DEFAULT_REVISION)
            .or_else(|| self.planes.first())
    }

    /// Builds a reviewable rollback plan that restores the cluster toward this snapshot.
    /// Extra control planes added after the snapshot are never deleted automatically.
    pub fn rollback_plan(&self, mesh: &Mesh) -> Planned {
        let mut issues = Vec::new();
        let mut steps = Vec::new();
        if self.planes.is_empty() {
            issues.push(Issue {
                severity: Severity::Error,
                message: "This backup has no control plane data to restore.".into(),
            });
            return Planned { steps, issues };
        }
        let driver = self.driver();
        match driver {
            Driver::Istioctl => {
                for plane in &self.planes {
                    let current = mesh.plane(&plane.revision);
                    if current.is_some_and(|p| p.version == plane.version) {
                        continue;
                    }
                    let verb = if plane.revision == DEFAULT_REVISION && current.is_some() {
                        "upgrade"
                    } else {
                        "install"
                    };
                    let args = if plane.revision == DEFAULT_REVISION {
                        Vec::new()
                    } else {
                        vec!["--set".into(), format!("revision={}", plane.revision)]
                    };
                    steps.push(Step {
                        title: format!("Restore control plane {} ({})", plane.revision, plane.version),
                        why: "Reinstalls the backed-up Istio version using the saved IstioOperator overlay.".into(),
                        destructive: true,
                        retires: None,
                        action: Action::IstioctlApply {
                            verb: verb.into(),
                            args,
                            overlay: self.overlay.clone(),
                        },
                    });
                }
            }
            Driver::Helm => {
                let rank = |chart: &str| match chart {
                    "base" => 0,
                    "cni" => 1,
                    "istiod" => 2,
                    "ztunnel" => 3,
                    "gateway" => 4,
                    _ => 5,
                };
                let mut rels: Vec<&ReleaseBackup> = self.releases.iter().collect();
                rels.sort_by_key(|r| rank(&split_chart(&r.chart).0));
                for rel in rels {
                    let (chart_name, chart_ver) = split_chart(&rel.chart);
                    let version = if chart_ver.is_empty() {
                        rel.app_version.clone()
                    } else {
                        chart_ver
                    };
                    if version.is_empty() {
                        issues.push(Issue {
                            severity: Severity::Error,
                            message: format!(
                                "Backup release {}/{} is missing its chart version.",
                                rel.namespace, rel.name
                            ),
                        });
                        continue;
                    }
                    let release = ReleaseRef {
                        name: rel.name.clone(),
                        namespace: rel.namespace.clone(),
                    };
                    let exists = mesh.planes.iter().any(|p| p.release.as_ref() == Some(&release))
                        || mesh.base.as_ref() == Some(&release)
                        || mesh.cni.as_ref() == Some(&release)
                        || mesh.gateways.iter().any(|g| g == &release);
                    let chart = format!("{}/{chart_name}", istio::REPO_NAME);
                    let action = if exists {
                        Action::HelmUpgrade {
                            release: release.clone(),
                            chart,
                            version: version.clone(),
                            set: Vec::new(),
                            values: Some(rel.values.clone()),
                        }
                    } else {
                        Action::HelmInstall {
                            release: release.clone(),
                            chart,
                            version: version.clone(),
                            set: Vec::new(),
                            values_from: None,
                            values: Some(rel.values.clone()),
                        }
                    };
                    steps.push(Step {
                        title: format!("Restore Helm release {} ({version})", rel.name),
                        why: "Applies the backed-up chart version and values.".into(),
                        destructive: true,
                        retires: None,
                        action,
                    });
                }
            }
        }

        let mut affected_namespaces: Vec<String> = Vec::new();
        let mut push_ns = |ns: &str| {
            if !affected_namespaces.iter().any(|x| x == ns) {
                affected_namespaces.push(ns.to_string());
            }
        };

        let mut moved_tags: Vec<String> = Vec::new();
        for (tag, rev) in &self.tags {
            if mesh.tags.get(tag) == Some(rev) {
                continue;
            }
            moved_tags.push(tag.clone());
            let plane = self.planes.iter().find(|p| &p.revision == rev);
            let action = match driver {
                Driver::Helm => {
                    let version = plane
                        .map(|p| p.version.clone())
                        .or_else(|| self.primary_plane().map(|p| p.version.clone()))
                        .unwrap_or_default();
                    let namespace = plane
                        .map(|p| p.namespace.clone())
                        .unwrap_or_else(|| istio::SYSTEM_NAMESPACE.into());
                    Action::HelmTag {
                        tag: tag.clone(),
                        revision: rev.clone(),
                        version,
                        namespace,
                    }
                }
                Driver::Istioctl => Action::Cli(
                    Tool::Istioctl,
                    vec![
                        "tag".into(),
                        "set".into(),
                        tag.clone(),
                        "--revision".into(),
                        rev.clone(),
                        "--overwrite".into(),
                    ],
                ),
            };
            steps.push(Step {
                title: format!("Restore tag {tag} to {rev}"),
                why: "Points this revision tag back at the backed-up control plane.".into(),
                destructive: true,
                retires: None,
                action,
            });
            for ns in &mesh.namespaces {
                if ns.binding == istio::Binding::Revision(tag.clone())
                    || (tag == DEFAULT_REVISION && ns.binding == istio::Binding::Default)
                {
                    push_ns(&ns.name);
                }
            }
        }

        let default_label = format!("{INJECTION_LABEL}=enabled");
        let rev_prefix = format!("{REVISION_LABEL}=");
        let mut by_target: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for ns_backup in &self.namespaces {
            let current_label = mesh
                .namespaces
                .iter()
                .find(|n| n.name == ns_backup.name)
                .map(|n| n.binding.label());
            if current_label.as_deref() == Some(ns_backup.binding.as_str()) {
                continue;
            }
            let target = if ns_backup.binding == default_label {
                DEFAULT_REVISION.to_string()
            } else if let Some(rest) = ns_backup.binding.strip_prefix(&rev_prefix) {
                rest.to_string()
            } else {
                continue;
            };
            push_ns(&ns_backup.name);
            by_target.entry(target).or_default().push(ns_backup.name.clone());
        }
        for (target, namespaces) in by_target {
            steps.push(Step {
                title: format!("Restore namespace labels to {target}"),
                why: "Sets each namespace back to the injection label recorded in the backup.".into(),
                destructive: false,
                retires: None,
                action: Action::Relabel { namespaces, target },
            });
        }

        if !affected_namespaces.is_empty() {
            affected_namespaces.sort();
            steps.push(Step {
                title: "Restart affected workloads".into(),
                why: "Replaces pods so their sidecars come back from the restored control plane.".into(),
                destructive: true,
                retires: None,
                action: Action::Restart {
                    namespaces: affected_namespaces.clone(),
                },
            });
            steps.push(Step {
                title: "Check the proxies".into(),
                why: "Verifies sidecar proxies are ready on the restored version.".into(),
                destructive: false,
                retires: None,
                action: Action::Verify {
                    namespaces: affected_namespaces,
                },
            });
        }

        let extra: Vec<&str> = mesh
            .planes
            .iter()
            .filter(|p| !self.planes.iter().any(|bp| bp.revision == p.revision))
            .map(|p| p.revision.as_str())
            .collect();
        if !extra.is_empty() {
            issues.push(Issue {
                severity: Severity::Warning,
                message: format!(
                    "Control plane(s) not in this backup will remain running: {}. Remove them manually after verifying rollback.",
                    extra.join(", ")
                ),
            });
        }

        if steps.is_empty() && !issues.iter().any(|i| i.severity == Severity::Error) {
            issues.push(Issue {
                severity: Severity::Pending,
                message: "The cluster already matches this backup's control planes, tags, and namespace labels.".into(),
            });
        }
        let _ = moved_tags;
        Planned { steps, issues }
    }
}

pub fn path() -> PathBuf {
    crate::settings::Settings::dir().join("istio-backups.json")
}

/// The saved snapshots. A missing file has none. A file that can't be read is moved aside, so the
/// next save doesn't overwrite it.
pub fn load_from(path: &Path) -> Vec<Snapshot> {
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    match serde_json::from_slice(&bytes) {
        Ok(records) => records,
        Err(err) => {
            let aside = path.with_extension("json.invalid");
            tracing::warn!(
                "{} is not a list of Istio backups ({err}); moved to {}",
                path.display(),
                aside.display()
            );
            let _ = std::fs::rename(path, &aside);
            Vec::new()
        }
    }
}

/// Stores `snapshot` in place of any entry with the same id, or appends it.
pub fn save_to(path: &Path, snapshot: &Snapshot) -> Result<()> {
    let mut all = load_from(path);
    match all.iter_mut().find(|r| r.id == snapshot.id) {
        Some(existing) => *existing = snapshot.clone(),
        None => all.push(snapshot.clone()),
    }
    write(path, &all)
}

/// Forgets the snapshot with `id`, if it is saved.
pub fn remove_from(path: &Path, id: &str) -> Result<()> {
    let mut all = load_from(path);
    let before = all.len();
    all.retain(|r| r.id != id);
    if all.len() == before {
        return Ok(());
    }
    write(path, &all)
}

fn write(path: &Path, all: &[Snapshot]) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let json = serde_json::to_vec_pretty(all)?;
    crate::catalog::write_private(path, &json)
}

pub fn load() -> Vec<Snapshot> {
    load_from(&path())
}

pub fn save(snapshot: &Snapshot) -> Result<()> {
    save_to(&path(), snapshot)
}

pub fn remove(id: &str) -> Result<()> {
    remove_from(&path(), id)
}

/// Selects the Helm releases belonging to the given Istio mesh.
pub fn istio_releases_for<'a>(mesh: &Mesh, releases: &'a [Release]) -> Vec<&'a Release> {
    releases
        .iter()
        .filter(|r| match split_chart(&r.chart).0.as_str() {
            "base" | "istiod" | "ztunnel" | "cni" => true,
            "gateway" => mesh
                .gateways
                .iter()
                .any(|g| g.name == r.name && g.namespace == r.namespace),
            _ => false,
        })
        .collect()
}

/// Captures the current Istio mesh state and persists it to disk.
#[allow(clippy::too_many_arguments)]
pub async fn capture(
    cluster: String,
    reason: String,
    upgrade_id: Option<String>,
    mesh: Mesh,
    releases: Vec<Release>,
    helm: Helm,
    conn: Arc<Connection>,
    overlay: String,
    persist: bool,
) -> Result<Snapshot> {
    let now = jiff::Timestamp::now();
    let planes: Vec<PlaneBackup> = mesh
        .planes
        .iter()
        .map(|p| PlaneBackup {
            revision: p.revision.clone(),
            namespace: p.namespace.clone(),
            version: p.version.clone(),
            release: p.release.clone(),
        })
        .collect();
    let namespaces: Vec<NamespaceBackup> = mesh
        .namespaces
        .iter()
        .map(|n| NamespaceBackup {
            name: n.name.clone(),
            binding: n.binding.label(),
            revision: n.revision.clone(),
        })
        .collect();
    let mut release_backups = Vec::new();
    for rel in istio_releases_for(&mesh, &releases) {
        let values = match helm
            .clone()
            .values(rel.namespace.clone(), rel.name.clone(), false)
            .await
        {
            Ok(v) if v.trim() == "null" => String::new(),
            Ok(v) => v,
            Err(err) => {
                tracing::warn!("reading values for backup {}/{}: {err:#}", rel.namespace, rel.name);
                String::new()
            }
        };
        release_backups.push(ReleaseBackup {
            name: rel.name.clone(),
            namespace: rel.namespace.clone(),
            chart: rel.chart.clone(),
            app_version: rel.app_version.clone(),
            values,
        });
    }
    let overlay = if !overlay.trim().is_empty() {
        overlay
    } else if let Some(plane) = mesh.planes.iter().find(|p| p.release.is_none()) {
        istio::installed_overlay(conn, plane.namespace.clone(), plane.revision.clone())
            .await
            .unwrap_or_default()
    } else {
        String::new()
    };
    let snapshot = Snapshot {
        id: now.as_nanosecond().to_string(),
        cluster,
        created: now.to_string(),
        reason,
        upgrade_id,
        planes,
        tags: mesh.tags,
        namespaces,
        releases: release_backups,
        overlay,
    };
    if persist {
        save(&snapshot)?;
    }
    Ok(snapshot)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(id: &str) -> Snapshot {
        Snapshot {
            id: id.into(),
            cluster: "kube:ctx".into(),
            created: "2026-12-19T14:00:00Z".into(),
            reason: "Manual backup".into(),
            upgrade_id: None,
            planes: vec![PlaneBackup {
                revision: "default".into(),
                namespace: "istio-system".into(),
                version: "1.30.3".into(),
                release: Some(ReleaseRef {
                    name: "istiod".into(),
                    namespace: "istio-system".into(),
                }),
            }],
            tags: BTreeMap::from([("stable".into(), "default".into())]),
            namespaces: vec![NamespaceBackup {
                name: "shop".into(),
                binding: "istio-injection=enabled".into(),
                revision: Some("default".into()),
            }],
            releases: vec![ReleaseBackup {
                name: "istiod".into(),
                namespace: "istio-system".into(),
                chart: "istiod-1.30.3".into(),
                app_version: "1.30.3".into(),
                values: "pilot:\n  autoscaleEnabled: true\n".into(),
            }],
            overlay: String::new(),
        }
    }

    fn id_suffix() -> u128 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    }

    #[test]
    fn snapshots_save_reload_update_and_remove_cleanly() {
        let dir = std::env::temp_dir().join(format!("kaleido-backup-{}-{}", std::process::id(), id_suffix()));
        let file = dir.join("istio-backups.json");
        let mut s = sample("b1");
        save_to(&file, &s).unwrap();
        save_to(&file, &sample("b2")).unwrap();
        s.reason = "Before canary upgrade to 1.31.4".into();
        save_to(&file, &s).unwrap();

        let loaded = load_from(&file);
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded.iter().find(|r| r.id == "b1").unwrap().reason, s.reason);
        assert_eq!(s.versions_summary(), "default: 1.30.3");

        remove_from(&file, "b2").unwrap();
        remove_from(&file, "missing").unwrap();
        assert_eq!(load_from(&file).len(), 1);
        assert!(path().ends_with("istio-backups.json"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn invalid_backup_file_is_moved_aside() {
        let dir = std::env::temp_dir().join(format!("kaleido-backup-bad-{}-{}", std::process::id(), id_suffix()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("istio-backups.json");
        std::fs::write(&file, b"not json").unwrap();
        assert!(load_from(&file).is_empty());
        assert!(!file.exists());
        assert!(file.with_extension("json.invalid").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn istio_releases_for_filters_to_mesh_releases_only() {
        let mesh = Mesh {
            gateways: vec![ReleaseRef {
                name: "istio-ingress".into(),
                namespace: "ingress".into(),
            }],
            ..Mesh::default()
        };
        let rel = |name: &str, ns: &str, chart: &str| Release {
            name: name.into(),
            namespace: ns.into(),
            chart: chart.into(),
            app_version: "1.30.3".into(),
            revision: "1".into(),
            status: "deployed".into(),
            updated: String::new(),
        };
        let all = vec![
            rel("istio-base", "istio-system", "base-1.30.3"),
            rel("istiod", "istio-system", "istiod-1.30.3"),
            rel("istio-ingress", "ingress", "gateway-1.30.3"),
            rel("other-gw", "apps", "gateway-1.30.3"),
            rel("nginx", "apps", "ingress-nginx-4.0.0"),
        ];
        let names: Vec<&str> = istio_releases_for(&mesh, &all)
            .into_iter()
            .map(|r| r.name.as_str())
            .collect();
        assert_eq!(names, vec!["istio-base", "istiod", "istio-ingress"]);
    }

    #[test]
    fn versions_summary_handles_empty_and_unknown_versions() {
        let mut s = sample("v");
        s.planes.clear();
        assert_eq!(s.versions_summary(), "—");
        s.planes.push(PlaneBackup {
            revision: "canary".into(),
            namespace: "istio-system".into(),
            version: String::new(),
            release: None,
        });
        assert_eq!(s.versions_summary(), "canary: unknown");
    }

    #[test]
    fn rollback_plan_restores_istioctl_plane_tags_namespaces_and_warns_on_extra_planes() {
        let snap = Snapshot {
            id: "r1".into(),
            cluster: "kube:ctx".into(),
            created: "2026-12-19T14:00:00Z".into(),
            reason: "Before upgrade".into(),
            upgrade_id: None,
            planes: vec![PlaneBackup {
                revision: "1-30-4".into(),
                namespace: "istio-system".into(),
                version: "1.30.4".into(),
                release: None,
            }],
            tags: BTreeMap::from([("stable".into(), "1-30-4".into())]),
            namespaces: vec![NamespaceBackup {
                name: "shop".into(),
                binding: "istio.io/rev=1-30-4".into(),
                revision: Some("1-30-4".into()),
            }],
            releases: Vec::new(),
            overlay: "apiVersion: install.istio.io/v1alpha1\nkind: IstioOperator\nspec: {}\n".into(),
        };
        let mesh = Mesh {
            planes: vec![istio::ControlPlane {
                revision: "1-31-4".into(),
                namespace: "istio-system".into(),
                version: "1.31.4".into(),
                ready: 1,
                replicas: 1,
                release: None,
            }],
            tags: BTreeMap::from([("stable".into(), "1-31-4".into())]),
            namespaces: vec![istio::NamespaceInfo {
                name: "shop".into(),
                binding: istio::Binding::Revision("1-31-4".into()),
                revision: Some("1-31-4".into()),
            }],
            ..Mesh::default()
        };
        let plan = snap.rollback_plan(&mesh);
        assert!(!plan.blocked(), "{:?}", plan.issues);
        assert!(
            plan.steps
                .iter()
                .any(|s| matches!(&s.action, Action::IstioctlApply { verb, .. } if verb == "install"))
        );
        assert!(
            plan.steps
                .iter()
                .any(|s| s.action.command().contains("istioctl tag set stable --revision 1-30-4"))
        );
        assert!(
            plan.steps
                .iter()
                .any(|s| matches!(&s.action, Action::Relabel { target, .. } if target == "1-30-4"))
        );
        assert!(plan.steps.iter().any(|s| matches!(&s.action, Action::Restart { .. })));
        assert!(plan.steps.iter().any(|s| matches!(&s.action, Action::Verify { .. })));
        assert!(
            plan.issues
                .iter()
                .any(|i| i.severity == Severity::Warning && i.message.contains("1-31-4"))
        );
    }

    #[test]
    fn rollback_plan_restores_helm_releases_with_saved_values_and_blocks_empty_backup() {
        let mut empty = sample("empty");
        empty.planes.clear();
        assert!(empty.rollback_plan(&Mesh::default()).blocked());

        let snap = sample("h1");
        let mesh = Mesh {
            planes: vec![istio::ControlPlane {
                revision: "default".into(),
                namespace: "istio-system".into(),
                version: "1.31.4".into(),
                ready: 1,
                replicas: 1,
                release: Some(ReleaseRef {
                    name: "istiod".into(),
                    namespace: "istio-system".into(),
                }),
            }],
            tags: BTreeMap::from([("stable".into(), "default".into())]),
            namespaces: vec![istio::NamespaceInfo {
                name: "shop".into(),
                binding: istio::Binding::Default,
                revision: Some("default".into()),
            }],
            ..Mesh::default()
        };
        let plan = snap.rollback_plan(&mesh);
        assert!(!plan.blocked());
        assert!(matches!(
            &plan.steps[0].action,
            Action::HelmUpgrade { version, values: Some(v), .. }
            if version == "1.30.3" && v.contains("autoscaleEnabled")
        ));
    }

    #[test]
    fn rollback_plan_reports_pending_when_cluster_already_matches_snapshot() {
        let snap = sample("same");
        let mesh = Mesh {
            planes: vec![istio::ControlPlane {
                revision: "default".into(),
                namespace: "istio-system".into(),
                version: "1.30.3".into(),
                ready: 1,
                replicas: 1,
                release: None,
            }],
            tags: BTreeMap::from([("stable".into(), "default".into())]),
            namespaces: vec![istio::NamespaceInfo {
                name: "shop".into(),
                binding: istio::Binding::Default,
                revision: Some("default".into()),
            }],
            ..Mesh::default()
        };
        let mut ic_snap = snap;
        ic_snap.planes[0].release = None;
        ic_snap.releases.clear();
        let plan = ic_snap.rollback_plan(&mesh);
        assert!(plan.steps.is_empty());
        assert!(plan.blocked());
        assert!(plan.issues.iter().any(|i| i.severity == Severity::Pending));
    }
}
