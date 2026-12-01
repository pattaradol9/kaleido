//! Reads the objects the checks need from the connection's live stores. Watches that were already
//! running are reused; a kind read for the first time starts one, the same as opening its page,
//! and the collection waits for each first list before reading it. Secrets are deliberately not
//! read: pod specs, RBAC objects and metadata are enough for every check.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use kube::api::DynamicObject;

use crate::k8s::conn::Connection;
use crate::k8s::store::{Store, StoreState};
use crate::k8s::util;

/// How long one kind's first list may take before the scan goes on without it.
const WAIT: Duration = Duration::from_secs(20);

/// The kinds a scan reads, in the order they are collected, so progress can name the step.
pub struct Kind {
    /// The field of [`Data`] the objects are collected into.
    pub field: &'static str,
    /// The discovery key, e.g. `Pod` or `ClusterRole.rbac.authorization.k8s.io`.
    pub store: &'static str,
    pub title: &'static str,
}

impl Kind {
    pub const ALL: [Kind; 18] = [
        Kind {
            field: "namespaces",
            store: "Namespace",
            title: "namespaces",
        },
        Kind {
            field: "nodes",
            store: "Node",
            title: "nodes",
        },
        Kind {
            field: "pods",
            store: "Pod",
            title: "pods",
        },
        Kind {
            field: "workloads",
            store: "Deployment.apps",
            title: "deployments",
        },
        Kind {
            field: "workloads",
            store: "StatefulSet.apps",
            title: "stateful sets",
        },
        Kind {
            field: "workloads",
            store: "DaemonSet.apps",
            title: "daemon sets",
        },
        Kind {
            field: "workloads",
            store: "Job.batch",
            title: "jobs",
        },
        Kind {
            field: "workloads",
            store: "CronJob.batch",
            title: "cron jobs",
        },
        Kind {
            field: "services",
            store: "Service",
            title: "services",
        },
        Kind {
            field: "configmaps",
            store: "ConfigMap",
            title: "config maps",
        },
        Kind {
            field: "service_accounts",
            store: "ServiceAccount",
            title: "service accounts",
        },
        Kind {
            field: "cluster_roles",
            store: "ClusterRole.rbac.authorization.k8s.io",
            title: "cluster roles",
        },
        Kind {
            field: "roles",
            store: "Role.rbac.authorization.k8s.io",
            title: "roles",
        },
        Kind {
            field: "cluster_role_bindings",
            store: "ClusterRoleBinding.rbac.authorization.k8s.io",
            title: "cluster role bindings",
        },
        Kind {
            field: "role_bindings",
            store: "RoleBinding.rbac.authorization.k8s.io",
            title: "role bindings",
        },
        Kind {
            field: "netpols",
            store: "NetworkPolicy.networking.k8s.io",
            title: "network policies",
        },
        Kind {
            field: "virtual_services",
            store: "VirtualService.networking.istio.io",
            title: "virtual services",
        },
        Kind {
            field: "authz_policies",
            store: "AuthorizationPolicy.security.istio.io",
            title: "authorization policies",
        },
    ];
}

/// What the checks work over. A kind the cluster does not serve or the user cannot read leaves its
/// field empty and is named in `unavailable`, so the pages can say what a scan missed.
pub struct Data {
    pub server_version: String,
    pub namespaces: Vec<Arc<DynamicObject>>,
    pub nodes: Vec<Arc<DynamicObject>>,
    pub pods: Vec<Arc<DynamicObject>>,
    pub workloads: Vec<Workload>,
    pub services: Vec<Arc<DynamicObject>>,
    pub configmaps: Vec<Arc<DynamicObject>>,
    pub service_accounts: Vec<Arc<DynamicObject>>,
    pub cluster_roles: Vec<Arc<DynamicObject>>,
    pub roles: Vec<Arc<DynamicObject>>,
    pub cluster_role_bindings: Vec<Arc<DynamicObject>>,
    pub role_bindings: Vec<Arc<DynamicObject>>,
    pub netpols: Vec<Arc<DynamicObject>>,
    pub virtual_services: Vec<Arc<DynamicObject>>,
    pub authz_policies: Vec<Arc<DynamicObject>>,
    /// `(title, why)` for each kind the scan could not read.
    pub unavailable: Vec<(String, String)>,
}

