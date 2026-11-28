use std::{collections::HashMap, sync::Arc};

use anyhow::{Context, Result, bail};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use eframe::egui;
use k8s_openapi::api::core::v1::Pod;
use kube::Api;
use kube::api::{DynamicObject, ListParams, LogParams};
use rmcp::{
    ServerHandler,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{CallToolResult, ContentBlock, ServerCapabilities, ServerConfig},
    schemars, tool, tool_handler, tool_router,
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::Mutex;

use super::policy::Policy;
use crate::ai::tools::event_time;
use crate::k8s::conn::{Connection, Metrics, node_usage, pod_usage};
use crate::{catalog, demo, settings::Settings};

#[derive(Clone)]
pub struct Server {
    tool_router: ToolRouter<Self>,
    demo: bool,
    connections: Arc<Mutex<HashMap<String, Arc<Connection>>>>,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct ClusterRequest {
    /// Cluster ID returned by kaleido_list_clusters.
    cluster: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct KindsRequest {
    /// Cluster ID returned by kaleido_list_clusters.
    cluster: String,
    /// Case-insensitive text to match in the kind key or plural, for example "istio" or "ingress".
    query: Option<String>,
    /// Maximum kinds, default 500 and maximum 2000.
    limit: Option<u32>,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct ResourceRequest {
    /// Cluster ID returned by kaleido_list_clusters.
    cluster: String,
    /// Kind, plural or key from kaleido_list_kinds, for example Pod, deployments or Deployment.apps.
    kind: String,
    /// Namespace; required for namespaced resources when access is restricted.
    namespace: Option<String>,
    /// Object name, required by kaleido_get_resource.
    name: Option<String>,
    /// Maximum objects, default 100 and maximum 2000.
    limit: Option<u32>,
    /// Kubernetes label selector (list only).
    labels: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct TrafficQueryRequest {
    /// Cluster ID returned by kaleido_list_clusters.
    cluster: String,
    /// Traffic page query expression.
    query: Option<String>,
    /// Maximum rows, default 100 and maximum 2000.
    limit: Option<u32>,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct ExchangeRequest {
    /// Cluster ID returned by kaleido_list_clusters.
    cluster: String,
    /// Exchange ID returned by kaleido_query_traffic.
    id: u64,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct ServiceMapRequest {
    /// Cluster ID returned by kaleido_list_clusters.
    cluster: String,
    /// Include DNS exchanges.
    include_dns: Option<bool>,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct WriteRequest {
    /// Cluster ID returned by kaleido_list_clusters.
    cluster: String,
    /// Namespaced Kubernetes resource kind.
    kind: String,
    /// Namespace of the target.
    namespace: String,
    /// Name of the target.
    name: String,
    /// Target replica count for scale; omitted for delete.
    replicas: Option<u32>,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct MutationRequest {
    /// Cluster ID.
    cluster: String,
    /// Kubernetes kind key.
    kind: String,
    /// Namespace for namespaced resources; omit for cluster-scoped resources.
    namespace: Option<String>,
    /// Resource name.
    name: String,
    /// JSON merge patch or complete server-side apply object.
    payload: Value,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct RestartRequest {
    /// Cluster ID.
    cluster: String,
    /// Deployment.apps, StatefulSet.apps or DaemonSet.apps.
    kind: String,
    /// Workload namespace.
    namespace: String,
    /// Workload name.
    name: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct NodeRequest {
    /// Cluster ID.
    cluster: String,
    /// Node name.
    node: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct IstioPlanRequest {
    /// Cluster ID returned by kaleido_list_clusters.
    cluster: String,
    /// Target Istio version, for example 1.30.0.
    version: String,
    /// New canary revision.
    revision: String,
    /// Existing revision to upgrade from; omit to use the detected default.
    from: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct OpenRequest {
    /// Cluster ID returned by kaleido_list_clusters.
    cluster: String,
    /// Kind key of the object to open.
    kind: String,
    /// Namespace of the object, if namespaced.
    namespace: Option<String>,
    /// Name of the object.
    name: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct HelmListRequest {
    /// Cluster ID returned by kaleido_list_clusters.
    cluster: String,
    /// Namespace to query; omit only when all namespaces are allowed.
    namespace: Option<String>,
    /// Maximum releases, default 100 and maximum 2000.
    limit: Option<u32>,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct HelmReleaseRequest {
    /// Cluster ID returned by kaleido_list_clusters.
    cluster: String,
    /// Namespace of the Helm release.
    namespace: String,
    /// Helm release name.
    name: String,
    /// One of history, values, manifest, or notes. These may contain secrets.
    section: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct MetricsRequest {
    /// Cluster ID returned by kaleido_list_clusters.
    cluster: String,
    /// "pod" or "node".
    target: String,
    /// Namespace for pod metrics; omit for all namespaces if permitted.
    namespace: Option<String>,
    /// Maximum entries, default 100 and maximum 2000.
    limit: Option<u32>,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct ReferencesRequest {
    /// Cluster ID returned by kaleido_list_clusters.
    cluster: String,
    /// Namespace of the resource and workloads.
    namespace: String,
    /// Workload kind, ConfigMap, or Secret.
    kind: String,
    /// Resource name.
    name: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct EventsRequest {
    /// Cluster ID returned by kaleido_list_clusters.
    cluster: String,
    /// Namespace containing the events; omit for all namespaces when access is unrestricted.
    namespace: Option<String>,
    /// Optional name of the object the events refer to.
    object_name: Option<String>,
    /// Only return Warning events.
    warnings_only: Option<bool>,
    /// Maximum events, default 100 and maximum 2000.
    limit: Option<u32>,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct LogRequest {
    /// Cluster ID returned by kaleido_list_clusters.
    cluster: String,
    /// Namespace of the pod.
    namespace: String,
    /// Pod name.
    pod: String,
    /// Container name (optional for single-container pods).
    container: Option<String>,
    /// Include logs from the previous container instance.
    previous: Option<bool>,
    /// Number of lines, default 200, maximum 2000.
    lines: Option<u32>,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct MultiLogRequest {
    /// Cluster ID.
    cluster: String,
    /// Namespace containing the pods.
    namespace: String,
    /// Kubernetes label selector.
    labels: String,
    /// Container name.
    container: Option<String>,
    /// Only include logs from the last N seconds.
    since_seconds: Option<u32>,
    /// Only include logs since this RFC3339 timestamp. Mutually exclusive with since_seconds.
    since_time: Option<String>,
    /// Lines per pod, default 200, maximum 2000.
    lines: Option<u32>,
    /// Maximum pods, default 10, maximum 25.
    max_pods: Option<u32>,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct CanIRequest {
    /// Cluster ID.
    cluster: String,
    /// Namespace, omit for cluster-scoped permission.
    namespace: Option<String>,
    /// Kubernetes verb, such as get, list, patch or delete.
    verb: String,
    /// API group, empty for core resources.
    group: Option<String>,
    /// Plural resource name, for example pods.
    resource: String,
    /// Optional subresource, for example log.
    subresource: Option<String>,
    /// Optional resource name.
    name: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct WatchRequest {
    /// Cluster ID.
    cluster: String,
    /// Resource kind key.
    kind: String,
    /// Namespace; required for namespaced resources under namespace restrictions.
    namespace: Option<String>,
    /// Start after this Kubernetes resource version, or omit for changes from now.
    resource_version: Option<String>,
    /// Label selector.
    labels: Option<String>,
    /// Maximum events, default 25, maximum 100.
    limit: Option<u32>,
    /// Long-poll duration in seconds, default 10, maximum 30.
    timeout_seconds: Option<u32>,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct NodeMetricsRequest {
    /// Cluster ID; requires access to all namespaces.
    cluster: String,
    /// Node name.
    node: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct ExecRequest {
    /// Cluster ID.
    cluster: String,
    /// Pod namespace.
    namespace: String,
    /// Pod name.
    pod: String,
    /// Optional container.
    container: Option<String>,
    /// Executable and arguments, passed directly without a shell.
    command: Vec<String>,
    /// Shell script run with sh -c inside the container; omit command when set.
    script: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct ForwardRequest {
    /// Cluster ID.
    cluster: String,
    /// Pod namespace.
    namespace: String,
    /// Pod name.
    pod: String,
    /// Target pod port.
    remote_port: u16,
    /// Localhost port; 0 or omitted selects a free port.
    local_port: Option<u16>,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct ShellRequest {
    /// Shell command line. Only plain words and single pipes are accepted, and every pipe
    /// segment must match an entry of the shell allowlist in Preferences → MCP.
    command: String,
    /// Working directory; defaults to the user's home directory.
    cwd: Option<String>,
    /// Timeout in seconds, default 30, maximum 120.
    timeout_seconds: Option<u32>,
}

impl Server {
    pub fn new(demo: bool) -> Self {
        Self {
            tool_router: Self::tool_router(),
            demo,
            connections: Default::default(),
        }
    }

    fn policy(&self) -> Result<Policy> {
        let mut policy = Policy::load().context("MCP policy unavailable; check Preferences → MCP")?;
        if self.demo {
            policy.allowed_clusters.insert(demo::CLUSTER_ID.into());
        }
        Ok(policy)
    }

    async fn connection(&self, id: &str) -> Result<Arc<Connection>> {
        if self.demo && id != demo::CLUSTER_ID {
            bail!("demo mode cannot access real clusters");
        }
        let mut connections = self.connections.lock().await;
        if let Some(connection) = connections.get(id) {
            return Ok(connection.clone());
        }
        let connection = if self.demo && id == demo::CLUSTER_ID {
            demo::connection(egui::Context::default())?
        } else {
            let settings = Settings::load();
            let entry = catalog::load(&settings.kubeconfigs)
                .clusters
                .into_iter()
                .find(|entry| entry.id == id)
                .context("cluster not found")?;
            Connection::connect(entry, egui::Context::default()).await?
        };
        let connection = Arc::new(connection);
        connections.insert(id.into(), connection.clone());
        Ok(connection)
    }

    fn authorize(&self, tool: &str, cluster: &str, namespace: Option<&str>) -> Result<Policy> {
        if namespace.is_some_and(str::is_empty) {
            bail!("namespace cannot be empty");
        }
        let policy = self.policy()?;
        if !policy.permits(tool, cluster, namespace) {
            bail!("access denied; check cluster, namespace and tool permissions in Preferences → MCP");
        }
        Ok(policy)
    }

    async fn write_resource(&self, tool: &str, req: WriteRequest) -> Result<Value> {
        let cluster = req.cluster;
        self.request_mutation(
            tool,
            &cluster,
            json!({"kind":req.kind,"namespace":req.namespace,"name":req.name,"replicas":req.replicas}),
        )
        .await
    }

    async fn request_mutation(&self, tool: &str, cluster: &str, mut args: Value) -> Result<Value> {
        let namespace = args["namespace"].as_str().unwrap_or_default();
        if !self.policy()?.permits_write(tool, cluster, namespace) {
            bail!("write denied by MCP policy");
        }
        if self.demo {
            bail!("the offline demo cannot change a cluster");
        }
        let conn = self.connection(cluster).await?;
        args["kind"] = json!(conn.resolve_kind(args["kind"].as_str().unwrap_or_default())?);
        super::bridge::validate_mutation(tool, &args, &conn)?;
        let token = URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>());
        args["token"] = json!(token);
        let message = super::bridge::Message {
            tool: tool.into(),
            cluster: cluster.into(),
            arguments: args,
        };
        let response = tokio::task::spawn_blocking(move || super::bridge::call(&message)).await??;
        if response.pointer("/result/token").and_then(Value::as_str) != Some(token.as_str())
            || response.pointer("/result/applied").and_then(Value::as_bool) != Some(true)
        {
            bail!(
                "{}",
                response["error"]
                    .as_str()
                    .unwrap_or("action was not approved in Kaleido")
            );
        }
        Ok(json!({"applied":true,"output":response["result"]["output"]}))
    }

    async fn istio_mesh(&self, cluster: &str, tool: &str) -> Result<crate::k8s::istio::Mesh> {
        self.authorize(tool, cluster, None)?;
        let conn = self.connection(cluster).await?;
        let mut collections = Vec::new();
        for kind in [
            "Deployment.apps",
            "MutatingWebhookConfiguration.admissionregistration.k8s.io",
            "Namespace",
            "Pod",
        ] {
            if conn.is_offline() && conn.resource(kind).is_none() {
                collections.push(Vec::new());
                continue;
            }
            let value = self
                .resources(
                    ResourceRequest {
                        cluster: cluster.into(),
                        kind: kind.into(),
                        namespace: None,
                        name: None,
                        limit: Some(2000),
                        labels: None,
                    },
                    false,
                    tool,
                )
                .await?;
            if value["truncated"].as_bool().unwrap_or(false) {
                bail!("too many {kind} objects for a complete Istio status");
            }
            let mut objects = Vec::new();
            for value in value["items"].as_array().context("invalid object list")? {
                objects.push(Arc::new(serde_json::from_value::<kube::api::DynamicObject>(
                    value.clone(),
                )?));
            }
            collections.push(objects);
        }
        let mut mesh = crate::k8s::istio::discover(&collections[0], &collections[1], &collections[2], &collections[3]);
        if tool == "kaleido_plan_istio_upgrade" && !conn.is_offline() {
            let settings = Settings::load();
            let helm = crate::k8s::helm::Helm {
                binary: if settings.helm_path.is_empty() {
                    "helm".into()
                } else {
                    settings.helm_path
                },
                entry: Some(conn.entry.clone()),
            };
            let args: Vec<String> = ["list", "--all-namespaces", "--output", "json", "--max", "2001"]
                .into_iter()
                .map(str::to_owned)
                .collect();
            let mut all_args = args.clone();
            all_args.push("--all".into());
            let output = match helm.clone().exec(all_args).await {
                Err(err) if err.to_string().contains("unknown flag: --all") => helm.exec(args).await,
                result => result,
            }
            .context("Helm release discovery is required for a complete Istio plan")?;
            let releases: Vec<crate::k8s::helm::Release> = serde_json::from_str(&output)?;
            if releases.len() >= 2001 {
                bail!("too many Helm releases for a complete Istio plan");
            }
            self.authorize(tool, cluster, None)?;
            mesh = mesh.with_releases(&releases);
        }
        Ok(mesh)
    }

    async fn bridge_call(&self, tool: &str, cluster: &str, arguments: Value) -> Result<Value> {
        let namespace = if tool == "kaleido_open_in_app" {
            arguments["namespace"].as_str().map(str::to_owned)
        } else {
            None
        };
        self.authorize(tool, cluster, namespace.as_deref())?;
        if self.demo {
            bail!("the offline demo cannot connect to the running application");
        }
        let message = super::bridge::Message {
            tool: tool.into(),
            cluster: cluster.into(),
            arguments,
        };
        let response = tokio::task::spawn_blocking(move || super::bridge::call(&message)).await??;
        self.authorize(tool, cluster, namespace.as_deref())?;
        if let Some(error) = response["error"].as_str() {
            bail!("{error}");
        }
        Ok(json!({"applied":true,"output":response["result"]["output"]}))
    }

    /// One metrics-server reading for pods or nodes, fetched under the calling tool's policy. The
    /// MCP process does not keep the app's background poller running.
    async fn usage(&self, cluster: &str, pods: bool, namespace: Option<&str>, tool: &str) -> Result<Metrics> {
        let conn = self.connection(cluster).await?;
        if conn.is_offline() {
            let metrics = conn
                .metrics
                .read()
                .map_err(|_| anyhow::anyhow!("metrics unavailable"))?;
            return Ok(Metrics {
                pods: metrics.pods.clone(),
                nodes: metrics.nodes.clone(),
                ..Default::default()
            });
        }
        let kind = if pods {
            "PodMetrics.metrics.k8s.io"
        } else {
            "NodeMetrics.metrics.k8s.io"
        };
        let request = ResourceRequest {
            cluster: cluster.into(),
            kind: kind.into(),
            namespace: namespace.map(str::to_owned),
            name: None,
            limit: Some(2000),
            labels: None,
        };
        let value = self.resources(request, false, tool).await?;
        let mut metrics = Metrics::default();
        for item in value["items"].as_array().into_iter().flatten() {
            let object: DynamicObject = serde_json::from_value(item.clone())?;
            let name = object.metadata.name.clone().unwrap_or_default();
            if pods {
                let namespace = object.metadata.namespace.clone().unwrap_or_default();
                metrics.pods.insert((namespace, name), pod_usage(&object));
            } else {
                metrics.nodes.insert(name, node_usage(&object));
            }
        }
        Ok(metrics)
    }

    async fn resources(&self, req: ResourceRequest, single: bool, tool: &str) -> Result<Value> {
        let policy = self.authorize(tool, &req.cluster, req.namespace.as_deref())?;
        let conn = self.connection(&req.cluster).await?;
        let kind = conn.resolve_kind(&req.kind)?;
        let info = conn.resource(&kind).context("unknown resource kind")?;
        if !info.namespaced && policy.namespaces.contains_key(&req.cluster) {
            bail!("cluster-scoped resources are unavailable under namespace restrictions");
        }
        if !info.namespaced && req.namespace.is_some() {
            bail!("namespace cannot be specified for a cluster-scoped resource");
        }
        if info.namespaced && single && req.namespace.as_deref().is_none_or(str::is_empty) {
            bail!("namespace is required for a namespaced object");
        }
        let limit = req.limit.unwrap_or(100).clamp(1, 2000) as usize;
        let mut more = false;
        let demo_labels = if conn.is_offline() {
            req.labels
                .as_deref()
                .map(|selector| {
                    selector
                        .split(',')
                        .map(|part| {
                            let (key, value) = part
                                .trim()
                                .split_once('=')
                                .context("demo label filters support key=value selectors")?;
                            let key = key.trim();
                            let value = value.trim();
                            if key.is_empty() || key.contains('!') || value.is_empty() || value.contains('=') {
                                bail!("demo label filters support key=value selectors");
                            }
                            Ok((key.to_string(), value.to_string()))
                        })
                        .collect::<Result<Vec<_>>>()
                })
                .transpose()?
        } else {
            None
        };
        let mut objects = if conn.is_offline() {
            conn.store(&kind)
                .context("unknown resource kind")?
                .list()
                .into_iter()
                .filter(|obj| {
                    demo_labels.as_ref().is_none_or(|filters| {
                        filters.iter().all(|(key, value)| {
                            obj.metadata.labels.as_ref().and_then(|labels| labels.get(key)) == Some(value)
                        })
                    })
                })
                .filter(|obj| {
                    req.namespace
                        .as_ref()
                        .is_none_or(|ns| obj.metadata.namespace.as_deref() == Some(ns))
                })
                .filter(|obj| {
                    req.name
                        .as_ref()
                        .is_none_or(|name| obj.metadata.name.as_deref() == Some(name))
                })
                .map(|obj| (*obj).clone())
                .collect::<Vec<_>>()
        } else {
            let api = conn
                .api(&kind, req.namespace.as_deref())
                .context("unknown resource kind")?;
            if single {
                vec![api.get(req.name.as_deref().context("name is required")?).await?]
            } else {
                let mut params = ListParams::default().limit((limit + 1) as u32);
                if let Some(labels) = &req.labels {
                    params = params.labels(labels);
                }
                if let Some(name) = &req.name {
                    params = params.fields(&format!("metadata.name={name}"));
                }
                let list = api.list(&params).await?;
                more = list
                    .metadata
                    .continue_
                    .as_deref()
                    .is_some_and(|cursor| !cursor.is_empty());
                list.items
            }
        };
        if single && req.name.as_deref().is_none_or(str::is_empty) {
            bail!("name is required");
        }
        if single && objects.is_empty() {
            bail!("object not found");
        }
        let policy = self.authorize(tool, &req.cluster, req.namespace.as_deref())?;
        if !info.namespaced && policy.namespaces.contains_key(&req.cluster) {
            bail!("cluster-scoped resources are unavailable under namespace restrictions");
        }
        let truncated = more || objects.len() > limit;
        objects.truncate(limit);
        let mut values = Vec::new();
        for mut object in objects {
            object.metadata.managed_fields = None;
            let mut value = serde_json::to_value(object)?;
            if kind == "Secret" && !policy.reveal_secrets {
                crate::ai::tools::redact_secret(&mut value, "[REDACTED]");
            }
            values.push(value);
        }
        if single {
            Ok(values.remove(0))
        } else {
            Ok(json!({"items":values,"truncated":truncated}))
        }
    }
}

fn result(result: Result<Value>) -> CallToolResult {
    match result {
        Ok(value) => {
            let body = value.to_string();
            if body.len() > 1_000_000 {
                CallToolResult::error(vec![ContentBlock::text("Result exceeds 1 MB; narrow the request")])
            } else {
                CallToolResult::success(vec![ContentBlock::text(body)])
            }
        }
        Err(error) => CallToolResult::error(vec![ContentBlock::text(format!("{error:#}"))]),
    }
}

#[tool_router]
impl Server {
    #[tool(
        description = "List clusters permitted by Kaleido's MCP policy",
        annotations(read_only_hint = true)
    )]
    async fn kaleido_list_clusters(&self) -> CallToolResult {
        let connections = self.connections.lock().await;
        result((|| {
            let policy = self.policy()?;
            if policy.disabled_tools.contains("kaleido_list_clusters") {
                bail!("tool disabled in Preferences → MCP");
            }
            let settings = Settings::load();
            let entries = if self.demo {
                vec![demo::entry()]
            } else {
                catalog::load(&settings.kubeconfigs).clusters
            };
            let mut clusters: Vec<_> = entries.into_iter().filter(|entry| policy.allowed_clusters.contains(&entry.id))
                .map(|entry| {
                    let connection = connections.get(&entry.id);
                    json!({"id":entry.id,"name":settings.cluster_names.get(&entry.id).unwrap_or(&entry.context),"context":entry.context,
                        "connected":connection.is_some(),"version":connection.map(|conn| &conn.server_version)})
                }).collect();
            let truncated = clusters.len() > 100;
            clusters.truncate(100);
            Ok(json!({"clusters":clusters,"truncated":truncated}))
        })())
    }

    #[tool(
        description = "List or search the resource kinds a cluster serves; the key or plural is what other tools take as kind",
        annotations(read_only_hint = true)
    )]
    async fn kaleido_list_kinds(&self, Parameters(req): Parameters<KindsRequest>) -> CallToolResult {
        result(
            async {
                let policy = self.policy()?;
                if policy.disabled_tools.contains("kaleido_list_kinds")
                    || !policy.allowed_clusters.contains(&req.cluster)
                {
                    bail!("access denied");
                }
                let conn = self.connection(&req.cluster).await?;
                let limit = req.limit.unwrap_or(500).clamp(1, 2000) as usize;
                let query = req.query.unwrap_or_default().to_lowercase();
                let resources = conn.resources();
                let matching: Vec<_> = resources
                    .values()
                    .filter(|info| info.key().to_lowercase().contains(&query) || info.resource.plural.contains(&query))
                    .collect();
                let truncated = matching.len() > limit;
                let kinds: Vec<_> = matching
                    .into_iter()
                    .take(limit)
                    .map(|info| json!({"key":info.key(),"plural":info.resource.plural,"namespaced":info.namespaced}))
                    .collect();
                Ok(json!({"kinds":kinds,"truncated":truncated}))
            }
            .await,
        )
    }

    #[tool(
        description = "List Kubernetes resources, with an optional namespace and label selector",
        annotations(read_only_hint = true)
    )]
    async fn kaleido_list_resources(&self, Parameters(req): Parameters<ResourceRequest>) -> CallToolResult {
        result(async {
            let cluster = req.cluster.clone();
            let namespace = req.namespace.clone();
            let kind = req.kind.clone();
            let response = self.resources(req, false, "kaleido_list_resources").await?;
            let conn = self.connection(&cluster).await?;
            let kind = conn.resolve_kind(&kind)?;
            let info = conn.resource(&kind).context("unknown resource kind")?;
            let policy = self.authorize("kaleido_list_resources", &cluster, namespace.as_deref())?;
            let mut crd = None;
            if !info.resource.group.is_empty() && !crate::k8s::columns::has_own_columns(&kind) && !policy.namespaces.contains_key(&cluster) {
                let crd_name = format!("{}.{}", info.resource.plural, info.resource.group);
                if conn.is_offline() {
                    crd = conn.store(crate::k8s::kinds::CRD_KEY).and_then(|store| store.get("", &crd_name)).map(|object| (*object).clone());
                } else if let Some(api) = conn.api(crate::k8s::kinds::CRD_KEY, None) {
                    crd = tokio::time::timeout(std::time::Duration::from_secs(3), api.get_opt(&crd_name)).await.ok().and_then(Result::ok).flatten();
                }
                let policy = self.authorize("kaleido_list_resources", &cluster, namespace.as_deref())?;
                if policy.namespaces.contains_key(&cluster) { crd = None; }
            }
            let columns = crate::k8s::columns::columns_for(&kind, info.namespaced, crd.as_ref());
            // Usage columns stay empty when metrics-server is absent or slow.
            let metrics = match kind.as_str() {
                "Pod" | "Node" => {
                    let usage = self.usage(&cluster, kind == "Pod", namespace.as_deref(), "kaleido_list_resources");
                    tokio::time::timeout(std::time::Duration::from_secs(3), usage).await.ok().and_then(Result::ok).unwrap_or_default()
                }
                _ => Metrics::default(),
            };
            let ctx = crate::k8s::columns::Ctx { metrics:&metrics };
            let mut rows = Vec::new();
            for value in response["items"].as_array().context("invalid object list")? {
                let object: kube::api::DynamicObject = serde_json::from_value(value.clone())?;
                let cells: Vec<_> = columns.iter().map(|column| (column.value)(&object, &ctx).text).collect();
                rows.push(json!({"name":object.metadata.name,"namespace":object.metadata.namespace,"cells":cells}));
            }
            Ok(json!({"columns":columns.iter().map(|c| &c.title).collect::<Vec<_>>(),"items":rows,"truncated":response["truncated"]}))
        }.await)
    }

    #[tool(
        description = "Scale a namespaced workload after explicit confirmation in Kaleido",
        annotations(read_only_hint = false, destructive_hint = true)
    )]
    async fn kaleido_scale_resource(&self, Parameters(req): Parameters<WriteRequest>) -> CallToolResult {
        result(self.write_resource("kaleido_scale_resource", req).await)
    }

    #[tool(
        description = "Delete a namespaced resource after explicit confirmation in Kaleido",
        annotations(read_only_hint = false, destructive_hint = true)
    )]
    async fn kaleido_delete_resource(&self, Parameters(req): Parameters<WriteRequest>) -> CallToolResult {
        result(self.write_resource("kaleido_delete_resource", req).await)
    }

    #[tool(
        description = "Apply a JSON merge patch after confirmation in Kaleido",
        annotations(read_only_hint = false, destructive_hint = true)
    )]
    async fn kaleido_patch_resource(&self, Parameters(req): Parameters<MutationRequest>) -> CallToolResult {
        result(self.request_mutation("kaleido_patch_resource", &req.cluster, json!({"kind":req.kind,"namespace":req.namespace.unwrap_or_default(),"name":req.name,"payload":req.payload})).await)
    }

    #[tool(
        description = "Server-side apply a resource after confirmation in Kaleido",
        annotations(read_only_hint = false, destructive_hint = true)
    )]
    async fn kaleido_apply_resource(&self, Parameters(req): Parameters<MutationRequest>) -> CallToolResult {
        result(self.request_mutation("kaleido_apply_resource", &req.cluster, json!({"kind":req.kind,"namespace":req.namespace.unwrap_or_default(),"name":req.name,"payload":req.payload})).await)
    }

    #[tool(
        description = "Restart a workload rollout after confirmation in Kaleido",
        annotations(read_only_hint = false, destructive_hint = true)
    )]
    async fn kaleido_restart_resource(&self, Parameters(req): Parameters<RestartRequest>) -> CallToolResult {
        result(
            self.request_mutation(
                "kaleido_restart_resource",
                &req.cluster,
                json!({"kind":req.kind,"namespace":req.namespace,"name":req.name}),
            )
            .await,
        )
    }

    #[tool(
        description = "Cordon a node after confirmation in Kaleido; requires full access",
        annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = true)
    )]
    async fn kaleido_cordon_node(&self, Parameters(req): Parameters<NodeRequest>) -> CallToolResult {
        result(
            self.request_mutation(
                "kaleido_cordon_node",
                &req.cluster,
                json!({"kind":"Node","namespace":"","name":req.node}),
            )
            .await,
        )
    }

    #[tool(
        description = "Uncordon a node after confirmation in Kaleido; requires full access",
        annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = true)
    )]
    async fn kaleido_uncordon_node(&self, Parameters(req): Parameters<NodeRequest>) -> CallToolResult {
        result(
            self.request_mutation(
                "kaleido_uncordon_node",
                &req.cluster,
                json!({"kind":"Node","namespace":"","name":req.node}),
            )
            .await,
        )
    }

    #[tool(
        description = "Drain a node after confirmation in Kaleido; requires full access",
        annotations(read_only_hint = false, destructive_hint = true)
    )]
    async fn kaleido_drain_node(&self, Parameters(req): Parameters<NodeRequest>) -> CallToolResult {
        result(
            self.request_mutation(
                "kaleido_drain_node",
                &req.cluster,
                json!({"kind":"Node","namespace":"","name":req.node}),
            )
            .await,
        )
    }

    #[tool(
        description = "Execute a bounded non-interactive pod command after explicit confirmation; requires full access",
        annotations(read_only_hint = false, destructive_hint = true)
    )]
    async fn kaleido_exec_pod(&self, Parameters(req): Parameters<ExecRequest>) -> CallToolResult {
        result(async {
            anyhow::ensure!(req.script.is_none() || req.command.is_empty(), "specify either command or script");
            let mut arguments =
                json!({"kind":"Pod","namespace":req.namespace,"name":req.pod,"container":req.container,"command":req.command});
            if let Some(script) = req.script {
                arguments["script"] = json!(script);
            }
            self.request_mutation("kaleido_exec_pod", &req.cluster, arguments).await
        }.await)
    }

    #[tool(
        description = "Start a localhost pod port forward after confirmation; pause or delete it from Kaleido's Port Forwarding page",
        annotations(read_only_hint = false, destructive_hint = false)
    )]
    async fn kaleido_port_forward(&self, Parameters(req): Parameters<ForwardRequest>) -> CallToolResult {
        result(self.request_mutation("kaleido_port_forward", &req.cluster, json!({"kind":"Pod","namespace":req.namespace,"name":req.pod,"remote_port":req.remote_port,"local_port":req.local_port.unwrap_or(0)})).await)
    }

    #[tool(
        description = "Report the traffic capture status in the open Kaleido app",
        annotations(read_only_hint = true)
    )]
    async fn kaleido_traffic_status(&self, Parameters(req): Parameters<ClusterRequest>) -> CallToolResult {
        result(
            self.bridge_call("kaleido_traffic_status", &req.cluster, json!({}))
                .await,
        )
    }

    #[tool(
        description = "Search the open Kaleido app's active traffic capture",
        annotations(read_only_hint = true)
    )]
    async fn kaleido_query_traffic(&self, Parameters(req): Parameters<TrafficQueryRequest>) -> CallToolResult {
        result(
            self.bridge_call(
                "kaleido_query_traffic",
                &req.cluster,
                json!({"query":req.query,"limit":req.limit}),
            )
            .await,
        )
    }

    #[tool(
        description = "Read one exchange from the active traffic capture",
        annotations(read_only_hint = true)
    )]
    async fn kaleido_get_traffic_exchange(&self, Parameters(req): Parameters<ExchangeRequest>) -> CallToolResult {
        result(
            self.bridge_call("kaleido_get_traffic_exchange", &req.cluster, json!({"id":req.id}))
                .await,
        )
    }

    #[tool(
        description = "Summarize request counts, errors and latency between services",
        annotations(read_only_hint = true)
    )]
    async fn kaleido_service_map(&self, Parameters(req): Parameters<ServiceMapRequest>) -> CallToolResult {
        result(
            self.bridge_call(
                "kaleido_service_map",
                &req.cluster,
                json!({"include_dns":req.include_dns}),
            )
            .await,
        )
    }

    #[tool(
        description = "Open a Kubernetes object in the Kaleido app",
        annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = true)
    )]
    async fn kaleido_open_in_app(&self, Parameters(req): Parameters<OpenRequest>) -> CallToolResult {
        result(
            self.bridge_call(
                "kaleido_open_in_app",
                &req.cluster,
                json!({"kind":req.kind,"name":req.name,"namespace":req.namespace}),
            )
            .await,
        )
    }

    #[tool(
        description = "Inspect Istio control planes, revision tags, namespaces and proxy versions",
        annotations(read_only_hint = true)
    )]
    async fn kaleido_istio_status(&self, Parameters(req): Parameters<ClusterRequest>) -> CallToolResult {
        result(
            async {
                let mesh = self.istio_mesh(&req.cluster, "kaleido_istio_status").await?;
                Ok(crate::k8s::istio::status_json(&mesh))
            }
            .await,
        )
    }

    #[tool(
        description = "Create a read-only canary Istio upgrade plan with commands and warnings",
        annotations(read_only_hint = true)
    )]
    async fn kaleido_plan_istio_upgrade(&self, Parameters(req): Parameters<IstioPlanRequest>) -> CallToolResult {
        result(async {
            let mesh = self.istio_mesh(&req.cluster, "kaleido_plan_istio_upgrade").await?;
            let mut config = crate::k8s::istio::Config::new(&mesh);
            config.version = req.version;
            config.revision = req.revision;
            if let Some(from) = req.from { config.from = from; config.reset_selection(&mesh); }
            let conn = self.connection(&req.cluster).await?;
            if !conn.is_offline() && config.driver == crate::k8s::istio::Driver::Istioctl {
                let plane = mesh.plane(&config.from).context("selected control plane not found")?;
                config.overlay = crate::k8s::istio::installed_overlay(conn, plane.namespace.clone(), plane.revision.clone()).await
                    .context("installed Istio settings are required to produce a safe plan")?;
                self.authorize("kaleido_plan_istio_upgrade", &req.cluster, None)?;
            }
            let plan = config.plan(&mesh);
            let steps: Vec<_> = plan.steps.iter().map(|step| json!({"title":step.title,"why":step.why,"command":step.action.full_command(),"destructive":step.destructive})).collect();
            Ok(json!({"steps":steps,"issues":plan.issues,"blocked":plan.blocked(),"notice":"Review the plan and installed configuration in Kaleido before running any command."}))
        }.await)
    }

    #[tool(
        description = "List Helm releases in an allowed namespace or cluster",
        annotations(read_only_hint = true)
    )]
    async fn kaleido_list_helm_releases(&self, Parameters(req): Parameters<HelmListRequest>) -> CallToolResult {
        result(
            async {
                self.authorize("kaleido_list_helm_releases", &req.cluster, req.namespace.as_deref())?;
                if req.namespace.as_deref().is_some_and(|n| n.starts_with('-')) {
                    bail!("invalid namespace");
                }
                let conn = self.connection(&req.cluster).await?;
                if conn.is_offline() {
                    bail!("Helm is unavailable in the offline demo");
                }
                let settings = Settings::load();
                let helm = crate::k8s::helm::Helm {
                    binary: if settings.helm_path.is_empty() {
                        "helm".into()
                    } else {
                        settings.helm_path
                    },
                    entry: Some(conn.entry.clone()),
                };
                let mut args = vec![
                    "list".into(),
                    "--output".into(),
                    "json".into(),
                    "--max".into(),
                    "2001".into(),
                ];
                if let Some(namespace) = &req.namespace {
                    args.extend(["--namespace".into(), namespace.clone()]);
                } else {
                    args.push("--all-namespaces".into());
                }
                let mut all_args = args.clone();
                all_args.push("--all".into());
                let output = match helm.clone().exec(all_args).await {
                    Err(err) if err.to_string().contains("unknown flag: --all") => helm.exec(args).await?,
                    result => result?,
                };
                self.authorize("kaleido_list_helm_releases", &req.cluster, req.namespace.as_deref())?;
                let mut releases: Vec<Value> = serde_json::from_str(&output)?;
                let limit = req.limit.unwrap_or(100).clamp(1, 2000) as usize;
                let truncated = releases.len() > limit;
                releases.truncate(limit);
                Ok(json!({"items":releases,"truncated":truncated}))
            }
            .await,
        )
    }

    #[tool(
        description = "Read Helm release history, values, manifest or notes; output can contain secrets",
        annotations(read_only_hint = true)
    )]
    async fn kaleido_get_helm_release(&self, Parameters(req): Parameters<HelmReleaseRequest>) -> CallToolResult {
        result(async {
            self.authorize("kaleido_get_helm_release", &req.cluster, Some(&req.namespace))?;
            if req.namespace.starts_with('-') { bail!("invalid namespace"); }
            let conn = self.connection(&req.cluster).await?;
            if conn.is_offline() { bail!("Helm is unavailable in the offline demo"); }
            let settings = Settings::load();
            let helm = crate::k8s::helm::Helm { binary: if settings.helm_path.is_empty() { "helm".into() } else { settings.helm_path }, entry:Some(conn.entry.clone()) };
            let mut truncated = false;
            let output = match req.section.as_str() {
                "history" => {
                    let history = helm.history(req.namespace.clone(), req.name).await?;
                    truncated = history.len() > 100;
                    json!(history.into_iter().take(100).map(|r| json!({"revision":r.revision,"updated":r.updated,"status":r.status,"chart":r.chart,"description":r.description})).collect::<Vec<_>>())
                },
                "values" => json!(helm.values(req.namespace.clone(), req.name, false).await?),
                "manifest" => json!(helm.manifest(req.namespace.clone(), req.name).await?),
                "notes" => json!(helm.notes(req.namespace.clone(), req.name).await?),
                _ => bail!("section must be history, values, manifest, or notes"),
            };
            self.authorize("kaleido_get_helm_release", &req.cluster, Some(&req.namespace))?;
            Ok(json!({"section":req.section,"data":output,"truncated":truncated}))
        }.await)
    }

    #[tool(
        description = "Read CPU (millicores) and memory (bytes) usage for pods or nodes, highest CPU first",
        annotations(read_only_hint = true)
    )]
    async fn kaleido_get_metrics(&self, Parameters(req): Parameters<MetricsRequest>) -> CallToolResult {
        result(async {
            let pods = match req.target.as_str() {
                "pod" => true,
                "node" => false,
                _ => bail!("target must be pod or node"),
            };
            let policy = self.authorize("kaleido_get_metrics", &req.cluster, req.namespace.as_deref())?;
            if !pods && (req.namespace.is_some() || policy.namespaces.contains_key(&req.cluster)) {
                bail!("node metrics require unrestricted cluster access");
            }
            let metrics = self.usage(&req.cluster, pods, req.namespace.as_deref(), "kaleido_get_metrics").await
                .context("metrics unavailable; ensure metrics-server is installed")?;
            let mut rows: Vec<_> = if pods {
                metrics.pods.iter().filter(|((ns, _), _)| req.namespace.as_ref().is_none_or(|n| n == ns))
                    .map(|((ns, name), usage)| (usage.cpu, json!({"namespace":ns,"name":name,"cpu_millicores":usage.cpu.round(),"memory_bytes":usage.memory.round()}))).collect()
            } else {
                metrics.nodes.iter().map(|(name, usage)| (usage.cpu, json!({"name":name,"cpu_millicores":usage.cpu.round(),"memory_bytes":usage.memory.round()}))).collect()
            };
            rows.sort_by(|a, b| b.0.total_cmp(&a.0));
            let limit = req.limit.unwrap_or(100).clamp(1, 2000) as usize;
            let truncated = rows.len() > limit;
            let rows: Vec<_> = rows.into_iter().take(limit).map(|(_, row)| row).collect();
            Ok(json!({"items":rows,"truncated":truncated}))
        }.await)
    }

    #[tool(
        description = "Find ConfigMaps and Secrets used by a workload, or workloads referencing one",
        annotations(read_only_hint = true)
    )]
    async fn kaleido_find_references(&self, Parameters(req): Parameters<ReferencesRequest>) -> CallToolResult {
        result(async {
            if req.namespace.is_empty() || req.name.is_empty() { bail!("namespace and name are required"); }
            self.authorize("kaleido_find_references", &req.cluster, Some(&req.namespace))?;
            let conn = self.connection(&req.cluster).await?;
            let target = conn.resolve_kind(&req.kind)?;
            let reverse = target == "Secret" || target == "ConfigMap";
            let kinds = if reverse { vec!["Pod", "Deployment.apps", "DaemonSet.apps", "StatefulSet.apps", "ReplicaSet.apps", "ReplicationController", "Job.batch", "CronJob.batch"] } else { vec![target.as_str()] };
            let mut matches = Vec::new();
            let mut truncated = false;
            for kind in kinds {
                if conn.resource(kind).is_none() { continue; }
                let value = self.resources(ResourceRequest {
                    cluster:req.cluster.clone(), kind:kind.into(), namespace:Some(req.namespace.clone()),
                    name: if reverse { None } else { Some(req.name.clone()) }, limit:Some(2000), labels:None,
                }, !reverse, "kaleido_find_references").await?;
                let objects = if reverse {
                    truncated |= value["truncated"].as_bool().unwrap_or(false);
                    value["items"].as_array().cloned().unwrap_or_default()
                } else { vec![value] };
                for value in objects {
                    let object: kube::api::DynamicObject = serde_json::from_value(value)?;
                    let refs = crate::k8s::refs::references(&object);
                    let map = |list: Vec<crate::k8s::refs::Reference>| list.into_iter().map(|r| json!({"name":r.name,"uses":r.uses})).collect::<Vec<_>>();
                    let config_maps = map(refs.config_maps);
                    let secrets = map(refs.secrets);
                    let found = if target == "Secret" { &secrets } else { &config_maps };
                    if !reverse || found.iter().any(|r| r["name"] == req.name) {
                        matches.push(json!({"kind":kind,"name":object.metadata.name,"config_maps":config_maps,"secrets":secrets}));
                    }
                }
            }
            let limit = 100;
            truncated |= matches.len() > limit;
            matches.truncate(limit);
            Ok(json!({"items":matches,"truncated":truncated}))
        }.await)
    }

    #[tool(
        description = "Read recent Kubernetes events, warnings first and then newest first; omit namespace for the whole cluster",
        annotations(read_only_hint = true)
    )]
    async fn kaleido_get_events(&self, Parameters(req): Parameters<EventsRequest>) -> CallToolResult {
        result(
            async {
                let limit = req.limit.unwrap_or(100).clamp(1, 2000) as usize;
                let response = self
                    .resources(
                        ResourceRequest {
                            cluster: req.cluster,
                            kind: "Event".into(),
                            namespace: req.namespace,
                            name: None,
                            limit: Some(2000),
                            labels: None,
                        },
                        false,
                        "kaleido_get_events",
                    )
                    .await?;
                let mut items = response["items"].as_array().cloned().unwrap_or_default();
                if let Some(name) = req.object_name {
                    items.retain(|event| event.pointer("/involvedObject/name").and_then(Value::as_str) == Some(&name));
                }
                if req.warnings_only == Some(true) {
                    items.retain(|event| event["type"] == "Warning");
                }
                items.sort_by(|a, b| {
                    (a["type"] != "Warning")
                        .cmp(&(b["type"] != "Warning"))
                        .then_with(|| event_time(b).cmp(event_time(a)))
                });
                let truncated = response["truncated"].as_bool().unwrap_or(false) || items.len() > limit;
                items.truncate(limit);
                // Only what explains an event: the full object is mostly bookkeeping.
                let items: Vec<_> = items
                    .iter()
                    .map(|event| {
                        json!({
                            "type": event["type"],
                            "reason": event["reason"],
                            "message": event["message"],
                            "object": {
                                "kind": event["involvedObject"]["kind"],
                                "name": event["involvedObject"]["name"],
                                "namespace": event["involvedObject"]["namespace"],
                            },
                            "count": event["count"],
                            "time": event_time(event),
                        })
                    })
                    .collect();
                Ok(json!({"items":items,"truncated":truncated}))
            }
            .await,
        )
    }

    #[tool(
        description = "Read a bounded tail of a pod's container logs",
        annotations(read_only_hint = true)
    )]
    async fn kaleido_get_logs(&self, Parameters(req): Parameters<LogRequest>) -> CallToolResult {
        result(
            async {
                self.authorize("kaleido_get_logs", &req.cluster, Some(&req.namespace))?;
                if req.namespace.is_empty() || req.pod.is_empty() {
                    bail!("namespace and pod are required");
                }
                let conn = self.connection(&req.cluster).await?;
                if conn.is_offline() {
                    bail!("logs are not available in the offline demo");
                }
                let lines = req.lines.unwrap_or(200).clamp(1, 2000);
                let params = LogParams {
                    container: req.container,
                    previous: req.previous.unwrap_or(false),
                    tail_lines: Some(i64::from(lines) + 1),
                    limit_bytes: Some(1_000_000),
                    ..Default::default()
                };
                let api: Api<Pod> = Api::namespaced(conn.client.clone(), &req.namespace);
                let text = api.logs(&req.pod, &params).await?;
                self.authorize("kaleido_get_logs", &req.cluster, Some(&req.namespace))?;
                let all: Vec<&str> = text.lines().collect();
                let truncated = all.len() > lines as usize || text.len() >= 1_000_000;
                let start = all.len().saturating_sub(lines as usize);
                Ok(json!({"lines": &all[start..], "truncated": truncated}))
            }
            .await,
        )
    }

    #[tool(
        description = "Read bounded logs from pods selected by label and filtered by time",
        annotations(read_only_hint = true)
    )]
    async fn kaleido_get_pod_logs(&self, Parameters(req): Parameters<MultiLogRequest>) -> CallToolResult {
        result(async {
            self.authorize("kaleido_get_pod_logs", &req.cluster, Some(&req.namespace))?;
            anyhow::ensure!(!req.labels.trim().is_empty(), "label selector is required");
            anyhow::ensure!(req.since_seconds.is_none() || req.since_time.is_none(), "specify only one time filter");
            anyhow::ensure!(req.since_seconds != Some(0), "since_seconds must be positive");
            let since_time = req.since_time.as_deref().map(str::parse::<jiff::Timestamp>).transpose()?;
            let conn = self.connection(&req.cluster).await?;
            anyhow::ensure!(!conn.is_offline(), "logs are not available in the offline demo");
            let max = req.max_pods.unwrap_or(10).clamp(1, 25) as usize;
            let lines = req.lines.unwrap_or(200).clamp(1, 2000);
            let api: Api<Pod> = Api::namespaced(conn.client.clone(), &req.namespace);
            let pods = api.list(&ListParams::default().labels(&req.labels).limit((max + 1) as u32)).await?;
            let truncated = pods.items.len() > max || pods.metadata.continue_.as_deref().is_some_and(|c| !c.is_empty());
            let mut items = Vec::new();
            for pod in pods.items.into_iter().take(max) {
                self.authorize("kaleido_get_pod_logs", &req.cluster, Some(&req.namespace))?;
                let name = pod.metadata.name.unwrap_or_default();
                let params = LogParams { container: req.container.clone(), since_seconds: req.since_seconds.map(i64::from), since_time, tail_lines: Some(i64::from(lines) + 1), limit_bytes: Some(30_000), timestamps: true, ..Default::default() };
                match api.logs(&name, &params).await {
                    Ok(text) => {
                        let all: Vec<_> = text.lines().collect();
                        let start = all.len().saturating_sub(lines as usize);
                        items.push(json!({"pod":name,"lines":&all[start..],"truncated":all.len() > lines as usize || text.len() >= 30_000}));
                    }
                    Err(err) => items.push(json!({"pod":name,"error":err.to_string()})),
                }
            }
            self.authorize("kaleido_get_pod_logs", &req.cluster, Some(&req.namespace))?;
            Ok(json!({"items":items,"truncated":truncated}))
        }.await)
    }

    #[tool(
        description = "Check the current Kubernetes identity's permission for a resource",
        annotations(read_only_hint = true)
    )]
    async fn kaleido_can_i(&self, Parameters(req): Parameters<CanIRequest>) -> CallToolResult {
        result(async {
            self.authorize("kaleido_can_i", &req.cluster, req.namespace.as_deref())?;
            anyhow::ensure!(!req.verb.is_empty() && !req.resource.is_empty(), "verb and resource are required");
            let conn = self.connection(&req.cluster).await?;
            anyhow::ensure!(!conn.is_offline(), "authorization checks are unavailable in the offline demo");
            let review: k8s_openapi::api::authorization::v1::SelfSubjectAccessReview = serde_json::from_value(json!({"spec":{"resourceAttributes":{"namespace":req.namespace,"verb":req.verb,"group":req.group,"resource":req.resource,"subresource":req.subresource,"name":req.name}}}))?;
            let api: Api<k8s_openapi::api::authorization::v1::SelfSubjectAccessReview> = Api::all(conn.client.clone());
            let result = api.create(&kube::api::PostParams::default(), &review).await?;
            self.authorize("kaleido_can_i", &req.cluster, req.namespace.as_deref())?;
            Ok(json!({"status":result.status}))
        }.await)
    }

    #[tool(
        description = "Watch resource changes with a bounded long poll; repeat using the returned resource version",
        annotations(read_only_hint = true)
    )]
    async fn kaleido_watch_resources(&self, Parameters(req): Parameters<WatchRequest>) -> CallToolResult {
        result(
            async {
                use futures::StreamExt;
                let policy = self.authorize("kaleido_watch_resources", &req.cluster, req.namespace.as_deref())?;
                let conn = self.connection(&req.cluster).await?;
                anyhow::ensure!(!conn.is_offline(), "watch is unavailable in the offline demo");
                let kind = conn.resolve_kind(&req.kind)?;
                let info = conn.resource(&kind).context("unknown resource kind")?;
                anyhow::ensure!(
                    info.namespaced || !policy.namespaces.contains_key(&req.cluster),
                    "cluster-scoped resources are unavailable under namespace restrictions"
                );
                let api = conn
                    .api(&kind, req.namespace.as_deref())
                    .context("unknown resource kind")?;
                let mut params = kube::api::WatchParams {
                    timeout: Some(req.timeout_seconds.unwrap_or(10).clamp(1, 30)),
                    ..Default::default()
                };
                params.label_selector = req.labels;
                let initial = req.resource_version.unwrap_or_default();
                let stream = api.watch(&params, &initial).await?;
                futures::pin_mut!(stream);
                let limit = req.limit.unwrap_or(25).clamp(1, 100) as usize;
                let deadline = tokio::time::Instant::now()
                    + std::time::Duration::from_secs(u64::from(params.timeout.unwrap_or(10)) + 2);
                let mut events = Vec::new();
                let mut version = initial;
                let mut size = 0usize;
                while events.len() < limit {
                    let item = match tokio::time::timeout_at(deadline, stream.next()).await {
                        Ok(Some(v)) => v?,
                        _ => break,
                    };
                    let mut value = serde_json::to_value(item)?;
                    if let Some(v) = value
                        .pointer("/object/metadata/resourceVersion")
                        .and_then(Value::as_str)
                    {
                        version = v.to_owned();
                    }
                    if let Some(obj) = value.pointer_mut("/object") {
                        if let Some(meta) = obj.get_mut("metadata").and_then(Value::as_object_mut) {
                            meta.remove("managedFields");
                        }
                        if kind == "Secret"
                            && !policy.reveal_secrets
                            && let Some(o) = obj.as_object_mut()
                        {
                            o.remove("data");
                            o.remove("stringData");
                        }
                    }
                    size += serde_json::to_vec(&value)?.len();
                    anyhow::ensure!(
                        size <= 900_000,
                        "watch response exceeds size limit; resume from an earlier resource version"
                    );
                    events.push(value);
                }
                let latest = self.authorize("kaleido_watch_resources", &req.cluster, req.namespace.as_deref())?;
                anyhow::ensure!(
                    policy.reveal_secrets == latest.reveal_secrets,
                    "secret access changed during watch; retry"
                );
                Ok(json!({"events":events,"resource_version":version,"limit_reached":events.len() == limit}))
            }
            .await,
        )
    }

    #[tool(
        description = "Read node disk, network and pod volume usage from kubelet summary; requires nodes/proxy RBAC",
        annotations(read_only_hint = true)
    )]
    async fn kaleido_get_node_usage(&self, Parameters(req): Parameters<NodeMetricsRequest>) -> CallToolResult {
        result(async {
            self.authorize("kaleido_get_node_usage", &req.cluster, None)?;
            anyhow::ensure!(super::bridge::valid_name(&req.node, 253), "invalid node name");
            let conn = self.connection(&req.cluster).await?;
            anyhow::ensure!(!conn.is_offline(), "kubelet metrics are unavailable in the offline demo");
            let request = http::Request::get(format!("/api/v1/nodes/{}/proxy/stats/summary", req.node)).body(Vec::new())?;
            let value: Value = conn.client.request(request).await.context("kubelet summary unavailable; check nodes/proxy RBAC and kubelet availability")?;
            self.authorize("kaleido_get_node_usage", &req.cluster, None)?;
            let pods: Vec<_> = value["pods"].as_array().into_iter().flatten().filter_map(|pod| {
                let volumes = pod.get("volume")?;
                Some(json!({"pod_ref":pod.get("podRef"),"volumes":volumes}))
            }).take(500).collect();
            let node = &value["node"];
            Ok(json!({"node":req.node,"filesystem":node.get("fs"),"runtime":node.get("runtime"),"network":node.get("network"),"pod_volumes":pods,"pod_volumes_truncated":value["pods"].as_array().is_some_and(|p| p.len() > 500)}))
        }.await)
    }

    #[tool(
        description = "Read one Kubernetes resource; Secret values are redacted by default",
        annotations(read_only_hint = true)
    )]
    async fn kaleido_get_resource(&self, Parameters(req): Parameters<ResourceRequest>) -> CallToolResult {
        match self
            .resources(req, true, "kaleido_get_resource")
            .await
            .and_then(|value| Ok(serde_yaml_ng::to_string(&value)?))
        {
            Ok(yaml) if yaml.len() <= 1_000_000 => CallToolResult::success(vec![ContentBlock::text(yaml)]),
            Ok(_) => CallToolResult::error(vec![ContentBlock::text("Result exceeds 1 MB")]),
            Err(error) => CallToolResult::error(vec![ContentBlock::text(format!("{error:#}"))]),
        }
    }

    #[tool(
        description = "Run a shell command on the local machine, in the user's home directory by default; only plain words and single pipes are accepted, and every pipe segment must match the shell allowlist in Preferences → MCP",
        annotations(read_only_hint = false, destructive_hint = true)
    )]
    async fn kaleido_run_shell(&self, Parameters(req): Parameters<ShellRequest>) -> CallToolResult {
        result(async {
            let policy = self.policy()?;
            if policy.disabled_tools.contains("kaleido_run_shell") {
                bail!("tool disabled in Preferences → MCP");
            }
            let segments = super::shell::segments(&req.command)?;
            anyhow::ensure!(
                policy.permits_shell("kaleido_run_shell", &segments),
                "command is not covered by the shell allowlist; add it in Preferences → MCP (every pipe segment must match)"
            );
            let timeout =
                std::time::Duration::from_secs(u64::from(req.timeout_seconds.unwrap_or(30).clamp(1, 120)));
            let value = super::shell::run(&req.command, req.cwd.as_deref(), timeout).await?;
            // The policy file may have changed while the command ran.
            anyhow::ensure!(
                self.policy()?.permits_shell("kaleido_run_shell", &segments),
                "shell allowlist changed while the command ran"
            );
            Ok(value)
        }.await)
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for Server {
    async fn call_tool(
        &self,
        request: rmcp::model::CallToolRequestParams,
        context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::CallToolResponse, rmcp::ErrorData> {
        let started = std::time::Instant::now();
        let name = request.name.to_string();
        let cluster = request
            .arguments
            .as_ref()
            .and_then(|args| args.get("cluster"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let call = rmcp::handler::server::tool::ToolCallContext::new(self, request, context);
        let response = self.tool_router.call(call).await;
        let success = matches!(&response, Ok(rmcp::model::CallToolResponse::Complete(result)) if !result.is_error.unwrap_or(false));
        let record = super::history::Record {
            time: jiff::Timestamp::now().to_string(),
            tool: &name,
            cluster: cluster.as_deref(),
            success,
            duration_ms: started.elapsed().as_millis(),
        };
        if let Err(err) = super::history::append(&record) {
            tracing::warn!("cannot write MCP call history: {err:#}");
        }
        response
    }
    async fn list_tools(
        &self,
        _request: Option<rmcp::model::PaginatedRequestParams>,
        _context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::ListToolsResult, rmcp::ErrorData> {
        let policy = self
            .policy()
            .map_err(|err| rmcp::ErrorData::internal_error(format!("{err:#}"), None))?;
        let tools = self
            .tool_router
            .list_all()
            .into_iter()
            .filter(|tool| !policy.disabled_tools.contains(tool.name.as_ref()))
            .collect();
        Ok(rmcp::model::ListToolsResult {
            tools,
            ..Default::default()
        })
    }
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build()).with_instructions(
            "Kaleido gives access to the user's Kubernetes clusters. Start with kaleido_list_clusters and pass its id as \
             cluster. A kind may be written as Pod, deployments or Deployment.apps; kaleido_list_kinds searches the \
             cluster's kinds, including CRDs. Prefer kaleido_list_resources for overviews: it returns compact table rows \
             with status, restarts and usage, while kaleido_get_resource returns one full object. To investigate a \
             problem, combine kaleido_get_events (warnings first), kaleido_get_logs with previous=true for crashed \
             containers, and kaleido_get_metrics. truncated=true means more results exist; narrow by namespace or labels. \
             Which clusters, namespaces and tools are available, and whether changes are allowed, is set by the user in \
             Kaleido's Preferences → MCP; the default is read-only. Every change opens a confirmation dialog in the \
             Kaleido app and waits for the user, so explain the change before requesting it. kaleido_run_shell runs a \
             shell command on the local machine: it accepts only plain words and single pipes, and every pipe segment \
             must match an entry of the shell allowlist the user sets in Preferences → MCP.",
        )
    }
}
