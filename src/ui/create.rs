//! The Create menu's smart form. Pick a kind, fill in a few fields, most of which suggest what the
//! cluster already has (namespaces, images in use, workloads to select, services to route to,
//! secrets, config maps, storage and ingress classes), and get a manifest to create right away,
//! save to a file, or finish in the YAML editor.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine as _;
use eframe::egui::{
    self, Align, Key, Layout, Modifiers, RichText, Stroke,
    text::{CCursor, CCursorRange, LayoutJob, TextWrapping},
};
use kube::api::DynamicObject;
use serde_json::Value as Json;
use serde_yaml_ng::{Mapping, Value as Yaml};

use super::{Icon, margin, radius, size, space};
use crate::app::{Action, ClusterView};
use crate::k8s::conn::Connection;
use crate::k8s::ops;
use crate::k8s::store::Store;
use crate::k8s::util::{self, varr, vstr};
use crate::task::{self, Task};
use crate::theme::{Palette, Weight as _};
use crate::ui::dock::DockKind;

/// The narrowest dialog body that still has room for the kinds in a column of their own.
const RAIL_FROM: f32 = 800.0;
/// The narrowest a secret type's card can be without its blurb spilling out.
const TYPE_CARD_MIN: f32 = 240.0;

/// The kinds the form knows how to fill in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormKind {
    Deployment,
    Service,
    Ingress,
    ConfigMap,
    Secret,
    PersistentVolumeClaim,
    Job,
    CronJob,
    Namespace,
}

impl FormKind {
    pub const ALL: [Self; 9] = [
        Self::Deployment,
        Self::Service,
        Self::Ingress,
        Self::ConfigMap,
        Self::Secret,
        Self::PersistentVolumeClaim,
        Self::Job,
        Self::CronJob,
        Self::Namespace,
    ];

    /// The Kubernetes kind.
    pub fn kind(self) -> &'static str {
        match self {
            Self::Deployment => "Deployment",
            Self::Service => "Service",
            Self::Ingress => "Ingress",
            Self::ConfigMap => "ConfigMap",
            Self::Secret => "Secret",
            Self::PersistentVolumeClaim => "PersistentVolumeClaim",
            Self::Job => "Job",
            Self::CronJob => "CronJob",
            Self::Namespace => "Namespace",
        }
    }

    /// What the kind picker calls it.
    fn short(self) -> &'static str {
        match self {
            Self::PersistentVolumeClaim => "Volume claim",
            Self::ConfigMap => "Config map",
            Self::CronJob => "Cron job",
            other => other.kind(),
        }
    }

    /// The kind's key in [`Connection::resources`].
    pub fn key(self) -> &'static str {
        match self {
            Self::Deployment => "Deployment.apps",
            Self::Service => "Service",
            Self::Ingress => "Ingress.networking.k8s.io",
            Self::ConfigMap => "ConfigMap",
            Self::Secret => "Secret",
            Self::PersistentVolumeClaim => "PersistentVolumeClaim",
            Self::Job => "Job.batch",
            Self::CronJob => "CronJob.batch",
            Self::Namespace => "Namespace",
        }
    }

    fn blurb(self) -> &'static str {
        match self {
            Self::Deployment => "Keeps a number of pods running one container image, and replaces them when they fail.",
            Self::Service => "A stable address in front of the pods its selector picks.",
            Self::Ingress => "Routes HTTP from outside the cluster to a service, by host and path.",
            Self::ConfigMap => "Settings that pods read as environment variables or files.",
            Self::Secret => "Passwords, keys and certificates, kept apart from the pods that use them.",
            Self::PersistentVolumeClaim => "A request for storage that pods mount as a volume.",
            Self::Job => "Runs a container until it finishes once.",
            Self::CronJob => "Runs a job on a schedule.",
            Self::Namespace => "A separate space for names, quotas and access rules.",
        }
    }

    pub fn namespaced(self) -> bool {
        self != Self::Namespace
    }

    /// The form for the kind with this resource key, if there is one.
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.key() == key)
    }

    fn runs_a_container(self) -> bool {
        matches!(self, Self::Deployment | Self::Job | Self::CronJob)
    }
}

/// A key and a value: a label, an environment variable, a config map entry.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pair {
    pub key: String,
    pub value: String,
}

/// All keys of a config map or secret loaded into the container's environment.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EnvFrom {
    pub secret: bool,
    pub name: String,
}

/// What a Deployment, Job or CronJob runs.
#[derive(Clone, Debug)]
pub struct Workload {
    pub image: String,
    pub replicas: i64,
    pub port: String,
    /// Run with `sh -c`, for jobs.
    pub command: String,
    pub env: Vec<Pair>,
    pub env_from: Vec<EnvFrom>,
    pub cpu: String,
    pub memory: String,
    pub cpu_limit: String,
    pub memory_limit: String,
    pub service_account: String,
    pub pull_secret: String,
    /// Also make a Service in front of a Deployment's port.
    pub expose: bool,
    pub expose_type: String,
    pub schedule: String,
    pub restart: String,
    pub concurrency: String,
    pub backoff: i64,
    /// Path for the readiness and liveness probes; empty for none.
    pub probe_path: String,
    /// Run as non-root without extra privileges, and roll out without losing a pod.
    pub harden: bool,
}

