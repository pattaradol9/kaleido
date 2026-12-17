//! A connected cluster: API client, discovered resource kinds, live stores and metrics.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use anyhow::{Context as _, Result};
use eframe::egui;
use futures::StreamExt;
use kube::api::{ApiResource, DynamicObject, ListParams};
use kube::config::{KubeConfigOptions, Kubeconfig};
use kube::discovery::{ApiCapabilities, ApiGroup, Discovery, Scope};
use kube::{Api, Client, Config};
use tokio::task::JoinHandle;

use super::store::Store;
use super::util;
use crate::catalog::ClusterEntry;

/// `Kind` for the core group, `Kind.group` otherwise — e.g. `Pod`, `Deployment.apps`.
pub fn kind_key(group: &str, kind: &str) -> String {
    if group.is_empty() {
        kind.to_string()
    } else {
        format!("{kind}.{group}")
    }
}

#[derive(Debug, Clone)]
pub struct ResourceInfo {
    pub resource: ApiResource,
    pub namespaced: bool,
    pub verbs: Vec<String>,
}

impl ResourceInfo {
    pub fn key(&self) -> String {
        kind_key(&self.resource.group, &self.resource.kind)
    }

    pub fn can(&self, verb: &str) -> bool {
        self.verbs.iter().any(|v| v == verb)
    }
}

/// CPU in millicores and memory in bytes, as reported by metrics-server.
#[derive(Debug, Clone, Copy, Default)]
pub struct Usage {
    pub cpu: f64,
    pub memory: f64,
}

/// A `PodMetrics` object's usage, summed over its containers.
pub fn pod_usage(pm: &DynamicObject) -> Usage {
    util::arr_at(pm, "/containers")
        .iter()
        .fold(Usage::default(), |acc, c| Usage {
            cpu: acc.cpu + util::cpu_millis(util::vstr(c, "/usage/cpu")),
            memory: acc.memory + util::bytes(util::vstr(c, "/usage/memory")),
        })
}

/// A `NodeMetrics` object's usage.
pub fn node_usage(nm: &DynamicObject) -> Usage {
    Usage {
        cpu: util::cpu_millis(util::str_at(nm, "/usage/cpu")),
        memory: util::bytes(util::str_at(nm, "/usage/memory")),
    }
}

/// Samples of cluster-wide usage kept for the overview graphs.
pub const METRICS_HISTORY: usize = 120;

/// Every how many polls the figures of all pods are fetched along with the nodes'.
const POD_METRICS_EVERY: u64 = 4;

/// How often metrics-server is asked for fresh figures.
pub const METRICS_INTERVAL: Duration = Duration::from_secs(15);

/// How long reading the served kinds may take before connecting gives up. The client sets no
/// read timeout of its own, so without this a stalled server would leave "Connecting…" forever.
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(60);

/// How long one API group may take to answer discovery before it is left out. kube's client
/// retries a 503 with a backoff that adds up to minutes, and a 503 is exactly what an aggregated
/// API with no backend returns; a passing hiccup still gets several retries within this time.
const GROUP_TIMEOUT: Duration = Duration::from_secs(15);

/// How long one metrics-server poll may take, for the same reason: an unavailable metrics API
/// answers 503, which the client would otherwise retry for minutes before the overview can say so.
const METRICS_TIMEOUT: Duration = Duration::from_secs(20);

/// Keep the server's preferred version when available. Some kinds (e.g. Istio's
/// EnvoyFilter) only exist in other versions, which kube orders by stability.
fn served_resources(group: &ApiGroup) -> Vec<(ApiResource, ApiCapabilities)> {
    let preferred = group.preferred_version_or_latest();
    let mut resources = group.versioned_resources(preferred);
    for version in group.versions().filter(|&v| v != preferred) {
        for (resource, caps) in group.versioned_resources(version) {
            if !resources.iter().any(|(known, _)| known.kind == resource.kind) {
                resources.push((resource, caps));
            }
        }
    }
    resources
}

