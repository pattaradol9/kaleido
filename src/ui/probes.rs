//! The Probes tab of a Deployment's drawer: each container's startup, liveness and readiness probes
//! as a form, with the time window each one gives the app, and an AI advisor that reads the
//! workload and proposes values. A suggestion only fills the form; Apply sends it as one merge
//! patch, as the Configure tab does.

use std::sync::Arc;

use anyhow::Context as _;
use eframe::egui::{self, Align, Layout, Margin, RichText, Stroke};
use kube::api::DynamicObject;
use serde_json::{Map, Value, json};

use super::configure::{changed_mark, field, label};
use super::{size, space};
use crate::ai;
use crate::app::{Action, ObjRef, Op};
use crate::k8s::columns;
use crate::k8s::conn::Connection;
use crate::k8s::util::{self, arr_at, str_at, varr, vi64, vstr};
use crate::settings::Settings;
use crate::task::{Task, poll};
use crate::theme::Palette;
use crate::theme::Weight as _;

const CONTAINERS: &str = "/spec/template/spec/containers";

/// The kinds with a Probes tab. Probes are edited on the pod template, which only Deployments
/// have here for now.
pub fn supports(key: &str) -> bool {
    key == "Deployment.apps"
}

/// The three probes a container can carry.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Which {
    #[default]
    Startup,
    Liveness,
    Readiness,
}

impl Which {
    const ALL: [Which; 3] = [Which::Startup, Which::Liveness, Which::Readiness];

    fn index(self) -> usize {
        self as usize
    }

    /// The field name on the container spec.
    fn key(self) -> &'static str {
        match self {
            Which::Startup => "startupProbe",
            Which::Liveness => "livenessProbe",
            Which::Readiness => "readinessProbe",
        }
    }

    /// The field name in the advisor's answer.
    fn advice_key(self) -> &'static str {
        match self {
            Which::Startup => "startup",
            Which::Liveness => "liveness",
            Which::Readiness => "readiness",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Which::Startup => "Startup",
            Which::Liveness => "Liveness",
            Which::Readiness => "Readiness",
        }
    }

    fn blurb(self) -> &'static str {
        match self {
            Which::Startup => {
                "Holds liveness and readiness until the app has started. Restarts the container if it never does."
            }
            Which::Liveness => "Restarts the container when the app is stuck. Never check a dependency here.",
            Which::Readiness => "Takes the pod out of Service endpoints while it fails. Never restarts it.",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Http,
    Tcp,
    Exec,
    Grpc,
}

impl Kind {
    const ALL: [Kind; 4] = [Kind::Http, Kind::Tcp, Kind::Exec, Kind::Grpc];

    fn label(self) -> &'static str {
        match self {
            Kind::Http => "HTTP GET",
            Kind::Tcp => "TCP socket",
            Kind::Exec => "Command",
            Kind::Grpc => "gRPC",
        }
    }
}

/// One probe as the form shows it. Timings are the Kubernetes fields; the handler fields are the
/// ones its kind uses.
#[derive(Clone, PartialEq, Debug)]
pub struct Probe {
    pub kind: Kind,
    /// HTTP only.
    pub path: String,
    /// A port number or a container port name; HTTP, TCP and gRPC.
    pub port: String,
    /// HTTP only: the scheme is HTTPS rather than HTTP.
    pub https: bool,
    /// Command only: arguments separated by spaces.
    pub command: String,
    /// gRPC only: the health service's name; empty for the server as a whole.
    pub service: String,
    pub initial_delay: i64,
    pub period: i64,
    pub timeout: i64,
    pub success: i64,
    pub failure: i64,
}

impl Probe {
    fn blank(kind: Kind) -> Self {
        Self {
            kind,
            path: String::new(),
            port: String::new(),
            https: false,
            command: String::new(),
            service: String::new(),
            initial_delay: 0,
            period: 10,
            timeout: 1,
            success: 1,
            failure: 3,
        }
    }

    /// A new probe for `which`, checking HTTP on `/healthz` at `port`, with timings that suit it.
    fn new(which: Which, port: String) -> Self {
        let mut probe = Self {
            path: "/healthz".into(),
            port,
            ..Self::blank(Kind::Http)
        };
        match which {
            Which::Startup => {
                probe.period = 10;
                probe.failure = 30;
            }
            Which::Liveness => {
                probe.period = 10;
                probe.failure = 3;
            }
            Which::Readiness => {
                probe.period = 5;
                probe.failure = 3;
            }
        }
        probe
    }

    fn read_timings(&mut self, v: &Value) {
        self.initial_delay = vi64(v, "/initialDelaySeconds").unwrap_or(0);
        self.period = vi64(v, "/periodSeconds").unwrap_or(10);
        self.timeout = vi64(v, "/timeoutSeconds").unwrap_or(1);
        self.success = vi64(v, "/successThreshold").unwrap_or(1);
        self.failure = vi64(v, "/failureThreshold").unwrap_or(3);
    }

    /// Reads a probe from a container spec. `None` for a handler the form doesn't show, or an exec
    /// command whose arguments the space-separated field couldn't carry: those stay as they are.
    pub fn from_k8s(v: &Value) -> Option<Self> {
        let mut probe = Self::handler_from_k8s(v)?;
        probe.read_timings(v);
        Some(probe)
    }