impl Default for Workload {
    fn default() -> Self {
        Self {
            image: String::new(),
            replicas: 1,
            port: String::new(),
            command: String::new(),
            env: Vec::new(),
            env_from: Vec::new(),
            cpu: String::new(),
            memory: String::new(),
            cpu_limit: String::new(),
            memory_limit: String::new(),
            service_account: String::new(),
            pull_secret: String::new(),
            expose: false,
            expose_type: "ClusterIP".into(),
            schedule: "0 * * * *".into(),
            restart: "OnFailure".into(),
            concurrency: "Forbid".into(),
            backoff: 3,
            probe_path: String::new(),
            harden: false,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PortRow {
    pub name: String,
    pub port: String,
    pub target: String,
}

#[derive(Clone, Debug)]
pub struct ServiceForm {
    pub kind: String,
    /// The workload whose pods the selector was taken from.
    pub target: String,
    pub selector: Vec<Pair>,
    pub ports: Vec<PortRow>,
}

impl Default for ServiceForm {
    fn default() -> Self {
        Self {
            kind: "ClusterIP".into(),
            target: String::new(),
            selector: Vec::new(),
            ports: vec![PortRow {
                port: "80".into(),
                ..Default::default()
            }],
        }
    }
}

#[derive(Clone, Debug)]
pub struct IngressForm {
    pub class: String,
    pub host: String,
    pub path: String,
    pub path_type: String,
    pub service: String,
    pub port: String,
    pub tls_secret: String,
}

impl Default for IngressForm {
    fn default() -> Self {
        Self {
            class: String::new(),
            host: String::new(),
            path: "/".into(),
            path_type: "Prefix".into(),
            service: String::new(),
            port: String::new(),
            tls_secret: String::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SecretType {
    #[default]
    Opaque,
    Registry,
    Tls,
    BasicAuth,
}

impl SecretType {
    const ALL: [Self; 4] = [Self::Opaque, Self::Registry, Self::Tls, Self::BasicAuth];

    fn label(self) -> &'static str {
        match self {
            Self::Opaque => "Key/value pairs",
            Self::Registry => "Registry login",
            Self::Tls => "TLS certificate",
            Self::BasicAuth => "Username and password",
        }
    }

    fn blurb(self) -> &'static str {
        match self {
            Self::Opaque => "Any keys and values you choose",
            Self::Registry => "Pull images from a private registry",
            Self::Tls => "A certificate and its private key",
            Self::BasicAuth => "A username and password pair",
        }
    }

    fn type_name(self) -> &'static str {
        match self {
            Self::Opaque => "Opaque",
            Self::Registry => "kubernetes.io/dockerconfigjson",
            Self::Tls => "kubernetes.io/tls",
            Self::BasicAuth => "kubernetes.io/basic-auth",
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct SecretForm {
    pub ty: SecretType,
    pub data: Vec<Pair>,
    pub server: String,
    pub username: String,
    pub password: String,
    pub email: String,
    pub cert: String,
    pub key: String,
}

#[derive(Clone, Debug)]
pub struct PvcForm {
    pub size: String,
    pub access: String,
    pub class: String,
}

impl Default for PvcForm {
    fn default() -> Self {
        Self {
            size: "1Gi".into(),
            access: "ReadWriteOnce".into(),
            class: String::new(),
        }
    }
}

/// Everything typed into the form. Each kind keeps its own fields, so switching kinds and back
/// loses nothing.
#[derive(Clone, Debug)]
pub struct Draft {
    pub kind: FormKind,
    pub name: String,
    pub namespace: String,
    pub labels: Vec<Pair>,
    pub annotations: Vec<Pair>,
    pub workload: Workload,
    pub service: ServiceForm,
    pub ingress: IngressForm,
    pub config: Vec<Pair>,
    pub secret: SecretForm,
    pub pvc: PvcForm,
}

impl Draft {
    pub fn new(kind: FormKind, namespace: String) -> Self {
        Self {
            kind,
            name: String::new(),
            namespace,
            labels: Vec::new(),
            annotations: Vec::new(),
            workload: Workload::default(),
            service: ServiceForm::default(),
            ingress: IngressForm::default(),
            config: vec![Pair::default()],
            secret: SecretForm {
                data: vec![Pair::default()],
                ..Default::default()
            },
            pvc: PvcForm::default(),
        }
    }

    /// The manifest for what the form says: one YAML document per object, `---` between them.
    pub fn manifest(&self) -> String {
        self.documents()
            .iter()
            .map(|doc| serde_yaml_ng::to_string(doc).unwrap_or_else(|e| format!("# cannot render YAML: {e}\n")))
            .collect::<Vec<_>>()
            .join("---\n")
    }

    /// `Kind/name` of each object the manifest makes.
    pub fn objects(&self) -> Vec<String> {
        let mut out = vec![format!("{}/{}", self.kind.kind(), self.name.trim())];
        if self.exposes() {
            out.push(format!("Service/{}", self.name.trim()));
        }
        out
    }

    fn exposes(&self) -> bool {
        self.kind == FormKind::Deployment && self.workload.expose && port(&self.workload.port).is_some()
    }

    pub(super) fn documents(&self) -> Vec<Yaml> {
        match self.kind {
            FormKind::Deployment => {
                let mut docs = vec![self.deployment()];
                if self.exposes() {
                    docs.push(self.exposing_service());
                }
                docs
            }
            FormKind::Service => vec![self.service()],
            FormKind::Ingress => vec![self.ingress()],
            FormKind::ConfigMap => {
                let mut doc = self.head("v1", "ConfigMap", self.extra_labels());
                let data = pairs_map(&self.config);
                if !data.is_empty() {
                    doc = doc.set("data", data);
                }
                vec![doc.into()]
            }
            FormKind::Secret => vec![self.secret()],
            FormKind::PersistentVolumeClaim => vec![self.claim()],
            FormKind::Job => vec![self.job()],
            FormKind::CronJob => vec![self.cron_job()],
            FormKind::Namespace => vec![self.head("v1", "Namespace", self.extra_labels()).into()],
        }
    }

    /// `apiVersion`, `kind` and `metadata`, which every document starts with.
    fn head(&self, api_version: &str, kind: &str, labels: Mapping) -> Map {
        self.head_with(api_version, kind, labels, pairs_map(&self.annotations))
    }

    fn head_with(&self, api_version: &str, kind: &str, labels: Mapping, annotations: Mapping) -> Map {
        let mut meta = Map::new().set("name", self.name.trim());
        if kind != "Namespace" {
            meta = meta.set("namespace", self.namespace.trim());
        }
        if !labels.is_empty() {
            meta = meta.set("labels", labels);
        }
        if !annotations.is_empty() {
            meta = meta.set("annotations", annotations);
        }
        Map::new()
            .set("apiVersion", api_version)
            .set("kind", kind)
            .set("metadata", meta)
    }

    fn extra_labels(&self) -> Mapping {
        pairs_map(&self.labels)
    }

    /// `app: <name>` and the form's labels: what a workload's pods carry.
    fn app_labels(&self) -> Mapping {
        let mut labels = Mapping::new();
        labels.insert("app".into(), self.name.trim().into());
        for (key, value) in pairs_map(&self.labels) {
            labels.insert(key, value);
        }
        labels
    }

    /// The label the workload's selector and its Service match on.
    fn selector(&self) -> Mapping {
        let mut selector = Mapping::new();
        let app = self.app_labels().get("app").cloned().unwrap_or_default();
        selector.insert("app".into(), app);
        selector
    }

    fn container(&self) -> Yaml {
        let w = &self.workload;
        let mut c = Map::new()
            .set("name", container_name(&self.name))
            .set("image", w.image.trim());
        if self.kind != FormKind::Deployment && !w.command.trim().is_empty() {
            c = c.set("command", vec!["sh", "-c", w.command.trim()]);
        }
        if let Some(port) = port(&w.port) {
            c = c.set("ports", vec![Yaml::from(Map::new().set("containerPort", port))]);
        }
        let env: Vec<Yaml> = w
            .env
            .iter()
            .filter(|e| !e.key.trim().is_empty())
            .map(|e| {
                Map::new()
                    .set("name", e.key.trim())
                    .set("value", e.value.as_str())
                    .into()
            })
            .collect();
        if !env.is_empty() {
            c = c.set("env", env);
        }
        let from: Vec<Yaml> = w
            .env_from
            .iter()
            .filter(|f| !f.name.trim().is_empty())
            .map(|f| {
                let source = if f.secret { "secretRef" } else { "configMapRef" };
                Map::new().set(source, Map::new().set("name", f.name.trim())).into()
            })
            .collect();
        if !from.is_empty() {
            c = c.set("envFrom", from);
        }
        let requests = quantities(&w.cpu, &w.memory);
        let limits = quantities(&w.cpu_limit, &w.memory_limit);
        if !requests.is_empty() || !limits.is_empty() {
            let mut resources = Map::new();
            if !requests.is_empty() {
                resources = resources.set("requests", requests);
            }
            if !limits.is_empty() {
                resources = resources.set("limits", limits);
            }
            c = c.set("resources", resources);
        }
        let probe_path = w.probe_path.trim();
        if let (false, Some(number)) = (probe_path.is_empty(), port(&w.port)) {
            let probe = |delay: i64| -> Yaml {
                Map::new()
                    .set("httpGet", Map::new().set("path", probe_path).set("port", number))
                    .set("initialDelaySeconds", delay)
                    .set("periodSeconds", 10)
                    .into()
            };
            c = c.set("readinessProbe", probe(5)).set("livenessProbe", probe(15));
        }
        if w.harden {
            c = c.set(
                "securityContext",
                Map::new()
                    .set("allowPrivilegeEscalation", false)
                    .set("runAsNonRoot", true)
                    .set("capabilities", Map::new().set("drop", vec!["ALL"]))
                    .set("seccompProfile", Map::new().set("type", "RuntimeDefault")),
            );
        }
        c.into()
    }

    fn pod_spec(&self, restart: Option<&str>) -> Map {
        let w = &self.workload;
        let mut spec = Map::new();
        if let Some(restart) = restart {
            spec = spec.set("restartPolicy", restart);
        }
        spec = spec.text("serviceAccountName", &w.service_account);
        if !w.pull_secret.trim().is_empty() {
            spec = spec.set(
                "imagePullSecrets",
                vec![Yaml::from(Map::new().set("name", w.pull_secret.trim()))],
            );
        }
        spec.set("containers", vec![self.container()])
    }

    fn deployment(&self) -> Yaml {
        let labels = self.app_labels();
        let mut spec = Map::new()
            .set("replicas", self.workload.replicas)
            .set("selector", Map::new().set("matchLabels", self.selector()))
            .set(
                "template",
                Map::new()
                    .set("metadata", Map::new().set("labels", labels.clone()))
                    .set("spec", self.pod_spec(None)),
            );
        if self.workload.harden {
            // A new pod is ready before an old one goes.
            spec = spec.set(
                "strategy",
                Map::new()
                    .set("type", "RollingUpdate")
                    .set("rollingUpdate", Map::new().set("maxUnavailable", 0).set("maxSurge", 1)),
            );
        }
        self.head("apps/v1", "Deployment", labels).set("spec", spec).into()
    }

    fn exposing_service(&self) -> Yaml {
        let port = port(&self.workload.port).unwrap_or(80);
        let spec = service_type(Map::new(), &self.workload.expose_type)
            .set("selector", self.selector())
            .set(
                "ports",
                vec![Yaml::from(Map::new().set("port", port).set("targetPort", port))],
            );
        self.head_with("v1", "Service", self.app_labels(), Mapping::new())
            .set("spec", spec)
            .into()
    }

    fn job_spec(&self) -> Map {
        Map::new().set("backoffLimit", self.workload.backoff).set(
            "template",
            Map::new().set("spec", self.pod_spec(Some(&self.workload.restart))),
        )
    }

    fn job(&self) -> Yaml {
        self.head("batch/v1", "Job", self.extra_labels())
            .set("spec", self.job_spec())
            .into()
    }

    fn cron_job(&self) -> Yaml {
        let spec = Map::new()
            .set("schedule", self.workload.schedule.trim())
            .set("concurrencyPolicy", self.workload.concurrency.as_str())
            .set("jobTemplate", Map::new().set("spec", self.job_spec()));
        self.head("batch/v1", "CronJob", self.extra_labels())
            .set("spec", spec)
            .into()
    }

    fn service(&self) -> Yaml {
        let s = &self.service;
        let mut spec = service_type(Map::new(), &s.kind);
        let selector = pairs_map(&s.selector);
        if !selector.is_empty() {
            spec = spec.set("selector", selector);
        }
        let ports: Vec<Yaml> = s
            .ports
            .iter()
            .filter_map(|row| {
                let number = port(&row.port)?;
                let mut m = Map::new().text("name", &row.name).set("port", number);
                let target = row.target.trim();
                if !target.is_empty() {
                    m = m.set("targetPort", number_or_name(target));
                }
                Some(m.into())
            })
            .collect();
        if !ports.is_empty() {
            spec = spec.set("ports", ports);
        }
        self.head("v1", "Service", self.extra_labels()).set("spec", spec).into()
    }

    fn ingress(&self) -> Yaml {
        let i = &self.ingress;
        let host = i.host.trim();
        let mut spec = Map::new().text("ingressClassName", &i.class);
        if !i.tls_secret.trim().is_empty() {
            let mut tls = Map::new();
            if !host.is_empty() {
                tls = tls.set("hosts", vec![host]);
            }
            spec = spec.set("tls", vec![Yaml::from(tls.set("secretName", i.tls_secret.trim()))]);
        }
        let port = match i.port.trim().parse::<i64>() {
            Ok(n) => Map::new().set("number", n),
            Err(_) => Map::new().set("name", i.port.trim()),
        };
        let path = if i.path.trim().is_empty() { "/" } else { i.path.trim() };
        let path = Map::new().set("path", path).set("pathType", i.path_type.as_str()).set(
            "backend",
            Map::new().set("service", Map::new().set("name", i.service.trim()).set("port", port)),
        );
        let rule = Map::new()
            .text("host", host)
            .set("http", Map::new().set("paths", vec![Yaml::from(path)]));
        spec = spec.set("rules", vec![Yaml::from(rule)]);
        self.head("networking.k8s.io/v1", "Ingress", self.extra_labels())
            .set("spec", spec)
            .into()
    }

    fn secret(&self) -> Yaml {
        let s = &self.secret;
        let mut data = Mapping::new();
        match s.ty {
            SecretType::Opaque => data = pairs_map(&s.data),
            SecretType::Registry => {
                let server = if s.server.trim().is_empty() {
                    "https://index.docker.io/v1/"
                } else {
                    s.server.trim()
                };
                let auth = base64::engine::general_purpose::STANDARD.encode(format!("{}:{}", s.username, s.password));
                let mut login = serde_json::Map::new();
                login.insert("username".into(), s.username.clone().into());
                login.insert("password".into(), s.password.clone().into());
                if !s.email.trim().is_empty() {
                    login.insert("email".into(), s.email.trim().into());
                }
                login.insert("auth".into(), auth.into());
                let config = serde_json::json!({ "auths": { server: login } });
                data.insert(".dockerconfigjson".into(), config.to_string().into());
            }
            SecretType::Tls => {
                data.insert("tls.crt".into(), s.cert.as_str().into());
                data.insert("tls.key".into(), s.key.as_str().into());
            }
            SecretType::BasicAuth => {
                data.insert("username".into(), s.username.as_str().into());
                data.insert("password".into(), s.password.as_str().into());
            }
        }
        let mut doc = self
            .head("v1", "Secret", self.extra_labels())
            .set("type", s.ty.type_name());
        if !data.is_empty() {
            doc = doc.set("stringData", data);
        }
        doc.into()
    }

    fn claim(&self) -> Yaml {
        let c = &self.pvc;
        let spec = Map::new()
            .set("accessModes", vec![c.access.as_str()])
            .text("storageClassName", &c.class)
            .set(
                "resources",
                Map::new().set("requests", Map::new().set("storage", c.size.trim())),
            );
        self.head("v1", "PersistentVolumeClaim", self.extra_labels())
            .set("spec", spec)
            .into()
    }

    /// What stops the manifest from being created, most important first. Saving it or opening it
    /// in the editor is always possible.
    pub fn problems(&self, hints: &Hints) -> Vec<String> {
        let mut out = Vec::new();
        let name = self.name.trim();
        let kind = self.kind.kind();
        if name.is_empty() {
            out.push(format!("Give the {} a name", self.kind.short().to_lowercase()));
        } else if !valid_name(self.kind, name) {
            out.push(if self.kind == FormKind::Service {
                "Service names are lowercase letters, digits and '-', start with a letter and end with a letter or digit"
                    .into()
            } else {
                "Names are lowercase letters, digits and '-', and start and end with a letter or digit".into()
            });
        } else if self.kind == FormKind::CronJob && name.len() > 52 {
            out.push("Cron job names are at most 52 characters".into());
        } else if matches!(self.kind, FormKind::Deployment | FormKind::Job) && name.len() > 63 {
            // The name goes into a label (`app` for the Deployment's pods, `job-name` for a Job's),
            // and label values stop at 63.
            out.push(format!("{kind} names are at most 63 characters"));
        } else if self.exposes() && !dns_1035_label(name) {
            // Checked here so the Deployment isn't created and then its Service refused.
            out.push("To expose it, the name must start with a letter and have no dots, as a Service name".into());
        } else if hints.taken(self.kind.key(), name) {
            let place = if self.kind.namespaced() {
                format!(" in {}", self.namespace.trim())
            } else {
                String::new()
            };
            out.push(format!("A {kind} named {name} already exists{place}"));
        } else if self.exposes() && hints.taken("Service", name) {
            out.push(format!(
                "A Service named {name} already exists in {}",
                self.namespace.trim()
            ));
        }
        if self.kind.namespaced() {
            let ns = self.namespace.trim();
            if ns.is_empty() {
                out.push("Pick a namespace".into());
            } else if !hints.namespaces.is_empty() && !hints.namespaces.iter().any(|h| h.value == ns) {
                out.push(format!("There is no namespace {ns}; create it first"));
            }
        }
        match self.kind {
            FormKind::Deployment | FormKind::Job | FormKind::CronJob => self.workload_problems(&mut out),
            FormKind::Service => {
                let rows: Vec<&PortRow> = self
                    .service
                    .ports
                    .iter()
                    .filter(|r| !r.port.trim().is_empty())
                    .collect();
                if rows.is_empty() {
                    out.push("Add a port".into());
                }
                for row in &rows {
                    if port(&row.port).is_none() {
                        out.push(format!("Port {} isn't a number from 1 to 65535", row.port.trim()));
                    }
                }
                if rows.len() > 1 && rows.iter().any(|r| r.name.trim().is_empty()) {
                    out.push("Name every port when there are several".into());
                }
                if self.service.kind != "ExternalName" && pairs_map(&self.service.selector).is_empty() {
                    out.push("Pick the pods to send traffic to, or add a selector".into());
                }
            }
            FormKind::Ingress => {
                if self.ingress.service.trim().is_empty() {
                    out.push("Pick the service to route to".into());
                }
                if self.ingress.port.trim().is_empty() {
                    out.push("Pick the service port".into());
                }
                if !self.ingress.path.trim().is_empty() && !self.ingress.path.trim().starts_with('/') {
                    out.push("Paths start with '/'".into());
                }
            }
            FormKind::ConfigMap => data_problems(&self.config, &mut out),
            FormKind::Secret => match self.secret.ty {
                SecretType::Opaque => data_problems(&self.secret.data, &mut out),
                SecretType::Registry | SecretType::BasicAuth => {
                    if self.secret.username.trim().is_empty() {
                        out.push("Enter the username".into());
                    }
                }
                SecretType::Tls => {
                    if !self.secret.cert.contains("BEGIN") || !self.secret.key.contains("BEGIN") {
                        out.push("Paste the certificate and its key in PEM form".into());
                    }
                }
            },
            FormKind::PersistentVolumeClaim => {
                if !super::configure::is_memory(self.pvc.size.trim()) {
                    out.push("Size is an amount like 10Gi".into());
                }
            }
            FormKind::Namespace => {}
        }
        for pair in &self.labels {
            let key = pair.key.trim();
            if key.is_empty() {
                continue;
            }
            if !valid_label_key(key) {
                out.push(format!("{key} isn't a valid label key"));
            } else if !valid_label_value(pair.value.trim()) {
                out.push(format!(
                    "The value of label {key} must be 63 letters, digits, '-', '_' or '.' at most"
                ));
            }
        }
        out
    }

    fn workload_problems(&self, out: &mut Vec<String>) {
        let w = &self.workload;
        if w.image.trim().is_empty() {
            out.push("Pick the image to run".into());
        } else if w.image.trim().contains(char::is_whitespace) {
            out.push("Image names have no spaces".into());
        }
        if !w.port.trim().is_empty() && port(&w.port).is_none() {
            out.push("The container port is a number from 1 to 65535".into());
        }
        if self.kind == FormKind::Deployment && w.expose && port(&w.port).is_none() {
            out.push("Set the container port the Service sends traffic to".into());
        }
        if self.kind == FormKind::CronJob && !valid_schedule(&w.schedule) {
            out.push("The schedule is five cron fields, like 0 * * * *, or @hourly".into());
        }
        for (text, what) in [(&w.cpu, "CPU request"), (&w.cpu_limit, "CPU limit")] {
            if !text.trim().is_empty() && !super::configure::is_cpu(text.trim()) {
                out.push(format!("{what} is cores like 0.5 or millicores like 500m"));
            }
        }
        for (text, what) in [(&w.memory, "Memory request"), (&w.memory_limit, "Memory limit")] {
            if !text.trim().is_empty() && !super::configure::is_memory(text.trim()) {
                out.push(format!("{what} is an amount like 256Mi or 1Gi"));
            }
        }
        let mut seen = BTreeSet::new();
        for e in &w.env {
            let key = e.key.trim();
            if key.is_empty() {
                continue;
            }
            if !valid_env_name(key) {
                out.push(format!("{key} isn't a valid variable name"));
            } else if !seen.insert(key) {
                out.push(format!("{key} is set twice"));
            }
        }
    }
}

fn data_problems(pairs: &[Pair], out: &mut Vec<String>) {
    let mut seen = BTreeSet::new();
    for pair in pairs {
        let key = pair.key.trim();
        if key.is_empty() {
            if !pair.value.is_empty() {
                out.push("Give every value a key".into());
            }
            continue;
        }
        if !valid_data_key(key) {
            out.push(format!(
                "{key} isn't a valid key: use letters, digits, '-', '_' and '.'"
            ));
        } else if !seen.insert(key) {
            out.push(format!("{key} is there twice"));
        }
    }
}

// ---- the window ----

/// The smart form of one cluster: the draft, what the cluster offers for its fields, and the
/// create or save in flight. It is kept when closed, so reopening it picks up where it was left.
pub struct SmartForm {
    pub open: bool,
    pub draft: Draft,
    pub hints: Hints,
    creating: Option<Task<Vec<String>>>,
    saving: Option<Task<Option<PathBuf>>>,
    error: Option<String>,
    note: Option<String>,
    /// Put the caret in the name field on the next frame.
    focus_name: bool,
    /// The tab of the form being filled in.
    tab: usize,
}

impl SmartForm {
    pub fn new(kind: FormKind, namespace: String) -> Self {
        Self {
            open: true,
            draft: Draft::new(kind, namespace),
            hints: Hints::default(),
            creating: None,
            saving: None,
            error: None,
            note: None,
            focus_name: true,
            tab: 0,
        }
    }

    /// Opens the form again, on `kind` when one is asked for.
    pub fn reopen(&mut self, kind: Option<FormKind>) {
        self.open = true;
        self.focus_name = true;
        if let Some(kind) = kind {
            self.draft.kind = kind;
            self.tab = 0;
        }
    }

    pub fn busy(&self) -> bool {
        self.creating.is_some()
    }
}

/// Opens the smart form on the kind of the page being looked at, or brings back the one left.
pub fn open(view: &mut ClusterView) {
    let kind = match &view.page {
        crate::k8s::kinds::Page::Kind(key) => FormKind::from_key(key),
        _ => None,
    };
    let namespace = view.target_namespace();
    match &mut view.smart_form {
        Some(form) => form.reopen(kind),
        None => view.smart_form = Some(SmartForm::new(kind.unwrap_or(FormKind::Deployment), namespace)),
    }
}

/// Draws the smart form over the cluster while it is open, and finishes its background work.
pub fn show(
    ctx: &egui::Context,
    view: &mut ClusterView,
    conn: &Arc<Connection>,
    p: &Palette,
    actions: &mut Vec<Action>,
) {
    let Some(form) = &mut view.smart_form else { return };
    if let Some(result) = task::poll(&mut form.creating) {
        match result {
            Ok(names) => {
                actions.push(Action::Toast(format!("Created {}", names.join(", ")), false));
                view.smart_form = None;
                return;
            }
            Err(err) => form.error = Some(crate::app::operation_error(&err)),
        }
    }
    if let Some(result) = task::poll(&mut form.saving) {
        match result {
            Ok(Some(path)) => {
                form.error = None;
                form.note = Some(format!("Saved to {}", path.display()));
            }
            Ok(None) => {}
            Err(err) => form.error = Some(format!("Couldn't save the YAML: {err:#}")),
        }
    }
    if !form.open {
        return;
    }
    form.hints.refresh(conn, form.draft.namespace.trim());

    let mut close = false;
    let mut to_editor = None;
    let modal = egui::Modal::new(egui::Id::unique("smart-form"))
        .frame(super::dialog_frame(p))
        .backdrop_color(egui::Color32::from_black_alpha(150))
        .show(ctx, |ui| {
            let screen = ui.ctx().content_rect();
            let chrome = 2.0 * (space::XL + space::XL);
            let width = (screen.width() - chrome).min(super::width::DIALOG_XL - 2.0 * space::XL);
            // A zoomed-in window has no room for a third column, so the kinds go above the form.
            let rail = width >= RAIL_FROM;
            let below = if rail { 230.0 } else { 330.0 };
            let body = (screen.height() - below).clamp(220.0, 720.0);
            ui.set_width(width);
            close |= header(ui, p);
            if !rail {
                kind_chips(ui, form, conn, p);
            }

            let nav = if rail {
                super::width::DIALOG_NAV + space::XL
            } else {
                0.0
            };
            let form_width = ((width - nav - space::XL) * 0.55).floor();
            let preview_width = width - nav - space::XL - form_width;
            let mut yaml = String::new();
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = space::XL;
                if rail {
                    column(ui, super::width::DIALOG_NAV, body, |ui| {
                        super::scroll_to_edge(ui, space::M, |ui| kind_rail(ui, form, conn, p));
                    });
                }
                column(ui, form_width, body, |ui| {
                    super::scroll_within(
                        ui,
                        space::XL,
                        egui::ScrollArea::vertical().id_salt(("smart-form-fields", form.draft.kind.key())),
                        |area, ui| {
                            area.show(ui, |ui| {
                                // Room for the scroll bar, so it never sits on the fields.
                                ui.set_width(ui.available_width() - space::M);
                                fields(ui, &mut form.draft, &form.hints, &mut form.focus_name, &mut form.tab, p);
                                ui.add_space(space::L);
                            })
                        },
                    );
                });
                yaml = form.draft.manifest();
                column(ui, preview_width, body, |ui| preview(ui, &yaml, p));
            });
            if footer(ui, form, conn, &yaml, p) {
                to_editor = Some(yaml);
            }
        });
    if modal.should_close() && !form.busy() {
        close = true;
    }
    if close {
        form.open = false;
    }
    if let Some(text) = to_editor {
        let namespace = form.draft.namespace.trim().to_string();
        form.open = false;
        view.dock.open_tab(DockKind::create_with(namespace, text));
    }
}

/// A column of the dialog, `width` by `height` whatever is in it.
fn column(ui: &mut egui::Ui, width: f32, height: f32, add: impl FnOnce(&mut egui::Ui)) {
    ui.allocate_ui_with_layout(egui::vec2(width, height), Layout::top_down(Align::LEFT), |ui| {
        ui.set_width(width);
        ui.set_height(height);
        add(ui);
    });
}

/// Title and close button. Returns whether the close button was clicked.
fn header(ui: &mut egui::Ui, p: &Palette) -> bool {
    let mut close = false;
    ui.horizontal(|ui| {
        ui.label(
            RichText::new("New resource")
                .size(super::text::XL)
                .semibold()
                .color(p.text),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            close = super::icon_button(ui, Icon::Close, "Close", p).clicked();
        });
    });
    ui.add_space(space::XS);
    ui.label(
        RichText::new(
            "Fill in the form; the fields suggest what this cluster already has. The YAML follows as you type.",
        )
        .color(p.muted),
    );
    ui.add_space(space::L);
    close
}

impl SmartForm {
    fn pick(&mut self, kind: FormKind) {
        self.draft.kind = kind;
        self.tab = 0;
        self.error = None;
    }
}

/// The kind picker down the left side, grouped as the cluster's sidebar groups them.
fn kind_rail(ui: &mut egui::Ui, form: &mut SmartForm, conn: &Connection, p: &Palette) {
    use FormKind::*;
    const GROUPS: [(&str, &[FormKind]); 4] = [
        ("Workloads", &[Deployment, Job, CronJob]),
        ("Network", &[Service, Ingress]),
        ("Config & storage", &[ConfigMap, Secret, PersistentVolumeClaim]),
        ("Cluster", &[Namespace]),
    ];
    ui.spacing_mut().item_spacing.y = space::XXS;
    let mut first = true;
    for (title, kinds) in GROUPS {
        let served: Vec<_> = kinds.iter().filter(|k| conn.resource(k.key()).is_some()).collect();
        if served.is_empty() {
            continue;
        }
        if !std::mem::take(&mut first) {
            ui.add_space(space::M);
        }
        super::caption(ui, title, p);
        ui.add_space(space::XXS);
        for &kind in served {
            let size = egui::vec2(ui.available_width(), size::NAV_ROW);
            if kind_option(ui, kind.short(), size, form.draft.kind == kind, false, p).clicked() {
                form.pick(kind);
            }
        }
    }
}

/// The kind picker as a wrapping row, for a window too narrow for the side column.
fn kind_chips(ui: &mut egui::Ui, form: &mut SmartForm, conn: &Connection, p: &Palette) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(space::XS, space::XS);
        for kind in FormKind::ALL {
            if conn.resource(kind.key()).is_none() {
                continue;
            }
            let font = egui::FontId::new(super::text::M, crate::theme::medium());
            let label = ui
                .painter()
                .layout_no_wrap(kind.short().to_string(), font, p.text)
                .size();
            let size = egui::vec2(label.x + 2.0 * space::M, size::CONTROL);
            if kind_option(ui, kind.short(), size, form.draft.kind == kind, true, p).clicked() {
                form.pick(kind);
            }
        }
    });
    ui.add_space(space::M);
}

