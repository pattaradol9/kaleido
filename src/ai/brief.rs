//! The brief the assistant reads when the user asks about one object from the details drawer.
//!
//! It is a snapshot taken the moment the user asks — status, pod health, warning events and
//! metrics — so the first turn starts from what the app already shows instead of spending tool
//! rounds rediscovering it. Logs are deliberately left out: they are the one part that needs the
//! network, and the assistant's `get_pod_logs` reads them right after this brief.

use std::sync::Arc;

use kube::api::DynamicObject;

use crate::k8s::columns;
use crate::k8s::conn::Connection;
use crate::k8s::util::{self, arr_at, str_at, vi64, vstr};

/// The cap on one brief, in characters. A brief rides in the system prompt of every turn while it
/// is attached, so it stays a summary: the tools carry the detail.
const BRIEF_CAP: usize = 4_000;

/// How many pods behind a workload the brief lists.
const PODS_SHOWN: usize = 12;

/// How many warning events the brief carries.
const EVENTS_SHOWN: usize = 6;

/// How many container images one brief names.
const IMAGES_SHOWN: usize = 4;

/// What the user pointed the conversation at: the object as the composer names it, and the
/// snapshot the system prompt carries while the focus stands.
#[derive(Debug, Clone, PartialEq)]
pub struct Focus {
    /// The object in one line, e.g. "Pod shop/api-1", for the chip over the composer.
    pub label: String,
    /// The snapshot, already rendered markdown.
    pub brief: String,
    /// Whether the snapshot shows something wrong, so the prepared question asks what is broken
    /// rather than what the object does.
    pub unhealthy: bool,
}

impl Focus {
    /// The question drafted into the composer: "why" when the snapshot shows trouble, "what" when
    /// it does not. It is only a draft — the user edits or sends it — so it stays one sentence.
    pub fn question(&self) -> String {
        if self.unhealthy {
            format!("What is going wrong with {}, and how do I fix it?", self.label)
        } else {
            format!(
                "Explain what {} is doing and whether anything needs attention.",
                self.label
            )
        }
    }
}

/// One pod behind a workload, a Service or a node.
struct PodLine {
    name: String,
    namespace: String,
    /// The pod as one line of the brief.
    text: String,
    /// The pod's uid, so its warnings are picked up from the Event store.
    uid: String,
    unhealthy: bool,
}

/// The brief for one object: its own state, the pods behind it, warnings and usage.
pub fn for_object(conn: &Connection, key: &str, obj: &DynamicObject) -> Focus {
    let label = label_for(key, obj);
    let status = status_of(key, obj);
    let pods = related_pods(conn, key, obj);

    let mut lines = vec![format!("### {label}")];
    let mut facts = vec![format!("age {}", util::age(obj))];
    if !status.is_empty() {
        facts.push(format!("status {status}"));
    }
    facts.extend(summary_facts(key, obj));
    lines.push(format!("- {}", facts.join(", ")));

    let images = images_of(obj);
    if !images.is_empty() {
        lines.push(format!("- images: {}", images.join(", ")));
    }
    if let Some((kind, name)) = util::controlled_by(obj) {
        lines.push(format!("- owned by {kind}/{name}"));
    }
    if let Some(selector) = selector_of(obj) {
        lines.push(format!("- selector: {selector}"));
    }
    if let Some(usage) = usage_line(conn, key, obj) {
        lines.push(format!("- usage: {usage}"));
    }
    if key == "Node" {
        lines.extend(node_facts(obj));
    }
    if key == "Service" {
        lines.extend(service_facts(conn, obj));
    }

    if !pods.is_empty() {
        lines.push(format!("- pods ({}):", pods.len()));
        lines.extend(pods.iter().take(PODS_SHOWN).map(|pod| format!("  - {}", pod.text)));
        if pods.len() > PODS_SHOWN {
            lines.push(format!(
                "  - … {} more; list_resources reads the rest",
                pods.len() - PODS_SHOWN
            ));
        }
    } else if key == "Service" {
        lines.push("- pods: none match the selector, so the Service has no backends".into());
    }

    let warnings = warnings(conn, key, obj, &pods);
    if !warnings.is_empty() {
        lines.push("- recent warnings:".into());
        lines.extend(warnings.iter().take(EVENTS_SHOWN).map(|event| format!("  - {event}")));
    }

    // The snapshot decides the question: a pod that is Running but not ready is still a pod with a
    // problem, and asking "what is going wrong" is the right first move there.
    let unhealthy = is_unhealthy(key, obj, &status) || !warnings.is_empty() || pods.iter().any(|pod| pod.unhealthy);
    Focus {
        label,
        brief: cap(&lines.join("\n"), BRIEF_CAP),
        unhealthy,
    }
}