    /// The handler and its fields, without the timings.
    fn handler_from_k8s(v: &Value) -> Option<Self> {
        if let Some(h) = v.get("httpGet") {
            Some(Self {
                path: h.get("path").and_then(Value::as_str).unwrap_or("/").into(),
                port: text_of(h.get("port")),
                https: h.get("scheme").and_then(Value::as_str) == Some("HTTPS"),
                ..Self::blank(Kind::Http)
            })
        } else if let Some(t) = v.get("tcpSocket") {
            Some(Self {
                port: text_of(t.get("port")),
                ..Self::blank(Kind::Tcp)
            })
        } else if let Some(e) = v.get("exec") {
            let command: Vec<&str> = varr(e, "/command").iter().map(Value::as_str).collect::<Option<_>>()?;
            if command.iter().any(|a| a.is_empty() || a.contains(char::is_whitespace)) {
                return None;
            }
            Some(Self {
                command: command.join(" "),
                ..Self::blank(Kind::Exec)
            })
        } else {
            v.get("grpc").map(|g| Self {
                port: text_of(g.get("port")),
                service: g.get("service").and_then(Value::as_str).unwrap_or("").into(),
                ..Self::blank(Kind::Grpc)
            })
        }
    }

    /// Reads a probe from the advisor's answer, where `type` names the handler.
    fn from_advice(v: &Value) -> Option<Self> {
        let kind = match vstr(v, "/type") {
            "http" => Kind::Http,
            "tcp" => Kind::Tcp,
            "exec" => Kind::Exec,
            "grpc" => Kind::Grpc,
            _ => return None,
        };
        let command: Vec<&str> = varr(v, "/command").iter().filter_map(Value::as_str).collect();
        let mut probe = Self {
            path: vstr(v, "/path").into(),
            port: text_of(v.get("port")),
            https: v.get("https").and_then(Value::as_bool).unwrap_or(false),
            command: command.join(" "),
            service: vstr(v, "/service").into(),
            ..Self::blank(kind)
        };
        probe.read_timings(v);
        Some(probe)
    }

    /// The Kubernetes probe for this form.
    fn to_json(&self) -> Value {
        let mut out = Map::new();
        match self.kind {
            Kind::Http => {
                out.insert(
                    "httpGet".into(),
                    json!({
                        "path": self.path.trim(),
                        "port": port_value(&self.port),
                        "scheme": if self.https { "HTTPS" } else { "HTTP" },
                    }),
                );
            }
            Kind::Tcp => {
                out.insert("tcpSocket".into(), json!({"port": port_value(&self.port)}));
            }
            Kind::Exec => {
                let command: Vec<&str> = self.command.split_whitespace().collect();
                out.insert("exec".into(), json!({ "command": command }));
            }
            Kind::Grpc => {
                let mut grpc = json!({"port": port_value(&self.port)});
                if !self.service.trim().is_empty() {
                    grpc["service"] = json!(self.service.trim());
                }
                out.insert("grpc".into(), grpc);
            }
        }
        out.insert("initialDelaySeconds".into(), json!(self.initial_delay));
        out.insert("periodSeconds".into(), json!(self.period));
        out.insert("timeoutSeconds".into(), json!(self.timeout));
        out.insert("successThreshold".into(), json!(self.success));
        out.insert("failureThreshold".into(), json!(self.failure));
        Value::Object(out)
    }

    /// What blocks Apply. The API rejects some of these; the rest would make the probe useless.
    fn problems(&self, which: Which) -> Vec<String> {
        let mut out = Vec::new();
        if self.kind == Kind::Exec {
            if self.command.trim().is_empty() {
                out.push("needs a command".into());
            }
        } else if let Some(message) = port_problem(&self.port) {
            out.push(message);
        }
        if self.kind == Kind::Http && !self.path.trim().starts_with('/') {
            out.push("the path must start with /".into());
        }
        for (name, value, min) in [
            ("period", self.period, 1),
            ("timeout", self.timeout, 1),
            ("failure threshold", self.failure, 1),
            ("success threshold", self.success, 1),
            ("initial delay", self.initial_delay, 0),
        ] {
            if value < min {
                out.push(format!("{name} can't be below {min}"));
            }
        }
        if which != Which::Readiness && self.success != 1 {
            out.push("success threshold must be 1 for this probe".into());
        }
        out
    }

    /// What doesn't block Apply but is likely a mistake.
    fn warnings(&self, ports: &[String]) -> Vec<String> {
        let mut out = Vec::new();
        let port = self.port.trim();
        if self.kind != Kind::Exec && !port.is_empty() && !ports.iter().any(|p| p == port) {
            out.push(format!("port {port} isn't declared on the container"));
        }
        if self.timeout >= self.period {
            out.push("the timeout isn't shorter than the period, so checks can overlap".into());
        }
        out
    }

    /// How long the app gets, in seconds, before this probe acts on repeated failures.
    fn window(&self, which: Which) -> String {
        let fail = self.failure.saturating_mul(self.period);
        match which {
            Which::Startup => format!("The app has {fail}s to start before the container restarts."),
            Which::Liveness => format!("A stuck container restarts after {fail}s of failed checks."),
            Which::Readiness => format!(
                "Out of Service endpoints after {fail}s of failed checks, back after {}s of passing.",
                self.success.saturating_mul(self.period)
            ),
        }
    }

    fn summary(&self) -> String {
        let target = match self.kind {
            Kind::Http => format!(
                "{} {} :{}",
                if self.https { "HTTPS GET" } else { "GET" },
                self.path.trim(),
                self.port.trim()
            ),
            Kind::Tcp => format!("TCP :{}", self.port.trim()),
            Kind::Exec => format!("exec {}", self.command.trim()),
            Kind::Grpc => format!("gRPC :{}", self.port.trim()),
        };
        format!("{target} · every {}s · fail after {}", self.period, self.failure)
    }
}

/// A port number as text, or the name of a container port.
fn text_of(v: Option<&Value>) -> String {
    match v {
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::String(s)) => s.clone(),
        _ => String::new(),
    }
}