/// The buttons, and a line on what is wrong or what happened. Returns whether "Edit as YAML" was
/// clicked.
fn footer(ui: &mut egui::Ui, form: &mut SmartForm, conn: &Arc<Connection>, yaml: &str, p: &Palette) -> bool {
    let problems = form.draft.problems(&form.hints);
    let mut to_editor = false;
    ui.add_space(space::M);
    ui.separator();
    ui.add_space(space::S);
    ui.allocate_ui_with_layout(
        egui::vec2(ui.available_width(), size::CONTROL),
        Layout::right_to_left(Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.x = space::S;
            let busy = form.creating.is_some();
            let label = if busy { "Creating" } else { "Create" };
            let create = ui
                .add_enabled(problems.is_empty() && !busy, super::Button::new(label, p).primary())
                .on_hover_text("Create these objects in the cluster")
                .on_disabled_hover_text(problems.first().cloned().unwrap_or_default());
            if create.clicked() {
                let (conn, text, namespace) = (conn.clone(), yaml.to_string(), form.draft.namespace.trim().to_string());
                form.error = None;
                form.note = None;
                form.creating = Some(Task::spawn(ui.ctx(), async move {
                    ops::create_yaml(conn, text, namespace).await
                }));
            }
            let save = ui
                .add_enabled(form.saving.is_none(), super::Button::new("Save", p))
                .on_hover_text("Save the YAML to a file");
            if save.clicked() {
                form.saving = Some(save_manifest(ui.ctx(), &form.draft, yaml));
            }
            if super::tool_button(ui, "Edit as YAML", p)
                .on_hover_text("Open the YAML in the editor, for what the form doesn't cover")
                .clicked()
            {
                to_editor = true;
            }
            if busy {
                ui.add(egui::Spinner::new());
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                let (text, color) = if let Some(err) = &form.error {
                    (err.clone(), p.error)
                } else if let Some(problem) = problems.first() {
                    (problem.clone(), p.warning)
                } else if let Some(note) = &form.note {
                    (note.clone(), p.ok)
                } else {
                    (format!("Creates {}", form.draft.objects().join(" and ")), p.muted)
                };
                let line = ui.add(egui::Label::new(RichText::new(text).size(super::text::S).color(color)).truncate());
                if problems.len() > 1 && form.error.is_none() {
                    line.on_hover_text(problems.join("\n"));
                }
            });
        },
    );
    to_editor
}

/// Asks where to save the manifest and writes it there. A secret's file is readable only by the
/// user, since it holds the secret in the clear.
fn save_manifest(ctx: &egui::Context, draft: &Draft, yaml: &str) -> Task<Option<PathBuf>> {
    let kind = draft.kind.kind().to_lowercase();
    let file_name = match draft.name.trim() {
        "" => format!("{kind}.yaml"),
        name => format!("{name}-{kind}.yaml"),
    };
    let private = draft.kind == FormKind::Secret;
    let text = yaml.to_string();
    Task::spawn(ctx, async move {
        let picked = rfd::AsyncFileDialog::new()
            .set_title("Save YAML")
            .set_file_name(file_name)
            .add_filter("YAML", &["yaml", "yml"])
            .save_file()
            .await;
        let Some(file) = picked else { return Ok(None) };
        let path = file.path().to_path_buf();
        write_manifest(&path, &text, private)?;
        Ok(Some(path))
    })
}

fn write_manifest(path: &Path, text: &str, private: bool) -> anyhow::Result<()> {
    if private {
        // A new file readable only by the user, renamed into place: the mode an existing file at
        // the chosen path had (often readable by everyone) must not carry over to the secret.
        return crate::catalog::write_private(path, text.as_bytes());
    }
    std::fs::write(path, text)?;
    Ok(())
}

/// The manifest as it stands, highlighted, with a button to copy it.
pub(super) fn preview(ui: &mut egui::Ui, yaml: &str, p: &Palette) {
    ui.allocate_ui_with_layout(
        egui::vec2(ui.available_width(), size::CONTROL_S),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.label(RichText::new("YAML").size(12.0).medium().color(p.muted));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add(super::Button::new("Copy", p).icon(Icon::Copy))
                    .on_hover_text("Copy the YAML")
                    .clicked()
                {
                    super::copy(ui.ctx(), yaml, "YAML");
                }
            });
        },
    );
    ui.add_space(space::XS);
    egui::Frame::new()
        .fill(p.terminal_bg)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(radius::M)
        .inner_margin(super::margin_xy(space::M, space::S))
        .show(ui, |ui| {
            let fill = ui.available_height();
            super::scroll_within(
                ui,
                space::M,
                egui::ScrollArea::both().id_salt("smart-form-preview"),
                |area, ui| {
                    // The same read-only view as the Yaml tab, with its line numbers.
                    area.show(ui, |ui| super::yaml::view_with_height(ui, yaml, fill, p))
                },
            );
        });
}

