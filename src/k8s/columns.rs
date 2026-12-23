//! Table columns for each resource kind, matching what Lens lists.

use std::cmp::Ordering;

use kube::api::DynamicObject;
use serde_json::Value;

use super::conn::Metrics;
use super::util::{self, Health, arr_at, i64_at, str_at, vi64, vstr};

#[derive(Debug, Clone)]
pub enum SortKey {
    Text(String),
    Num(f64),
    Time(Option<jiff::Timestamp>),
}

impl SortKey {
    pub fn compare(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Num(a), Self::Num(b)) => a.partial_cmp(b).unwrap_or(Ordering::Equal),
            (Self::Text(a), Self::Text(b)) => natural_cmp(a, b),
            (Self::Time(a), Self::Time(b)) => a.cmp(b),
            (Self::Num(_), _) | (Self::Time(_), Self::Text(_)) => Ordering::Less,
            (_, Self::Num(_)) | (Self::Text(_), Self::Time(_)) => Ordering::Greater,
        }
    }
}

/// Compares strings so that `pod-2` sorts before `pod-10`.
fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (a.as_bytes(), b.as_bytes());
    loop {
        match (a.first(), b.first()) {
            (None, None) => return Ordering::Equal,
            (None, _) => return Ordering::Less,
            (_, None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let na = a.iter().take_while(|c| c.is_ascii_digit()).count();
                let nb = b.iter().take_while(|c| c.is_ascii_digit()).count();
                let (da, db) = (&a[..na], &b[..nb]);
                let ord = trim_zeros(da)
                    .len()
                    .cmp(&trim_zeros(db).len())
                    .then(trim_zeros(da).cmp(trim_zeros(db)));
                if ord != Ordering::Equal {
                    return ord;
                }
                a = &a[na..];
                b = &b[nb..];
            }
            (Some(x), Some(y)) => {
                let ord = x.to_ascii_lowercase().cmp(&y.to_ascii_lowercase());
                if ord != Ordering::Equal {
                    return ord;
                }
                a = &a[1..];
                b = &b[1..];
            }
        }
    }
}

fn trim_zeros(d: &[u8]) -> &[u8] {
    let n = d.iter().take_while(|c| **c == b'0').count();
    &d[n.min(d.len().saturating_sub(1))..]
}

#[derive(Debug, Clone)]
pub struct Cell {
    pub text: String,
    pub sort: SortKey,
    pub health: Option<Health>,
    /// For a pod's Containers column: one entry per container, drawn as coloured boxes.
    pub marks: Vec<util::ContainerMark>,
}

impl Cell {
    pub fn text(text: impl Into<String>) -> Self {
        let text = text.into();
        Self {
            sort: SortKey::Text(text.clone()),
            text,
            health: None,
            marks: Vec::new(),
        }
    }

    pub fn num(text: impl Into<String>, value: f64) -> Self {
        Self {
            text: text.into(),
            sort: SortKey::Num(value),
            health: None,
            marks: Vec::new(),
        }
    }

    pub fn status(text: impl Into<String>) -> Self {
        let text = text.into();
        let health = util::status_health(&text);
        Self {
            sort: SortKey::Text(text.clone()),
            text,
            health: Some(health),
            marks: Vec::new(),
        }
    }

    pub fn with_marks(mut self, marks: Vec<util::ContainerMark>) -> Self {
        self.marks = marks;
        self
    }

    pub fn with_health(mut self, health: Health) -> Self {
        self.health = Some(health);
        self
    }
}

pub struct Ctx<'a> {
    pub metrics: &'a Metrics,
}

type ValueFn = Box<dyn Fn(&DynamicObject, &Ctx) -> Cell + Send + Sync>;

pub struct ColumnDef {
    pub title: String,
    pub width: f32,
    pub value: ValueFn,
    pub timed: bool,
}

fn col(title: &str, width: f32, f: impl Fn(&DynamicObject, &Ctx) -> Cell + Send + Sync + 'static) -> ColumnDef {
    ColumnDef {
        title: title.to_string(),
        width,
        value: Box::new(f),
        timed: false,
    }
}

impl ColumnDef {
    fn timed(mut self) -> Self {
        self.timed = true;
        self
    }
}

fn age_col() -> ColumnDef {
    col("Age", 58.0, |o, _| {
        let secs = util::age_seconds(o).unwrap_or(0);
        Cell::num(util::human_duration(secs), -(secs as f64))
    })
    .timed()
}

fn count(n: usize) -> Cell {
    Cell::num(n.to_string(), n as f64)
}

fn opt_num(v: Option<i64>) -> Cell {
    match v {
        Some(n) => Cell::num(n.to_string(), n as f64),
        None => Cell::num("", -1.0),
    }
}

fn ratio(ready: i64, desired: i64) -> Cell {
    let health = if ready >= desired { Health::Ok } else { Health::Pending };
    Cell::num(format!("{ready}/{desired}"), ready as f64 / desired.max(1) as f64).with_health(health)
}

