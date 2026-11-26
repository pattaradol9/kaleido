//! What the cluster and this computer were doing while the load ran: CPU and memory of each
//! workload, restarts, autoscaling, warnings, nodes, and the load generator itself.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kube::api::{DynamicObject, ListParams};
use serde::{Deserialize, Serialize};

use crate::k8s::conn::{Connection, Usage, node_usage, pod_usage};
use crate::k8s::util;

/// How often the cluster is read. metrics-server renews its figures every 15 s or more, so this
/// catches each renewal without asking much of the API server.
pub const INTERVAL: Duration = Duration::from_secs(10);

/// How long one list may take.
const TIMEOUT: Duration = Duration::from_secs(8);

/// How many events a report keeps.
const MAX_EVENTS: usize = 200;

/// One reading of a workload. `cpu` (millicores) and `memory` (bytes) are averages per pod.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkloadSample {
    pub t: f64,
    pub replicas: usize,
    pub cpu: Option<f64>,
    pub memory: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Workload {
    pub namespace: String,
    pub name: String,
    pub images: Vec<String>,
    /// Per pod, in millicores and bytes; zero when not set.
    pub cpu_request: f64,
    pub cpu_limit: f64,
    pub memory_request: f64,
    pub memory_limit: f64,
    pub restarts: i64,
    pub samples: Vec<WorkloadSample>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Node {
    pub name: String,
    /// Highest share of the node's allocatable CPU and memory in use, in percent.
    pub cpu_peak: Option<f64>,
    pub memory_peak: Option<f64>,
    pub became_unready: bool,
}

/// One reading of the computer running k6, in percent.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GeneratorSample {
    pub t: f64,
    pub cpu: f64,
    pub memory: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Event {
    pub t: f64,
    pub text: String,
}

/// The lists one reading is made from.
#[derive(Default)]
pub struct Reading {
    pub pods: Vec<DynamicObject>,
    /// Usage by `(namespace, pod)`; `None` when metrics-server did not answer.
    pub pod_usage: Option<BTreeMap<(String, String), Usage>>,
    pub autoscalers: Vec<DynamicObject>,
    pub warnings: Vec<DynamicObject>,
    pub nodes: Vec<DynamicObject>,
    pub node_usage: Option<BTreeMap<String, Usage>>,
}

#[derive(Default)]
pub struct Recording {
    /// Unix milliseconds that times are counted from.
    origin: i64,
    workloads: BTreeMap<(String, String), Workload>,
    nodes: BTreeMap<String, Node>,
    pub generator: Vec<GeneratorSample>,
    pub events: Vec<Event>,
    /// What could not be read, once each.
    pub gaps: BTreeSet<String>,
    /// Restart count of each container when first seen, and the latest one.
    restarts: BTreeMap<(String, String, String), (i64, i64)>,
    replicas: BTreeMap<(String, String), usize>,
    desired: BTreeMap<(String, String), i64>,
    seen_warnings: BTreeSet<String>,
    readings: usize,
}

impl Recording {
    pub fn new(origin_ms: i64) -> Self {
        Self {
            origin: origin_ms,
            ..Default::default()
        }
    }

    pub fn workloads(&self) -> Vec<Workload> {
        self.workloads.values().cloned().collect()
    }

    pub fn nodes(&self) -> Vec<Node> {
        self.nodes.values().cloned().collect()
    }

    /// Moves every time so that it counts from `origin_ms` instead.
    pub fn rebase(&mut self, origin_ms: i64) {
        let shift = (self.origin - origin_ms) as f64 / 1000.0;
        self.origin = origin_ms;
        for sample in self.workloads.values_mut().flat_map(|w| &mut w.samples) {
            sample.t += shift;
        }
        self.generator.iter_mut().for_each(|s| s.t += shift);
        self.events.iter_mut().for_each(|e| e.t += shift);
    }

    fn event(&mut self, t: f64, text: String) {
        if self.events.len() < MAX_EVENTS {
            self.events.push(Event { t, text });
        }
    }

    /// Adds what was read at `now_ms`.
    pub fn add(&mut self, now_ms: i64, reading: &Reading) {
        let t = (now_ms - self.origin) as f64 / 1000.0;
        let first = self.readings == 0;
        self.readings += 1;

        let mut groups: BTreeMap<(String, String), Vec<&DynamicObject>> = BTreeMap::new();
        for pod in &reading.pods {
            let phase = util::str_at(pod, "/status/phase");
            // Finished jobs hold no CPU and are not part of what is under load.
            if phase == "Succeeded" || phase == "Failed" {
                continue;
            }
            groups
                .entry((util::namespace(pod).to_string(), workload_of(pod)))
                .or_default()
                .push(pod);
        }
        for (key, pods) in &groups {
            let used: Vec<Usage> = pods
                .iter()
                .filter_map(|p| {
                    reading
                        .pod_usage
                        .as_ref()?
                        .get(&(key.0.clone(), util::name(p).to_string()))
                        .copied()
                })
                .collect();
            let average = |pick: fn(&Usage) -> f64| {
                (!used.is_empty()).then(|| used.iter().map(pick).sum::<f64>() / used.len() as f64)
            };
            let sample = WorkloadSample {
                t,
                replicas: pods.len(),
                cpu: average(|u| u.cpu),
                memory: average(|u| u.memory),
            };
            let workload = self.workloads.entry(key.clone()).or_insert_with(|| Workload {
                namespace: key.0.clone(),
                name: key.1.clone(),
                ..Default::default()
            });
            let pod = pods[0];
            workload.cpu_request = util::pod_resource(pod, "requests", "cpu");
            workload.cpu_limit = util::pod_resource(pod, "limits", "cpu");
            workload.memory_request = util::pod_resource(pod, "requests", "memory");
            workload.memory_limit = util::pod_resource(pod, "limits", "memory");
            for container in util::arr_at(pod, "/spec/containers") {
                let image = util::vstr(container, "/image").to_string();
                if !image.is_empty() && !workload.images.contains(&image) {
                    workload.images.push(image);
                }
            }
            workload.samples.push(sample);
            let before = self.replicas.insert(key.clone(), pods.len());
            if let Some(before) = before.filter(|&n| n != pods.len()) {
                self.event(t, format!("{}/{}: {before} to {} pods", key.0, key.1, pods.len()));
            }
        }
        self.restarts(t, first, &groups);

        for scaler in &reading.autoscalers {
            let key = (util::namespace(scaler).to_string(), util::name(scaler).to_string());
            let Some(desired) = util::i64_at(scaler, "/status/desiredReplicas") else {
                continue;
            };
            let max = util::i64_at(scaler, "/spec/maxReplicas").unwrap_or_default();
            let before = self.desired.insert(key.clone(), desired);
            if let Some(before) = before.filter(|&n| n != desired) {
                let limit = if desired >= max { " (its maximum)" } else { "" };
                self.event(
                    t,
                    format!("Autoscaler {}/{}: {before} to {desired} replicas{limit}", key.0, key.1),
                );
            }
        }
        for warning in &reading.warnings {
            // The same event repeating keeps its object and raises its count.
            let reason = util::str_at(warning, "/reason");
            let object = util::str_at(warning, "/involvedObject/name");
            let key = format!("{}/{reason}/{object}", util::namespace(warning));
            let last = [
                util::str_at(warning, "/lastTimestamp"),
                util::str_at(warning, "/eventTime"),
            ]
            .into_iter()
            .find_map(|text| text.parse::<jiff::Timestamp>().ok())
            .or_else(|| warning.metadata.creation_timestamp.as_ref().map(|t| t.0));
            let Some(last) = last else { continue };
            // Only what happened since recording began.
            if last.as_millisecond() < self.origin || !self.seen_warnings.insert(key) {
                continue;
            }
            let at = (last.as_millisecond() - self.origin) as f64 / 1000.0;
            let message: String = util::str_at(warning, "/message").chars().take(160).collect();
            self.event(at, format!("{reason} {}/{object}: {message}", util::namespace(warning)));
        }
        for node in &reading.nodes {
            let name = util::name(node).to_string();
            let entry = self.nodes.entry(name.clone()).or_insert_with(|| Node {
                name: name.clone(),
                ..Default::default()
            });
            let ready = util::arr_at(node, "/status/conditions")
                .iter()
                .any(|c| util::vstr(c, "/type") == "Ready" && util::vstr(c, "/status") == "True");
            entry.became_unready |= !ready;
            if let Some(used) = reading.node_usage.as_ref().and_then(|m| m.get(&name)) {
                let share = |used: f64, whole: f64| (whole > 0.0).then(|| used * 100.0 / whole);
                let cpu = share(
                    used.cpu,
                    util::cpu_millis(util::str_at(node, "/status/allocatable/cpu")),
                );
                let memory = share(
                    used.memory,
                    util::bytes(util::str_at(node, "/status/allocatable/memory")),
                );
                entry.cpu_peak = max(entry.cpu_peak, cpu);
                entry.memory_peak = max(entry.memory_peak, memory);
            }
        }
    }

    fn restarts(&mut self, t: f64, first: bool, groups: &BTreeMap<(String, String), Vec<&DynamicObject>>) {
        for (key, pods) in groups {
            for pod in pods {
                for status in util::arr_at(pod, "/status/containerStatuses") {
                    let container = util::vstr(status, "/name");
                    let count = util::vi64(status, "/restartCount").unwrap_or_default();
                    let id = (key.0.clone(), util::name(pod).to_string(), container.to_string());
                    // A pod that appears during the run has restarted only since the run began.
                    let (_, latest) =
                        *self
                            .restarts
                            .entry(id.clone())
                            .or_insert(if first { (count, count) } else { (0, 0) });
                    if count > latest {
                        let reason = util::vstr(status, "/lastState/terminated/reason");
                        let reason = if reason.is_empty() { "unknown reason" } else { reason };
                        self.event(
                            t,
                            format!(
                                "{}/{} container {container} restarted: {reason}",
                                key.0,
                                util::name(pod)
                            ),
                        );
                        if let Some(workload) = self.workloads.get_mut(key) {
                            workload.restarts += count - latest;
                        }
                        self.restarts.get_mut(&id).expect("just inserted").1 = count;
                    }
                }
            }
        }
    }
}

fn max(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    }
}