/// Whether the object's own state says something is wrong, which the status word alone cannot always
/// say: a pod reports "Running" while its containers are not ready yet.
fn is_unhealthy(key: &str, obj: &DynamicObject, status: &str) -> bool {
    if !matches!(util::status_health(status), util::Health::Ok | util::Health::Neutral) {
        return true;
    }
    if key == "Pod" {
        let summary = util::pod_summary(obj);
        return summary.ready < summary.total;
    }
    false
}

/// The one-line name of an object: its kind without the API group.
pub fn label_for(key: &str, obj: &DynamicObject) -> String {
    let kind = key.split('.').next().unwrap_or(key);
    let namespace = util::namespace(obj);
    if namespace.is_empty() {
        format!("{kind} {}", util::name(obj))
    } else {
        format!("{kind} {namespace}/{}", util::name(obj))
    }
}

/// The status the list's Status column prints, so the brief agrees with what the user saw. For the
/// kinds without a status column of their own, the condition that decides them: a workload reads
/// "Available", not "Available True", so the same health wording as the rest of the app applies.
fn status_of(key: &str, obj: &DynamicObject) -> String {
    match key {
        "Pod" => util::pod_status(obj),
        "Node" => columns::node_status(obj),
        _ => {
            let Some(condition) = arr_at(obj, "/status/conditions")
                .iter()
                .find(|c| matches!(vstr(c, "/type"), "Ready" | "Available" | "Established" | "Synced"))
            else {
                return String::new();
            };
            if vstr(condition, "/status") == "True" {
                return vstr(condition, "/type").to_string();
            }
            let reason = vstr(condition, "/reason");
            if reason.is_empty() {
                format!("{}={}", vstr(condition, "/type"), vstr(condition, "/status"))
            } else {
                format!("{}={} ({reason})", vstr(condition, "/type"), vstr(condition, "/status"))
            }
        }
    }
}

/// The figures the details drawer leads with, rendered as one line of facts.
fn summary_facts(key: &str, obj: &DynamicObject) -> Vec<String> {
    let n = |ptr: &str| util::i64_at(obj, ptr).unwrap_or(0);
    let mut facts = Vec::new();
    match key {
        "Pod" => {
            let summary = util::pod_summary(obj);
            facts.push(format!("ready {}/{}", summary.ready, summary.total));
            facts.push(format!("restarts {}", summary.restarts));
            let node = str_at(obj, "/spec/nodeName");
            if !node.is_empty() {
                facts.push(format!("node {node}"));
            }
            let qos = str_at(obj, "/status/qosClass");
            if !qos.is_empty() {
                facts.push(format!("QoS {qos}"));
            }
            let ip = str_at(obj, "/status/podIPs/0/ip");
            if !ip.is_empty() {
                facts.push(format!("pod IP {ip}"));
            }
        }
        "Deployment.apps" | "ReplicaSet.apps" | "ReplicationController" | "StatefulSet.apps" => {
            let want = util::i64_at(obj, "/spec/replicas").unwrap_or(1);
            facts.push(format!("ready {}/{}", n("/status/readyReplicas"), want));
            facts.push(format!("up to date {}", n("/status/updatedReplicas")));
            facts.push(format!("available {}", n("/status/availableReplicas")));
        }
        "DaemonSet.apps" => facts.push(format!(
            "ready {}/{}",
            n("/status/numberReady"),
            n("/status/desiredNumberScheduled")
        )),
        "Job.batch" => facts.push(format!(
            "completions {}/{}",
            n("/status/succeeded"),
            util::i64_at(obj, "/spec/completions").unwrap_or(1)
        )),
        "CronJob.batch" => {
            facts.push(format!("schedule {}", str_at(obj, "/spec/schedule")));
            let suspended = util::get(obj, "/spec/suspend").and_then(|v| v.as_bool()) == Some(true);
            facts.push(format!("suspended {suspended}"));
        }
        _ => {}
    }
    facts
}

