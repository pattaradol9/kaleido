//! Helpers for reading untyped Kubernetes objects and formatting their values.

use anyhow::{Context, Result};
use kube::api::DynamicObject;
use kube::discovery::ApiResource;
use serde_json::Value;

/// Reads `pointer` (JSON pointer syntax, e.g. `/spec/replicas`) from the object body.
pub fn get<'a>(obj: &'a DynamicObject, pointer: &str) -> Option<&'a Value> {
    obj.data.pointer(pointer)
}

/// Reads `pointer` from an untyped JSON value, the [`Value`]-level partner of [`get`], for code
/// that walks into a spec already resolved out of an object.
pub fn vget<'a>(value: &'a Value, pointer: &str) -> Option<&'a Value> {
    value.pointer(pointer)
}

pub fn str_at<'a>(obj: &'a DynamicObject, pointer: &str) -> &'a str {
    get(obj, pointer).and_then(Value::as_str).unwrap_or("")
}

pub fn i64_at(obj: &DynamicObject, pointer: &str) -> Option<i64> {
    get(obj, pointer).and_then(Value::as_i64)
}

pub fn arr_at<'a>(obj: &'a DynamicObject, pointer: &str) -> &'a [Value] {
    get(obj, pointer)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

pub fn vstr<'a>(value: &'a Value, pointer: &str) -> &'a str {
    value.pointer(pointer).and_then(Value::as_str).unwrap_or("")
}

pub fn vi64(value: &Value, pointer: &str) -> Option<i64> {
    value.pointer(pointer).and_then(Value::as_i64)
}

pub fn varr<'a>(value: &'a Value, pointer: &str) -> &'a [Value] {
    value
        .pointer(pointer)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

pub fn name(obj: &DynamicObject) -> &str {
    obj.metadata.name.as_deref().unwrap_or("")
}

pub fn namespace(obj: &DynamicObject) -> &str {
    obj.metadata.namespace.as_deref().unwrap_or("")
}

pub fn uid(obj: &DynamicObject) -> &str {
    obj.metadata.uid.as_deref().unwrap_or("")
}

static FROZEN_NOW: std::sync::OnceLock<jiff::Timestamp> = std::sync::OnceLock::new();

/// The time ages are measured against: the clock, unless [`freeze_time`] stopped it.
pub fn now() -> jiff::Timestamp {
    FROZEN_NOW.get().copied().unwrap_or_else(jiff::Timestamp::now)
}

/// Whether [`freeze_time`] stopped the clock, as in demo mode.
pub fn is_frozen() -> bool {
    FROZEN_NOW.get().is_some()
}

/// Stops [`now`] at `at` for the rest of the process. Demo mode does this so its made-up cluster
/// shows the same ages and dates on every run.
pub fn freeze_time(at: jiff::Timestamp) {
    let _ = FROZEN_NOW.set(at);
}

/// Seconds since the object was created, or `None` when the timestamp is missing.
pub fn age_seconds(obj: &DynamicObject) -> Option<i64> {
    let created = obj.metadata.creation_timestamp.as_ref()?;
    Some(
        (now() - jiff::Timestamp::from_nanosecond(created.0.as_nanosecond()).ok()?)
            .as_secs()
            .max(0),
    )
}

pub fn age_of_rfc3339(text: &str) -> Option<i64> {
    let ts: jiff::Timestamp = text.parse().ok()?;
    Some((now() - ts).as_secs().max(0))
}

/// Formats a duration the way Lens and kubectl do: `45s`, `12m`, `3h20m`, `5d`, `2y`.
pub fn human_duration(seconds: i64) -> String {
    let (m, h, d) = (60, 3600, 86400);
    match seconds {
        s if s < m => format!("{s}s"),
        s if s < h => format!("{}m", s / m),
        s if s < 10 * h => {
            let rest = (s % h) / m;
            if rest == 0 {
                format!("{}h", s / h)
            } else {
                format!("{}h{}m", s / h, rest)
            }
        }
        s if s < d => format!("{}h", s / h),
        s if s < 365 * d => format!("{}d", s / d),
        s => format!("{}y{}d", s / (365 * d), (s % (365 * d)) / d),
    }
}

pub fn age(obj: &DynamicObject) -> String {
    age_seconds(obj).map(human_duration).unwrap_or_default()
}