/// The Deployment, StatefulSet and so on that a pod belongs to, or the pod itself.
fn workload_of(pod: &DynamicObject) -> String {
    let Some((kind, name)) = util::controlled_by(pod) else {
        return util::name(pod).to_string();
    };
    let hash = pod.metadata.labels.as_ref().and_then(|l| l.get("pod-template-hash"));
    match hash {
        Some(hash) if kind == "ReplicaSet" => name.strip_suffix(&format!("-{hash}")).unwrap_or(&name).to_string(),
        _ => name,
    }
}

/// Lists one kind, in one namespace or cluster-wide.
async fn list(
    conn: &Connection,
    kind: &str,
    namespace: Option<&str>,
    params: &ListParams,
) -> Result<Vec<DynamicObject>, String> {
    let api = conn
        .api(kind, namespace)
        .ok_or_else(|| format!("the cluster does not serve {kind}"))?;
    match tokio::time::timeout(TIMEOUT, api.list(params)).await {
        Ok(Ok(list)) => Ok(list.items),
        Ok(Err(err)) => Err(format!("couldn't read {kind}: {err}")),
        Err(_) => Err(format!("{kind} did not answer in time")),
    }
}

/// Reads the cluster once. What fails is noted in `gaps` and left out.
async fn read(conn: &Connection, namespaces: &[String]) -> (Reading, Vec<String>) {
    let mut reading = Reading::default();
    let mut gaps = Vec::new();
    let all = ListParams::default();
    let warnings = ListParams::default().fields("type=Warning");
    for namespace in namespaces {
        let ns = Some(namespace.as_str());
        let (pods, usage, scalers, events) = tokio::join!(
            list(conn, "Pod", ns, &all),
            list(conn, "PodMetrics.metrics.k8s.io", ns, &all),
            list(conn, "HorizontalPodAutoscaler.autoscaling", ns, &all),
            list(conn, "Event", ns, &warnings),
        );
        match pods {
            Ok(pods) => reading.pods.extend(pods),
            Err(err) => gaps.push(err),
        }
        match usage {
            Ok(items) => {
                reading.pod_usage.get_or_insert_default().extend(items.iter().map(|m| {
                    (
                        (util::namespace(m).to_string(), util::name(m).to_string()),
                        pod_usage(m),
                    )
                }));
            }
            Err(err) => gaps.push(err),
        }
        match scalers {
            Ok(items) => reading.autoscalers.extend(items),
            Err(err) => gaps.push(err),
        }
        match events {
            Ok(items) => reading.warnings.extend(items),
            Err(err) => gaps.push(err),
        }
    }
    let (nodes, usage) = tokio::join!(
        list(conn, "Node", None, &all),
        list(conn, "NodeMetrics.metrics.k8s.io", None, &all),
    );
    match nodes {
        Ok(nodes) => reading.nodes = nodes,
        Err(err) => gaps.push(err),
    }
    match usage {
        Ok(items) => {
            reading.node_usage = Some(
                items
                    .iter()
                    .map(|m| (util::name(m).to_string(), node_usage(m)))
                    .collect(),
            );
        }
        Err(err) => gaps.push(err),
    }
    (reading, gaps)
}