/// Discover every served kind once.
///
/// Aggregated discovery answers in two requests. Servers without it are asked group by group, and
/// a group that fails is left out with a warning, as kubectl does: an aggregated API whose backend
/// is down (metrics-server not running, an adapter that was uninstalled) is common, and must not
/// keep the whole cluster from opening.
async fn discover(client: &Client, group_timeout: Duration) -> Result<Vec<(ApiResource, ApiCapabilities)>> {
    if let Ok(discovery) = Discovery::new(client.clone()).run_aggregated().await {
        return Ok(discovery.groups().flat_map(served_resources).collect());
    }
    let listed = client.list_api_groups().await.context("API discovery")?;
    let names = std::iter::once(ApiGroup::CORE_GROUP.to_string()).chain(listed.groups.into_iter().map(|g| g.name));
    let results: Vec<(String, Result<ApiGroup>)> = futures::stream::iter(names)
        .map(|name| async move {
            let result = match tokio::time::timeout(group_timeout, kube::discovery::group(client, &name)).await {
                Ok(result) => result.map_err(anyhow::Error::from),
                Err(_) => Err(anyhow::anyhow!("no answer in {} s", group_timeout.as_secs())),
            };
            (name, result)
        })
        .buffer_unordered(8)
        .collect()
        .await;
    let mut kinds = Vec::new();
    for (name, result) in results {
        match result {
            Ok(group) => kinds.extend(served_resources(&group)),
            // Without the core group there are no pods, services or namespaces to show.
            Err(err) if name == ApiGroup::CORE_GROUP => return Err(err).context("API discovery of the core group"),
            Err(err) => tracing::warn!("API group {name} is unavailable, so its kinds are left out: {err:#}"),
        }
    }
    Ok(kinds)
}

/// Discovered kinds keyed by [`kind_key`].
pub type Kinds = BTreeMap<String, ResourceInfo>;

fn kinds_by_key(kinds: Vec<(ApiResource, ApiCapabilities)>) -> Kinds {
    kinds
        .into_iter()
        .map(|(resource, caps)| {
            let info = ResourceInfo {
                namespaced: caps.scope == Scope::Namespaced,
                verbs: caps.operations,
                resource,
            };
            (info.key(), info)
        })
        .collect()
}

/// Whether two discoveries serve a kind the same way, so a store watching it can stay.
fn same_kind(a: &ResourceInfo, b: &ResourceInfo) -> bool {
    a.resource.api_version == b.resource.api_version && a.resource.plural == b.resource.plural
}

/// How long the CRDs must stay unchanged before the kinds are read again: an install such as
/// Istio's creates dozens at once, and each becomes established a moment after it is created.
const KINDS_SETTLE: Duration = Duration::from_secs(2);
/// When the kinds are read a second time after a change, for an API server whose discovery
/// lags behind a CRD it has just established.
const KINDS_RECHECK: Duration = Duration::from_secs(5);

/// Reads the served kinds again whenever a CRD is added, changed or removed, so kinds installed
/// while connected (such as Istio's) appear without connecting again.
async fn follow_kinds(
    client: Client,
    resources: Arc<RwLock<Arc<Kinds>>>,
    stores: Arc<Mutex<HashMap<String, Arc<Store>>>>,
    ctx: egui::Context,
) {
    use kube::core::PartialObjectMeta;
    use kube::runtime::{WatchStreamExt as _, watcher};
    let Some(crd) = resources.read().unwrap().get(crate::k8s::kinds::CRD_KEY).cloned() else {
        return;
    };
    // Metadata only: CRD schemas are large, and a change shows in the resource version.
    let api: Api<PartialObjectMeta<DynamicObject>> = Api::all_with(client.clone(), &crd.resource);
    let mut events = watcher(api, watcher::Config::default()).default_backoff().boxed();
    let mut listed = false;
    while let Some(event) = events.next().await {
        match event {
            Ok(watcher::Event::Init | watcher::Event::InitApply(_)) | Err(_) => continue,
            // The first list is what discovery at connect already saw. A relist after the watch
            // broke may hold changes made meanwhile, so later ones count.
            Ok(watcher::Event::InitDone) if !listed => {
                listed = true;
                continue;
            }
            Ok(_) => {}
        }
        for wait in [KINDS_SETTLE, KINDS_RECHECK] {
            // More changes within `wait` join this one.
            while let Ok(next) = tokio::time::timeout(wait, events.next()).await {
                if next.is_none() {
                    return;
                }
            }
            match tokio::time::timeout(DISCOVERY_TIMEOUT, discover(&client, GROUP_TIMEOUT)).await {
                Ok(Ok(kinds)) => {
                    if replace_kinds(&resources, &stores, kinds_by_key(kinds)) {
                        ctx.request_repaint();
                    }
                }
                Ok(Err(err)) => tracing::warn!("reading the cluster's kinds again failed: {err:#}"),
                Err(_) => tracing::warn!("reading the cluster's kinds again timed out"),
            }
        }
    }
}

