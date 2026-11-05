//! A made-up cluster for `kaleido --demo` and the UI snapshot tests: realistic objects in every
//! common state, served by an offline connection that never touches the network.

use std::collections::{BTreeMap, HashMap};

use anyhow::Result;
use eframe::egui;
use kube::api::{ApiResource, DynamicObject};
use serde_json::{Value, json};

use crate::catalog::ClusterEntry;
use crate::k8s::conn::{Connection, Metrics, ResourceInfo, Usage, kind_key};

pub const CLUSTER_ID: &str = "demo";

pub fn entry() -> ClusterEntry {
    ClusterEntry {
        id: CLUSTER_ID.into(),
        kubeconfig: "demo".into(),
        context: "demo-cluster".into(),
        server: "https://demo.kaleido.local:6443".into(),
        namespace: None,
    }
}

pub fn connection(ctx: egui::Context) -> Result<Connection> {
    crate::k8s::util::freeze_time(demo_now());
    let mut objects: HashMap<String, Vec<DynamicObject>> = HashMap::new();
    for obj in objects_json() {
        let api_version = obj["apiVersion"].as_str().unwrap_or_default();
        let group = api_version.rsplit_once('/').map(|(g, _)| g).unwrap_or("");
        let key = kind_key(group, obj["kind"].as_str().unwrap_or_default());
        objects.entry(key).or_default().push(serde_json::from_value(obj)?);
    }
    Connection::offline(entry(), "v1.31.4", resources(), objects, metrics(), ctx)
}