/// Parses a CPU quantity into millicores (`250m` → 250, `2` → 2000).
pub fn cpu_millis(q: &str) -> f64 {
    let q = q.trim();
    if q.is_empty() {
        return 0.0;
    }
    let scale = [("n", 1e-6), ("u", 1e-3), ("m", 1.0)];
    for (suffix, factor) in scale {
        if let Some(n) = q.strip_suffix(suffix) {
            return n.parse::<f64>().unwrap_or(0.0) * factor;
        }
    }
    q.parse::<f64>().unwrap_or(0.0) * 1000.0
}

/// Parses a memory or storage quantity into bytes (`128Mi`, `1G`, `1e3`).
pub fn bytes(q: &str) -> f64 {
    let q = q.trim();
    let units: [(&str, f64); 13] = [
        ("Ki", 1024f64),
        ("Mi", 1024f64.powi(2)),
        ("Gi", 1024f64.powi(3)),
        ("Ti", 1024f64.powi(4)),
        ("Pi", 1024f64.powi(5)),
        ("Ei", 1024f64.powi(6)),
        ("k", 1e3),
        ("K", 1e3),
        ("M", 1e6),
        ("G", 1e9),
        ("T", 1e12),
        ("P", 1e15),
        ("E", 1e18),
    ];
    for (suffix, factor) in units {
        if let Some(n) = q.strip_suffix(suffix) {
            return n.parse::<f64>().unwrap_or(0.0) * factor;
        }
    }
    if let Some(n) = q.strip_suffix('m') {
        return n.parse::<f64>().unwrap_or(0.0) / 1000.0;
    }
    q.parse::<f64>().unwrap_or(0.0)
}

pub fn fmt_bytes(b: f64) -> String {
    const UNITS: [&str; 6] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    let mut value = b;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{value:.0}{}", UNITS[unit])
    } else {
        format!("{value:.1}{}", UNITS[unit])
    }
}

pub fn fmt_cpu(millis: f64) -> String {
    if millis >= 1000.0 {
        format!("{:.2}", millis / 1000.0)
    } else {
        format!("{millis:.0}m")
    }
}

/// Health classification used for colouring status text and dots.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Health {
    Ok,
    Pending,
    Warning,
    Error,
    Neutral,
}

/// A container's state as words and a health, from its entry in `containerStatuses`: `None` means
/// kubelet has not reported it yet.
pub fn container_state(st: Option<&Value>) -> (String, Health) {
    let Some(st) = st else {
        return ("waiting".into(), Health::Pending);
    };
    if st.pointer("/state/running").is_some() {
        let ready = st.get("ready").and_then(Value::as_bool) == Some(true);
        return (
            if ready {
                "running, ready".into()
            } else {
                "running".into()
            },
            if ready { Health::Ok } else { Health::Pending },
        );
    }
    if let Some(w) = st.pointer("/state/waiting") {
        let reason = vstr(w, "/reason");
        let health = if reason.contains("BackOff") || reason.contains("Err") {
            Health::Error
        } else {
            Health::Pending
        };
        return (format!("waiting: {reason}"), health);
    }
    if let Some(t) = st.pointer("/state/terminated") {
        let code = vi64(t, "/exitCode").unwrap_or(0);
        return (
            format!("terminated: {} (exit {code})", vstr(t, "/reason")),
            if code == 0 { Health::Neutral } else { Health::Error },
        );
    }
    ("unknown".into(), Health::Warning)
}

/// One container of a pod, as the table's Containers column draws it: a box coloured by `health`.
#[derive(Debug, Clone, PartialEq)]
pub struct ContainerMark {
    pub name: String,
    pub state: String,
    pub health: Health,
}

/// The containers that count towards a pod's READY (its containers and its sidecars), each with its
/// state, sidecars first as they start first.
pub fn pod_container_marks(pod: &DynamicObject) -> Vec<ContainerMark> {
    let status_of = |path: &str, name: &str| -> Option<Value> {
        arr_at(pod, path).iter().find(|s| vstr(s, "/name") == name).cloned()
    };
    let sidecars = arr_at(pod, "/spec/initContainers")
        .iter()
        .filter(|c| vstr(c, "/restartPolicy") == "Always")
        .map(|c| (vstr(c, "/name").to_string(), "/status/initContainerStatuses"));
    let mains = arr_at(pod, "/spec/containers")
        .iter()
        .map(|c| (vstr(c, "/name").to_string(), "/status/containerStatuses"));
    sidecars
        .chain(mains)
        .map(|(name, path)| {
            let (state, health) = container_state(status_of(path, &name).as_ref());
            ContainerMark { name, state, health }
        })
        .collect()
}