/// Swaps in a new discovery, and drops the stores of kinds that went away or moved, so a later
/// look starts a fresh watch. Returns whether anything changed.
fn replace_kinds(resources: &RwLock<Arc<Kinds>>, stores: &Mutex<HashMap<String, Arc<Store>>>, kinds: Kinds) -> bool {
    let old = resources.read().unwrap().clone();
    let unchanged = old.len() == kinds.len()
        && kinds
            .iter()
            .all(|(key, info)| old.get(key).is_some_and(|was| same_kind(was, info)));
    if unchanged {
        return false;
    }
    let added = kinds.keys().filter(|key| !old.contains_key(*key)).count();
    let removed = old.keys().filter(|key| !kinds.contains_key(*key)).count();
    tracing::info!(added, removed, "the cluster's kinds changed");
    stores
        .lock()
        .unwrap()
        .retain(|key, _| match (old.get(key), kinds.get(key)) {
            (Some(was), Some(now)) => same_kind(was, now),
            _ => false,
        });
    *resources.write().unwrap() = Arc::new(kinds);
    true
}

/// Whether metrics-server answered this round of polling. `pods` is `None` on the rounds that
/// leave the pod list out (see [`POD_METRICS_EVERY`]): such a round is judged by the nodes alone,
/// or a metrics-server that is down would count as up on three rounds of four.
fn metrics_answered(pods: Option<bool>, nodes: bool) -> bool {
    pods == Some(true) || nodes
}

#[derive(Default)]
pub struct Metrics {
    /// Usage summed over all nodes at each poll, oldest first, one every [`METRICS_INTERVAL`].
    pub history: VecDeque<Usage>,
    pub available: Option<bool>,
    pub pods: HashMap<(String, String), Usage>,
    pub nodes: HashMap<String, Usage>,
    pub updated: Option<jiff::Timestamp>,
    /// Bumped on every poll, so views can tell when their figures are out of date.
    pub revision: u64,
}

pub struct Connection {
    pub entry: ClusterEntry,
    pub client: Client,
    pub server_version: String,
    /// Discovered kinds, read again whenever the cluster's CRDs change; see [`follow_kinds`].
    resources: Arc<RwLock<Arc<Kinds>>>,
    pub default_namespace: String,
    pub schemas: super::schema::Cache,
    stores: Arc<Mutex<HashMap<String, Arc<Store>>>>,
    /// See [`Connection::crd_index`].
    crd_index: std::sync::OnceLock<Arc<Store>>,
    pub metrics: Arc<RwLock<Metrics>>,
    metrics_task: Mutex<Option<JoinHandle<()>>>,
    /// Whether the API server still answers; see [`Link`].
    pub link: Arc<RwLock<Link>>,
    link_task: Option<JoinHandle<()>>,
    kinds_task: Option<JoinHandle<()>>,
    /// Built by [`Connection::offline`]: nothing may reach the network.
    offline: bool,
    ctx: egui::Context,
}

impl Drop for Connection {
    fn drop(&mut self) {
        if let Some(task) = self.metrics_task.lock().unwrap().take() {
            task.abort();
        }
        for task in [&self.link_task, &self.kinds_task].into_iter().flatten() {
            task.abort();
        }
    }
}

