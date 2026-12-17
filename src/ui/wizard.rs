//! The Create menu's app wizard. It reads what the cluster is (Kubernetes version, platform, an
//! Istio mesh, an ingress class, cert-manager) and walks through what a web app needs to be
//! reachable from the internet the way it is usually done there: the workload, its settings and
//! secrets, a Service, scaling and disruption budgets, mesh policy, and a public route. Each step
//! adds objects to one manifest, created in order at the end.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{self, Align, Layout, RichText, Stroke};
use kube::api::DynamicObject;
use serde_yaml_ng::Value as Yaml;

use super::create::{
    self, Draft, EnvFrom, FormKind, Hint, Hints, Map, Pair, PortRow, add_button, caption, choice, combo, data_rows,
    field, fixed, note, pair_rows, row, text, type_card,
};
use super::{Icon, radius, size, space};
use crate::app::{Action, ClusterView};
use crate::k8s::conn::Connection;
use crate::k8s::ops;
use crate::k8s::util;
use crate::task::{self, Task};
use crate::theme::{Palette, Weight as _};
use crate::ui::dock::DockKind;

// ---- what the cluster is ----

/// How the pods of a namespace join the mesh.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Dataplane {
    #[default]
    None,
    Sidecar,
    Ambient,
}

#[derive(Clone, Debug, Default)]
pub struct IstioEnv {
    pub version: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GatewayInfo {
    /// `namespace/name`, as a VirtualService refers to it.
    pub reference: String,
    pub hosts: Vec<String>,
    pub tls: bool,
}

/// What the wizard found out about the cluster.
#[derive(Clone, Debug, Default)]
pub struct Env {
    pub version: String,
    pub platform: String,
    pub nodes: usize,
    /// The metrics API answers, which an autoscaler needs.
    pub metrics: bool,
    pub hpa: bool,
    pub pdb: bool,
    pub istio: Option<IstioEnv>,
    pub gateways: Vec<GatewayInfo>,
    pub issuers: Vec<String>,
    /// The apiVersion the cluster serves for each mesh kind; empty when it doesn't serve it.
    pub virtual_service: String,
    pub destination_rule: String,
    pub peer_authentication: String,
}

fn items(conn: &Connection, key: &str) -> Vec<Arc<DynamicObject>> {
    conn.store(key)
        .map(|s| s.read().items.values().cloned().collect())
        .unwrap_or_default()
}

fn api_version(conn: &Connection, key: &str) -> String {
    conn.resource(key).map(|i| i.resource.api_version).unwrap_or_default()
}

/// The platform, from the version suffix the distribution adds and the nodes' provider IDs.
pub fn platform(version: &str, provider_id: &str, labels: &BTreeMap<String, String>) -> String {
    let v = version.to_lowercase();
    let known = [
        ("+k3s", "k3s"),
        ("+rke2", "RKE2"),
        ("-eks-", "Amazon EKS"),
        ("-gke", "Google GKE"),
        ("+vmware", "VMware Tanzu"),
    ];
    if let Some((_, name)) = known.iter().find(|(suffix, _)| v.contains(suffix)) {
        return (*name).into();
    }
    if labels
        .get("node.kubernetes.io/instance-type")
        .is_some_and(|t| t == "k3s")
    {
        return "k3s".into();
    }
    match provider_id.split("://").next().unwrap_or("") {
        "kind" => "kind".into(),
        "aws" => "Amazon EKS".into(),
        "gce" => "Google GKE".into(),
        "azure" => "Azure AKS".into(),
        _ if labels.contains_key("minikube.k8s.io/name") => "minikube".into(),
        _ => "Kubernetes".into(),
    }
}

impl Env {
    pub fn detect(conn: &Connection) -> Self {
        let nodes = items(conn, "Node");
        let first = nodes.first();
        let provider = first
            .map(|n| util::str_at(n, "/spec/providerID").to_string())
            .unwrap_or_default();
        let labels = first.and_then(|n| n.metadata.labels.clone()).unwrap_or_default();
        let version = conn.server_version.clone();
        let platform = platform(&version, &provider, &labels);

        let virtual_service = api_version(conn, "VirtualService.networking.istio.io");
        let istio = if virtual_service.is_empty() {
            None
        } else {
            let version = items(conn, "Deployment.apps")
                .iter()
                .filter(|d| util::namespace(d) == "istio-system" && util::name(d).starts_with("istiod"))
                .find_map(|d| {
                    util::arr_at(d, "/spec/template/spec/containers")
                        .iter()
                        .find_map(|c| crate::k8s::istio::image_version(c.get("image")?.as_str()?))
                })
                .unwrap_or_default();
            Some(IstioEnv { version })
        };
        let gateways = items(conn, "Gateway.networking.istio.io")
            .iter()
            .map(|g| {
                let servers = util::arr_at(g, "/spec/servers");
                let hosts = servers
                    .iter()
                    .flat_map(|s| s.get("hosts").and_then(|h| h.as_array()).into_iter().flatten())
                    .filter_map(|h| h.as_str().map(str::to_string))
                    .collect();
                let tls = servers
                    .iter()
                    .any(|s| s.pointer("/port/protocol").and_then(|p| p.as_str()) == Some("HTTPS"));
                GatewayInfo {
                    reference: format!("{}/{}", util::namespace(g), util::name(g)),
                    hosts,
                    tls,
                }
            })
            .collect();
        let issuers = items(conn, "ClusterIssuer.cert-manager.io")
            .iter()
            .map(|i| util::name(i).to_string())
            .collect();
        Self {
            version,
            platform,
            nodes: nodes.len(),
            metrics: conn.metrics.read().unwrap().available == Some(true),
            hpa: conn.resource("HorizontalPodAutoscaler.autoscaling").is_some(),
            pdb: conn.resource("PodDisruptionBudget.policy").is_some(),
            istio,
            gateways,
            issuers,
            virtual_service,
            destination_rule: api_version(conn, "DestinationRule.networking.istio.io"),
            peer_authentication: api_version(conn, "PeerAuthentication.security.istio.io"),
        }
    }

    /// How a namespace's pods join the mesh, read from its labels.
    pub fn dataplane(conn: &Connection, namespace: &str) -> Dataplane {
        let Some(ns) = items(conn, "Namespace")
            .into_iter()
            .find(|n| util::name(n) == namespace)
        else {
            return Dataplane::None;
        };
        let labels = ns.metadata.labels.clone().unwrap_or_default();
        if labels.get("istio.io/dataplane-mode").is_some_and(|m| m == "ambient") {
            Dataplane::Ambient
        } else if labels.get("istio-injection").is_some_and(|v| v == "enabled") || labels.contains_key("istio.io/rev") {
            Dataplane::Sidecar
        } else {
            Dataplane::None
        }
    }