/// The Traffic page's state on the demo cluster: the agent installed on every node and a capture
/// already running, with exchanges between the demo's own pods and services.
pub fn network() -> crate::ui::network::NetworkState {
    use kaleido_observe_proto::{Body, DnsExchange, Endpoint, HttpExchange, Mesh, QueryExchange};

    use crate::k8s::observe::{Capture, Feed, NodeState, Status, Traffic};

    let objects = objects_json();
    let pod_ip = |prefix: &str| -> String {
        objects
            .iter()
            .filter(|o| o["kind"] == "Pod" && o["metadata"]["name"].as_str().is_some_and(|n| n.starts_with(prefix)))
            .find_map(|o| o["status"]["podIP"].as_str().map(str::to_string))
            .unwrap_or_else(|| "10.42.0.1".into())
    };
    let service_ip = |name: &str| -> String {
        objects
            .iter()
            .filter(|o| o["kind"] == "Service" && o["metadata"]["name"] == name)
            .find_map(|o| o["spec"]["clusterIP"].as_str().map(str::to_string))
            .unwrap_or_else(|| "10.43.0.1".into())
    };
    let service_name = |ip: &str| -> String {
        objects
            .iter()
            .filter(|o| o["kind"] == "Service" && o["spec"]["clusterIP"] == ip)
            .find_map(|o| o["metadata"]["name"].as_str().map(str::to_string))
            .unwrap_or_else(|| ip.to_string())
    };
    let at = |ip: String, port: u16| Endpoint { ip, port };
    let body = |text: &str| Body {
        size: text.len() as u64,
        text: text.to_string(),
        truncated: false,
    };
    let headers = |list: &[(&str, &str)]| -> Vec<(String, String)> {
        list.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    };
    let t0 = (NOW_SECOND as u64) * 1000 - 60_000;
    let mut id = 0u64;
    let mut http = |offset_ms: u64,
                    from: (&str, u16),
                    to: (String, u16),
                    method: &str,
                    path: &str,
                    status: u16,
                    reason: &str,
                    latency_us: u64,
                    req: &str,
                    resp: &str| {
        id += 1;
        let host = format!("{}:{}", service_name(&to.0), to.1);
        Traffic::Http(HttpExchange {
            id,
            node: NODES[(id as usize) % NODES.len()].into(),
            time_ms: t0 + offset_ms,
            latency_us,
            client: at(pod_ip(from.0), from.1),
            server: at(to.0, to.1),
            method: method.into(),
            path: path.into(),
            version: "HTTP/1.1".into(),
            request_headers: headers(&[
                ("Host", host.as_str()),
                ("User-Agent", "storefront/5.2.1"),
                ("Accept", "application/json"),
                ("Authorization", "[redacted]"),
            ]),
            request_body: if req.is_empty() { Body::default() } else { body(req) },
            status,
            reason: reason.into(),
            response_headers: headers(&[
                ("Content-Type", "application/json"),
                ("Content-Length", &resp.len().to_string()),
            ]),
            response_body: body(resp),
            grpc_status: None,
            tls: false,
            mesh: None,
        })
    };
    // A gRPC call is HTTP/2 underneath: binary messages, with the outcome in the trailers.
    fn grpc(mut t: Traffic, status: u32) -> Traffic {
        if let Traffic::Http(h) = &mut t {
            h.version = "HTTP/2".into();
            h.request_headers.retain(|(k, _)| k != "Accept");
            h.request_headers
                .push(("content-type".into(), "application/grpc".into()));
            h.response_headers = vec![
                ("content-type".into(), "application/grpc".into()),
                ("grpc-status".into(), status.to_string()),
            ];
            h.grpc_status = Some(status);
            h.request_body = Body {
                size: 28,
                ..Default::default()
            };
            h.response_body = Body {
                size: if status == 0 { 52 } else { 0 },
                ..Default::default()
            };
        }
        t
    }
    let api = (service_ip("api-gateway"), 8080);
    let checkout = (service_ip("checkout"), 8080);
    let rows = vec![
        http(
            0,
            ("storefront", 41222),
            api.clone(),
            "GET",
            "/v1/products?limit=20",
            200,
            "OK",
            8_400,
            "",
            r#"{"items":[{"id":"sku-1","name":"Kettle","price":29.9},{"id":"sku-2","name":"Mug","price":8.5}],"next":null}"#,
        ),
        http(
            380,
            ("storefront", 41230),
            api.clone(),
            "GET",
            "/v1/cart",
            200,
            "OK",
            3_100,
            "",
            r#"{"items":[],"total":0}"#,
        ),
        http(
            910,
            ("storefront", 41244),
            api.clone(),
            "POST",
            "/v1/cart/items",
            201,
            "Created",
            12_700,
            r#"{"sku":"sku-1","qty":1}"#,
            r#"{"id":"item-91","sku":"sku-1","qty":1}"#,
        ),
        http(
            1_450,
            ("api-gateway", 52110),
            checkout.clone(),
            "POST",
            "/internal/orders",
            502,
            "Bad Gateway",
            30_000_000,
            r#"{"cart":"c-4421"}"#,
            r#"{"error":"upstream timed out"}"#,
        ),
        http(
            2_100,
            ("storefront", 41260),
            api.clone(),
            "GET",
            "/v1/products/sku-404",
            404,
            "Not Found",
            2_200,
            "",
            r#"{"error":"no such product"}"#,
        ),
        http(
            2_800,
            ("api-gateway", 52118),
            checkout.clone(),
            "GET",
            "/healthz",
            200,
            "OK",
            640,
            "",
            "ok",
        ),
        http(
            3_500,
            ("storefront", 41271),
            api.clone(),
            "PUT",
            "/v1/cart/items/item-91",
            200,
            "OK",
            9_900,
            r#"{"qty":2}"#,
            r#"{"id":"item-91","qty":2}"#,
        ),
        grpc(
            http(
                1_900,
                ("api-gateway", 52130),
                checkout.clone(),
                "POST",
                "/shop.checkout.v1.Checkout/PlaceOrder",
                200,
                "",
                18_400,
                "",
                "",
            ),
            0,
        ),
        grpc(
            http(
                2_450,
                ("api-gateway", 52131),
                checkout.clone(),
                "POST",
                "/shop.checkout.v1.Checkout/GetQuote",
                200,
                "",
                60_300,
                "",
                "",
            ),
            14,
        ),
    ];
    // The gateway has a mesh sidecar: a call to it is read where the sidecar hands it to the
    // application, and one it makes is read where it leaves the application for the sidecar.
    let mut mesh_rows = vec![
        http(
            3_900,
            ("storefront", 41300),
            api.clone(),
            "GET",
            "/v1/products?limit=50",
            200,
            "OK",
            7_300,
            "",
            r#"{"items":[],"next":null}"#,
        ),
        http(
            4_100,
            ("api-gateway", 52150),
            checkout.clone(),
            "GET",
            "/internal/quote?sku=sku-1",
            200,
            "OK",
            11_900,
            "",
            r#"{"price":29.9}"#,
        ),
    ];
    if let Traffic::Http(h) = &mut mesh_rows[0] {
        h.client = at("127.0.0.6".into(), 52_001);
        h.server = at(pod_ip("api-gateway"), 8080);
        h.mesh = Some(Mesh {
            leg: "in".into(),
            peer: Some("web/storefront".into()),
        });
    }
    if let Traffic::Http(h) = &mut mesh_rows[1] {
        h.mesh = Some(Mesh {
            leg: "out".into(),
            peer: Some("checkout.payments".into()),
        });
    }
    let mut rows = rows;
    rows.extend(mesh_rows);
    // Calls between the services are over TLS, which the agents read inside the processes.
    for row in &mut rows {
        if let Traffic::Http(h) = row
            && h.path.starts_with("/internal")
        {
            h.tls = true;
        }
    }
    let mut dns = |offset_ms: u64, from: &str, name: &str, answers: &[&str], rcode: &str, latency_us: u64| {
        id += 1;
        Traffic::Dns(DnsExchange {
            id,
            node: NODES[(id as usize) % NODES.len()].into(),
            time_ms: t0 + offset_ms,
            latency_us,
            client: at(pod_ip(from), 50_000 + id as u16),
            server: at("10.43.0.10".into(), 53),
            name: name.into(),
            qtype: "A".into(),
            rcode: Some(rcode.into()),
            answers: answers.iter().map(|a| a.to_string()).collect(),
        })
    };
    let lookups = vec![
        dns(
            120,
            "storefront",
            "api-gateway.web.svc.cluster.local",
            &["10.43.41.80"],
            "NOERROR",
            900,
        ),
        dns(
            1_380,
            "api-gateway",
            "checkout.payments.svc.cluster.local",
            &["10.43.17.80"],
            "NOERROR",
            1_100,
        ),
        dns(
            3_000,
            "api-gateway",
            "payments-db.payments.svc.cluster.local",
            &[],
            "NXDOMAIN",
            1_800,
        ),
    ];
    let postgres = (service_ip("postgres"), 5432);
    let mut sql = |offset_ms: u64, from: &str, statement: &str, ok: bool, result: &str, latency_us: u64| {
        id += 1;
        Traffic::Query(QueryExchange {
            id,
            node: NODES[(id as usize) % NODES.len()].into(),
            time_ms: t0 + offset_ms,
            latency_us,
            client: at(pod_ip(from), 47_000 + id as u16),
            server: at(postgres.0.clone(), postgres.1),
            protocol: "postgres".into(),
            operation: statement.split_whitespace().next().unwrap_or("").to_uppercase(),
            statement: statement.into(),
            ok,
            result: result.into(),
            user: Some("checkout".into()),
            database: Some("orders".into()),
            tls: false,
            mesh: None,
        })
    };
    let queries = vec![
        sql(
            1_500,
            "checkout",
            "SELECT id, total FROM orders WHERE customer_id = ?",
            true,
            "SELECT 4",
            2_300,
        ),
        sql(
            1_620,
            "checkout",
            "INSERT INTO orders (customer_id, total) VALUES (?, ?)",
            true,
            "INSERT 0 1",
            5_100,
        ),
        sql(
            1_700,
            "checkout",
            "UPDATE inventory SET stock = stock - ? WHERE sku = ?",
            false,
            "23514 new row violates check constraint \"stock_nonneg\"",
            1_900,
        ),
    ];
    let mut all: Vec<Traffic> = rows.into_iter().chain(lookups).chain(queries).collect();
    all.sort_by_key(|t| t.time_ms());
    let mut feed = Feed::default();
    for t in all {
        feed.push(t);
    }
    for node in NODES {
        feed.nodes.insert(node.to_string(), NodeState::Capturing);
        feed.notes.insert(
            (node.to_string(), "TLS decryption".into()),
            "TLS decryption: hooked 2 OpenSSL libraries".into(),
        );
        feed.notes.insert(
            (node.to_string(), "Sidecars".into()),
            "Sidecars: reading inside 2 pods with a sidecar".into(),
        );
    }
    let status = Status {
        installed: true,
        desired: NODES.len() as i32,
        ready: NODES.len() as i32,
        image: kaleido_observe_proto::default_image(),
        tls: true,
        mesh: true,
    };
    crate::ui::network::NetworkState::demo(Capture::fixed(feed), status)
}

