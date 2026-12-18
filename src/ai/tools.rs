//! The agent's tool catalogue: JSON schemas for the providers, one-line approval summaries, a
//! bounded executor and an RBAC precheck. Read tools run as soon as the model asks for them;
//! write tools are only executed after the user approves and [`check`] passed.

use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context as _, Result, bail, ensure};
use k8s_openapi::api::core::v1::Pod;
use kube::api::{Api, DynamicObject, ListParams, LogParams};
use serde_json::{Value, json};

use super::agent::{AgentContext, explore_system_prompt};
use super::{ChatTurn, Risk, ToolDef, TurnOutput};
use crate::k8s::conn::Connection;
use crate::k8s::{helm, ops};

/// What the UI tells the executor about the session.
#[derive(Default, Clone)]
pub struct ToolOptions {
    /// Whether the user lets the assistant read Secret values (and Helm values).
    pub reveal_secrets: bool,
    /// Labels of connected clusters, for list_clusters.
    pub clusters: Vec<String>,
}

/// An arguments schema: an object with the given properties, the named ones required.
fn schema(properties: Value, required: &[&str]) -> Value {
    let mut object = json!({"type":"object","properties":properties});
    if !required.is_empty() {
        object["required"] = json!(required);
    }
    object
}

/// Every tool the agent may call, read tools first, in stable order.
pub fn registry() -> Vec<ToolDef> {
    vec![
        // Read tools: executed without approval.
        ToolDef {
            name: "list_clusters",
            description: "List the clusters currently connected in Kaleido.",
            parameters: schema(json!({}), &[]),
            write: false,
            risk: Risk::Low,
            destructive: false,
            concurrent_safe: true,
        },
        ToolDef {
            name: "list_kinds",
            description: "List the resource kinds the cluster serves, with group, scope and verbs.",
            parameters: schema(json!({}), &[]),
            write: false,
            risk: Risk::Low,
            destructive: false,
            concurrent_safe: true,
        },
        ToolDef {
            name: "list_resources",
            description: "List objects of a kind with name, namespace and creation timestamp.",
            parameters: schema(
                json!({
                    "kind": {"type":"string","description":"Kind key, e.g. Pod or Deployment.apps"},
                    "namespace": {"type":"string","description":"Namespace to list; omit for all"},
                    "limit": {"type":"integer","description":"1-100, default 50"},
                }),
                &["kind"],
            ),
            write: false,
            risk: Risk::Low,
            destructive: false,
            concurrent_safe: true,
        },
        ToolDef {
            name: "get_resource",
            description: "Read one Kubernetes object as JSON. Secret values are redacted unless the user lets the assistant read them.",
            parameters: schema(
                json!({
                    "kind": {"type":"string","description":"Kind key, e.g. Pod or Deployment.apps"},
                    "namespace": {"type":"string","description":"Namespace of the object"},
                    "name": {"type":"string","description":"Name of the object"},
                }),
                &["kind", "name"],
            ),
            write: false,
            risk: Risk::Low,
            destructive: false,
            concurrent_safe: true,
        },
        ToolDef {
            name: "get_pod_logs",
            description: "Read a bounded tail of one pod container's logs.",
            parameters: schema(
                json!({
                    "namespace": {"type":"string"},
                    "pod": {"type":"string"},
                    "container": {"type":"string","description":"Container name; optional for single-container pods"},
                    "tail": {"type":"integer","description":"1-200 lines, default 100"},
                }),
                &["namespace", "pod"],
            ),
            write: false,
            risk: Risk::Low,
            destructive: false,
            concurrent_safe: true,
        },
        ToolDef {
            name: "get_events",
            description: "Read recent Kubernetes events, most recent first.",
            parameters: schema(
                json!({"namespace": {"type":"string","description":"Namespace; omit for all"}}),
                &[],
            ),
            write: false,
            risk: Risk::Low,
            destructive: false,
            concurrent_safe: true,
        },
        ToolDef {
            name: "get_metrics",
            description: "Read CPU and memory usage of pods and nodes from metrics-server.",
            parameters: schema(
                json!({
                    "namespace": {"type":"string","description":"Filter pods by namespace"},
                    "pod": {"type":"string","description":"Filter by pod name"},
                    "node": {"type":"string","description":"Filter by node name"},
                }),
                &[],
            ),
            write: false,
            risk: Risk::Low,
            destructive: false,
            concurrent_safe: true,
        },
        ToolDef {
            name: "query_traffic",
            description: "Search Kaleido's active traffic capture with a traffic query and get matching exchanges. Requires a capture that is running.",
            parameters: schema(
                json!({
                    "query": {"type":"string","description":"Traffic query, e.g. status:5xx dst:checkout age:<5m"},
                    "limit": {"type":"integer","description":"1-100 rows, default 100"},
                }),
                &["query"],
            ),
            write: false,
            risk: Risk::Low,
            destructive: false,
            concurrent_safe: true,
        },
        ToolDef {
            name: "service_map",
            description: "Summarize request counts, errors and latency between services from the active traffic capture.",
            parameters: schema(
                json!({"include_dns": {"type":"boolean","description":"Include DNS exchanges"}}),
                &[],
            ),
            write: false,
            risk: Risk::Low,
            destructive: false,
            concurrent_safe: true,
        },
        ToolDef {
            name: "list_helm_releases",
            description: "List the Helm releases installed in the cluster.",
            parameters: schema(json!({}), &[]),
            write: false,
            risk: Risk::Low,
            destructive: false,
            concurrent_safe: true,
        },
        ToolDef {
            name: "get_helm_release",
            description: "Read a Helm release's revision history, and its user-supplied values when Secret access is allowed.",
            parameters: schema(
                json!({
                    "name": {"type":"string"},
                    "namespace": {"type":"string"},
                }),
                &["name", "namespace"],
            ),
            write: false,
            risk: Risk::Low,
            destructive: false,
            concurrent_safe: true,
        },
        ToolDef {
            name: "istio_status",
            description: "Inspect the Istio service mesh: control planes (revision, version, readiness), revision tags, namespace injection bindings, proxy versions and proxies older than their control plane.",
            parameters: schema(json!({}), &[]),
            write: false,
            risk: Risk::Low,
            destructive: false,
            concurrent_safe: true,
        },
        ToolDef {
            name: "find_references",
            description: "For a ConfigMap or Secret, find the workloads and pods that use it; for a workload or pod, list the ConfigMaps and Secrets it uses. Use it to trace the blast radius of a config change or a missing config.",
            parameters: schema(
                json!({
                    "kind": {"type":"string","description":"ConfigMap, Secret, or a workload kind such as Deployment, StatefulSet, DaemonSet, Job, CronJob, Pod"},
                    "name": {"type":"string"},
                    "namespace": {"type":"string"},
                }),
                &["kind", "name", "namespace"],
            ),
            write: false,
            risk: Risk::Low,
            destructive: false,
            concurrent_safe: true,
        },
        ToolDef {
            name: "can_i",
            description: "Check whether the current kubeconfig identity may perform an action (SelfSubjectAccessReview).",
            parameters: schema(
                json!({
                    "verb": {"type":"string","description":"get, list, create, patch, delete, …"},
                    "group": {"type":"string","description":"API group; empty for core"},
                    "resource": {"type":"string","description":"Plural resource name, e.g. pods"},
                    "namespace": {"type":"string"},
                    "name": {"type":"string"},
                    "subresource": {"type":"string","description":"e.g. exec or log"},
                }),
                &["verb", "resource"],
            ),
            write: false,
            risk: Risk::Low,
            destructive: false,
            concurrent_safe: true,
        },
        // The model's planning tool. No executor by design: like open_port_forward, the chat UI
        // intercepts the call and applies the plan to its own checklist state instead of running
        // it here. `execute` refuses this tool if a call ever slips through.
        ToolDef {
            name: "todo_write",
            description: "Write the whole task plan for the current request, replacing the previous list. Use it to track multi-step work; keep at most one item in_progress; mark items completed as you finish them.",
            parameters: schema(
                json!({
                    "todos": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "content": {"type": "string", "minLength": 1},
                                "status": {"type": "string", "enum": ["pending", "in_progress", "completed"]},
                                "priority": {"type": "string", "enum": ["high", "medium", "low"]},
                            },
                            "required": ["content", "status", "priority"],
                        },
                    },
                }),
                &["todos"],
            ),
            write: false,
            risk: Risk::Low,
            destructive: false,
            concurrent_safe: true,
        },
        // The read-only explorer sub-agent dispatch (derived from zai-org/ZCode, Apache-2.0).
        // Its executor lives in [`run_explore`], which the chat UI calls directly: the dispatch
        // needs the provider credentials and reports loop progress the transcript does not
        // carry. `execute` refuses this tool if a call ever slips through.
        ToolDef {
            name: "explore",
            description: "Dispatch a read-only explorer sub-agent to sweep the cluster (lists, logs, events, metrics) and return a findings report. Use for broad multi-resource investigations that would flood the main transcript.",
            parameters: schema(
                json!({
                    "prompt": {"type": "string", "description": "Self-contained research brief for the explorer agent"},
                    "breadth": {"type": "string", "enum": ["medium", "very thorough"], "description": "How widely to sweep; default medium"},
                }),
                &["prompt"],
            ),
            write: false,
            risk: Risk::Low,
            destructive: false,
            concurrent_safe: false,
        },
        // Write tools: shown to the user and RBAC-prechecked before they run.
        ToolDef {
            name: "scale",
            description: "Set the replica count of a workload (Deployment, StatefulSet, ReplicaSet).",
            parameters: schema(
                json!({
                    "kind": {"type":"string"},
                    "namespace": {"type":"string"},
                    "name": {"type":"string"},
                    "replicas": {"type":"integer"},
                }),
                &["kind", "namespace", "name", "replicas"],
            ),
            write: true,
            risk: Risk::Medium,
            destructive: false,
            concurrent_safe: false,
        },
        ToolDef {
            name: "restart",
            description: "Restart the rollout of a Deployment, StatefulSet or DaemonSet.",
            parameters: schema(
                json!({
                    "kind": {"type":"string"},
                    "namespace": {"type":"string"},
                    "name": {"type":"string"},
                }),
                &["kind", "namespace", "name"],
            ),
            write: true,
            risk: Risk::Medium,
            destructive: false,
            concurrent_safe: false,
        },
        ToolDef {
            name: "delete",
            description: "Delete a Kubernetes object.",
            parameters: schema(
                json!({
                    "kind": {"type":"string"},
                    "namespace": {"type":"string","description":"Namespace; omit for cluster-scoped objects"},
                    "name": {"type":"string"},
                }),
                &["kind", "name"],
            ),
            write: true,
            risk: Risk::Critical,
            destructive: true,
            concurrent_safe: false,
        },
        ToolDef {
            name: "patch",
            description: "Apply a JSON merge patch to an object.",
            parameters: schema(
                json!({
                    "kind": {"type":"string"},
                    "namespace": {"type":"string","description":"Namespace; omit for cluster-scoped objects"},
                    "name": {"type":"string"},
                    "patch": {"type":"object","description":"JSON merge patch to apply"},
                }),
                &["kind", "name", "patch"],
            ),
            write: true,
            risk: Risk::High,
            // A merge patch can remove fields as easily as add them, so it is destructive even
            // though it never deletes whole objects.
            destructive: true,
            concurrent_safe: false,
        },
        ToolDef {
            name: "apply_yaml",
            description: "Server-side apply a YAML document of one or more objects.",
            parameters: schema(
                json!({"yaml": {"type":"string","description":"The YAML document to apply"}}),
                &["yaml"],
            ),
            write: true,
            risk: Risk::High,
            destructive: true,
            concurrent_safe: false,
        },
        ToolDef {
            name: "cordon",
            description: "Mark a node unschedulable.",
            parameters: schema(json!({"node": {"type":"string"}}), &["node"]),
            write: true,
            risk: Risk::Low,
            destructive: false,
            concurrent_safe: false,
        },
        ToolDef {
            name: "uncordon",
            description: "Mark a node schedulable again.",
            parameters: schema(json!({"node": {"type":"string"}}), &["node"]),
            write: true,
            risk: Risk::Low,
            destructive: false,
            concurrent_safe: false,
        },
        ToolDef {
            name: "drain",
            description: "Cordon a node and evict its pods; DaemonSet and mirror pods stay.",
            parameters: schema(json!({"node": {"type":"string"}}), &["node"]),
            write: true,
            risk: Risk::High,
            // Evicting pods moves running workloads off the node, so it is destructive even
            // though DaemonSet and mirror pods survive.
            destructive: true,
            concurrent_safe: false,
        },
        ToolDef {
            name: "suspend_cronjob",
            description: "Suspend or resume a CronJob.",
            parameters: schema(
                json!({
                    "namespace": {"type":"string"},
                    "name": {"type":"string"},
                    "suspend": {"type":"boolean"},
                }),
                &["namespace", "name", "suspend"],
            ),
            write: true,
            risk: Risk::Low,
            destructive: false,
            concurrent_safe: false,
        },
        ToolDef {
            name: "trigger_cronjob",
            description: "Run a CronJob now by creating a Job from its template.",
            parameters: schema(
                json!({
                    "namespace": {"type":"string"},
                    "name": {"type":"string"},
                }),
                &["namespace", "name"],
            ),
            write: true,
            risk: Risk::Medium,
            destructive: false,
            concurrent_safe: false,
        },
        ToolDef {
            name: "exec_pod",
            description: "Run a bounded, non-interactive command in a pod container.",
            parameters: schema(
                json!({
                    "namespace": {"type":"string"},
                    "pod": {"type":"string"},
                    "container": {"type":"string","description":"Container name; optional for single-container pods"},
                    "command": {"type":["string","array"],"description":"A shell-style command line, or an array of words"},
                }),
                &["namespace", "pod", "command"],
            ),
            write: true,
            // Arbitrary command execution in the cluster, even though the tool's own effect is
            // read-shaped: risk tracks what the command could do, not what the schema does.
            risk: Risk::High,
            destructive: false,
            concurrent_safe: false,
        },
        ToolDef {
            name: "helm_rollback",
            description: "Roll a Helm release back to a previous revision.",
            parameters: schema(
                json!({
                    "name": {"type":"string"},
                    "namespace": {"type":"string"},
                    "revision": {"type":"integer"},
                }),
                &["name", "namespace", "revision"],
            ),
            write: true,
            risk: Risk::High,
            destructive: false,
            concurrent_safe: false,
        },
        ToolDef {
            name: "helm_uninstall",
            description: "Uninstall a Helm release.",
            parameters: schema(
                json!({
                    "name": {"type":"string"},
                    "namespace": {"type":"string"},
                }),
                &["name", "namespace"],
            ),
            write: true,
            risk: Risk::Critical,
            destructive: true,
            concurrent_safe: false,
        },
        // No executor by design: a port forward is opened by the interface, which shows the
        // existing forward dialog for the user to confirm. `execute` refuses this tool; the UI
        // intercepts the call before it gets there.
        ToolDef {
            name: "open_port_forward",
            description: "Ask to forward a localhost port to a pod or service; Kaleido opens its port-forwarding dialog for the user.",
            parameters: schema(
                json!({
                    "kind": {"type":"string","description":"Pod or Service; Pod by default"},
                    "namespace": {"type":"string"},
                    "name": {"type":"string"},
                    "port": {"type":"integer","description":"Target port on the pod or service"},
                }),
                &["namespace", "name", "port"],
            ),
            write: true,
            risk: Risk::Medium,
            destructive: false,
            concurrent_safe: false,
        },
    ]
}

