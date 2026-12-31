//! The Security feature: scans a connected cluster for risky configuration (Advisor) and against
//! the CIS Kubernetes Benchmark controls the Kubernetes API can verify.
//!
//! Every check is a fixed rule over objects read from the connection's live stores, so the same
//! cluster always gives the same findings and nothing here changes the cluster. Secrets are never
//! read: pod specs, RBAC objects and metadata are enough for every check.

pub mod advisor;
pub mod cis;
pub mod collect;
pub mod istio;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use eframe::egui;
use jiff::Timestamp;

use crate::k8s::conn::Connection;
use crate::k8s::util;

/// Which platform's CIS Kubernetes Benchmark the checks follow. The API-verifiable policy checks
/// are the same for every platform; the control plane, etcd and node sections differ — a
/// self-managed cluster's flags are read from its pods, while a managed service's controls are
/// listed with the cloud command that verifies each one.
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Benchmark {
    /// The generic benchmark for a cluster this computer controls (kubeadm and the like).
    #[default]
    Kubernetes,
    /// CIS GKE Benchmark: the control plane is Google's, checked with gcloud.
    Gke,
    /// CIS EKS Benchmark: the control plane is AWS's, checked with the AWS CLI.
    Eks,
    /// CIS AKS Benchmark: the control plane is Azure's, checked with az.
    Aks,
}

impl Benchmark {
    pub const ALL: [Benchmark; 4] = [Benchmark::Kubernetes, Benchmark::Gke, Benchmark::Eks, Benchmark::Aks];

    /// The menu's name for the benchmark.
    pub fn title(self) -> &'static str {
        match self {
            Benchmark::Kubernetes => "CIS Kubernetes",
            Benchmark::Gke => "CIS GKE",
            Benchmark::Eks => "CIS EKS",
            Benchmark::Aks => "CIS AKS",
        }
    }

    /// What this benchmark judges, said under the picker.
    pub fn detail(self) -> &'static str {
        match self {
            Benchmark::Kubernetes => {
                "For a cluster this computer controls. The control plane's and etcd's flags are read from their pods in kube-system."
            }
            Benchmark::Gke => {
                "For Google Kubernetes Engine. The control plane is Google's, so its controls are verified with gcloud; workload and policy checks run against the cluster's objects."
            }
            Benchmark::Eks => {
                "For Amazon EKS. The control plane is AWS's, so its controls are verified with the AWS CLI; workload and policy checks run against the cluster's objects."
            }
            Benchmark::Aks => {
                "For Azure Kubernetes Service. The control plane is Azure's, so its controls are verified with az; workload and policy checks run against the cluster's objects."
            }
        }
    }
}

/// How much a finding matters, the most important first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Critical,
    High,
    Medium,
    Low,
    /// Awareness only, no change asked for.
    Info,
}

impl Severity {
    pub const ALL: [Severity; 5] = [
        Severity::Critical,
        Severity::High,
        Severity::Medium,
        Severity::Low,
        Severity::Info,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Severity::Critical => "Critical",
            Severity::High => "High",
            Severity::Medium => "Medium",
            Severity::Low => "Low",
            Severity::Info => "Info",
        }
    }
}

/// What an Advisor finding is about, so a report can be read one concern at a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Category {
    /// Workload pod specs: security contexts, images, probes, resources.
    Workloads,
    /// Roles and bindings: wildcards, broad admin grants, anonymous subjects.
    Rbac,
    /// Exposure: services, network policies, host ports.
    Network,
    /// Where sensitive values live: config maps with credential-like keys.
    Secrets,
    /// Control plane pods visible in kube-system.
    ControlPlane,
    /// Istio's VirtualServices and AuthorizationPolicies, read the way Envoy judges them.
    Mesh,
    /// Namespaces, nodes and everything else cluster-wide.
    General,
}

impl Category {
    pub const ALL: [Category; 7] = [
        Category::Workloads,
        Category::Rbac,
        Category::Network,
        Category::Secrets,
        Category::ControlPlane,
        Category::Mesh,
        Category::General,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Category::Workloads => "Workloads",
            Category::Rbac => "RBAC",
            Category::Network => "Network",
            Category::Secrets => "Secrets",
            Category::ControlPlane => "Control plane",
            Category::Mesh => "Istio",
            Category::General => "General",
        }
    }
}