/// A choice in the kind picker: a centred chip, or a full-width row of the side column.
fn kind_option(
    ui: &mut egui::Ui,
    label: &str,
    size: egui::Vec2,
    selected: bool,
    chip: bool,
    p: &Palette,
) -> egui::Response {
    let font = egui::FontId::new(super::text::M, crate::theme::medium());
    let color = if selected { p.accent } else { p.text };
    let galley = ui.painter().layout_no_wrap(label.to_string(), font, color);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, selected, label));
    if ui.is_rect_visible(rect) {
        let fill = if selected {
            p.tint(p.accent, p.panel, 0.14)
        } else if response.hovered() {
            p.hover()
        } else {
            egui::Color32::TRANSPARENT
        };
        let stroke = match (chip, selected) {
            (false, _) => egui::Color32::TRANSPARENT,
            (true, true) => p.tint(p.accent, p.border, 0.6),
            (true, false) => p.border,
        };
        ui.painter().rect(
            rect,
            radius::M,
            fill,
            Stroke::new(1.0, stroke),
            egui::StrokeKind::Inside,
        );
        let at = if chip {
            rect.center() - galley.size() / 2.0
        } else {
            egui::pos2(rect.left() + space::M, rect.center().y - galley.size().y / 2.0)
        };
        ui.painter().galley(at, galley, color);
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

// ---- fields ----

fn fields(ui: &mut egui::Ui, d: &mut Draft, h: &Hints, focus_name: &mut bool, tab: &mut usize, p: &Palette) {
    super::config_form::style(ui, p);
    ui.spacing_mut().item_spacing.y = space::S;

    ui.label(
        RichText::new(d.kind.short())
            .size(super::text::L)
            .semibold()
            .color(p.text),
    );
    note(ui, d.kind.blurb(), p);
    ui.add_space(space::XS);
    group(ui, "Basics", p, |ui| identity(ui, d, h, focus_name, p));

    let names = tabs(d.kind);
    *tab = (*tab).min(names.len() - 1);
    ui.add_space(space::S);
    tab_bar(ui, names, tab, p);
    ui.add_space(space::S);
    let t = names[*tab];

    if t == LABELS {
        labels_tab(ui, d, p);
        return;
    }
    match d.kind {
        FormKind::Deployment | FormKind::Job | FormKind::CronJob => workload_fields(ui, d, h, t, p),
        FormKind::Service => service_fields(ui, d, h, t, p),
        FormKind::Ingress => ingress_fields(ui, d, h, t, p),
        FormKind::ConfigMap => group(ui, "Data", p, |ui| {
            data_rows(ui, "config", &mut d.config, false, p);
            if add_button(ui, "Add key", p) {
                d.config.push(Pair::default());
            }
        }),
        FormKind::Secret => secret_fields(ui, d, h, p),
        FormKind::PersistentVolumeClaim => {
            let c = &mut d.pvc;
            group(ui, "Storage", p, |ui| {
                let (width, half) = widths(ui);
                row(ui, |ui| {
                    field(ui, half, "Size", p, |ui| {
                        combo(ui, "size", &mut c.size, "e.g. 10Gi", half, &fixed(SIZES), true, p);
                    });
                    field(ui, half, "Access", p, |ui| {
                        choice(ui, &mut c.access, ACCESS_MODES, half, p)
                    });
                });
                let class_hint = match &h.default_storage_class {
                    Some(name) => format!("cluster default ({name})"),
                    None => "cluster default".into(),
                };
                field(ui, width, "Storage class", p, |ui| {
                    combo(
                        ui,
                        "storage-class",
                        &mut c.class,
                        &class_hint,
                        width,
                        &h.storage_classes,
                        false,
                        p,
                    );
                });
            });
        }
        FormKind::Namespace => {}
    }
}

/// A titled card holding fields that belong together.
fn group(ui: &mut egui::Ui, title: &str, p: &Palette, add: impl FnOnce(&mut egui::Ui)) {
    super::card_frame(p).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = space::S;
        super::caption(ui, title, p);
        add(ui);
    });
    ui.add_space(space::XS);
}

/// The width of a field spanning the row, and of one of two side by side.
fn widths(ui: &egui::Ui) -> (f32, f32) {
    let width = ui.available_width();
    (width, ((width - space::S) / 2.0).floor())
}

/// The name and namespace every object starts with.
fn identity(ui: &mut egui::Ui, d: &mut Draft, h: &Hints, focus_name: &mut bool, p: &Palette) {
    let (width, half) = widths(ui);
    let name_hints = match d.kind {
        FormKind::Service => h.workload_hints(),
        FormKind::Ingress => h.service_hints(),
        _ => Vec::new(),
    };
    let name_width = if d.kind.namespaced() { half } else { width };
    row(ui, |ui| {
        field(ui, name_width, "Name", p, |ui| {
            let name = combo(
                ui,
                "name",
                &mut d.name,
                name_hint(d.kind),
                name_width,
                &name_hints,
                false,
                p,
            );
            if std::mem::take(focus_name) {
                name.response.request_focus();
            }
            if let Some(i) = name.picked {
                match d.kind {
                    FormKind::Service => use_workload(&mut d.service, &h.workloads[i]),
                    FormKind::Ingress => use_service(&mut d.ingress, &h.services[i]),
                    _ => {}
                }
            }
        });
        if d.kind.namespaced() {
            field(ui, half, "Namespace", p, |ui| {
                combo(
                    ui,
                    "namespace",
                    &mut d.namespace,
                    "namespace",
                    half,
                    &h.namespaces,
                    false,
                    p,
                );
            });
        }
    });
}

/// Rancher's "Labels & Annotations" tab: the two key/value lists every object carries.
fn labels_tab(ui: &mut egui::Ui, d: &mut Draft, p: &Palette) {
    group(ui, "Labels", p, |ui| {
        if d.kind.runs_a_container() {
            let app = match d.name.trim() {
                "" => "<name>",
                name => name,
            };
            note(
                ui,
                &format!("Pods also get app: {app}, which is what the selector matches."),
                p,
            );
        }
        if !d.labels.is_empty() {
            columns(ui, "Key", "Value", p);
        }
        let key_hints = label_key_hints(d.kind);
        pair_rows(ui, "labels", &mut d.labels, ("key", "value"), &key_hints, false, p);
        if add_button(ui, "Add label", p) {
            d.labels.push(Pair::default());
        }
    });
    group(ui, "Annotations", p, |ui| {
        note(ui, "Notes for people and tools; they don't select anything.", p);
        if !d.annotations.is_empty() {
            columns(ui, "Key", "Value", p);
        }
        pair_rows(ui, "annotations", &mut d.annotations, ("key", "value"), &[], false, p);
        if add_button(ui, "Add annotation", p) {
            d.annotations.push(Pair::default());
        }
    });
}

const LABELS: &str = "Labels & Annotations";

/// The tabs of each kind's form, as Rancher splits them: what the object is first, the extras after.
fn tabs(kind: FormKind) -> &'static [&'static str] {
    match kind {
        FormKind::Deployment | FormKind::Job | FormKind::CronJob => {
            &["General", "Environment", "Resources", "Pod", LABELS]
        }
        FormKind::Service => &["Traffic", "Ports", LABELS],
        FormKind::Ingress => &["Route", "TLS", LABELS],
        FormKind::ConfigMap => &["Data", LABELS],
        FormKind::Secret => &["Contents", LABELS],
        FormKind::PersistentVolumeClaim => &["Storage", LABELS],
        FormKind::Namespace => &[LABELS],
    }
}

/// Underlined tabs, the accent on the open one.
fn tab_bar(ui: &mut egui::Ui, names: &[&str], current: &mut usize, p: &Palette) {
    let font = egui::FontId::new(13.0, crate::theme::medium());
    let top = ui.cursor().min;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = space::L;
        for (i, name) in names.iter().enumerate() {
            let selected = *current == i;
            let color = if selected { p.accent } else { p.muted };
            let galley = ui.painter().layout_no_wrap((*name).to_string(), font.clone(), color);
            let (rect, response) =
                ui.allocate_exact_size(egui::vec2(galley.size().x, size::CONTROL), egui::Sense::click());
            let color = if !selected && response.hovered() { p.text } else { color };
            ui.painter().galley(rect.center() - galley.size() / 2.0, galley, color);
            if selected {
                ui.painter()
                    .hline(rect.x_range(), rect.bottom() + 2.0, Stroke::new(2.0, p.accent));
            }
            if response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                *current = i;
            }
        }
    });
    let _ = top;
    let rect = ui.available_rect_before_wrap();
    ui.painter()
        .hline(rect.x_range(), rect.top() + 2.0, Stroke::new(1.0, p.border));
    ui.add_space(space::XS);
}

/// A selectable tile with a title and a line under it, as Rancher picks a secret's type.
pub(super) fn type_card(
    ui: &mut egui::Ui,
    width: f32,
    title: &str,
    blurb: &str,
    selected: bool,
    p: &Palette,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, 52.0), egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, selected, title));
    if ui.is_rect_visible(rect) {
        let (fill, stroke) = if selected {
            (p.tint(p.accent, p.panel, 0.12), p.accent)
        } else if response.hovered() {
            (p.hover(), p.tint(p.text, p.border, 0.25))
        } else {
            (egui::Color32::TRANSPARENT, p.border)
        };
        ui.painter().rect(
            rect,
            radius::M,
            fill,
            Stroke::new(1.0, stroke),
            egui::StrokeKind::Inside,
        );
        let color = if selected { p.accent } else { p.text };
        let title = ui.painter().layout_no_wrap(
            title.to_string(),
            egui::FontId::new(13.0, crate::theme::medium()),
            color,
        );
        let blurb = ui
            .painter()
            .layout_no_wrap(blurb.to_string(), egui::FontId::proportional(12.0), p.muted);
        let at = rect.min + egui::vec2(space::M, 9.0);
        let below = at + egui::vec2(0.0, title.size().y + 4.0);
        ui.painter().galley(at, title, color);
        ui.painter().galley(below, blurb, p.muted);
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Column captions over key/value rows.
fn columns(ui: &mut egui::Ui, key: &str, value: &str, p: &Palette) {
    let width = ui.available_width();
    let key_width = ((width - size::CONTROL - 2.0 * space::S) * 0.42).floor();
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = space::S;
        ui.allocate_ui_with_layout(
            egui::vec2(key_width, 16.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.set_width(key_width);
                caption(ui, key, p);
            },
        );
        caption(ui, value, p);
    });
}

fn workload_fields(ui: &mut egui::Ui, d: &mut Draft, h: &Hints, t: &str, p: &Palette) {
    let kind = d.kind;
    let w = &mut d.workload;
    if t == "General" {
        group(ui, "Container", p, |ui| {
            let (width, half) = widths(ui);
            field(ui, width, "Image", p, |ui| {
                combo(ui, "image", &mut w.image, "e.g. nginx:1.27", width, &h.images, true, p);
            });
            if kind == FormKind::Deployment {
                row(ui, |ui| {
                    field(ui, half, "Replicas", p, |ui| {
                        super::number_field(ui, &mut w.replicas, 0..=1000, 0.1, half, p);
                    });
                    field(ui, half, "Container port", p, |ui| {
                        combo(ui, "port", &mut w.port, "none", half, &fixed(PORTS), true, p);
                    });
                });
            } else {
                field(ui, width, "Command", p, |ui| {
                    text(
                        ui,
                        "command",
                        &mut w.command,
                        "run with sh -c, e.g. echo hello",
                        width,
                        true,
                    );
                });
            }
        });
        if kind == FormKind::CronJob {
            group(ui, "Schedule", p, |ui| {
                let (_, half) = widths(ui);
                row(ui, |ui| {
                    field(ui, half, "Schedule", p, |ui| {
                        combo(
                            ui,
                            "schedule",
                            &mut w.schedule,
                            "0 * * * *",
                            half,
                            &fixed(SCHEDULES),
                            true,
                            p,
                        );
                    });
                    field(ui, half, "If the last run is still going", p, |ui| {
                        choice(ui, &mut w.concurrency, CONCURRENCY, half, p);
                    });
                });
                if let Some((_, said)) = SCHEDULES.iter().find(|(s, _)| *s == w.schedule.trim()) {
                    note(ui, &format!("Runs {}", said.to_lowercase()), p);
                }
            });
        }
        if kind != FormKind::Deployment {
            group(ui, "Failures", p, |ui| {
                let (_, half) = widths(ui);
                row(ui, |ui| {
                    field(ui, half, "When it fails", p, |ui| {
                        choice(ui, &mut w.restart, RESTART, half, p)
                    });
                    field(ui, half, "Retries", p, |ui| {
                        super::number_field(ui, &mut w.backoff, 0..=100, 0.1, half, p);
                    });
                });
            });
        } else {
            group(ui, "Service", p, |ui| {
                let (_, half) = widths(ui);
                row(ui, |ui| {
                    ui.allocate_ui_with_layout(
                        egui::vec2(half, size::CONTROL),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            ui.set_width(half);
                            super::checkbox(ui, &mut w.expose, "Also create a Service", p);
                        },
                    );
                    ui.add_enabled_ui(w.expose, |ui| choice(ui, &mut w.expose_type, SERVICE_TYPES, half, p));
                });
                if w.expose && port(&w.port).is_none() {
                    note(ui, "Set the container port above; the Service sends traffic to it.", p);
                }
            });
        }
    }
    if t == "Resources" {
        group(ui, "Requests", p, |ui| {
            let (_, half) = widths(ui);
            row(ui, |ui| {
                field(ui, half, "CPU request", p, |ui| {
                    combo(ui, "cpu", &mut w.cpu, "e.g. 100m", half, &fixed(CPUS), true, p);
                });
                field(ui, half, "Memory request", p, |ui| {
                    combo(ui, "memory", &mut w.memory, "e.g. 128Mi", half, &fixed(MEMORY), true, p);
                });
            });
        });
        group(ui, "Limits", p, |ui| {
            let (_, half) = widths(ui);
            row(ui, |ui| {
                field(ui, half, "CPU limit", p, |ui| {
                    combo(ui, "cpu-limit", &mut w.cpu_limit, "none", half, &fixed(CPUS), true, p);
                });
                field(ui, half, "Memory limit", p, |ui| {
                    combo(
                        ui,
                        "memory-limit",
                        &mut w.memory_limit,
                        "none",
                        half,
                        &fixed(MEMORY),
                        true,
                        p,
                    );
                });
            });
        });
    }
    if t == "Environment" {
        group(ui, "Variables", p, |ui| {
            pair_rows(ui, "env", &mut w.env, ("NAME", "value"), &[], true, p);
            if add_button(ui, "Add variable", p) {
                w.env.push(Pair::default());
            }
        });
        group(ui, "From config maps and secrets", p, |ui| {
            let config_maps = h.config_maps.clone();
            let secrets = h.secret_hints(|ty| ty == "Opaque");
            let mut remove = None;
            for (i, from) in w.env_from.iter_mut().enumerate() {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = space::S;
                    let source = if from.secret {
                        "All keys of secret"
                    } else {
                        "All keys of config map"
                    };
                    let lead = 150.0;
                    ui.allocate_ui_with_layout(
                        egui::vec2(lead, size::CONTROL),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            ui.set_width(lead);
                            ui.label(RichText::new(source).size(super::text::S).color(p.muted));
                        },
                    );
                    let room = (ui.available_width() - size::CONTROL - space::S).max(80.0);
                    let hints = if from.secret { &secrets } else { &config_maps };
                    combo(ui, ("env-from", i), &mut from.name, "name", room, hints, false, p);
                    if super::icon_button(ui, Icon::Close, "Remove", p).clicked() {
                        remove = Some(i);
                    }
                });
            }
            if let Some(i) = remove {
                w.env_from.remove(i);
            }
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = space::S;
                if add_button(ui, "Load a config map", p) {
                    w.env_from.push(EnvFrom::default());
                }
                if add_button(ui, "Load a secret", p) {
                    w.env_from.push(EnvFrom {
                        secret: true,
                        name: String::new(),
                    });
                }
            });
        });
    }
    if t == "Pod" {
        group(ui, "Identity and registry", p, |ui| {
            let (_, half) = widths(ui);
            let pull_secrets =
                h.secret_hints(|ty| ty == "kubernetes.io/dockerconfigjson" || ty == "kubernetes.io/dockercfg");
            row(ui, |ui| {
                field(ui, half, "Service account", p, |ui| {
                    combo(
                        ui,
                        "service-account",
                        &mut w.service_account,
                        "default",
                        half,
                        &h.service_accounts,
                        false,
                        p,
                    );
                });
                field(ui, half, "Image pull secret", p, |ui| {
                    combo(
                        ui,
                        "pull-secret",
                        &mut w.pull_secret,
                        "none",
                        half,
                        &pull_secrets,
                        false,
                        p,
                    );
                });
            });
        });
    }
}

