//! Traffic capture: installing Kaleido's agent in a cluster, removing it, and streaming what it sees.
//!
//! The agent is a DaemonSet in its own namespace, so uninstalling is deleting that namespace. The
//! app reaches each agent through a port-forward, which keeps the agent off the network and puts
//! access behind the kubeconfig's own permissions.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use eframe::egui;
use k8s_openapi::api::apps::v1::DaemonSet;
use k8s_openapi::api::core::v1::{Namespace, Pod};
use kaleido_observe_proto::{
    AGENT_PORT, APP_LABEL, Command, DAEMONSET, DnsExchange, Event, HttpExchange, NAMESPACE, QueryExchange,
};
use kube::Api;
use kube::api::{DeleteParams, ListParams, Patch, PatchParams};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::task::JoinHandle;

use super::conn::Connection;
use super::portforward::{Forward, Target};
use super::util;

const MANAGER: &str = "kaleido";
const MANAGED_BY: (&str, &str) = ("app.kubernetes.io/managed-by", "kaleido");

/// Rows kept for display; the oldest are dropped past this.
pub const MAX_ROWS: usize = 5000;

#[derive(Debug, Clone)]
pub struct InstallOptions {
    pub image: String,
    /// Replace the values of Authorization, Cookie and similar headers with `[redacted]`.
    pub redact: bool,
    /// Also read the plaintext of OpenSSL connections. Needs far more privilege than the rest.
    pub tls: bool,
    /// Also read inside pods that have a service mesh sidecar.
    pub mesh: bool,
}

/// What is installed in the cluster.
#[derive(Debug, Clone, PartialEq)]
pub struct Status {
    pub installed: bool,
    /// Nodes that should run an agent.
    pub desired: i32,
    pub ready: i32,
    pub image: String,
    /// The agents were installed to read TLS plaintext.
    pub tls: bool,
    /// The agents were installed to read inside pods with a mesh sidecar.
    pub mesh: bool,
}

impl Status {
    /// Every node that should run an agent has a ready one. A DaemonSet that has just been created
    /// reports 0 of 0 until its controller has looked at the nodes, which is not "ready".
    pub fn settled(&self) -> bool {
        self.desired > 0 && self.ready >= self.desired
    }

    /// Installed, but not yet running everywhere: the status is worth checking again soon.
    pub fn rolling_out(&self) -> bool {
        self.installed && !self.settled()
    }

    pub fn absent() -> Self {
        Self {
            installed: false,
            desired: 0,
            ready: 0,
            image: String::new(),
            tls: false,
            mesh: false,
        }
    }
}

fn labels() -> Value {
    json!({ APP_LABEL.0: APP_LABEL.1, MANAGED_BY.0: MANAGED_BY.1 })
}

pub fn namespace_manifest() -> Value {
    json!({
        "apiVersion": "v1",
        "kind": "Namespace",
        "metadata": {
            "name": NAMESPACE,
            "labels": {
                MANAGED_BY.0: MANAGED_BY.1,
                // The agent reads the node's pod network, which the stricter levels forbid.
                "pod-security.kubernetes.io/enforce": "privileged",
            },
        },
    })
}

pub fn daemonset_manifest(opts: &InstallOptions) -> Value {
    let mut manifest = base_daemonset(opts);
    if opts.tls || opts.mesh {
        let pod = &mut manifest["spec"]["template"]["spec"];
        // Seeing other containers' processes, libraries and network namespaces takes the host's PID
        // namespace.
        pod["hostPID"] = json!(true);
        let container = &mut pod["containers"][0];
        let mut caps = vec!["NET_RAW"];
        let mut env = Vec::new();
        if opts.tls {
            // BPF and PERFMON load and attach the probes, SYS_PTRACE lets the agent open other
            // containers' files, and attaching a probe to a file also needed SYS_ADMIN on the
            // kernels tried. SYS_RESOURCE lifts the memory lock limit on older kernels.
            caps.extend(["BPF", "PERFMON", "SYS_PTRACE", "SYS_ADMIN", "SYS_RESOURCE"]);
            env.push(json!({ "name": "KALEIDO_TLS", "value": "true" }));
            container["resources"]["limits"]["memory"] = json!("384Mi");
        }
        if opts.mesh {
            // Stepping into a pod's network namespace (setns) needs SYS_ADMIN, and opening it needs
            // SYS_PTRACE.
            for cap in ["SYS_ADMIN", "SYS_PTRACE"] {
                if !caps.contains(&cap) {
                    caps.push(cap);
                }
            }
            env.push(json!({ "name": "KALEIDO_MESH", "value": "true" }));
        }
        container["env"].as_array_mut().expect("env is a list").extend(env);
        container["securityContext"]["capabilities"]["add"] = json!(caps);
        // The default seccomp profile doesn't allow bpf, perf_event_open or setns.
        container["securityContext"]["seccompProfile"] = json!({ "type": "Unconfined" });
    }
    manifest
}

fn base_daemonset(opts: &InstallOptions) -> Value {
    json!({
        "apiVersion": "apps/v1",
        "kind": "DaemonSet",
        "metadata": { "name": DAEMONSET, "namespace": NAMESPACE, "labels": labels() },
        "spec": {
            "selector": { "matchLabels": { APP_LABEL.0: APP_LABEL.1 } },
            "updateStrategy": { "type": "RollingUpdate", "rollingUpdate": { "maxUnavailable": "25%" } },
            "template": {
                "metadata": { "labels": labels() },
                "spec": {
                    // The pod shares the node's network namespace so it can see every pod's interface.
                    "hostNetwork": true,
                    "dnsPolicy": "ClusterFirstWithHostNet",
                    "automountServiceAccountToken": false,
                    "nodeSelector": { "kubernetes.io/os": "linux" },
                    "tolerations": [{ "operator": "Exists" }],
                    "terminationGracePeriodSeconds": 2,
                    "containers": [{
                        "name": "agent",
                        "image": opts.image,
                        "imagePullPolicy": "IfNotPresent",
                        "env": [
                            { "name": "KALEIDO_NODE", "valueFrom": { "fieldRef": { "fieldPath": "spec.nodeName" } } },
                            { "name": "KALEIDO_REDACT", "value": if opts.redact { "true" } else { "false" } },
                        ],
                        "securityContext": {
                            // Raw sockets need root or an ambient capability, which Kubernetes doesn't
                            // grant to non-root users; so root, with everything but NET_RAW dropped.
                            "runAsUser": 0,
                            "allowPrivilegeEscalation": false,
                            "readOnlyRootFilesystem": true,
                            "capabilities": { "drop": ["ALL"], "add": ["NET_RAW"] },
                            "seccompProfile": { "type": "RuntimeDefault" },
                        },
                        "resources": {
                            "requests": { "cpu": "20m", "memory": "24Mi" },
                            "limits": { "cpu": "500m", "memory": "256Mi" },
                        },
                        "readinessProbe": {
                            "exec": { "command": ["/kaleido-agent", "--probe"] },
                            "periodSeconds": 10,
                            "timeoutSeconds": 5,
                        },
                    }],
                },
            },
        },
    })
}

async fn apply<K>(api: &Api<K>, name: &str, manifest: &Value) -> Result<()>
where
    K: kube::Resource + Clone + serde::de::DeserializeOwned + std::fmt::Debug,
{
    api.patch(name, &PatchParams::apply(MANAGER).force(), &Patch::Apply(manifest))
        .await?;
    Ok(())
}

