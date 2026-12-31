//! What the cluster and this computer were doing while the load ran: CPU and memory of each
//! workload, restarts, autoscaling, warnings, nodes, and the load generator itself.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kube::api::{DynamicObject, ListParams};
use serde::{Deserialize, Serialize};

use super::scaling::Hpa;
use crate::k8s::conn::{Connection, Usage, node_usage, pod_usage};
use crate::k8s::util;

/// How often the cluster is read. metrics-server renews its figures every 15 s or more, so this
/// catches each renewal without asking much of the API server.
pub const INTERVAL: Duration = Duration::from_secs(10);

/// How long one list may take.
const TIMEOUT: Duration = Duration::from_secs(8);

/// How many events a report keeps.
const MAX_EVENTS: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct WorkloadRef {
    pub namespace: String,
    pub name: String,
}

impl WorkloadRef {
    pub fn new(namespace: &str, name: &str) -> Self {
        Self {
            namespace: namespace.into(),
            name: name.into(),
        }
    }
}

impl std::fmt::Display for WorkloadRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.namespace, self.name)
    }
}

/// One reading of a workload. `cpu` (millicores) and `memory` (bytes) are averages per pod.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkloadSample {
    pub t: f64,
    pub replicas: usize,
    pub ready: Option<usize>,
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
    pub autoscalers: Vec<Hpa>,
    /// None in older reports and when the HPA API could not be read.
    pub hpa_read: Option<bool>,
    /// Creation times of distinct pod UIDs seen by the recorder.
    pub pod_creations: Option<Vec<f64>>,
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
    pod_namespaces: BTreeSet<String>,
    /// Usage by `(namespace, pod)`; `None` when metrics-server did not answer.
    pub pod_usage: Option<BTreeMap<(String, String), Usage>>,
    pub autoscalers: Vec<DynamicObject>,
    hpa_namespaces: BTreeSet<String>,
    pub warnings: Vec<DynamicObject>,
    pub nodes: Vec<DynamicObject>,
    pub node_usage: Option<BTreeMap<String, Usage>>,
}

#[derive(Default)]
pub struct Recording {
    /// Unix milliseconds that times are counted from.
    origin: i64,
    workloads: BTreeMap<(String, String), Workload>,
    scope: Option<BTreeSet<WorkloadRef>>,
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
    seen_pods: BTreeSet<String>,
    readings: usize,
}

impl Recording {
    pub fn new(origin_ms: i64) -> Self {
        Self {
            origin: origin_ms,
            ..Default::default()
        }
    }

