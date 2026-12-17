//! The cluster sidebar: which pages exist and which resource kinds they list.

use crate::ui::glyph::Icon;

/// A page in a cluster view.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Page {
    ClusterOverview,
    WorkloadsOverview,
    /// A resource list for the kind with this [`super::conn::kind_key`].
    Kind(String),
    PortForwards,
    Traffic,
    HelmCharts,
    HelmReleases,
    /// The mesh at a glance: control plane, proxies and gateway traffic.
    IstioDashboard,
    /// Guided in-place and canary upgrades of Istio.
    IstioUpgrade,
    /// The AI assistant's conversation about this cluster.
    Chat,
    /// k6 load tests run from this computer, with the cluster recorded beside them.
    LoadTest,
    /// The Advisor's scan for misconfigurations and risky configuration.
    SecurityAdvisor,
    /// The cluster against the CIS Kubernetes Benchmark.
    SecurityCis,
}

pub enum Entry {
    Page(&'static str, Page),
    Kind(&'static str, &'static str),
}

pub struct Section {
    pub title: &'static str,
    pub icon: Icon,
    pub entries: Vec<Entry>,
}

/// The sidebar section for custom resources; its entries come from the cluster's CRDs.
pub const CUSTOM: &str = "Custom Resources";

pub fn sidebar() -> Vec<Section> {
    use Entry::{Kind, Page as P};
    vec![
        Section {
            title: "Cluster",
            icon: Icon::Kubernetes,
            entries: vec![P("Cluster", Page::ClusterOverview)],
        },
        Section {
            title: "Nodes",
            icon: Icon::Server,
            entries: vec![Kind("Nodes", "Node")],
        },
        Section {
            title: "Workloads",
            icon: Icon::Grid,
            entries: vec![
                P("Overview", Page::WorkloadsOverview),
                Kind("Pods", "Pod"),
                Kind("Deployments", "Deployment.apps"),
                Kind("Daemon Sets", "DaemonSet.apps"),
                Kind("Stateful Sets", "StatefulSet.apps"),
                Kind("Replica Sets", "ReplicaSet.apps"),
                Kind("Replication Controllers", "ReplicationController"),
                Kind("Jobs", "Job.batch"),
                Kind("Cron Jobs", "CronJob.batch"),
            ],
        },
        Section {
            title: "Config",
            icon: Icon::Sliders,
            entries: vec![
                Kind("Config Maps", "ConfigMap"),
                Kind("Secrets", "Secret"),
                Kind("Resource Quotas", "ResourceQuota"),
                Kind("Limit Ranges", "LimitRange"),
                Kind("Horizontal Pod Autoscalers", "HorizontalPodAutoscaler.autoscaling"),
                Kind("Vertical Pod Autoscalers", "VerticalPodAutoscaler.autoscaling.k8s.io"),
                Kind("Pod Disruption Budgets", "PodDisruptionBudget.policy"),
                Kind("Priority Classes", "PriorityClass.scheduling.k8s.io"),
                Kind("Runtime Classes", "RuntimeClass.node.k8s.io"),
                Kind("Leases", "Lease.coordination.k8s.io"),
                Kind(
                    "Mutating Webhook Configs",
                    "MutatingWebhookConfiguration.admissionregistration.k8s.io",
                ),
                Kind(
                    "Validating Webhook Configs",
                    "ValidatingWebhookConfiguration.admissionregistration.k8s.io",
                ),
            ],
        },
        Section {
            title: "Network",
            icon: Icon::Network,
            entries: vec![
                Kind("Services", "Service"),
                Kind("Endpoints", "Endpoints"),
                Kind("Endpoint Slices", "EndpointSlice.discovery.k8s.io"),
                Kind("Ingresses", "Ingress.networking.k8s.io"),
                Kind("Ingress Classes", "IngressClass.networking.k8s.io"),
                Kind("Network Policies", "NetworkPolicy.networking.k8s.io"),
                P("Port Forwarding", Page::PortForwards),
                P("Traffic", Page::Traffic),
            ],
        },
        Section {
            title: "Storage",
            icon: Icon::Database,
            entries: vec![
                Kind("Persistent Volume Claims", "PersistentVolumeClaim"),
                Kind("Persistent Volumes", "PersistentVolume"),
                Kind("Storage Classes", "StorageClass.storage.k8s.io"),
            ],
        },
        Section {
            title: "Namespaces",
            icon: Icon::Layers,
            entries: vec![Kind("Namespaces", "Namespace")],
        },
        Section {
            title: "Events",
            icon: Icon::Pulse,
            entries: vec![Kind("Events", "Event")],
        },
        Section {
            title: "Load Test",
            icon: Icon::K6,
            entries: vec![P("Load Test", Page::LoadTest)],
        },
        Section {
            title: "Helm",
            icon: Icon::Helm,
            entries: vec![P("Releases", Page::HelmReleases), P("Charts", Page::HelmCharts)],
        },
        Section {
            title: "Istio",
            icon: Icon::Istio,
            entries: vec![
                P("Dashboard", Page::IstioDashboard),
                P("Upgrade", Page::IstioUpgrade),
                Kind("Destination Rules", "DestinationRule.networking.istio.io"),
                Kind("Envoy Filters", "EnvoyFilter.networking.istio.io"),
                Kind("Gateways", "Gateway.networking.istio.io"),
                Kind("Proxy Configs", "ProxyConfig.networking.istio.io"),
                Kind("Service Entries", "ServiceEntry.networking.istio.io"),
                Kind("Sidecars", "Sidecar.networking.istio.io"),
                Kind("Virtual Services", "VirtualService.networking.istio.io"),
                Kind("Workload Entries", "WorkloadEntry.networking.istio.io"),
                Kind("Workload Groups", "WorkloadGroup.networking.istio.io"),
                Kind("Authorization Policies", "AuthorizationPolicy.security.istio.io"),
                Kind("Peer Authentications", "PeerAuthentication.security.istio.io"),
                Kind("Request Authentications", "RequestAuthentication.security.istio.io"),
                Kind("Telemetries", "Telemetry.telemetry.istio.io"),
                Kind("Wasm Plugins", "WasmPlugin.extensions.istio.io"),
            ],
        },
        Section {
            title: "Security",
            icon: Icon::Shield,
            entries: vec![
                P("Advisor", Page::SecurityAdvisor),
                P("CIS Benchmarks", Page::SecurityCis),
            ],
        },
        Section {
            title: "Access Control",
            icon: Icon::Key,
            entries: vec![
                Kind("Service Accounts", "ServiceAccount"),
                Kind("Cluster Roles", "ClusterRole.rbac.authorization.k8s.io"),
                Kind("Roles", "Role.rbac.authorization.k8s.io"),
                Kind("Cluster Role Bindings", "ClusterRoleBinding.rbac.authorization.k8s.io"),
                Kind("Role Bindings", "RoleBinding.rbac.authorization.k8s.io"),
            ],
        },
    ]
}

/// The section a page belongs to: a section title, or [`CUSTOM`] for custom resources.
pub fn section_of(page: &Page) -> &'static str {
    for section in sidebar() {
        for entry in &section.entries {
            let hit = match entry {
                Entry::Page(_, p) => p == page,
                Entry::Kind(_, key) => matches!(page, Page::Kind(k) if k == key),
            };
            if hit {
                return section.title;
            }
        }
    }
    CUSTOM
}