/// A port as the API takes it: a number when it is one, a name otherwise.
fn port_value(text: &str) -> Value {
    match text.trim().parse::<i64>() {
        Ok(n) => json!(n),
        Err(_) => json!(text.trim()),
    }
}

fn port_problem(port: &str) -> Option<String> {
    let port = port.trim();
    if port.is_empty() {
        return Some("needs a port".into());
    }
    match port.parse::<i64>() {
        Ok(n) if (1..=65535).contains(&n) => None,
        Ok(_) => Some(format!("port {port} is outside 1–65535")),
        Err(_) => (!is_port_name(port))
            .then(|| format!("\"{port}\" isn't a port name: 1–15 lowercase letters, digits or hyphens")),
    }
}

fn is_port_name(name: &str) -> bool {
    (1..=15).contains(&name.len())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && name.chars().any(|c| c.is_ascii_lowercase())
        && !name.starts_with('-')
        && !name.ends_with('-')
        && !name.contains("--")
}

/// A probe slot: off, a probe the form shows, or a probe of a type it can't show, which is kept
/// exactly as the cluster has it.
#[derive(Clone, PartialEq, Debug)]
pub enum Slot {
    Off,
    On(Probe),
    Unsupported,
}

fn slot_of(v: Option<&Value>) -> Slot {
    match v {
        None => Slot::Off,
        Some(v) => Probe::from_k8s(v).map_or(Slot::Unsupported, Slot::On),
    }
}

#[derive(Clone, PartialEq)]
struct ContainerProbes {
    name: String,
    /// Declared container ports, as numbers and names, for the port warnings.
    ports: Vec<String>,
    /// Indexed by [`Which::index`].
    slots: [Slot; 3],
}

fn load(obj: &DynamicObject) -> Vec<ContainerProbes> {
    arr_at(obj, CONTAINERS)
        .iter()
        .map(|c| ContainerProbes {
            name: vstr(c, "/name").to_string(),
            ports: varr(c, "/ports")
                .iter()
                .flat_map(|p| {
                    [
                        vi64(p, "/containerPort").map(|n| n.to_string()).unwrap_or_default(),
                        vstr(p, "/name").to_string(),
                    ]
                })
                .filter(|s| !s.is_empty())
                .collect(),
            slots: Which::ALL.map(|w| slot_of(c.get(w.key()))),
        })
        .collect()
}

/// The form's state while the drawer shows one workload: what the cluster has and what is edited.
pub struct Editor {
    base: Vec<ContainerProbes>,
    form: Vec<ContainerProbes>,
}

impl Editor {
    fn new(obj: &DynamicObject) -> Self {
        let base = load(obj);
        Self {
            form: base.clone(),
            base,
        }
    }

    fn dirty(&self) -> bool {
        self.form != self.base
    }

    /// Follows the workload as the cluster changes it, unless that would throw away edits. True
    /// when the cluster changed under unsaved edits.
    fn sync(&mut self, obj: &DynamicObject) -> bool {
        let fresh = load(obj);
        if fresh == self.base {
            return false;
        }
        if !self.dirty() || fresh == self.form {
            self.base = fresh.clone();
            self.form = fresh;
            return false;
        }
        true
    }

    fn reset(&mut self, obj: &DynamicObject) {
        *self = Self::new(obj);
    }

    fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        for c in &self.form {
            for w in Which::ALL {
                if let Slot::On(probe) = &c.slots[w.index()] {
                    out.extend(
                        probe
                            .problems(w)
                            .into_iter()
                            .map(|m| format!("{} · {}: {m}", c.name, w.title())),
                    );
                }
            }
        }
        out
    }

    /// A merge patch of the containers that changed. A container goes whole, since a merge patch
    /// replaces lists; probes that didn't change, and unsupported ones, are kept as they are.
    fn patch(&self, obj: &DynamicObject) -> Value {
        let containers: Vec<Value> = arr_at(obj, CONTAINERS)
            .iter()
            .map(|c| {
                let name = vstr(c, "/name");
                let (Some(form), Some(base)) = (
                    self.form.iter().find(|f| f.name == name),
                    self.base.iter().find(|b| b.name == name),
                ) else {
                    return c.clone();
                };
                let Some(spec) = c.as_object() else { return c.clone() };
                let mut spec = spec.clone();
                for w in Which::ALL {
                    let i = w.index();
                    if form.slots[i] == base.slots[i] {
                        continue;
                    }
                    match &form.slots[i] {
                        Slot::On(probe) => {
                            spec.insert(w.key().into(), probe.to_json());
                        }
                        Slot::Off => {
                            spec.remove(w.key());
                        }
                        Slot::Unsupported => {}
                    }
                }
                Value::Object(spec)
            })
            .collect();
        json!({"spec": {"template": {"spec": {"containers": containers}}}})
    }
}