/// One workload with its pod spec resolved out, ready for the checks.
pub struct Workload {
    pub kind: &'static str,
    pub obj: Arc<DynamicObject>,
    /// The pod spec of the workload's template, `None` when the object has none.
    pub spec: Option<serde_json::Value>,
}

impl Workload {
    /// The pointer under which the workload keeps its pod spec.
    fn spec_pointer(&self) -> &'static str {
        match self.kind {
            "CronJob" => "/spec/jobTemplate/spec/template/spec",
            _ => "/spec/template/spec",
        }
    }

    /// The pod template's service account name, empty when not set.
    pub fn service_account_name(&self) -> String {
        util::str_at(&self.obj, &format!("{}{}", self.spec_pointer(), "/serviceAccountName")).to_string()
    }

    /// Whether the object declares a pod template at all.
    pub fn has_service_account_name(&self) -> bool {
        util::get(&self.obj, self.spec_pointer()).is_some()
    }
}

/// Reads every kind from `conn`'s stores, waiting for each first list. `report` is called once per
/// kind with the step reached and the step count.
pub async fn collect(conn: &Connection, report: impl Fn(&str, usize, usize), notes: &mut Vec<String>) -> Data {
    let steps = Kind::ALL.len();
    let mut fields: BTreeMap<&'static str, Vec<Arc<DynamicObject>>> = BTreeMap::new();
    let mut unavailable = Vec::new();
    for (index, kind) in Kind::ALL.iter().enumerate() {
        report(&format!("Reading {}", kind.title), index + 1, steps);
        match conn.store(kind.store) {
            None => unavailable.push((kind.title.to_string(), "the cluster does not serve it".into())),
            Some(store) => match waited(&store).await {
                Ok(items) => fields.entry(kind.field).or_default().extend(items),
                Err(why) => unavailable.push((kind.title.to_string(), why)),
            },
        }
    }
    // Without Istio the two mesh kinds are expected to be missing, which the note says once
    // instead of listing them as a failure.
    if let Some(note) = mesh_note(&unavailable) {
        notes.push(note);
        unavailable.retain(|(title, _)| title != "virtual services" && title != "authorization policies");
    }
    let mut workloads = Vec::new();
    for obj in fields.remove("workloads").unwrap_or_default() {
        workloads.push(Workload {
            kind: workload_kind(&obj),
            spec: workload_spec(&obj),
            obj,
        });
    }
    if !unavailable.is_empty() {
        notes.push(format!(
            "Could not read: {}.",
            unavailable
                .iter()
                .map(|(title, _)| title.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    Data {
        server_version: conn.server_version.clone(),
        namespaces: fields.remove("namespaces").unwrap_or_default(),
        nodes: fields.remove("nodes").unwrap_or_default(),
        pods: fields.remove("pods").unwrap_or_default(),
        workloads,
        services: fields.remove("services").unwrap_or_default(),
        configmaps: fields.remove("configmaps").unwrap_or_default(),
        service_accounts: fields.remove("service_accounts").unwrap_or_default(),
        cluster_roles: fields.remove("cluster_roles").unwrap_or_default(),
        roles: fields.remove("roles").unwrap_or_default(),
        cluster_role_bindings: fields.remove("cluster_role_bindings").unwrap_or_default(),
        role_bindings: fields.remove("role_bindings").unwrap_or_default(),
        netpols: fields.remove("netpols").unwrap_or_default(),
        virtual_services: fields.remove("virtual_services").unwrap_or_default(),
        authz_policies: fields.remove("authz_policies").unwrap_or_default(),
        unavailable,
    }
}

/// When both mesh kinds are missing the cluster has no Istio for the scan to read, which is said
/// once instead of listing the kinds as failures. `None` keeps the kinds in the failure list.
fn mesh_note(unavailable: &[(String, String)]) -> Option<String> {
    let mesh_missing = unavailable
        .iter()
        .filter(|(title, _)| title == "virtual services" || title == "authorization policies")
        .count()
        == 2;
    mesh_missing.then(|| "Istio is not installed or its kinds are not served, so no mesh checks ran.".to_string())
}

/// Waits for a store's first list, then returns its objects, or why it could not be read.
async fn waited(store: &Store) -> Result<Vec<Arc<DynamicObject>>, String> {
    let started = tokio::time::Instant::now();
    loop {
        let (state, items) = {
            let snapshot = store.read();
            (snapshot.state.clone(), snapshot.items.clone())
        };
        match state {
            StoreState::Ready => return Ok(items.values().cloned().collect()),
            StoreState::AccessDenied { .. } => {
                return Err("access denied; connect with a broader role to scan it".into());
            }
            StoreState::Error(_) => return Err("the watch could not be started".into()),
            StoreState::Loading if started.elapsed() >= WAIT => {
                return Err("the watch did not answer in time".into());
            }
            StoreState::Loading => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    }
}

/// The workload kind of a collected object, from the kind it names.
fn workload_kind(obj: &DynamicObject) -> &'static str {
    let kind = obj.types.as_ref().map(|t| t.kind.as_str()).unwrap_or_default();
    match kind {
        "StatefulSet" => "StatefulSet",
        "DaemonSet" => "DaemonSet",
        "Job" => "Job",
        "CronJob" => "CronJob",
        _ => "Deployment",
    }
}

/// A workload's pod spec, `None` when the object declares none.
fn workload_spec(obj: &DynamicObject) -> Option<serde_json::Value> {
    let kind = obj.types.as_ref().map(|t| t.kind.as_str()).unwrap_or_default();
    let pointer = match kind {
        "CronJob" => "/spec/jobTemplate/spec/template/spec",
        _ => "/spec/template/spec",
    };
    util::get(obj, pointer).cloned()
}

/// The pod spec of a bare pod.
pub fn pod_spec(pod: &DynamicObject) -> Option<&serde_json::Value> {
    util::get(pod, "/spec")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj(value: serde_json::Value) -> DynamicObject {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn a_cluster_without_istio_gets_one_note_not_two_failures() {
        let unavailable = vec![
            (
                "virtual services".to_string(),
                "the cluster does not serve it".to_string(),
            ),
            (
                "authorization policies".to_string(),
                "the cluster does not serve it".to_string(),
            ),
            ("nodes".to_string(), "access denied".to_string()),
        ];
        assert!(mesh_note(&unavailable).is_some());
        // One kind served, one missing is a partial install, which stays in the failure list.
        let partial = vec![(
            "virtual services".to_string(),
            "the cluster does not serve it".to_string(),
        )];
        assert!(mesh_note(&partial).is_none());
    }

    #[test]
    fn a_workload_pod_spec_is_resolved_out() {
        let deployment = obj(serde_json::json!({
            "apiVersion": "apps/v1", "kind": "Deployment",
            "metadata": {"name": "d", "namespace": "n"},
            "spec": {"template": {"spec": {"containers": [{"name": "c"}]}}}
        }));
        assert_eq!(workload_kind(&deployment), "Deployment");
        assert_eq!(workload_spec(&deployment).unwrap()["containers"][0]["name"], "c");
    }

    #[test]
    fn a_cron_job_pod_spec_is_resolved_out() {
        let cron = obj(serde_json::json!({
            "apiVersion": "batch/v1", "kind": "CronJob",
            "metadata": {"name": "c", "namespace": "n"},
            "spec": {"jobTemplate": {"spec": {"template": {"spec": {"containers": [{"name": "x"}]}}}}}
        }));
        assert_eq!(workload_kind(&cron), "CronJob");
        assert!(workload_spec(&cron).is_some());
    }

    #[test]
    fn a_workload_without_a_pod_spec_has_none() {
        let deployment = obj(serde_json::json!({
            "apiVersion": "apps/v1", "kind": "Deployment",
            "metadata": {"name": "d", "namespace": "n"},
            "spec": {}
        }));
        assert!(workload_spec(&deployment).is_none());
    }
}