pub const CRD_KEY: &str = "CustomResourceDefinition.apiextensions.k8s.io";

/// Human title for a kind key, falling back to the kind name.
pub fn title_for(key: &str) -> String {
    for section in sidebar() {
        for entry in section.entries {
            if let Entry::Kind(title, k) = entry
                && k == key
            {
                return title.to_string();
            }
        }
    }
    if key == CRD_KEY {
        return "Definitions".into();
    }
    key.split('.').next().unwrap_or(key).to_string()
}

/// Kinds whose workloads own pods and can be scaled through the `scale` subresource.
pub fn is_scalable(key: &str) -> bool {
    matches!(
        key,
        "Deployment.apps" | "StatefulSet.apps" | "ReplicaSet.apps" | "ReplicationController"
    )
}

/// Kinds that support `kubectl rollout restart`.
pub fn is_restartable(key: &str) -> bool {
    matches!(key, "Deployment.apps" | "StatefulSet.apps" | "DaemonSet.apps")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn istio_networking_menu_is_alphabetical() {
        let istio = sidebar().into_iter().find(|s| s.title == "Istio").unwrap();
        let labels: Vec<_> = istio
            .entries
            .iter()
            .filter_map(|entry| match entry {
                Entry::Kind(label, key) if key.ends_with(".networking.istio.io") => Some(*label),
                _ => None,
            })
            .collect();
        assert!(labels.contains(&"Envoy Filters"));
        assert!(labels.contains(&"Proxy Configs"));
        assert!(labels.is_sorted(), "{labels:?}");
    }
}