fn service_fields(ui: &mut egui::Ui, d: &mut Draft, h: &Hints, t: &str, p: &Palette) {
    let s = &mut d.service;
    if t == "Traffic" {
        group(ui, "Target", p, |ui| {
            let (_, half) = widths(ui);
            let workloads = h.workload_hints();
            row(ui, |ui| {
                field(ui, half, "Send to the pods of", p, |ui| {
                    let picked = combo(ui, "target", &mut s.target, "a workload", half, &workloads, false, p).picked;
                    if let Some(i) = picked {
                        use_workload(s, &h.workloads[i]);
                        if d.name.trim().is_empty() {
                            d.name = h.workloads[i].name.clone();
                        }
                    }
                });
                field(ui, half, "Type", p, |ui| {
                    choice(ui, &mut s.kind, SERVICE_TYPES, half, p)
                });
            });
        });
        group(ui, "Selector", p, |ui| {
            pair_rows(ui, "selector", &mut s.selector, ("label", "value"), &[], true, p);
            if add_button(ui, "Add label", p) {
                s.selector.push(Pair::default());
            }
        });
    }
    if t == "Ports" {
        group(ui, "Ports", p, |ui| {
            let (width, _) = widths(ui);
            let target_ports = h
                .workloads
                .iter()
                .find(|w| w.name == s.target.trim())
                .map(|w| w.port_hints())
                .unwrap_or_default();
            let remove_width = size::CONTROL;
            let column = ((width - remove_width - 3.0 * space::S) / 3.0).floor();
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = space::S;
                for title in ["Name", "Port", "Sends to container port"] {
                    ui.allocate_ui_with_layout(egui::vec2(column, 16.0), Layout::left_to_right(Align::Center), |ui| {
                        ui.set_width(column);
                        caption(ui, title, p);
                    });
                }
            });
            let mut remove = None;
            for (i, port_row) in s.ports.iter_mut().enumerate() {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = space::S;
                    text(ui, ("port-name", i), &mut port_row.name, "http", column, true);
                    text(ui, ("port", i), &mut port_row.port, "80", column, true);
                    let hint = if port_row.port.trim().is_empty() {
                        "same as port"
                    } else {
                        port_row.port.trim()
                    };
                    combo(
                        ui,
                        ("target-port", i),
                        &mut port_row.target,
                        hint,
                        column,
                        &target_ports,
                        true,
                        p,
                    );
                    if super::icon_button(ui, Icon::Close, "Remove this port", p).clicked() {
                        remove = Some(i);
                    }
                });
            }
            if let Some(i) = remove {
                s.ports.remove(i);
            }
            if add_button(ui, "Add port", p) {
                s.ports.push(PortRow::default());
            }
        });
    }
}

fn ingress_fields(ui: &mut egui::Ui, d: &mut Draft, h: &Hints, t: &str, p: &Palette) {
    let i = &mut d.ingress;
    if t == "Route" {
        group(ui, "Match", p, |ui| {
            let (_, half) = widths(ui);
            row(ui, |ui| {
                field(ui, half, "Host", p, |ui| {
                    text(ui, "host", &mut i.host, "any host, or app.example.com", half, true);
                });
                let class_hint = match &h.default_ingress_class {
                    Some(name) => format!("cluster default ({name})"),
                    None => "cluster default".into(),
                };
                field(ui, half, "Ingress class", p, |ui| {
                    combo(
                        ui,
                        "ingress-class",
                        &mut i.class,
                        &class_hint,
                        half,
                        &h.ingress_classes,
                        false,
                        p,
                    );
                });
            });
            row(ui, |ui| {
                field(ui, half, "Path", p, |ui| text(ui, "path", &mut i.path, "/", half, true));
                field(ui, half, "Path matches", p, |ui| {
                    choice(ui, &mut i.path_type, PATH_TYPES, half, p)
                });
            });
        });
        group(ui, "Backend", p, |ui| {
            let (_, half) = widths(ui);
            let services = h.service_hints();
            let ports = h
                .services
                .iter()
                .find(|s| s.name == i.service.trim())
                .map(|s| s.port_hints())
                .unwrap_or_default();
            row(ui, |ui| {
                field(ui, half, "Service", p, |ui| {
                    let picked = combo(ui, "backend", &mut i.service, "a service", half, &services, false, p).picked;
                    if let Some(n) = picked {
                        use_service(i, &h.services[n]);
                        if d.name.trim().is_empty() {
                            d.name = h.services[n].name.clone();
                        }
                    }
                });
                field(ui, half, "Service port", p, |ui| {
                    combo(ui, "backend-port", &mut i.port, "80", half, &ports, true, p);
                });
            });
        });
    }
    if t == "TLS" {
        group(ui, "TLS", p, |ui| {
            let (width, _) = widths(ui);
            let tls = h.secret_hints(|ty| ty == "kubernetes.io/tls");
            field(ui, width, "Certificate secret", p, |ui| {
                combo(
                    ui,
                    "tls-secret",
                    &mut i.tls_secret,
                    "none: plain HTTP",
                    width,
                    &tls,
                    false,
                    p,
                );
            });
        });
    }
}

fn secret_fields(ui: &mut egui::Ui, d: &mut Draft, h: &Hints, p: &Palette) {
    let s = &mut d.secret;
    group(ui, "Type", p, |ui| {
        let (width, _) = widths(ui);
        // Two cards a row while their blurbs fit, one below that.
        let gap = space::S;
        let per_row = if width >= 2.0 * TYPE_CARD_MIN + gap { 2 } else { 1 };
        let card = ((width - gap * (per_row - 1) as f32) / per_row as f32).floor();
        for pair in SecretType::ALL.chunks(per_row) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for ty in pair {
                    if type_card(ui, card, ty.label(), ty.blurb(), s.ty == *ty, p).clicked() {
                        s.ty = *ty;
                    }
                }
            });
        }
    });
    let title = match s.ty {
        SecretType::Opaque => "Data",
        SecretType::Registry => "Registry login",
        SecretType::Tls => "Certificate",
        SecretType::BasicAuth => "Login",
    };
    group(ui, title, p, |ui| {
        let (width, half) = widths(ui);
        match s.ty {
            SecretType::Opaque => {
                data_rows(ui, "secret", &mut s.data, true, p);
                if add_button(ui, "Add key", p) {
                    s.data.push(Pair::default());
                }
            }
            SecretType::Registry => {
                row(ui, |ui| {
                    field(ui, half, "Registry", p, |ui| {
                        combo(
                            ui,
                            "registry",
                            &mut s.server,
                            "Docker Hub",
                            half,
                            &h.registries,
                            true,
                            p,
                        );
                    });
                    field(ui, half, "Email", p, |ui| {
                        text(ui, "email", &mut s.email, "optional", half, false)
                    });
                });
                row(ui, |ui| {
                    field(ui, half, "Username", p, |ui| {
                        text(ui, "username", &mut s.username, "user", half, false)
                    });
                    field(ui, half, "Password or token", p, |ui| {
                        ui.add(
                            super::text_edit(&mut s.password, "password", half)
                                .id_salt("password")
                                .password(true),
                        );
                    });
                });
            }
            SecretType::Tls => {
                field(ui, width, "Certificate", p, |ui| {
                    pem(ui, "cert", &mut s.cert, "-----BEGIN CERTIFICATE-----");
                });
                field(ui, width, "Private key", p, |ui| {
                    pem(ui, "key", &mut s.key, "-----BEGIN PRIVATE KEY-----");
                });
            }
            SecretType::BasicAuth => {
                row(ui, |ui| {
                    field(ui, half, "Username", p, |ui| {
                        text(ui, "username", &mut s.username, "user", half, false)
                    });
                    field(ui, half, "Password", p, |ui| {
                        ui.add(
                            super::text_edit(&mut s.password, "password", half)
                                .id_salt("password")
                                .password(true),
                        );
                    });
                });
            }
        }
    });
}

/// Points a service at a workload's pods: its selector, and its ports when none are set yet.
fn use_workload(s: &mut ServiceForm, w: &WorkloadInfo) {
    s.target = w.name.clone();
    s.selector = w
        .labels
        .iter()
        .map(|(key, value)| Pair {
            key: key.clone(),
            value: value.clone(),
        })
        .collect();
    let untouched = s.ports.iter().all(|r| r.name.is_empty() && r.target.is_empty());
    if untouched && !w.ports.is_empty() {
        s.ports = w
            .ports
            .iter()
            .map(|(name, number)| PortRow {
                name: if w.ports.len() > 1 { name.clone() } else { String::new() },
                port: number.to_string(),
                target: number.to_string(),
            })
            .collect();
    }
}

fn use_service(i: &mut IngressForm, s: &ServiceInfo) {
    i.service = s.name.clone();
    if let Some((_, number)) = s.ports.first() {
        i.port = number.to_string();
    }
}

pub(super) fn name_hint(kind: FormKind) -> &'static str {
    match kind {
        FormKind::Service => "e.g. the workload's name",
        FormKind::Ingress => "e.g. the service's name",
        FormKind::Namespace => "e.g. team-a",
        _ => "e.g. web",
    }
}

// ---- small pieces ----

/// A row of fields side by side.
pub(super) fn row(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = space::S;
        add(ui);
    });
}

/// A caption over a control, `width` wide.
pub(super) fn field(ui: &mut egui::Ui, width: f32, label: &str, p: &Palette, add: impl FnOnce(&mut egui::Ui)) {
    ui.allocate_ui_with_layout(egui::vec2(width, 0.0), Layout::top_down(Align::LEFT), |ui| {
        ui.set_width(width);
        ui.spacing_mut().item_spacing.y = space::XS;
        caption(ui, label, p);
        add(ui);
    });
}

pub(super) fn caption(ui: &mut egui::Ui, text: &str, p: &Palette) {
    ui.add(egui::Label::new(RichText::new(text).size(12.0).color(p.muted)).truncate());
}

pub(super) fn note(ui: &mut egui::Ui, text: &str, p: &Palette) {
    ui.add(egui::Label::new(RichText::new(text).size(12.0).color(p.muted)).wrap());
}

pub(super) fn add_button(ui: &mut egui::Ui, label: &str, p: &Palette) -> bool {
    ui.add(super::Button::new(label, p).icon(Icon::Plus)).clicked()
}

pub(super) fn text(
    ui: &mut egui::Ui,
    salt: impl std::hash::Hash + std::fmt::Debug,
    value: &mut String,
    hint: &str,
    width: f32,
    mono: bool,
) {
    let mut edit = super::text_edit(value, hint, width).id_salt(salt);
    if mono {
        edit = edit.font(egui::TextStyle::Monospace);
    }
    ui.add(edit);
}