    pub fn mesh(&self) -> bool {
        self.istio.is_some()
    }
}

// ---- the answers ----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Expose {
    Internal,
    Gateway,
    Ingress,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Workload,
    Config,
    Service,
    Scaling,
    Mesh,
    Expose,
    Review,
}

impl Step {
    fn label(self) -> &'static str {
        match self {
            Self::Workload => "Workload",
            Self::Config => "Settings & secrets",
            Self::Service => "Service",
            Self::Scaling => "Scaling",
            Self::Mesh => "Service mesh",
            Self::Expose => "Public access",
            Self::Review => "Review",
        }
    }

    fn why(self) -> &'static str {
        match self {
            Self::Workload => "What runs, and how much of the cluster it may use.",
            Self::Config => "What differs between environments belongs outside the image.",
            Self::Service => "Pods come and go; a Service gives them one steady address.",
            Self::Scaling => "More pods under load, and never all of them gone at once.",
            Self::Mesh => "Encrypted pod-to-pod traffic, with timeouts and retries.",
            Self::Expose => "How traffic from the internet reaches the app.",
            Self::Review => "Everything that will be created, in order.",
        }
    }
}

#[derive(Clone, Debug)]
pub struct State {
    pub name: String,
    pub namespace: String,
    pub image: String,
    pub port: String,
    pub replicas: i64,
    pub cpu: String,
    pub memory: String,
    pub cpu_limit: String,
    pub memory_limit: String,
    pub probes: bool,
    pub probe_path: String,
    pub harden: bool,
    pub env: Vec<Pair>,
    pub config_on: bool,
    pub config: Vec<Pair>,
    pub secret_on: bool,
    pub secret: Vec<Pair>,
    pub service_port: String,
    /// `None` until the user decides, so the cluster's answer decides meanwhile.
    pub hpa: Option<bool>,
    pub hpa_min: i64,
    pub hpa_max: i64,
    pub hpa_cpu: i64,
    pub pdb: Option<bool>,
    pub destination_rule: bool,
    pub peer_auth: bool,
    pub traffic_policy: bool,
    pub expose: Option<Expose>,
    pub host: String,
    pub path: String,
    pub gateway: String,
    pub class: String,
    pub issuer: String,
    pub tls_secret: String,
}

impl Default for State {
    fn default() -> Self {
        Self {
            name: String::new(),
            namespace: String::new(),
            image: String::new(),
            port: "8080".into(),
            replicas: 2,
            cpu: "100m".into(),
            memory: "128Mi".into(),
            cpu_limit: String::new(),
            memory_limit: "256Mi".into(),
            probes: true,
            probe_path: "/".into(),
            harden: true,
            env: Vec::new(),
            config_on: false,
            config: vec![Pair::default()],
            secret_on: false,
            secret: vec![Pair::default()],
            service_port: "80".into(),
            hpa: None,
            hpa_min: 2,
            hpa_max: 6,
            hpa_cpu: 70,
            pdb: None,
            destination_rule: true,
            peer_auth: false,
            traffic_policy: true,
            expose: None,
            host: String::new(),
            path: "/".into(),
            gateway: String::new(),
            class: String::new(),
            issuer: String::new(),
            tls_secret: String::new(),
        }
    }
}

/// One object the wizard makes, and why.
pub struct Doc {
    pub kind: &'static str,
    pub name: String,
    pub why: String,
    pub yaml: Yaml,
}

fn meta(name: &str, namespace: &str) -> Map {
    Map::new()
        .set("name", name)
        .set("namespace", namespace)
        .set("labels", Map::new().set("app.kubernetes.io/name", name))
}

fn matching(name: &str) -> Map {
    Map::new().set("matchLabels", Map::new().set("app", name))
}

impl State {
    pub fn hpa_on(&self, env: &Env) -> bool {
        self.hpa.unwrap_or(env.hpa && env.metrics)
    }

    pub fn pdb_on(&self, env: &Env) -> bool {
        self.pdb.unwrap_or(env.pdb && self.replicas >= 2)
    }

    /// Where the app is reached from outside: what was picked, or what the cluster has.
    pub fn exposure(&self, env: &Env, hints: &Hints) -> Expose {
        self.expose.unwrap_or(if env.mesh() && !env.gateways.is_empty() {
            Expose::Gateway
        } else if !hints.ingress_classes.is_empty() {
            Expose::Ingress
        } else {
            Expose::Internal
        })
    }

    pub fn gateway<'a>(&'a self, env: &'a Env) -> &'a str {
        if self.gateway.is_empty() {
            env.gateways.first().map_or("", |g| g.reference.as_str())
        } else {
            &self.gateway
        }
    }

    pub fn class<'a>(&'a self, hints: &'a Hints) -> &'a str {
        if !self.class.is_empty() {
            &self.class
        } else {
            hints
                .default_ingress_class
                .as_deref()
                .or_else(|| hints.ingress_classes.first().map(|h| h.value.as_str()))
                .unwrap_or("")
        }
    }

    /// The Secret an Ingress takes its certificate from.
    fn tls_name(&self) -> String {
        if self.tls_secret.trim().is_empty() && !self.issuer.is_empty() {
            format!("{}-tls", self.name.trim())
        } else {
            self.tls_secret.trim().to_string()
        }
    }

    fn draft(&self, kind: FormKind) -> Draft {
        let mut d = Draft::new(kind, self.namespace.trim().to_string());
        d.name = self.name.trim().to_string();
        d.labels = vec![Pair {
            key: "app.kubernetes.io/name".into(),
            value: d.name.clone(),
        }];
        d
    }

    fn deployment(&self) -> Draft {
        let mut d = self.draft(FormKind::Deployment);
        let w = &mut d.workload;
        w.image = self.image.clone();
        w.replicas = self.replicas;
        w.port = self.port.clone();
        w.cpu = self.cpu.clone();
        w.memory = self.memory.clone();
        w.cpu_limit = self.cpu_limit.clone();
        w.memory_limit = self.memory_limit.clone();
        w.env = self.env.iter().filter(|e| !e.key.trim().is_empty()).cloned().collect();
        if self.config_on {
            w.env_from.push(EnvFrom {
                secret: false,
                name: format!("{}-config", self.name.trim()),
            });
        }
        if self.secret_on {
            w.env_from.push(EnvFrom {
                secret: true,
                name: format!("{}-secret", self.name.trim()),
            });
        }
        if self.probes {
            w.probe_path = self.probe_path.clone();
        }
        w.harden = self.harden;
        d
    }