/// (group, version, kind, plural, namespaced) for every kind the demo cluster serves.
const KINDS: &[(&str, &str, &str, &str, bool)] = &[
    ("", "v1", "Pod", "pods", true),
    ("", "v1", "Service", "services", true),
    ("", "v1", "ConfigMap", "configmaps", true),
    ("", "v1", "Secret", "secrets", true),
    ("", "v1", "Namespace", "namespaces", false),
    ("", "v1", "Node", "nodes", false),
    ("", "v1", "Event", "events", true),
    ("", "v1", "ServiceAccount", "serviceaccounts", true),
    ("", "v1", "PersistentVolumeClaim", "persistentvolumeclaims", true),
    ("", "v1", "PersistentVolume", "persistentvolumes", false),
    ("", "v1", "Endpoints", "endpoints", true),
    ("", "v1", "ResourceQuota", "resourcequotas", true),
    ("", "v1", "LimitRange", "limitranges", true),
    ("", "v1", "ReplicationController", "replicationcontrollers", true),
    ("apps", "v1", "Deployment", "deployments", true),
    ("apps", "v1", "DaemonSet", "daemonsets", true),
    ("apps", "v1", "StatefulSet", "statefulsets", true),
    ("apps", "v1", "ReplicaSet", "replicasets", true),
    ("batch", "v1", "Job", "jobs", true),
    ("batch", "v1", "CronJob", "cronjobs", true),
    ("networking.k8s.io", "v1", "Ingress", "ingresses", true),
    ("networking.k8s.io", "v1", "IngressClass", "ingressclasses", false),
    ("networking.k8s.io", "v1", "NetworkPolicy", "networkpolicies", true),
    ("discovery.k8s.io", "v1", "EndpointSlice", "endpointslices", true),
    ("storage.k8s.io", "v1", "StorageClass", "storageclasses", false),
    ("rbac.authorization.k8s.io", "v1", "ClusterRole", "clusterroles", false),
    ("rbac.authorization.k8s.io", "v1", "Role", "roles", true),
    (
        "rbac.authorization.k8s.io",
        "v1",
        "ClusterRoleBinding",
        "clusterrolebindings",
        false,
    ),
    ("rbac.authorization.k8s.io", "v1", "RoleBinding", "rolebindings", true),
    (
        "autoscaling",
        "v2",
        "HorizontalPodAutoscaler",
        "horizontalpodautoscalers",
        true,
    ),
    ("policy", "v1", "PodDisruptionBudget", "poddisruptionbudgets", true),
    ("scheduling.k8s.io", "v1", "PriorityClass", "priorityclasses", false),
    ("node.k8s.io", "v1", "RuntimeClass", "runtimeclasses", false),
    ("coordination.k8s.io", "v1", "Lease", "leases", true),
    (
        "apiextensions.k8s.io",
        "v1",
        "CustomResourceDefinition",
        "customresourcedefinitions",
        false,
    ),
    ("argoproj.io", "v1alpha1", "Application", "applications", true),
];

fn resources() -> BTreeMap<String, ResourceInfo> {
    let verbs = ["get", "list", "watch", "create", "update", "patch", "delete"];
    KINDS
        .iter()
        .map(|&(group, version, kind, plural, namespaced)| {
            let info = ResourceInfo {
                resource: ApiResource {
                    group: group.into(),
                    version: version.into(),
                    api_version: if group.is_empty() {
                        version.into()
                    } else {
                        format!("{group}/{version}")
                    },
                    kind: kind.into(),
                    plural: plural.into(),
                },
                namespaced,
                verbs: verbs.iter().map(|v| v.to_string()).collect(),
            };
            (info.key(), info)
        })
        .collect()
}

/// The demo's "now": time stands still in demo mode, so every run shows the same ages and dates.
const NOW_SECOND: i64 = 1_768_469_400; // 2026-01-15 09:30:00 UTC

fn demo_now() -> jiff::Timestamp {
    jiff::Timestamp::from_second(NOW_SECOND).expect("valid demo time")
}

/// An RFC 3339 timestamp `minutes` before the demo's now.
fn ago(minutes: i64) -> String {
    (demo_now() - jiff::SignedDuration::from_mins(minutes)).to_string()
}

const DAY: i64 = 24 * 60;

fn meta(name: &str, namespace: Option<&str>, age: i64, labels: Value) -> Value {
    let mut m = json!({
        "name": name,
        "uid": format!("uid-{name}"),
        "creationTimestamp": ago(age),
        "labels": labels,
        "resourceVersion": "1",
    });
    if let Some(ns) = namespace {
        m["namespace"] = json!(ns);
    }
    m
}

/// A short, stable pod-name suffix derived from `seed`.
fn suffix(seed: &str, len: usize) -> String {
    const CHARS: &[u8] = b"bcdfghjklmnpqrstvwxz2456789";
    let mut h: u64 = 1469598103934665603;
    for b in seed.bytes() {
        h = (h ^ u64::from(b)).wrapping_mul(1099511628211);
    }
    (0..len)
        .map(|i| CHARS[((h >> (i * 5)) % CHARS.len() as u64) as usize] as char)
        .collect()
}