fn pem(ui: &mut egui::Ui, salt: &str, value: &mut String, hint: &str) {
    egui::ScrollArea::vertical()
        .id_salt((salt, "scroll"))
        .max_height(140.0)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            ui.add(
                egui::TextEdit::multiline(value)
                    .id_salt(salt)
                    .hint_text(hint)
                    .font(egui::TextStyle::Monospace)
                    .margin(super::margin_xy(space::M, space::S))
                    .desired_rows(4)
                    .desired_width(f32::INFINITY),
            );
        });
}

/// A select over fixed `(value, label)` options.
pub(super) fn choice(ui: &mut egui::Ui, value: &mut String, options: &[(&str, &str)], width: f32, p: &Palette) {
    let current = options
        .iter()
        .find(|(v, _)| *v == value.as_str())
        .map_or(value.as_str(), |(_, label)| *label)
        .to_string();
    super::select(ui, &current, width, p, |ui| {
        for (v, label) in options {
            if ui.selectable_label(value == v, *label).clicked() {
                *value = (*v).to_string();
                ui.close();
            }
        }
    });
}

/// Key/value rows on one line each, with a remove button.
pub(super) fn pair_rows(
    ui: &mut egui::Ui,
    salt: &str,
    rows: &mut Vec<Pair>,
    hints: (&str, &str),
    key_hints: &[Hint],
    mono: bool,
    p: &Palette,
) {
    let width = ui.available_width();
    let remove_width = size::CONTROL;
    let key_width = ((width - remove_width - 2.0 * space::S) * 0.42).floor();
    let value_width = (width - key_width - remove_width - 2.0 * space::S).floor();
    let mut remove = None;
    for (i, pair) in rows.iter_mut().enumerate() {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = space::S;
            combo(
                ui,
                (salt, i, "key"),
                &mut pair.key,
                hints.0,
                key_width,
                key_hints,
                true,
                p,
            );
            text(ui, (salt, i, "value"), &mut pair.value, hints.1, value_width, mono);
            if super::icon_button(ui, Icon::Close, "Remove", p).clicked() {
                remove = Some(i);
            }
        });
    }
    if let Some(i) = remove {
        rows.remove(i);
    }
}

/// Config map or secret entries: the key on a line with a remove button, the value under it,
/// growing with what is pasted.
pub(super) fn data_rows(ui: &mut egui::Ui, salt: &str, rows: &mut Vec<Pair>, secret: bool, p: &Palette) {
    let mut remove = None;
    for (i, pair) in rows.iter_mut().enumerate() {
        if i > 0 {
            ui.add_space(space::XS);
        }
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = space::S;
            let room = (ui.available_width() - size::CONTROL - space::S).max(80.0);
            text(ui, (salt, i, "key"), &mut pair.key, "KEY", room, true);
            if super::icon_button(ui, Icon::Close, "Remove this key", p).clicked() {
                remove = Some(i);
            }
        });
        let hint = if secret {
            "secret value"
        } else {
            "value, or a whole file"
        };
        egui::ScrollArea::vertical()
            .id_salt((salt, i, "scroll"))
            .max_height(160.0)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                ui.add(
                    egui::TextEdit::multiline(&mut pair.value)
                        .id_salt((salt, i, "value"))
                        .hint_text(hint)
                        .font(egui::TextStyle::Monospace)
                        .margin(super::margin_xy(space::M, space::S))
                        .desired_rows(1)
                        .desired_width(f32::INFINITY),
                );
            });
    }
    if let Some(i) = remove {
        rows.remove(i);
    }
}

// ---- the suggesting text field ----

/// A suggestion under a field: the value it fills in, and a word on where it comes from.
#[derive(Clone, Debug, PartialEq)]
pub struct Hint {
    pub value: String,
    pub detail: String,
}

impl Hint {
    pub(super) fn new(value: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            value: value.into(),
            detail: detail.into(),
        }
    }
}

/// Fixed suggestions from `(value, detail)` pairs.
pub(super) fn fixed(items: &[(&str, &str)]) -> Vec<Hint> {
    items.iter().map(|(v, d)| Hint::new(*v, *d)).collect()
}

/// Rows the suggestion list shows before it scrolls.
const LIST_ROWS: usize = 8;
const LIST_ROW: f32 = 26.0;

#[derive(Clone, Default)]
struct ComboState {
    open: bool,
    /// Opened from the chevron: lists everything, not only what matches the text.
    all: bool,
    selected: usize,
    /// Where the list was last frame. A click on it ends the field's focus before the list sees
    /// the click, so the list stays while the pointer is over it.
    list: Option<egui::Rect>,
}

pub(super) struct Combo {
    pub(super) response: egui::Response,
    /// The index in `hints` of the suggestion taken this frame.
    pub(super) picked: Option<usize>,
}

/// A text field that lists `hints` matching what is typed. Arrows move through the list, Enter
/// takes the highlighted one (so does Tab once something is typed), Escape closes it. A click on
/// the field or its chevron lists everything.
#[allow(clippy::too_many_arguments)]
pub(super) fn combo(
    ui: &mut egui::Ui,
    salt: impl std::hash::Hash + std::fmt::Debug,
    text: &mut String,
    hint: &str,
    width: f32,
    hints: &[Hint],
    mono: bool,
    p: &Palette,
) -> Combo {
    let id = ui.make_persistent_id(("combo", salt));
    let state_id = id.with("state");
    let mut state: ComboState = ui.data(|d| d.get_temp(state_id)).unwrap_or_default();
    let had_focus = ui.memory(|m| m.has_focus(id));
    let mut picked = None;
    let mut moved = false;

    // Keys go to the list before the text edit sees them.
    if had_focus && !hints.is_empty() {
        let shown = matches(hints, text, state.all);
        let n = shown.len();
        ui.input_mut(|i| {
            if i.consume_key(Modifiers::NONE, Key::ArrowDown) {
                if state.open && n > 0 {
                    state.selected = (state.selected + 1) % n;
                } else {
                    state.open = true;
                    state.selected = 0;
                }
                moved = true;
            }
            if state.open && n > 0 {
                state.selected = state.selected.min(n - 1);
                if i.consume_key(Modifiers::NONE, Key::ArrowUp) {
                    state.selected = (state.selected + n - 1) % n;
                    moved = true;
                }
                if i.consume_key(Modifiers::NONE, Key::Escape) {
                    state.open = false;
                } else if i.consume_key(Modifiers::NONE, Key::Enter)
                    || (!text.trim().is_empty() && i.consume_key(Modifiers::NONE, Key::Tab))
                {
                    picked = Some(shown[state.selected]);
                }
            }
        });
    }
    if let Some(i) = picked {
        *text = hints[i].value.clone();
        state.open = false;
        caret_to_end(ui.ctx(), id, text);
    }

    let chevron = !hints.is_empty();
    let right = if chevron { space::M + 18.0 } else { space::M };
    let pad = egui::Margin {
        left: space::M as i8,
        right: right as i8,
        top: 0,
        bottom: 0,
    };
    let mut edit = egui::TextEdit::singleline(text)
        .id(id)
        .hint_text(hint)
        .margin(pad)
        .align(egui::Align2::LEFT_CENTER)
        .min_size(egui::vec2(width, size::CONTROL))
        .desired_width(width - pad.sum().x);
    if mono {
        edit = edit.font(egui::TextStyle::Monospace);
    }
    let mut response = ui.add(edit);
    if picked.is_some() {
        response.mark_changed();
    } else if response.changed() {
        state.open = true;
        state.all = false;
        state.selected = 0;
    }
    if response.clicked() && chevron {
        state.open = true;
    }

    if chevron {
        let at = egui::Rect::from_center_size(
            egui::pos2(response.rect.right() - space::M - 4.0, response.rect.center().y),
            egui::vec2(22.0, response.rect.height()),
        );
        let button = ui
            .interact(at, id.with("chevron"), egui::Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text("Suggestions");
        let color = if button.hovered() { p.text } else { p.muted };
        Icon::ChevronDown.paint(ui.painter(), at.center(), 14.0, color);
        if button.clicked() {
            if state.open && state.all {
                state.open = false;
            } else {
                state.open = true;
                state.all = true;
                state.selected = 0;
            }
            response.request_focus();
        }
    }

    let pointer_on_list = state
        .list
        .is_some_and(|r| ui.input(|i| i.pointer.interact_pos().is_some_and(|pos| r.contains(pos))));
    if !response.has_focus() && !pointer_on_list && !ui.memory(|m| m.has_focus(id)) {
        state.open = false;
    }
    let shown = matches(hints, text, state.all);
    state.list = None;
    if state.open && !shown.is_empty() {
        state.selected = state.selected.min(shown.len() - 1);
        let rows = shown.len().min(LIST_ROWS);
        let height = rows as f32 * LIST_ROW + 2.0 * space::XS + 2.0;
        let screen = ui.ctx().content_rect();
        let below = response.rect.left_bottom() + egui::vec2(0.0, space::XS);
        let pos = if below.y + height > screen.bottom() - space::S {
            response.rect.left_top() - egui::vec2(0.0, height + space::XS)
        } else {
            below
        };
        let mut clicked = None;
        let area = egui::Area::new(id.with("list"))
            .order(egui::Order::Foreground)
            .fixed_pos(pos)
            .show(ui.ctx(), |ui| {
                egui::Frame::new()
                    .fill(p.panel)
                    .stroke(Stroke::new(1.0, p.border))
                    .corner_radius(radius::M)
                    .inner_margin(margin(space::XS))
                    .shadow(egui::Shadow {
                        offset: [0, 6],
                        blur: 18,
                        spread: 0,
                        color: egui::Color32::from_black_alpha(90),
                    })
                    .show(ui, |ui| {
                        ui.set_width(width - 2.0 * space::XS - 2.0);
                        super::scroll_within(
                            ui,
                            f32::from(ui.spacing().menu_margin.right),
                            egui::ScrollArea::vertical()
                                .max_height(LIST_ROWS as f32 * LIST_ROW)
                                .auto_shrink([false, true]),
                            |area, ui| {
                                area.show(ui, |ui| {
                                    ui.spacing_mut().item_spacing.y = 0.0;
                                    for (row, &index) in shown.iter().enumerate() {
                                        let item = list_row(ui, &hints[index], row == state.selected, mono, p);
                                        if moved && row == state.selected {
                                            item.scroll_to_me(None);
                                        }
                                        if item.clicked() {
                                            clicked = Some(index);
                                        }
                                    }
                                })
                            },
                        );
                    });
            });
        ui.ctx().move_to_top(area.response.layer_id);
        state.list = Some(area.response.rect);
        if let Some(index) = clicked {
            *text = hints[index].value.clone();
            state.open = false;
            state.list = None;
            picked = Some(index);
            response.mark_changed();
        }
    }
    ui.data_mut(|d| d.insert_temp(state_id, state));
    Combo { response, picked }
}

/// The indices of the hints to list for `text`: those that start with it first, then those that
/// contain it, leaving out an exact match since there is nothing left to complete.
fn matches(hints: &[Hint], text: &str, all: bool) -> Vec<usize> {
    let needle = text.trim().to_lowercase();
    if all || needle.is_empty() {
        return (0..hints.len()).collect();
    }
    let mut first = Vec::new();
    let mut rest = Vec::new();
    for (i, hint) in hints.iter().enumerate() {
        let value = hint.value.to_lowercase();
        if value == needle {
            continue;
        }
        if value.starts_with(&needle) {
            first.push(i);
        } else if value.contains(&needle) || hint.detail.to_lowercase().contains(&needle) {
            rest.push(i);
        }
    }
    first.extend(rest);
    first
}

fn caret_to_end(ctx: &egui::Context, id: egui::Id, text: &str) {
    if let Some(mut state) = egui::TextEdit::load_state(ctx, id) {
        let end = CCursor::new(text.chars().count());
        state.cursor.set_char_range(Some(CCursorRange::one(end)));
        state.store(ctx, id);
    }
}

fn list_row(ui: &mut egui::Ui, hint: &Hint, selected: bool, mono: bool, p: &Palette) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(ui.available_width(), LIST_ROW), egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, &hint.value));
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        if selected {
            painter.rect_filled(rect, radius::S, p.tint(p.accent, p.panel, 0.22));
        } else if response.hovered() {
            painter.rect_filled(rect, radius::S, p.hover());
        }
        let detail = painter.layout_no_wrap(hint.detail.clone(), egui::FontId::proportional(super::text::S), p.muted);
        let detail_width = detail.size().x;
        let font = if mono {
            egui::FontId::monospace(12.5)
        } else {
            egui::FontId::proportional(13.0)
        };
        let mut job = LayoutJob::simple_singleline(hint.value.clone(), font, p.text);
        job.wrap = TextWrapping::truncate_at_width((rect.width() - detail_width - 3.0 * space::S).max(40.0));
        let value = painter.layout_job(job);
        painter.galley(
            egui::pos2(rect.left() + space::S, rect.center().y - value.size().y / 2.0),
            value,
            p.text,
        );
        painter.galley(
            egui::pos2(
                rect.right() - space::S - detail_width,
                rect.center().y - detail.size().y / 2.0,
            ),
            detail,
            p.muted,
        );
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

// ---- what the cluster offers ----

/// A Deployment, StatefulSet or DaemonSet a Service can point at.
#[derive(Clone, Debug)]
pub struct WorkloadInfo {
    pub kind: String,
    pub name: String,
    /// Its selector's labels.
    pub labels: Vec<(String, String)>,
    /// Its containers' ports: name (maybe empty) and number.
    pub ports: Vec<(String, i64)>,
}

impl WorkloadInfo {
    fn port_hints(&self) -> Vec<Hint> {
        self.ports
            .iter()
            .map(|(name, n)| Hint::new(n.to_string(), name.clone()))
            .collect()
    }
}

