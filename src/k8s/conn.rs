//! A connected cluster: API client, discovered resource kinds, live stores and metrics.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use anyhow::{Context as _, Result};
use eframe::egui;
use kube::api::{ApiResource, DynamicObject, ListParams};
use kube::config::{KubeConfigOptions, Kubeconfig};
use kube::discovery::{Discovery, Scope};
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

#[derive(Default)]
pub struct Metrics {
    pub available: Option<bool>,
    pub pods: HashMap<(String, String), Usage>,
    pub nodes: HashMap<String, Usage>,
    pub updated: Option<jiff::Timestamp>,
}

pub struct Connection {
    pub entry: ClusterEntry,
    pub client: Client,
    pub server_version: String,
    /// Discovered kinds keyed by [`kind_key`].
    pub resources: BTreeMap<String, ResourceInfo>,
    pub default_namespace: String,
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

        let discovery = match Discovery::new(client.clone()).run_aggregated().await {
            Ok(d) => d,
            Err(_) => Discovery::new(client.clone()).run().await.context("API discovery")?,
        };
        let mut resources = BTreeMap::new();
        for group in discovery.groups() {
            for (resource, caps) in group.recommended_resources() {
                let info = ResourceInfo {
                    namespaced: caps.scope == Scope::Namespaced,
                    verbs: caps.operations.clone(),
                    resource,
                };
                resources.insert(info.key(), info);
            }
        }

        Ok(Self {
            entry,
            client,
            server_version: version.git_version,
            resources,
            default_namespace,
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
            stores: Mutex::new(stores),
            metrics: Arc::new(RwLock::new(metrics)),
            metrics_task: Mutex::new(None),
            offline: true,
            ctx,
        })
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

    /// Starts polling metrics-server every 30 seconds, if not already running.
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
            loop {
                let pods = Api::<DynamicObject>::all_with(client.clone(), &pod_res)
                    .list(&ListParams::default())
                    .await;
                let nodes = Api::<DynamicObject>::all_with(client.clone(), &node_res)
                    .list(&ListParams::default())
                    .await;
                {
                    let mut m = metrics.write().unwrap();
                    m.available = Some(pods.is_ok() || nodes.is_ok());
                    if let Ok(list) = pods {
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
                    m.updated = Some(jiff::Timestamp::now());
                }
                ctx.request_repaint();
                tokio::time::sleep(Duration::from_secs(30)).await;
            }
        }));
    }
}