/// What the advisor said, per container.
#[derive(Clone, PartialEq, Debug)]
pub struct Advice {
    pub summary: String,
    pub containers: Vec<Suggestion>,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Suggestion {
    pub name: String,
    pub confidence: String,
    pub rationale: String,
    /// What the user must confirm in the app before applying, such as the health endpoint's path.
    pub verify: String,
    pub slots: [Slot; 3],
}

/// The Probes tab's state, kept with the drawer's other tab state.
#[derive(Default)]
pub struct State {
    editor: Option<Editor>,
    advice: Option<Advice>,
    task: Option<Task<String>>,
    error: Option<String>,
    /// The container and probe the editor shows.
    container: usize,
    which: Which,
}

/// The advisor's answer is a long JSON object, and a reasoning model thinks before writing it.
const ADVISOR_MAX_TOKENS: u32 = 16_384;

const ADVISOR_PROMPT: &str = r#"You review the health probes of one Kubernetes Deployment and propose values for them.

Ground every value in the evidence you are given: the spec, the pods and the warning events. Say what is unknown instead of guessing.

How to decide each probe:
- Endpoint: use an HTTP path only when the container declares a port or name that suggests one, or the evidence shows it. Otherwise use tcp on the main port for readiness and name the path to confirm in `verify`. Use exec only when nothing else can tell whether the app is healthy. Use grpc only for a gRPC server.
- Startup: measure the start from the pods. readyAfterStartSeconds is the time from a container's startedAt to its Ready condition, and you may compute it from those fields. Suggest a startup probe when the start takes more than about 10 seconds, or when it is unknown and the image suggests a slow runtime (JVM, .NET, large models). Its window (periodSeconds × failureThreshold) should be about twice the slowest observed start, and at least 60 seconds when unknown. When a startup probe exists, liveness and readiness use initialDelaySeconds 0.
- Liveness: detects a stuck process only. Never check a database or another service here, because a shared outage then restarts every pod. Use periodSeconds 10 to 20, timeoutSeconds 1 to 5, and failureThreshold 3 to 5, so a garbage collection pause or a short overload does not restart the container. OOMKilled is a memory limit, not a probe failure; say so rather than tuning liveness for it.
- Readiness: decides whether the pod gets traffic. periodSeconds 5 to 10, failureThreshold 2 to 3, successThreshold 1. Its timeout must cover the health handler's normal latency. Checking dependencies is acceptable here only when the app cannot serve without them.
- Timeouts: timeoutSeconds must be shorter than periodSeconds. With a CPU limit under about 250m, allow a longer timeout, since throttling delays the answer.
- Ports: a probe port must be a containerPort number or name declared on that container.
- Evidence: "Liveness probe failed" events while the app runs mean liveness is too strict. "Readiness probe failed" events with timeouts mean the readiness timeout is too tight. Restarts with no probe events point to something else; say so.
- Istio: if the pods run an istio-proxy container, the sidecar rewrites HTTP probes. Mention it in the rationale.

Keep every rationale and verify to one short sentence, and write the JSON on one line with no extra whitespace. Answer with one JSON object and nothing else, in this shape:
{"summary": string, "containers": [{"name": string, "confidence": "high" | "medium" | "low", "rationale": string, "verify": string, "startup": probe | null, "liveness": probe | null, "readiness": probe | null}]}
A probe is {"type": "http" | "tcp" | "exec" | "grpc", "path": string, "port": number | string, "https": boolean, "command": [string], "service": string, "initialDelaySeconds": number, "periodSeconds": number, "timeoutSeconds": number, "successThreshold": number, "failureThreshold": number}, with only the fields its type uses. Use null for a probe you would not add.
`verify` names what the user must check in the app, such as the health path in its code or docs. Give high confidence only when the endpoint and port are declared and the timing was observed."#;

/// The advisor's answer: the JSON object in it, whatever prose surrounds it.
fn parse_advice(text: &str) -> anyhow::Result<Advice> {
    let (Some(start), Some(end)) = (text.find('{'), text.rfind('}')) else {
        anyhow::bail!("The advisor's answer had no JSON in it");
    };
    if end < start {
        anyhow::bail!("The advisor's answer had no JSON in it");
    }
    let value: Value = serde_json::from_str(&text[start..=end]).context("The advisor's answer wasn't valid JSON")?;
    let containers = varr(&value, "/containers")
        .iter()
        .map(|c| Suggestion {
            name: vstr(c, "/name").into(),
            confidence: vstr(c, "/confidence").into(),
            rationale: vstr(c, "/rationale").into(),
            verify: vstr(c, "/verify").into(),
            slots: Which::ALL.map(|w| {
                c.get(w.advice_key())
                    .filter(|v| v.is_object())
                    .and_then(Probe::from_advice)
                    .map_or(Slot::Off, Slot::On)
            }),
        })
        .collect();
    Ok(Advice {
        summary: vstr(&value, "/summary").into(),
        containers,
    })
}

/// Puts a suggestion's probes into the form. Unsupported probes stay as they are.
fn use_suggestion(editor: &mut Editor, advice: &Advice, name: &str) {
    let Some(suggestion) = advice.containers.iter().find(|s| s.name == name) else {
        return;
    };
    let Some(container) = editor.form.iter_mut().find(|c| c.name == name) else {
        return;
    };
    for i in 0..3 {
        if !matches!(container.slots[i], Slot::Unsupported) {
            container.slots[i] = suggestion.slots[i].clone();
        }
    }
}

/// Events from the workload's pods and the workload itself that are warnings, newest first.
fn warning_events(conn: &Connection, obj: &DynamicObject, pods: &[Arc<DynamicObject>]) -> Vec<Arc<DynamicObject>> {
    let Some(store) = conn.store("Event") else {
        return Vec::new();
    };
    let mut uids: Vec<&str> = pods.iter().map(|pod| util::uid(pod)).collect();
    uids.push(util::uid(obj));
    let mut events: Vec<Arc<DynamicObject>> = store
        .list()
        .into_iter()
        .filter(|e| str_at(e, "/type") == "Warning" && uids.contains(&str_at(e, "/involvedObject/uid")))
        .collect();
    events.sort_by_key(|e| std::cmp::Reverse(columns::event_time(e).to_string()));
    events.truncate(20);
    events
}

fn or_null(v: Option<&Value>) -> Value {
    v.cloned().unwrap_or(Value::Null)
}

/// What the advisor is told about the workload. Env values stay out: only their names go.
fn context(obj: &DynamicObject, pods: &[Arc<DynamicObject>], events: &[Arc<DynamicObject>]) -> Value {
    let annotations: Vec<String> = util::get(obj, "/spec/template/metadata/annotations")
        .and_then(Value::as_object)
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();
    let containers: Vec<Value> = arr_at(obj, CONTAINERS)
        .iter()
        .map(|c| {
            json!({
                "name": vstr(c, "/name"),
                "image": vstr(c, "/image"),
                "command": or_null(c.get("command")),
                "args": or_null(c.get("args")),
                "ports": or_null(c.get("ports")),
                "envNames": varr(c, "/env").iter().map(|e| vstr(e, "/name")).collect::<Vec<_>>(),
                "resources": or_null(c.get("resources")),
                "probes": {
                    "startup": or_null(c.get(Which::Startup.key())),
                    "liveness": or_null(c.get(Which::Liveness.key())),
                    "readiness": or_null(c.get(Which::Readiness.key())),
                },
            })
        })
        .collect();
    let pods: Vec<Value> = pods
        .iter()
        .map(|pod| {
            let ready = arr_at(pod, "/status/conditions")
                .iter()
                .find(|c| vstr(c, "/type") == "Ready")
                .map(|c| json!({"status": vstr(c, "/status"), "lastTransitionTime": vstr(c, "/lastTransitionTime")}));
            let statuses: Vec<Value> = arr_at(pod, "/status/containerStatuses")
                .iter()
                .map(|s| {
                    json!({
                        "name": vstr(s, "/name"),
                        "ready": or_null(s.get("ready")),
                        "restartCount": or_null(s.get("restartCount")),
                        "startedAt": or_null(s.pointer("/state/running/startedAt")),
                        "lastTerminated": or_null(s.pointer("/lastState/terminated")),
                    })
                })
                .collect();
            json!({
                "name": util::name(pod),
                "phase": str_at(pod, "/status/phase"),
                "readyCondition": ready,
                "containers": statuses,
            })
        })
        .collect();
    let events: Vec<Value> = events
        .iter()
        .map(|e| {
            json!({
                "reason": str_at(e, "/reason"),
                "message": str_at(e, "/message"),
                "count": or_null(e.data.get("count")),
                "object": str_at(e, "/involvedObject/name"),
                "lastSeen": columns::event_time(e),
            })
        })
        .collect();
    json!({
        "workload": {
            "kind": "Deployment",
            "name": util::name(obj),
            "namespace": util::namespace(obj),
            "replicas": util::i64_at(obj, "/spec/replicas"),
            "strategy": str_at(obj, "/spec/strategy/type"),
            "podLabels": or_null(util::get(obj, "/spec/template/metadata/labels")),
            "podAnnotationKeys": annotations,
        },
        "containers": containers,
        "pods": pods,
        "warningEvents": events,
    })
}

/// Sends the workload to the configured provider. The answer arrives through [`poll`] later.
fn ask_advisor(
    ctx: &egui::Context,
    state: &mut State,
    settings: &Settings,
    conn: &Connection,
    obj: &DynamicObject,
    pods: &[Arc<DynamicObject>],
) {
    let connections = settings.ai_attempts();
    if connections.is_empty() {
        state.error = Some("Add an AI connection and API key in Preferences > AI.".into());
        return;
    }
    let events = warning_events(conn, obj, pods);
    let question = format!(
        "Review this workload and propose its probes.\n\n{}",
        serde_json::to_string(&context(obj, pods, &events)).unwrap_or_default()
    );
    state.error = None;
    state.advice = None;
    state.task = Some(Task::spawn(ctx, async move {
        ai::with_failover(connections, |connection, key| {
            ai::complete(
                connection.provider,
                connection.endpoint,
                connection.model,
                key,
                ADVISOR_PROMPT.to_string(),
                question.clone(),
                ADVISOR_MAX_TOKENS,
            )
        })
        .await
    }));
}

#[derive(Default)]
struct Clicks {
    ask: bool,
    dismiss: bool,
    use_name: Option<String>,
    container: Option<usize>,
    which: Option<Which>,
}

/// Draws the Probes tab: one container and one probe at a time, with the advisor's suggestion
/// above the editor. `pods` are the workload's pods, from its selector.
#[allow(clippy::too_many_arguments)]
pub fn show(
    ui: &mut egui::Ui,
    state: &mut State,
    conn: &Connection,
    target: &ObjRef,
    obj: &DynamicObject,
    pods: &[Arc<DynamicObject>],
    settings: &Settings,
    p: &Palette,
    actions: &mut Vec<Action>,
) {
    if let Some(result) = poll(&mut state.task) {
        match result.and_then(|text| parse_advice(&text)) {
            Ok(advice) => {
                state.advice = Some(advice);
                state.error = None;
            }
            Err(error) => state.error = Some(format!("{error:#}")),
        }
    }
    let (ci, which) = (state.container, state.which);
    let running = state.task.is_some();
    let editor = state.editor.get_or_insert_with(|| Editor::new(obj));
    let stale = editor.sync(obj);
    egui::Panel::bottom("probes-footer")
        .show_separator_line(false)
        .frame(
            egui::Frame::new()
                .fill(p.panel)
                .inner_margin(super::margin_xy(space::L, space::M)),
        )
        .show(ui, |ui| {
            let top = ui.max_rect().top() - space::M;
            ui.painter().hline(
                (ui.max_rect().left() - space::L)..=(ui.max_rect().right() + space::L),
                top,
                Stroke::new(1.0, p.border),
            );
            footer(ui, editor, stale, target, obj, p, actions);
        });

    let base = editor.base.clone();
    let advice = state.advice.clone();
    let error = state.error.clone();
    let mut clicks = Clicks::default();
    ui.push_id((&target.key, &target.namespace, &target.name), |ui| {
        super::scroll_within(
            ui,
            0.0,
            egui::ScrollArea::vertical().auto_shrink([false, false]),
            |area, ui| {
                area.show(ui, |ui| {
                    egui::Frame::new()
                        .inner_margin(Margin {
                            left: space::L as i8,
                            right: space::L as i8,
                            top: space::S as i8,
                            bottom: space::L as i8,
                        })
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            clicks = body(
                                ui,
                                editor,
                                &base,
                                ci,
                                which,
                                advice.as_ref(),
                                error.as_deref(),
                                running,
                                p,
                            );
                        });
                })
            },
        );
    });

    if let Some(i) = clicks.container {
        state.container = i;
    }
    if let Some(w) = clicks.which {
        state.which = w;
    }
    if clicks.dismiss {
        state.advice = None;
    }
    if let (Some(name), Some(advice)) = (&clicks.use_name, &state.advice) {
        use_suggestion(editor, advice, name);
    }
    if clicks.ask {
        ask_advisor(ui.ctx(), state, settings, conn, obj, pods);
    }
}