    fn config_map(&self) -> Draft {
        let mut d = self.draft(FormKind::ConfigMap);
        d.name = format!("{}-config", self.name.trim());
        d.config = self
            .config
            .iter()
            .filter(|p| !p.key.trim().is_empty())
            .cloned()
            .collect();
        d
    }

    fn secret_draft(&self) -> Draft {
        let mut d = self.draft(FormKind::Secret);
        d.name = format!("{}-secret", self.name.trim());
        d.secret.data = self
            .secret
            .iter()
            .filter(|p| !p.key.trim().is_empty())
            .cloned()
            .collect();
        d
    }

    fn service(&self) -> Draft {
        let mut d = self.draft(FormKind::Service);
        d.service.selector = vec![Pair {
            key: "app".into(),
            value: d.name.clone(),
        }];
        d.service.ports = vec![PortRow {
            // Named for its protocol, which is how Istio tells HTTP from plain TCP.
            name: "http".into(),
            port: self.service_port.clone(),
            target: self.port.clone(),
        }];
        d
    }

    fn ingress(&self, env: &Env, hints: &Hints) -> Draft {
        let mut d = self.draft(FormKind::Ingress);
        d.ingress.class = self.class(hints).to_string();
        d.ingress.host = self.host.trim().to_string();
        d.ingress.path = self.path.clone();
        d.ingress.service = d.name.clone();
        d.ingress.port = self.service_port.clone();
        d.ingress.tls_secret = self.tls_name();
        if !self.issuer.is_empty() && env.issuers.contains(&self.issuer) {
            d.annotations = vec![Pair {
                key: "cert-manager.io/cluster-issuer".into(),
                value: self.issuer.clone(),
            }];
        }
        d
    }

    /// The objects, in the order they are created: what others refer to comes first.
    pub fn documents(&self, env: &Env, hints: &Hints) -> Vec<Doc> {
        let name = self.name.trim();
        let ns = self.namespace.trim();
        let first = |d: Draft| d.documents().into_iter().next().unwrap_or(Yaml::Null);
        let mut docs = Vec::new();
        if self.config_on {
            docs.push(Doc {
                kind: "ConfigMap",
                name: format!("{name}-config"),
                why: "Settings, loaded into the container's environment".into(),
                yaml: first(self.config_map()),
            });
        }
        if self.secret_on {
            docs.push(Doc {
                kind: "Secret",
                name: format!("{name}-secret"),
                why: "Secret values, kept out of the Deployment".into(),
                yaml: first(self.secret_draft()),
            });
        }
        docs.push(Doc {
            kind: "Deployment",
            name: name.into(),
            why: format!(
                "{} pod{} of {}{}",
                self.replicas,
                if self.replicas == 1 { "" } else { "s" },
                self.image.trim(),
                if self.harden { ", hardened" } else { "" }
            ),
            yaml: first(self.deployment()),
        });
        docs.push(Doc {
            kind: "Service",
            name: name.into(),
            why: format!(
                "Port {} to the pods' port {}",
                self.service_port.trim(),
                self.port.trim()
            ),
            yaml: first(self.service()),
        });
        if self.pdb_on(env) {
            docs.push(Doc {
                kind: "PodDisruptionBudget",
                name: name.into(),
                why: "A node drain takes down one pod at a time".into(),
                yaml: Map::new()
                    .set("apiVersion", "policy/v1")
                    .set("kind", "PodDisruptionBudget")
                    .set("metadata", meta(name, ns))
                    .set(
                        "spec",
                        Map::new().set("maxUnavailable", 1).set("selector", matching(name)),
                    )
                    .into(),
            });
        }
        if self.hpa_on(env) {
            let target = Map::new()
                .set("type", "Utilization")
                .set("averageUtilization", self.hpa_cpu);
            let metric = Map::new()
                .set("type", "Resource")
                .set("resource", Map::new().set("name", "cpu").set("target", target));
            docs.push(Doc {
                kind: "HorizontalPodAutoscaler",
                name: name.into(),
                why: format!("{} to {} pods at {}% CPU", self.hpa_min, self.hpa_max, self.hpa_cpu),
                yaml: Map::new()
                    .set("apiVersion", "autoscaling/v2")
                    .set("kind", "HorizontalPodAutoscaler")
                    .set("metadata", meta(name, ns))
                    .set(
                        "spec",
                        Map::new()
                            .set(
                                "scaleTargetRef",
                                Map::new()
                                    .set("apiVersion", "apps/v1")
                                    .set("kind", "Deployment")
                                    .set("name", name),
                            )
                            .set("minReplicas", self.hpa_min)
                            .set("maxReplicas", self.hpa_max)
                            .set("metrics", vec![Yaml::from(metric)]),
                    )
                    .into(),
            });
        }
        let exposure = self.exposure(env, hints);
        if env.mesh() {
            if self.destination_rule && !env.destination_rule.is_empty() {
                let policy = Map::new().set("tls", Map::new().set("mode", "ISTIO_MUTUAL")).set(
                    "outlierDetection",
                    Map::new()
                        .set("consecutive5xxErrors", 5)
                        .set("interval", "30s")
                        .set("baseEjectionTime", "30s")
                        .set("maxEjectionPercent", 50),
                );
                docs.push(Doc {
                    kind: "DestinationRule",
                    name: name.into(),
                    why: "Mutual TLS to the pods, and a failing pod is set aside".into(),
                    yaml: Map::new()
                        .set("apiVersion", env.destination_rule.as_str())
                        .set("kind", "DestinationRule")
                        .set("metadata", meta(name, ns))
                        .set("spec", Map::new().set("host", name).set("trafficPolicy", policy))
                        .into(),
                });
            }
            if self.peer_auth && !env.peer_authentication.is_empty() {
                docs.push(Doc {
                    kind: "PeerAuthentication",
                    name: name.into(),
                    why: "The pods accept only mutual TLS".into(),
                    yaml: Map::new()
                        .set("apiVersion", env.peer_authentication.as_str())
                        .set("kind", "PeerAuthentication")
                        .set("metadata", meta(name, ns))
                        .set(
                            "spec",
                            Map::new()
                                .set("selector", matching(name))
                                .set("mtls", Map::new().set("mode", "STRICT")),
                        )
                        .into(),
                });
            }
            let via_gateway = exposure == Expose::Gateway && !self.gateway(env).is_empty();
            if (via_gateway || self.traffic_policy) && !env.virtual_service.is_empty() {
                let host = self.host.trim();
                let mut route = Map::new();
                if via_gateway && self.path.trim() != "/" && !self.path.trim().is_empty() {
                    route = route.set(
                        "match",
                        vec![Yaml::from(
                            Map::new().set("uri", Map::new().set("prefix", self.path.trim())),
                        )],
                    );
                }
                let destination = Map::new().set("host", name).set(
                    "port",
                    Map::new().set("number", self.service_port.trim().parse::<i64>().unwrap_or(80)),
                );
                route = route.set("route", vec![Yaml::from(Map::new().set("destination", destination))]);
                if self.traffic_policy {
                    route = route.set("timeout", "30s").set(
                        "retries",
                        Map::new()
                            .set("attempts", 3)
                            .set("perTryTimeout", "10s")
                            .set("retryOn", "5xx,reset,connect-failure"),
                    );
                }
                let mut spec = Map::new().set("hosts", vec![if via_gateway { host } else { name }]);
                if via_gateway {
                    spec = spec.set("gateways", vec![self.gateway(env)]);
                }
                docs.push(Doc {
                    kind: "VirtualService",
                    name: name.into(),
                    why: if via_gateway {
                        format!("Routes {host} from the gateway to the Service")
                    } else {
                        "Timeouts and retries for calls inside the mesh".into()
                    },
                    yaml: Map::new()
                        .set("apiVersion", env.virtual_service.as_str())
                        .set("kind", "VirtualService")
                        .set("metadata", meta(name, ns))
                        .set("spec", spec.set("http", vec![Yaml::from(route)]))
                        .into(),
                });
            }
        }
        if exposure == Expose::Ingress {
            docs.push(Doc {
                kind: "Ingress",
                name: name.into(),
                why: if self.tls_name().is_empty() {
                    format!("Routes {} to the Service", self.host.trim())
                } else {
                    format!("Routes {} to the Service over HTTPS", self.host.trim())
                },
                yaml: first(self.ingress(env, hints)),
            });
        }
        docs
    }