/// The container images a pod or workload would run, tags included: a wrong tag is a common cause
/// and the one fact a log tail never reveals.
fn images_of(obj: &DynamicObject) -> Vec<String> {
    let mut images: Vec<String> = Vec::new();
    for path in [
        "/spec/containers",
        "/spec/initContainers",
        "/spec/template/spec/containers",
        "/spec/template/spec/initContainers",
        "/spec/jobTemplate/spec/template/spec/containers",
    ] {
        for container in arr_at(obj, path) {
            let image = vstr(container, "/image");
            if !image.is_empty() && !images.iter().any(|seen| seen == image) {
                images.push(image.to_string());
            }
        }
    }
    images.truncate(IMAGES_SHOWN);
    images
}

/// A workload's or a Service's label selector, rendered as `app=api,tier=web`.
fn selector_of(obj: &DynamicObject) -> Option<String> {
    let selector = util::get(obj, "/spec/selector/matchLabels").or(util::get(obj, "/spec/selector"))?;
    let text = util::selector_text(Some(selector));
    (!text.is_empty()).then_some(text)
}

/// The pods a workload, a Service or a node has under it. A pod has none: it is its own subject.
fn related_pods(conn: &Connection, key: &str, obj: &DynamicObject) -> Vec<PodLine> {
    let Some(store) = conn.store("Pod") else {
        return Vec::new();
    };
    let namespace = util::namespace(obj);
    let mut pods: Vec<Arc<DynamicObject>> = match key {
        "Pod" => return Vec::new(),
        "Node" => store
            .list()
            .into_iter()
            .filter(|pod| str_at(pod, "/spec/nodeName") == util::name(obj))
            .collect(),
        "Service" => {
            let Some(selector) = util::get(obj, "/spec/selector") else {
                return Vec::new();
            };
            store
                .list()
                .into_iter()
                .filter(|pod| util::namespace(pod) == namespace && util::selector_matches(selector, pod))
                .collect()
        }
        _ => {
            let Some(selector) = util::get(obj, "/spec/selector/matchLabels").or(util::get(obj, "/spec/selector"))
            else {
                return Vec::new();
            };
            store
                .list()
                .into_iter()
                .filter(|pod| util::namespace(pod) == namespace && util::selector_matches(selector, pod))
                .collect()
        }
    };
    // Unhealthy pods first: the brief is read to find what is broken, not to take inventory.
    pods.sort_by_key(|pod| {
        let summary = util::pod_summary(pod);
        (
            matches!(util::status_health(&summary.status), util::Health::Ok),
            std::cmp::Reverse(summary.restarts),
            util::name(pod).to_string(),
        )
    });
    pods.into_iter()
        .map(|pod| {
            let summary = util::pod_summary(&pod);
            let mut text = format!(
                "{} ({}/{}, {}, {} restarts, {})",
                util::name(&pod),
                summary.ready,
                summary.total,
                summary.status,
                summary.restarts,
                util::age(&pod)
            );
            if let Some(last) = last_termination(&pod) {
                text.push_str(&format!(": last {last}"));
            }
            PodLine {
                name: util::name(&pod).to_string(),
                namespace: util::namespace(&pod).to_string(),
                text,
                uid: util::uid(&pod).to_string(),
                unhealthy: !matches!(util::status_health(&summary.status), util::Health::Ok),
            }
        })
        .collect()
}

/// Why a container last stopped, for the pods that keep restarting: OOMKilled and an exit code
/// say more than the restart count alone.
fn last_termination(pod: &DynamicObject) -> Option<String> {
    for cohort in ["/status/containerStatuses", "/status/initContainerStatuses"] {
        for status in arr_at(pod, cohort) {
            // A container that never restarted has no last state; the next one may.
            let Some(terminated) = status.pointer("/lastState/terminated") else {
                continue;
            };
            let reason = vstr(terminated, "/reason");
            let reason = if reason.is_empty() { "terminated" } else { reason };
            let exit = vi64(terminated, "/exitCode").unwrap_or_default();
            let when = util::ago(vstr(terminated, "/finishedAt"));
            let when = if when.is_empty() {
                String::new()
            } else {
                format!(" {when} ago")
            };
            return Some(format!("{} {reason} (exit {exit}){when}", vstr(status, "/name")));
        }
    }
    None
}