/// Whether the API server still answers, checked in the background for as long as the
/// connection is open.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Link {
    #[default]
    Up,
    /// The last check failed; retry `attempt` of [`LINK_RETRIES`] is waiting.
    Retrying { attempt: u32, error: String },
    /// Every retry failed. The connection is gone and has to be made again.
    Lost(String),
}

/// How often the API server is checked while it answers.
const LINK_INTERVAL: Duration = Duration::from_secs(10);
/// How long one check may take.
const LINK_TIMEOUT: Duration = Duration::from_secs(10);
/// Failed checks retried, 2, 4 then 8 seconds apart, before the connection counts as lost.
pub const LINK_RETRIES: u32 = 3;

/// Checks the API server until it stops answering through every retry.
async fn watch_link(client: Client, link: Arc<RwLock<Link>>, ctx: egui::Context) {
    let mut failures = 0u32;
    loop {
        let wait = match failures {
            0 => LINK_INTERVAL,
            n => Duration::from_secs(1 << n),
        };
        tokio::time::sleep(wait).await;
        let error = match tokio::time::timeout(LINK_TIMEOUT, client.apiserver_version()).await {
            Ok(Ok(_)) => None,
            Ok(Err(err)) => Some(format!("reaching the API server: {:#}", anyhow::Error::from(err))),
            Err(_) => Some("timed out reaching the API server".to_string()),
        };
        let next = match error {
            None => {
                failures = 0;
                Link::Up
            }
            Some(error) if failures >= LINK_RETRIES => Link::Lost(error),
            Some(error) => {
                failures += 1;
                Link::Retrying {
                    attempt: failures,
                    error,
                }
            }
        };
        let lost = matches!(next, Link::Lost(_));
        if *link.read().unwrap() != next {
            if lost {
                tracing::warn!(state = ?next, "lost the connection to the API server");
            }
            *link.write().unwrap() = next;
            ctx.request_repaint();
        }
        if lost {
            return;
        }
    }
}

impl Connection {
    /// A bare client for one-shot API calls, without a full connection's discovery and watchers.
    pub async fn bare_client(entry: &ClusterEntry) -> Result<Client> {
        Ok(Client::try_from(Self::kube_config(entry).await?)?)
    }

    async fn kube_config(entry: &ClusterEntry) -> Result<Config> {
        let kubeconfig = Kubeconfig::read_from(&entry.kubeconfig)
            .with_context(|| format!("reading {}", entry.kubeconfig.display()))?;
        let options = KubeConfigOptions {
            context: Some(entry.context.clone()),
            ..Default::default()
        };
        Config::from_custom_kubeconfig(kubeconfig, &options)
            .await
            .with_context(|| format!("loading context `{}`", entry.context))
    }

    pub async fn connect(entry: ClusterEntry, ctx: egui::Context) -> Result<Self> {
        let config = Self::kube_config(&entry).await?;
        let default_namespace = config.default_namespace.clone();
        let client = Client::try_from(config)?;

        let version = tokio::time::timeout(Duration::from_secs(20), client.apiserver_version())
            .await
            .context("timed out reaching the API server")?
            .context("reaching the API server")?;

        let kinds = tokio::time::timeout(DISCOVERY_TIMEOUT, discover(&client, GROUP_TIMEOUT))
            .await
            .context("timed out reading which kinds the API server serves")??;
        let resources = Arc::new(RwLock::new(Arc::new(kinds_by_key(kinds))));
        let stores = Arc::new(Mutex::new(HashMap::new()));

        let link = Arc::new(RwLock::new(Link::Up));
        let link_task = tokio::spawn(watch_link(client.clone(), link.clone(), ctx.clone()));
        let kinds_task = tokio::spawn(follow_kinds(
            client.clone(),
            resources.clone(),
            stores.clone(),
            ctx.clone(),
        ));
        Ok(Self {
            entry,
            client,
            server_version: version.git_version,
            resources,
            default_namespace,
            schemas: Default::default(),
            stores,
            crd_index: Default::default(),
            metrics: Arc::new(RwLock::new(Metrics::default())),
            metrics_task: Mutex::new(None),
            link,
            link_task: Some(link_task),
            kinds_task: Some(kinds_task),
            offline: false,
            ctx,
        })
    }