    pub fn manifest(&self, env: &Env, hints: &Hints) -> String {
        self.documents(env, hints)
            .iter()
            .map(|d| serde_yaml_ng::to_string(&d.yaml).unwrap_or_default())
            .collect::<Vec<_>>()
            .join("---\n")
    }

    /// What stops the manifest from being created, most important first.
    pub fn problems(&self, env: &Env, hints: &Hints) -> Vec<String> {
        let mut out = Vec::new();
        let mut add = |list: Vec<String>| {
            for p in list {
                if !out.contains(&p) {
                    out.push(p);
                }
            }
        };
        add(self.deployment().problems(hints));
        if self.port.trim().is_empty() {
            add(vec!["Set the port the app listens on".into()]);
        }
        add(self.service().problems(hints));
        if self.config_on {
            add(self.config_map().problems(hints));
        }
        if self.secret_on {
            add(self.secret_draft().problems(hints));
        }
        if self.hpa_on(env) {
            if self.hpa_max < self.hpa_min {
                add(vec!["The autoscaler's most pods can't be fewer than its fewest".into()]);
            }
            if self.cpu.trim().is_empty() {
                add(vec!["Autoscaling on CPU needs a CPU request in Workload".into()]);
            }
        }
        match self.exposure(env, hints) {
            Expose::Internal => {}
            Expose::Gateway => {
                if self.gateway(env).is_empty() {
                    add(vec!["Pick the gateway to route through".into()]);
                }
                if self.host.trim().is_empty() {
                    add(vec!["Enter the host the app is reached at".into()]);
                }
            }
            Expose::Ingress => {
                add(self.ingress(env, hints).problems(hints));
            }
        }
        out
    }

    /// The steps that apply to this cluster.
    pub fn steps(env: &Env) -> Vec<Step> {
        let mut steps = vec![Step::Workload, Step::Config, Step::Service, Step::Scaling];
        if env.mesh() {
            steps.push(Step::Mesh);
        }
        steps.push(Step::Expose);
        steps.push(Step::Review);
        steps
    }
}

// ---- the window ----

pub struct AppWizard {
    pub open: bool,
    pub state: State,
    step: Step,
    hints: Hints,
    env: Env,
    env_at: Option<Instant>,
    creating: Option<Task<Vec<String>>>,
    error: Option<String>,
    focus_name: bool,
}

const ENV_REFRESH: Duration = Duration::from_secs(2);

impl AppWizard {
    pub fn new(namespace: String) -> Self {
        Self {
            open: true,
            state: State {
                namespace,
                ..State::default()
            },
            step: Step::Workload,
            hints: Hints::default(),
            env: Env::default(),
            env_at: None,
            creating: None,
            error: None,
            focus_name: true,
        }
    }

    pub fn reopen(&mut self) {
        self.open = true;
        self.focus_name = true;
    }
}

pub fn open(view: &mut ClusterView) {
    let namespace = view.target_namespace();
    match &mut view.wizard {
        Some(w) => w.reopen(),
        None => view.wizard = Some(AppWizard::new(namespace)),
    }
}