/// Samples this computer every few seconds until dropped.
pub async fn watch_generator(recording: Arc<Mutex<Recording>>) {
    let mut system = match sysinfo::System::new() {
        Ok(system) => system,
        Err(err) => {
            recording
                .lock()
                .unwrap()
                .gaps
                .insert(format!("this computer's usage couldn't be read: {err}"));
            return;
        }
    };
    system.refresh_cpu_usage();
    loop {
        tokio::time::sleep(Duration::from_secs(5)).await;
        system.refresh_cpu_usage();
        system.refresh_memory();
        let mut recording = recording.lock().unwrap();
        let t = (jiff::Timestamp::now().as_millisecond() - recording.origin) as f64 / 1000.0;
        let total = system.total_memory().max(1);
        recording.generator.push(GeneratorSample {
            t,
            cpu: f64::from(system.global_cpu_usage()),
            memory: system.used_memory() as f64 * 100.0 / total as f64,
        });
    }
}

/// Reads the cluster every [`INTERVAL`] until dropped.
pub async fn watch_cluster(conn: Arc<Connection>, namespaces: Vec<String>, recording: Arc<Mutex<Recording>>) {
    if conn.is_offline() {
        recording
            .lock()
            .unwrap()
            .gaps
            .insert("the demo cluster has no live figures".into());
        return;
    }
    loop {
        let started = tokio::time::Instant::now();
        let (reading, gaps) = read(&conn, &namespaces).await;
        {
            let mut recording = recording.lock().unwrap();
            recording.add(jiff::Timestamp::now().as_millisecond(), &reading);
            recording.gaps.extend(gaps);
        }
        tokio::time::sleep_until(started + INTERVAL).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn object(value: serde_json::Value) -> DynamicObject {
        serde_json::from_value(value).unwrap()
    }

    fn pod(name: &str, restarts: i64) -> DynamicObject {
        object(json!({
            "apiVersion": "v1", "kind": "Pod",
            "metadata": {"name": name, "namespace": "shop", "labels": {"pod-template-hash": "7d"},
                "ownerReferences": [{"apiVersion": "apps/v1", "kind": "ReplicaSet", "name": "pay-7d", "uid": "u", "controller": true}]},
            "spec": {"containers": [{"name": "app", "image": "pay:2", "resources": {"limits": {"cpu": "500m", "memory": "512Mi"}}}]},
            "status": {"phase": "Running", "containerStatuses": [{"name": "app", "restartCount": restarts,
                "lastState": {"terminated": {"reason": "OOMKilled"}}}]}
        }))
    }

    fn reading(pods: Vec<DynamicObject>, cpu: f64, desired: i64) -> Reading {
        let usage = pods
            .iter()
            .map(|p| {
                (
                    ("shop".to_string(), util::name(p).to_string()),
                    Usage { cpu, memory: 100.0 },
                )
            })
            .collect();
        Reading {
            pods,
            pod_usage: Some(usage),
            autoscalers: vec![object(
                json!({"apiVersion": "autoscaling/v2", "kind": "HorizontalPodAutoscaler",
                "metadata": {"name": "pay", "namespace": "shop"}, "spec": {"maxReplicas": 2},
                "status": {"desiredReplicas": desired}}),
            )],
            nodes: vec![object(
                json!({"apiVersion": "v1", "kind": "Node", "metadata": {"name": "n1"},
                "status": {"allocatable": {"cpu": "2", "memory": "1000"}, "conditions": [{"type": "Ready", "status": "True"}]}}),
            )],
            node_usage: Some(BTreeMap::from([(
                "n1".to_string(),
                Usage {
                    cpu: cpu * 2.0,
                    memory: 500.0,
                },
            )])),
            ..Default::default()
        }
    }

    #[test]
    fn readings_become_workload_series_and_events() {
        let mut recording = Recording::new(0);
        recording.add(0, &reading(vec![pod("pay-1", 3)], 100.0, 1));
        recording.add(10_000, &reading(vec![pod("pay-1", 5), pod("pay-2", 1)], 400.0, 2));
        recording.rebase(5_000);

        let workloads = recording.workloads();
        assert_eq!(workloads.len(), 1);
        let pay = &workloads[0];
        assert_eq!((pay.name.as_str(), pay.cpu_limit), ("pay", 500.0));
        assert_eq!(pay.images, ["pay:2"]);
        // Restarts before the run are not counted: two more on the old pod, one on the new one.
        assert_eq!(pay.restarts, 3);
        assert_eq!(
            pay.samples.iter().map(|s| (s.t, s.replicas, s.cpu)).collect::<Vec<_>>(),
            [(-5.0, 1, Some(100.0)), (5.0, 2, Some(400.0))]
        );
        let texts: Vec<&str> = recording.events.iter().map(|e| e.text.as_str()).collect();
        assert!(texts.contains(&"shop/pay: 1 to 2 pods"), "{texts:?}");
        assert!(texts.contains(&"Autoscaler shop/pay: 1 to 2 replicas (its maximum)"));
        assert!(texts.iter().any(|t| t.ends_with("restarted: OOMKilled")));
        let node = &recording.nodes()[0];
        assert_eq!((node.cpu_peak, node.memory_peak), (Some(40.0), Some(50.0)));
        assert!(!node.became_unready);
    }
}