/// The definition of one tool by name.
pub fn tool(name: &str) -> Option<ToolDef> {
    registry().into_iter().find(|def| def.name == name)
}

fn text_arg(args: &Value, key: &str) -> String {
    args[key].as_str().unwrap_or_default().trim().to_string()
}

fn target_text(args: &Value, key: &str) -> String {
    let name = text_arg(args, key);
    let namespace = text_arg(args, "namespace");
    if namespace.is_empty() {
        name
    } else {
        format!("{namespace}/{name}")
    }
}

/// One human-readable line for the approval card and the audit trail.
pub fn approval_summary(name: &str, args: &Value) -> String {
    let target = |key: &str| target_text(args, key);
    match name {
        "list_clusters" => "List connected clusters".into(),
        "list_kinds" => "List served kinds".into(),
        "list_resources" => {
            let namespace = text_arg(args, "namespace");
            if namespace.is_empty() {
                format!("List {} objects", text_arg(args, "kind"))
            } else {
                format!("List {} objects in {namespace}", text_arg(args, "kind"))
            }
        }
        "get_resource" => format!("Read {} {}", text_arg(args, "kind"), target("name")),
        "get_pod_logs" => {
            let container = text_arg(args, "container");
            if container.is_empty() {
                format!("Read logs of pod {}", target("pod"))
            } else {
                format!("Read logs of container {container} in pod {}", target("pod"))
            }
        }
        "get_events" => {
            let namespace = text_arg(args, "namespace");
            if namespace.is_empty() {
                "Read recent events".into()
            } else {
                format!("Read recent events in {namespace}")
            }
        }
        "get_metrics" => "Read CPU and memory usage".into(),
        "query_traffic" => format!("Search traffic: {}", text_arg(args, "query")),
        "service_map" => "Build the service map".into(),
        "list_helm_releases" => "List Helm releases".into(),
        "get_helm_release" => format!(
            "Read Helm release {} in {}",
            text_arg(args, "name"),
            text_arg(args, "namespace")
        ),
        "istio_status" => "Inspect the Istio mesh".into(),
        "find_references" => format!(
            "Find references of {} {} in {}",
            text_arg(args, "kind"),
            text_arg(args, "name"),
            text_arg(args, "namespace")
        ),
        "can_i" => format!(
            "Check permission {} on {}",
            text_arg(args, "verb"),
            text_arg(args, "resource")
        ),
        "scale" => format!(
            "Scale {} {} to {} replicas",
            text_arg(args, "kind"),
            target("name"),
            args["replicas"]
        ),
        "restart" => format!("Restart rollout of {} {}", text_arg(args, "kind"), target("name")),
        "delete" => format!("Delete {} {}", text_arg(args, "kind"), target("name")),
        "patch" => format!("Patch {} {}", text_arg(args, "kind"), target("name")),
        "apply_yaml" => match args["yaml"].as_str().map(ops::parse_yaml) {
            Some(Ok(objects)) => {
                let plural = if objects.len() == 1 { "" } else { "s" };
                format!("Apply YAML ({} object{plural})", objects.len())
            }
            Some(Err(_)) => "Apply YAML (document does not parse yet)".into(),
            None => "Apply YAML".into(),
        },
        "cordon" => format!("Cordon node {}", target("node")),
        "uncordon" => format!("Uncordon node {}", target("node")),
        "drain" => format!("Drain node {} (cordon and evict its pods)", target("node")),
        "suspend_cronjob" if args["suspend"].as_bool() == Some(true) => format!("Suspend CronJob {}", target("name")),
        "suspend_cronjob" => format!("Resume CronJob {}", target("name")),
        "trigger_cronjob" => format!("Run CronJob {} now (creates a Job)", target("name")),
        "exec_pod" => {
            let command = match &args["command"] {
                Value::Array(items) => items
                    .iter()
                    .filter_map(|item| item.as_str())
                    .collect::<Vec<_>>()
                    .join(" "),
                Value::String(line) => line.clone(),
                _ => String::new(),
            };
            let command: String = command.trim().chars().take(80).collect();
            format!("Run `{command}` in pod {}", target("pod"))
        }
        "helm_rollback" => format!(
            "Roll back Helm release {} in {} to revision {}",
            text_arg(args, "name"),
            text_arg(args, "namespace"),
            args["revision"]
        ),
        "helm_uninstall" => format!(
            "Uninstall Helm release {} in {}",
            text_arg(args, "name"),
            text_arg(args, "namespace")
        ),
        "open_port_forward" => {
            let kind = {
                let kind = text_arg(args, "kind");
                if kind.is_empty() { "Pod".to_string() } else { kind }
            };
            format!("Open a port forward to {kind} {} port {}", target("name"), args["port"])
        }
        other => {
            let rest: String = serde_json::to_string(args)
                .unwrap_or_default()
                .chars()
                .take(120)
                .collect();
            format!("{other} {rest}")
        }
    }
}