#[derive(Clone, Debug)]
pub struct ServiceInfo {
    pub name: String,
    pub ports: Vec<(String, i64)>,
}

impl ServiceInfo {
    fn port_hints(&self) -> Vec<Hint> {
        self.ports
            .iter()
            .map(|(name, n)| Hint::new(n.to_string(), name.clone()))
            .collect()
    }
}

/// What the form's fields suggest, read from the cluster's stores for the draft's namespace.
#[derive(Default)]
pub struct Hints {
    namespace: Option<String>,
    revision: u64,
    at: Option<Instant>,
    pub namespaces: Vec<Hint>,
    pub images: Vec<Hint>,
    pub registries: Vec<Hint>,
    pub workloads: Vec<WorkloadInfo>,
    pub services: Vec<ServiceInfo>,
    pub config_maps: Vec<Hint>,
    /// Name and type.
    pub secrets: Vec<(String, String)>,
    pub service_accounts: Vec<Hint>,
    pub storage_classes: Vec<Hint>,
    pub default_storage_class: Option<String>,
    pub ingress_classes: Vec<Hint>,
    pub default_ingress_class: Option<String>,
    /// Names in use, by kind key, in the namespace (or the cluster, for cluster-wide kinds).
    taken: BTreeMap<String, BTreeSet<String>>,
}

/// The kinds the suggestions are read from. Opening the form starts their watches.
const WATCHED: &[&str] = &[
    "Namespace",
    "Pod",
    "Deployment.apps",
    "StatefulSet.apps",
    "DaemonSet.apps",
    "Service",
    "ConfigMap",
    "Secret",
    "ServiceAccount",
    "StorageClass.storage.k8s.io",
    "IngressClass.networking.k8s.io",
    "Ingress.networking.k8s.io",
    "PersistentVolumeClaim",
    "Job.batch",
    "CronJob.batch",
];

/// How often the suggestions are rebuilt while the cluster keeps changing.
const REFRESH: Duration = Duration::from_secs(2);

impl Hints {
    /// Rebuilds the suggestions when the namespace changed, or the cluster did a while ago.
    pub fn refresh(&mut self, conn: &Connection, namespace: &str) {
        let stores: Vec<(&str, Arc<Store>)> = WATCHED
            .iter()
            .filter_map(|&key| Some((key, conn.store(key)?)))
            .collect();
        let revision = stores
            .iter()
            .fold(0u64, |sum, (_, s)| sum.wrapping_add(s.read().revision));
        let same = self.namespace.as_deref() == Some(namespace);
        if same && (self.revision == revision || self.at.is_some_and(|at| at.elapsed() < REFRESH)) {
            return;
        }
        self.namespace = Some(namespace.to_string());
        self.revision = revision;
        self.at = Some(Instant::now());

        let objects = |key: &str, only: Option<&str>| -> Vec<Arc<DynamicObject>> {
            stores
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, s)| {
                    s.read()
                        .items
                        .iter()
                        .filter(|((ns, _), _)| only.is_none_or(|only| ns == only))
                        .map(|(_, o)| o.clone())
                        .collect()
                })
                .unwrap_or_default()
        };
        let here = Some(namespace);

        self.namespaces = objects("Namespace", None)
            .iter()
            .map(|o| {
                let name = util::name(o);
                let detail = if name == conn.default_namespace {
                    "context default"
                } else {
                    ""
                };
                Hint::new(name, detail)
            })
            .collect();

        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for pod in objects("Pod", None) {
            let containers = util::arr_at(&pod, "/spec/containers")
                .iter()
                .chain(util::arr_at(&pod, "/spec/initContainers"));
            for c in containers {
                let image = vstr(c, "/image");
                if !image.is_empty() {
                    *counts.entry(image.to_string()).or_default() += 1;
                }
            }
        }
        let mut images: Vec<(String, usize)> = counts.into_iter().collect();
        images.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        self.images = images
            .iter()
            .map(|(image, n)| Hint::new(image, plural(*n, "pod")))
            .collect();
        for (image, detail) in COMMON_IMAGES {
            if !self.images.iter().any(|h| h.value == *image) {
                self.images.push(Hint::new(*image, *detail));
            }
        }

        let mut registries: Vec<Hint> = Vec::new();
        for (image, _) in &images {
            let host = registry_of(image);
            if !registries.iter().any(|h| h.value == host) {
                registries.push(Hint::new(host, "images here come from it"));
            }
        }
        for (host, detail) in REGISTRIES {
            if !registries.iter().any(|h| h.value == *host) {
                registries.push(Hint::new(*host, *detail));
            }
        }
        self.registries = registries;

        self.workloads = ["Deployment.apps", "StatefulSet.apps", "DaemonSet.apps"]
            .iter()
            .flat_map(|key| {
                // The kind is that of the list being read: the objects of a watch's first list
                // don't carry their own.
                let kind = key.split('.').next().unwrap_or(key);
                objects(key, here).into_iter().map(move |o| workload_info(&o, kind))
            })
            .collect();

        self.services = objects("Service", here)
            .iter()
            .map(|o| ServiceInfo {
                name: util::name(o).to_string(),
                ports: util::arr_at(o, "/spec/ports")
                    .iter()
                    .filter_map(|port| Some((vstr(port, "/name").to_string(), port.get("port")?.as_i64()?)))
                    .collect(),
            })
            .collect();

        self.config_maps = objects("ConfigMap", here)
            .iter()
            .map(|o| {
                let keys = util::get(o, "/data").and_then(Json::as_object).map_or(0, |m| m.len());
                Hint::new(util::name(o), plural(keys, "key"))
            })
            .collect();

        self.secrets = objects("Secret", here)
            .iter()
            .map(|o| (util::name(o).to_string(), util::str_at(o, "/type").to_string()))
            .filter(|(_, ty)| ty != "kubernetes.io/service-account-token" && !ty.starts_with("helm.sh/"))
            .collect();

        self.service_accounts = objects("ServiceAccount", here)
            .iter()
            .map(|o| Hint::new(util::name(o), ""))
            .collect();

        let (classes, default) = classes(
            &objects("StorageClass.storage.k8s.io", None),
            "storageclass.kubernetes.io/is-default-class",
            "/provisioner",
        );
        self.storage_classes = classes;
        self.default_storage_class = default;
        let (classes, default) = classes_of_ingress(&objects("IngressClass.networking.k8s.io", None));
        self.ingress_classes = classes;
        self.default_ingress_class = default;

        self.taken.clear();
        for kind in FormKind::ALL {
            let only = if kind.namespaced() { here } else { None };
            let names = objects(kind.key(), only)
                .iter()
                .map(|o| util::name(o).to_string())
                .collect();
            self.taken.insert(kind.key().to_string(), names);
        }
    }

    pub(super) fn taken(&self, key: &str, name: &str) -> bool {
        self.taken.get(key).is_some_and(|names| names.contains(name))
    }

    fn workload_hints(&self) -> Vec<Hint> {
        self.workloads.iter().map(|w| Hint::new(&w.name, &w.kind)).collect()
    }

    fn service_hints(&self) -> Vec<Hint> {
        self.services
            .iter()
            .map(|s| {
                let ports: Vec<String> = s.ports.iter().map(|(_, n)| n.to_string()).collect();
                Hint::new(&s.name, ports.join(", "))
            })
            .collect()
    }

    pub(super) fn secret_hints(&self, keep: impl Fn(&str) -> bool) -> Vec<Hint> {
        self.secrets
            .iter()
            .filter(|(_, ty)| keep(ty))
            .map(|(name, ty)| Hint::new(name, short_secret_type(ty)))
            .collect()
    }
}

fn workload_info(o: &DynamicObject, kind: &str) -> WorkloadInfo {
    let kind = kind.to_string();
    let labels = util::get(o, "/spec/selector/matchLabels")
        .and_then(Json::as_object)
        .map(|m| {
            m.iter()
                .map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_string()))
                .collect()
        })
        .unwrap_or_default();
    let mut ports = Vec::new();
    for c in util::arr_at(o, "/spec/template/spec/containers") {
        for port in varr(c, "/ports") {
            if let Some(n) = port.get("containerPort").and_then(Json::as_i64)
                && !ports.iter().any(|(_, m)| *m == n)
            {
                ports.push((vstr(port, "/name").to_string(), n));
            }
        }
    }
    WorkloadInfo {
        kind,
        name: util::name(o).to_string(),
        labels,
        ports,
    }
}

/// Class names, the default one marked, and which one is the default.
fn classes(objects: &[Arc<DynamicObject>], default_annotation: &str, detail: &str) -> (Vec<Hint>, Option<String>) {
    let mut default = None;
    let hints = objects
        .iter()
        .map(|o| {
            let name = util::name(o).to_string();
            let is_default = o
                .metadata
                .annotations
                .as_ref()
                .and_then(|a| a.get(default_annotation))
                .is_some_and(|v| v == "true");
            if is_default {
                default = Some(name.clone());
            }
            let detail = if is_default {
                "default".to_string()
            } else {
                util::str_at(o, detail).to_string()
            };
            Hint::new(name, detail)
        })
        .collect();
    (hints, default)
}

fn classes_of_ingress(objects: &[Arc<DynamicObject>]) -> (Vec<Hint>, Option<String>) {
    classes(
        objects,
        "ingressclass.kubernetes.io/is-default-class",
        "/spec/controller",
    )
}

fn short_secret_type(ty: &str) -> &str {
    match ty {
        "kubernetes.io/dockerconfigjson" | "kubernetes.io/dockercfg" => "registry login",
        "kubernetes.io/tls" => "certificate",
        "kubernetes.io/basic-auth" => "basic auth",
        "Opaque" | "" => "",
        other => other,
    }
}

/// The registry an image is pulled from: its first part when that is a host, Docker Hub otherwise.
fn registry_of(image: &str) -> String {
    match image.split_once('/') {
        Some((first, _)) if first.contains('.') || first.contains(':') || first == "localhost" => first.to_string(),
        _ => "https://index.docker.io/v1/".to_string(),
    }
}

fn plural(n: usize, word: &str) -> String {
    if n == 1 {
        format!("1 {word}")
    } else {
        format!("{n} {word}s")
    }
}

fn label_key_hints(kind: FormKind) -> Vec<Hint> {
    let mut hints = fixed(&[
        ("app.kubernetes.io/name", "recommended"),
        ("app.kubernetes.io/part-of", "recommended"),
        ("app.kubernetes.io/version", "recommended"),
        ("environment", ""),
        ("team", ""),
    ]);
    if kind == FormKind::Namespace {
        hints.splice(
            0..0,
            fixed(&[
                ("istio-injection", "enabled / disabled"),
                (
                    "pod-security.kubernetes.io/enforce",
                    "privileged / baseline / restricted",
                ),
                ("pod-security.kubernetes.io/warn", "privileged / baseline / restricted"),
            ]),
        );
    }
    hints
}

const COMMON_IMAGES: &[(&str, &str)] = &[
    ("nginx:stable", "common"),
    ("busybox:stable", "common"),
    ("alpine:3", "common"),
    ("redis:7", "common"),
    ("postgres:17", "common"),
    ("python:3-slim", "common"),
    ("node:lts-alpine", "common"),
];

const REGISTRIES: &[(&str, &str)] = &[
    ("https://index.docker.io/v1/", "Docker Hub"),
    ("ghcr.io", "GitHub"),
    ("quay.io", "Quay"),
    ("registry.gitlab.com", "GitLab"),
];

pub(super) const PORTS: &[(&str, &str)] = &[
    ("80", "http"),
    ("443", "https"),
    ("8080", "http-alt"),
    ("3000", ""),
    ("5000", ""),
    ("8000", ""),
    ("9090", "metrics"),
];

pub(super) const CPUS: &[(&str, &str)] = &[
    ("50m", "1/20 core"),
    ("100m", "1/10 core"),
    ("250m", "1/4 core"),
    ("500m", "half a core"),
    ("1", "1 core"),
    ("2", "2 cores"),
];

pub(super) const MEMORY: &[(&str, &str)] = &[
    ("64Mi", ""),
    ("128Mi", ""),
    ("256Mi", ""),
    ("512Mi", ""),
    ("1Gi", ""),
    ("2Gi", ""),
    ("4Gi", ""),
];

const SIZES: &[(&str, &str)] = &[
    ("1Gi", ""),
    ("5Gi", ""),
    ("10Gi", ""),
    ("20Gi", ""),
    ("50Gi", ""),
    ("100Gi", ""),
];

const SCHEDULES: &[(&str, &str)] = &[
    ("*/5 * * * *", "Every 5 minutes"),
    ("*/15 * * * *", "Every 15 minutes"),
    ("0 * * * *", "Every hour"),
    ("0 0 * * *", "Every day at midnight"),
    ("0 3 * * *", "Every day at 03:00"),
    ("0 0 * * 1", "Every Monday at midnight"),
    ("0 0 1 * *", "On the first of every month"),
];

const SERVICE_TYPES: &[(&str, &str)] = &[
    ("ClusterIP", "ClusterIP: inside the cluster"),
    ("NodePort", "NodePort: a port on every node"),
    ("LoadBalancer", "LoadBalancer: a cloud load balancer"),
    ("Headless", "Headless: pod addresses in DNS"),
];

const PATH_TYPES: &[(&str, &str)] = &[
    ("Prefix", "Prefix: the path and below"),
    ("Exact", "Exact: this path only"),
    ("ImplementationSpecific", "As the controller decides"),
];

const ACCESS_MODES: &[(&str, &str)] = &[
    ("ReadWriteOnce", "ReadWriteOnce: one node"),
    ("ReadWriteOncePod", "ReadWriteOncePod: one pod"),
    ("ReadOnlyMany", "ReadOnlyMany: many nodes, read only"),
    ("ReadWriteMany", "ReadWriteMany: many nodes"),
];