    /// A connection that never reaches a server: every kind in `resources` gets a fixed store
    /// with its objects from `objects`. For demo mode and UI tests.
    pub fn offline(
        entry: ClusterEntry,
        server_version: &str,
        resources: BTreeMap<String, ResourceInfo>,
        mut objects: HashMap<String, Vec<DynamicObject>>,
        metrics: Metrics,
        ctx: egui::Context,
    ) -> Result<Self> {
        // The client is never used: all stores exist up front, so none starts a watch.
        let client = Client::try_from(Config::new("http://127.0.0.1:9".parse()?))?;
        let stores = resources
            .keys()
            .map(|key| {
                (
                    key.clone(),
                    Arc::new(Store::fixed(objects.remove(key).unwrap_or_default())),
                )
            })
            .collect();
        Ok(Self {
            entry,
            client,
            server_version: server_version.to_string(),
            resources: Arc::new(RwLock::new(Arc::new(resources))),
            default_namespace: "default".into(),
            schemas: Default::default(),
            stores: Arc::new(Mutex::new(stores)),
            crd_index: Default::default(),
            metrics: Arc::new(RwLock::new(metrics)),
            metrics_task: Mutex::new(None),
            link: Default::default(),
            link_task: None,
            kinds_task: None,
            offline: true,
            ctx,
        })
    }

    /// Whether this is the demo or test connection, which must not reach the network.
    pub fn is_offline(&self) -> bool {
        self.offline
    }

    /// The kinds the cluster serves now, keyed by [`kind_key`].
    pub fn resources(&self) -> Arc<Kinds> {
        self.resources.read().unwrap().clone()
    }

    pub fn resource(&self, key: &str) -> Option<ResourceInfo> {
        self.resources.read().unwrap().get(key).cloned()
    }

    /// The discovery key for a kind as people and models write it: `Deployment.apps`,
    /// `Deployment`, `deployments` or `deployments.apps`, in any case. Without a group, the core
    /// group wins a tie, as `Event` does over `Event.events.k8s.io`.
    pub fn resolve_kind(&self, kind: &str) -> Result<String> {
        let kind = kind.trim();
        let resources = self.resources();
        if resources.contains_key(kind) {
            return Ok(kind.to_string());
        }
        let (name, group) = match kind.split_once('.') {
            Some((name, group)) => (name, Some(group)),
            None => (kind, None),
        };
        let matches: Vec<&ResourceInfo> = resources
            .values()
            .filter(|info| {
                (info.resource.kind.eq_ignore_ascii_case(name) || info.resource.plural.eq_ignore_ascii_case(name))
                    && group.is_none_or(|group| info.resource.group.eq_ignore_ascii_case(group))
            })
            .collect();
        let core: Vec<_> = matches.iter().filter(|info| info.resource.group.is_empty()).collect();
        match (matches.as_slice(), core.as_slice()) {
            ([one], _) => Ok(one.key()),
            ([], _) => anyhow::bail!("the cluster does not serve {kind}; list the cluster's kinds for valid keys"),
            (_, [one]) if group.is_none() => Ok(one.key()),
            _ => anyhow::bail!(
                "{kind} is ambiguous; use one of {}",
                matches.iter().map(|info| info.key()).collect::<Vec<_>>().join(", ")
            ),
        }
    }

    /// The live store for a kind, starting its watch on first use.
    pub fn store(&self, key: &str) -> Option<Arc<Store>> {
        let info = self.resource(key)?;
        let mut stores = self.stores.lock().unwrap();
        let store = stores
            .entry(key.to_string())
            .or_insert_with(|| Arc::new(Store::start(self.client.clone(), info.resource, self.ctx.clone())));
        Some(store.clone())
    }