/// One executed tool call, kept for the audit trail.
#[derive(Debug, Clone)]
pub struct AuditEntry {
    pub time: String,
    pub tool: String,
    pub ok: bool,
    pub summary: String,
    pub duration_ms: u128,
}

/// The MCP server keeps its own JSONL store (`crate::mcp::history`), whose records carry no
/// summary and are reserved for MCP calls, so the agent keeps its own bounded ring here.
const AUDIT_CAP: usize = 100;

static AUDIT: Mutex<VecDeque<AuditEntry>> = Mutex::new(VecDeque::new());

fn record(entry: AuditEntry) {
    let mut recent = AUDIT.lock().unwrap();
    if recent.len() == AUDIT_CAP {
        recent.pop_front();
    }
    recent.push_back(entry);
}

/// The most recent executed tool calls, newest first.
pub fn audit_log() -> Vec<AuditEntry> {
    AUDIT.lock().unwrap().iter().rev().cloned().collect()
}

fn arg_str<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    args[key]
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .with_context(|| format!("{key} is required"))
}

fn arg_opt(args: &Value, key: &str) -> Option<String> {
    args[key]
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

/// `command` arrives as an array of words or a shell-style string; both become a word list.
fn command_of(args: &Value) -> Result<Vec<String>> {
    let command = match &args["command"] {
        Value::Array(items) => items
            .iter()
            .map(|item| item.as_str().map(str::to_owned))
            .collect::<Option<Vec<_>>>()
            .context("command must be an array of strings")?,
        Value::String(line) => shell_split(line),
        _ => bail!("command is required"),
    };
    ensure!(!command.is_empty(), "command cannot be empty");
    Ok(command)
}

/// Splits a command line into words the way a shell would: whitespace separates, single or
/// double quotes group words, and a backslash outside quotes escapes the next character. No
/// expansions — the words are passed to the pod as they are.
pub(crate) fn shell_split(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut rest = line.chars().peekable();
    while let Some(c) = rest.next() {
        match c {
            ' ' | '\t' | '\n' => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            '\'' | '"' => {
                in_word = true;
                let quote = c;
                while let Some(inner) = rest.next() {
                    if inner == quote {
                        break;
                    }
                    if inner == '\\'
                        && quote == '"'
                        && rest.peek().is_some_and(|&next| matches!(next, '"' | '\\' | '$' | '`'))
                    {
                        word.push(rest.next().unwrap());
                    } else {
                        word.push(inner);
                    }
                }
            }
            '\\' => {
                in_word = true;
                if let Some(next) = rest.next() {
                    word.push(next);
                }
            }
            _ => {
                in_word = true;
                word.push(c);
            }
        }
    }
    if in_word {
        words.push(word);
    }
    words
}

/// The discovery key for a kind, accepting both `Deployment` and `Deployment.apps`.
fn resolve_key(conn: &Connection, kind: &str) -> Result<String> {
    conn.resolve_kind(kind)
}

/// (group, plural resource, namespaced) for SSAR attributes: from the cluster's discovery when
/// it serves the kind, else from a small table of the kinds write actions target.
fn resource_ref(conn: &Connection, kind: &str) -> Result<(String, String, bool)> {
    if let Some(info) = conn.resource(kind) {
        return Ok((
            info.resource.group.clone(),
            info.resource.plural.clone(),
            info.namespaced,
        ));
    }
    let resources = conn.resources();
    let same_kind: Vec<_> = resources.values().filter(|info| info.resource.kind == kind).collect();
    if let [one] = same_kind.as_slice() {
        return Ok((one.resource.group.clone(), one.resource.plural.clone(), one.namespaced));
    }
    let base = kind.split('.').next().unwrap_or(kind);
    static_ref(base)
        .map(|(group, plural, namespaced)| (group.to_string(), plural.to_string(), namespaced))
        .with_context(|| format!("cannot determine the resource for this action ({kind})"))
}

/// Kinds the write tools target, for clusters whose discovery answer does not name them.
fn static_ref(kind: &str) -> Option<(&'static str, &'static str, bool)> {
    Some(match kind {
        "Pod" => ("", "pods", true),
        "Deployment" => ("apps", "deployments", true),
        "StatefulSet" => ("apps", "statefulsets", true),
        "DaemonSet" => ("apps", "daemonsets", true),
        "ReplicaSet" => ("apps", "replicasets", true),
        "ReplicationController" => ("", "replicationcontrollers", true),
        "Job" => ("batch", "jobs", true),
        "CronJob" => ("batch", "cronjobs", true),
        "Service" => ("", "services", true),
        "ConfigMap" => ("", "configmaps", true),
        "Secret" => ("", "secrets", true),
        "ServiceAccount" => ("", "serviceaccounts", true),
        "PersistentVolumeClaim" => ("", "persistentvolumeclaims", true),
        "PersistentVolume" => ("", "persistentvolumes", false),
        "Node" => ("", "nodes", false),
        "Namespace" => ("", "namespaces", false),
        _ => return None,
    })
}

/// (kind key, namespace, name) of a write target, with the namespace checked against the kind's
/// scope the same way the app's own write path checks it.
fn target(conn: &Connection, args: &Value) -> Result<(String, String, String)> {
    let key = resolve_key(conn, arg_str(args, "kind")?)?;
    let info = conn.resource(&key).context("the cluster does not serve this kind")?;
    let name = arg_str(args, "name")?;
    let namespace = arg_opt(args, "namespace").unwrap_or_default();
    ensure!(
        info.namespaced == !namespace.is_empty(),
        "namespace does not match the scope of {key}"
    );
    Ok((key, namespace, name.to_string()))
}

/// Objects of a kind: the live API when connected, the demo store when offline. The list is
/// capped and reports whether more objects exist.
async fn list_objects(
    conn: &Connection,
    key: &str,
    namespace: Option<&str>,
    limit: usize,
) -> Result<(Vec<DynamicObject>, bool)> {
    if conn.is_offline() {
        let store = conn
            .store(key)
            .with_context(|| format!("the cluster does not serve {key}"))?;
        let mut items = store
            .list()
            .into_iter()
            .filter(|object| namespace.is_none_or(|ns| object.metadata.namespace.as_deref() == Some(ns)))
            .map(|object| (*object).clone())
            .collect::<Vec<_>>();
        let truncated = items.len() > limit;
        items.truncate(limit);
        return Ok((items, truncated));
    }
    let api = conn
        .api(key, namespace)
        .with_context(|| format!("the cluster does not serve {key}"))?;
    let list = api.list(&ListParams::default().limit(limit as u32 + 1)).await?;
    let truncated = list
        .metadata
        .continue_
        .as_deref()
        .is_some_and(|cursor| !cursor.is_empty())
        || list.items.len() > limit;
    let mut items = list.items;
    items.truncate(limit);
    Ok((items, truncated))
}

async fn get_object(conn: &Connection, key: &str, namespace: &str, name: &str) -> Result<DynamicObject> {
    if conn.is_offline() {
        return conn
            .store(key)
            .with_context(|| format!("the cluster does not serve {key}"))?
            .get(namespace, name)
            .map(|object| (*object).clone())
            .context("object not found");
    }
    let api = conn
        .api(key, Some(namespace))
        .with_context(|| format!("the cluster does not serve {key}"))?;
    Ok(api.get(name).await?)
}

/// A helm invocation bound to the cluster's kubeconfig and context, exactly as the MCP tools
/// build it: the connection's catalog entry carries both, so Connection needs no extra fields.
fn helm_for(conn: &Connection) -> helm::Helm {
    let settings = crate::settings::Settings::load();
    helm::Helm {
        binary: settings.helm(),
        entry: Some(conn.entry.clone()),
    }
}

/// Read tools that need the app's own state (the traffic capture) go through the same loopback
/// bridge the MCP server uses, so the answer is exactly what the MCP tools return.
async fn bridge_call(message: crate::mcp::bridge::Message) -> Result<Value> {
    let response = tokio::task::spawn_blocking(move || crate::mcp::bridge::call(&message))
        .await
        .context("traffic bridge task failed")??;
    if let Some(error) = response["error"].as_str() {
        bail!("{error}");
    }
    Ok(response["result"].clone())
}

/// The annotation `kubectl apply` leaves on an object: the whole applied manifest, which for a
/// Secret is its values all over again.
const LAST_APPLIED: &str = "kubectl.kubernetes.io/last-applied-configuration";

/// Replaces every value of a serialized Secret with `mark`: the `data` and `stringData` entries,
/// and the copy of them `kubectl apply` keeps in the last-applied annotation.
pub fn redact_secret(value: &mut Value, mark: &str) {
    for field in ["data", "stringData"] {
        if let Some(map) = value.get_mut(field).and_then(Value::as_object_mut) {
            for entry in map.values_mut() {
                *entry = json!(mark);
            }
        }
    }
    if let Some(applied) = value
        .pointer_mut("/metadata/annotations")
        .and_then(Value::as_object_mut)
        .and_then(|annotations| annotations.get_mut(LAST_APPLIED))
    {
        *applied = json!(mark);
    }
}

/// When an event last happened, for sorting: `lastTimestamp`, else the `eventTime` that newer
/// components (the scheduler among them) set instead, else when the object was created.
pub(crate) fn event_time(event: &Value) -> &str {
    ["/lastTimestamp", "/eventTime", "/metadata/creationTimestamp"]
        .iter()
        .find_map(|path| event.pointer(path).and_then(Value::as_str))
        .unwrap_or_default()
}

pub(crate) fn event_sort_key(event: &Value) -> std::cmp::Reverse<Option<jiff::Timestamp>> {
    crate::k8s::util::newest_first(event_time(event))
}

/// A serialized result that would flood the model's context is replaced by a bounded preview.
fn bound(value: Value) -> Value {
    let body = value.to_string();
    if body.len() <= super::TOOL_BODY_CAP {
        return value;
    }
    let mut end = super::TOOL_BODY_CAP;
    while !body.is_char_boundary(end) {
        end -= 1;
    }
    json!({
        "truncated": true,
        "note": "result exceeded 40,000 characters; narrow the request",
        "preview": &body[..end],
    })
}

/// Runs one tool call. Every execution is recorded in the audit trail; every result is bounded.
pub async fn execute(conn: Arc<Connection>, opts: ToolOptions, name: &str, args: Value) -> Result<Value> {
    let started = std::time::Instant::now();
    let summary = approval_summary(name, &args);
    let result = execute_inner(&conn, &opts, name, &args).await;
    record(AuditEntry {
        time: jiff::Timestamp::now().to_string(),
        tool: name.to_string(),
        ok: result.is_ok(),
        summary,
        duration_ms: started.elapsed().as_millis(),
    });
    result.map(bound)
}

async fn execute_inner(conn: &Arc<Connection>, opts: &ToolOptions, name: &str, args: &Value) -> Result<Value> {
    match name {
        "list_clusters" => Ok(json!({"clusters": opts.clusters})),
        "list_kinds" => {
            const KIND_CAP: usize = 300;
            let truncated = conn.resources().len() > KIND_CAP;
            let kinds: Vec<_> = conn
                .resources()
                .values()
                .take(KIND_CAP)
                .map(|info| {
                    json!({
                        "kind": info.resource.kind,
                        "group": info.resource.group,
                        "namespaced": info.namespaced,
                        "verbs": info.verbs,
                    })
                })
                .collect();
            Ok(json!({"kinds": kinds, "truncated": truncated}))
        }
        "list_resources" => {
            let key = resolve_key(conn, arg_str(args, "kind")?)?;
            let info = conn.resource(&key).context("the cluster does not serve this kind")?;
            let namespace = arg_opt(args, "namespace");
            if namespace.is_some() && !info.namespaced {
                bail!("namespace cannot be specified for a cluster-scoped resource");
            }
            let limit = args["limit"].as_u64().unwrap_or(50).clamp(1, 100) as usize;
            let (objects, truncated) = list_objects(conn, &key, namespace.as_deref(), limit).await?;
            let rows: Vec<_> = objects
                .iter()
                .map(|object| {
                    json!({
                        "name": object.metadata.name,
                        "namespace": object.metadata.namespace,
                        "creationTimestamp": object.metadata.creation_timestamp,
                    })
                })
                .collect();
            Ok(json!({"items": rows, "truncated": truncated}))
        }
        "get_resource" => {
            let key = resolve_key(conn, arg_str(args, "kind")?)?;
            let info = conn.resource(&key).context("the cluster does not serve this kind")?;
            let name = arg_str(args, "name")?;
            let mut namespace = arg_opt(args, "namespace");
            if info.namespaced {
                ensure!(
                    !namespace.as_deref().unwrap_or_default().is_empty(),
                    "namespace is required for {key}"
                );
            } else {
                namespace = None;
            }
            let mut object = get_object(conn, &key, namespace.as_deref().unwrap_or(""), name).await?;
            object.metadata.managed_fields = None;
            let mut value = serde_json::to_value(&object)?;
            if key == "Secret" && !opts.reveal_secrets {
                redact_secret(&mut value, "<redacted>");
            }
            Ok(value)
        }
        "get_pod_logs" => {
            ensure!(!conn.is_offline(), "logs are not available in the offline demo");
            let namespace = arg_str(args, "namespace")?;
            let pod = arg_str(args, "pod")?;
            let tail = args["tail"].as_u64().unwrap_or(100).clamp(1, 200) as i64;
            let params = LogParams {
                container: arg_opt(args, "container"),
                tail_lines: Some(tail + 1),
                limit_bytes: Some(30_000),
                timestamps: true,
                ..Default::default()
            };
            let api: Api<Pod> = Api::namespaced(conn.client.clone(), namespace);
            let text = api.logs(pod, &params).await.context("reading pod logs")?;
            let all: Vec<&str> = text.lines().collect();
            let truncated = all.len() as i64 > tail || text.len() >= 30_000;
            let start = all.len().saturating_sub(tail as usize);
            Ok(json!({
                "pod": pod,
                "namespace": namespace,
                "container": args["container"],
                "lines": &all[start..],
                "truncated": truncated,
            }))
        }
        "get_events" => {
            let namespace = arg_opt(args, "namespace");
            let (objects, _) = list_objects(conn, "Event", namespace.as_deref(), 500).await?;
            let mut events: Vec<Value> = objects
                .iter()
                .filter_map(|object| serde_json::to_value(object).ok())
                .collect();
            events.sort_by_cached_key(event_sort_key);
            const EVENT_CAP: usize = 50;
            let truncated = events.len() > EVENT_CAP;
            events.truncate(EVENT_CAP);
            let rows: Vec<_> = events
                .iter()
                .map(|event| {
                    json!({
                        "type": event["type"],
                        "reason": event["reason"],
                        "message": event["message"],
                        "involvedObject": {
                            "kind": event["involvedObject"]["kind"],
                            "name": event["involvedObject"]["name"],
                            "namespace": event["involvedObject"]["namespace"],
                        },
                        "count": event["count"],
                        "lastTimestamp": event_time(event),
                    })
                })
                .collect();
            Ok(json!({"items": rows, "truncated": truncated}))
        }
        "get_metrics" => {
            conn.ensure_metrics();
            // The poller fetches on spawn; give its first round a moment when the agent gets
            // here before the overview ever polled.
            for _ in 0..30 {
                let ready = {
                    let metrics = conn
                        .metrics
                        .read()
                        .map_err(|_| anyhow::anyhow!("metrics unavailable"))?;
                    metrics.revision > 0 || metrics.available.is_some()
                };
                if ready {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            let metrics = conn
                .metrics
                .read()
                .map_err(|_| anyhow::anyhow!("metrics unavailable"))?;
            ensure!(
                metrics.available != Some(false),
                "metrics are unavailable; metrics-server did not answer"
            );
            // Still no answer after the wait: empty lists would read as "nothing uses anything".
            ensure!(
                metrics.revision > 0 || conn.is_offline(),
                "metrics have not arrived yet; try again in a few seconds"
            );
            let namespace = arg_opt(args, "namespace");
            let pod = arg_opt(args, "pod");
            let node = arg_opt(args, "node");
            let mut pods: Vec<_> = metrics
                .pods
                .iter()
                .filter(|((ns, pod_name), _)| {
                    namespace.as_deref().is_none_or(|filter| filter == ns)
                        && pod.as_deref().is_none_or(|filter| filter == pod_name)
                })
                .map(|((ns, pod_name), usage)| (ns.clone(), pod_name.clone(), usage.cpu, usage.memory))
                .collect();
            pods.sort_by_cached_key(|(ns, pod_name, _, _)| (ns.clone(), pod_name.clone()));
            let mut nodes: Vec<_> = metrics
                .nodes
                .iter()
                .filter(|(node_name, _)| node.as_deref().is_none_or(|filter| filter == node_name.as_str()))
                .map(|(node_name, usage)| (node_name.clone(), usage.cpu, usage.memory))
                .collect();
            nodes.sort_by_cached_key(|(node_name, _, _)| node_name.clone());
            const METRICS_CAP: usize = 100;
            let pods_truncated = pods.len() > METRICS_CAP;
            let nodes_truncated = nodes.len() > METRICS_CAP;
            let pods: Vec<_> = pods
                .into_iter()
                .take(METRICS_CAP)
                .map(|(ns, pod_name, cpu, memory)| {
                    json!({"namespace": ns, "name": pod_name, "cpu_millicores": cpu, "memory_bytes": memory})
                })
                .collect();
            let nodes: Vec<_> = nodes
                .into_iter()
                .take(METRICS_CAP)
                .map(|(node_name, cpu, memory)| {
                    json!({"name": node_name, "cpu_millicores": cpu, "memory_bytes": memory})
                })
                .collect();
            Ok(json!({
                "pods": pods,
                "pods_truncated": pods_truncated,
                "nodes": nodes,
                "nodes_truncated": nodes_truncated,
            }))
        }
        "query_traffic" => {
            let query = arg_str(args, "query")?;
            let limit = args["limit"].as_u64().unwrap_or(100).clamp(1, 100);
            bridge_call(crate::mcp::bridge::Message {
                tool: "kaleido_query_traffic".into(),
                cluster: conn.entry.id.clone(),
                arguments: json!({"query": query, "limit": limit}),
            })
            .await
        }
        "service_map" => {
            let include_dns = args["include_dns"].as_bool().unwrap_or(false);
            bridge_call(crate::mcp::bridge::Message {
                tool: "kaleido_service_map".into(),
                cluster: conn.entry.id.clone(),
                arguments: json!({"include_dns": include_dns}),
            })
            .await
        }
        "list_helm_releases" => {
            ensure!(!conn.is_offline(), "Helm is unavailable in the offline demo");
            let releases = helm_for(conn).releases().await?;
            let truncated = releases.len() > 100;
            let rows: Vec<_> = releases
                .into_iter()
                .take(100)
                .map(|release| {
                    json!({
                        "name": release.name,
                        "namespace": release.namespace,
                        "revision": release.revision,
                        "updated": release.updated,
                        "status": release.status,
                        "chart": release.chart,
                        "appVersion": release.app_version,
                    })
                })
                .collect();
            Ok(json!({"items": rows, "truncated": truncated}))
        }
        "get_helm_release" => {
            ensure!(!conn.is_offline(), "Helm is unavailable in the offline demo");
            let namespace = arg_str(args, "namespace")?;
            let name = arg_str(args, "name")?;
            let helm = helm_for(conn);
            let mut history = helm.clone().history(namespace.to_string(), name.to_string()).await?;
            const HISTORY_CAP: usize = 50;
            let truncated = history.len() > HISTORY_CAP;
            history.truncate(HISTORY_CAP);
            let revisions: Vec<_> = history
                .iter()
                .map(|revision| {
                    json!({
                        "revision": revision.revision,
                        "updated": revision.updated,
                        "status": revision.status,
                        "chart": revision.chart,
                        "description": revision.description,
                    })
                })
                .collect();
            // Values can carry Secrets, so they follow the same switch as Secret objects.
            let values = if opts.reveal_secrets {
                Some(helm.values(namespace.to_string(), name.to_string(), false).await?)
            } else {
                None
            };
            Ok(json!({
                "name": name,
                "namespace": namespace,
                "history": revisions,
                "history_truncated": truncated,
                "values": values,
                "values_hidden": values.is_none(),
            }))
        }
        "istio_status" => {
            let mesh = crate::k8s::istio::discover_in(conn);
            Ok(crate::k8s::istio::status_json(&mesh))
        }
        "find_references" => {
            let key = resolve_key(conn, arg_str(args, "kind")?)?;
            let name = arg_str(args, "name")?;
            let namespace = arg_str(args, "namespace")?;
            let reverse = key == "Secret" || key == "ConfigMap";
            let kinds: Vec<String> = if reverse {
                [
                    "Pod",
                    "Deployment.apps",
                    "DaemonSet.apps",
                    "StatefulSet.apps",
                    "ReplicaSet.apps",
                    "ReplicationController",
                    "Job.batch",
                    "CronJob.batch",
                ]
                .into_iter()
                .map(str::to_owned)
                .collect()
            } else {
                vec![key.clone()]
            };
            let mut matches = Vec::new();
            let mut truncated = false;
            for kind in kinds {
                if conn.resource(&kind).is_none() {
                    continue;
                }
                let objects = if reverse {
                    let (items, more) = list_objects(conn, &kind, Some(namespace), 2000).await?;
                    truncated |= more;
                    items
                } else {
                    vec![get_object(conn, &kind, namespace, name).await?]
                };
                for object in objects {
                    let refs = crate::k8s::refs::references(&object);
                    let map = |list: Vec<crate::k8s::refs::Reference>| {
                        list.into_iter()
                            .map(|r| json!({"name": r.name, "uses": r.uses}))
                            .collect::<Vec<_>>()
                    };
                    let config_maps = map(refs.config_maps);
                    let secrets = map(refs.secrets);
                    let found = if key == "Secret" { &secrets } else { &config_maps };
                    if !reverse || found.iter().any(|r| r["name"] == name) {
                        matches.push(json!({
                            "kind": kind,
                            "name": object.metadata.name,
                            "config_maps": config_maps,
                            "secrets": secrets,
                        }));
                    }
                }
            }
            truncated |= matches.len() > 100;
            matches.truncate(100);
            Ok(json!({"items": matches, "truncated": truncated}))
        }
        "can_i" => {
            let verb = arg_str(args, "verb")?;
            let resource = arg_str(args, "resource")?;
            let group = arg_opt(args, "group").unwrap_or_default();
            let status = ops::access_review(
                conn,
                verb,
                &group,
                resource,
                arg_opt(args, "namespace").as_deref(),
                arg_opt(args, "name").as_deref(),
                arg_opt(args, "subresource").as_deref(),
            )
            .await?;
            Ok(json!({"allowed": status.allowed, "reason": status.reason}))
        }
        "scale" => {
            let (key, namespace, name) = target(conn, args)?;
            let replicas = args["replicas"].as_i64().context("replicas is required")?;
            ops::scale(conn.clone(), key, namespace, name, replicas).await?;
            Ok(json!({"applied": true, "detail": format!("scaled to {replicas} replicas")}))
        }
        "restart" => {
            let (key, namespace, name) = target(conn, args)?;
            ensure!(
                matches!(key.as_str(), "Deployment.apps" | "StatefulSet.apps" | "DaemonSet.apps"),
                "restart supports Deployment, StatefulSet and DaemonSet"
            );
            ops::restart(conn.clone(), key, namespace, name).await?;
            Ok(json!({"applied": true, "detail": "rollout restart patched"}))
        }
        "delete" => {
            let (key, namespace, name) = target(conn, args)?;
            ops::delete(conn.clone(), key, namespace, name).await?;
            Ok(json!({"applied": true, "detail": "deleted"}))
        }
        "patch" => {
            let (key, namespace, name) = target(conn, args)?;
            let patch = args["patch"]
                .as_object()
                .context("patch must be a JSON object")?
                .clone();
            ops::patch(conn.clone(), key, namespace, name, Value::Object(patch)).await?;
            Ok(json!({"applied": true, "detail": "merge patch applied"}))
        }
        "apply_yaml" => {
            let yaml = arg_str(args, "yaml")?;
            let applied = ops::apply_yaml(conn.clone(), yaml.to_string(), conn.default_namespace.clone()).await?;
            Ok(json!({"applied": true, "objects": applied}))
        }
        "cordon" => {
            let node = arg_str(args, "node")?;
            ops::set_unschedulable(conn.clone(), node.to_string(), true).await?;
            Ok(json!({"applied": true, "detail": format!("{node} is cordoned")}))
        }
        "uncordon" => {
            let node = arg_str(args, "node")?;
            ops::set_unschedulable(conn.clone(), node.to_string(), false).await?;
            Ok(json!({"applied": true, "detail": format!("{node} is schedulable")}))
        }
        "drain" => {
            let node = arg_str(args, "node")?;
            let evicted = ops::drain(conn.clone(), node.to_string()).await?;
            Ok(json!({"applied": true, "evicted": evicted}))
        }
        "suspend_cronjob" => {
            let namespace = arg_str(args, "namespace")?;
            let name = arg_str(args, "name")?;
            let suspend = args["suspend"].as_bool().context("suspend must be true or false")?;
            ops::set_suspend(conn.clone(), namespace.to_string(), name.to_string(), suspend).await?;
            Ok(json!({"applied": true, "detail": if suspend { "suspended" } else { "resumed" }}))
        }
        "trigger_cronjob" => {
            let namespace = arg_str(args, "namespace")?;
            let name = arg_str(args, "name")?;
            let job = ops::trigger_cronjob(conn.clone(), namespace.to_string(), name.to_string()).await?;
            Ok(json!({"applied": true, "job": job}))
        }
        "exec_pod" => {
            let namespace = arg_str(args, "namespace")?;
            let pod = arg_str(args, "pod")?;
            let command = command_of(args)?;
            ops::mcp_exec(
                conn.clone(),
                namespace.to_string(),
                pod.to_string(),
                arg_opt(args, "container"),
                command,
            )
            .await
        }
        "helm_rollback" => {
            ensure!(!conn.is_offline(), "Helm is unavailable in the offline demo");
            let namespace = arg_str(args, "namespace")?;
            let name = arg_str(args, "name")?;
            let revision = args["revision"].as_i64().context("revision is required")?;
            let output = helm_for(conn)
                .rollback(namespace.to_string(), name.to_string(), revision)
                .await?;
            Ok(json!({"applied": true, "output": output}))
        }
        "helm_uninstall" => {
            ensure!(!conn.is_offline(), "Helm is unavailable in the offline demo");
            let namespace = arg_str(args, "namespace")?;
            let name = arg_str(args, "name")?;
            let output = helm_for(conn)
                .uninstall(namespace.to_string(), name.to_string())
                .await?;
            Ok(json!({"applied": true, "output": output}))
        }
        // Reached only when the UI lets a model call through without intercepting it first. Like
        // open_port_forward, the plan tool's effect belongs to the chat UI, which owns the
        // checklist state.
        "todo_write" => bail!(
            "todo_write is applied by the Kaleido interface, which updates its plan checklist; \
             nothing runs here"
        ),
        // Same for the explorer dispatch: the chat UI runs it through run_explore, where the
        // provider credentials and the progress reporting are available.
        "explore" => bail!("explore is dispatched by the Kaleido interface through run_explore; nothing runs here"),
        "open_port_forward" => bail!(
            "open_port_forward is executed by the Kaleido interface: it opens the port-forwarding \
             dialog instead of running here"
        ),
        _ => bail!("unknown tool {name}"),
    }
}

/// How many rounds one explore dispatch may take: the explorer works with bounded reads, so a
/// run that has not concluded after this many rounds has wandered, not researched. The chat page
/// reads it for its in-flight card's round counter.
pub(crate) const EXPLORE_MAX_ITERATIONS: usize = 12;

/// How much of the explorer's brief the audit ring keeps in its one-line summary.
const EXPLORE_SUMMARY_CAP: usize = 80;

/// The read-only tool catalogue the explorer's sub-model is offered: writes are excluded, and
/// so are the two interface-owned dispatchers — `explore` would nest another dispatch, and
/// `todo_write` edits a plan checklist the sub-agent has no state for, so the executor would
/// only bail on it and burn a round.
fn explorer_catalogue() -> Vec<ToolDef> {
    registry()
        .into_iter()
        .filter(|def| !def.write && def.name != "explore" && def.name != "todo_write")
        .collect()
}

/// Whether the explorer may run one call its sub-model emitted, and it fails closed. The
/// catalogue the provider saw is read-only, but nothing stops the sub-model from emitting a
/// call it was never offered — a hallucinated or injected write would otherwise run here with
/// no approval card and no RBAC precheck, in every mode. Only names inside the read-only
/// catalogue pass. Pure, so the gate is unit-testable without a provider.
fn explorer_may_run(name: &str, catalogue: &[ToolDef]) -> bool {
    match tool(name) {
        // A write tool never belongs to the explorer's work, whatever the call claims to need.
        Some(def) => !def.write && catalogue.iter().any(|offered| offered.name == def.name),
        // An unknown name is not a read the sub-model was offered either.
        None => false,
    }
}

/// The one-line sweep instruction the `breadth` argument turns into, so the schema's parameter
/// steers the sweep instead of being ignored. Anything the enum does not name falls back to the
/// default breadth rather than failing the dispatch: the argument is a steer, not a contract.
fn breadth_prompt(breadth: &str) -> &'static str {
    match breadth {
        "very thorough" => {
            "Sweep breadth: very thorough — cover many resource kinds and namespaces; report \
             breadth over depth."
        }
        _ => "Sweep breadth: medium — cover the kinds the brief names, then widen only if needed.",
    }
}

/// Runs the `explore` sub-agent: a bounded loop of non-streaming agent turns whose only tools
/// are the read tools, ending in one findings report. Derived from zai-org/ZCode (Apache-2.0),
/// the Explore sub-agent. The chat UI calls this directly when it intercepts an `explore` tool
/// call — the executor refuses the tool, because the dispatch needs the provider credentials and
/// reports loop progress the transcript does not carry. `progress` is set to the current round
/// number so the UI can show movement while the report is being built.
// The arguments are the chat UI's dispatch state passed straight through, so a parameter struct
// would only rename them at the single call site.
#[allow(clippy::too_many_arguments)]
pub async fn run_explore(
    provider: crate::ai::Provider,
    endpoint: String,
    model: String,
    key: String,
    conn: Arc<Connection>,
    opts: &ToolOptions,
    args: &Value,
    progress: std::sync::Arc<std::sync::atomic::AtomicUsize>,
) -> Result<String> {
    let started = std::time::Instant::now();
    let prompt = arg_str(args, "prompt")?.to_string();
    // The audit summary records the user's brief, so it is capped before the breadth line is
    // prepended and the summary stays about the request, not our instruction.
    let summary: String = prompt.chars().take(EXPLORE_SUMMARY_CAP).collect();
    let brief = format!(
        "{}\n{prompt}",
        breadth_prompt(args["breadth"].as_str().unwrap_or("medium"))
    );
    let result = run_explore_inner(provider, endpoint, model, key, conn, opts, brief, progress).await;
    // One audit entry per dispatch, not per read the explorer made: its reads record their own
    // entries by going through `execute`.
    record(AuditEntry {
        time: jiff::Timestamp::now().to_string(),
        tool: "explore".into(),
        ok: result.is_ok(),
        summary,
        duration_ms: started.elapsed().as_millis(),
    });
    result
}

// Same shape as run_explore: the arguments are the dispatch state passed straight through.
#[allow(clippy::too_many_arguments)]
async fn run_explore_inner(
    provider: crate::ai::Provider,
    endpoint: String,
    model: String,
    key: String,
    conn: Arc<Connection>,
    opts: &ToolOptions,
    prompt: String,
    progress: std::sync::Arc<std::sync::atomic::AtomicUsize>,
) -> Result<String> {
    // The explorer sees what its caller sees, so its context block is rebuilt from the
    // connection rather than carried over from the main transcript.
    let ctx = AgentContext {
        cluster: conn.entry.context.clone(),
        server_version: conn.server_version.clone(),
        page: "Explorer sweep (read-only)".into(),
        selection: None,
        namespaces: conn.default_namespace.clone(),
        kinds: conn
            .resources()
            .values()
            .take(12)
            .map(|info| info.key())
            .collect::<Vec<_>>()
            .join(", "),
        connected: conn.entry.context.clone(),
        focus: None,
    };
    let tools = explorer_catalogue();
    let mut turns = vec![ChatTurn::User {
        text: prompt,
        images: Vec::new(),
    }];
    for round in 0..EXPLORE_MAX_ITERATIONS {
        progress.store(round, std::sync::atomic::Ordering::Relaxed);
        let output = super::agent_turn(
            provider,
            endpoint.clone(),
            model.clone(),
            key.clone(),
            explore_system_prompt(&ctx),
            &turns,
            &tools,
        )
        .await
        .context("explore agent turn failed")?;
        match output {
            TurnOutput::Text(report) => return Ok(report),
            TurnOutput::ToolCalls { text, calls } => {
                if calls.is_empty() {
                    // With nothing left to call, whatever the model wrote is the report.
                    return Ok(text);
                }
                turns.push(ChatTurn::Assistant {
                    text,
                    tool_calls: calls.clone(),
                });
                for call in calls {
                    // A refused call is still fed back as a failed tool result, so the
                    // sub-model sees the refusal instead of losing its call into silence.
                    let (ok, body) = if explorer_may_run(&call.name, &tools) {
                        let result = execute(conn.clone(), opts.clone(), &call.name, call.arguments.clone()).await;
                        match result {
                            Ok(value) => (true, value.to_string()),
                            Err(error) => (false, format!("{error:#}")),
                        }
                    } else {
                        (
                            false,
                            format!(
                                "refused: the explorer is a read-only agent and `{}` is not one \
                                 of its read tools; the call was not executed",
                                call.name
                            ),
                        )
                    };
                    turns.push(ChatTurn::ToolResult { call, ok, body });
                }
            }
        }
    }
    bail!("the explorer did not conclude within {EXPLORE_MAX_ITERATIONS} rounds; narrow the brief")
}

/// What the permission pipeline says about one tool call: run it, show an approval card, or
/// refuse it. About the UI prompt only — the RBAC precheck ([`check`]) runs separately and
/// still fails closed, whatever this returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Ask,
    Deny,
}

/// The permission decision for one tool call (derived from zai-org/ZCode, Apache-2.0): the hard
/// deny beats everything, the persistent allow-list beats the session's, and only then does the
/// mode's default apply.
pub fn decide(
    mode: crate::settings::ChatMode,
    def: &ToolDef,
    session_allow: &HashSet<String>,
    always_allow: &HashSet<String>,
) -> Decision {
    // Plan mode is read-only exploration: a write tool is refused before any allow-list can
    // widen what the model may do.
    if mode == crate::settings::ChatMode::Plan && def.write {
        return Decision::Deny;
    }
    // "Always allow" is the user's persistent choice made on an approval card, so it outranks
    // the session's choice: approving a tool for every session must survive one session's list.
    if always_allow.contains(def.name) {
        return Decision::Allow;
    }
    if session_allow.contains(def.name) {
        return Decision::Allow;
    }
    match mode {
        // Read tools never ask, in any mode that allows them at all.
        _ if !def.write => Decision::Allow,
        crate::settings::ChatMode::Build => Decision::Ask,
        // Yolo auto-approves; the cluster's RBAC is still enforced by `check`, which fails closed.
        crate::settings::ChatMode::Yolo => Decision::Allow,
        // Unreachable at runtime: Plan with a write tool returned Deny above. Kept so the match
        // covers every mode explicitly instead of hiding a default.
        crate::settings::ChatMode::Plan => Decision::Allow,
    }
}

/// One SelfSubjectAccessReview to ask.
struct AccessSpec {
    verb: &'static str,
    group: String,
    resource: String,
    namespace: Option<String>,
    name: Option<String>,
    subresource: Option<String>,
}

/// The RBAC precheck for one tool call. Read tools pass with no checks; write tools become one
/// or more SelfSubjectAccessReviews. Fails closed: an error from the API server is returned as
/// an Err, not folded into `allowed: false`.
pub async fn check(conn: &Connection, name: &str, args: &Value) -> Result<Value> {
    if conn.is_offline() {
        bail!("authorization checks are unavailable in the offline demo");
    }
    let Some(def) = tool(name) else {
        bail!("unknown tool {name}");
    };
    if !def.write {
        return Ok(json!({"allowed": true, "checks": []}));
    }
    let mut checks = Vec::new();
    let mut allowed = true;
    for spec in write_checks(conn, name, args)? {
        let status = ops::access_review(
            conn,
            spec.verb,
            &spec.group,
            &spec.resource,
            spec.namespace.as_deref(),
            spec.name.as_deref(),
            spec.subresource.as_deref(),
        )
        .await?;
        allowed &= status.allowed;
        checks.push(json!({
            "verb": spec.verb,
            "group": spec.group,
            "resource": spec.resource,
            "namespace": spec.namespace,
            "name": spec.name,
            "subresource": spec.subresource,
            "allowed": status.allowed,
            "reason": status.reason,
        }));
    }
    Ok(json!({"allowed": allowed, "checks": checks}))
}

/// The SSAR attributes each write tool needs. The helm tools check `patch` on secrets because
/// Helm keeps release state in `sh.helm.release.v1.*` secrets of the release namespace — an
/// approximation: a rollback or uninstall also touches the release's other objects.
fn write_checks(conn: &Connection, name: &str, args: &Value) -> Result<Vec<AccessSpec>> {
    let kind_spec = |kind: &str,
                     verb: &'static str,
                     namespace: Option<&str>,
                     object: Option<&str>,
                     subresource: Option<&str>|
     -> Result<AccessSpec> {
        let (group, resource, _) = resource_ref(conn, kind)?;
        Ok(AccessSpec {
            verb,
            group,
            resource,
            namespace: namespace.filter(|ns| !ns.is_empty()).map(str::to_owned),
            name: object.filter(|name| !name.is_empty()).map(str::to_owned),
            subresource: subresource.map(str::to_owned),
        })
    };
    let text = |key: &str| args[key].as_str().unwrap_or_default().trim();
    Ok(match name {
        "scale" => vec![kind_spec(text("kind"), "patch", Some(text("namespace")), None, None)?],
        "restart" => vec![kind_spec(text("kind"), "patch", Some(text("namespace")), None, None)?],
        "delete" => vec![kind_spec(
            text("kind"),
            "delete",
            Some(text("namespace")),
            Some(text("name")),
            None,
        )?],
        "patch" => vec![kind_spec(
            text("kind"),
            "patch",
            Some(text("namespace")),
            Some(text("name")),
            None,
        )?],
        "apply_yaml" => {
            let yaml = arg_str(args, "yaml")?;
            let mut specs = Vec::new();
            // One document can hold many objects; checking twenty bounds the precheck.
            for object in ops::parse_yaml(yaml)?.into_iter().take(20) {
                let kind = object
                    .types
                    .as_ref()
                    .map(|types| kind_from_api_version(&types.api_version, &types.kind))
                    .context("document has no apiVersion/kind")?;
                let (group, resource, namespaced) = resource_ref(conn, &kind)?;
                let namespace = if namespaced {
                    Some(
                        object
                            .metadata
                            .namespace
                            .clone()
                            .filter(|ns| !ns.is_empty())
                            .unwrap_or_else(|| conn.default_namespace.clone()),
                    )
                } else {
                    None
                };
                // Server-side apply patches existing objects and creates missing ones.
                for verb in ["patch", "create"] {
                    specs.push(AccessSpec {
                        verb,
                        group: group.clone(),
                        resource: resource.clone(),
                        namespace: namespace.clone(),
                        name: object.metadata.name.clone(),
                        subresource: None,
                    });
                }
            }
            ensure!(!specs.is_empty(), "no objects in the document");
            specs
        }
        "cordon" | "uncordon" => vec![kind_spec("Node", "patch", None, Some(text("node")), None)?],
        "drain" => vec![
            kind_spec("Node", "patch", None, Some(text("node")), None)?,
            // The node's pods are found by a list across namespaces, then leave through the
            // Eviction API: `create` on `pods/eviction`, not `delete` on pods.
            kind_spec("Pod", "list", None, None, None)?,
            kind_spec("Pod", "create", None, None, Some("eviction"))?,
        ],
        "suspend_cronjob" => vec![kind_spec(
            "CronJob.batch",
            "patch",
            Some(text("namespace")),
            Some(text("name")),
            None,
        )?],
        "trigger_cronjob" => vec![kind_spec("Job.batch", "create", Some(text("namespace")), None, None)?],
        "exec_pod" => vec![kind_spec(
            "Pod",
            "create",
            Some(text("namespace")),
            Some(text("pod")),
            Some("exec"),
        )?],
        "open_port_forward" => {
            // The target may be a pod or a service; the SSAR attributes follow that kind.
            let kind = if text("kind").eq_ignore_ascii_case("service") {
                "Service"
            } else {
                "Pod"
            };
            vec![kind_spec(
                kind,
                "create",
                Some(text("namespace")),
                Some(text("name")),
                Some("portforward"),
            )?]
        }
        "helm_rollback" | "helm_uninstall" => {
            vec![kind_spec("Secret", "patch", Some(text("namespace")), None, None)?]
        }
        _ => bail!("unknown tool {name}"),
    })
}

/// `Deployment.apps` from an `apps/v1` apiVersion and kind, matching discovery keys.
fn kind_from_api_version(api_version: &str, kind: &str) -> String {
    match api_version.rsplit_once('/') {
        Some((group, _)) if !group.is_empty() => format!("{kind}.{group}"),
        _ => kind.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_registry_is_stable_and_flagged() {
        let registry = registry();
        let mut names: Vec<_> = registry.iter().map(|def| def.name).collect();
        let count = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), count, "tool names must be unique");
        assert_eq!(
            count, 30,
            "the catalogue changed; check the chat UI's interception list"
        );
        // Every read tool comes before every write tool.
        let first_write = registry.iter().position(|def| def.write).unwrap();
        assert!(registry[..first_write].iter().all(|def| !def.write));
        assert!(registry[first_write..].iter().all(|def| def.write));
        for def in &registry {
            assert_eq!(def.parameters["type"], "object", "{} needs an object schema", def.name);
            assert!(!def.description.is_empty());
            // Every read tool is Low risk and never destructive; only the explorer, which runs
            // its own loop of turns, is unsafe to run alongside its siblings.
            if !def.write {
                assert_eq!(def.risk, Risk::Low, "{}", def.name);
                assert!(!def.destructive, "{}", def.name);
                if def.name != "explore" {
                    assert!(def.concurrent_safe, "{}", def.name);
                }
            }
        }
        // Spot-check the riskiest writes keep their flags.
        let delete = tool("delete").unwrap();
        assert_eq!(delete.risk, Risk::Critical);
        assert!(delete.destructive);
        let drain = tool("drain").unwrap();
        assert_eq!(drain.risk, Risk::High);
        assert!(drain.destructive);
        let patch = tool("patch").unwrap();
        assert_eq!(patch.risk, Risk::High);
        assert!(patch.destructive);
        let exec_pod = tool("exec_pod").unwrap();
        assert_eq!(exec_pod.risk, Risk::High);
        assert!(!exec_pod.destructive);
        assert!(tool("get_resource").is_some());
        assert!(tool("istio_status").is_some_and(|def| !def.write));
        assert!(tool("find_references").is_some_and(|def| !def.write));
        assert!(tool("todo_write").is_some());
        assert!(tool("explore").is_some());
        assert!(tool("nope").is_none());
    }

    #[test]
    fn todo_and_explore_schemas_match_their_contracts() {
        let todo = tool("todo_write").unwrap();
        assert!(!todo.write);
        assert_eq!(todo.parameters["required"], json!(["todos"]));
        let item = &todo.parameters["properties"]["todos"]["items"];
        assert_eq!(item["type"], "object");
        assert_eq!(item["required"], json!(["content", "status", "priority"]));
        assert_eq!(
            item["properties"]["status"]["enum"],
            json!(["pending", "in_progress", "completed"])
        );
        assert_eq!(item["properties"]["priority"]["enum"], json!(["high", "medium", "low"]));
        let explore = tool("explore").unwrap();
        assert!(!explore.write);
        // A dispatch holds the loop's whole conversation, so two at once would double-bill.
        assert!(!explore.concurrent_safe);
        assert_eq!(explore.parameters["required"], json!(["prompt"]));
        assert_eq!(
            explore.parameters["properties"]["breadth"]["enum"],
            json!(["medium", "very thorough"])
        );
    }

    #[test]
    fn the_explore_gate_refuses_every_call_outside_the_read_only_catalogue() {
        let catalogue = explorer_catalogue();
        // The catalogue itself stays read-only and free of the interface-owned dispatchers.
        assert!(catalogue.iter().all(|def| !def.write));
        assert!(
            catalogue
                .iter()
                .all(|def| def.name != "explore" && def.name != "todo_write")
        );
        // Reads the sub-model was offered pass the gate.
        assert!(explorer_may_run("get_resource", &catalogue));
        assert!(explorer_may_run("get_pod_logs", &catalogue));
        // A hallucinated or injected write must be refused, never executed: the explorer runs
        // with no approval card and no RBAC precheck, so this gate is the only line of defense.
        for name in ["delete", "patch", "helm_uninstall", "scale", "drain", "apply_yaml"] {
            assert!(!explorer_may_run(name, &catalogue), "{name} must be refused");
        }
        // todo_write is not flagged write, but it was never offered either, so it fails closed.
        assert!(!explorer_may_run("todo_write", &catalogue));
        assert!(!explorer_may_run("explore", &catalogue));
        // A name no tool has is refused as well.
        assert!(!explorer_may_run("definitely_not_a_tool", &catalogue));
    }

    #[test]
    fn breadth_becomes_a_sweep_instruction_that_defaults_to_medium() {
        let medium = breadth_prompt("medium");
        let thorough = breadth_prompt("very thorough");
        assert!(medium.contains("Sweep breadth: medium"));
        assert!(thorough.contains("Sweep breadth: very thorough"));
        // Anything outside the schema's enum falls back to the default breadth.
        assert_eq!(breadth_prompt("nonsense"), medium);
        assert_ne!(medium, thorough);
    }

    #[test]
    fn the_decision_matrix_orders_deny_allow_lists_then_mode() {
        use crate::settings::ChatMode;
        let read = tool("get_resource").unwrap();
        let write = tool("delete").unwrap();
        let unlisted_write = tool("helm_uninstall").unwrap();
        let session = HashSet::from(["scale".to_string()]);
        let always = HashSet::from(["delete".to_string()]);
        // Plan mode is read-only: a write tool is denied before any allow-list is consulted.
        assert_eq!(decide(ChatMode::Plan, &read, &session, &always), Decision::Allow);
        assert_eq!(decide(ChatMode::Plan, &write, &session, &always), Decision::Deny);
        // The persistent allow-list outranks the session's, and both outrank Build's default.
        assert_eq!(decide(ChatMode::Build, &write, &session, &always), Decision::Allow);
        assert_eq!(
            decide(ChatMode::Build, &tool("scale").unwrap(), &session, &always),
            Decision::Allow
        );
        assert_eq!(
            decide(ChatMode::Build, &unlisted_write, &session, &always),
            Decision::Ask
        );
        // Reads never ask, and Yolo approves everything; RBAC is checked separately either way.
        assert_eq!(
            decide(ChatMode::Build, &read, &HashSet::new(), &HashSet::new()),
            Decision::Allow
        );
        assert_eq!(
            decide(ChatMode::Yolo, &read, &HashSet::new(), &HashSet::new()),
            Decision::Allow
        );
        assert_eq!(
            decide(ChatMode::Yolo, &unlisted_write, &HashSet::new(), &HashSet::new()),
            Decision::Allow
        );
        assert_eq!(
            decide(ChatMode::Yolo, &write, &HashSet::new(), &HashSet::new()),
            Decision::Allow
        );
    }

    #[test]
    fn summaries_name_the_target() {
        let args = json!({"kind":"Deployment.apps","namespace":"shop","name":"checkout","replicas":3});
        assert_eq!(
            approval_summary("scale", &args),
            "Scale Deployment.apps shop/checkout to 3 replicas"
        );
        assert_eq!(
            approval_summary("delete", &args),
            "Delete Deployment.apps shop/checkout"
        );
        let node = json!({"node":"worker-1"});
        assert_eq!(
            approval_summary("drain", &node),
            "Drain node worker-1 (cordon and evict its pods)"
        );
        let suspend = json!({"namespace":"shop","name":"nightly","suspend":true});
        assert_eq!(
            approval_summary("suspend_cronjob", &suspend),
            "Suspend CronJob shop/nightly"
        );
        assert_eq!(
            approval_summary(
                "suspend_cronjob",
                &json!({"namespace":"shop","name":"nightly","suspend":false})
            ),
            "Resume CronJob shop/nightly"
        );
        let yaml = json!({"yaml":"apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: one\n---\napiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: two\n"});
        assert_eq!(approval_summary("apply_yaml", &yaml), "Apply YAML (2 objects)");
        let command = json!({"namespace":"shop","pod":"web-1","command":["sh","-c","whoami"]});
        assert_eq!(
            approval_summary("exec_pod", &command),
            "Run `sh -c whoami` in pod shop/web-1"
        );
        let forward = json!({"namespace":"shop","name":"web","port":8080});
        assert_eq!(
            approval_summary("open_port_forward", &forward),
            "Open a port forward to Pod shop/web port 8080"
        );
    }

    #[test]
    fn shell_words_respect_quotes_and_escapes() {
        assert_eq!(shell_split("sh -c \"echo hi\""), ["sh", "-c", "echo hi"]);
        assert_eq!(shell_split("echo 'a  b'"), ["echo", "a  b"]);
        assert_eq!(shell_split("a\\ b c"), ["a b", "c"]);
        assert_eq!(shell_split("  "), Vec::<String>::new());
        assert_eq!(
            shell_split("tail -n 10 /var/log/app.log"),
            ["tail", "-n", "10", "/var/log/app.log"]
        );
    }

    #[test]
    fn commands_come_from_arrays_or_strings() {
        assert_eq!(
            command_of(&json!({"command":["sh","-c","env"]})).unwrap(),
            ["sh", "-c", "env"]
        );
        assert_eq!(
            command_of(&json!({"command":"env | wc -l"})).unwrap(),
            ["env", "|", "wc", "-l"]
        );
        assert!(command_of(&json!({})).is_err());
        assert!(command_of(&json!({"command":"   "})).is_err());
    }

    #[test]
    fn static_kinds_cover_the_write_targets() {
        assert_eq!(static_ref("Pod"), Some(("", "pods", true)));
        assert_eq!(static_ref("Deployment"), Some(("apps", "deployments", true)));
        assert_eq!(static_ref("CronJob"), Some(("batch", "cronjobs", true)));
        assert_eq!(static_ref("Node"), Some(("", "nodes", false)));
        assert_eq!(static_ref("Nope"), None);
        assert_eq!(kind_from_api_version("apps/v1", "Deployment"), "Deployment.apps");
        assert_eq!(kind_from_api_version("v1", "Pod"), "Pod");
    }

    #[test]
    fn a_redacted_secret_hides_its_last_applied_copy_too() {
        let mut secret = json!({
            "kind": "Secret",
            "metadata": {"name": "db", "annotations": {
                LAST_APPLIED: "{\"data\":{\"password\":\"aHVudGVyMg==\"}}",
                "team": "shop",
            }},
            "data": {"password": "aHVudGVyMg=="},
            "stringData": {"token": "plain"},
        });
        redact_secret(&mut secret, "<redacted>");
        assert!(!secret.to_string().contains("aHVudGVyMg=="));
        assert!(!secret.to_string().contains("plain"));
        assert_eq!(secret["data"]["password"], "<redacted>");
        assert_eq!(secret["metadata"]["annotations"]["team"], "shop");
        // An object without annotations, data or stringData passes through.
        let mut bare = json!({"kind": "Secret", "metadata": {"name": "empty"}});
        redact_secret(&mut bare, "<redacted>");
        assert_eq!(bare, json!({"kind": "Secret", "metadata": {"name": "empty"}}));
    }

    #[test]
    fn events_sort_by_the_newest_time_they_carry() {
        let old =
            json!({"lastTimestamp": "2026-11-14T08:00:00Z", "metadata": {"creationTimestamp": "2026-11-14T07:00:00Z"}});
        // What the scheduler writes: no lastTimestamp, only eventTime.
        let scheduled = json!({"lastTimestamp": null, "eventTime": "2026-11-14T09:30:00.000000Z", "metadata": {"creationTimestamp": "2026-11-14T09:30:00Z"}});
        let bare = json!({"metadata": {"creationTimestamp": "2026-11-14T09:00:00Z"}});
        assert_eq!(event_time(&old), "2026-11-14T08:00:00Z");
        assert_eq!(event_time(&scheduled), "2026-11-14T09:30:00.000000Z");
        assert_eq!(event_time(&bare), "2026-11-14T09:00:00Z");
        let later = json!({"eventTime": "2026-11-14T09:30:00.500000Z"});
        let same = json!({"lastTimestamp": "2026-11-14T10:30:00+01:00"});
        let whole = json!({"lastTimestamp": "2026-11-14T09:30:00Z"});
        let mut events = [
            json!({}),
            old,
            bare,
            scheduled,
            same,
            whole,
            later,
            json!({"eventTime": "invalid"}),
        ];
        events.sort_by_cached_key(event_sort_key);
        assert_eq!(
            events.each_ref().map(event_time),
            [
                "2026-11-14T09:30:00.500000Z",
                "2026-11-14T09:30:00.000000Z",
                "2026-11-14T10:30:00+01:00",
                "2026-11-14T09:30:00Z",
                "2026-11-14T09:00:00Z",
                "2026-11-14T08:00:00Z",
                "",
                "invalid",
            ]
        );
    }

    #[test]
    fn oversized_results_are_replaced_by_a_bounded_preview() {
        let small = bound(json!({"items": [1, 2, 3]}));
        assert_eq!(small["items"], json!([1, 2, 3]));
        let huge = bound(json!({"text": "x".repeat(60_000)}));
        assert_eq!(huge["truncated"], json!(true));
        assert!(huge["preview"].as_str().unwrap().len() <= crate::ai::TOOL_BODY_CAP + 1);
    }

    #[test]
    fn the_audit_log_keeps_a_bounded_ring() {
        for index in 0..(AUDIT_CAP + 10) {
            record(AuditEntry {
                time: "t".into(),
                tool: format!("tool-{index}"),
                ok: true,
                summary: String::new(),
                duration_ms: 1,
            });
        }
        let recent = audit_log();
        assert_eq!(recent.len(), AUDIT_CAP);
        assert_eq!(recent[0].tool, format!("tool-{}", AUDIT_CAP + 9), "newest first");
    }
}