pub fn show(
    ctx: &egui::Context,
    view: &mut ClusterView,
    conn: &Arc<Connection>,
    p: &Palette,
    actions: &mut Vec<Action>,
) {
    let Some(w) = &mut view.wizard else { return };
    if let Some(result) = task::poll(&mut w.creating) {
        match result {
            Ok(names) => {
                actions.push(Action::Toast(format!("Created {}", names.join(", ")), false));
                view.wizard = None;
                return;
            }
            Err(err) => w.error = Some(crate::app::operation_error(&err)),
        }
    }
    if !w.open {
        return;
    }
    w.hints.refresh(conn, w.state.namespace.trim());
    if w.env_at.is_none_or(|at| at.elapsed() >= ENV_REFRESH) {
        w.env = Env::detect(conn);
        w.env_at = Some(Instant::now());
        ctx.request_repaint_after(ENV_REFRESH);
    }
    let dataplane = Env::dataplane(conn, w.state.namespace.trim());
    let steps = State::steps(&w.env);
    if !steps.contains(&w.step) {
        w.step = Step::Workload;
    }

    let mut close = false;
    let mut to_editor = None;
    let modal = egui::Modal::new(egui::Id::unique("app-wizard"))
        .frame(super::dialog_frame(p))
        .backdrop_color(egui::Color32::from_black_alpha(150))
        .show(ctx, |ui| {
            let screen = ui.ctx().content_rect();
            let width = (screen.width() - 96.0).clamp(640.0, 1180.0) - 2.0 * space::XL;
            let body = (screen.height() - 300.0).clamp(240.0, 620.0);
            ui.set_width(width);
            close |= header(ui, &w.env, p);

            let stepper = 168.0;
            let rest = width - stepper - 2.0 * space::XL;
            let form_width = (rest * 0.58).floor();
            let preview_width = rest - form_width;
            let manifest = w.state.manifest(&w.env, &w.hints);
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = space::XL;
                ui.allocate_ui_with_layout(egui::vec2(stepper, body), Layout::top_down(Align::LEFT), |ui| {
                    ui.set_width(stepper);
                    stepper_list(ui, w, &steps, p);
                });
                ui.allocate_ui_with_layout(egui::vec2(form_width, body), Layout::top_down(Align::LEFT), |ui| {
                    ui.set_width(form_width);
                    ui.set_height(body);
                    super::scroll_within(
                        ui,
                        space::XL,
                        egui::ScrollArea::vertical().id_salt(("wizard-form", w.step as u8)),
                        |area, ui| {
                            area.show(ui, |ui| {
                                ui.set_width(ui.available_width() - space::M);
                                step_form(ui, w, dataplane, p);
                                ui.add_space(space::L);
                            })
                        },
                    );
                });
                ui.allocate_ui_with_layout(egui::vec2(preview_width, body), Layout::top_down(Align::LEFT), |ui| {
                    ui.set_width(preview_width);
                    ui.set_height(body);
                    create::preview(ui, &manifest, p);
                });
            });
            if footer(ui, w, conn, &steps, &manifest, p) {
                to_editor = Some(manifest);
            }
        });
    if modal.should_close() && w.creating.is_none() {
        close = true;
    }
    if close {
        w.open = false;
    }
    if let Some(text) = to_editor {
        let namespace = w.state.namespace.trim().to_string();
        w.open = false;
        view.dock.open_tab(DockKind::create_with(namespace, text));
    }
}

fn header(ui: &mut egui::Ui, env: &Env, p: &Palette) -> bool {
    let mut close = false;
    ui.horizontal(|ui| {
        ui.label(RichText::new("Deploy an app").size(17.0).semibold().color(p.text));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            close = super::icon_button(ui, Icon::Close, "Close", p).clicked();
        });
    });
    ui.add_space(space::XS);
    ui.label(
        RichText::new(
            "Answer a few questions. The wizard adds what this cluster needs to run the app and reach it from outside.",
        )
        .color(p.muted),
    );
    ui.add_space(space::M);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(space::XS, space::XS);
        if env.version.is_empty() {
            chip(ui, "Reading the cluster…", false, p);
            return;
        }
        chip(
            ui,
            &format!("Kubernetes {}", env.version.split('+').next().unwrap_or(&env.version)),
            true,
            p,
        );
        chip(ui, &env.platform, true, p);
        if env.nodes > 0 {
            chip(
                ui,
                &format!("{} node{}", env.nodes, if env.nodes == 1 { "" } else { "s" }),
                true,
                p,
            );
        }
        match &env.istio {
            Some(i) if i.version.is_empty() => chip(ui, "Istio", true, p),
            Some(i) => chip(ui, &format!("Istio {}", i.version), true, p),
            None => chip(ui, "No service mesh", false, p),
        }
        if !env.gateways.is_empty() {
            chip(
                ui,
                &format!(
                    "{} gateway{}",
                    env.gateways.len(),
                    if env.gateways.len() == 1 { "" } else { "s" }
                ),
                true,
                p,
            );
        }
        chip(ui, if env.metrics { "Metrics" } else { "No metrics" }, env.metrics, p);
        if !env.issuers.is_empty() {
            chip(ui, "cert-manager", true, p);
        }
    });
    ui.add_space(space::M);
    close
}

/// A read-only fact about the cluster.
fn chip(ui: &mut egui::Ui, label: &str, on: bool, p: &Palette) {
    let color = if on { p.text } else { p.muted };
    let font = egui::FontId::new(12.0, crate::theme::medium());
    let galley = ui.painter().layout_no_wrap(label.to_string(), font, color);
    let (rect, _) = ui.allocate_exact_size(
        egui::vec2(galley.size().x + 2.0 * space::M, size::CONTROL_S),
        egui::Sense::hover(),
    );
    ui.painter().rect(
        rect,
        radius::M,
        p.tint(p.accent, p.panel, if on { 0.08 } else { 0.0 }),
        Stroke::new(1.0, p.border),
        egui::StrokeKind::Inside,
    );
    ui.painter().galley(rect.center() - galley.size() / 2.0, galley, color);
}

fn stepper_list(ui: &mut egui::Ui, w: &mut AppWizard, steps: &[Step], p: &Palette) {
    let current = steps.iter().position(|s| *s == w.step).unwrap_or(0);
    for (i, step) in steps.iter().enumerate() {
        let (rect, response) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 34.0), egui::Sense::click());
        let selected = *step == w.step;
        if selected {
            ui.painter()
                .rect_filled(rect, radius::M, p.tint(p.accent, p.panel, 0.12));
        } else if response.hovered() {
            ui.painter().rect_filled(rect, radius::M, p.hover());
        }
        let centre = egui::pos2(rect.left() + 17.0, rect.center().y);
        let done = i < current;
        let color = if selected {
            p.accent
        } else if done {
            p.ok
        } else {
            p.muted
        };
        ui.painter().circle_stroke(centre, 9.0, Stroke::new(1.2, color));
        if done {
            Icon::Check.paint(ui.painter(), centre, 11.0, color);
        } else {
            let n = ui.painter().layout_no_wrap(
                (i + 1).to_string(),
                egui::FontId::new(11.0, crate::theme::medium()),
                color,
            );
            ui.painter().galley(centre - n.size() / 2.0, n, color);
        }
        let label = ui.painter().layout_no_wrap(
            step.label().to_string(),
            egui::FontId::new(13.0, crate::theme::medium()),
            if selected { p.text } else { p.muted },
        );
        let at = egui::pos2(rect.left() + 36.0, rect.center().y - label.size().y / 2.0);
        ui.painter().galley(at, label, p.text);
        if response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            w.step = *step;
        }
    }
}

fn heading(ui: &mut egui::Ui, step: Step, p: &Palette) {
    ui.label(RichText::new(step.label()).size(15.0).semibold().color(p.text));
    ui.add_space(space::XXS);
    note(ui, step.why(), p);
    ui.add_space(space::M);
}