fn footer(
    ui: &mut egui::Ui,
    editor: &mut Editor,
    stale: bool,
    target: &ObjRef,
    obj: &DynamicObject,
    p: &Palette,
    actions: &mut Vec<Action>,
) {
    let dirty = editor.dirty();
    let problems = if dirty { editor.problems() } else { Vec::new() };
    ui.horizontal(|ui| {
        ui.set_min_height(size::CONTROL);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = space::S;
            let ready = dirty && problems.is_empty();
            if ui
                .add_enabled_ui(ready, |ui| super::primary_button(ui, "Apply", p))
                .inner
                .clicked()
            {
                actions.push(Action::Run(Op::Patch(target.clone(), editor.patch(obj))));
            }
            if ui
                .add_enabled_ui(dirty, |ui| super::tool_button(ui, "Reset", p))
                .inner
                .clicked()
            {
                editor.reset(obj);
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                let (text, color) = if stale {
                    (
                        "Changed on the cluster since you started editing".to_string(),
                        p.warning,
                    )
                } else if let Some(problem) = problems.first() {
                    (problem.clone(), p.error)
                } else if dirty {
                    ("Applying rolls out new pods".to_string(), p.muted)
                } else {
                    ("Edit a probe to change it".to_string(), p.muted)
                };
                ui.add(egui::Label::new(RichText::new(text).size(super::text::S).color(color)).truncate());
            });
        });
    });
}