/// The warnings the cluster recorded for the object and for the pods behind it: for a workload the
/// useful event names the crashing pod, not the controller.
fn warnings(conn: &Connection, key: &str, obj: &DynamicObject, pods: &[PodLine]) -> Vec<String> {
    if key == "Event" {
        return Vec::new();
    }
    let Some(store) = conn.store("Event") else {
        return Vec::new();
    };
    // Events point at their object by uid. Without one — hand-built objects, some controllers —
    // the kind, namespace and name decide instead. A pod event may also name the pod's owner (the
    // controller's name is a prefix of the pod's), which is how some controllers label it.
    let mut uids = vec![util::uid(obj).to_string()];
    uids.extend(pods.iter().map(|pod| pod.uid.clone()));
    uids.retain(|uid| !uid.is_empty());
    let owner = key.split('.').next().unwrap_or(key).to_string();

    let mut events: Vec<Arc<DynamicObject>> = store
        .list()
        .into_iter()
        .filter(|event| {
            if str_at(event, "/type") != "Warning" {
                return false;
            }
            let uid = str_at(event, "/involvedObject/uid");
            if !uid.is_empty() {
                return uids.iter().any(|known| known == uid);
            }
            let namespace = str_at(event, "/involvedObject/namespace");
            let kind = str_at(event, "/involvedObject/kind");
            let name = str_at(event, "/involvedObject/name");
            if kind == owner && name == util::name(obj) {
                return namespaces_agree(namespace, util::namespace(obj));
            }
            kind == "Pod"
                && pods.iter().any(|pod| {
                    namespaces_agree(namespace, &pod.namespace)
                        && (pod.name == name || pod.name.starts_with(&format!("{name}-")))
                })
        })
        .collect();
    events.sort_by_key(|event| std::cmp::Reverse(columns::event_time(event).to_string()));
    // The same warning repeats across the pods of one workload; one line per distinct reason.
    let mut seen: Vec<(String, String)> = Vec::new();
    let mut lines = Vec::new();
    for event in events {
        let reason = str_at(&event, "/reason").to_string();
        let message = str_at(&event, "/message").to_string();
        if seen.iter().any(|(r, m)| *r == reason && *m == message) {
            continue;
        }
        seen.push((reason.clone(), message.clone()));
        let count = util::i64_at(&event, "/count").unwrap_or(1);
        let age = util::ago(columns::event_time(&event));
        let age = if age.is_empty() {
            String::new()
        } else {
            format!(", {age} ago")
        };
        let object = str_at(&event, "/involvedObject/name");
        let object = if object.is_empty() || object == util::name(obj) {
            String::new()
        } else {
            format!(" [{object}]")
        };
        lines.push(format!("{reason}: {message} (×{count}{age}){object}"));
    }
    lines
}

/// Whether an event's namespace can be this object's: an event with no namespace is taken as the
/// object's own (cluster-scoped objects leave it out), anything else must match.
fn namespaces_agree(event: &str, object: &str) -> bool {
    event.is_empty() || object.is_empty() || event == object
}

/// A pod's or a node's live usage against its requests and limits.
fn usage_line(conn: &Connection, key: &str, obj: &DynamicObject) -> Option<String> {
    let metrics = conn.metrics.read().unwrap();
    match key {
        "Pod" => {
            let usage = metrics
                .pods
                .get(&(util::namespace(obj).into(), util::name(obj).into()))?;
            let requested = |resource: &str, field: &str| {
                let value = util::pod_resource(obj, field, resource);
                if value <= 0.0 {
                    return String::new();
                }
                let value = if resource == "cpu" {
                    util::fmt_cpu(value)
                } else {
                    util::fmt_bytes(value)
                };
                format!(", {field} {value}")
            };
            Some(format!(
                "CPU {}{}{}, memory {}{}{}",
                util::fmt_cpu(usage.cpu),
                requested("cpu", "requests"),
                requested("cpu", "limits"),
                util::fmt_bytes(usage.memory),
                requested("memory", "requests"),
                requested("memory", "limits")
            ))
        }
        "Node" => {
            let usage = metrics.nodes.get(util::name(obj))?;
            Some(format!(
                "CPU {} of {}, memory {} of {}",
                util::fmt_cpu(usage.cpu),
                str_at(obj, "/status/allocatable/cpu"),
                util::fmt_bytes(usage.memory),
                util::fmt_bytes(util::bytes(str_at(obj, "/status/allocatable/memory")))
            ))
        }
        _ => None,
    }
}