pub async fn install(conn: Arc<Connection>, opts: InstallOptions) -> Result<()> {
    let namespaces: Api<Namespace> = Api::all(conn.client.clone());
    if let Some(existing) = namespaces.get_opt(NAMESPACE).await? {
        if !is_ours(&existing) {
            bail!("the namespace {NAMESPACE} already exists and wasn't created by Kaleido");
        }
        // Nothing can be created in a namespace that is on its way out, and the API server's own
        // refusal doesn't say that waiting is all it takes.
        if existing.metadata.deletion_timestamp.is_some() {
            bail!("the namespace {NAMESPACE} is still being removed after an uninstall; try again in a moment");
        }
    }
    apply(&namespaces, NAMESPACE, &namespace_manifest())
        .await
        .context("creating the namespace")?;
    let sets: Api<DaemonSet> = Api::namespaced(conn.client.clone(), NAMESPACE);
    apply(&sets, DAEMONSET, &daemonset_manifest(&opts))
        .await
        .context("creating the agent DaemonSet")?;
    Ok(())
}

fn is_ours(ns: &Namespace) -> bool {
    ns.metadata
        .labels
        .as_ref()
        .and_then(|l| l.get(MANAGED_BY.0))
        .is_some_and(|v| v == MANAGED_BY.1)
}

/// Removes the agent by deleting its namespace, which takes everything in it along.
pub async fn uninstall(conn: Arc<Connection>) -> Result<()> {
    let namespaces: Api<Namespace> = Api::all(conn.client.clone());
    let Some(ns) = namespaces.get_opt(NAMESPACE).await? else {
        return Ok(());
    };
    if !is_ours(&ns) {
        bail!("the namespace {NAMESPACE} wasn't created by Kaleido, so it is left alone");
    }
    namespaces.delete(NAMESPACE, &DeleteParams::background()).await?;
    Ok(())
}

fn image_patch(set: &DaemonSet, expected: &str, target: &str) -> Result<Value> {
    let labels = set.metadata.labels.as_ref().context("missing agent labels")?;
    anyhow::ensure!(
        labels.get(MANAGED_BY.0).map(String::as_str) == Some(MANAGED_BY.1)
            && labels.get(APP_LABEL.0).map(String::as_str) == Some(APP_LABEL.1),
        "not a Kaleido-managed agent"
    );
    let agent = set
        .spec
        .template
        .spec
        .as_ref()
        .and_then(|s| s.containers.iter().find(|c| c.name == "agent"))
        .context("missing agent container")?;
    anyhow::ensure!(
        agent.image.as_deref() == Some(expected),
        "agent image changed, refresh and retry"
    );
    anyhow::ensure!(
        !target.is_empty() && target != expected && !target.contains(char::is_whitespace),
        "invalid or unchanged image"
    );
    let version = set
        .metadata
        .resource_version
        .as_ref()
        .context("missing resource version")?;
    Ok(json!({"metadata":{"resourceVersion":version},
        "spec":{"template":{"spec":{"containers":[{"name":"agent","image":target}]}}}}))
}

pub async fn upgrade(conn: Arc<Connection>, expected: String, target: String) -> Result<()> {
    let namespaces: Api<Namespace> = Api::all(conn.client.clone());
    anyhow::ensure!(
        is_ours(&namespaces.get(NAMESPACE).await?),
        "not a Kaleido-managed namespace"
    );
    let sets: Api<DaemonSet> = Api::namespaced(conn.client.clone(), NAMESPACE);
    let patch = image_patch(&sets.get(DAEMONSET).await?, &expected, &target)?;
    sets.patch(DAEMONSET, &PatchParams::default(), &Patch::Strategic(patch))
        .await?;
    Ok(())
}

pub async fn status(conn: Arc<Connection>) -> Result<Status> {
    let sets: Api<DaemonSet> = Api::namespaced(conn.client.clone(), NAMESPACE);
    let Some(set) = sets.get_opt(DAEMONSET).await? else {
        return Ok(Status::absent());
    };
    let status = set.status.unwrap_or_default();
    let container = set
        .spec
        .template
        .spec
        .and_then(|s| s.containers.into_iter().find(|c| c.name == "agent"));
    let flag = |name: &str| {
        container
            .as_ref()
            .and_then(|c| c.env.as_ref())
            .is_some_and(|env| env.iter().any(|e| e.name == name && e.value.as_deref() == Some("true")))
    };
    let tls = flag("KALEIDO_TLS");
    let mesh = flag("KALEIDO_MESH");
    let image = container.and_then(|c| c.image).unwrap_or_default();
    Ok(Status {
        installed: true,
        desired: status.desired_number_scheduled,
        ready: status.number_ready,
        image,
        tls,
        mesh,
    })
}

#[derive(Debug, Clone, PartialEq)]
pub struct AgentPod {
    pub name: String,
    pub node: String,
}

#[derive(Debug, Clone)]
pub struct AgentInfo {
    pub pod: AgentPod,
    pub image: String,
    pub ready: bool,
}

pub async fn agents(conn: &Connection) -> Result<Vec<AgentInfo>> {
    let pods: Api<Pod> = Api::namespaced(conn.client.clone(), NAMESPACE);
    let selector = format!("{}={}", APP_LABEL.0, APP_LABEL.1);
    let list = pods.list(&ListParams::default().labels(&selector)).await?;
    let mut agents = Vec::new();
    for p in list.items {
        if p.metadata.deletion_timestamp.is_some() {
            continue;
        }
        let Some(spec) = p.spec else { continue };
        let Some(agent) = spec.containers.iter().find(|c| c.name == "agent") else {
            continue;
        };
        let node = spec.node_name.unwrap_or_default();
        let ready = !node.is_empty()
            && p.status
                .as_ref()
                .and_then(|s| s.conditions.as_ref())
                .is_some_and(|c| c.iter().any(|c| c.type_ == "Ready" && c.status == "True"));
        agents.push(AgentInfo {
            pod: AgentPod {
                name: p.metadata.name.unwrap_or_default(),
                node,
            },
            image: agent.image.clone().unwrap_or_default(),
            ready,
        });
    }
    agents.sort_by(|a, b| a.pod.node.cmp(&b.pod.node));
    Ok(agents)
}

fn ready_agents(agents: Vec<AgentInfo>) -> Vec<AgentPod> {
    let mut pods: Vec<_> = agents.into_iter().filter(|a| a.ready).map(|a| a.pod).collect();
    pods.dedup_by(|a, b| a.node == b.node);
    pods
}

pub async fn agent_pods(conn: &Connection) -> Result<Vec<AgentPod>> {
    Ok(ready_agents(agents(conn).await?))
}

async fn rediscover(conn: &Connection, pod: &mut AgentPod) {
    // Keep the old address on a transient list failure. A port-forward can still work.
    if let Ok(pods) = agent_pods(conn).await
        && let Some(replacement) = pods.into_iter().find(|p| p.node == pod.node)
    {
        *pod = replacement;
    }
}

/// One captured exchange.
#[derive(Debug, Clone)]
pub enum Traffic {
    Http(HttpExchange),
    Dns(DnsExchange),
    Query(QueryExchange),
}

impl Traffic {
    pub fn id(&self) -> u64 {
        match self {
            Traffic::Http(h) => h.id,
            Traffic::Dns(d) => d.id,
            Traffic::Query(q) => q.id,
        }
    }

    pub fn time_ms(&self) -> u64 {
        match self {
            Traffic::Http(h) => h.time_ms,
            Traffic::Dns(d) => d.time_ms,
            Traffic::Query(q) => q.time_ms,
        }
    }

    /// The caller's and the callee's address.
    pub fn ends(&self) -> (&kaleido_observe_proto::Endpoint, &kaleido_observe_proto::Endpoint) {
        match self {
            Traffic::Http(h) => (&h.client, &h.server),
            Traffic::Dns(d) => (&d.client, &d.server),
            Traffic::Query(q) => (&q.client, &q.server),
        }
    }

    /// Whether the exchange failed: a 4xx or 5xx, a gRPC error, no response, a DNS failure or a
    /// database error.
    pub fn is_error(&self) -> bool {
        match self {
            Traffic::Http(h) => match h.grpc_status {
                Some(code) => code != 0,
                None => h.status == 0 || h.status >= 400,
            },
            Traffic::Dns(d) => d.rcode.as_deref() != Some("NOERROR"),
            Traffic::Query(q) => !q.ok,
        }
    }