/// What `kubectl get pods` prints for a pod (Lens shows the same): status, ready/total and restarts.
pub struct PodSummary {
    pub status: String,
    pub ready: i64,
    pub total: i64,
    pub restarts: i64,
}

/// Init containers with `restartPolicy: Always` are sidecars: they keep running alongside the main
/// containers and count towards READY, as in kubectl's pod printer.
fn is_sidecar(pod: &DynamicObject, name: &str) -> bool {
    arr_at(pod, "/spec/initContainers")
        .iter()
        .any(|c| vstr(c, "/name") == name && vstr(c, "/restartPolicy") == "Always")
}

fn has_condition(pod: &DynamicObject, ty: &str) -> bool {
    arr_at(pod, "/status/conditions")
        .iter()
        .any(|c| vstr(c, "/type") == ty && vstr(c, "/status") == "True")
}

pub fn pod_summary(pod: &DynamicObject) -> PodSummary {
    let phase = str_at(pod, "/status/phase");
    let mut reason = phase.to_string();
    let status_reason = str_at(pod, "/status/reason");
    if !status_reason.is_empty() {
        reason = status_reason.to_string();
    }
    // A pod held back by scheduling gates says so, as kubectl does.
    if arr_at(pod, "/status/conditions")
        .iter()
        .any(|c| vstr(c, "/type") == "PodScheduled" && vstr(c, "/reason") == "SchedulingGated")
    {
        reason = "SchedulingGated".into();
    }
    let init_specs = arr_at(pod, "/spec/initContainers");
    let sidecars = init_specs
        .iter()
        .filter(|c| vstr(c, "/restartPolicy") == "Always")
        .count() as i64;
    let total = arr_at(pod, "/spec/containers").len() as i64 + sidecars;
    let mut ready = 0;
    let mut restarts = 0;
    let mut sidecar_restarts = 0;

    let mut initializing = false;
    for (i, cs) in arr_at(pod, "/status/initContainerStatuses").iter().enumerate() {
        let count = vi64(cs, "/restartCount").unwrap_or(0);
        restarts += count;
        let sidecar = is_sidecar(pod, vstr(cs, "/name"));
        if sidecar {
            sidecar_restarts += count;
        }
        let terminated_code = vi64(cs, "/state/terminated/exitCode");
        if terminated_code == Some(0) {
            continue;
        }
        if sidecar && cs.get("started").and_then(Value::as_bool) == Some(true) {
            if cs.get("ready").and_then(Value::as_bool) == Some(true) {
                ready += 1;
            }
            continue;
        }
        if let Some(code) = terminated_code {
            let r = vstr(cs, "/state/terminated/reason");
            reason = if r.is_empty() {
                let signal = vi64(cs, "/state/terminated/signal").unwrap_or(0);
                if signal != 0 {
                    format!("Init:Signal:{signal}")
                } else {
                    format!("Init:ExitCode:{code}")
                }
            } else {
                format!("Init:{r}")
            };
        } else {
            let waiting = vstr(cs, "/state/waiting/reason");
            reason = if !waiting.is_empty() && waiting != "PodInitializing" {
                format!("Init:{waiting}")
            } else {
                format!("Init:{i}/{}", init_specs.len())
            };
        }
        initializing = true;
        break;
    }

    if !initializing || has_condition(pod, "Initialized") {
        restarts = sidecar_restarts;
        let mut has_running = false;
        for cs in arr_at(pod, "/status/containerStatuses").iter().rev() {
            restarts += vi64(cs, "/restartCount").unwrap_or(0);
            let waiting = vstr(cs, "/state/waiting/reason");
            let terminated = vstr(cs, "/state/terminated/reason");
            if !waiting.is_empty() {
                reason = waiting.to_string();
            } else if !terminated.is_empty() {
                reason = terminated.to_string();
            } else if cs.pointer("/state/terminated").is_some() {
                let signal = vi64(cs, "/state/terminated/signal").unwrap_or(0);
                let code = vi64(cs, "/state/terminated/exitCode").unwrap_or(0);
                reason = if signal != 0 {
                    format!("Signal:{signal}")
                } else {
                    format!("ExitCode:{code}")
                };
            } else if cs.get("ready").and_then(Value::as_bool) == Some(true) && cs.pointer("/state/running").is_some() {
                has_running = true;
                ready += 1;
            }
        }
        if reason == "Completed" && has_running {
            reason = if has_condition(pod, "Ready") {
                "Running".into()
            } else {
                "NotReady".into()
            };
        }
    }

    // A pod that already finished keeps its final status while it is being deleted.
    if pod.metadata.deletion_timestamp.is_some() {
        if status_reason == "NodeLost" {
            reason = "Unknown".into();
        } else if !matches!(phase, "Succeeded" | "Failed") {
            reason = "Terminating".into();
        }
    }
    PodSummary {
        status: reason,
        ready,
        total,
        restarts,
    }
}