    pub fn focused(origin_ms: i64, selection: &[WorkloadRef]) -> Self {
        let mut recording = Self::new(origin_ms);
        recording.scope = Some(selection.iter().cloned().collect());
        for workload in selection {
            recording.workloads.insert(
                (workload.namespace.clone(), workload.name.clone()),
                Workload {
                    namespace: workload.namespace.clone(),
                    name: workload.name.clone(),
                    ..Default::default()
                },
            );
        }
        recording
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
        for workload in self.workloads.values_mut() {
            for sample in &mut workload.samples {
                sample.t += shift;
            }
            for time in workload.pod_creations.iter_mut().flatten() {
                *time += shift;
            }
            for sample in workload.autoscalers.iter_mut().flat_map(|hpa| &mut hpa.samples) {
                sample.t += shift;
                if let Some(time) = &mut sample.last_scale_at {
                    *time += shift;
                }
            }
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
        let mut pod_names = BTreeSet::new();
        let mut owners = BTreeSet::new();
        let mut nodes = BTreeSet::new();
        for pod in &reading.pods {
            let ns = util::namespace(pod);
            let workload = workload_of(pod);
            if self
                .scope
                .as_ref()
                .is_some_and(|scope| !scope.contains(&WorkloadRef::new(ns, &workload)))
            {
                continue;
            }
            pod_names.insert((ns, util::name(pod)));
            owners.extend(
                pod.metadata
                    .owner_references
                    .iter()
                    .flatten()
                    .map(|owner| (ns, owner.kind.as_str(), owner.name.as_str())),
            );
            nodes.insert(util::str_at(pod, "/spec/nodeName"));
            let phase = util::str_at(pod, "/status/phase");
            // Finished jobs hold no CPU and are not part of what is under load.
            if phase == "Succeeded" || phase == "Failed" {
                continue;
            }
            groups.entry((ns.to_string(), workload)).or_default().push(pod);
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
                ready: Some(pods.iter().filter(|pod| super::preflight::pod_ready(pod)).count()),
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
            let creation_times = workload.pod_creations.get_or_insert_default();
            for pod in pods {
                if let (Some(uid), Some(created)) = (&pod.metadata.uid, &pod.metadata.creation_timestamp)
                    && self.seen_pods.insert(uid.clone())
                    && created.0.as_millisecond() <= now_ms
                {
                    creation_times.push((created.0.as_millisecond() - self.origin) as f64 / 1000.0);
                }
            }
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
        let mut scaled_down = Vec::new();
        if let Some(scope) = &self.scope {
            for workload in scope {
                let key = (workload.namespace.clone(), workload.name.clone());
                if !groups.contains_key(&key) && reading.pod_namespaces.contains(&workload.namespace) {
                    if let Some(record) = self.workloads.get_mut(&key) {
                        record.pod_creations.get_or_insert_default();
                        record.samples.push(WorkloadSample {
                            t,
                            ready: Some(0),
                            ..Default::default()
                        });
                    }
                    if let Some(before) = self.replicas.insert(key, 0).filter(|&n| n > 0) {
                        scaled_down.push(format!("{workload}: {before} to 0 pods"));
                    }
                }
            }
        }

        for message in scaled_down {
            self.event(t, message);
        }
        for workload in self.workloads.values_mut() {
            if reading.hpa_namespaces.contains(&workload.namespace) {
                workload.hpa_read = Some(true);
            }
        }
        let mut autoscalers = BTreeSet::new();
        for scaler in &reading.autoscalers {
            let ns = util::namespace(scaler);
            let target = util::str_at(scaler, "/spec/scaleTargetRef/name");
            if self
                .scope
                .as_ref()
                .is_some_and(|scope| !scope.contains(&WorkloadRef::new(ns, target)))
            {
                continue;
            }
            if let Some(workload) = self.workloads.get_mut(&(ns.to_string(), target.to_string())) {
                workload.hpa_read = Some(true);
                let name = util::name(scaler);
                let index = workload
                    .autoscalers
                    .iter()
                    .position(|hpa| hpa.name == name)
                    .unwrap_or_else(|| {
                        workload.autoscalers.push(Hpa::default());
                        workload.autoscalers.len() - 1
                    });
                workload.autoscalers[index].record(scaler, t, self.origin);
            }
            autoscalers.insert((ns, util::name(scaler)));
            let key = (ns.to_string(), util::name(scaler).to_string());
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
            let kind = util::str_at(warning, "/involvedObject/kind");
            let namespace = util::namespace(warning);
            if let Some(scope) = &self.scope {
                let related = match kind {
                    "Pod" => pod_names.contains(&(namespace, object)),
                    "HorizontalPodAutoscaler" => autoscalers.contains(&(namespace, object)),
                    "Deployment" | "StatefulSet" | "DaemonSet" | "Job" => {
                        scope.contains(&WorkloadRef::new(namespace, object))
                    }
                    _ => owners.contains(&(namespace, kind, object)),
                };
                if !related {
                    continue;
                }
            }
            let key = format!("{}/{reason}/{object}", util::namespace(warning));
            let last = [
                util::str_at(warning, "/lastTimestamp"),
                util::str_at(warning, "/eventTime"),
            ]
            .into_iter()
            .find_map(|text| text.parse::<k8s_openapi::jiff::Timestamp>().ok())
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
            if self.scope.is_some() && !nodes.contains(name.as_str()) {
                continue;
            }
            let entry = self.nodes.entry(name.clone()).or_insert_with(|| Node {
                name: name.clone(),
                ..Default::default()
            });
            let ready = util::arr_at(node, "/status/conditions")
                .iter()
                .any(|c| util::vstr(c, "/type") == "Ready" && util::vstr(c, "/status") == "True");
            entry.became_unready |= !ready;
            if let Some(used) = reading.node_usage.as_ref().and_then(|m| m.get(&name)) {
                let share = |used: f64, whole: f64| (whole > 0.0).then_some(used * 100.0 / whole);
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
pub(crate) fn workload_of(pod: &DynamicObject) -> String {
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
            Ok(pods) => {
                reading.pod_namespaces.insert(namespace.clone());
                reading.pods.extend(pods);
            }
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
            Ok(items) => {
                reading.hpa_namespaces.insert(namespace.clone());
                reading.autoscalers.extend(items);
            }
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
    fn selected_workload_excludes_neighbors_in_the_same_namespace() {
        let mut neighbor = pod("pay-admin-1", 1);
        neighbor.metadata.owner_references.as_mut().unwrap()[0].name = "pay-admin-abc".into();
        let mut snapshot = reading(vec![pod("pay-1", 0), neighbor], 100.0, 1);
        snapshot.pod_namespaces.insert("shop".into());
        let warning = |name| {
            object(json!({
                "metadata": {"name": name, "namespace":"shop"},
                "lastTimestamp": "1970-01-01T00:00:01Z",
                "reason": "Unhealthy",
                "involvedObject":{"kind":"Pod", "name":name}
            }))
        };
        snapshot.warnings = vec![warning("pay-1"), warning("pay-admin-1")];
        let mut recording = Recording::focused(0, &[WorkloadRef::new("shop", "pay")]);
        recording.add(1000, &snapshot);
        assert_eq!(recording.workloads().len(), 1);
        assert_eq!(recording.workloads()[0].samples[0].replicas, 1);
        assert_eq!(recording.events.len(), 1);
        assert!(recording.events[0].text.contains("shop/pay-1"));
        snapshot.pods.remove(0);
        recording.add(2000, &snapshot);
        assert_eq!(recording.workloads()[0].samples[1].replicas, 0);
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