    /// Which hop of a mesh call this is, when it was read inside a pod.
    pub fn mesh(&self) -> Option<&kaleido_observe_proto::Mesh> {
        match self {
            Traffic::Http(h) => h.mesh.as_ref(),
            Traffic::Query(q) => q.mesh.as_ref(),
            Traffic::Dns(_) => None,
        }
    }
}

/// What a capture is limited to. The agents filter at the source, so a scoped capture sends little.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    /// Everything that runs as this workload (a Deployment, StatefulSet...), and what reaches it
    /// through its services.
    Workload { namespace: String, name: String },
    /// One pod, and what reaches it through its workload's services.
    Pod { namespace: String, name: String },
}

impl Scope {
    pub fn label(&self) -> String {
        match self {
            Scope::Workload { namespace, name } => format!("{namespace}/{name}"),
            Scope::Pod { namespace, name } => format!("pod {namespace}/{name}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum NodeState {
    Connecting,
    Capturing,
    Failed(String),
}

/// What the capture sessions have collected, shared with the UI.
#[derive(Default)]
pub struct Feed {
    /// Newest last.
    pub rows: VecDeque<Arc<Traffic>>,
    seen: HashSet<u64>,
    /// Bumped whenever rows or node states change.
    pub revision: u64,
    pub total: u64,
    /// Events agents dropped because we couldn't keep up.
    pub lagged: u64,
    pub nodes: BTreeMap<String, NodeState>,
    // Credentials stay out of agent notes, logs and the HTTP request URL.
    web: BTreeMap<String, (u16, String)>,
    /// What each agent last said about itself, by node and topic (the words before the colon), such
    /// as what TLS decryption covers.
    pub notes: BTreeMap<(String, String), String>,
}

impl Feed {
    pub fn clear(&mut self) {
        self.rows.clear();
        self.seen.clear();
        self.revision += 1;
    }

    /// Adds an event unless the same exchange has been seen from another node or capture point.
    pub fn push(&mut self, traffic: Traffic) {
        if !self.seen.insert(traffic.id()) {
            return;
        }
        self.total += 1;
        self.rows.push_back(Arc::new(traffic));
        while self.rows.len() > MAX_ROWS {
            if let Some(old) = self.rows.pop_front() {
                self.seen.remove(&old.id());
            }
        }
        self.revision += 1;
    }

    pub fn web_url(&self) -> Option<String> {
        let (first, _) = self.web.values().next()?;
        let nodes = self
            .web
            .values()
            .map(|(port, key)| format!("{port}.{key}"))
            .collect::<Vec<_>>();
        Some(format!("http://127.0.0.1:{first}/#{}", nodes.join(",")))
    }

    fn set_node(&mut self, node: &str, state: NodeState) {
        if !matches!(state, NodeState::Capturing) {
            self.web.remove(node);
            self.notes.remove(&(node.to_string(), "Web".into()));
        }
        self.nodes.insert(node.to_string(), state);
        self.revision += 1;
    }
}

/// Local query endpoint for the origin of an open Traffic tab. Dropping the capture revokes it.
pub struct WebFilters {
    pub origin: String,
    pub address: String,
    pub(crate) _stop: tokio_util::sync::DropGuard,
}

/// Live capture sessions, one per agent. Dropping it hangs up on every agent, which stops them
/// capturing.
pub struct Capture {
    pub(crate) filters: Option<WebFilters>,
    pub feed: Arc<Mutex<Feed>>,
    tasks: Vec<JoinHandle<()>>,
}

impl Drop for Capture {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
        let mut feed = self.feed.lock().unwrap();
        feed.web.clear();
        feed.notes.retain(|(_, topic), _| topic != "Web");
    }
}

impl Capture {
    /// Starts a session with each agent. With `ips`, the agents only report traffic of those addresses.
    pub fn start(conn: Arc<Connection>, pods: Vec<AgentPod>, ips: Vec<String>, ctx: egui::Context) -> Self {
        let feed = Arc::new(Mutex::new(Feed::default()));
        let tasks = pods
            .into_iter()
            .map(|pod| {
                feed.lock().unwrap().set_node(&pod.node, NodeState::Connecting);
                tokio::spawn(session(conn.clone(), pod, ips.clone(), feed.clone(), ctx.clone()))
            })
            .collect();
        Self {
            feed,
            tasks,
            filters: None,
        }
    }

    /// A capture holding fixed rows, for demo mode and tests.
    pub fn fixed(feed: Feed) -> Self {
        Self {
            filters: None,
            feed: Arc::new(Mutex::new(feed)),
            tasks: Vec::new(),
        }
    }
}

/// Keeps one agent's stream flowing, reconnecting when it drops.
async fn session(
    conn: Arc<Connection>,
    mut pod: AgentPod,
    ips: Vec<String>,
    feed: Arc<Mutex<Feed>>,
    ctx: egui::Context,
) {
    let repaint = || ctx.request_repaint_after(Duration::from_millis(80));
    loop {
        let result = stream(&conn, &pod, &ips, &feed, &ctx).await;
        let message = match result {
            Ok(()) => "the agent closed the connection".to_string(),
            Err(err) => format!("{err:#}"),
        };
        feed.lock().unwrap().set_node(&pod.node, NodeState::Failed(message));
        repaint();
        tokio::time::sleep(Duration::from_secs(3)).await;
        rediscover(&conn, &mut pod).await;
        feed.lock().unwrap().set_node(&pod.node, NodeState::Connecting);
    }
}

async fn stream(
    conn: &Arc<Connection>,
    pod: &AgentPod,
    ips: &[String],
    feed: &Mutex<Feed>,
    ctx: &egui::Context,
) -> Result<()> {
    let repaint = || ctx.request_repaint_after(Duration::from_millis(80));
    let token = URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>());
    // The forward and every open browser connection end with this specific agent stream.
    let mut web = None;
    let pods: Api<Pod> = Api::namespaced(conn.client.clone(), NAMESPACE);
    let mut forwarder = pods.portforward(&pod.name, &[AGENT_PORT]).await?;
    let socket = forwarder
        .take_stream(AGENT_PORT)
        .context("port-forward stream missing")?;
    let (read, mut write) = tokio::io::split(socket);
    let mut command = serde_json::to_string(&Command {
        ips: ips.to_vec(),
        web_token: Some(token.clone()),
        ..Default::default()
    })?;
    command.push('\n');
    write.write_all(command.as_bytes()).await?;
    let mut lines = BufReader::new(read).lines();
    while let Some(line) = lines.next_line().await? {
        let Ok(event) = serde_json::from_str::<Event>(&line) else {
            continue;
        };
        if matches!(event, Event::WebReady) && web.is_none() {
            web = Some(
                Forward::start(
                    conn.clone(),
                    Target::Pod,
                    NAMESPACE.into(),
                    pod.name.clone(),
                    kaleido_observe_proto::WEB_PORT,
                    0,
                    ctx.clone(),
                )
                .await,
            );
        }
        let mut feed = feed.lock().unwrap();
        match event {
            Event::WebReady => {
                let note = match web.as_ref().expect("forward attempted on WebReady") {
                    Ok(forward) => {
                        feed.web.insert(pod.node.clone(), (forward.local_port, token.clone()));
                        format!("Web: 127.0.0.1:{}", forward.local_port)
                    }
                    Err(err) => format!("Web: {err}"),
                };
                feed.notes.insert((pod.node.clone(), "Web".into()), note);
                feed.revision += 1;
            }
            Event::Hello { version, .. } => {
                feed.notes
                    .insert((pod.node.clone(), "Version".into()), format!("Version: {version}"));
                feed.set_node(&pod.node, NodeState::Capturing);
            }
            Event::Http(h) => feed.push(Traffic::Http(*h)),
            Event::Dns(d) => feed.push(Traffic::Dns(*d)),
            Event::Query(q) => feed.push(Traffic::Query(*q)),
            Event::Notice { message } => {
                let topic = message.split(':').next().unwrap_or_default().to_string();
                feed.notes.insert((pod.node.clone(), topic), message);
                feed.revision += 1;
            }
            Event::Lagged { missed } => feed.lagged += missed,
            Event::Error { message } => {
                drop(feed);
                bail!("{message}");
            }
        }
        repaint();
    }
    Ok(())
}

/// A resolver built once the pod, service and ReplicaSet lists have loaded (or after a few seconds,
/// whichever comes first), for a capture that starts right after the page opens.
pub async fn resolver_when_ready(conn: &Connection) -> Resolver {
    let stores: Vec<_> = ["Pod", "Service", "Node", "ReplicaSet.apps"]
        .iter()
        .filter_map(|k| conn.store(k))
        .collect();
    let start = std::time::Instant::now();
    while start.elapsed() < Duration::from_secs(8)
        && stores
            .iter()
            .any(|s| s.read().state == super::store::StoreState::Loading)
    {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Resolver::build(conn)
}

/// What a pcap recording has written so far.
#[derive(Default)]
pub struct RecordingState {
    pub missed: u64,
    pub packets: u64,
    pub bytes: u64,
    pub error: Option<String>,
    file: Option<std::io::BufWriter<std::fs::File>>,
    header_written: bool,
}

/// A pcap file being written from the agents' raw packets. Dropping it stops the recording and
/// closes the file.
pub struct Recording {
    pub path: PathBuf,
    pub state: Arc<Mutex<RecordingState>>,
    tasks: Vec<JoinHandle<()>>,
}

impl Drop for Recording {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
        if let Some(file) = self.state.lock().unwrap().file.as_mut() {
            let _ = file.flush();
        }
    }
}

const PCAP_MAGIC: [u8; 4] = [0xd4, 0xc3, 0xb2, 0xa1];
/// A record longer than this means the stream is out of step.
const MAX_RECORD: usize = 1 << 20;

impl Recording {
    /// Creates the file and starts a session with each agent. Packets from every node go into the
    /// one file, in the order they arrive.
    pub fn start(
        conn: Arc<Connection>,
        pods: Vec<AgentPod>,
        ips: Vec<String>,
        path: PathBuf,
        ctx: egui::Context,
    ) -> Result<Self> {
        let file = std::fs::File::create(&path).with_context(|| format!("creating {}", path.display()))?;
        let state = Arc::new(Mutex::new(RecordingState {
            file: Some(std::io::BufWriter::new(file)),
            ..Default::default()
        }));
        let tasks = pods
            .into_iter()
            .map(|pod| tokio::spawn(record(conn.clone(), pod, ips.clone(), state.clone(), ctx.clone())))
            .collect();
        Ok(Self { path, state, tasks })
    }

