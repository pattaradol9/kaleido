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

/// The kinds the server serves, each at its group's preferred version.
///
/// Aggregated discovery answers in two requests. Servers without it are asked group by group, and
/// a group that fails is left out with a warning, as kubectl does: an aggregated API whose backend
/// is down (metrics-server not running, an adapter that was uninstalled) is common, and must not
/// keep the whole cluster from opening.
async fn discover(client: &Client, group_timeout: Duration) -> Result<Vec<(ApiResource, ApiCapabilities)>> {
    if let Ok(discovery) = Discovery::new(client.clone()).run_aggregated().await {
        return Ok(discovery.groups().flat_map(ApiGroup::recommended_resources).collect());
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
            Ok(group) => kinds.extend(group.recommended_resources()),
            // Without the core group there are no pods, services or namespaces to show.
            Err(err) if name == ApiGroup::CORE_GROUP => return Err(err).context("API discovery of the core group"),
            Err(err) => tracing::warn!("API group {name} is unavailable, so its kinds are left out: {err:#}"),
        }
    }
    Ok(kinds)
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
    /// Discovered kinds keyed by [`kind_key`].
    pub resources: BTreeMap<String, ResourceInfo>,
    pub default_namespace: String,
    pub schemas: super::schema::Cache,
    stores: Mutex<HashMap<String, Arc<Store>>>,
    pub metrics: Arc<RwLock<Metrics>>,
    metrics_task: Mutex<Option<JoinHandle<()>>>,
    /// Built by [`Connection::offline`]: nothing may reach the network.
    offline: bool,
    ctx: egui::Context,
}

impl Drop for Connection {
    fn drop(&mut self) {
        if let Some(task) = self.metrics_task.lock().unwrap().take() {
            task.abort();
        }
    }
}

impl Connection {
    pub async fn connect(entry: ClusterEntry, ctx: egui::Context) -> Result<Self> {
        let kubeconfig = Kubeconfig::read_from(&entry.kubeconfig)
            .with_context(|| format!("reading {}", entry.kubeconfig.display()))?;
        let options = KubeConfigOptions {
            context: Some(entry.context.clone()),
            ..Default::default()
        };
        let config = Config::from_custom_kubeconfig(kubeconfig, &options)
            .await
            .with_context(|| format!("loading context `{}`", entry.context))?;
        let default_namespace = config.default_namespace.clone();
        let client = Client::try_from(config)?;

        let version = tokio::time::timeout(Duration::from_secs(20), client.apiserver_version())
            .await
            .context("timed out reaching the API server")?
            .context("reaching the API server")?;

        let kinds = tokio::time::timeout(DISCOVERY_TIMEOUT, discover(&client, GROUP_TIMEOUT))
            .await
            .context("timed out reading which kinds the API server serves")??;
        let mut resources = BTreeMap::new();
        for (resource, caps) in kinds {
            let info = ResourceInfo {
                namespaced: caps.scope == Scope::Namespaced,
                verbs: caps.operations,
                resource,
            };
            resources.insert(info.key(), info);
        }

        Ok(Self {
            entry,
            client,
            server_version: version.git_version,
            resources,
            default_namespace,
            schemas: Default::default(),
            stores: Mutex::new(HashMap::new()),
            metrics: Arc::new(RwLock::new(Metrics::default())),
            metrics_task: Mutex::new(None),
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
            resources,
            default_namespace: "default".into(),
            schemas: Default::default(),
            stores: Mutex::new(stores),
            metrics: Arc::new(RwLock::new(metrics)),
            metrics_task: Mutex::new(None),
            offline: true,
            ctx,
        })
    }

    /// Whether this is the demo or test connection, which must not reach the network.
    pub fn is_offline(&self) -> bool {
        self.offline
    }

    pub fn resource(&self, key: &str) -> Option<&ResourceInfo> {
        self.resources.get(key)
    }

    /// The live store for a kind, starting its watch on first use.
    pub fn store(&self, key: &str) -> Option<Arc<Store>> {
        let info = self.resources.get(key)?;
        let mut stores = self.stores.lock().unwrap();
        let store = stores.entry(key.to_string()).or_insert_with(|| {
            Arc::new(Store::start(
                self.client.clone(),
                info.resource.clone(),
                self.ctx.clone(),
            ))
        });
        Some(store.clone())
    }

    /// How many watches are running and how many objects they hold in memory.
    pub fn watch_stats(&self) -> (usize, usize) {
        let stores = self.stores.lock().unwrap();
        let objects = stores.values().map(|s| s.read().items.len()).sum();
        (stores.len(), objects)
    }

    /// The store for a kind if its watch is already running; never starts one.
    pub fn running_store(&self, key: &str) -> Option<Arc<Store>> {
        self.stores.lock().unwrap().get(key).cloned()
    }

    pub fn api(&self, key: &str, namespace: Option<&str>) -> Option<Api<DynamicObject>> {
        let info = self.resources.get(key)?;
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
        let pod_res = self
            .resources
            .get("PodMetrics.metrics.k8s.io")
            .map(|r| r.resource.clone());
        let node_res = self
            .resources
            .get("NodeMetrics.metrics.k8s.io")
            .map(|r| r.resource.clone());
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
                                let usage =
                                    util::arr_at(pm, "/containers")
                                        .iter()
                                        .fold(Usage::default(), |acc, c| Usage {
                                            cpu: acc.cpu + util::cpu_millis(util::vstr(c, "/usage/cpu")),
                                            memory: acc.memory + util::bytes(util::vstr(c, "/usage/memory")),
                                        });
                                ((util::namespace(pm).to_string(), util::name(pm).to_string()), usage)
                            })
                            .collect();
                    }
                    if let Ok(list) = nodes {
                        m.nodes = list
                            .items
                            .iter()
                            .map(|nm| {
                                let usage = Usage {
                                    cpu: util::cpu_millis(util::str_at(nm, "/usage/cpu")),
                                    memory: util::bytes(util::str_at(nm, "/usage/memory")),
                                };
                                (util::name(nm).to_string(), usage)
                            })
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
        assert_eq!(names, ["Deployment.apps", "Pod"]);
        server.abort();
    }
}