pub fn pod_status(pod: &DynamicObject) -> String {
    pod_summary(pod).status
}

pub fn status_health(status: &str) -> Health {
    match status {
        "Running" | "Succeeded" | "Completed" | "Active" | "Bound" | "Available" | "Ready" | "Complete" | "True"
        | "Normal" | "Deployed" | "deployed" => Health::Ok,
        "Pending" | "ContainerCreating" | "PodInitializing" | "Terminating" | "NotReady" | "Released" | "Suspended"
        | "SchedulingGated" | "pending-install" | "pending-upgrade" | "pending-rollback" | "uninstalling" => {
            Health::Pending
        }
        "Warning" | "Unknown" | "SchedulingDisabled" => Health::Warning,
        s if s.starts_with("Init:") && !s.contains("Error") && !s.contains("BackOff") => Health::Pending,
        "" => Health::Neutral,
        _ => Health::Error,
    }
}

/// The pod's owning controller as `Kind/name`.
pub fn controlled_by(obj: &DynamicObject) -> Option<(String, String)> {
    let owners = obj.metadata.owner_references.as_ref()?;
    let owner = owners.iter().find(|o| o.controller == Some(true)).or(owners.first())?;
    Some((owner.kind.clone(), owner.name.clone()))
}

pub fn labels_text(obj: &DynamicObject) -> String {
    obj.metadata
        .labels
        .as_ref()
        .map(|labels| {
            labels
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default()
}

/// Formats a label selector map like `app=web,tier=frontend`.
pub fn selector_text(value: Option<&Value>) -> String {
    value
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or_default()))
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default()
}

/// Whether `labels` satisfies a `matchLabels`-style map selector. An empty selector matches nothing,
/// which is how Services and workload controllers behave.
pub fn selector_matches(selector: &Value, obj: &DynamicObject) -> bool {
    let Some(map) = selector.as_object() else { return false };
    if map.is_empty() {
        return false;
    }
    let labels = obj.metadata.labels.as_ref();
    map.iter().all(|(k, v)| {
        labels
            .and_then(|l| l.get(k))
            .is_some_and(|actual| Some(actual.as_str()) == v.as_str())
    })
}

/// Sum of container resource requests or limits for one resource (`cpu` or `memory`).
pub fn pod_resource(pod: &DynamicObject, field: &str, resource: &str) -> f64 {
    let parse = if resource == "cpu" { cpu_millis } else { bytes };
    arr_at(pod, "/spec/containers")
        .iter()
        .map(|c| parse(vstr(c, &format!("/resources/{field}/{resource}"))))
        .sum()
}

/// Makes a YAML document from an object, dropping server bookkeeping that is noise when editing.
/// `resource` supplies `apiVersion` and `kind` when the object lacks them: objects from a watch
/// list come without their type.
pub fn to_yaml(obj: &DynamicObject, resource: Option<&ApiResource>) -> String {
    let mut value = serde_json::to_value(obj).unwrap_or(Value::Null);
    if let Some(meta) = value.pointer_mut("/metadata").and_then(Value::as_object_mut) {
        meta.remove("managedFields");
    }
    if obj.types.is_none()
        && let (Some(resource), Some(map)) = (resource, value.as_object_mut())
    {
        map.insert("apiVersion".into(), resource.api_version.clone().into());
        map.insert("kind".into(), resource.kind.clone().into());
    }
    let mut yaml = serde_yaml_ng::to_value(&value).unwrap_or(serde_yaml_ng::Value::Null);
    manifest_order(&mut yaml);
    serde_yaml_ng::to_string(&yaml).unwrap_or_else(|e| format!("# cannot render YAML: {e}"))
}