    /// A finished-looking recording for demo mode and tests.
    pub fn fixed(path: PathBuf, packets: u64, bytes: u64) -> Self {
        Self {
            path,
            state: Arc::new(Mutex::new(RecordingState {
                packets,
                bytes,
                ..Default::default()
            })),
            tasks: Vec::new(),
        }
    }
}

async fn record(
    conn: Arc<Connection>,
    mut pod: AgentPod,
    ips: Vec<String>,
    state: Arc<Mutex<RecordingState>>,
    ctx: egui::Context,
) {
    loop {
        let result = record_once(&conn, &pod, &ips, &state, &ctx).await;
        let message = match result {
            Ok(()) => "the agent closed the connection".to_string(),
            Err(err) => format!("{}: {err:#}", pod.node),
        };
        state.lock().unwrap().error = Some(message);
        ctx.request_repaint();
        tokio::time::sleep(Duration::from_secs(3)).await;
        rediscover(&conn, &mut pod).await;
    }
}

async fn record_once(
    conn: &Connection,
    pod: &AgentPod,
    ips: &[String],
    state: &Mutex<RecordingState>,
    ctx: &egui::Context,
) -> Result<()> {
    let pods: Api<Pod> = Api::namespaced(conn.client.clone(), NAMESPACE);
    let mut forwarder = pods.portforward(&pod.name, &[AGENT_PORT]).await?;
    let socket = forwarder
        .take_stream(AGENT_PORT)
        .context("port-forward stream missing")?;
    let (read, mut write) = tokio::io::split(socket);
    let mut command = serde_json::to_string(&Command {
        ips: ips.to_vec(),
        pcap: true,
        report_loss: true,
        ..Default::default()
    })?;
    command.push('\n');
    write.write_all(command.as_bytes()).await?;

    receive_recording(read, state, ctx).await
}

async fn receive_recording(
    mut read: impl tokio::io::AsyncRead + Unpin,
    state: &Mutex<RecordingState>,
    ctx: &egui::Context,
) -> Result<()> {
    // The file header, or (if the agent refused) a line of JSON saying why.
    let mut header = [0u8; 24];
    read.read_exact(&mut header[..4]).await?;
    if header[..4] != PCAP_MAGIC {
        let mut rest = Vec::new();
        read.take(4096).read_to_end(&mut rest).await?;
        let mut text = header[..4].to_vec();
        text.extend(rest);
        let message = match serde_json::from_slice::<Event>(&text) {
            Ok(Event::Error { message }) => message,
            _ => String::from_utf8_lossy(&text).trim().to_string(),
        };
        bail!("{message}");
    }
    read.read_exact(&mut header[4..]).await?;
    {
        let mut st = state.lock().unwrap();
        st.error = None;
        if !st.header_written {
            st.header_written = true;
            if let Some(file) = st.file.as_mut() {
                file.write_all(&header)?;
            }
            st.bytes += header.len() as u64;
        }
    }
    let mut record = [0u8; 16];
    let mut data = Vec::new();
    loop {
        read.read_exact(&mut record).await?;
        if let Some(missed) = kaleido_observe_proto::missed_records(&record) {
            let mut st = state.lock().unwrap();
            st.missed = st.missed.saturating_add(missed);
            continue;
        }
        let len = u32::from_le_bytes([record[8], record[9], record[10], record[11]]) as usize;
        if len > MAX_RECORD {
            bail!("the agent sent a damaged recording");
        }
        data.resize(len, 0);
        read.read_exact(&mut data).await?;
        let mut st = state.lock().unwrap();
        if let Some(file) = st.file.as_mut() {
            file.write_all(&record)?;
            file.write_all(&data)?;
        }
        st.packets += 1;
        st.bytes += (record.len() + len) as u64;
        // Flushed in small batches so the file stays usable while the capture runs.
        if st.packets.is_multiple_of(64)
            && let Some(file) = st.file.as_mut()
        {
            file.flush()?;
        }
        drop(st);
        ctx.request_repaint_after(Duration::from_millis(500));
    }
}

/// Names for the addresses in the traffic: pods, services and nodes.
#[derive(Default)]
pub struct Resolver {
    names: HashMap<String, Named>,
    /// The workloads that run as each service account, by namespace and name.
    accounts: HashMap<(String, String), Vec<Group>>,
}

/// What runs behind an address, as the service map draws it: a pod's controller (the Deployment,
/// not the pod), the workload that backs a service, or a node.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Group {
    pub kind: String,
    pub namespace: String,
    pub name: String,
}