    /// The cluster's CRDs without their schemas (see [`super::store::crd_summary`]), for the
    /// sidebar and the columns of custom resource lists. Anything that shows or edits a CRD itself
    /// takes the whole object from [`Connection::store`].
    pub fn crd_index(&self) -> Option<Arc<Store>> {
        if self.offline {
            return self.store(super::kinds::CRD_KEY);
        }
        let info = self.resource(super::kinds::CRD_KEY)?;
        let store = self.crd_index.get_or_init(|| {
            Arc::new(Store::start_trimmed(
                self.client.clone(),
                info.resource,
                self.ctx.clone(),
                super::store::crd_summary,
            ))
        });
        Some(store.clone())
    }

    /// How many watches are running and how many objects they hold in memory.
    pub fn watch_stats(&self) -> (usize, usize) {
        let stores = self.stores.lock().unwrap();
        let running = stores.values().chain(self.crd_index.get());
        running.fold((0, 0), |(watches, objects), store| {
            (watches + 1, objects + store.count())
        })
    }

    /// The store for a kind if its watch is already running; never starts one.
    pub fn running_store(&self, key: &str) -> Option<Arc<Store>> {
        self.stores.lock().unwrap().get(key).cloned()
    }

    pub fn api(&self, key: &str, namespace: Option<&str>) -> Option<Api<DynamicObject>> {
        let info = self.resource(key)?;
        Some(match namespace {
            Some(ns) if info.namespaced && !ns.is_empty() => {
                Api::namespaced_with(self.client.clone(), ns, &info.resource)
            }
            _ => Api::all_with(self.client.clone(), &info.resource),
        })
    }

    /// Namespace names from the live namespace store.
    pub fn namespaces(&self) -> Vec<String> {
        self.store("Namespace")
            .map(|s| s.read().items.keys().map(|(_, n)| n.clone()).collect())
            .unwrap_or_default()
    }