fn step_form(ui: &mut egui::Ui, w: &mut AppWizard, dataplane: Dataplane, p: &Palette) {
    super::config_form::style(ui, p);
    ui.spacing_mut().item_spacing.y = space::S;
    let width = ui.available_width();
    let half = ((width - space::S) / 2.0).floor();
    heading(ui, w.step, p);
    let (s, env, hints) = (&mut w.state, &w.env, &w.hints);
    match w.step {
        Step::Workload => workload(ui, s, hints, &mut w.focus_name, width, half, p),
        Step::Config => config(ui, s, hints, width, p),
        Step::Service => service(ui, s, half, p),
        Step::Scaling => scaling(ui, s, env, half, p),
        Step::Mesh => mesh(ui, s, env, dataplane, p),
        Step::Expose => expose(ui, s, env, hints, width, half, p),
        Step::Review => review(ui, s, env, hints, p),
    }
}

fn workload(ui: &mut egui::Ui, s: &mut State, h: &Hints, focus: &mut bool, width: f32, half: f32, p: &Palette) {
    row(ui, |ui| {
        field(ui, half, "Name", p, |ui| {
            let name = combo(ui, "w-name", &mut s.name, "e.g. web", half, &[], false, p);
            if std::mem::take(focus) {
                name.response.request_focus();
            }
        });
        field(ui, half, "Namespace", p, |ui| {
            combo(ui, "w-ns", &mut s.namespace, "namespace", half, &h.namespaces, false, p);
        });
    });
    field(ui, width, "Image", p, |ui| {
        combo(
            ui,
            "w-image",
            &mut s.image,
            "e.g. ghcr.io/acme/web:1.4.2",
            width,
            &h.images,
            true,
            p,
        );
    });
    row(ui, |ui| {
        field(ui, half, "Port the app listens on", p, |ui| {
            combo(ui, "w-port", &mut s.port, "8080", half, &fixed(create::PORTS), true, p);
        });
        field(ui, half, "Replicas", p, |ui| {
            super::number_field(ui, &mut s.replicas, 1..=1000, 0.1, half, p);
        });
    });
    if s.replicas < 2 {
        note(
            ui,
            "One replica means downtime whenever the pod restarts or its node drains. Two is the usual floor.",
            p,
        );
    }
    ui.add_space(space::S);
    caption(ui, "Resources", p);
    row(ui, |ui| {
        field(ui, half, "CPU request", p, |ui| {
            combo(
                ui,
                "w-cpu",
                &mut s.cpu,
                "e.g. 100m",
                half,
                &fixed(create::CPUS),
                true,
                p,
            );
        });
        field(ui, half, "Memory request", p, |ui| {
            combo(
                ui,
                "w-mem",
                &mut s.memory,
                "e.g. 128Mi",
                half,
                &fixed(create::MEMORY),
                true,
                p,
            );
        });
    });
    row(ui, |ui| {
        field(ui, half, "CPU limit", p, |ui| {
            combo(
                ui,
                "w-cpu-limit",
                &mut s.cpu_limit,
                "none",
                half,
                &fixed(create::CPUS),
                true,
                p,
            );
        });
        field(ui, half, "Memory limit", p, |ui| {
            combo(
                ui,
                "w-mem-limit",
                &mut s.memory_limit,
                "none",
                half,
                &fixed(create::MEMORY),
                true,
                p,
            );
        });
    });
    note(
        ui,
        "Requests reserve capacity and drive autoscaling. A memory limit stops a leak from taking the node; a CPU limit mostly just throttles, so it is left off.",
        p,
    );
    ui.add_space(space::S);
    super::checkbox(ui, &mut s.probes, "Health probes", p);
    if s.probes {
        field(ui, half, "Path that answers 200 when the app is ready", p, |ui| {
            text(ui, "w-probe", &mut s.probe_path, "/healthz", half, true);
        });
    }
    super::checkbox(ui, &mut s.harden, "Harden the pod", p);
    note(
        ui,
        "Runs as non-root with no privilege escalation, drops every capability, and rolls out a new pod before removing an old one. Images that need root, like stock nginx, won't start; turn it off for those.",
        p,
    );
}

fn config(ui: &mut egui::Ui, s: &mut State, _h: &Hints, _width: f32, p: &Palette) {
    ui.label(
        RichText::new("Environment variables")
            .size(13.0)
            .semibold()
            .color(p.text),
    );
    pair_rows(ui, "w-env", &mut s.env, ("NAME", "value"), &[], true, p);
    if add_button(ui, "Add variable", p) {
        s.env.push(Pair::default());
    }
    ui.add_space(space::L);
    super::checkbox(ui, &mut s.config_on, "Keep settings in a config map", p);
    if s.config_on {
        note(
            ui,
            &format!("{}-config, loaded into the container's environment.", name_or(s)),
            p,
        );
        data_rows(ui, "w-config", &mut s.config, false, p);
        if add_button(ui, "Add key", p) {
            s.config.push(Pair::default());
        }
    }
    ui.add_space(space::L);
    super::checkbox(ui, &mut s.secret_on, "The app has secret values", p);
    if s.secret_on {
        note(
            ui,
            &format!(
                "{}-secret, loaded the same way. Secrets are only base64 in the cluster; restrict who can read them.",
                name_or(s)
            ),
            p,
        );
        data_rows(ui, "w-secret", &mut s.secret, true, p);
        if add_button(ui, "Add key", p) {
            s.secret.push(Pair::default());
        }
    }
}

fn name_or(s: &State) -> String {
    if s.name.trim().is_empty() {
        "<name>".into()
    } else {
        s.name.trim().to_string()
    }
}

fn service(ui: &mut egui::Ui, s: &mut State, half: f32, p: &Palette) {
    row(ui, |ui| {
        field(ui, half, "Service port", p, |ui| {
            combo(
                ui,
                "w-svc-port",
                &mut s.service_port,
                "80",
                half,
                &fixed(create::PORTS),
                true,
                p,
            );
        });
        field(ui, half, "Sends to the pods' port", p, |ui| {
            ui.add_enabled(false, super::text_edit(&mut s.port.clone(), "", half));
        });
    });
    note(
        ui,
        "A ClusterIP Service: reachable inside the cluster only. Public access is the last step. The port is named http, which is how Istio knows to treat it as HTTP.",
        p,
    );
}