impl Group {
    /// A short unique id: `namespace/name`, or just the name for cluster-scoped things.
    pub fn key(&self) -> String {
        if self.namespace.is_empty() {
            self.name.clone()
        } else {
            format!("{}/{}", self.namespace, self.name)
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Named {
    pub kind: &'static str,
    pub namespace: String,
    pub name: String,
    pub group: Group,
    /// Runs behind a mesh sidecar, so calls to it are also seen on its own side.
    pub meshed: bool,
}

/// Whether a pod runs an Istio sidecar.
fn has_sidecar(pod: &kube::api::DynamicObject) -> bool {
    let named = pod.data["spec"]["containers"]
        .as_array()
        .is_some_and(|cs| cs.iter().any(|c| c["name"] == "istio-proxy"));
    named
        || pod
            .metadata
            .annotations
            .as_ref()
            .is_some_and(|a| a.contains_key("sidecar.istio.io/status"))
}

/// The workload a pod belongs to: its Deployment (through its ReplicaSet), StatefulSet, DaemonSet,
/// Job or CronJob, or the pod itself when nothing owns it.
fn pod_group(pod: &kube::api::DynamicObject, replica_set_owner: &HashMap<(String, String), (String, String)>) -> Group {
    let namespace = pod.metadata.namespace.clone().unwrap_or_default();
    let name = pod.metadata.name.clone().unwrap_or_default();
    let (kind, owner) = match util::controlled_by(pod) {
        Some((kind, owner)) if kind == "ReplicaSet" => replica_set_owner
            .get(&(namespace.clone(), owner.clone()))
            .cloned()
            // Without the ReplicaSet at hand, a Deployment's pods are named `<deployment>-<hash>`.
            .unwrap_or_else(|| {
                let base = owner.rsplit_once('-').map_or(owner.as_str(), |(base, _)| base);
                ("Deployment".to_string(), base.to_string())
            }),
        Some(owned) => owned,
        None => ("Pod".to_string(), name),
    };
    Group {
        kind,
        namespace,
        name: owner,
    }
}

impl Resolver {
    /// Builds the table from the cluster's live pods, services and nodes.
    pub fn build(conn: &Connection) -> Self {
        let list = |key: &str| conn.store(key).map(|s| s.list()).unwrap_or_default();
        Self::from_objects(&list("Node"), &list("Service"), &list("Pod"), &list("ReplicaSet.apps"))
    }

    pub fn from_objects(
        nodes: &[Arc<kube::api::DynamicObject>],
        services: &[Arc<kube::api::DynamicObject>],
        pods: &[Arc<kube::api::DynamicObject>],
        replica_sets: &[Arc<kube::api::DynamicObject>],
    ) -> Self {
        let mut names = HashMap::new();
        let mut accounts: HashMap<(String, String), Vec<Group>> = HashMap::new();
        let text = |obj: &kube::api::DynamicObject, path: &[&str]| -> Option<String> {
            let mut v = &obj.data;
            for key in path {
                v = v.get(key)?;
            }
            v.as_str().map(str::to_string)
        };
        let owners: HashMap<(String, String), (String, String)> = replica_sets
            .iter()
            .filter_map(|rs| {
                let owner = util::controlled_by(rs)?;
                Some((
                    (
                        rs.metadata.namespace.clone().unwrap_or_default(),
                        rs.metadata.name.clone().unwrap_or_default(),
                    ),
                    owner,
                ))
            })
            .collect();
        for node in nodes {
            let name = node.metadata.name.clone().unwrap_or_default();
            let addresses = node.data["status"]["addresses"].as_array().cloned().unwrap_or_default();
            for a in addresses {
                if let Some(ip) = a["address"].as_str() {
                    names.entry(ip.to_string()).or_insert(Named {
                        kind: "Node",
                        namespace: String::new(),
                        name: name.clone(),
                        group: Group {
                            kind: "Node".into(),
                            namespace: String::new(),
                            name: name.clone(),
                        },
                        meshed: false,
                    });
                }
            }
        }
        // A pod that has finished keeps its address in its status, though the cluster has given
        // it to another pod since: only pods that still run (or are about to) name an address.
        // Group runnable pods by namespace once so service resolution is O(services + pods_in_ns)
        // instead of scanning every pod in the cluster per service.
        let mut runnable_by_ns: HashMap<&str, Vec<&Arc<kube::api::DynamicObject>>> = HashMap::new();
        for pod in pods {
            if pod.data["spec"]["hostNetwork"].as_bool() == Some(true) {
                continue;
            }
            if matches!(pod.data["status"]["phase"].as_str(), Some("Succeeded" | "Failed")) {
                continue;
            }
            let ns = pod.metadata.namespace.as_deref().unwrap_or("");
            runnable_by_ns.entry(ns).or_default().push(pod);
        }
        for svc in services {
            let namespace = svc.metadata.namespace.clone().unwrap_or_default();
            let name = svc.metadata.name.clone().unwrap_or_default();
            // A service is drawn as the workload behind it, so a call to it lands on that workload.
            let selector = &svc.data["spec"]["selector"];
            let backing = runnable_by_ns
                .get(namespace.as_str())
                .and_then(|list| list.iter().find(|pod| util::selector_matches(selector, pod)))
                .map(|pod| (pod_group(pod, &owners), has_sidecar(pod)));
            let meshed = backing.as_ref().is_some_and(|(_, m)| *m);
            let backing = backing.map(|(g, _)| g);
            let group = backing.unwrap_or(Group {
                kind: "Service".into(),
                namespace: namespace.clone(),
                name: name.clone(),
            });
            let mut ips: Vec<String> = text(svc, &["spec", "clusterIP"]).into_iter().collect();
            ips.extend(
                svc.data["spec"]["clusterIPs"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v.as_str().map(str::to_string)),
            );
            for ip in ips.into_iter().filter(|ip| ip != "None" && !ip.is_empty()) {
                names.insert(
                    ip,
                    Named {
                        kind: "Service",
                        namespace: namespace.clone(),
                        name: name.clone(),
                        group: group.clone(),
                        meshed,
                    },
                );
            }
        }
        for pod in runnable_by_ns.into_values().flatten() {
            let namespace = pod.metadata.namespace.clone().unwrap_or_default();
            let name = pod.metadata.name.clone().unwrap_or_default();
            let group = pod_group(pod, &owners);
            let meshed = has_sidecar(pod);
            // Who a sidecar vouches for is a service account, which names a workload more often than not.
            let account = text(pod, &["spec", "serviceAccountName"]).unwrap_or_else(|| "default".into());
            let owners_of = accounts.entry((namespace.clone(), account)).or_default();
            if !owners_of.contains(&group) {
                owners_of.push(group.clone());
            }
            let mut ips: Vec<String> = text(pod, &["status", "podIP"]).into_iter().collect();
            ips.extend(
                pod.data["status"]["podIPs"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v["ip"].as_str().map(str::to_string)),
            );
            for ip in ips {
                names.insert(
                    ip,
                    Named {
                        kind: "Pod",
                        namespace: namespace.clone(),
                        name: name.clone(),
                        group: group.clone(),
                        meshed,
                    },
                );
            }
        }
        Self { names, accounts }
    }

    pub fn from_pairs(pairs: impl IntoIterator<Item = (String, Named)>) -> Self {
        Self {
            names: pairs.into_iter().collect(),
            accounts: HashMap::new(),
        }
    }

    pub fn get(&self, ip: &str) -> Option<&Named> {
        self.names.get(ip)
    }

    pub fn group(&self, ip: &str) -> Option<&Group> {
        self.names.get(ip).map(|n| &n.group)
    }

    /// The name behind one end of an exchange. Usually its address says; for a call a sidecar
    /// passed to its application, the caller's address is the sidecar's, and the service account
    /// the sidecar verified says who it was (when one workload runs as that account).
    pub fn named_end(&self, t: &Traffic, client: bool) -> Option<Named> {
        let (c, s) = match t {
            Traffic::Http(h) => (&h.client, &h.server),
            Traffic::Dns(d) => (&d.client, &d.server),
            Traffic::Query(q) => (&q.client, &q.server),
        };
        let end = if client { c } else { s };
        if let Some(named) = self.names.get(&end.ip) {
            return Some(named.clone());
        }
        let mesh = t.mesh().filter(|m| client && m.leg == "in")?;
        let (namespace, account) = mesh.peer.as_deref()?.split_once('/')?;
        match self
            .accounts
            .get(&(namespace.to_string(), account.to_string()))?
            .as_slice()
        {
            [group] => Some(Named {
                kind: "Workload",
                namespace: group.namespace.clone(),
                name: group.name.clone(),
                group: group.clone(),
                meshed: true,
            }),
            _ => None,
        }
    }

    /// The addresses that belong to a scope: a workload's pods and the services in front of it,
    /// or one pod and its workload's services. Calls to a workload through a service go to the
    /// service's address as far as the caller's side of the network is concerned, so those count.
    pub fn addresses_of(&self, scope: &Scope) -> Vec<String> {
        let (namespace, name, pod) = match scope {
            Scope::Workload { namespace, name } => (namespace, name, None),
            Scope::Pod { namespace, name } => (namespace, name, Some(name)),
        };
        // A pod's workload is whatever its address resolves to.
        let group_key = match pod {
            None => format!("{namespace}/{name}"),
            Some(pod) => self
                .names
                .values()
                .find(|n| n.kind == "Pod" && n.namespace == *namespace && n.name == *pod)
                .map(|n| n.group.key())
                .unwrap_or_default(),
        };
        let mut ips: Vec<String> = self
            .names
            .iter()
            .filter(|(_, n)| match pod {
                Some(pod) => {
                    (n.kind == "Pod" && n.namespace == *namespace && n.name == *pod)
                        || (n.kind == "Service" && n.group.key() == group_key)
                }
                None => n.group.key() == group_key && n.kind != "Node",
            })
            .map(|(ip, _)| ip.clone())
            .collect();
        ips.sort();
        ips
    }
}

#[cfg(test)]
mod tests {
    use kaleido_observe_proto::Endpoint;

    use super::*;

    // Emulate the Kubernetes port-forward handshake and its two multiplexed channels.
    async fn tunnel(
        api: &tokio::net::TcpListener,
        port: u16,
    ) -> tokio_tungstenite::WebSocketStream<tokio::net::TcpStream> {
        use futures::SinkExt;
        use tokio_tungstenite::tungstenite::{
            Message,
            handshake::server::{Request, Response},
        };

        let (socket, _) = api.accept().await.unwrap();
        #[allow(clippy::result_large_err)]
        let upgrade = |req: &Request, mut res: Response| {
            assert!(req.uri().path().ends_with("/pods/agent-a/portforward"));
            assert!(req.uri().query().unwrap().contains(&format!("ports={port}")));
            res.headers_mut()
                .insert("sec-websocket-protocol", "v4.channel.k8s.io".parse().unwrap());
            Ok(res)
        };
        let mut ws = tokio_tungstenite::accept_hdr_async(socket, upgrade).await.unwrap();
        let [low, high] = port.to_le_bytes();
        for channel in [0, 1] {
            ws.send(Message::binary(vec![channel, low, high])).await.unwrap();
        }
        ws
    }

    #[tokio::test]
    async fn starting_and_resuming_forward_the_web_port_until_pause() {
        tokio::time::timeout(Duration::from_secs(10), exercise_web_forward())
            .await
            .unwrap();
    }

    async fn exercise_web_forward() {
        use futures::{SinkExt, StreamExt};
        use tokio::net::{TcpListener, TcpStream};
        use tokio_tungstenite::tungstenite::Message;
        let api = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ctx = egui::Context::default();
        let mut conn = crate::demo::connection(ctx.clone()).unwrap();
        conn.client = kube::Client::try_from(kube::Config::new(
            format!("http://{}", api.local_addr().unwrap()).parse().unwrap(),
        ))
        .unwrap();
        let conn = Arc::new(conn);
        let pod = AgentPod {
            name: "agent-a".into(),
            node: "a".into(),
        };
        let mut previous = None;
        for _ in 0..2 {
            let capture = Capture::start(conn.clone(), vec![pod.clone()], vec!["10.0.0.1".into()], ctx.clone());
            let mut command = tunnel(&api, AGENT_PORT).await;
            let bytes = command.next().await.unwrap().unwrap().into_data();
            let request: Command = serde_json::from_slice(&bytes[1..]).unwrap();
            assert_eq!(request.ips, ["10.0.0.1"]);
            let key = request.web_token.unwrap();
            assert_ne!(Some(&key), previous.as_ref());
            assert!(capture.feed.lock().unwrap().web_url().is_none());
            command
                .send(Message::binary(format!("\0{}", Event::WebReady.to_line()).into_bytes()))
                .await
                .unwrap();
            let port = loop {
                if let Some((port, token)) = capture.feed.lock().unwrap().web.get("a") {
                    assert_eq!(token, &key);
                    break *port;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            };
            let mut browser = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            browser.write_all(b"GET / HTTP/1.1\r\n\r\n").await.unwrap();
            let mut web = tunnel(&api, kaleido_observe_proto::WEB_PORT).await;
            let data = web.next().await.unwrap().unwrap().into_data();
            assert!(data[1..].starts_with(b"GET /"));
            web.send(Message::binary(b"\0OK".to_vec())).await.unwrap();
            let mut buf = [0; 2];
            browser.read_exact(&mut buf).await.unwrap();
            assert_eq!(&buf, b"OK");
            drop(capture);
            assert_eq!(browser.read(&mut buf).await.unwrap(), 0);
            assert!(TcpStream::connect(("127.0.0.1", port)).await.is_err());
            previous = Some(key);
        }
    }

    #[test]
    fn web_link_tracks_connected_nodes_and_expires_on_pause() {
        let mut feed = Feed::default();
        assert!(feed.web_url().is_none());
        feed.web.insert("a".into(), (32100, "first".into()));
        feed.web.insert("b".into(), (32101, "second".into()));
        assert_eq!(
            feed.web_url().unwrap(),
            "http://127.0.0.1:32100/#32100.first,32101.second"
        );
        feed.set_node("a", NodeState::Failed("offline".into()));
        assert_eq!(feed.web_url().unwrap(), "http://127.0.0.1:32101/#32101.second");
        let capture = Capture::fixed(feed);
        let paused = capture.feed.clone();
        drop(capture);
        assert!(paused.lock().unwrap().web_url().is_none());
    }

    fn opts(redact: bool) -> InstallOptions {
        InstallOptions {
            image: "ghcr.io/x/kaleido-agent:0.1.0".into(),
            redact,
            tls: false,
            mesh: false,
        }
    }

    fn installed(desired: i32, ready: i32) -> Status {
        Status {
            installed: true,
            desired,
            ready,
            ..Status::absent()
        }
    }

    #[tokio::test]
    async fn loss_markers_never_reach_the_pcap_file() {
        let mut wire = vec![0; 24];
        wire[..4].copy_from_slice(&PCAP_MAGIC);
        wire.extend(kaleido_observe_proto::loss_marker(17));
        let mut record = [0; 16];
        record[8] = 1;
        record[12] = 1;
        wire.extend(record);
        wire.push(42);
        let state = Mutex::new(RecordingState::default());
        let err = receive_recording(wire.as_slice(), &state, &egui::Context::default())
            .await
            .unwrap_err();
        assert_eq!(
            err.downcast_ref::<std::io::Error>().unwrap().kind(),
            std::io::ErrorKind::UnexpectedEof
        );
        let st = state.lock().unwrap();
        assert_eq!((st.missed, st.packets, st.bytes), (17, 1, 41));
    }

    #[test]
    fn upgrade_only_changes_the_managed_image() {
        let opts = InstallOptions {
            image: "repo:old".into(),
            redact: true,
            tls: true,
            mesh: true,
        };
        let mut set: DaemonSet = serde_json::from_value(daemonset_manifest(&opts)).unwrap();
        set.metadata.resource_version = Some("42".into());
        let patch = image_patch(&set, "repo:old", "repo:new").unwrap();
        assert_eq!(patch["metadata"]["resourceVersion"], "42");
        assert_eq!(
            patch["spec"]["template"]["spec"]["containers"],
            json!([{"name":"agent","image":"repo:new"}])
        );
        assert!(image_patch(&set, "repo:stale", "repo:new").is_err());
        set.metadata.labels = None;
        assert!(image_patch(&set, "repo:old", "repo:new").is_err());
    }

    #[test]
    fn one_ready_agent_per_node_during_rollout() {
        let agent = |name: &str, ready| AgentInfo {
            pod: AgentPod {
                name: name.into(),
                node: "node".into(),
            },
            image: String::new(),
            ready,
        };
        let pods = ready_agents(vec![agent("old", false), agent("new", true), agent("duplicate", true)]);
        assert_eq!(pods.len(), 1);
        assert_eq!(pods[0].name, "new");
    }

    #[test]
    fn a_fresh_daemonset_is_still_rolling_out() {
        // Right after the install the DaemonSet reports 0 of 0 until its controller has counted
        // the nodes. That must keep being checked, or the page never learns the agents came up.
        assert!(installed(0, 0).rolling_out());
        assert!(!installed(0, 0).settled());
        assert!(installed(3, 1).rolling_out());
        assert!(installed(3, 3).settled());
        assert!(!installed(3, 3).rolling_out());
        // Nothing to poll when there is no agent installed.
        assert!(!Status::absent().rolling_out());
    }

    #[test]
    fn the_namespace_is_labelled_so_only_ours_is_removed() {
        let ns: Namespace = serde_json::from_value(namespace_manifest()).unwrap();
        assert!(is_ours(&ns));
        assert!(!is_ours(&Namespace::default()));
    }

    #[test]
    fn the_daemonset_is_a_valid_object_with_least_privilege() {
        let value = daemonset_manifest(&opts(true));
        let set: DaemonSet = serde_json::from_value(value.clone()).expect("a valid DaemonSet");
        let pod = set.spec.template.spec.unwrap();
        assert_eq!(pod.host_network, Some(true));
        let c = &pod.containers[0];
        assert_eq!(c.image.as_deref(), Some("ghcr.io/x/kaleido-agent:0.1.0"));
        let sc = c.security_context.as_ref().unwrap();
        let caps = sc.capabilities.as_ref().unwrap();
        assert_eq!(caps.add, Some(vec!["NET_RAW".to_string()]));
        assert_eq!(caps.drop, Some(vec!["ALL".to_string()]));
        assert_eq!(sc.privileged, None);
        assert_eq!(sc.read_only_root_filesystem, Some(true));
        // Tolerates every taint so each node gets an agent.
        assert_eq!(pod.tolerations.unwrap()[0].operator.as_deref(), Some("Exists"));
        assert_eq!(value["spec"]["selector"]["matchLabels"][APP_LABEL.0], APP_LABEL.1);
    }

    #[test]
    fn tls_mode_adds_exactly_the_privileges_it_needs() {
        let plain = daemonset_manifest(&opts(true));
        let pod = &plain["spec"]["template"]["spec"];
        assert!(
            pod["hostPID"].is_null(),
            "the default install doesn't see other processes"
        );
        let caps = &pod["containers"][0]["securityContext"]["capabilities"]["add"];
        assert_eq!(caps, &json!(["NET_RAW"]));

        let mut with = opts(true);
        with.tls = true;
        let value = daemonset_manifest(&with);
        let set: DaemonSet = serde_json::from_value(value.clone()).expect("a valid DaemonSet");
        let pod = set.spec.template.spec.unwrap();
        assert_eq!(pod.host_pid, Some(true));
        let c = &pod.containers[0];
        let sc = c.security_context.as_ref().unwrap();
        let add = sc.capabilities.as_ref().unwrap().add.clone().unwrap();
        for cap in ["NET_RAW", "BPF", "PERFMON", "SYS_PTRACE", "SYS_ADMIN"] {
            assert!(add.iter().any(|c| c == cap), "{cap} is needed");
        }
        // Still not a privileged container, and still read-only.
        assert_eq!(sc.privileged, None);
        assert_eq!(sc.read_only_root_filesystem, Some(true));
        let env = c.env.as_ref().unwrap();
        assert!(
            env.iter()
                .any(|e| e.name == "KALEIDO_TLS" && e.value.as_deref() == Some("true"))
        );
        assert!(env.iter().any(|e| e.name == "KALEIDO_REDACT"));
    }

    #[test]
    fn redaction_is_passed_to_the_agent() {
        for (redact, expect) in [(true, "true"), (false, "false")] {
            let v = daemonset_manifest(&opts(redact));
            let env = v["spec"]["template"]["spec"]["containers"][0]["env"]
                .as_array()
                .unwrap();
            let var = env.iter().find(|e| e["name"] == "KALEIDO_REDACT").unwrap();
            assert_eq!(var["value"], expect);
        }
    }

    fn http(id: u64) -> Traffic {
        Traffic::Http(HttpExchange {
            id,
            node: "n".into(),
            time_ms: id,
            latency_us: 0,
            client: Endpoint {
                ip: "1.1.1.1".into(),
                port: 1,
            },
            server: Endpoint {
                ip: "2.2.2.2".into(),
                port: 80,
            },
            method: "GET".into(),
            path: "/".into(),
            version: "HTTP/1.1".into(),
            request_headers: vec![],
            request_body: Default::default(),
            status: 200,
            reason: "OK".into(),
            response_headers: vec![],
            response_body: Default::default(),
            grpc_status: None,
            tls: false,
            mesh: None,
        })
    }

    #[test]
    fn the_feed_drops_an_exchange_seen_from_two_nodes() {
        let mut feed = Feed::default();
        feed.push(http(1));
        feed.push(http(1));
        feed.push(http(2));
        assert_eq!(feed.rows.len(), 2);
        assert_eq!(feed.total, 2);
    }

    #[test]
    fn the_feed_keeps_only_the_newest_rows() {
        let mut feed = Feed::default();
        for id in 0..(MAX_ROWS as u64 + 10) {
            feed.push(http(id));
        }
        assert_eq!(feed.rows.len(), MAX_ROWS);
        assert_eq!(feed.rows.front().unwrap().id(), 10);
        // An id that aged out can be seen again.
        feed.push(http(0));
        assert_eq!(feed.rows.back().unwrap().id(), 0);
    }

    #[test]
    fn clearing_forgets_ids_so_a_resumed_capture_shows_them_again() {
        let mut feed = Feed::default();
        feed.push(http(1));
        feed.clear();
        feed.push(http(1));
        assert_eq!(feed.rows.len(), 1);
    }

    fn object(value: serde_json::Value) -> Arc<kube::api::DynamicObject> {
        Arc::new(serde_json::from_value(value).unwrap())
    }

    fn pod(name: &str, ip: &str, owner: serde_json::Value) -> Arc<kube::api::DynamicObject> {
        object(json!({
            "apiVersion": "v1", "kind": "Pod",
            "metadata": {"name": name, "namespace": "shop", "labels": {"app": "cart"}, "ownerReferences": [owner]},
            "status": {"podIP": ip},
        }))
    }

    #[test]
    fn pods_and_services_resolve_to_the_workload_behind_them() {
        let owner =
            json!({"kind": "ReplicaSet", "name": "cart-7d9f", "controller": true, "apiVersion": "apps/v1", "uid": "u"});
        let rs = object(json!({
            "apiVersion": "apps/v1", "kind": "ReplicaSet",
            "metadata": {"name": "cart-7d9f", "namespace": "shop", "ownerReferences": [
                {"kind": "Deployment", "name": "cart", "controller": true, "apiVersion": "apps/v1", "uid": "d"}]},
        }));
        let svc = object(json!({
            "apiVersion": "v1", "kind": "Service",
            "metadata": {"name": "cart-svc", "namespace": "shop"},
            "spec": {"clusterIP": "10.96.0.9", "selector": {"app": "cart"}},
        }));
        let lonely = object(json!({
            "apiVersion": "v1", "kind": "Service",
            "metadata": {"name": "external", "namespace": "shop"},
            "spec": {"clusterIP": "10.96.0.50"},
        }));
        let node = object(json!({
            "apiVersion": "v1", "kind": "Node", "metadata": {"name": "n1"},
            "status": {"addresses": [{"type": "InternalIP", "address": "192.168.1.5"}]},
        }));
        let r = Resolver::from_objects(
            &[node],
            &[svc, lonely],
            &[pod("cart-7d9f-abc", "10.0.0.7", owner)],
            &[rs],
        );
        let key = |ip: &str| r.group(ip).map(Group::key);
        assert_eq!(key("10.0.0.7").as_deref(), Some("shop/cart"));
        // The service and its pod are the same box on the map.
        assert_eq!(key("10.96.0.9").as_deref(), Some("shop/cart"));
        assert_eq!(r.get("10.96.0.9").unwrap().kind, "Service");
        // A service with nothing behind it stands for itself; a node is cluster-scoped.
        assert_eq!(key("10.96.0.50").as_deref(), Some("shop/external"));
        assert_eq!(key("192.168.1.5").as_deref(), Some("n1"));
        assert_eq!(key("8.8.8.8"), None);
    }

    #[test]
    fn a_replica_set_that_is_gone_is_named_by_stripping_its_hash() {
        let owner =
            json!({"kind": "ReplicaSet", "name": "cart-7d9f", "controller": true, "apiVersion": "apps/v1", "uid": "u"});
        let r = Resolver::from_objects(&[], &[], &[pod("cart-7d9f-abc", "10.0.0.7", owner)], &[]);
        assert_eq!(r.group("10.0.0.7").unwrap().key(), "shop/cart");
        assert_eq!(r.group("10.0.0.7").unwrap().kind, "Deployment");
    }

    #[test]
    fn a_finished_pod_does_not_name_the_address_it_left_behind() {
        let job = json!({"kind": "Job", "name": "backup", "controller": true, "apiVersion": "batch/v1", "uid": "j"});
        let rs =
            json!({"kind": "ReplicaSet", "name": "cart-7d9f", "controller": true, "apiVersion": "apps/v1", "uid": "u"});
        // The Job's pod finished and the address went to a pod of cart. `zz-` sorts last, which is
        // the order the pods are read in.
        let mut done = pod("zz-backup-1", "10.0.0.7", job);
        Arc::get_mut(&mut done).unwrap().data["status"]["phase"] = json!("Succeeded");
        let r = Resolver::from_objects(&[], &[], &[pod("cart-7d9f-abc", "10.0.0.7", rs), done], &[]);
        assert_eq!(r.get("10.0.0.7").unwrap().name, "cart-7d9f-abc");
        assert_eq!(r.group("10.0.0.7").unwrap().key(), "shop/cart");
    }

    #[test]
    fn pods_on_the_host_network_are_left_to_their_node() {
        let owner =
            json!({"kind": "DaemonSet", "name": "agent", "controller": true, "apiVersion": "apps/v1", "uid": "u"});
        let mut host = pod("agent-x", "192.168.1.5", owner);
        Arc::get_mut(&mut host).unwrap().data["spec"] = json!({"hostNetwork": true});
        let node = object(json!({
            "apiVersion": "v1", "kind": "Node", "metadata": {"name": "n1"},
            "status": {"addresses": [{"type": "InternalIP", "address": "192.168.1.5"}]},
        }));
        let r = Resolver::from_objects(&[node], &[], &[host], &[]);
        assert_eq!(r.group("192.168.1.5").unwrap().key(), "n1");
    }

    #[test]
    fn a_scope_covers_its_pods_and_the_services_in_front_of_them() {
        let owner =
            json!({"kind": "ReplicaSet", "name": "cart-7d9f", "controller": true, "apiVersion": "apps/v1", "uid": "u"});
        let svc = object(json!({
            "apiVersion": "v1", "kind": "Service",
            "metadata": {"name": "cart-svc", "namespace": "shop"},
            "spec": {"clusterIP": "10.96.0.9", "selector": {"app": "cart"}},
        }));
        let other = pod(
            "other-1",
            "10.0.0.99",
            json!({"kind": "ReplicaSet", "name": "other-abc", "controller": true, "apiVersion": "apps/v1", "uid": "o"}),
        );
        let pods = [
            pod("cart-7d9f-aaa", "10.0.0.7", owner.clone()),
            pod("cart-7d9f-bbb", "10.0.0.8", owner),
            other,
        ];
        let r = Resolver::from_objects(&[], &[svc], &pods, &[]);
        let workload = Scope::Workload {
            namespace: "shop".into(),
            name: "cart".into(),
        };
        assert_eq!(r.addresses_of(&workload), vec!["10.0.0.7", "10.0.0.8", "10.96.0.9"]);
        let one = Scope::Pod {
            namespace: "shop".into(),
            name: "cart-7d9f-bbb".into(),
        };
        assert_eq!(r.addresses_of(&one), vec!["10.0.0.8", "10.96.0.9"]);
        let nothing = Scope::Pod {
            namespace: "shop".into(),
            name: "gone".into(),
        };
        assert!(r.addresses_of(&nothing).is_empty());
        assert_eq!(workload.label(), "shop/cart");
        assert_eq!(one.label(), "pod shop/cart-7d9f-bbb");
    }

    fn meshed_pod(name: &str, ip: &str, account: &str, owner: &str) -> Arc<kube::api::DynamicObject> {
        object(json!({
            "apiVersion": "v1", "kind": "Pod",
            "metadata": {
                "name": name, "namespace": "shop",
                "ownerReferences": [{"kind": "StatefulSet", "name": owner, "controller": true, "apiVersion": "apps/v1", "uid": "u"}],
            },
            "spec": {"serviceAccountName": account, "containers": [{"name": "app"}, {"name": "istio-proxy"}]},
            "status": {"podIP": ip},
        }))
    }

    fn call_in(peer: &str) -> Traffic {
        let mut t = http(7);
        if let Traffic::Http(h) = &mut t {
            h.client.ip = "127.0.0.6".into();
            h.mesh = Some(kaleido_observe_proto::Mesh {
                leg: "in".into(),
                peer: Some(peer.into()),
            });
        }
        t
    }

    #[test]
    fn a_call_through_a_sidecar_is_named_by_the_service_account_it_came_from() {
        let pods = [
            meshed_pod("storefront-0", "10.0.0.5", "storefront", "storefront"),
            meshed_pod("api-0", "10.0.0.6", "api", "api"),
        ];
        let r = Resolver::from_objects(&[], &[], &pods, &[]);
        let who = r.named_end(&call_in("shop/storefront"), true).unwrap();
        assert_eq!(
            (who.group.key().as_str(), who.group.kind.as_str()),
            ("shop/storefront", "StatefulSet")
        );
        // Unknown accounts, and the server end, say nothing new.
        assert!(r.named_end(&call_in("shop/nobody"), true).is_none());
        assert!(r.named_end(&call_in("shop/storefront"), false).is_none());
        // Sidecar detection comes from the pod's containers.
        assert!(r.get("10.0.0.5").unwrap().meshed);
    }

    #[test]
    fn two_workloads_sharing_an_account_cannot_be_told_apart() {
        let pods = [
            meshed_pod("a-0", "10.0.0.5", "default", "a"),
            meshed_pod("b-0", "10.0.0.6", "default", "b"),
        ];
        let r = Resolver::from_objects(&[], &[], &pods, &[]);
        assert!(r.named_end(&call_in("shop/default"), true).is_none());
    }

    #[test]
    fn the_resolver_names_addresses() {
        let r = Resolver::from_pairs([(
            "10.0.0.1".to_string(),
            Named {
                kind: "Pod",
                namespace: "default".into(),
                name: "web".into(),
                group: Group {
                    kind: "Deployment".into(),
                    namespace: "default".into(),
                    name: "web".into(),
                },
                meshed: false,
            },
        )]);
        assert_eq!(r.get("10.0.0.1").unwrap().name, "web");
        assert!(r.get("10.0.0.2").is_none());
    }
}