const RESTART: &[(&str, &str)] = &[("OnFailure", "Restart the container"), ("Never", "Start a new pod")];

const CONCURRENCY: &[(&str, &str)] = &[
    ("Forbid", "Skip this run"),
    ("Replace", "Stop it and start this one"),
    ("Allow", "Run both"),
];

// ---- building and checking manifests ----

/// An ordered YAML mapping built field by field, so the manifest reads the way people write them.
pub(super) struct Map(Mapping);

impl Map {
    pub(super) fn new() -> Self {
        Self(Mapping::new())
    }

    pub(super) fn set(mut self, key: &str, value: impl Into<Yaml>) -> Self {
        self.0.insert(key.into(), value.into());
        self
    }

    /// Sets `key` to the trimmed text, unless it is empty.
    fn text(self, key: &str, value: &str) -> Self {
        let value = value.trim();
        if value.is_empty() { self } else { self.set(key, value) }
    }
}

impl From<Map> for Yaml {
    fn from(map: Map) -> Self {
        Yaml::Mapping(map.0)
    }
}

/// Rows with a key, in order; values as typed.
pub(super) fn pairs_map(pairs: &[Pair]) -> Mapping {
    let mut map = Mapping::new();
    for pair in pairs {
        let key = pair.key.trim();
        if !key.is_empty() {
            map.insert(key.into(), pair.value.as_str().into());
        }
    }
    map
}

fn quantities(cpu: &str, memory: &str) -> Mapping {
    let mut map = Mapping::new();
    if !cpu.trim().is_empty() {
        map.insert("cpu".into(), cpu.trim().into());
    }
    if !memory.trim().is_empty() {
        map.insert("memory".into(), memory.trim().into());
    }
    map
}

/// `type` for a Service; Headless is a ClusterIP service without a cluster IP.
fn service_type(spec: Map, kind: &str) -> Map {
    if kind == "Headless" {
        spec.set("type", "ClusterIP").set("clusterIP", "None")
    } else {
        spec.set("type", kind)
    }
}

fn number_or_name(text: &str) -> Yaml {
    match text.parse::<i64>() {
        Ok(n) => n.into(),
        Err(_) => text.into(),
    }
}

pub(super) fn port(text: &str) -> Option<i64> {
    text.trim().parse::<i64>().ok().filter(|n| (1..=65535).contains(n))
}

/// The container's name: the object's, when that makes a valid one.
fn container_name(name: &str) -> String {
    let name = name.trim();
    if dns_label(name) {
        name.to_string()
    } else {
        "main".into()
    }
}

fn dns_label(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 63
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !name.starts_with('-')
        && !name.ends_with('-')
}

/// A Service name: a DNS label that starts with a letter (RFC 1035), which the API server holds
/// Services to.
pub(super) fn dns_1035_label(name: &str) -> bool {
    dns_label(name) && name.starts_with(|c: char| c.is_ascii_lowercase())
}

pub(super) fn valid_name(kind: FormKind, name: &str) -> bool {
    match kind {
        FormKind::Service => dns_1035_label(name),
        FormKind::Namespace => dns_label(name),
        _ => name.len() <= 253 && name.split('.').all(dns_label),
    }
}

fn valid_data_key(key: &str) -> bool {
    key.len() <= 253 && key.chars().all(|c| c.is_ascii_alphanumeric() || "-._".contains(c))
}

fn valid_env_name(key: &str) -> bool {
    !key.starts_with(|c: char| c.is_ascii_digit())
        && key.chars().all(|c| c.is_ascii_alphanumeric() || "-._".contains(c))
}

fn valid_label_value(value: &str) -> bool {
    value.len() <= 63
        && value.chars().all(|c| c.is_ascii_alphanumeric() || "-._".contains(c))
        && (value.is_empty()
            || (value.starts_with(|c: char| c.is_ascii_alphanumeric())
                && value.ends_with(|c: char| c.is_ascii_alphanumeric())))
}

fn valid_label_key(key: &str) -> bool {
    let (prefix, name) = match key.rsplit_once('/') {
        Some((prefix, name)) => (Some(prefix), name),
        None => (None, key),
    };
    let prefix_ok = prefix.is_none_or(|p| !p.is_empty() && p.len() <= 253 && p.split('.').all(dns_label));
    prefix_ok && !name.is_empty() && valid_label_value(name)
}

fn valid_schedule(text: &str) -> bool {
    let text = text.trim();
    if let Some(name) = text.strip_prefix('@') {
        return ["yearly", "annually", "monthly", "weekly", "daily", "midnight", "hourly"].contains(&name);
    }
    let fields: Vec<&str> = text.split_whitespace().collect();
    fields.len() == 5
        && fields
            .iter()
            .all(|f| f.chars().all(|c| c.is_ascii_alphanumeric() || "*/,-?".contains(c)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft(kind: FormKind) -> Draft {
        let mut d = Draft::new(kind, "web".into());
        d.name = "shop".into();
        d
    }

    #[test]
    fn a_deployment_selects_its_own_pods() {
        let mut d = draft(FormKind::Deployment);
        d.workload.image = "nginx:1.27".into();
        d.workload.replicas = 2;
        d.workload.port = "8080".into();
        d.workload.cpu = "100m".into();
        d.workload.env.push(Pair {
            key: "MODE".into(),
            value: "prod".into(),
        });
        d.workload.env_from.push(EnvFrom {
            secret: true,
            name: "shop-db".into(),
        });
        assert_eq!(
            d.manifest(),
            "\
apiVersion: apps/v1
kind: Deployment
metadata:
  name: shop
  namespace: web
  labels:
    app: shop
spec:
  replicas: 2
  selector:
    matchLabels:
      app: shop
  template:
    metadata:
      labels:
        app: shop
    spec:
      containers:
      - name: shop
        image: nginx:1.27
        ports:
        - containerPort: 8080
        env:
        - name: MODE
          value: prod
        envFrom:
        - secretRef:
            name: shop-db
        resources:
          requests:
            cpu: 100m
"
        );
        assert!(
            d.problems(&Hints::default()).is_empty(),
            "{:?}",
            d.problems(&Hints::default())
        );
    }

    #[test]
    fn exposing_a_deployment_adds_a_service_on_its_port() {
        let mut d = draft(FormKind::Deployment);
        d.workload.image = "nginx".into();
        d.workload.expose = true;
        assert!(
            d.problems(&Hints::default())
                .iter()
                .any(|p| p.contains("container port"))
        );
        assert_eq!(d.objects(), ["Deployment/shop"]);
        d.workload.port = "80".into();
        assert_eq!(d.objects(), ["Deployment/shop", "Service/shop"]);
        let yaml = d.manifest();
        let docs = ops::parse_yaml(&yaml).expect("the manifest parses");
        assert_eq!(docs.len(), 2);
        assert_eq!(docs[1].types.as_ref().unwrap().kind, "Service");
        assert!(
            yaml.contains("selector:\n    app: shop\n  ports:\n  - port: 80\n    targetPort: 80\n"),
            "{yaml}"
        );
    }

    #[test]
    fn a_service_takes_its_selector_and_ports_from_the_workload_picked() {
        let mut d = draft(FormKind::Service);
        let workload = WorkloadInfo {
            kind: "Deployment".into(),
            name: "api".into(),
            labels: vec![("app".into(), "api".into())],
            ports: vec![("http".into(), 8080), ("metrics".into(), 9090)],
        };
        use_workload(&mut d.service, &workload);
        let yaml = d.manifest();
        assert!(yaml.contains("selector:\n    app: api\n"), "{yaml}");
        assert!(
            yaml.contains("- name: http\n    port: 8080\n    targetPort: 8080\n  - name: metrics\n    port: 9090"),
            "{yaml}"
        );
        assert!(d.problems(&Hints::default()).is_empty());
    }

    #[test]
    fn a_headless_service_has_no_cluster_ip() {
        let mut d = draft(FormKind::Service);
        d.service.kind = "Headless".into();
        assert!(d.manifest().contains("type: ClusterIP\n  clusterIP: None\n"));
    }

    #[test]
    fn an_ingress_routes_to_a_named_or_numbered_port() {
        let mut d = draft(FormKind::Ingress);
        d.ingress.service = "shop".into();
        d.ingress.port = "80".into();
        d.ingress.host = "shop.example.com".into();
        d.ingress.tls_secret = "shop-tls".into();
        let yaml = d.manifest();
        assert!(
            yaml.contains("tls:\n  - hosts:\n    - shop.example.com\n    secretName: shop-tls\n"),
            "{yaml}"
        );
        assert!(yaml.contains("port:\n              number: 80\n"), "{yaml}");
        d.ingress.port = "http".into();
        assert!(d.manifest().contains("port:\n              name: http\n"));
        assert!(d.problems(&Hints::default()).is_empty());
    }

    #[test]
    fn a_registry_secret_holds_a_docker_config() {
        let mut d = draft(FormKind::Secret);
        d.secret.ty = SecretType::Registry;
        d.secret.server = "ghcr.io".into();
        d.secret.username = "me".into();
        d.secret.password = "pw".into();
        let docs = ops::parse_yaml(&d.manifest()).unwrap();
        let config = docs[0].data["stringData"][".dockerconfigjson"].as_str().unwrap();
        let config: Json = serde_json::from_str(config).unwrap();
        assert_eq!(config["auths"]["ghcr.io"]["auth"], "bWU6cHc=");
        assert_eq!(docs[0].data["type"], "kubernetes.io/dockerconfigjson");
    }

    #[test]
    fn a_cron_job_runs_its_command_in_a_shell() {
        let mut d = draft(FormKind::CronJob);
        d.workload.image = "busybox".into();
        d.workload.command = "date".into();
        let yaml = d.manifest();
        assert!(yaml.contains("schedule: 0 * * * *\n"), "{yaml}");
        assert!(
            yaml.contains("command:\n            - sh\n            - -c\n            - date\n"),
            "{yaml}"
        );
        assert!(d.problems(&Hints::default()).is_empty());
        d.workload.schedule = "every day".into();
        assert!(!d.problems(&Hints::default()).is_empty());
    }

    #[test]
    fn a_namespace_has_no_namespace() {
        let mut d = draft(FormKind::Namespace);
        d.labels.push(Pair {
            key: "istio-injection".into(),
            value: "enabled".into(),
        });
        assert_eq!(
            d.manifest(),
            "apiVersion: v1\nkind: Namespace\nmetadata:\n  name: shop\n  labels:\n    istio-injection: enabled\n"
        );
    }

    #[test]
    fn problems_name_what_is_missing() {
        let mut d = Draft::new(FormKind::Deployment, "web".into());
        let problems = d.problems(&Hints::default());
        assert_eq!(problems[0], "Give the deployment a name");
        assert!(problems.contains(&"Pick the image to run".to_string()));
        d.name = "Shop".into();
        assert!(d.problems(&Hints::default())[0].starts_with("Names are lowercase"));
        d.name = "shop".into();
        d.workload.image = "nginx".into();
        d.workload.memory = "lots".into();
        assert_eq!(
            d.problems(&Hints::default()),
            ["Memory request is an amount like 256Mi or 1Gi"]
        );
    }

    #[test]
    fn a_name_in_use_is_a_problem() {
        let mut hints = Hints::default();
        hints
            .taken
            .insert("ConfigMap".into(), BTreeSet::from(["shop".to_string()]));
        let d = draft(FormKind::ConfigMap);
        assert_eq!(d.problems(&hints), ["A ConfigMap named shop already exists in web"]);
    }

    #[test]
    fn names_the_api_server_would_refuse_are_problems_before_anything_is_created() {
        let mut service = draft(FormKind::Service);
        service.name = "1shop".into();
        assert!(service.problems(&Hints::default())[0].starts_with("Service names"));
        // A Deployment may start with a digit or hold dots, but then it can't be exposed: its
        // Service would be refused after the Deployment had been created.
        let mut d = draft(FormKind::Deployment);
        d.workload.image = "nginx".into();
        d.workload.port = "80".into();
        d.name = "1shop".into();
        assert!(d.problems(&Hints::default()).is_empty());
        d.workload.expose = true;
        assert!(d.problems(&Hints::default())[0].starts_with("To expose it"));
        // The name becomes the pods' `app` label, which stops at 63 characters.
        d.workload.expose = false;
        d.name = format!("{}.{}", "a".repeat(40), "b".repeat(30));
        assert_eq!(
            d.problems(&Hints::default()),
            ["Deployment names are at most 63 characters"]
        );
    }

    #[test]
    fn suggestions_that_start_with_the_text_come_first() {
        let hints = fixed(&[("redis:7", ""), ("ghcr.io/acme/web", ""), ("nginx", ""), ("web", "")]);
        assert_eq!(matches(&hints, "we", false), [3, 1]);
        assert_eq!(matches(&hints, "web", false), [1]);
        assert_eq!(matches(&hints, "", false), [0, 1, 2, 3]);
        assert_eq!(matches(&hints, "web", true), [0, 1, 2, 3]);
    }

    #[test]
    fn registries_come_from_image_names() {
        assert_eq!(registry_of("ghcr.io/acme/web:1"), "ghcr.io");
        assert_eq!(registry_of("localhost:5000/web"), "localhost:5000");
        assert_eq!(registry_of("grafana/grafana"), "https://index.docker.io/v1/");
        assert_eq!(registry_of("nginx"), "https://index.docker.io/v1/");
    }

    #[test]
    fn label_keys_may_have_a_prefix() {
        assert!(valid_label_key("app.kubernetes.io/name"));
        assert!(valid_label_key("team"));
        assert!(!valid_label_key("-team"));
        assert!(!valid_label_key("/team"));
        assert!(!valid_label_key("Bad Prefix/team"));
    }
}