/// One risky configuration the Advisor found. `target` names the object it was seen on.
#[derive(Debug, Clone)]
pub struct Finding {
    /// The rule that fired, e.g. `POD-PRIVILEGED`; shared by findings that differ only in target.
    pub check: &'static str,
    pub category: Category,
    pub severity: Severity,
    /// A short description of the object, without its kind: `ns/name` or `ns/name:container`.
    pub target: String,
    pub why: String,
    pub fix: String,
    /// Whether the target lives in the platform's own namespaces (kube-system, GKE's managed
    /// namespaces). The page hides these by default; the cluster's plumbing always runs the way
    /// its platform built it.
    pub platform: bool,
}

/// The part of the benchmark a CIS check belongs to, in the benchmark's own layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CisSection {
    ControlPlane,
    Etcd,
    Node,
    Policies,
}

impl CisSection {
    pub const ALL: [CisSection; 4] = [
        CisSection::ControlPlane,
        CisSection::Etcd,
        CisSection::Node,
        CisSection::Policies,
    ];

    pub fn title(self) -> &'static str {
        match self {
            CisSection::ControlPlane => "Control plane",
            CisSection::Etcd => "Etcd",
            CisSection::Node => "Node & kubelet",
            CisSection::Policies => "Policies",
        }
    }

    /// What the section's checks read, said once above its table.
    pub fn source(self) -> &'static str {
        match self {
            CisSection::ControlPlane => {
                "the control plane's flags read from its pods, or the platform's CLI for a managed service"
            }
            CisSection::Etcd => "etcd flags read from the etcd pod in kube-system",
            CisSection::Node => "kubelet runs on the nodes and is not reachable through the Kubernetes API",
            CisSection::Policies => "cluster objects read through the Kubernetes API",
        }
    }
}

/// Whether a CIS control was met. `Manual` means the API cannot see it and the page shows how to
/// verify it by hand; `Skipped` means the evidence for the section was not readable at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CisStatus {
    Pass,
    Fail,
    /// A softer control (usually Level 2) that is worth fixing but not counted as a failure.
    Warn,
    /// The check needs node access; the page shows the command to verify it.
    Manual,
    /// The section's evidence could not be read, so no verdict is possible.
    Skipped,
}

impl CisStatus {
    pub fn title(self) -> &'static str {
        match self {
            CisStatus::Pass => "Pass",
            CisStatus::Fail => "Fail",
            CisStatus::Warn => "Warn",
            CisStatus::Manual => "Manual",
            CisStatus::Skipped => "Skipped",
        }
    }
}

/// One CIS Kubernetes Benchmark control and its verdict for this cluster.
#[derive(Debug, Clone)]
pub struct CisCheck {
    /// The check's own stable id, e.g. `CP-01`; the page groups checks by section.
    pub id: &'static str,
    pub section: CisSection,
    /// Benchmark level: 1 is the essential hardening set, 2 the stricter one.
    pub level: u8,
    /// The control in the benchmark's wording.
    pub title: &'static str,
    pub status: CisStatus,
    /// What was seen on this cluster, as evidence for the verdict.
    pub detail: String,
    pub fix: String,
}

/// The result of one scan of one cluster, both reports at once.
#[derive(Debug, Clone)]
pub struct ScanReport {
    pub when: Timestamp,
    pub server_version: String,
    pub findings: Vec<Finding>,
    /// One check set per [`Benchmark`], all computed from the same scan, so switching benchmarks on
    /// the page needs no scan again.
    pub cis: BTreeMap<Benchmark, Vec<CisCheck>>,
    /// What the scan could not see: unreadable kinds and hidden control planes, each said plainly.
    pub notes: Vec<String>,
    /// Object counts the scan worked over, so a report can say what it covered.
    pub counted: usize,
}

impl ScanReport {
    /// Findings of one severity, most severe first.
    pub fn by_severity(&self, severity: Severity) -> impl Iterator<Item = &Finding> {
        self.findings.iter().filter(move |f| f.severity == severity)
    }