/// The tab's content: a row of container tabs and the advisor button, the suggestion for the
/// container if there is one, the probe switcher, and the probe being edited.
#[allow(clippy::too_many_arguments)]
fn body(
    ui: &mut egui::Ui,
    editor: &mut Editor,
    base: &[ContainerProbes],
    ci: usize,
    which: Which,
    advice: Option<&Advice>,
    error: Option<&str>,
    running: bool,
    p: &Palette,
) -> Clicks {
    let mut clicks = Clicks::default();
    let ci = ci.min(editor.form.len().saturating_sub(1));

    ui.horizontal(|ui| {
        if editor.form.len() > 1 {
            for (i, c) in editor.form.iter().enumerate() {
                if super::tab(ui, &c.name, i == ci, p).clicked() {
                    clicks.container = Some(i);
                }
            }
        } else if let Some(c) = editor.form.first() {
            ui.label(RichText::new(&c.name).semibold());
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let label = if running {
                "Analysing…"
            } else if advice.is_some() {
                "Ask again"
            } else {
                "Suggest with AI"
            };
            clicks.ask = ui
                .add_enabled_ui(!running, |ui| super::tool_button(ui, label, p))
                .inner
                .on_hover_text(
                    "Reads this workload's spec, pod history and warning events, then suggests probe values. \
                     Env names are sent, not values.",
                )
                .clicked();
        });
    });

    if let Some(error) = error {
        ui.add_space(space::S);
        banner(ui, error, p.error, p);
    }
    let name = editor.form.get(ci).map(|c| c.name.clone()).unwrap_or_default();
    if let Some(advice) = advice
        && let Some(suggestion) = advice.containers.iter().find(|s| s.name == name)
    {
        ui.add_space(space::S);
        suggestion_strip(ui, &advice.summary, suggestion, p, &mut clicks);
    }

    ui.add_space(space::M);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = space::XS;
        for w in Which::ALL {
            let on = editor
                .form
                .get(ci)
                .is_some_and(|c| matches!(c.slots[w.index()], Slot::On(_)));
            let text = if on {
                w.title().to_string()
            } else {
                format!("{} · off", w.title())
            };
            if super::tab(ui, &text, w == which, p).clicked() {
                clicks.which = Some(w);
            }
        }
    });
    ui.add_space(space::S);

    if let Some(c) = editor.form.get_mut(ci) {
        let ports = c.ports.clone();
        let was = base
            .iter()
            .find(|b| b.name == c.name)
            .map(|b| b.slots[which.index()].clone());
        probe_card(
            ui,
            which,
            &mut c.slots[which.index()],
            was.as_ref(),
            &ports,
            (ci, which.index()),
            p,
        );
    }
    clicks
}

/// A message in a tinted bar: errors and other one-line notices.
fn banner(ui: &mut egui::Ui, text: &str, color: egui::Color32, p: &Palette) {
    egui::Frame::new()
        .fill(p.tint(color, p.panel, 0.12))
        .corner_radius(super::radius::M)
        .inner_margin(super::margin_xy(space::M, space::S))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add(egui::Label::new(RichText::new(text).size(super::text::S).color(color)).wrap());
        });
}