/// A node's capacity and the pressures that decide whether it can take work.
fn node_facts(obj: &DynamicObject) -> Vec<String> {
    let mut facts = vec![format!(
        "- capacity: CPU {} · memory {} · pods {}",
        str_at(obj, "/status/capacity/cpu"),
        str_at(obj, "/status/capacity/memory"),
        str_at(obj, "/status/capacity/pods")
    )];
    let pressure: Vec<&str> = arr_at(obj, "/status/conditions")
        .iter()
        .filter(|c| {
            vstr(c, "/status") == "True"
                && matches!(vstr(c, "/type"), "MemoryPressure" | "DiskPressure" | "PIDPressure")
        })
        .map(|c| vstr(c, "/type"))
        .collect();
    if !pressure.is_empty() {
        facts.push(format!("- pressure: {}", pressure.join(", ")));
    }
    facts
}

/// A Service's type, address, ports and how many endpoints are actually behind it: the usual reason
/// a Service "does nothing" is an empty or unready endpoint set.
fn service_facts(conn: &Connection, obj: &DynamicObject) -> Vec<String> {
    // Older objects and hand-written fixtures carry only the singular `clusterIP`.
    let listed = str_at(obj, "/spec/clusterIPs/0");
    let cluster_ip = if listed.is_empty() {
        str_at(obj, "/spec/clusterIP")
    } else {
        listed
    };
    let mut facts = vec![format!(
        "- type {} · cluster IP {}",
        str_at(obj, "/spec/type"),
        cluster_ip
    )];
    let ports: Vec<String> = arr_at(obj, "/spec/ports")
        .iter()
        .map(|port| {
            let name = vstr(port, "/name");
            let name = if name.is_empty() {
                String::new()
            } else {
                format!("{name}: ")
            };
            let target = port
                .get("targetPort")
                .map(|t| t.to_string().trim_matches('"').to_string())
                .unwrap_or_default();
            format!(
                "{name}{}->{target}/{}",
                vi64(port, "/port").unwrap_or(0),
                vstr(port, "/protocol")
            )
        })
        .collect();
    if !ports.is_empty() {
        facts.push(format!("- ports: {}", ports.join(", ")));
    }
    match conn
        .store("Endpoints")
        .and_then(|store| store.get(util::namespace(obj), util::name(obj)))
    {
        Some(endpoints) => {
            let ready: usize = arr_at(&endpoints, "/subsets")
                .iter()
                .map(|set| util::varr(set, "/addresses").len())
                .sum();
            let not_ready: usize = arr_at(&endpoints, "/subsets")
                .iter()
                .map(|set| util::varr(set, "/notReadyAddresses").len())
                .sum();
            facts.push(format!("- endpoints: {ready} ready, {not_ready} not ready"));
        }
        // A Service with no Endpoints object has nothing behind it at all, which is the answer to
        // the most common question about one.
        None => facts.push("- endpoints: none (no Endpoints object, so no pod matches the selector)".into()),
    }
    facts
}