    /// Starts polling metrics-server every [`METRICS_INTERVAL`], if not already running.
    pub fn ensure_metrics(&self) {
        let mut task = self.metrics_task.lock().unwrap();
        if task.is_some() || self.offline {
            return;
        }
        let client = self.client.clone();
        let metrics = self.metrics.clone();
        let ctx = self.ctx.clone();
        let pod_res = self.resource("PodMetrics.metrics.k8s.io").map(|r| r.resource);
        let node_res = self.resource("NodeMetrics.metrics.k8s.io").map(|r| r.resource);
        *task = Some(tokio::spawn(async move {
            let (Some(pod_res), Some(node_res)) = (pod_res, node_res) else {
                metrics.write().unwrap().available = Some(false);
                return;
            };
            let mut round = 0u64;
            loop {
                // Node figures are small and feed the graphs, so they come every round. The list of
                // every pod's figures can be large, and is only needed for rankings and the pod
                // columns, so it comes a quarter as often.
                let list = |resource: &ApiResource| {
                    let api = Api::<DynamicObject>::all_with(client.clone(), resource);
                    async move {
                        tokio::time::timeout(METRICS_TIMEOUT, api.list(&ListParams::default()))
                            .await
                            .map_err(|_| anyhow::anyhow!("metrics-server did not answer"))?
                            .map_err(anyhow::Error::from)
                    }
                };
                let pods = if round.is_multiple_of(POD_METRICS_EVERY) {
                    Some(list(&pod_res).await)
                } else {
                    None
                };
                let nodes = list(&node_res).await;
                {
                    let mut m = metrics.write().unwrap();
                    let nodes_ok = nodes.is_ok();
                    m.available = Some(metrics_answered(pods.as_ref().map(|p| p.is_ok()), nodes_ok));
                    if let Some(Ok(list)) = pods {
                        m.pods = list
                            .items
                            .iter()
                            .map(|pm| {
                                (
                                    (util::namespace(pm).to_string(), util::name(pm).to_string()),
                                    pod_usage(pm),
                                )
                            })
                            .collect();
                    }
                    if let Ok(list) = nodes {
                        m.nodes = list
                            .items
                            .iter()
                            .map(|nm| (util::name(nm).to_string(), node_usage(nm)))
                            .collect();
                    }
                    // A poll that failed adds no sample: repeating the last figures would graph usage
                    // nobody measured.
                    if nodes_ok && !m.nodes.is_empty() {
                        let total = m.nodes.values().fold(Usage::default(), |acc, u| Usage {
                            cpu: acc.cpu + u.cpu,
                            memory: acc.memory + u.memory,
                        });
                        if m.history.len() == METRICS_HISTORY {
                            m.history.pop_front();
                        }
                        m.history.push_back(total);
                    }
                    m.updated = Some(jiff::Timestamp::now());
                    m.revision += 1;
                }
                ctx.request_repaint();
                round += 1;
                tokio::time::sleep(METRICS_INTERVAL).await;
            }
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn kind(group: &str, version: &str, kind: &str, plural: &str) -> ResourceInfo {
        let api_version = if group.is_empty() {
            version.to_string()
        } else {
            format!("{group}/{version}")
        };
        ResourceInfo {
            resource: ApiResource {
                group: group.into(),
                version: version.into(),
                api_version,
                kind: kind.into(),
                plural: plural.into(),
            },
            namespaced: true,
            verbs: vec!["list".into(), "watch".into()],
        }
    }

    fn kinds(infos: &[ResourceInfo]) -> Kinds {
        infos.iter().map(|info| (info.key(), info.clone())).collect()
    }

    #[test]
    fn kinds_installed_while_connected_replace_the_old_ones() {
        let pod = kind("", "v1", "Pod", "pods");
        let resources = RwLock::new(Arc::new(kinds(std::slice::from_ref(&pod))));
        let stores = Mutex::new(HashMap::from([("Pod".to_string(), Arc::new(Store::fixed(Vec::new())))]));
        assert!(!replace_kinds(&resources, &stores, kinds(std::slice::from_ref(&pod))));

        let vs = kind("networking.istio.io", "v1", "VirtualService", "virtualservices");
        assert!(replace_kinds(&resources, &stores, kinds(&[pod.clone(), vs])));
        assert!(
            resources
                .read()
                .unwrap()
                .contains_key("VirtualService.networking.istio.io")
        );
        assert!(
            stores.lock().unwrap().contains_key("Pod"),
            "an unchanged kind keeps its watch"
        );

        stores.lock().unwrap().insert(
            "VirtualService.networking.istio.io".into(),
            Arc::new(Store::fixed(Vec::new())),
        );
        let moved = kind("networking.istio.io", "v1beta1", "VirtualService", "virtualservices");
        assert!(replace_kinds(&resources, &stores, kinds(&[pod, moved])));
        assert!(
            !stores
                .lock()
                .unwrap()
                .contains_key("VirtualService.networking.istio.io"),
            "a kind served at another version needs a fresh watch"
        );
    }

    #[tokio::test]
    async fn kinds_resolve_as_people_write_them() {
        let conn = crate::demo::connection(egui::Context::default()).unwrap();
        for written in [
            "Deployment.apps",
            "Deployment",
            "deployment",
            "deployments",
            "deployments.apps",
        ] {
            assert_eq!(conn.resolve_kind(written).unwrap(), "Deployment.apps", "{written}");
        }
        assert_eq!(conn.resolve_kind("pods").unwrap(), "Pod");
        assert!(conn.resolve_kind("Deployment.batch").is_err());
        assert!(conn.resolve_kind("NoSuchKind").is_err());
    }

    /// An API server without aggregated discovery whose metrics API is registered but down, as
    /// when metrics-server isn't running.
    async fn serve(listener: TcpListener) {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let mut request = Vec::new();
                let mut bytes = [0; 4096];
                while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    match socket.read(&mut bytes).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => request.extend_from_slice(&bytes[..n]),
                    }
                }
                let request = String::from_utf8_lossy(&request).to_lowercase();
                let path = request.split_whitespace().nth(1).unwrap_or_default().to_string();
                let resources = |group_version: &str, name: &str, kind: &str| {
                    format!(
                        r#"{{"kind":"APIResourceList","apiVersion":"v1","groupVersion":"{group_version}","resources":[{{"name":"{name}","singularName":"","namespaced":true,"kind":"{kind}","verbs":["get","list","watch"]}}]}}"#
                    )
                };
                let (status, body) = match path.as_str() {
                    "/apis" if request.contains("apidiscovery") => ("406 Not Acceptable", "{}".to_string()),
                    "/apis" => (
                        "200 OK",
                        r#"{"kind":"APIGroupList","apiVersion":"v1","groups":[
                            {"name":"apps","versions":[{"groupVersion":"apps/v1","version":"v1"}],"preferredVersion":{"groupVersion":"apps/v1","version":"v1"}},
                            {"name":"networking.istio.io","versions":[
                                {"groupVersion":"networking.istio.io/v1","version":"v1"},
                                {"groupVersion":"networking.istio.io/v1alpha3","version":"v1alpha3"}
                            ],"preferredVersion":{"groupVersion":"networking.istio.io/v1","version":"v1"}},
                            {"name":"metrics.k8s.io","versions":[{"groupVersion":"metrics.k8s.io/v1beta1","version":"v1beta1"}],"preferredVersion":{"groupVersion":"metrics.k8s.io/v1beta1","version":"v1beta1"}}
                        ]}"#
                        .to_string(),
                    ),
                    "/api" if request.contains("apidiscovery") => ("406 Not Acceptable", "{}".to_string()),
                    "/api" => (
                        "200 OK",
                        r#"{"kind":"APIVersions","versions":["v1"],"serverAddressByClientCIDRs":[]}"#.to_string(),
                    ),
                    "/api/v1" => ("200 OK", resources("v1", "pods", "Pod")),
                    "/apis/networking.istio.io/v1" => (
                        "200 OK",
                        resources("networking.istio.io/v1", "virtualservices", "VirtualService"),
                    ),
                    "/apis/networking.istio.io/v1alpha3" => (
                        "200 OK",
                        r#"{"kind":"APIResourceList","apiVersion":"v1","groupVersion":"networking.istio.io/v1alpha3","resources":[
                            {"name":"virtualservices","singularName":"","namespaced":true,"kind":"VirtualService","verbs":["list"]},
                            {"name":"envoyfilters","singularName":"","namespaced":true,"kind":"EnvoyFilter","verbs":["get","list","watch"]}
                        ]}"#.to_string(),
                    ),
                    "/apis/apps/v1" => ("200 OK", resources("apps/v1", "deployments", "Deployment")),
                    _ => ("503 Service Unavailable", r#"{"kind":"Status","status":"Failure","code":503}"#.to_string()),
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
            });
        }
    }

    #[test]
    fn a_round_without_a_pod_list_is_judged_by_the_nodes() {
        // metrics-server is down: no round may report it as there, with or without the pod list.
        assert!(!metrics_answered(Some(false), false));
        assert!(!metrics_answered(None, false));
        assert!(metrics_answered(None, true));
        assert!(metrics_answered(Some(true), false));
        assert!(metrics_answered(Some(false), true));
    }

    #[tokio::test]
    async fn an_unavailable_api_group_is_left_out_instead_of_failing_the_connection() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(serve(listener));
        let client = Client::try_from(Config::new(url.parse().unwrap())).unwrap();
        // The metrics group answers 503, which the client keeps retrying: the group's own time
        // limit (short here) is what moves discovery on.
        let kinds = tokio::time::timeout(Duration::from_secs(20), discover(&client, Duration::from_secs(2)))
            .await
            .expect("discovery must not hang")
            .expect("one broken group must not fail discovery");
        let mut names: Vec<String> = kinds
            .iter()
            .map(|(resource, _)| kind_key(&resource.group, &resource.kind))
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                "Deployment.apps",
                "EnvoyFilter.networking.istio.io",
                "Pod",
                "VirtualService.networking.istio.io"
            ]
        );
        let by_key = kinds_by_key(kinds);
        assert_eq!(by_key["EnvoyFilter.networking.istio.io"].resource.version, "v1alpha3");
        assert_eq!(by_key["VirtualService.networking.istio.io"].resource.version, "v1");
        server.abort();
    }
}