/// The advisor's suggestion for the container on screen: its probes in one line each, the
/// reasoning folded away, and buttons to take it or drop it.
fn suggestion_strip(ui: &mut egui::Ui, summary: &str, s: &Suggestion, p: &Palette, clicks: &mut Clicks) {
    super::card_rows(ui, p, |ui| {
        ui.horizontal(|ui| {
            ui.label(RichText::new("Suggested").semibold().color(p.accent));
            ui.label(
                RichText::new(format!("{} confidence", s.confidence))
                    .size(super::text::S)
                    .color(p.muted),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if super::tool_button(ui, "Dismiss", p).clicked() {
                    clicks.dismiss = true;
                }
                if super::primary_button(ui, "Use suggestion", p).clicked() {
                    clicks.use_name = Some(s.name.clone());
                }
            });
        });
        super::row_break(ui, p);
        ui.add(egui::Label::new(RichText::new(summary).size(super::text::S)).wrap());
        for w in Which::ALL {
            super::row_break(ui, p);
            let line = match &s.slots[w.index()] {
                Slot::On(probe) => probe.summary(),
                _ => "Off".to_string(),
            };
            ui.horizontal(|ui| {
                ui.add_sized(
                    egui::vec2(72.0, ui.spacing().interact_size.y),
                    egui::Label::new(RichText::new(w.title()).size(super::text::S).color(p.muted)),
                );
                ui.label(RichText::new(line).size(super::text::S));
            });
        }
        if !s.rationale.is_empty() || !s.verify.is_empty() {
            super::row_break(ui, p);
            egui::CollapsingHeader::new("Why").default_open(false).show(ui, |ui| {
                ui.add(egui::Label::new(RichText::new(&s.rationale).size(super::text::S)).wrap());
                if !s.verify.is_empty() {
                    ui.add_space(space::XS);
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!("Check first: {}", s.verify))
                                .size(super::text::S)
                                .color(p.warning),
                        )
                        .wrap(),
                    );
                }
            });
        }
    });
}

/// One probe's editor, as a card: its name and switch, the handler, its timings, and what the
/// timings mean for the app.
#[allow(clippy::too_many_arguments)]
fn probe_card(
    ui: &mut egui::Ui,
    which: Which,
    slot: &mut Slot,
    was: Option<&Slot>,
    ports: &[String],
    id: (usize, usize),
    p: &Palette,
) {
    ui.push_id(id, |ui| {
        if matches!(slot, Slot::Unsupported) {
            super::card_rows(ui, p, |ui| {
                ui.label(RichText::new("This probe uses a type the form can't show. Edit it in YAML.").color(p.muted));
            });
            return;
        }
        let mut on = matches!(slot, Slot::On(_));
        let mut toggled = false;
        super::card_rows(ui, p, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("{} probe", which.title())).semibold());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    toggled = super::checkbox(ui, &mut on, "Enabled", p).changed();
                });
            });
            super::row_break(ui, p);
            ui.add(egui::Label::new(RichText::new(which.blurb()).color(p.muted).size(super::text::S)).wrap());
            if let Slot::On(probe) = slot {
                let summary = format!("{} · {}", probe.summary(), probe.window(which));
                super::row_break(ui, p);
                ui.add(egui::Label::new(RichText::new(summary).size(super::text::S).color(p.muted)).wrap());
            }
        });
        if toggled {
            *slot = if on {
                Slot::On(Probe::new(
                    which,
                    ports.first().cloned().unwrap_or_else(|| "8080".into()),
                ))
            } else {
                Slot::Off
            };
        }
        let Slot::On(probe) = slot else { return };
        let old = match was {
            Some(Slot::On(old)) => Some(old),
            _ => None,
        };

        super::card_rows(ui, p, |ui| {
            ui.horizontal(|ui| {
                for kind in Kind::ALL {
                    if super::tab(ui, kind.label(), probe.kind == kind, p).clicked() {
                        probe.kind = kind;
                    }
                }
            });
            super::row_break(ui, p);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(space::M, space::S);
                match probe.kind {
                    Kind::Http => {
                        let changed = old.is_none_or(|o| o.path != probe.path);
                        text_input(
                            ui,
                            "Path",
                            &mut probe.path,
                            "/healthz",
                            240.0,
                            (id, which.index(), "path"),
                            changed,
                            p,
                        );
                        let changed = old.is_none_or(|o| o.port != probe.port);
                        text_input(
                            ui,
                            "Port",
                            &mut probe.port,
                            "8080",
                            100.0,
                            (id, which.index(), "port"),
                            changed,
                            p,
                        );
                        ui.add_space(space::S);
                        super::checkbox(ui, &mut probe.https, "HTTPS", p);
                    }
                    Kind::Tcp => {
                        let changed = old.is_none_or(|o| o.port != probe.port);
                        text_input(
                            ui,
                            "Port",
                            &mut probe.port,
                            "8080",
                            100.0,
                            (id, which.index(), "port"),
                            changed,
                            p,
                        );
                    }
                    Kind::Exec => {
                        let changed = old.is_none_or(|o| o.command != probe.command);
                        text_input(
                            ui,
                            "Command, arguments separated by spaces",
                            &mut probe.command,
                            "cat /tmp/healthy",
                            380.0,
                            (id, which.index(), "command"),
                            changed,
                            p,
                        );
                    }
                    Kind::Grpc => {
                        let changed = old.is_none_or(|o| o.port != probe.port);
                        text_input(
                            ui,
                            "Port",
                            &mut probe.port,
                            "9090",
                            100.0,
                            (id, which.index(), "port"),
                            changed,
                            p,
                        );
                        let changed = old.is_none_or(|o| o.service != probe.service);
                        text_input(
                            ui,
                            "Service, empty for all",
                            &mut probe.service,
                            "",
                            200.0,
                            (id, which.index(), "service"),
                            changed,
                            p,
                        );
                    }
                }
            });
            super::row_break(ui, p);
            let changed = [
                old.is_none_or(|o| o.initial_delay != probe.initial_delay),
                old.is_none_or(|o| o.period != probe.period),
                old.is_none_or(|o| o.timeout != probe.timeout),
                old.is_none_or(|o| o.success != probe.success),
                old.is_none_or(|o| o.failure != probe.failure),
            ];
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(space::M, space::S);
                timing(
                    ui,
                    "Initial delay (s)",
                    &mut probe.initial_delay,
                    0..=3600,
                    changed[0],
                    p,
                );
                timing(ui, "Period (s)", &mut probe.period, 1..=3600, changed[1], p);
                timing(ui, "Timeout (s)", &mut probe.timeout, 1..=600, changed[2], p);
                timing(ui, "Success", &mut probe.success, 1..=10, changed[3], p);
                timing(ui, "Failure", &mut probe.failure, 1..=1000, changed[4], p);
            });
            let problems = probe.problems(which);
            let warnings = probe.warnings(ports);
            if !problems.is_empty() || !warnings.is_empty() {
                super::row_break(ui, p);
                for m in problems {
                    ui.label(RichText::new(m).size(super::text::S).color(p.error));
                }
                for m in warnings {
                    ui.label(RichText::new(m).size(super::text::S).color(p.warning));
                }
            }
        });
    });
}