    pub fn count(&self, severity: Severity) -> usize {
        self.findings.iter().filter(|f| f.severity == severity).count()
    }

    /// The benchmark's checks, empty when the scan never ran.
    pub fn cis_checks(&self, benchmark: Benchmark) -> &[CisCheck] {
        self.cis.get(&benchmark).map(Vec::as_slice).unwrap_or(&[])
    }

    /// Share of CIS checks passed, among the ones with a verdict. `None` when nothing was judged.
    pub fn cis_score(&self, benchmark: Benchmark) -> Option<f32> {
        let checks = self.cis_checks(benchmark);
        let pass = checks.iter().filter(|c| matches!(c.status, CisStatus::Pass)).count();
        let judged = checks
            .iter()
            .filter(|c| matches!(c.status, CisStatus::Pass | CisStatus::Fail | CisStatus::Warn))
            .count();
        (judged > 0).then_some(pass as f32 / judged as f32)
    }
}

/// What a scan is doing, shared with the page so it can show progress as it happens.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ScanProgress {
    pub phase: String,
    pub step: usize,
    pub steps: usize,
}

/// How a scan runs. Reports to `progress` while collecting, then runs the fixed checks.
pub async fn run(
    conn: Arc<Connection>,
    progress: Arc<Mutex<ScanProgress>>,
    ctx: egui::Context,
) -> anyhow::Result<ScanReport> {
    let set = |phase: &str, step: usize, steps: usize| {
        *progress.lock().unwrap() = ScanProgress {
            phase: phase.to_string(),
            step,
            steps,
        };
        ctx.request_repaint();
    };
    let mut notes = Vec::new();
    let data = collect::collect(&conn, &set, &mut notes).await;
    set("Running checks", collect::Kind::ALL.len(), collect::Kind::ALL.len());
    let mut findings = advisor::scan(&data);
    findings.extend(istio::scan(&data));
    let mut cis = BTreeMap::new();
    for benchmark in Benchmark::ALL {
        cis.insert(benchmark, cis::scan(&data, &mut notes, benchmark));
    }
    set("Done", collect::Kind::ALL.len(), collect::Kind::ALL.len());
    Ok(ScanReport {
        when: util::now(),
        server_version: conn.server_version.clone(),
        counted: data.pods.len() + data.workloads.len(),
        findings,
        cis,
        notes,
    })
}

#[cfg(test)]
pub(crate) mod testing {
    use super::collect::{Data, Workload};
    use kube::api::DynamicObject;

    /// An object straight from its JSON, the way the tests write clusters.
    pub(crate) fn obj(value: serde_json::Value) -> std::sync::Arc<DynamicObject> {
        std::sync::Arc::new(serde_json::from_value(value).unwrap())
    }

    pub(crate) fn workload(kind: &str, value: serde_json::Value) -> Workload {
        let obj = obj(value);
        let spec = crate::k8s::util::get(
            &obj,
            match kind {
                "CronJob" => "/spec/jobTemplate/spec/template/spec",
                _ => "/spec/template/spec",
            },
        )
        .cloned();
        Workload {
            kind: match kind {
                "StatefulSet" => "StatefulSet",
                "DaemonSet" => "DaemonSet",
                "Job" => "Job",
                "CronJob" => "CronJob",
                _ => "Deployment",
            },
            spec,
            obj,
        }
    }

    /// A [`Data`] with every kind empty, for tests that fill in only what their checks read.
    pub(crate) fn empty_data(server_version: &str) -> Data {
        Data {
            server_version: server_version.to_string(),
            namespaces: Vec::new(),
            nodes: Vec::new(),
            pods: Vec::new(),
            workloads: Vec::new(),
            services: Vec::new(),
            configmaps: Vec::new(),
            service_accounts: Vec::new(),
            cluster_roles: Vec::new(),
            roles: Vec::new(),
            cluster_role_bindings: Vec::new(),
            role_bindings: Vec::new(),
            netpols: Vec::new(),
            virtual_services: Vec::new(),
            authz_policies: Vec::new(),
            unavailable: Vec::new(),
        }
    }
}