/// How a demo pod's container is doing.
#[derive(Clone, Copy)]
enum PodState {
    Running,
    CrashLoop,
    Pending,
    Completed,
}

struct Workload {
    kind: &'static str,
    name: &'static str,
    namespace: &'static str,
    replicas: i64,
    ready: i64,
    image: &'static str,
    port: Option<i64>,
    age_days: i64,
}

const WORKLOADS: &[Workload] = &[
    Workload {
        kind: "Deployment",
        name: "api-gateway",
        namespace: "web",
        replicas: 3,
        ready: 3,
        image: "ghcr.io/acme/api-gateway:2.14.0",
        port: Some(8080),
        age_days: 41,
    },
    Workload {
        kind: "Deployment",
        name: "storefront",
        namespace: "web",
        replicas: 2,
        ready: 2,
        image: "ghcr.io/acme/storefront:5.2.1",
        port: Some(3000),
        age_days: 41,
    },
    Workload {
        kind: "Deployment",
        name: "checkout",
        namespace: "payments",
        replicas: 2,
        ready: 1,
        image: "ghcr.io/acme/checkout:1.9.3",
        port: Some(8080),
        age_days: 17,
    },
    Workload {
        kind: "Deployment",
        name: "payment-worker",
        namespace: "payments",
        replicas: 1,
        ready: 0,
        image: "ghcr.io/acme/payment-worker:0.31.0",
        port: None,
        age_days: 2,
    },
    Workload {
        kind: "Deployment",
        name: "ledger",
        namespace: "payments",
        replicas: 2,
        ready: 2,
        image: "ghcr.io/acme/ledger:3.0.2",
        port: Some(9000),
        age_days: 63,
    },
    Workload {
        kind: "Deployment",
        name: "argocd-server",
        namespace: "argocd",
        replicas: 1,
        ready: 1,
        image: "quay.io/argoproj/argocd:v2.13.2",
        port: Some(8080),
        age_days: 120,
    },
    Workload {
        kind: "Deployment",
        name: "argocd-repo-server",
        namespace: "argocd",
        replicas: 1,
        ready: 1,
        image: "quay.io/argoproj/argocd:v2.13.2",
        port: Some(8081),
        age_days: 120,
    },
    Workload {
        kind: "Deployment",
        name: "grafana",
        namespace: "monitoring",
        replicas: 1,
        ready: 1,
        image: "grafana/grafana:11.4.0",
        port: Some(3000),
        age_days: 88,
    },
    Workload {
        kind: "Deployment",
        name: "coredns",
        namespace: "kube-system",
        replicas: 2,
        ready: 2,
        image: "registry.k8s.io/coredns/coredns:v1.11.3",
        port: Some(53),
        age_days: 210,
    },
    Workload {
        kind: "Deployment",
        name: "metrics-server",
        namespace: "kube-system",
        replicas: 1,
        ready: 1,
        image: "registry.k8s.io/metrics-server/metrics-server:v0.7.2",
        port: Some(10250),
        age_days: 210,
    },
    Workload {
        kind: "StatefulSet",
        name: "postgres",
        namespace: "payments",
        replicas: 2,
        ready: 2,
        image: "postgres:16.6",
        port: Some(5432),
        age_days: 63,
    },
    Workload {
        kind: "StatefulSet",
        name: "prometheus",
        namespace: "monitoring",
        replicas: 1,
        ready: 1,
        image: "quay.io/prometheus/prometheus:v3.1.0",
        port: Some(9090),
        age_days: 88,
    },
    Workload {
        kind: "DaemonSet",
        name: "node-exporter",
        namespace: "monitoring",
        replicas: 3,
        ready: 3,
        image: "quay.io/prometheus/node-exporter:v1.8.2",
        port: Some(9100),
        age_days: 88,
    },
    Workload {
        kind: "DaemonSet",
        name: "kube-proxy",
        namespace: "kube-system",
        replicas: 3,
        ready: 3,
        image: "registry.k8s.io/kube-proxy:v1.31.4",
        port: None,
        age_days: 210,
    },
];

const NODES: &[&str] = &["node-a", "node-b", "node-c"];
const NAMESPACES: &[(&str, i64)] = &[
    ("default", 210),
    ("kube-system", 210),
    ("argocd", 120),
    ("monitoring", 88),
    ("payments", 63),
    ("web", 41),
];

fn port_or(port: Option<i64>) -> i64 {
    port.unwrap_or(8080)
}