#[allow(clippy::too_many_arguments)]
fn text_input(
    ui: &mut egui::Ui,
    title: &str,
    text: &mut String,
    hint: &str,
    width: f32,
    id: impl std::hash::Hash + std::fmt::Debug,
    changed: bool,
    p: &Palette,
) {
    ui.vertical(|ui| {
        label(ui, title, p);
        let response = field(ui, text, hint, width, true, id);
        if changed {
            changed_mark(ui, response.rect, p);
        }
    });
}

fn timing(
    ui: &mut egui::Ui,
    title: &str,
    value: &mut i64,
    range: std::ops::RangeInclusive<i64>,
    changed: bool,
    p: &Palette,
) {
    ui.vertical(|ui| {
        label(ui, title, p);
        let response = super::number_field(ui, value, range, 0.2, 96.0, p);
        if changed {
            changed_mark(ui, response.rect, p);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_probe_survives_the_round_trip_through_its_json() {
        let mut probe = Probe::new(Which::Liveness, "8080".into());
        probe.path = "/livez".into();
        probe.https = true;
        probe.timeout = 2;
        let back = Probe::from_k8s(&probe.to_json()).expect("handler is shown");
        assert_eq!(back, probe);
    }

    #[test]
    fn a_named_port_stays_a_name() {
        let probe = Probe::new(Which::Readiness, "http".into());
        assert_eq!(probe.to_json()["httpGet"]["port"], json!("http"));
    }

    #[test]
    fn an_exec_command_with_spaces_inside_an_argument_is_left_alone() {
        let v = json!({"exec": {"command": ["sh", "-c", "curl localhost"]}});
        assert!(Probe::from_k8s(&v).is_none());
        let v = json!({"exec": {"command": ["cat", "/tmp/healthy"]}});
        assert_eq!(Probe::from_k8s(&v).expect("shown").command, "cat /tmp/healthy");
    }

    #[test]
    fn a_probe_of_an_unknown_type_is_unsupported() {
        assert_eq!(slot_of(Some(&json!({"periodSeconds": 5}))), Slot::Unsupported);
        assert_eq!(slot_of(None), Slot::Off);
    }

    #[test]
    fn bad_values_block_apply_and_odd_ones_only_warn() {
        let mut probe = Probe::new(Which::Startup, "web".into());
        probe.path = "healthz".into();
        probe.period = 0;
        probe.success = 2;
        let problems = probe.problems(Which::Startup);
        assert!(problems.iter().any(|m| m.contains("path")), "{problems:?}");
        assert!(problems.iter().any(|m| m.contains("period")), "{problems:?}");
        assert!(
            problems.iter().any(|m| m.contains("success threshold must be 1")),
            "{problems:?}"
        );

        let mut probe = Probe::new(Which::Liveness, "9090".into());
        probe.timeout = 15;
        assert!(probe.problems(Which::Liveness).is_empty());
        let warnings = probe.warnings(&["8080".to_string()]);
        assert!(warnings.iter().any(|m| m.contains("isn't declared")), "{warnings:?}");
        assert!(warnings.iter().any(|m| m.contains("overlap")), "{warnings:?}");
    }

    #[test]
    fn the_window_multiplies_failures_by_period() {
        let probe = Probe::new(Which::Startup, "8080".into());
        assert!(probe.window(Which::Startup).contains("300s"));
    }

    #[test]
    fn the_advisor_answer_is_read_even_inside_a_code_fence() {
        let text = "Here it is:\n```json\n{\"summary\": \"ok\", \"containers\": [{\"name\": \"app\", \
            \"confidence\": \"medium\", \"rationale\": \"tcp is safe\", \"verify\": \"find the path\", \
            \"readiness\": {\"type\": \"tcp\", \"port\": 8080, \"periodSeconds\": 5, \"failureThreshold\": 3}, \
            \"liveness\": null}]}\n```";
        let advice = parse_advice(text).expect("parses");
        assert_eq!(advice.summary, "ok");
        let app = &advice.containers[0];
        assert_eq!(app.slots[Which::Liveness.index()], Slot::Off);
        match &app.slots[Which::Readiness.index()] {
            Slot::On(probe) => {
                assert_eq!(probe.kind, Kind::Tcp);
                assert_eq!(probe.port, "8080");
                assert_eq!(probe.period, 5);
            }
            other => panic!("expected a probe, got {other:?}"),
        }
    }

    #[test]
    fn an_answer_without_json_is_an_error() {
        assert!(parse_advice("I cannot tell.").is_err());
    }
}