fn scaling(ui: &mut egui::Ui, s: &mut State, env: &Env, half: f32, p: &Palette) {
    let mut hpa = s.hpa_on(env);
    let can = env.hpa && env.metrics;
    ui.add_enabled_ui(can, |ui| {
        if super::checkbox(ui, &mut hpa, "Autoscale on CPU", p).changed() {
            s.hpa = Some(hpa);
        }
    });
    if !env.hpa {
        note(ui, "This cluster doesn't serve the autoscaling API.", p);
    } else if !env.metrics {
        note(
            ui,
            "There is no metrics API (metrics-server), so an autoscaler would have nothing to read.",
            p,
        );
    } else if hpa {
        row(ui, |ui| {
            field(ui, half, "Fewest pods", p, |ui| {
                super::number_field(ui, &mut s.hpa_min, 1..=1000, 0.1, half, p);
            });
            field(ui, half, "Most pods", p, |ui| {
                super::number_field(ui, &mut s.hpa_max, 1..=1000, 0.1, half, p);
            });
        });
        field(ui, half, "Add pods above this CPU use of the request (%)", p, |ui| {
            super::number_field(ui, &mut s.hpa_cpu, 10..=95, 0.2, half, p);
        });
    }
    ui.add_space(space::L);
    let mut pdb = s.pdb_on(env);
    ui.add_enabled_ui(env.pdb, |ui| {
        if super::checkbox(ui, &mut pdb, "Keep pods up during node drains", p).changed() {
            s.pdb = Some(pdb);
        }
    });
    note(
        ui,
        "A disruption budget lets a drain or upgrade take down one pod at a time. With a single replica it would block drains, so it is off by default then.",
        p,
    );
}

fn mesh(ui: &mut egui::Ui, s: &mut State, env: &Env, dataplane: Dataplane, p: &Palette) {
    match dataplane {
        Dataplane::Sidecar => note(
            ui,
            &format!("✓ {} is in the mesh: its pods get a sidecar.", s.namespace.trim()),
            p,
        ),
        Dataplane::Ambient => note(
            ui,
            &format!("✓ {} runs in ambient mode: no sidecar needed.", s.namespace.trim()),
            p,
        ),
        Dataplane::None => {
            ui.label(
                RichText::new(format!(
                    "{} isn't in the mesh. Label it istio-injection=enabled (New resource → Namespace) or the pods get no proxy and the policies below do nothing.",
                    s.namespace.trim()
                ))
                .size(super::text::S)
                .color(p.warning),
            );
        }
    }
    ui.add_space(space::S);
    if !env.destination_rule.is_empty() {
        super::checkbox(ui, &mut s.destination_rule, "Mutual TLS and outlier detection", p);
        note(
            ui,
            "A DestinationRule: callers encrypt traffic to the app, and a pod returning repeated 5xx is set aside for 30s.",
            p,
        );
    }
    if !env.peer_authentication.is_empty() {
        super::checkbox(ui, &mut s.peer_auth, "Accept only mutual TLS", p);
        note(
            ui,
            "A PeerAuthentication for this app's pods. Off by default: callers outside the mesh, like a plain Ingress, would be refused.",
            p,
        );
    }
    super::checkbox(ui, &mut s.traffic_policy, "Timeouts and retries", p);
    note(
        ui,
        "A VirtualService with a 30s timeout and 3 retries on 5xx, reset and connection failures.",
        p,
    );
}

fn expose(ui: &mut egui::Ui, s: &mut State, env: &Env, h: &Hints, width: f32, half: f32, p: &Palette) {
    let current = s.exposure(env, h);
    let mut options = vec![(Expose::Internal, "Inside the cluster", "No public route yet")];
    if env.mesh() && !env.gateways.is_empty() {
        options.push((Expose::Gateway, "Istio gateway", "A VirtualService on a gateway"));
    }
    if !h.ingress_classes.is_empty() {
        options.push((Expose::Ingress, "Ingress", "An Ingress on an ingress class"));
    }
    let card = ((width - space::S) / 2.0).floor();
    for pair in options.chunks(2) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = space::S;
            for (mode, title, blurb) in pair {
                if type_card(ui, card, title, blurb, current == *mode, p).clicked() {
                    s.expose = Some(*mode);
                }
            }
        });
        ui.add_space(space::XS);
    }
    if options.len() == 1 {
        note(
            ui,
            "The cluster has no ingress class and no Istio gateway to route through. Install an ingress controller, or create a Gateway, and come back.",
            p,
        );
    }
    if current == Expose::Internal {
        return;
    }
    ui.add_space(space::S);
    row(ui, |ui| {
        let hosts: Vec<Hint> = if current == Expose::Gateway {
            env.gateways
                .iter()
                .find(|g| g.reference == s.gateway(env))
                .map(|g| {
                    g.hosts
                        .iter()
                        .filter(|h| *h != "*")
                        .map(|h| Hint::new(h, "gateway host"))
                        .collect()
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        field(ui, half, "Host", p, |ui| {
            combo(ui, "w-host", &mut s.host, "app.example.com", half, &hosts, true, p);
        });
        field(ui, half, "Path prefix", p, |ui| {
            text(ui, "w-path", &mut s.path, "/", half, true)
        });
    });
    if current == Expose::Gateway {
        let gateway = s.gateway(env).to_string();
        let options: Vec<(String, String)> = env
            .gateways
            .iter()
            .map(|g| {
                (
                    g.reference.clone(),
                    format!("{}{}", g.reference, if g.tls { "  (HTTPS)" } else { "" }),
                )
            })
            .collect();
        let view: Vec<(&str, &str)> = options.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
        let mut picked = gateway;
        field(ui, width, "Gateway", p, |ui| choice(ui, &mut picked, &view, width, p));
        s.gateway = picked;
        if env
            .gateways
            .iter()
            .find(|g| g.reference == s.gateway(env))
            .is_some_and(|g| !g.tls)
        {
            note(
                ui,
                "This gateway has no HTTPS server, so the app would be served over plain HTTP.",
                p,
            );
        }
    } else {
        let class_hint = h
            .default_ingress_class
            .clone()
            .unwrap_or_else(|| "ingress class".into());
        field(ui, width, "Ingress class", p, |ui| {
            let mut class = s.class(h).to_string();
            combo(
                ui,
                "w-class",
                &mut class,
                &class_hint,
                width,
                &h.ingress_classes,
                false,
                p,
            );
            s.class = class;
        });
        ui.add_space(space::S);
        caption(ui, "HTTPS", p);
        if env.issuers.is_empty() {
            let tls = h.secret_hints(|ty| ty == "kubernetes.io/tls");
            field(ui, width, "Certificate secret", p, |ui| {
                combo(
                    ui,
                    "w-tls",
                    &mut s.tls_secret,
                    "none: plain HTTP",
                    width,
                    &tls,
                    false,
                    p,
                );
            });
        } else {
            let mut options: Vec<(String, String)> = vec![(String::new(), "No certificate: plain HTTP".into())];
            options.extend(
                env.issuers
                    .iter()
                    .map(|i| (i.clone(), format!("Issue one with cert-manager ({i})"))),
            );
            let view: Vec<(&str, &str)> = options.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
            field(ui, width, "Certificate", p, |ui| {
                choice(ui, &mut s.issuer, &view, width, p)
            });
            if !s.issuer.is_empty() {
                note(ui, &format!("cert-manager stores it in {}.", s.tls_name()), p);
            }
        }
    }
}

fn review(ui: &mut egui::Ui, s: &State, env: &Env, h: &Hints, p: &Palette) {
    let docs = s.documents(env, h);
    for (i, doc) in docs.iter().enumerate() {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = space::M;
            ui.allocate_ui_with_layout(egui::vec2(22.0, 20.0), Layout::top_down(Align::RIGHT), |ui| {
                ui.label(RichText::new((i + 1).to_string()).size(12.0).color(p.muted));
            });
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                ui.label(
                    RichText::new(format!("{}  {}", doc.kind, doc.name))
                        .size(13.0)
                        .medium()
                        .color(p.text),
                );
                note(ui, &doc.why, p);
            });
        });
        ui.add_space(space::XS);
    }
    let problems = s.problems(env, h);
    if !problems.is_empty() {
        ui.add_space(space::M);
        for problem in &problems {
            ui.label(
                RichText::new(format!("• {problem}"))
                    .size(super::text::S)
                    .color(p.warning),
            );
        }
    }
}