/// Puts a manifest in canonical form: two-space indents, and `apiVersion`, `kind` and `metadata`
/// first. Comments are not kept, so this refuses a document that has any.
pub fn format_yaml(text: &str) -> Result<String> {
    let has_comments = text
        .lines()
        .any(|line| line.trim_start().starts_with('#') || line.contains(" #"));
    anyhow::ensure!(!has_comments, "formatting would drop the comments in this document");
    let mut value: serde_yaml_ng::Value = serde_yaml_ng::from_str(text).context("invalid YAML")?;
    anyhow::ensure!(!value.is_null(), "the document is empty");
    manifest_order(&mut value);
    Ok(serde_yaml_ng::to_string(&value)?)
}

/// Moves `apiVersion`, `kind` and `metadata` to the top of a mapping, in that order. The other
/// keys keep their order.
fn manifest_order(value: &mut serde_yaml_ng::Value) {
    let Some(map) = value.as_mapping_mut() else {
        return;
    };
    let rank = |key: &serde_yaml_ng::Value| match key.as_str() {
        Some("apiVersion") => 0,
        Some("kind") => 1,
        Some("metadata") => 2,
        _ => 3,
    };
    let mut entries: Vec<_> = std::mem::take(map).into_iter().collect();
    entries.sort_by_key(|(key, _)| rank(key));
    *map = entries.into_iter().collect();
}

pub fn ago(text: &str) -> String {
    age_of_rfc3339(text).map(human_duration).unwrap_or_default()
}

/// Cache this key once per event. RFC 3339 strings can differ in precision and offset.
pub fn newest_first(time: &str) -> std::cmp::Reverse<Option<jiff::Timestamp>> {
    std::cmp::Reverse(time.parse().ok())
}

#[cfg(test)]
mod tests {
    #[test]
    fn formatting_puts_the_manifest_fields_first() {
        let text = "spec:\n    replicas: 2\nkind: Deployment\nmetadata:\n    name: web\napiVersion: apps/v1\n";
        let formatted = format_yaml(text).unwrap();
        assert_eq!(
            formatted,
            "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: web\nspec:\n  replicas: 2\n"
        );
    }

    #[test]
    fn formatting_refuses_comments_and_empty_documents() {
        assert!(format_yaml("kind: Pod # the pod\n").is_err());
        assert!(format_yaml("# only a comment\n").is_err());
        assert!(format_yaml("").is_err());
    }

    use super::*;

    #[test]
    fn parses_quantities() {
        assert_eq!(cpu_millis("250m"), 250.0);
        assert_eq!(cpu_millis("2"), 2000.0);
        assert_eq!(cpu_millis("1500000n"), 1.5);
        assert_eq!(bytes("128Mi"), 128.0 * 1024.0 * 1024.0);
        assert_eq!(bytes("1G"), 1e9);
        assert_eq!(bytes("512"), 512.0);
    }

    #[test]
    fn formats_durations() {
        assert_eq!(human_duration(42), "42s");
        assert_eq!(human_duration(125), "2m");
        assert_eq!(human_duration(3 * 3600 + 20 * 60), "3h20m");
        assert_eq!(human_duration(5 * 86400 + 10), "5d");
    }

    fn pod(json: serde_json::Value) -> DynamicObject {
        serde_json::from_value(json).unwrap()
    }