/// `text` cut to `limit` characters without splitting one, plus a note saying more is available.
fn cap(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    let mut out: String = text.chars().take(limit).collect();
    out.push_str("\n…[brief cut short; read the object with tools for the rest]");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::k8s::conn::Connection;

    fn demo() -> Connection {
        crate::demo::connection(eframe::egui::Context::default()).expect("the demo cluster connects")
    }

    fn object(conn: &Connection, key: &str, namespace: &str, name: &str) -> Arc<DynamicObject> {
        conn.store(key)
            .and_then(|store| store.get(namespace, name))
            .unwrap_or_else(|| panic!("{key} {namespace}/{name} is in the demo"))
    }

    #[tokio::test]
    async fn a_crashing_workload_brief_names_the_pod_its_restarts_and_its_warnings() {
        let conn = demo();
        let deployment = object(&conn, "Deployment.apps", "payments", "payment-worker");
        let focus = for_object(&conn, "Deployment.apps", &deployment);

        assert_eq!(focus.label, "Deployment payments/payment-worker");
        assert!(focus.unhealthy, "a workload with no ready replicas is unhealthy");
        let brief = &focus.brief;
        // The image, tags included: the fact a log tail never shows.
        assert!(brief.contains("ghcr.io/acme/payment-worker:0.31.0"), "{brief}");
        assert!(brief.contains("ready 0/1"), "{brief}");
        // The pod behind it, with its status and restarts.
        assert!(brief.contains("CrashLoopBackOff"), "{brief}");
        assert!(brief.contains("27 restarts"), "{brief}");
        // The warning sits under the pod, not the controller, and the brief finds it there.
        assert!(brief.contains("recent warnings:"), "{brief}");
        assert!(
            brief.contains("BackOff: Back-off restarting failed container"),
            "{brief}"
        );
        // The selector is spelled out, so a Service question can be answered from the same brief.
        assert!(brief.contains("selector: app=payment-worker"), "{brief}");
        // The prepared question asks what is wrong rather than what the object does.
        assert!(
            focus
                .question()
                .starts_with("What is going wrong with Deployment payments/payment-worker")
        );
    }

    #[tokio::test]
    async fn a_healthy_workload_brief_asks_what_it_does() {
        let conn = demo();
        let deployment = object(&conn, "Deployment.apps", "web", "storefront");
        let focus = for_object(&conn, "Deployment.apps", &deployment);
        assert!(!focus.unhealthy, "{}", focus.brief);
        assert!(focus.brief.contains("ready 2/2"), "{}", focus.brief);
        assert!(focus.question().starts_with("Explain what Deployment web/storefront"));
    }

    #[tokio::test]
    async fn a_pod_brief_carries_its_own_state_and_no_pod_list() {
        let conn = demo();
        let pods = conn.store("Pod").expect("pods").list();
        let pod = pods
            .iter()
            .find(|pod| util::namespace(pod) == "payments" && util::pod_status(pod) != "Running")
            .expect("the demo has a pod that is not Running");
        let focus = for_object(&conn, "Pod", pod);
        assert!(focus.label.starts_with("Pod payments/"), "{}", focus.label);
        assert!(focus.brief.contains("restarts"), "{}", focus.brief);
        // A pod is its own subject: listing itself under "pods" would be noise.
        assert!(!focus.brief.contains("- pods ("), "{}", focus.brief);
        assert!(focus.unhealthy, "{}", focus.brief);
        // A pod names the controller that owns it, so the assistant can widen the question itself.
        assert!(focus.brief.contains("- owned by ReplicaSet/"), "{}", focus.brief);
    }

    #[tokio::test]
    async fn a_service_brief_counts_its_endpoints() {
        let conn = demo();
        let services = conn.store("Service").expect("services").list();
        let service = services.first().expect("the demo has a Service");
        let focus = for_object(&conn, "Service", service);
        assert!(
            focus.brief.contains("- endpoints:") || focus.brief.contains("no backends"),
            "{}",
            focus.brief
        );
        assert!(
            focus.brief.contains("- ports:") || focus.brief.contains("type "),
            "{}",
            focus.brief
        );
    }

    /// A pod whose phase is Running but whose container never became ready: `kubectl` prints
    /// "Running" for it, so the brief has to look past the status word to see the trouble.
    fn running_but_not_ready() -> DynamicObject {
        serde_json::from_value(serde_json::json!({
            "apiVersion": "v1", "kind": "Pod",
            "metadata": {"name": "api-1", "namespace": "shop", "uid": "uid-api-1", "creationTimestamp": "2026-11-24T00:00:00Z"},
            "spec": {"containers": [{"name": "api", "image": "ghcr.io/acme/api:1.0"}]},
            "status": {
                "phase": "Running",
                "conditions": [{"type": "Ready", "status": "False"}],
                "containerStatuses": [{"name": "api", "ready": false, "started": false, "restartCount": 0}],
            },
        }))
        .expect("a pod")
    }

    #[tokio::test]
    async fn a_running_pod_that_is_not_ready_is_still_asked_what_is_wrong() {
        let conn = demo();
        let pod = running_but_not_ready();
        let focus = for_object(&conn, "Pod", &pod);
        assert_eq!(focus.label, "Pod shop/api-1");
        assert!(focus.brief.contains("status Running"), "{}", focus.brief);
        assert!(focus.brief.contains("ready 0/1"), "{}", focus.brief);
        assert!(focus.unhealthy, "a pod that is not ready is unhealthy: {}", focus.brief);
        assert!(focus.question().starts_with("What is going wrong with Pod shop/api-1"));
    }

    #[test]
    fn a_long_brief_is_cut_with_a_note_that_more_is_readable() {
        let text = "x\n".repeat(6_000);
        let capped = cap(&text, 100);
        assert!(capped.chars().count() < text.chars().count());
        assert!(capped.ends_with("read the object with tools for the rest]"));
    }

    #[tokio::test]
    async fn the_label_drops_the_api_group_and_keeps_cluster_scoped_kinds_flat() {
        let conn = demo();
        let node = conn
            .store("Node")
            .expect("nodes")
            .list()
            .first()
            .cloned()
            .expect("a node");
        assert_eq!(label_for("Node", &node), format!("Node {}", util::name(&node)));
    }
}