fn footer(
    ui: &mut egui::Ui,
    w: &mut AppWizard,
    conn: &Arc<Connection>,
    steps: &[Step],
    manifest: &str,
    p: &Palette,
) -> bool {
    let problems = w.state.problems(&w.env, &w.hints);
    let at = steps.iter().position(|s| *s == w.step).unwrap_or(0);
    let last = at + 1 == steps.len();
    let mut to_editor = false;
    ui.add_space(space::L);
    ui.allocate_ui_with_layout(
        egui::vec2(ui.available_width(), size::CONTROL),
        Layout::right_to_left(Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.x = space::S;
            let busy = w.creating.is_some();
            if last {
                let label = if busy { "Creating" } else { "Create" };
                let create = ui
                    .add_enabled(problems.is_empty() && !busy, super::Button::new(label, p).primary())
                    .on_disabled_hover_text(problems.first().cloned().unwrap_or_default());
                if create.clicked() {
                    let (conn, text, namespace) =
                        (conn.clone(), manifest.to_string(), w.state.namespace.trim().to_string());
                    w.error = None;
                    w.creating = Some(Task::spawn(ui.ctx(), async move {
                        ops::create_yaml(conn, text, namespace).await
                    }));
                }
            } else if ui.add(super::Button::new("Next", p).primary()).clicked() {
                w.step = steps[at + 1];
            }
            if at > 0 && ui.add(super::Button::new("Back", p)).clicked() {
                w.step = steps[at - 1];
            }
            if super::tool_button(ui, "Edit as YAML", p)
                .on_hover_text("Open the manifest in the editor, for what the wizard doesn't cover")
                .clicked()
            {
                to_editor = true;
            }
            if busy {
                ui.add(egui::Spinner::new());
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                let (text, color) = if let Some(err) = &w.error {
                    (err.clone(), p.error)
                } else if last && let Some(problem) = problems.first() {
                    (problem.clone(), p.warning)
                } else {
                    (
                        format!("Creates {} objects", w.state.documents(&w.env, &w.hints).len()),
                        p.muted,
                    )
                };
                ui.add(egui::Label::new(RichText::new(text).size(super::text::S).color(color)).truncate());
            });
        },
    );
    to_editor
}

#[cfg(test)]
mod tests {
    use super::*;

    fn istio_env() -> Env {
        Env {
            version: "v1.37.1+k3s1".into(),
            platform: "k3s".into(),
            metrics: true,
            hpa: true,
            pdb: true,
            istio: Some(IstioEnv {
                version: "1.31.3".into(),
            }),
            gateways: vec![GatewayInfo {
                reference: "istio-system/public".into(),
                hosts: vec!["*".into()],
                tls: true,
            }],
            virtual_service: "networking.istio.io/v1".into(),
            destination_rule: "networking.istio.io/v1".into(),
            peer_authentication: "security.istio.io/v1".into(),
            ..Env::default()
        }
    }

    fn state() -> State {
        State {
            name: "web".into(),
            namespace: "default".into(),
            image: "ghcr.io/acme/web:1.0".into(),
            host: "web.example.com".into(),
            config_on: true,
            config: vec![Pair {
                key: "LOG".into(),
                value: "info".into(),
            }],
            secret_on: true,
            secret: vec![Pair {
                key: "TOKEN".into(),
                value: "x".into(),
            }],
            ..State::default()
        }
    }

    #[test]
    fn a_meshed_app_gets_everything_in_creation_order() {
        let (env, hints) = (istio_env(), Hints::default());
        let kinds: Vec<_> = state().documents(&env, &hints).iter().map(|d| d.kind).collect();
        assert_eq!(
            kinds,
            [
                "ConfigMap",
                "Secret",
                "Deployment",
                "Service",
                "PodDisruptionBudget",
                "HorizontalPodAutoscaler",
                "DestinationRule",
                "VirtualService"
            ]
        );
        assert!(
            state().problems(&env, &hints).is_empty(),
            "{:?}",
            state().problems(&env, &hints)
        );
    }

    #[test]
    fn without_a_mesh_or_ingress_class_the_app_stays_inside() {
        let env = Env {
            hpa: true,
            pdb: true,
            ..Env::default()
        };
        let kinds: Vec<_> = state()
            .documents(&env, &Hints::default())
            .iter()
            .map(|d| d.kind)
            .collect();
        assert_eq!(
            kinds,
            ["ConfigMap", "Secret", "Deployment", "Service", "PodDisruptionBudget"]
        );
    }

    #[test]
    fn the_gateway_route_names_the_gateway_and_host() {
        let yaml = state().manifest(&istio_env(), &Hints::default());
        assert!(yaml.contains("istio-system/public"), "{yaml}");
        assert!(yaml.contains("web.example.com"), "{yaml}");
        assert!(yaml.contains("readinessProbe"), "{yaml}");
        assert!(yaml.contains("runAsNonRoot"), "{yaml}");
    }

    #[test]
    fn platforms_are_told_apart() {
        let none = BTreeMap::new();
        assert_eq!(platform("v1.37.1+k3s1", "", &none), "k3s");
        assert_eq!(platform("v1.30.2-eks-abc", "", &none), "Amazon EKS");
        assert_eq!(platform("v1.31.0", "kind://docker/x/y", &none), "kind");
        assert_eq!(platform("v1.31.0", "", &none), "Kubernetes");
    }
}