    #[test]
    fn pod_status_matches_kubectl() {
        let crash = pod(serde_json::json!({
            "apiVersion": "v1", "kind": "Pod", "metadata": {"name": "a"},
            "status": {"phase": "Running", "containerStatuses": [
                {"name": "c", "ready": false, "restartCount": 4,
                 "state": {"waiting": {"reason": "CrashLoopBackOff"}}}
            ]}
        }));
        assert_eq!(pod_status(&crash), "CrashLoopBackOff");
        assert_eq!(pod_summary(&crash).restarts, 4);

        let init = pod(serde_json::json!({
            "apiVersion": "v1", "kind": "Pod", "metadata": {"name": "b"},
            "spec": {"initContainers": [{"name": "i1"}, {"name": "i2"}]},
            "status": {"phase": "Pending", "initContainerStatuses": [
                {"name": "i1", "state": {"terminated": {"exitCode": 0}}},
                {"name": "i2", "state": {"running": {}}}
            ]}
        }));
        assert_eq!(pod_status(&init), "Init:1/2");

        let running = pod(serde_json::json!({
            "apiVersion": "v1", "kind": "Pod", "metadata": {"name": "c"},
            "status": {"phase": "Running", "containerStatuses": [
                {"name": "c", "ready": true, "state": {"running": {}}}
            ]}
        }));
        assert_eq!(pod_status(&running), "Running");

        // An Istio-style native sidecar: a started, ready init container with restartPolicy Always.
        let sidecar = pod(serde_json::json!({
            "apiVersion": "v1", "kind": "Pod", "metadata": {"name": "d"},
            "spec": {"initContainers": [{"name": "istio-init"}, {"name": "istio-proxy", "restartPolicy": "Always"}],
                     "containers": [{"name": "app"}]},
            "status": {"phase": "Running",
                "conditions": [{"type": "Initialized", "status": "True"}, {"type": "Ready", "status": "True"}],
                "initContainerStatuses": [
                    {"name": "istio-init", "restartCount": 0, "state": {"terminated": {"exitCode": 0}}},
                    {"name": "istio-proxy", "restartCount": 3, "started": true, "ready": true, "state": {"running": {}}}
                ],
                "containerStatuses": [{"name": "app", "ready": true, "restartCount": 7, "state": {"running": {}}}]}
        }));
        let s = pod_summary(&sidecar);
        assert_eq!((s.status.as_str(), s.ready, s.total, s.restarts), ("Running", 2, 2, 10));
        assert_eq!(status_health("Running"), Health::Ok);
        assert_eq!(status_health("CrashLoopBackOff"), Health::Error);
    }

    #[test]
    fn deleting_a_finished_pod_keeps_its_status_and_gated_pods_say_so() {
        let done = pod(serde_json::json!({
            "metadata": {"name": "job-1", "deletionTimestamp": "2026-01-01T00:00:00Z"},
            "spec": {"containers": [{"name": "c"}]},
            "status": {"phase": "Succeeded", "containerStatuses": [
                {"name": "c", "ready": false, "state": {"terminated": {"exitCode": 0, "reason": "Completed"}}}
            ]}
        }));
        assert_eq!(pod_status(&done), "Completed");
        let running = pod(serde_json::json!({
            "metadata": {"name": "web", "deletionTimestamp": "2026-01-01T00:00:00Z"},
            "spec": {"containers": [{"name": "c"}]},
            "status": {"phase": "Running", "containerStatuses": [
                {"name": "c", "ready": true, "state": {"running": {}}}
            ]}
        }));
        assert_eq!(pod_status(&running), "Terminating");
        let gated = pod(serde_json::json!({
            "metadata": {"name": "gated"},
            "spec": {"containers": [{"name": "c"}]},
            "status": {"phase": "Pending", "conditions": [
                {"type": "PodScheduled", "status": "False", "reason": "SchedulingGated"}
            ]}
        }));
        assert_eq!(pod_status(&gated), "SchedulingGated");
        assert_eq!(status_health("SchedulingGated"), Health::Pending);
    }

    #[test]
    fn container_marks_follow_each_containers_state() {
        let marks = pod_container_marks(&pod(serde_json::json!({
            "metadata": {"name": "p"},
            "spec": {
                "initContainers": [
                    {"name": "setup"},
                    {"name": "proxy", "restartPolicy": "Always"}
                ],
                "containers": [{"name": "app"}, {"name": "worker"}, {"name": "job"}, {"name": "new"}]
            },
            "status": {
                "initContainerStatuses": [
                    {"name": "setup", "state": {"terminated": {"exitCode": 0, "reason": "Completed"}}},
                    {"name": "proxy", "ready": true, "state": {"running": {}}}
                ],
                "containerStatuses": [
                    {"name": "app", "ready": true, "state": {"running": {}}},
                    {"name": "worker", "state": {"waiting": {"reason": "CrashLoopBackOff"}}},
                    {"name": "job", "state": {"terminated": {"exitCode": 1, "reason": "Error"}}}
                ]
            }
        })));
        let seen: Vec<(&str, Health)> = marks.iter().map(|m| (m.name.as_str(), m.health)).collect();
        // The plain init container is not shown; the sidecar leads; a container with no status yet waits.
        assert_eq!(
            seen,
            [
                ("proxy", Health::Ok),
                ("app", Health::Ok),
                ("worker", Health::Error),
                ("job", Health::Error),
                ("new", Health::Pending),
            ]
        );
    }

    #[test]
    fn a_running_container_that_is_not_ready_is_pending() {
        let (state, health) = container_state(Some(&serde_json::json!({"ready": false, "state": {"running": {}}})));
        assert_eq!((state.as_str(), health), ("running", Health::Pending));
    }
}