fn conditions_cell(o: &DynamicObject) -> Cell {
    let names: Vec<&str> = arr_at(o, "/status/conditions")
        .iter()
        .filter(|c| vstr(c, "/status") == "True")
        .map(|c| vstr(c, "/type"))
        .collect();
    let failing = arr_at(o, "/status/conditions").iter().any(|c| {
        let t = vstr(c, "/type");
        let s = vstr(c, "/status");
        (t == "Failed" && s == "True") || ((t == "Available" || t == "Ready") && s == "False")
    });
    let health = if failing { Health::Error } else { Health::Ok };
    Cell::text(names.join(" ")).with_health(health)
}

/// The columns between Name/Namespace and Age for one kind.
fn kind_columns(key: &str) -> Vec<ColumnDef> {
    match key {
        "Pod" => vec![
            col("Containers", 100.0, |o, _| {
                let s = util::pod_summary(o);
                ratio(s.ready, s.total).with_marks(util::pod_container_marks(o))
            }),
            col("CPU", 64.0, |o, ctx| {
                match ctx.metrics.pods.get(&(util::namespace(o).into(), util::name(o).into())) {
                    Some(u) => Cell::num(util::fmt_cpu(u.cpu), u.cpu),
                    None => Cell::num("", -1.0),
                }
            }),
            col("Memory", 80.0, |o, ctx| {
                match ctx.metrics.pods.get(&(util::namespace(o).into(), util::name(o).into())) {
                    Some(u) => Cell::num(util::fmt_bytes(u.memory), u.memory),
                    None => Cell::num("", -1.0),
                }
            }),
            col("Restarts", 72.0, |o, _| {
                let n = util::pod_summary(o).restarts;
                let c = Cell::num(n.to_string(), n as f64);
                if n > 0 { c.with_health(Health::Warning) } else { c }
            }),
            col("Controlled By", 104.0, |o, _| {
                Cell::text(util::controlled_by(o).map(|(k, _)| k).unwrap_or_default())
            }),
            col("Node", 124.0, |o, _| Cell::text(str_at(o, "/spec/nodeName"))),
            col("QoS", 90.0, |o, _| Cell::text(str_at(o, "/status/qosClass"))),
        ],
        "Deployment.apps" | "StatefulSet.apps" => vec![
            col("Pods", 70.0, |o, _| {
                ratio(
                    i64_at(o, "/status/readyReplicas").unwrap_or(0),
                    i64_at(o, "/spec/replicas").unwrap_or(1),
                )
            }),
            col("Replicas", 70.0, |o, _| opt_num(i64_at(o, "/spec/replicas"))),
            col("Conditions", 160.0, |o, _| conditions_cell(o)),
        ],
        "DaemonSet.apps" => vec![
            col("Pods", 70.0, |o, _| {
                ratio(
                    i64_at(o, "/status/numberReady").unwrap_or(0),
                    i64_at(o, "/status/desiredNumberScheduled").unwrap_or(0),
                )
            }),
            col("Node Selector", 200.0, |o, _| {
                Cell::text(util::selector_text(util::get(o, "/spec/template/spec/nodeSelector")))
            }),
        ],
        "ReplicaSet.apps" | "ReplicationController" => vec![
            col("Desired", 70.0, |o, _| opt_num(i64_at(o, "/spec/replicas"))),
            col("Current", 70.0, |o, _| opt_num(i64_at(o, "/status/replicas"))),
            col("Ready", 70.0, |o, _| {
                opt_num(Some(i64_at(o, "/status/readyReplicas").unwrap_or(0)))
            }),
        ],
        "Job.batch" => vec![
            col("Completions", 100.0, |o, _| {
                ratio(
                    i64_at(o, "/status/succeeded").unwrap_or(0),
                    i64_at(o, "/spec/completions").unwrap_or(1),
                )
            }),
            col("Conditions", 120.0, |o, _| conditions_cell(o)),
        ],
        "CronJob.batch" => vec![
            col("Schedule", 120.0, |o, _| Cell::text(str_at(o, "/spec/schedule"))),
            col("Suspend", 70.0, |o, _| {
                let s = util::get(o, "/spec/suspend").and_then(Value::as_bool).unwrap_or(false);
                Cell::text(if s { "True" } else { "False" })
            }),
            col("Active", 60.0, |o, _| count(arr_at(o, "/status/active").len())),
            col("Last Schedule", 110.0, |o, _| {
                let t = str_at(o, "/status/lastScheduleTime");
                let secs = util::age_of_rfc3339(t).unwrap_or(i64::MAX);
                Cell::num(util::ago(t), -(secs as f64))
            })
            .timed(),
        ],
        "ConfigMap" => vec![col("Keys", 260.0, |o, _| {
            let keys: Vec<String> = ["/data", "/binaryData"]
                .iter()
                .filter_map(|p| util::get(o, p).and_then(Value::as_object))
                .flat_map(|m| m.keys().cloned())
                .collect();
            Cell::text(keys.join(", "))
        })],
        "Secret" => vec![
            col("Keys", 220.0, |o, _| {
                let keys: Vec<String> = util::get(o, "/data")
                    .and_then(Value::as_object)
                    .map(|m| m.keys().cloned().collect())
                    .unwrap_or_default();
                Cell::text(keys.join(", "))
            }),
            col("Type", 200.0, |o, _| Cell::text(str_at(o, "/type"))),
        ],
        "HorizontalPodAutoscaler.autoscaling" => vec![
            col("Metrics", 200.0, |o, _| Cell::text(hpa_metrics(o))),
            col("Min Pods", 70.0, |o, _| {
                opt_num(i64_at(o, "/spec/minReplicas").or(Some(1)))
            }),
            col("Max Pods", 70.0, |o, _| opt_num(i64_at(o, "/spec/maxReplicas"))),
            col("Replicas", 70.0, |o, _| opt_num(i64_at(o, "/status/currentReplicas"))),
            col("Target", 160.0, |o, _| {
                Cell::text(format!(
                    "{}/{}",
                    str_at(o, "/spec/scaleTargetRef/kind"),
                    str_at(o, "/spec/scaleTargetRef/name")
                ))
            }),
        ],
        "PodDisruptionBudget.policy" => vec![
            col("Min Available", 100.0, |o, _| {
                Cell::text(scalar(util::get(o, "/spec/minAvailable")))
            }),
            col("Max Unavailable", 110.0, |o, _| {
                Cell::text(scalar(util::get(o, "/spec/maxUnavailable")))
            }),
            col("Current Healthy", 110.0, |o, _| {
                opt_num(i64_at(o, "/status/currentHealthy"))
            }),
            col("Desired Healthy", 110.0, |o, _| {
                opt_num(i64_at(o, "/status/desiredHealthy"))
            }),
        ],
        "PriorityClass.scheduling.k8s.io" => vec![
            col("Value", 100.0, |o, _| opt_num(i64_at(o, "/value"))),
            col("Global Default", 110.0, |o, _| {
                Cell::text(scalar(util::get(o, "/globalDefault")))
            }),
        ],
        "RuntimeClass.node.k8s.io" => vec![col("Handler", 140.0, |o, _| Cell::text(str_at(o, "/handler")))],
        "Lease.coordination.k8s.io" => vec![col("Holder", 260.0, |o, _| {
            Cell::text(str_at(o, "/spec/holderIdentity"))
        })],
        "MutatingWebhookConfiguration.admissionregistration.k8s.io"
        | "ValidatingWebhookConfiguration.admissionregistration.k8s.io" => {
            vec![col("Webhooks", 90.0, |o, _| count(arr_at(o, "/webhooks").len()))]
        }
        "Service" => vec![
            col("Type", 100.0, |o, _| Cell::text(str_at(o, "/spec/type"))),
            col("Cluster IP", 120.0, |o, _| Cell::text(str_at(o, "/spec/clusterIP"))),
            col("Ports", 180.0, |o, _| Cell::text(service_ports(o))),
            col("External IP", 140.0, |o, _| {
                let mut ips: Vec<String> = arr_at(o, "/status/loadBalancer/ingress")
                    .iter()
                    .map(|i| {
                        let ip = vstr(i, "/ip");
                        if ip.is_empty() {
                            vstr(i, "/hostname").to_string()
                        } else {
                            ip.to_string()
                        }
                    })
                    .collect();
                ips.extend(
                    arr_at(o, "/spec/externalIPs")
                        .iter()
                        .filter_map(|v| v.as_str().map(String::from)),
                );
                Cell::text(ips.join(", "))
            }),
            col("Selector", 200.0, |o, _| {
                Cell::text(util::selector_text(util::get(o, "/spec/selector")))
            }),
        ],
        "Endpoints" => vec![col("Endpoints", 320.0, |o, _| {
            let mut out = Vec::new();
            for subset in arr_at(o, "/subsets") {
                let ports: Vec<i64> = util::varr(subset, "/ports")
                    .iter()
                    .filter_map(|p| vi64(p, "/port"))
                    .collect();
                for addr in util::varr(subset, "/addresses") {
                    for port in &ports {
                        out.push(format!("{}:{port}", vstr(addr, "/ip")));
                    }
                }
            }
            Cell::text(out.join(", "))
        })],
        "EndpointSlice.discovery.k8s.io" => vec![
            col("Address Type", 100.0, |o, _| Cell::text(str_at(o, "/addressType"))),
            col("Ports", 120.0, |o, _| {
                let ports: Vec<String> = arr_at(o, "/ports")
                    .iter()
                    .filter_map(|p| vi64(p, "/port"))
                    .map(|p| p.to_string())
                    .collect();
                Cell::text(ports.join(", "))
            }),
            col("Endpoints", 240.0, |o, _| {
                let addrs: Vec<String> = arr_at(o, "/endpoints")
                    .iter()
                    .flat_map(|e| {
                        util::varr(e, "/addresses")
                            .iter()
                            .filter_map(|a| a.as_str().map(String::from))
                    })
                    .collect();
                Cell::text(addrs.join(", "))
            }),
        ],
        "Ingress.networking.k8s.io" => vec![
            col("Load Balancers", 160.0, |o, _| {
                let lbs: Vec<String> = arr_at(o, "/status/loadBalancer/ingress")
                    .iter()
                    .map(|i| format!("{}{}", vstr(i, "/ip"), vstr(i, "/hostname")))
                    .collect();
                Cell::text(lbs.join(", "))
            }),
            col("Rules", 320.0, |o, _| {
                let mut rules = Vec::new();
                for rule in arr_at(o, "/spec/rules") {
                    let host = vstr(rule, "/host");
                    for path in util::varr(rule, "/http/paths") {
                        let svc = vstr(path, "/backend/service/name");
                        rules.push(format!(
                            "{}{} -> {svc}",
                            if host.is_empty() { "*" } else { host },
                            vstr(path, "/path")
                        ));
                    }
                }
                Cell::text(rules.join(", "))
            }),
        ],
        "IngressClass.networking.k8s.io" => vec![col("Controller", 240.0, |o, _| {
            Cell::text(str_at(o, "/spec/controller"))
        })],
        "NetworkPolicy.networking.k8s.io" => vec![col("Policy Types", 160.0, |o, _| {
            let types: Vec<&str> = arr_at(o, "/spec/policyTypes")
                .iter()
                .filter_map(Value::as_str)
                .collect();
            Cell::text(types.join(", "))
        })],
        "PersistentVolumeClaim" => vec![
            col("Storage Class", 140.0, |o, _| {
                Cell::text(str_at(o, "/spec/storageClassName"))
            }),
            col("Size", 80.0, |o, _| {
                let q = str_at(o, "/spec/resources/requests/storage");
                Cell::num(q, util::bytes(q))
            }),
            col("Status", 80.0, |o, _| Cell::status(str_at(o, "/status/phase"))),
        ],
        "PersistentVolume" => vec![
            col("Storage Class", 140.0, |o, _| {
                Cell::text(str_at(o, "/spec/storageClassName"))
            }),
            col("Capacity", 80.0, |o, _| {
                let q = str_at(o, "/spec/capacity/storage");
                Cell::num(q, util::bytes(q))
            }),
            col("Claim", 220.0, |o, _| {
                Cell::text(format!(
                    "{}/{}",
                    str_at(o, "/spec/claimRef/namespace"),
                    str_at(o, "/spec/claimRef/name")
                ))
            }),
            col("Status", 80.0, |o, _| Cell::status(str_at(o, "/status/phase"))),
        ],
        "StorageClass.storage.k8s.io" => vec![
            col("Provisioner", 220.0, |o, _| Cell::text(str_at(o, "/provisioner"))),
            col("Reclaim Policy", 110.0, |o, _| Cell::text(str_at(o, "/reclaimPolicy"))),
            col("Default", 70.0, |o, _| {
                let default = o
                    .metadata
                    .annotations
                    .as_ref()
                    .and_then(|a| a.get("storageclass.kubernetes.io/is-default-class"))
                    .is_some_and(|v| v == "true");
                Cell::text(if default { "Yes" } else { "" })
            }),
        ],
        "Namespace" => vec![
            col("Labels", 320.0, |o, _| Cell::text(util::labels_text(o))),
            col("Status", 90.0, |o, _| Cell::status(str_at(o, "/status/phase"))),
        ],
        "Node" => vec![
            col("CPU", 110.0, |o, ctx| {
                let cap = util::cpu_millis(str_at(o, "/status/allocatable/cpu"));
                match ctx.metrics.nodes.get(util::name(o)) {
                    Some(u) => usage_cell(u.cpu, cap, util::fmt_cpu(u.cpu)),
                    None => Cell::num(util::fmt_cpu(cap), -1.0),
                }
            }),
            col("Memory", 120.0, |o, ctx| {
                let cap = util::bytes(str_at(o, "/status/allocatable/memory"));
                match ctx.metrics.nodes.get(util::name(o)) {
                    Some(u) => usage_cell(u.memory, cap, util::fmt_bytes(u.memory)),
                    None => Cell::num(util::fmt_bytes(cap), -1.0),
                }
            }),
            col("Taints", 60.0, |o, _| count(arr_at(o, "/spec/taints").len())),
            col("Roles", 120.0, |o, _| Cell::text(node_roles(o))),
            col("Version", 140.0, |o, _| {
                Cell::text(str_at(o, "/status/nodeInfo/kubeletVersion"))
            }),
            col("Conditions", 140.0, |o, _| {
                let s = node_status(o);
                Cell::status(s)
            }),
        ],
        "Event" => vec![
            col("Type", 70.0, |o, _| {
                let t = str_at(o, "/type");
                let health = if t == "Warning" {
                    Health::Warning
                } else {
                    Health::Neutral
                };
                Cell::text(t).with_health(health)
            }),
            col("Message", 420.0, |o, _| Cell::text(str_at(o, "/message"))),
            col("Involved Object", 220.0, |o, _| {
                Cell::text(format!(
                    "{}: {}",
                    str_at(o, "/involvedObject/kind"),
                    str_at(o, "/involvedObject/name")
                ))
            }),
            col("Source", 140.0, |o, _| {
                let s = str_at(o, "/source/component");
                Cell::text(if s.is_empty() {
                    str_at(o, "/reportingComponent")
                } else {
                    s
                })
            }),
            col("Count", 60.0, |o, _| opt_num(i64_at(o, "/count").or(Some(1)))),
            col("Last Seen", 90.0, |o, _| {
                let time = event_time(o).parse::<jiff::Timestamp>().ok();
                Cell {
                    text: time
                        .map(|t| util::human_duration((util::now() - t).as_secs().max(0)))
                        .unwrap_or_default(),
                    sort: SortKey::Time(time),
                    health: None,
                    marks: Vec::new(),
                }
            })
            .timed(),
        ],
        "RoleBinding.rbac.authorization.k8s.io" | "ClusterRoleBinding.rbac.authorization.k8s.io" => vec![
            col("Role", 200.0, |o, _| {
                Cell::text(format!("{}/{}", str_at(o, "/roleRef/kind"), str_at(o, "/roleRef/name")))
            }),
            col("Bindings", 300.0, |o, _| {
                let subjects: Vec<&str> = arr_at(o, "/subjects").iter().map(|s| vstr(s, "/name")).collect();
                Cell::text(subjects.join(", "))
            }),
        ],
        super::kinds::CRD_KEY => vec![
            col("Resource", 160.0, |o, _| Cell::text(str_at(o, "/spec/names/kind"))),
            col("Group", 220.0, |o, _| Cell::text(str_at(o, "/spec/group"))),
            col("Version", 90.0, |o, _| {
                let v = arr_at(o, "/spec/versions")
                    .iter()
                    .find(|v| v.pointer("/storage").and_then(Value::as_bool) == Some(true))
                    .map(|v| vstr(v, "/name"))
                    .unwrap_or("");
                Cell::text(v)
            }),
            col("Scope", 100.0, |o, _| Cell::text(str_at(o, "/spec/scope"))),
        ],
        _ => Vec::new(),
    }
}