fn objects_json() -> Vec<Value> {
    let mut out = Vec::new();
    for (ns, age) in NAMESPACES {
        out.push(json!({
            "apiVersion": "v1", "kind": "Namespace",
            "metadata": meta(ns, None, age * DAY, json!({"kubernetes.io/metadata.name": ns})),
            "status": {"phase": "Active"},
        }));
    }
    for (i, node) in NODES.iter().enumerate() {
        let role = if i == 0 { "control-plane" } else { "worker" };
        out.push(json!({
            "apiVersion": "v1", "kind": "Node",
            "metadata": meta(node, None, 210 * DAY, json!({
                "kubernetes.io/hostname": node,
                format!("node-role.kubernetes.io/{role}"): "",
            })),
            "spec": {"podCIDR": format!("10.42.{i}.0/24")},
            "status": {
                "capacity": {"cpu": "8", "memory": "32858432Ki", "pods": "110"},
                "allocatable": {"cpu": "8", "memory": "32756032Ki", "pods": "110"},
                "conditions": [
                    {"type": "MemoryPressure", "status": "False"},
                    {"type": "DiskPressure", "status": "False"},
                    {"type": "Ready", "status": "True", "reason": "KubeletReady"},
                ],
                "addresses": [{"type": "InternalIP", "address": format!("192.168.10.{}", 11 + i)}],
                "nodeInfo": {
                    "kubeletVersion": "v1.31.4",
                    "osImage": "Ubuntu 24.04.1 LTS",
                    "containerRuntimeVersion": "containerd://1.7.24",
                    "kernelVersion": "6.8.0-51-generic",
                    "architecture": "amd64",
                },
            },
        }));
    }

    for (wi, w) in WORKLOADS.iter().enumerate() {
        let labels = json!({"app": w.name});
        let age = w.age_days * DAY;
        let container = |image: &str| {
            let mut c =
                json!({"name": w.name, "image": image, "resources": {"requests": {"cpu": "100m", "memory": "128Mi"}}});
            if let Some(port) = w.port {
                c["ports"] = json!([{"containerPort": port, "protocol": "TCP"}]);
            }
            // One workload with the details a real service has, for the drawer to show.
            if w.name == "api-gateway" {
                c["resources"]["limits"] = json!({"cpu": "500m", "memory": "512Mi"});
                c["env"] = json!([
                    {"name": "LOG_LEVEL", "value": "info"},
                    {"name": "UPSTREAM_URL", "value": "http://storefront.web.svc:8080"},
                    {"name": "JWT_SECRET", "valueFrom": {"secretKeyRef": {"name": "api-gateway", "key": "jwt-secret"}}},
                    {"name": "POD_IP", "valueFrom": {"fieldRef": {"fieldPath": "status.podIP"}}},
                ]);
                c["readinessProbe"] =
                    json!({"httpGet": {"path": "/healthz", "port": port_or(w.port)}, "periodSeconds": 10});
                c["livenessProbe"] =
                    json!({"httpGet": {"path": "/livez", "port": port_or(w.port)}, "initialDelaySeconds": 15});
                c["volumeMounts"] = json!([{"name": "config", "mountPath": "/etc/gateway", "readOnly": true}]);
            }
            c
        };
        let mut template = json!({"metadata": {"labels": labels}, "spec": {"containers": [container(w.image)]}});
        if w.name == "api-gateway" {
            // Reads a config map and two secrets, so the drawer shows those tabs.
            let spec = &mut template["spec"];
            spec["imagePullSecrets"] = json!([{"name": "registry-pull"}]);
            spec["volumes"] = json!([
                {"name": "config", "configMap": {"name": "api-gateway-config"}},
                {"name": "tls", "secret": {"secretName": "api-tls"}},
            ]);
            spec["containers"][0]["env"] = json!([
                {"name": "LOCALE", "valueFrom": {"configMapKeyRef": {"name": "storefront-env", "key": "LOCALE"}}},
            ]);
            spec["containers"][0]["volumeMounts"] = json!([
                {"name": "config", "mountPath": "/etc/gateway", "readOnly": true},
                {"name": "tls", "mountPath": "/etc/tls", "readOnly": true},
            ]);
        }
        let available = if w.ready == w.replicas { "True" } else { "False" };
        let (owner_kind, owner_name) = match w.kind {
            "Deployment" => {
                let hash = suffix(w.name, 10);
                let rs = format!("{}-{hash}", w.name);
                out.push(json!({
                    "apiVersion": "apps/v1", "kind": "Deployment",
                    "metadata": meta(w.name, Some(w.namespace), age, labels.clone()),
                    "spec": {"replicas": w.replicas, "selector": {"matchLabels": labels}, "template": template, "strategy": {"type": "RollingUpdate"}},
                    "status": {
                        "replicas": w.replicas, "updatedReplicas": w.replicas,
                        "readyReplicas": w.ready, "availableReplicas": w.ready,
                        "conditions": [
                            {"type": "Available", "status": available},
                            {"type": "Progressing", "status": "True", "reason": "NewReplicaSetAvailable"},
                        ],
                    },
                }));
                let mut rs_meta = meta(&rs, Some(w.namespace), age, labels.clone());
                rs_meta["ownerReferences"] = json!([{"apiVersion": "apps/v1", "kind": "Deployment", "name": w.name, "uid": format!("uid-{}", w.name), "controller": true}]);
                out.push(json!({
                    "apiVersion": "apps/v1", "kind": "ReplicaSet", "metadata": rs_meta,
                    "spec": {"replicas": w.replicas, "selector": {"matchLabels": labels}, "template": template},
                    "status": {"replicas": w.replicas, "readyReplicas": w.ready, "availableReplicas": w.ready},
                }));
                ("ReplicaSet", rs)
            }
            "StatefulSet" => {
                out.push(json!({
                    "apiVersion": "apps/v1", "kind": "StatefulSet",
                    "metadata": meta(w.name, Some(w.namespace), age, labels.clone()),
                    "spec": {"replicas": w.replicas, "serviceName": w.name, "selector": {"matchLabels": labels}, "template": template},
                    "status": {"replicas": w.replicas, "readyReplicas": w.ready, "currentReplicas": w.replicas, "updatedReplicas": w.replicas},
                }));
                ("StatefulSet", w.name.to_string())
            }
            _ => {
                out.push(json!({
                    "apiVersion": "apps/v1", "kind": "DaemonSet",
                    "metadata": meta(w.name, Some(w.namespace), age, labels.clone()),
                    "spec": {"selector": {"matchLabels": labels}, "template": template},
                    "status": {"desiredNumberScheduled": w.replicas, "currentNumberScheduled": w.replicas, "numberReady": w.ready, "updatedNumberScheduled": w.replicas, "numberAvailable": w.ready},
                }));
                ("DaemonSet", w.name.to_string())
            }
        };
        for r in 0..w.replicas {
            let name = match owner_kind {
                "StatefulSet" => format!("{}-{r}", w.name),
                "DaemonSet" => format!("{}-{}", w.name, suffix(&format!("{}{r}", w.name), 5)),
                _ => format!("{owner_name}-{}", suffix(&format!("{owner_name}{r}"), 5)),
            };
            let state = match (w.name, r) {
                ("payment-worker", _) => PodState::CrashLoop,
                ("checkout", 1) => PodState::Pending,
                _ => PodState::Running,
            };
            let node = NODES[(wi + r as usize) % NODES.len()];
            let restarts = match state {
                PodState::CrashLoop => 27,
                _ => ((wi * 7 + r as usize * 3) % 5) as i64,
            };
            out.push(pod(
                &name,
                w.namespace,
                &labels,
                owner_kind,
                &owner_name,
                &container(w.image),
                node,
                state,
                restarts,
                age.min(9 * DAY) - r * 60,
            ));
        }
    }

    // A finished job and the cron job that made it.
    let job_labels = json!({"app": "db-backup"});
    out.push(json!({
        "apiVersion": "batch/v1", "kind": "CronJob",
        "metadata": meta("db-backup", Some("payments"), 63 * DAY, job_labels.clone()),
        "spec": {"schedule": "0 3 * * *", "suspend": false, "jobTemplate": {"spec": {"template": {"spec": {"containers": [{"name": "backup", "image": "ghcr.io/acme/pg-backup:1.4"}]}}}}},
        "status": {"lastScheduleTime": ago(5 * 60)},
    }));
    let job = format!("db-backup-{}", 29_000_000 + 180);
    let mut job_meta = meta(&job, Some("payments"), 5 * 60, job_labels.clone());
    job_meta["ownerReferences"] = json!([{"apiVersion": "batch/v1", "kind": "CronJob", "name": "db-backup", "uid": "uid-db-backup", "controller": true}]);
    out.push(json!({
        "apiVersion": "batch/v1", "kind": "Job", "metadata": job_meta,
        "spec": {"completions": 1, "parallelism": 1, "template": {"spec": {"containers": [{"name": "backup", "image": "ghcr.io/acme/pg-backup:1.4"}]}}},
        "status": {"succeeded": 1, "startTime": ago(5 * 60), "completionTime": ago(5 * 60 - 2), "conditions": [{"type": "Complete", "status": "True"}]},
    }));
    out.push(pod(
        &format!("{job}-{}", suffix(&job, 5)),
        "payments",
        &job_labels,
        "Job",
        &job,
        &json!({"name": "backup", "image": "ghcr.io/acme/pg-backup:1.4"}),
        "node-b",
        PodState::Completed,
        0,
        5 * 60,
    ));

    for w in WORKLOADS.iter().filter(|w| w.port.is_some()) {
        let port = w.port.unwrap_or_default();
        out.push(json!({
            "apiVersion": "v1", "kind": "Service",
            "metadata": meta(w.name, Some(w.namespace), w.age_days * DAY, json!({"app": w.name})),
            "spec": {
                "type": if w.name == "api-gateway" { "LoadBalancer" } else { "ClusterIP" },
                "clusterIP": format!("10.43.{}.{}", w.age_days % 200, port % 250),
                "selector": {"app": w.name},
                "ports": [{"name": "http", "port": port, "targetPort": port, "protocol": "TCP"}],
            },
            "status": if w.name == "api-gateway" { json!({"loadBalancer": {"ingress": [{"ip": "203.0.113.40"}]}}) } else { json!({}) },
        }));
    }
    for (name, ns, host, svc) in [
        ("storefront", "web", "shop.example.com", "storefront"),
        ("api", "web", "api.example.com", "api-gateway"),
        ("grafana", "monitoring", "grafana.example.com", "grafana"),
    ] {
        out.push(json!({
            "apiVersion": "networking.k8s.io/v1", "kind": "Ingress",
            "metadata": meta(name, Some(ns), 30 * DAY, json!({})),
            "spec": {"ingressClassName": "nginx", "rules": [{"host": host, "http": {"paths": [{"path": "/", "pathType": "Prefix", "backend": {"service": {"name": svc, "port": {"number": 80}}}}]}}]},
            "status": {"loadBalancer": {"ingress": [{"ip": "203.0.113.40"}]}},
        }));
    }
    out.push(json!({
        "apiVersion": "networking.k8s.io/v1", "kind": "IngressClass",
        "metadata": meta("nginx", None, 210 * DAY, json!({})),
        "spec": {"controller": "k8s.io/ingress-nginx"},
    }));

    for (name, ns, keys) in [
        ("kube-root-ca.crt", "default", vec!["ca.crt"]),
        ("api-gateway-config", "web", vec!["routes.yaml", "limits.yaml"]),
        ("storefront-env", "web", vec!["API_URL", "FEATURE_FLAGS", "LOCALE"]),
        ("checkout-config", "payments", vec!["application.yaml"]),
        ("argocd-cm", "argocd", vec!["url", "resource.exclusions"]),
        ("argocd-rbac-cm", "argocd", vec!["policy.csv"]),
        (
            "grafana-dashboards",
            "monitoring",
            vec!["cluster.json", "nodes.json", "pods.json"],
        ),
        ("prometheus-rules", "monitoring", vec!["alerts.yaml"]),
        ("coredns", "kube-system", vec!["Corefile"]),
    ] {
        let data: serde_json::Map<String, Value> = keys.iter().map(|k| (k.to_string(), json!("…"))).collect();
        out.push(json!({"apiVersion": "v1", "kind": "ConfigMap", "metadata": meta(name, Some(ns), 30 * DAY, json!({})), "data": data}));
    }
    for (name, ns, kind) in [
        ("postgres-credentials", "payments", "Opaque"),
        ("stripe-api-key", "payments", "Opaque"),
        ("storefront-tls", "web", "kubernetes.io/tls"),
        ("api-tls", "web", "kubernetes.io/tls"),
        ("argocd-secret", "argocd", "Opaque"),
        ("grafana-admin", "monitoring", "Opaque"),
        ("registry-pull", "web", "kubernetes.io/dockerconfigjson"),
    ] {
        out.push(json!({
            "apiVersion": "v1", "kind": "Secret",
            "metadata": meta(name, Some(ns), 30 * DAY, json!({})),
            "type": kind, "data": {"value": "ZGVtbw=="},
        }));
    }
    for (name, ns, size, class) in [
        ("data-postgres-0", "payments", "50Gi", "local-path"),
        ("data-postgres-1", "payments", "50Gi", "local-path"),
        ("prometheus-data", "monitoring", "100Gi", "local-path"),
    ] {
        let pv = format!("pvc-{}", suffix(name, 12));
        out.push(json!({
            "apiVersion": "v1", "kind": "PersistentVolumeClaim",
            "metadata": meta(name, Some(ns), 60 * DAY, json!({})),
            "spec": {"accessModes": ["ReadWriteOnce"], "storageClassName": class, "volumeName": pv, "resources": {"requests": {"storage": size}}},
            "status": {"phase": "Bound", "capacity": {"storage": size}},
        }));
        out.push(json!({
            "apiVersion": "v1", "kind": "PersistentVolume",
            "metadata": meta(&pv, None, 60 * DAY, json!({})),
            "spec": {"capacity": {"storage": size}, "accessModes": ["ReadWriteOnce"], "persistentVolumeReclaimPolicy": "Delete", "storageClassName": class, "claimRef": {"namespace": ns, "name": name}},
            "status": {"phase": "Bound"},
        }));
    }
    out.push(json!({
        "apiVersion": "storage.k8s.io/v1", "kind": "StorageClass",
        "metadata": meta("local-path", None, 210 * DAY, json!({})),
        "provisioner": "rancher.io/local-path", "reclaimPolicy": "Delete", "volumeBindingMode": "WaitForFirstConsumer",
    }));
    for (ns, _) in NAMESPACES {
        out.push(json!({"apiVersion": "v1", "kind": "ServiceAccount", "metadata": meta("default", Some(ns), 30 * DAY, json!({}))}));
    }
    for name in ["cluster-admin", "admin", "edit", "view"] {
        out.push(json!({
            "apiVersion": "rbac.authorization.k8s.io/v1", "kind": "ClusterRole",
            "metadata": meta(name, None, 210 * DAY, json!({})),
            "rules": [{"apiGroups": ["*"], "resources": ["*"], "verbs": ["*"]}],
        }));
    }
    out.push(json!({
        "apiVersion": "rbac.authorization.k8s.io/v1", "kind": "ClusterRoleBinding",
        "metadata": meta("cluster-admin", None, 210 * DAY, json!({})),
        "roleRef": {"apiGroup": "rbac.authorization.k8s.io", "kind": "ClusterRole", "name": "cluster-admin"},
        "subjects": [{"kind": "Group", "name": "system:masters"}],
    }));
    out.push(json!({
        "apiVersion": "autoscaling/v2", "kind": "HorizontalPodAutoscaler",
        "metadata": meta("api-gateway", Some("web"), 30 * DAY, json!({})),
        "spec": {"scaleTargetRef": {"apiVersion": "apps/v1", "kind": "Deployment", "name": "api-gateway"}, "minReplicas": 2, "maxReplicas": 10,
                 "metrics": [{"type": "Resource", "resource": {"name": "cpu", "target": {"type": "Utilization", "averageUtilization": 70}}}]},
        "status": {"currentReplicas": 3, "desiredReplicas": 3},
    }));

    let events = [
        (
            "Warning",
            "BackOff",
            "payments",
            "Pod",
            "payment-worker",
            "Back-off restarting failed container payment-worker",
            27,
            2,
        ),
        (
            "Warning",
            "FailedScheduling",
            "payments",
            "Pod",
            "checkout",
            "0/3 nodes are available: 3 Insufficient memory.",
            4,
            12,
        ),
        (
            "Normal",
            "Scheduled",
            "payments",
            "Pod",
            "db-backup",
            "Successfully assigned payments/db-backup to node-b",
            1,
            300,
        ),
        (
            "Normal",
            "Pulled",
            "web",
            "Pod",
            "storefront",
            "Container image \"ghcr.io/acme/storefront:5.2.1\" already present on machine",
            1,
            40,
        ),
        (
            "Normal",
            "ScalingReplicaSet",
            "web",
            "Deployment",
            "api-gateway",
            "Scaled up replica set api-gateway to 3",
            1,
            90,
        ),
        (
            "Normal",
            "SuccessfulCreate",
            "payments",
            "Job",
            "db-backup",
            "Created pod: db-backup",
            1,
            300,
        ),
    ];
    for (i, (kind, reason, ns, obj_kind, obj, message, count, mins)) in events.into_iter().enumerate() {
        out.push(json!({
            "apiVersion": "v1", "kind": "Event",
            "metadata": meta(&format!("{obj}.{}", suffix(&format!("event{i}"), 8)), Some(ns), mins, json!({})),
            "type": kind, "reason": reason, "message": message, "count": count,
            "involvedObject": {"kind": obj_kind, "name": obj, "namespace": ns},
            "source": {"component": "kubelet"},
            "firstTimestamp": ago(mins + 60), "lastTimestamp": ago(mins),
        }));
    }

    out.push(json!({
        "apiVersion": "apiextensions.k8s.io/v1", "kind": "CustomResourceDefinition",
        "metadata": meta("applications.argoproj.io", None, 120 * DAY, json!({})),
        "spec": {
            "group": "argoproj.io", "scope": "Namespaced",
            "names": {"kind": "Application", "plural": "applications", "singular": "application"},
            "versions": [{"name": "v1alpha1", "served": true, "storage": true, "additionalPrinterColumns": [
                {"name": "Sync Status", "type": "string", "jsonPath": ".status.sync.status"},
                {"name": "Health Status", "type": "string", "jsonPath": ".status.health.status"},
            ]}],
        },
    }));
    for (name, health) in [
        ("storefront", "Healthy"),
        ("payments", "Degraded"),
        ("monitoring", "Healthy"),
    ] {
        out.push(json!({
            "apiVersion": "argoproj.io/v1alpha1", "kind": "Application",
            "metadata": meta(name, Some("argocd"), 90 * DAY, json!({})),
            "spec": {"project": "default", "destination": {"namespace": name}},
            "status": {"sync": {"status": "Synced"}, "health": {"status": health}},
        }));
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn pod(
    name: &str,
    namespace: &str,
    labels: &Value,
    owner_kind: &str,
    owner: &str,
    container: &Value,
    node: &str,
    state: PodState,
    restarts: i64,
    age: i64,
) -> Value {
    let mut m = meta(name, Some(namespace), age, labels.clone());
    let api_version = match owner_kind {
        "Job" => "batch/v1",
        _ => "apps/v1",
    };
    m["ownerReferences"] = json!([{"apiVersion": api_version, "kind": owner_kind, "name": owner, "uid": format!("uid-{owner}"), "controller": true}]);
    let cname = container["name"].clone();
    let image = container["image"].clone();
    let (phase, ready, cstate, node_name) = match state {
        PodState::Running => ("Running", true, json!({"running": {"startedAt": ago(age)}}), Some(node)),
        PodState::CrashLoop => (
            "Running",
            false,
            json!({"waiting": {"reason": "CrashLoopBackOff", "message": "back-off 5m0s restarting failed container"}}),
            Some(node),
        ),
        PodState::Pending => (
            "Pending",
            false,
            json!({"waiting": {"reason": "ContainerCreating"}}),
            None,
        ),
        PodState::Completed => (
            "Succeeded",
            false,
            json!({"terminated": {"reason": "Completed", "exitCode": 0, "finishedAt": ago(age - 2)}}),
            Some(node),
        ),
    };
    let mut spec = json!({"containers": [container], "restartPolicy": if matches!(state, PodState::Completed) { "Never" } else { "Always" }});
    if let Some(n) = node_name {
        spec["nodeName"] = json!(n);
    }
    if container.get("volumeMounts").is_some() {
        spec["volumes"] = json!([{"name": "config", "configMap": {"name": format!("{}-config", container["name"].as_str().unwrap_or_default())}}]);
    }
    let ready_status = if ready { "True" } else { "False" };
    let mut status = json!({
        "phase": phase,
        "qosClass": "Burstable",
        "conditions": [
            {"type": "PodScheduled", "status": if node_name.is_some() { "True" } else { "False" }},
            {"type": "Ready", "status": ready_status},
            {"type": "ContainersReady", "status": ready_status},
        ],
        "containerStatuses": [{
            "name": cname, "image": image, "ready": ready, "restartCount": restarts,
            "started": ready, "state": cstate,
        }],
    });
    // The two services that call each other through the mesh run as accounts of their own.
    let account = ["storefront", "api-gateway"]
        .into_iter()
        .find(|w| name.starts_with(w))
        .unwrap_or("default");
    spec["serviceAccountName"] = json!(account);
    // The gateway runs with a mesh sidecar, so the demo has pods with several containers.
    if name.starts_with("api-gateway") && matches!(state, PodState::Running) {
        let proxy = json!({"name": "istio-proxy", "image": "docker.io/istio/proxyv2:1.24.0"});
        spec["containers"]
            .as_array_mut()
            .expect("containers")
            .push(proxy.clone());
        spec["initContainers"] = json!([{"name": "istio-init", "image": "docker.io/istio/proxyv2:1.24.0"}]);
        status["containerStatuses"]
            .as_array_mut()
            .expect("statuses")
            .push(json!({
                "name": "istio-proxy", "image": proxy["image"], "ready": true, "restartCount": 0,
                "started": true, "state": {"running": {"startedAt": ago(age)}},
            }));
        status["initContainerStatuses"] = json!([{
            "name": "istio-init", "image": proxy["image"], "ready": true, "restartCount": 0,
            "state": {"terminated": {"reason": "Completed", "exitCode": 0, "finishedAt": ago(age)}},
        }]);
    }
    if node_name.is_some() {
        let ip = format!("10.42.{}.{}", name.len() % 3, 10 + name.len() * 3 % 200);
        status["podIPs"] = json!([{"ip": ip}]);
        status["podIP"] = json!(ip);
        status["hostIP"] = json!("192.168.10.11");
    }
    json!({"apiVersion": "v1", "kind": "Pod", "metadata": m, "spec": spec, "status": status})
}

fn metrics() -> Metrics {
    let mut m = Metrics {
        available: Some(true),
        updated: Some(jiff::Timestamp::UNIX_EPOCH),
        ..Default::default()
    };
    for (i, node) in NODES.iter().enumerate() {
        m.nodes.insert(
            node.to_string(),
            Usage {
                cpu: 900.0 + 650.0 * i as f64,
                memory: (9 + 4 * i) as f64 * 1024.0 * 1024.0 * 1024.0,
            },
        );
    }
    // Half an hour of history that ends at today's totals, so the graphs have something to show.
    let (cpu, memory) = m
        .nodes
        .values()
        .fold((0.0, 0.0), |(c, mem), u| (c + u.cpu, mem + u.memory));
    for i in 0..crate::k8s::conn::METRICS_HISTORY {
        let t = i as f64;
        let wave = 0.85 + 0.12 * (t / 7.0).sin() + 0.05 * (t / 2.3).cos();
        let drift = 0.9 + 0.1 * t / crate::k8s::conn::METRICS_HISTORY as f64;
        m.history.push_back(Usage {
            cpu: cpu * wave * drift,
            memory: memory * (0.93 + 0.07 * t / crate::k8s::conn::METRICS_HISTORY as f64 + 0.01 * (t / 5.0).sin()),
        });
    }
    for obj in objects_json()
        .iter()
        .filter(|o| o["kind"] == "Pod" && o["status"]["phase"] == "Running")
    {
        let ns = obj["metadata"]["namespace"].as_str().unwrap_or_default().to_string();
        let name = obj["metadata"]["name"].as_str().unwrap_or_default().to_string();
        let seed = name.len() as f64;
        m.pods.insert(
            (ns, name),
            Usage {
                cpu: 2.0 + (seed * 7.0) % 180.0,
                memory: (24.0 + (seed * 13.0) % 400.0) * 1024.0 * 1024.0,
            },
        );
    }
    m
}