fn usage_cell(used: f64, capacity: f64, text: String) -> Cell {
    let pct = if capacity > 0.0 { used / capacity * 100.0 } else { 0.0 };
    let health = if pct > 90.0 {
        Health::Error
    } else if pct > 70.0 {
        Health::Warning
    } else {
        Health::Ok
    };
    Cell::num(format!("{text} ({pct:.0}%)"), pct).with_health(health)
}

fn scalar(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        // Lists (gateways, hosts, …) read as names separated by commas, not as JSON.
        Some(Value::Array(items)) => items.iter().map(|i| scalar(Some(i))).collect::<Vec<_>>().join(", "),
        Some(other) => other.to_string(),
    }
}

pub fn service_ports(o: &DynamicObject) -> String {
    arr_at(o, "/spec/ports")
        .iter()
        .map(|p| {
            let port = vi64(p, "/port").unwrap_or(0);
            let proto = vstr(p, "/protocol");
            let proto = if proto.is_empty() { "TCP" } else { proto };
            match vi64(p, "/nodePort") {
                Some(np) => format!("{port}:{np}/{proto}"),
                None => format!("{port}/{proto}"),
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn node_roles(o: &DynamicObject) -> String {
    let mut roles: Vec<String> = o
        .metadata
        .labels
        .iter()
        .flatten()
        .filter_map(|(k, _)| k.strip_prefix("node-role.kubernetes.io/").map(String::from))
        .collect();
    if let Some(role) = o.metadata.labels.as_ref().and_then(|l| l.get("kubernetes.io/role")) {
        roles.push(role.clone());
    }
    roles.sort();
    roles.dedup();
    roles.join(", ")
}

/// `Ready`, `NotReady` or `Unknown`, plus `SchedulingDisabled` for cordoned nodes.
pub fn node_status(o: &DynamicObject) -> String {
    let ready = arr_at(o, "/status/conditions")
        .iter()
        .find(|c| vstr(c, "/type") == "Ready")
        .map(|c| vstr(c, "/status"));
    let mut s = match ready {
        Some("True") => "Ready".to_string(),
        Some("False") => "NotReady".to_string(),
        _ => "Unknown".to_string(),
    };
    if util::get(o, "/spec/unschedulable").and_then(Value::as_bool) == Some(true) {
        s = if s == "Ready" {
            "SchedulingDisabled".into()
        } else {
            format!("{s},SchedulingDisabled")
        };
    }
    s
}

pub fn event_time(o: &DynamicObject) -> &str {
    for p in ["/lastTimestamp", "/eventTime", "/firstTimestamp"] {
        let t = str_at(o, p);
        if !t.is_empty() {
            return t;
        }
    }
    ""
}

/// Status column at the far right, for kinds where Lens shows one.
fn status_column(key: &str) -> Option<ColumnDef> {
    match key {
        "Pod" => Some(col("Status", 140.0, |o, _| Cell::status(util::pod_status(o)))),
        "Service" => Some(col("Status", 80.0, |o, _| {
            let lb = str_at(o, "/spec/type") == "LoadBalancer";
            let ready = !arr_at(o, "/status/loadBalancer/ingress").is_empty();
            Cell::status(if lb && !ready { "Pending" } else { "Active" })
        })),
        _ => None,
    }
}

/// Printer columns a CRD declares for its storage version, used for custom resource lists.
pub fn printer_columns(crd: &DynamicObject) -> Vec<ColumnDef> {
    let version = arr_at(crd, "/spec/versions")
        .iter()
        .find(|v| v.pointer("/storage").and_then(Value::as_bool) == Some(true));
    let Some(version) = version else { return Vec::new() };
    util::varr(version, "/additionalPrinterColumns")
        .iter()
        .filter(|c| vstr(c, "/name") != "Age")
        .map(|c| {
            let path = vstr(c, "/jsonPath").to_string();
            let ty = vstr(c, "/type").to_string();
            let timed = ty == "date";
            let column = col(vstr(c, "/name"), 130.0, move |o, _| {
                let value = json_path(&o.data, &path);
                let text = scalar(value.as_ref());
                match ty.as_str() {
                    "integer" | "number" => {
                        let n = value.as_ref().and_then(Value::as_f64).unwrap_or(0.0);
                        Cell::num(text, n)
                    }
                    "date" => {
                        let secs = util::age_of_rfc3339(&text).unwrap_or(i64::MAX);
                        Cell::num(util::ago(&text), -(secs as f64))
                    }
                    _ => Cell::text(text),
                }
            });
            if timed { column.timed() } else { column }
        })
        .collect()
}

/// Evaluates the JSONPath subset CRD printer columns use: `.a.b`, `[0]` and `[?(@.k=="v")]`.
pub fn json_path(root: &Value, path: &str) -> Option<Value> {
    let path = path.trim().trim_start_matches('{').trim_end_matches('}');
    let mut current = vec![root.clone()];
    let mut rest = path.trim_start_matches('$');
    while !rest.is_empty() {
        if let Some(r) = rest.strip_prefix('.') {
            // A backslash keeps the next character in the name, which is how a label or annotation
            // is reached: `.metadata.labels.topology\.kubernetes\.io/zone`.
            let mut field = String::new();
            let mut end = r.len();
            let mut chars = r.char_indices();
            while let Some((i, c)) = chars.next() {
                match c {
                    '\\' => field.extend(chars.next().map(|(_, escaped)| escaped)),
                    '.' | '[' => {
                        end = i;
                        break;
                    }
                    _ => field.push(c),
                }
            }
            current = current.iter().filter_map(|v| v.get(field.as_str()).cloned()).collect();
            rest = &r[end..];
        } else {
            let r = rest.strip_prefix('[')?;
            let end = r.find(']')?;
            let inner = &r[..end];
            rest = &r[end + 1..];
            if let Some(filter) = inner.strip_prefix("?(@.").and_then(|f| f.strip_suffix(')')) {
                let (field, expected) = filter.split_once("==")?;
                let expected = expected.trim().trim_matches(['"', '\'']);
                current = current
                    .iter()
                    .flat_map(|v| v.as_array().cloned().unwrap_or_default())
                    .filter(|item| item.get(field.trim()).map(|x| scalar(Some(x))).as_deref() == Some(expected))
                    .collect();
            } else if inner == "*" {
                current = current
                    .iter()
                    .flat_map(|v| v.as_array().cloned().unwrap_or_default())
                    .collect();
            } else if let Some(key) = ['\'', '"']
                .into_iter()
                .find_map(|quote| inner.strip_prefix(quote)?.strip_suffix(quote))
            {
                // `['a.b/c']`, the other way to name a field with dots in it.
                current = current.iter().filter_map(|v| v.get(key).cloned()).collect();
            } else {
                let index: usize = inner.parse().ok()?;
                current = current.iter().filter_map(|v| v.get(index).cloned()).collect();
            }
        }
    }
    match current.len() {
        0 => None,
        1 => current.pop(),
        _ => Some(Value::String(
            current.iter().map(|v| scalar(Some(v))).collect::<Vec<_>>().join(", "),
        )),
    }
}

/// Whether the kind has columns of its own here besides Name, Namespace and Age. One that has none
/// is listed with the printer columns of its CRD, when it is a custom resource: going by the API
/// group instead would take the Gateway API and the other CRDs under `k8s.io` for built-in kinds.
pub fn has_own_columns(key: &str) -> bool {
    !kind_columns(key).is_empty() || status_column(key).is_some()
}

/// Full column set for a list: Name, Namespace (when namespaced), kind columns, Age, Status.
pub fn columns_for(key: &str, namespaced: bool, crd: Option<&DynamicObject>) -> Vec<ColumnDef> {
    let mut cols = vec![col("Name", 280.0, |o, _| Cell::text(util::name(o)))];
    if namespaced {
        cols.push(col("Namespace", 130.0, |o, _| Cell::text(util::namespace(o))));
    }
    match crd {
        Some(crd) => cols.extend(printer_columns(crd)),
        None => cols.extend(kind_columns(key)),
    }
    if key != "Event" {
        cols.push(age_col());
    }
    cols.extend(status_column(key));
    cols
}

/// Default sort column index and direction for a kind (Events show newest first).
pub fn default_sort(key: &str, columns: &[ColumnDef]) -> (usize, bool) {
    if key == "Event"
        && let Some(i) = columns.iter().position(|c| c.title == "Last Seen")
    {
        return (i, false);
    }
    (0, false)
}

/// Configured and current metrics of an HPA as `(label, reading)` pairs, shared by table and drawer.
pub fn hpa_metric_entries(obj: &DynamicObject) -> Vec<(String, String)> {
    let specs = arr_at(obj, "/spec/metrics");
    if specs.is_empty() {
        // Fallback for autoscaling/v1 HPAs.
        return match i64_at(obj, "/spec/targetCPUUtilizationPercentage") {
            Some(target) => {
                let current = i64_at(obj, "/status/currentCPUUtilizationPercentage")
                    .map_or_else(|| "<unknown>".to_string(), |v| format!("{v}%"));
                vec![("cpu".to_string(), format!("{current}/{target}%"))]
            }
            None => Vec::new(),
        };
    }
    let currents = arr_at(obj, "/status/currentMetrics");
    specs
        .iter()
        .enumerate()
        .filter_map(|(idx, spec)| {
            let ty = vstr(spec, "/type");
            let (section, name_path) = match ty {
                "Resource" => ("resource", "/resource/name"),
                "ContainerResource" => ("containerResource", "/containerResource/name"),
                "Pods" => ("pods", "/pods/metric/name"),
                "Object" => ("object", "/object/metric/name"),
                "External" => ("external", "/external/metric/name"),
                _ => return None,
            };
            let name = vstr(spec, name_path);
            let target_base = format!("/{section}/target");
            let current = currents
                .iter()
                .find(|c| vstr(c, "/type") == ty && vstr(c, name_path) == name)
                .or_else(|| currents.get(idx).filter(|c| vstr(c, "/type") == ty));
            let cur_base = format!("/{section}/current");
            let reading = if let Some(target) = vi64(spec, &format!("{target_base}/averageUtilization")) {
                let cur = current
                    .and_then(|c| vi64(c, &format!("{cur_base}/averageUtilization")))
                    .map_or_else(|| "<unknown>".to_string(), |v| format!("{v}%"));
                format!("{cur}/{target}%")
            } else {
                let target = ["averageValue", "value"]
                    .iter()
                    .map(|k| vstr(spec, &format!("{target_base}/{k}")))
                    .find(|v| !v.is_empty())
                    .unwrap_or("–");
                let cur = current
                    .and_then(|c| {
                        ["averageValue", "value"]
                            .iter()
                            .map(|k| vstr(c, &format!("{cur_base}/{k}")))
                            .find(|v| !v.is_empty())
                    })
                    .unwrap_or("<unknown>");
                format!("{cur}/{target}")
            };
            let label = if name.is_empty() { ty } else { name };
            Some((label.to_string(), reading))
        })
        .collect()
}

/// Summarizes an HPA's configured and current metrics (e.g. `cpu: 45%/80%, memory: 60%/70%`).
fn hpa_metrics(obj: &DynamicObject) -> String {
    let parts: Vec<String> = hpa_metric_entries(obj)
        .into_iter()
        .map(|(name, reading)| format!("{name}: {reading}"))
        .collect();
    if parts.is_empty() {
        "–".to_string()
    } else {
        parts.join(", ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn last_seen_sorts_by_instant_even_when_displayed_ages_match() {
        let columns = columns_for("Event", true, None);
        let (index, ascending) = default_sort("Event", &columns);
        assert!(!ascending);
        let ctx = Ctx {
            metrics: &Metrics::default(),
        };
        let key = |name: &str, time: &str| {
            let obj = serde_json::from_value(json!({"metadata": {"name": name}, "eventTime": time})).unwrap();
            (columns[index].value)(&obj, &ctx).sort
        };
        let older = key("z", "2026-11-14T09:30:00Z");
        let newer = key("a", "2026-11-14T09:30:00.500000Z");
        assert_eq!(newer.compare(&older), Ordering::Greater);
        assert_eq!(older.compare(&key("missing", "")), Ordering::Greater);
    }

    #[test]
    fn lists_read_as_comma_separated_names() {
        let v = json!({"spec": {"hosts": ["a.example.com", "b.example.com"], "gateways": ["gw"]}});
        assert_eq!(
            scalar(json_path(&v, ".spec.hosts").as_ref()),
            "a.example.com, b.example.com"
        );
        assert_eq!(scalar(json_path(&v, ".spec.gateways").as_ref()), "gw");
    }

    #[test]
    fn json_path_subset() {
        let v = json!({"status": {"conditions": [
            {"type": "Synced", "status": "False"},
            {"type": "Ready", "status": "True"}
        ], "replicas": 3}, "spec": {"items": [{"name": "a"}, {"name": "b"}]}});
        assert_eq!(json_path(&v, ".status.replicas"), Some(json!(3)));
        assert_eq!(
            json_path(&v, ".status.conditions[?(@.type==\"Ready\")].status"),
            Some(json!("True"))
        );
        assert_eq!(json_path(&v, ".spec.items[1].name"), Some(json!("b")));
        assert_eq!(json_path(&v, ".spec.items[*].name"), Some(json!("a, b")));
        assert_eq!(json_path(&v, ".missing"), None);
    }

    #[test]
    fn json_path_reaches_names_with_dots_in_them() {
        let v = json!({"metadata": {"labels": {"topology.kubernetes.io/zone": "eu-1a", "app": "web"}}});
        assert_eq!(
            json_path(&v, r".metadata.labels.topology\.kubernetes\.io/zone"),
            Some(json!("eu-1a"))
        );
        assert_eq!(
            json_path(&v, "{.metadata.labels['topology.kubernetes.io/zone']}"),
            Some(json!("eu-1a"))
        );
        assert_eq!(json_path(&v, r#".metadata["labels"].app"#), Some(json!("web")));
        // A trailing backslash escapes nothing and must not panic.
        assert_eq!(json_path(&v, ".metadata.labels.app\\"), Some(json!("web")));
    }

    #[test]
    fn custom_resources_under_k8s_io_are_not_taken_for_built_in_kinds() {
        assert!(has_own_columns("Pod"));
        assert!(has_own_columns("Service"));
        assert!(has_own_columns(crate::k8s::kinds::CRD_KEY));
        for key in [
            "HTTPRoute.gateway.networking.k8s.io",
            "VerticalPodAutoscaler.autoscaling.k8s.io",
            "VolumeSnapshot.snapshot.storage.k8s.io",
            "VirtualService.networking.istio.io",
        ] {
            assert!(!has_own_columns(key), "{key} must get its CRD's printer columns");
        }
    }

    #[test]
    fn natural_sort() {
        assert_eq!(natural_cmp("pod-2", "pod-10"), Ordering::Less);
        assert_eq!(natural_cmp("Pod-a", "pod-b"), Ordering::Less);
    }

    #[test]
    fn hpa_metrics_formats_v2_and_v1() {
        let v2: DynamicObject = serde_json::from_value(json!({
            "apiVersion": "autoscaling/v2",
            "kind": "HorizontalPodAutoscaler",
            "metadata": {"name": "web"},
            "spec": {
                "metrics": [
                    {"type": "Resource", "resource": {"name": "cpu", "target": {"type": "Utilization", "averageUtilization": 80}}},
                    {"type": "Resource", "resource": {"name": "memory", "target": {"type": "AverageValue", "averageValue": "512Mi"}}},
                    {"type": "Pods", "pods": {"metric": {"name": "http_rps"}, "target": {"type": "AverageValue", "averageValue": "100"}}}
                ]
            },
            "status": {
                "currentMetrics": [
                    {"type": "Resource", "resource": {"name": "cpu", "current": {"averageUtilization": 45}}},
                    {"type": "Pods", "pods": {"metric": {"name": "http_rps"}, "current": {"averageValue": "120"}}}
                ]
            }
        }))
        .unwrap();
        assert_eq!(
            hpa_metrics(&v2),
            "cpu: 45%/80%, memory: <unknown>/512Mi, http_rps: 120/100"
        );

        let v1: DynamicObject = serde_json::from_value(json!({
            "apiVersion": "autoscaling/v1",
            "kind": "HorizontalPodAutoscaler",
            "metadata": {"name": "legacy"},
            "spec": {"targetCPUUtilizationPercentage": 70},
            "status": {"currentCPUUtilizationPercentage": 35}
        }))
        .unwrap();
        assert_eq!(hpa_metrics(&v1), "cpu: 35%/70%");

        let empty: DynamicObject = serde_json::from_value(json!({
            "apiVersion": "autoscaling/v2",
            "kind": "HorizontalPodAutoscaler",
            "metadata": {"name": "empty"}
        }))
        .unwrap();
        assert_eq!(hpa_metrics(&empty), "–");
    }
}
