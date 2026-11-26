//! The checks made before a load test: what in the script, the cluster or this computer would
//! spoil the result. Every rule is fixed, so the same input always gives the same findings, and
//! each says what it saw. Nothing here changes the script or the cluster.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, LazyLock};

use kube::api::DynamicObject;
use regex::Regex;
use serde_json::Value;

use super::k6::{Inspect, Smoke, SmokeRequest};
use super::record::{WorkloadRef, workload_of};
use crate::k8s::util;

/// How much a finding matters, the most important first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// The result would be worthless.
    Block,
    Warn,
    /// Not checked yet.
    Pending,
    Info,
    Ok,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    Script,
    Cluster,
    Generator,
    Data,
}

impl Group {
    pub const ALL: [Group; 4] = [Group::Script, Group::Cluster, Group::Generator, Group::Data];

    pub fn title(self) -> &'static str {
        match self {
            Group::Script => "Script",
            Group::Cluster => "Cluster",
            Group::Generator => "This computer",
            Group::Data => "Data for the report",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Finding {
    pub group: Group,
    pub level: Level,
    pub title: String,
    pub why: String,
    /// The evidence or a snippet that would fix it, as machine text.
    pub detail: String,
}

fn finding(group: Group, level: Level, title: impl Into<String>, why: impl Into<String>) -> Finding {
    Finding {
        group,
        level,
        title: title.into(),
        why: why.into(),
        detail: String::new(),
    }
}

impl Finding {
    fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = detail.into();
        self
    }
}

/// The script's text without its comments, line numbers kept.
pub fn strip_comments(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let mut chars = source.chars().peekable();
    // The quote a string was opened with, while inside one.
    let mut quote: Option<char> = None;
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            out.push(c);
            if c == '\\' {
                out.extend(chars.next());
            } else if c == q || (c == '\n' && q != '`') {
                quote = None;
            }
            continue;
        }
        match c {
            '\'' | '"' | '`' => {
                quote = Some(c);
                out.push(c);
            }
            '/' if chars.peek() == Some(&'/') => {
                while chars.peek().is_some_and(|&n| n != '\n') {
                    chars.next();
                }
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut last = ' ';
                for n in chars.by_ref() {
                    if n == '\n' {
                        out.push('\n');
                    }
                    if last == '*' && n == '/' {
                        break;
                    }
                    last = n;
                }
            }
            _ => out.push(c),
        }
    }
    out
}

static SECRET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)((?:token|password|passwd|secret|api[_-]?key|authorization|cookie)["']?\s*[:=]\s*["'`](?:(?:bearer|basic)\s+)?)([^"'`$\s]{8,})"#,
    )
    .expect("valid pattern")
});
static BEARER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"((?:Bearer|Basic)\s+|\b)(eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9._-]+)").expect("valid pattern")
});
static WRITE_CALL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\bhttp\s*\.\s*(post|put|patch|del)\s*\(").expect("valid pattern"));
static CHECK_CALL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bcheck\s*\(").expect("valid pattern"));
static SLEEP_CALL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bsleep\s*\(").expect("valid pattern"));
static DYNAMIC_URL: LazyLock<Regex> = LazyLock::new(|| {
    // A template URL with a value in its path: after the base, and not in the query.
    Regex::new(r"\bhttp\s*\.\s*\w+\s*\(\s*(?:'[A-Z]+'\s*,\s*)?`(?:\$\{[^}]*\}|https?://)[^`?]*/[^`?]*\$\{")
        .expect("valid pattern")
});

/// Whether the script sends requests that can change data.
pub fn writes_data(source: &str) -> bool {
    WRITE_CALL.is_match(&strip_comments(source))
}

/// The lines that hold what looks like a secret written into the script, with the value hidden.
pub(super) fn secrets(code: &str) -> Vec<String> {
    code.lines()
        .enumerate()
        .filter(|(_, line)| SECRET.is_match(line) || BEARER.is_match(line))
        .map(|(index, line)| {
            let line = SECRET.replace_all(line, "${1}••••••••");
            let line = BEARER.replace_all(&line, "${1}••••••••");
            format!("line {}: {}", index + 1, line.trim())
        })
        .collect()
}

/// What the script itself says, from its text, `k6 inspect` and the trial.
pub fn script(source: &str, inspect: &Inspect, smoke: Option<&Smoke>) -> Vec<Finding> {
    let code = strip_comments(source);
    let g = Group::Script;
    let mut out = Vec::new();

    let leaked = secrets(&code);
    if !leaked.is_empty() {
        out.push(
            finding(
                g,
                Level::Warn,
                "A secret seems to be written into the script",
                "It leaks with the file. Read it from the environment instead.",
            )
            .detail(format!(
                "{}\n\n// instead:\nconst TOKEN = __ENV.API_TOKEN;",
                leaked.join("\n")
            )),
        );
    }
    if inspect.thresholds.is_empty() {
        out.push(
            finding(
                g,
                Level::Warn,
                "No thresholds",
                "The report can't say whether the run passed.",
            )
            .detail("export const options = {\n  thresholds: {\n    http_req_duration: ['p(95)<300'],\n    http_req_failed: ['rate<0.01'],\n  },\n};"),
        );
    } else if !inspect
        .thresholds
        .keys()
        .any(|m| m.starts_with("http_req_failed") || m.starts_with("checks"))
    {
        out.push(
            finding(
                g,
                Level::Warn,
                "No threshold on errors",
                "A run in which many requests fail can still pass.",
            )
            .detail("thresholds: {\n  http_req_failed: ['rate<0.01'],\n}"),
        );
    }
    if code.contains("http.") && !CHECK_CALL.is_match(&code) {
        out.push(
            finding(g, Level::Warn, "No check() on any response", "A wrong answer with a 2xx status goes unnoticed.")
                .detail("import { check } from 'k6';\n\nconst res = http.get(url);\ncheck(res, { 'status is 200': (r) => r.status === 200 });"),
        );
    }
    let by_vus = inspect.scenarios.iter().any(|s| s.max_rate.is_none());
    if by_vus && !SLEEP_CALL.is_match(&code) {
        out.push(
            finding(
                g,
                Level::Warn,
                "No sleep() between iterations",
                "Each virtual user sends as fast as the system answers, which no real user does.",
            )
            .detail("import { sleep } from 'k6';\n\nsleep(1);"),
        );
    }
    let ungrouped: Vec<String> = code
        .lines()
        .enumerate()
        .filter(|(_, line)| DYNAMIC_URL.is_match(line))
        .map(|(index, line)| format!("line {}: {}", index + 1, line.trim()))
        .collect();
    if !ungrouped.is_empty() && !code.contains("name:") && !code.contains("http.url") {
        out.push(
            finding(
                g,
                Level::Warn,
                "URLs with changing values have no name",
                "k6 keeps a series per URL and uses far more memory; thresholds can't target the endpoint.",
            )
            .detail(format!(
                "{}\n\n// group them:\nhttp.get(`${{BASE}}/api/cart/${{id}}`, {{ tags: {{ name: '/api/cart/:id' }} }});",
                ungrouped.join("\n")
            )),
        );
    }
    if by_vus {
        out.push(finding(
            g,
            Level::Info,
            "Load is set in virtual users",
            "If your target is a number of requests per second, an arrival-rate executor holds it even when the system slows down.",
        )
        .detail("export const options = {\n  scenarios: {\n    steady: { executor: 'constant-arrival-rate', rate: 300, timeUnit: '1s',\n              duration: '10m', preAllocatedVUs: 100, maxVUs: 400 },\n  },\n};"));
    }
    if inspect.insecure_tls {
        out.push(finding(
            g,
            Level::Info,
            "TLS certificates are not verified",
            "insecureSkipTLSVerify is on.",
        ));
    }
    if let Some(smoke) = smoke {
        let failed: Vec<&SmokeRequest> = smoke.requests.iter().filter(|r| r.failed).collect();
        if !failed.is_empty() {
            let all = failed.len() == smoke.requests.len();
            out.push(
                finding(
                    g,
                    if all { Level::Block } else { Level::Warn },
                    format!("{} of {} trial requests failed", failed.len(), smoke.requests.len()),
                    "Fix this before adding load: the same requests would fail during the run.",
                )
                .detail(
                    failed
                        .iter()
                        .take(8)
                        .map(|r| format!("{} {}{} -> {} {}", r.method, r.origin, r.path, r.status, r.error))
                        .collect::<Vec<_>>()
                        .join("\n"),
                ),
            );
        }
        if !smoke.errors.is_empty() {
            out.push(
                finding(
                    g,
                    Level::Block,
                    "A scenario stopped with an error",
                    "The trial iteration did not finish.",
                )
                .detail(
                    smoke
                        .errors
                        .iter()
                        .map(|(n, e)| format!("{n}: {e}"))
                        .collect::<Vec<_>>()
                        .join("\n"),
                ),
            );
        }
        if !smoke.checks_failed.is_empty() {
            out.push(
                finding(
                    g,
                    Level::Warn,
                    "A check failed in the trial",
                    "It passes or fails the same way under load.",
                )
                .detail(smoke.checks_failed.join("\n")),
            );
        }
    }
    let executors: BTreeSet<&str> = inspect.scenarios.iter().map(|s| s.executor.as_str()).collect();
    out.push(finding(
        g,
        Level::Ok,
        format!(
            "k6 can read the script: {}, up to {} VUs, {}",
            executors.into_iter().collect::<Vec<_>>().join(" + "),
            inspect.max_vus,
            util::human_duration(inspect.planned_secs() as i64)
        ),
        "",
    ));
    out
}

/// The highest requests per second the script is likely to send, from the trial's iteration time
/// without load. A slower system lowers it for scripts that set VUs.
pub fn estimated_rps(inspect: &Inspect, smoke: &Smoke) -> Option<f64> {
    let mut total = 0.0;
    let mut known = false;
    for scenario in &inspect.scenarios {
        let Some(&(seconds, requests)) = smoke.iterations.get(&scenario.name) else {
            continue;
        };
        let rate = match scenario.max_rate {
            Some(rate) => rate,
            None if seconds > 0.0 => scenario.max_vus as f64 / seconds,
            None => continue,
        };
        total += rate * requests as f64;
        known = true;
    }
    known.then_some(total)
}

/// The objects the cluster checks read.
#[derive(Default)]
pub struct Cluster {
    pub context: String,
    pub ingresses: Vec<Arc<DynamicObject>>,
    pub virtual_services: Vec<Arc<DynamicObject>>,
    pub istio_gateways: Vec<Arc<DynamicObject>>,
    pub workload_specs: Vec<Arc<DynamicObject>>,
    pub http_routes: Vec<Arc<DynamicObject>>,
    pub services: Vec<Arc<DynamicObject>>,
    pub pods: Vec<Arc<DynamicObject>>,
    pub autoscalers: Vec<Arc<DynamicObject>>,
    pub quotas: Vec<Arc<DynamicObject>>,
    /// Some of the lists above have not arrived yet.
    pub loading: bool,
    /// Kinds that could not be read.
    pub unreadable: Vec<String>,
}

/// Where a request goes inside the cluster.
#[derive(Debug, Clone, PartialEq)]
pub struct Route {
    /// `host/path` as the trial requested it.
    pub request: String,
    /// `Ingress ns/name`, `VirtualService ns/name` or `HTTPRoute ns/name`.
    pub via: String,
    pub namespace: String,
    pub service: String,
    pub workloads: Vec<String>,
    pub ready: usize,
    pub pods: usize,
    pub ambiguous: bool,
}

/// A path match interpreted by the resource that owns the rule.
enum PathMatch {
    Exact(String),
    SegmentPrefix(String),
    StringPrefix(String),
    Regex(Regex),
}

impl PathMatch {
    fn matches(&self, path: &str) -> bool {
        match self {
            Self::Exact(exact) => path == exact,
            Self::SegmentPrefix(prefix) => path
                .strip_prefix(prefix.trim_end_matches('/'))
                .is_some_and(|suffix| suffix.is_empty() || suffix.starts_with('/')),
            Self::StringPrefix(prefix) => path.starts_with(prefix),
            Self::Regex(pattern) => pattern.is_match(path),
        }
    }

    fn priority(&self) -> (usize, bool) {
        match self {
            Self::Exact(path) => (path.len(), true),
            Self::SegmentPrefix(path) | Self::StringPrefix(path) => (path.len(), false),
            Self::Regex(_) => (0, false),
        }
    }
}

struct Rule<'a> {
    object: &'a DynamicObject,
    kind: &'static str,
    hosts: Vec<&'a str>,
    path: PathMatch,
    method: Option<&'a str>,
    gateways: Vec<String>,
    conditional: bool,
    backends: Vec<Backend>,
    response: Option<&'static str>,
}

struct Backend {
    namespace: String,
    service: String,
    detail: String,
}

impl Backend {
    fn service(namespace: &str, service: &str) -> Option<Self> {
        (!service.is_empty()).then(|| Self {
            namespace: namespace.into(),
            service: service.into(),
            detail: String::new(),
        })
    }
}

fn values_or_default<'a>(values: &'a [Value], default: &'a Value) -> &'a [Value] {
    if values.is_empty() {
        std::slice::from_ref(default)
    } else {
        values
    }
}

fn istio_gateways(values: &[Value], namespace: &str) -> Vec<String> {
    values
        .iter()
        .filter_map(Value::as_str)
        .filter(|name| *name != "mesh")
        .map(|name| {
            if name.contains('/') {
                name.to_string()
            } else {
                format!("{namespace}/{name}")
            }
        })
        .collect()
}

fn istio_backends(http: &Value, namespace: &str) -> Vec<Backend> {
    let routes = util::varr(http, "/route");
    routes
        .iter()
        .filter_map(|route| {
            let weight = route.get("weight").and_then(Value::as_u64).unwrap_or_default();
            if routes.len() > 1 && weight == 0 {
                return None;
            }
            let host = util::vstr(route, "/destination/host");
            let parts: Vec<_> = host.trim_end_matches('.').split('.').collect();
            let (service, ns) = match parts.as_slice() {
                [service] => (*service, namespace),
                [service, ns] | [service, ns, "svc", ..] => (*service, *ns),
                _ => return None,
            };
            let mut backend = Backend::service(ns, service)?;
            let subset = util::vstr(route, "/destination/subset");
            backend.detail = [
                (routes.len() > 1).then(|| format!("{weight}%")),
                (!subset.is_empty()).then(|| format!("subset {subset}")),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · ");
            Some(backend)
        })
        .collect()
}

fn rules(cluster: &Cluster) -> Vec<Rule<'_>> {
    let mut rules = Vec::new();
    for object in &cluster.ingresses {
        let mut add = |host, path, backend: &Value| {
            rules.push(Rule {
                object,
                kind: "Ingress",
                hosts: vec![host],
                path,
                method: None,
                gateways: Vec::new(),
                conditional: false,
                backends: Backend::service(util::namespace(object), util::vstr(backend, "/service/name"))
                    .into_iter()
                    .collect(),
                response: None,
            });
        };
        for rule in util::arr_at(object, "/spec/rules") {
            for path in util::varr(rule, "/http/paths") {
                let raw = util::vstr(path, "/path");
                let matched = match util::vstr(path, "/pathType") {
                    "Exact" => PathMatch::Exact(raw.into()),
                    "ImplementationSpecific"
                        if util::str_at(object, "/metadata/annotations/nginx.ingress.kubernetes.io~1use-regex")
                            == "true" =>
                    {
                        let Ok(regex) = Regex::new(&format!("(?i)^(?:{raw})")) else {
                            continue;
                        };
                        PathMatch::Regex(regex)
                    }
                    "ImplementationSpecific" if raw.ends_with("/*") => {
                        PathMatch::SegmentPrefix(raw.trim_end_matches('*').into())
                    }
                    _ => PathMatch::SegmentPrefix(raw.into()),
                };
                add(util::vstr(rule, "/host"), matched, &path["backend"]);
            }
        }
        if let Some(backend) = util::get(object, "/spec/defaultBackend") {
            add("", PathMatch::SegmentPrefix(String::new()), backend);
        }
    }
    for object in &cluster.virtual_services {
        let ns = util::namespace(object);
        let gateways = util::arr_at(object, "/spec/gateways");
        let hosts: Vec<_> = util::arr_at(object, "/spec/hosts")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        for http in util::arr_at(object, "/spec/http") {
            for condition in values_or_default(util::varr(http, "/match"), &Value::Null) {
                let match_gateways = util::varr(condition, "/gateways");
                let gateways = istio_gateways(
                    if match_gateways.is_empty() {
                        gateways
                    } else {
                        match_gateways
                    },
                    ns,
                );
                if gateways.is_empty() {
                    continue;
                }
                let path = if let Some(exact) = condition.pointer("/uri/exact").and_then(Value::as_str) {
                    PathMatch::Exact(exact.into())
                } else if let Some(pattern) = condition.pointer("/uri/regex").and_then(Value::as_str) {
                    let Ok(regex) = Regex::new(&format!("^(?:{pattern})$")) else {
                        continue;
                    };
                    PathMatch::Regex(regex)
                } else {
                    PathMatch::StringPrefix(util::vstr(condition, "/uri/prefix").into())
                };
                rules.push(Rule {
                    object,
                    kind: "Istio VS",
                    hosts: hosts.clone(),
                    path,
                    method: condition.pointer("/method/exact").and_then(Value::as_str),
                    gateways,
                    conditional: condition.as_object().is_some_and(|m| {
                        m.keys()
                            .any(|k| !matches!(k.as_str(), "name" | "uri" | "gateways" | "method"))
                    }) || condition.get("method").is_some_and(|m| m.get("exact").is_none()),
                    backends: istio_backends(http, ns),
                    response: if http.get("redirect").is_some() {
                        Some("Redirect")
                    } else if http.get("directResponse").is_some() {
                        Some("Direct response")
                    } else if http.get("delegate").is_some() {
                        Some("Delegated route")
                    } else {
                        None
                    },
                });
            }
        }
    }
    for object in &cluster.http_routes {
        if util::arr_at(object, "/spec/parentRefs").is_empty() {
            continue;
        }
        let parents = util::arr_at(object, "/status/parents");
        if !parents.is_empty()
            && !parents.iter().any(|p| {
                util::varr(p, "/conditions")
                    .iter()
                    .any(|c| util::vstr(c, "/type") == "Accepted" && util::vstr(c, "/status") == "True")
            })
        {
            continue;
        }
        let ns = util::namespace(object);
        let mut hosts: Vec<_> = util::arr_at(object, "/spec/hostnames")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        if hosts.is_empty() {
            hosts.push("");
        }
        for rule in util::arr_at(object, "/spec/rules") {
            for condition in values_or_default(util::varr(rule, "/matches"), &Value::Null) {
                let value = util::vstr(condition, "/path/value");
                let path = match util::vstr(condition, "/path/type") {
                    "Exact" => PathMatch::Exact(value.into()),
                    "RegularExpression" => {
                        let Ok(regex) = Regex::new(&format!("^(?:{value})$")) else {
                            continue;
                        };
                        PathMatch::Regex(regex)
                    }
                    _ => PathMatch::SegmentPrefix(value.into()),
                };
                rules.push(Rule {
                    object,
                    kind: "HTTPRoute",
                    hosts: hosts.clone(),
                    path,
                    method: condition.get("method").and_then(Value::as_str),
                    gateways: Vec::new(),
                    conditional: ["/headers", "/queryParams"]
                        .iter()
                        .any(|p| !util::varr(condition, p).is_empty()),
                    backends: util::varr(rule, "/backendRefs")
                        .iter()
                        .filter_map(|backend| {
                            let kind = util::vstr(backend, "/kind");
                            let group = util::vstr(backend, "/group");
                            if !group.is_empty()
                                || !matches!(kind, "" | "Service")
                                || backend.get("weight").and_then(Value::as_u64) == Some(0)
                            {
                                return None;
                            }
                            let ns = backend.get("namespace").and_then(Value::as_str).unwrap_or(ns);
                            Backend::service(ns, util::vstr(backend, "/name"))
                        })
                        .collect(),
                    response: util::varr(rule, "/filters")
                        .iter()
                        .any(|f| util::vstr(f, "/type") == "RequestRedirect")
                        .then_some("Redirect"),
                });
            }
        }
    }
    rules
}

fn host_score(pattern: &str, host: &str) -> Option<(u8, usize)> {
    if pattern.is_empty() || pattern == "*" {
        return Some((0, 0));
    }
    if pattern.eq_ignore_ascii_case(host) {
        return Some((2, pattern.len()));
    }
    let suffix = pattern.strip_prefix("*.")?;
    host.to_ascii_lowercase()
        .strip_suffix(&suffix.to_ascii_lowercase())
        .is_some_and(|prefix| prefix.len() > 1 && prefix.ends_with('.'))
        .then_some((1, suffix.len()))
}

pub(super) fn host_of(origin: &str) -> &str {
    let authority = origin.split_once("://").map_or(origin, |(_, a)| a);
    if let Some(v6) = authority.strip_prefix('[') {
        return v6.split(']').next().unwrap_or_default();
    }
    authority.split(':').next().unwrap_or_default()
}

pub(super) fn pod_ready(pod: &DynamicObject) -> bool {
    pod.metadata.deletion_timestamp.is_none()
        && util::arr_at(pod, "/status/conditions")
            .iter()
            .any(|c| util::vstr(c, "/type") == "Ready" && util::vstr(c, "/status") == "True")
}

/// One hop in a traced traffic chain from entry to backend workload.
#[derive(Debug, Clone, PartialEq)]
pub struct RouteHop {
    pub kind: &'static str,
    pub namespace: String,
    pub name: String,
    pub detail: String,
    pub problem: Option<&'static str>,
}

impl RouteHop {
    fn object(kind: &'static str, object: &DynamicObject) -> Self {
        Self {
            kind,
            namespace: util::namespace(object).into(),
            name: util::name(object).into(),
            detail: String::new(),
            problem: None,
        }
    }
}

/// One possible path for a request.
#[derive(Debug, Clone, PartialEq)]
pub struct TrafficChain {
    pub target: super::stats::HttpTarget,
    pub hops: Vec<RouteHop>,
    pub ambiguous: bool,
}

fn entry_rules<'r, 'a>(rules: &'r [Rule<'a>], host: &str, request: &SmokeRequest) -> Vec<&'r Rule<'a>> {
    let mut candidates: Vec<_> = rules
        .iter()
        .filter(|r| r.kind != "Istio VS")
        .filter_map(|r| {
            let host = r.hosts.iter().filter_map(|pattern| host_score(pattern, host)).max()?;
            r.matches(request)
                .then(|| ((host, r.path.priority(), r.method.is_some()), r))
        })
        .collect();
    candidates.sort_by(|(score_a, _), (score_b, _)| score_b.cmp(score_a));
    let best = candidates
        .iter()
        .find(|(_, r)| !r.uncertain(request))
        .map(|(score, _)| *score);
    candidates
        .into_iter()
        .take_while(|(score, _)| best.is_none_or(|best| *score >= best))
        .map(|(_, r)| r)
        .collect()
}

impl Rule<'_> {
    fn matches(&self, request: &SmokeRequest) -> bool {
        self.path.matches(&request.path)
            && self
                .method
                .is_none_or(|m| request.method.is_empty() || m == request.method)
    }

    fn uncertain(&self, request: &SmokeRequest) -> bool {
        self.conditional || (self.method.is_some() && request.method.is_empty())
    }
}

fn service<'a>(cluster: &'a Cluster, namespace: &str, service: &str) -> Option<&'a DynamicObject> {
    cluster
        .services
        .iter()
        .find(|s| util::namespace(s) == namespace && util::name(s) == service)
        .map(Arc::as_ref)
}

fn gateways_for<'a>(cluster: &'a Cluster, entry: Option<&Rule<'_>>) -> Vec<&'a DynamicObject> {
    let service_selector = entry.and_then(|r| {
        let [backend] = r.backends.as_slice() else { return None };
        util::get(
            service(cluster, &backend.namespace, &backend.service)?,
            "/spec/selector",
        )?
        .as_object()
    });
    cluster
        .istio_gateways
        .iter()
        .map(Arc::as_ref)
        .filter(|gateway| {
            entry.is_none()
                || service_selector.is_some_and(|selector| {
                    util::get(gateway, "/spec/selector")
                        .and_then(Value::as_object)
                        .is_some_and(|required| {
                            !required.is_empty() && required.iter().all(|(key, value)| selector.get(key) == Some(value))
                        })
                })
        })
        .collect()
}

fn gateway_accepts(gateway: &DynamicObject, host: &str, vs: &DynamicObject) -> bool {
    let ns = util::namespace(vs);
    let gateway_ns = util::namespace(gateway);
    let exports = util::arr_at(vs, "/spec/exportTo");
    if !exports.is_empty()
        && !exports
            .iter()
            .filter_map(Value::as_str)
            .any(|allowed| allowed == "*" || allowed == gateway_ns || (allowed == "." && ns == gateway_ns))
    {
        return false;
    }
    util::arr_at(gateway, "/spec/servers").iter().any(|server| {
        let http = match util::vstr(server, "/port/protocol") {
            "HTTPS" => !matches!(util::vstr(server, "/tls/mode"), "PASSTHROUGH" | "AUTO_PASSTHROUGH"),
            "HTTP" | "HTTP2" | "GRPC" => true,
            _ => false,
        };
        http && util::varr(server, "/hosts")
            .iter()
            .filter_map(Value::as_str)
            .any(|pattern| {
                let (scope, pattern) = pattern.split_once('/').unwrap_or(("*", pattern));
                (scope == "*" || scope == ns || (scope == "." && ns == gateway_ns))
                    && host_score(pattern, host).is_some()
            })
    })
}

fn istio_rules<'r, 'a>(
    rules: &'r [Rule<'a>],
    gateway: &DynamicObject,
    host: &str,
    request: &SmokeRequest,
) -> Vec<&'r Rule<'a>> {
    let gateway_name = format!("{}/{}", util::namespace(gateway), util::name(gateway));
    let mut matched = Vec::new();
    let mut first_definite = BTreeSet::new();
    for rule in rules.iter().filter(|r| r.kind == "Istio VS") {
        let key = (util::namespace(rule.object), util::name(rule.object));
        if first_definite.contains(&key)
            || !rule.gateways.contains(&gateway_name)
            || !gateway_accepts(gateway, host, rule.object)
            || !rule.hosts.iter().any(|pattern| host_score(pattern, host).is_some())
            || !rule.matches(request)
        {
            continue;
        }
        matched.push(rule);
        if !rule.uncertain(request) {
            first_definite.insert(key);
        }
    }
    matched
}

fn template_matches(selector: &Value, workload: &DynamicObject) -> bool {
    let Some(selector) = selector.as_object().filter(|m| !m.is_empty()) else {
        return false;
    };
    let Some(labels) = util::get(workload, "/spec/template/metadata/labels").and_then(Value::as_object) else {
        return false;
    };
    selector.iter().all(|(key, value)| labels.get(key) == Some(value))
}

fn service_pods(cluster: &Cluster, namespace: &str, name: &str) -> (Vec<String>, usize, usize) {
    let Some(selector) = service(cluster, namespace, name)
        .and_then(|s| util::get(s, "/spec/selector"))
        .filter(|s| s.as_object().is_some_and(|m| !m.is_empty()))
    else {
        return (Vec::new(), 0, usize::MAX);
    };
    let backing: Vec<_> = cluster
        .pods
        .iter()
        .filter(|pod| util::namespace(pod) == namespace && util::selector_matches(selector, pod))
        .collect();
    let mut workloads: BTreeSet<_> = backing.iter().map(|p| workload_of(p)).collect();
    workloads.extend(
        cluster
            .workload_specs
            .iter()
            .filter(|w| util::namespace(w) == namespace && template_matches(selector, w))
            .map(|w| util::name(w).to_string()),
    );
    let ready = backing.iter().filter(|p| pod_ready(p)).count();
    (workloads.into_iter().collect(), ready, backing.len())
}

type TracedRoutes<'a> = (Vec<TrafficChain>, Vec<(Route, &'a DynamicObject)>, Vec<String>);

fn trace_routes<'a>(cluster: &'a Cluster, requests: &[SmokeRequest]) -> TracedRoutes<'a> {
    let all_rules = rules(cluster);
    let mut chains = Vec::new();
    let mut found = Vec::new();
    let mut missing = BTreeSet::new();
    let mut seen = BTreeSet::new();
    for request in requests {
        let host = host_of(&request.origin);
        let text = format!("{host}{}", request.path);
        if !seen.insert((&request.origin, &request.path, &request.method)) {
            continue;
        }
        let target = super::stats::HttpTarget {
            origin: request.origin.clone(),
            path: request.path.clone(),
            method: request.method.clone(),
        };
        let entries = entry_rules(&all_rules, host, request);
        let mut choices = Vec::new();
        for entry in entries
            .iter()
            .copied()
            .map(Some)
            .chain(entries.is_empty().then_some(None))
        {
            let prefix = entry.map(|e| RouteHop::object(e.kind, e.object));
            let mut istio = false;
            for gateway in gateways_for(cluster, entry) {
                for rule in istio_rules(&all_rules, gateway, host, request) {
                    let hops = prefix
                        .iter()
                        .cloned()
                        .chain([
                            RouteHop::object("Istio Gateway", gateway),
                            RouteHop::object(rule.kind, rule.object),
                        ])
                        .collect::<Vec<_>>();
                    choices.push((rule, entry.unwrap_or(rule).object, hops));
                    istio = true;
                }
            }
            if let Some(entry) = entry.filter(|_| !istio) {
                choices.push((entry, entry.object, prefix.into_iter().collect()));
            }
        }
        if choices.is_empty() {
            missing.insert(text);
            continue;
        }
        let ambiguous = choices.len() > 1 || choices.iter().all(|(r, _, _)| r.uncertain(request));
        for (rule, entry_object, mut hops) in choices {
            let via = hops
                .iter()
                .map(|h| format!("{} {}/{}", h.kind, h.namespace, h.name))
                .collect::<Vec<_>>()
                .join(" -> ");
            if rule.backends.is_empty() {
                hops.push(RouteHop {
                    kind: rule.response.unwrap_or("Unknown backend"),
                    namespace: String::new(),
                    name: rule.response.unwrap_or("Service unresolved").into(),
                    detail: String::new(),
                    problem: rule.response.is_none().then_some("Service unresolved"),
                });
                push_chain(&mut chains, &target, hops, ambiguous);
                continue;
            }
            for backend in &rule.backends {
                let (workloads, ready, pods) = service_pods(cluster, &backend.namespace, &backend.service);
                let mut hops = hops.clone();
                hops.push(RouteHop {
                    kind: "Service",
                    namespace: backend.namespace.clone(),
                    name: backend.service.clone(),
                    detail: backend.detail.clone(),
                    problem: if ready == 0
                        && pods != usize::MAX
                        && !cluster.unreadable.iter().any(|kind| kind == "Pods")
                    {
                        Some("No ready backend pods")
                    } else if service(cluster, &backend.namespace, &backend.service).is_none()
                        && !cluster.unreadable.iter().any(|kind| kind == "Services")
                    {
                        Some("Service missing")
                    } else {
                        None
                    },
                });
                if workloads.is_empty() {
                    push_chain(&mut chains, &target, hops, ambiguous);
                } else {
                    for workload in &workloads {
                        let (ready, total) = workload_pods(cluster, &backend.namespace, workload)
                            .fold((0, 0), |(r, n), pod| (r + usize::from(pod_ready(pod)), n + 1));
                        let mut hops = hops.clone();
                        hops.push(RouteHop {
                            kind: "Workload",
                            namespace: backend.namespace.clone(),
                            name: workload.clone(),
                            detail: format!("{ready}/{total} ready"),
                            problem: (ready == 0 && !cluster.unreadable.iter().any(|kind| kind == "Pods"))
                                .then_some("No ready pods"),
                        });
                        push_chain(&mut chains, &target, hops, ambiguous);
                    }
                }
                let route = Route {
                    request: text.clone(),
                    via: via.clone(),
                    namespace: backend.namespace.clone(),
                    service: backend.service.clone(),
                    workloads,
                    ready,
                    pods,
                    ambiguous,
                };
                if !found.iter().any(|(existing, _)| existing == &route) {
                    found.push((route, entry_object));
                }
            }
        }
    }
    (chains, found, missing.into_iter().collect())
}

fn push_chain(chains: &mut Vec<TrafficChain>, target: &super::stats::HttpTarget, hops: Vec<RouteHop>, ambiguous: bool) {
    let chain = TrafficChain {
        target: target.clone(),
        hops,
        ambiguous,
    };
    if !chains.contains(&chain) {
        chains.push(chain);
    }
}

fn workload_pods<'a>(
    cluster: &'a Cluster,
    namespace: &'a str,
    name: &'a str,
) -> impl Iterator<Item = &'a DynamicObject> {
    cluster
        .pods
        .iter()
        .map(Arc::as_ref)
        .filter(move |pod| util::namespace(pod) == namespace && workload_of(pod) == name)
}

/// A workload behind the script's target routes that should be watched during a load test.
#[derive(Debug, Clone, PartialEq)]
pub struct FocusWorkload {
    pub namespace: String,
    pub name: String,
    /// Route descriptions that reach this workload (e.g. `host/path -> Ingress ns/name -> Service svc`).
    pub routes: Vec<String>,
    pub ready: usize,
    pub pods: usize,
    pub cpu_request: String,
    pub cpu_limit: String,
    pub memory_request: String,
    pub memory_limit: String,
    pub has_cpu_request: bool,
    pub autoscaler: Option<String>,
    pub notes: Vec<&'static str>,
}

/// Traces `requests` through Ingress/HTTPRoute -> VirtualService -> Service -> Pods -> Workloads
/// and returns the focus workloads, the full traffic chains, the matched routes, and unmatched requests.
pub fn focus_workloads(
    cluster: &Cluster,
    requests: &[SmokeRequest],
) -> (Vec<FocusWorkload>, Vec<TrafficChain>, Vec<Route>, Vec<String>) {
    let (chains, found, missing) = trace_routes(cluster, requests);
    let mut by_workload: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
    for (r, _) in &found {
        let route_desc = format!("{} -> {} -> service {}/{}", r.request, r.via, r.namespace, r.service);
        for w in &r.workloads {
            let routes = by_workload.entry((r.namespace.clone(), w.clone())).or_default();
            if !routes.contains(&route_desc) {
                routes.push(route_desc.clone());
            }
        }
    }
    let mut out = Vec::new();
    for ((namespace, workload), route_list) in by_workload {
        let pods: Vec<_> = workload_pods(cluster, &namespace, &workload).collect();
        let ready = pods.iter().filter(|p| pod_ready(p)).count();
        let template = cluster
            .workload_specs
            .iter()
            .find(|w| util::namespace(w) == namespace && util::name(w) == workload)
            .and_then(|w| util::get(w, "/spec/template/spec"));
        let containers = template
            .and_then(|spec| spec.get("containers"))
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .or_else(|| pods.first().map(|pod| util::arr_at(pod, "/spec/containers")));
        let (cpu_request, cpu_limit, memory_request, memory_limit, has_cpu_request) = match containers {
            Some(containers) => (
                container_quantity(containers, "requests", "cpu"),
                container_quantity(containers, "limits", "cpu"),
                container_quantity(containers, "requests", "memory"),
                container_quantity(containers, "limits", "memory"),
                container_resource(containers, "requests", "cpu") > 0.0,
            ),
            None => (
                "unknown".into(),
                "unknown".into(),
                "unknown".into(),
                "unknown".into(),
                false,
            ),
        };
        let scaler = cluster
            .autoscalers
            .iter()
            .find(|h| util::namespace(h) == namespace && util::str_at(h, "/spec/scaleTargetRef/name") == workload);
        let mut notes = Vec::new();
        let autoscaler = match scaler {
            None => {
                notes.push("No autoscaler");
                None
            }
            Some(h) => {
                let min = util::i64_at(h, "/spec/minReplicas").unwrap_or(1);
                let current = util::i64_at(h, "/status/currentReplicas").unwrap_or_default();
                let max = util::i64_at(h, "/spec/maxReplicas").unwrap_or_default();
                if max > 0 && current >= max {
                    notes.push("Autoscaler at maximum");
                }
                Some(format!("min {min} · current {current} · max {max}"))
            }
        };
        if pods.len() == 1 && scaler.is_none() {
            notes.push("Single pod");
        }
        if containers.is_some() && !has_cpu_request {
            notes.push("No CPU request");
        }
        if ready == 0 {
            notes.push("No ready pods");
        }
        let pod_count = pods.len();
        out.push(FocusWorkload {
            namespace,
            name: workload,
            routes: route_list,
            ready,
            pods: pod_count,
            cpu_request,
            cpu_limit,
            memory_request,
            memory_limit,
            has_cpu_request,
            autoscaler,
            notes,
        });
    }
    let matched_routes = found.into_iter().map(|(r, _)| r).collect();
    (out, chains, matched_routes, missing)
}

/// Suggests workloads in `cluster` whose name or namespace matches tokens from `script_name` and
/// `requests` (hostnames and paths), used when no Ingress/VirtualService/HTTPRoute matched pods.
pub fn suggest_workloads(cluster: &Cluster, script_name: &str, requests: &[SmokeRequest]) -> Vec<FocusWorkload> {
    let mut name_tokens: BTreeSet<String> = BTreeSet::new();
    let stem = script_name
        .rsplit_once('.')
        .map_or(script_name, |(s, _)| s)
        .trim_start_matches(|c: char| c.is_ascii_digit() || c == '_' || c == '-')
        .to_ascii_lowercase();
    if stem.len() >= 3 {
        name_tokens.insert(stem.clone());
    }
    for part in stem.split(['_', '-', '.']) {
        if part.len() >= 3 {
            name_tokens.insert(part.to_string());
        }
    }
    for req in requests {
        let host = host_of(&req.origin).to_ascii_lowercase();
        for part in host.split(['.', '-']) {
            if part.len() >= 3 && !matches!(part, "com" | "net" | "org" | "www" | "api" | "svc" | "local") {
                name_tokens.insert(part.to_string());
            }
        }
        for seg in req.path.split('/') {
            let seg = seg.trim().to_ascii_lowercase();
            if seg.len() >= 3
                && !seg.starts_with(':')
                && !matches!(seg.as_str(), "api" | "v1" | "v2" | "static" | "images")
            {
                name_tokens.insert(seg);
            }
        }
    }
    if name_tokens.is_empty() {
        return Vec::new();
    }

    let mut by_workload: BTreeMap<(String, String), usize> = BTreeMap::new();
    for pod in &cluster.pods {
        let ns = util::namespace(pod).to_string();
        let wl = workload_of(pod);
        if ns.is_empty() || wl.is_empty() {
            continue;
        }
        let ns_lower = ns.to_ascii_lowercase();
        let wl_lower = wl.to_ascii_lowercase();
        let mut score = 0usize;
        for tok in &name_tokens {
            if wl_lower == *tok {
                score += 4;
            } else if wl_lower.contains(tok.as_str()) {
                score += 2;
            }
            if ns_lower.contains(tok.as_str()) {
                score += 1;
            }
        }
        // Require at least a workload name match so we don't list every pod in a matching namespace.
        let wl_matched = name_tokens.iter().any(|t| wl_lower.contains(t.as_str()));
        if wl_matched && score >= 2 {
            let entry = by_workload.entry((ns, wl)).or_insert(0);
            *entry = (*entry).max(score);
        }
    }

    let mut scored: Vec<((String, String), usize)> = by_workload.into_iter().collect();
    scored.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    scored.truncate(8);

    scored
        .into_iter()
        .map(|((namespace, workload), _)| {
            let pods: Vec<&Arc<DynamicObject>> = cluster
                .pods
                .iter()
                .filter(|p| util::namespace(p) == namespace && workload_of(p) == workload)
                .collect();
            let ready = pods.iter().filter(|p| pod_ready(p)).count();
            let (cpu_request, cpu_limit, memory_request, memory_limit, has_cpu_request) = match pods.first() {
                Some(pod) => (
                    quantity(pod, "requests", "cpu"),
                    quantity(pod, "limits", "cpu"),
                    quantity(pod, "requests", "memory"),
                    quantity(pod, "limits", "memory"),
                    util::pod_resource(pod, "requests", "cpu") > 0.0,
                ),
                None => ("none".into(), "none".into(), "none".into(), "none".into(), false),
            };
            let scaler = cluster
                .autoscalers
                .iter()
                .find(|h| util::namespace(h) == namespace && util::str_at(h, "/spec/scaleTargetRef/name") == workload);
            let autoscaler = scaler.map(|h| {
                let min = util::i64_at(h, "/spec/minReplicas").unwrap_or(1);
                let current = util::i64_at(h, "/status/currentReplicas").unwrap_or_default();
                let max = util::i64_at(h, "/spec/maxReplicas").unwrap_or_default();
                format!("min {min} · current {current} · max {max}")
            });
            FocusWorkload {
                namespace,
                name: workload,
                routes: vec!["Matched by script / endpoint name".to_string()],
                ready,
                pods: pods.len(),
                cpu_request,
                cpu_limit,
                memory_request,
                memory_limit,
                has_cpu_request,
                autoscaler,
                notes: Vec::new(),
            }
        })
        .collect()
}

/// What the cluster says about the requests the script targets.
pub fn cluster(cluster: &Cluster, inspect: Option<&Inspect>, smoke: Option<&Smoke>) -> (Vec<Finding>, Vec<Route>) {
    let g = Group::Cluster;
    let mut out = Vec::new();
    if cluster.context.to_ascii_lowercase().contains("prod") {
        out.push(finding(
            g,
            Level::Warn,
            format!("{} looks like a production cluster", cluster.context),
            "A load test can degrade what real users see. Make sure this run is agreed.",
        ));
    }
    if !cluster.unreadable.is_empty() {
        out.push(finding(
            g,
            Level::Info,
            format!("Couldn't read {}", cluster.unreadable.join(", ")),
            "The checks that need them were skipped.",
        ));
    }
    let Some(smoke) = smoke else {
        out.push(finding(
            g,
            Level::Pending,
            "Match URLs with routes, rate limits and pods",
            "Needs the URLs the script really requests. Run the trial iteration.",
        ));
        return (out, Vec::new());
    };
    if cluster.loading {
        out.push(finding(g, Level::Pending, "Reading the cluster…", ""));
        return (out, Vec::new());
    }
    let (chains, found, missing) = trace_routes(cluster, &smoke.requests);
    if !missing.is_empty() {
        out.push(
            finding(
                g,
                Level::Warn,
                format!("{} requested path(s) match no route in this cluster", missing.len()),
                "Check that the right cluster is selected. A gateway or load balancer outside the cluster can also explain this.",
            )
            .detail(missing.join("\n")),
        );
    }
    let table = found
        .iter()
        .map(|(r, _)| {
            let pods = if r.pods == usize::MAX {
                "no selector".to_string()
            } else {
                format!("{}/{} ready", r.ready, r.pods)
            };
            format!(
                "{}\n  -> {} -> service {}/{} -> {} ({pods})",
                r.request,
                r.via,
                r.namespace,
                r.service,
                if r.workloads.is_empty() {
                    "?".to_string()
                } else {
                    r.workloads.join(", ")
                }
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let dead: Vec<String> = found
        .iter()
        .filter(|(r, _)| !r.ambiguous && r.ready == 0 && r.pods != usize::MAX)
        .map(|(r, _)| format!("service {}/{} for {}", r.namespace, r.service, r.request))
        .collect();
    if !dead.is_empty() {
        out.push(
            finding(
                g,
                Level::Block,
                "A service behind these URLs has no ready pod",
                "Its requests fail.",
            )
            .detail(dead.join("\n")),
        );
    } else if !found.is_empty() && found.iter().all(|(r, _)| !r.ambiguous && r.ready > 0) {
        out.push(
            finding(
                g,
                Level::Ok,
                format!("{} path(s) lead to services with ready pods", found.len()),
                "",
            )
            .detail(table.clone()),
        );
    }

    if chains.iter().any(|chain| chain.ambiguous) {
        out.push(
            finding(
                g,
                Level::Warn,
                "Some target paths have more than one possible route",
                "The exact backend cannot be determined from the script and the cluster configuration.",
            )
            .detail(table),
        );
    }

    rate_limits(&mut out, &found, inspect.and_then(|i| estimated_rps(i, smoke)));
    workloads(&mut out, cluster, &found);

    let namespaces: BTreeSet<&str> = found.iter().map(|(r, _)| r.namespace.as_str()).collect();
    for quota in &cluster.quotas {
        if !namespaces.contains(util::namespace(quota)) {
            continue;
        }
        let used = util::get(quota, "/status/used").and_then(Value::as_object);
        let hard = util::get(quota, "/status/hard").and_then(Value::as_object);
        let full: Vec<String> = hard
            .into_iter()
            .flatten()
            .filter_map(|(resource, limit)| {
                let limit_text = limit.as_str()?;
                let used_text = used?.get(resource)?.as_str()?;
                let parse = if resource.contains("cpu") {
                    util::cpu_millis
                } else {
                    util::bytes
                };
                let limit = parse(limit_text);
                (limit > 0.0 && parse(used_text) / limit >= 0.9)
                    .then(|| format!("{resource}: {used_text} of {limit_text}"))
            })
            .collect();
        if !full.is_empty() {
            out.push(
                finding(
                    g,
                    Level::Warn,
                    format!(
                        "Resource quota {}/{} is nearly full",
                        util::namespace(quota),
                        util::name(quota)
                    ),
                    "Autoscaling may be refused new pods.",
                )
                .detail(full.join("\n")),
            );
        }
    }
    (out, found.into_iter().map(|(route, _)| route).collect())
}

fn rate_limits(out: &mut Vec<Finding>, found: &[(Route, &DynamicObject)], estimate: Option<f64>) {
    let mut seen = BTreeSet::new();
    for (route, object) in found {
        let Some(annotations) = object.metadata.annotations.as_ref() else {
            continue;
        };
        let key = format!("{}/{}", util::namespace(object), util::name(object));
        if !seen.insert(key) {
            continue;
        }
        let limit = |name: &str| {
            let full = format!("nginx.ingress.kubernetes.io/{name}");
            let value = annotations.get(&full)?.parse::<f64>().ok()?;
            Some((full, value))
        };
        let per_second = limit("limit-rps").or_else(|| limit("limit-rpm").map(|(n, v)| (n, v / 60.0)));
        let exempt = annotations.contains_key("nginx.ingress.kubernetes.io/limit-whitelist")
            || annotations.contains_key("nginx.ingress.kubernetes.io/limit-allowlist");
        if let Some((name, allowed)) = per_second {
            let over = estimate.is_some_and(|rps| rps > allowed);
            let level = match (over, exempt) {
                (true, false) => Level::Block,
                (true, true) => Level::Warn,
                (false, _) => Level::Info,
            };
            let title = match estimate {
                Some(rps) => format!(
                    "{} limits each client to {allowed:.0} req/s; the script may send about {rps:.0}",
                    route.via
                ),
                None => format!("{} limits each client to {allowed:.0} req/s", route.via),
            };
            let why = if exempt {
                "All load comes from one address. Check that this computer is on the exempt list."
            } else {
                "All load comes from one address, so requests over the limit are rejected."
            };
            out.push(finding(Group::Cluster, level, title, why).detail(format!(
                "{name}: \"{}\"\n\nEither exempt this computer's address for the test, or lower the load if the limit is part of what you test.",
                annotations[&name]
            )));
        }
        if let Some((name, connections)) = limit("limit-connections") {
            out.push(
                finding(
                    Group::Cluster,
                    Level::Warn,
                    format!("{} limits each client to {connections:.0} open connections", route.via),
                    "Virtual users beyond that are rejected.",
                )
                .detail(format!("{name}: \"{connections:.0}\"")),
            );
        }
    }
}

fn workloads(out: &mut Vec<Finding>, cluster: &Cluster, found: &[(Route, &DynamicObject)]) {
    let behind: BTreeSet<(&str, &str)> = found
        .iter()
        .flat_map(|(r, _)| r.workloads.iter().map(|w| (r.namespace.as_str(), w.as_str())))
        .collect();
    let mut lines: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for (namespace, workload) in behind {
        let pods: Vec<&Arc<DynamicObject>> = cluster
            .pods
            .iter()
            .filter(|p| util::namespace(p) == namespace && workload_of(p) == workload)
            .collect();
        let Some(pod) = pods.first() else { continue };
        let name = format!("{namespace}/{workload}");
        let shape = format!(
            "{name}: {} pod(s), CPU {} / {}, memory {} / {} (request / limit per pod)",
            pods.len(),
            quantity(pod, "requests", "cpu"),
            quantity(pod, "limits", "cpu"),
            quantity(pod, "requests", "memory"),
            quantity(pod, "limits", "memory"),
        );
        let scaler = cluster
            .autoscalers
            .iter()
            .find(|h| util::namespace(h) == namespace && util::str_at(h, "/spec/scaleTargetRef/name") == workload);
        match scaler {
            None => lines.entry("scaler").or_default().push(shape.clone()),
            Some(h) => {
                let current = util::i64_at(h, "/status/currentReplicas").unwrap_or_default();
                let max = util::i64_at(h, "/spec/maxReplicas").unwrap_or_default();
                if max > 0 && current >= max {
                    lines
                        .entry("maxed")
                        .or_default()
                        .push(format!("{name}: {current} of at most {max} replicas"));
                }
            }
        }
        if pods.len() == 1 && scaler.is_none() {
            lines.entry("single").or_default().push(shape.clone());
        }
        if util::pod_resource(pod, "requests", "cpu") == 0.0 {
            lines.entry("requests").or_default().push(shape);
        }
    }
    let mut add = |key: &str, level, title: &str, why: &str| {
        if let Some(list) = lines.get(key) {
            out.push(finding(Group::Cluster, level, title, why).detail(list.join("\n")));
        }
    };
    add(
        "requests",
        Level::Warn,
        "A workload has no CPU request",
        "Its share of a busy node is not guaranteed, and CPU autoscaling can't work.",
    );
    add(
        "single",
        Level::Warn,
        "A workload runs a single pod",
        "The result describes one pod, and a restart takes the service down.",
    );
    add(
        "maxed",
        Level::Warn,
        "An autoscaler is already at its maximum",
        "It can't add pods during the run.",
    );
    add(
        "scaler",
        Level::Info,
        "A workload has no autoscaler",
        "If it is the bottleneck it will not scale by itself.",
    );
}

fn quantity(pod: &DynamicObject, field: &str, resource: &str) -> String {
    container_quantity(util::arr_at(pod, "/spec/containers"), field, resource)
}

fn container_resource(containers: &[Value], field: &str, resource: &str) -> f64 {
    let parse = if resource == "cpu" {
        util::cpu_millis
    } else {
        util::bytes
    };
    let pointer = format!("/resources/{field}/{resource}");
    containers.iter().map(|c| parse(util::vstr(c, &pointer))).sum()
}

fn container_quantity(containers: &[Value], field: &str, resource: &str) -> String {
    let total = container_resource(containers, field, resource);
    match (total > 0.0, resource) {
        (false, _) => "none".into(),
        (true, "cpu") => util::fmt_cpu(total),
        (true, _) => util::fmt_bytes(total),
    }
}

/// Whether this computer can generate the load.
pub fn generator(inspect: &Inspect, open_files: Option<(u64, u64)>, cpus: usize, free_memory: u64) -> Vec<Finding> {
    let g = Group::Generator;
    let mut out = Vec::new();
    // Each VU holds a few connections; k6's guidance is to leave generous room.
    let needed = inspect.max_vus.saturating_mul(4).max(256);
    if let Some((_, given)) = open_files {
        if given < needed {
            out.push(finding(
                g,
                Level::Warn,
                format!("k6 may open at most {given} files, which may be too few for {} VUs", inspect.max_vus),
                "\"too many open files\" errors would be this computer's fault, not the system's. Raise the system limit.",
            ));
        } else {
            out.push(finding(
                g,
                Level::Ok,
                format!("k6 will run with room for {given} open files"),
                "",
            ));
        }
    }
    // k6 asks for roughly 1 to 5 MB per VU; the middle of that is a fair warning line.
    let memory = inspect.max_vus.saturating_mul(3 * 1024 * 1024);
    if free_memory > 0 && memory > free_memory {
        out.push(finding(
            g,
            Level::Warn,
            format!(
                "{} VUs may need about {}, and {} is free",
                inspect.max_vus,
                util::fmt_bytes(memory as f64),
                util::fmt_bytes(free_memory as f64)
            ),
            "A computer that swaps reports slow responses that the system did not cause.",
        ));
    } else {
        out.push(finding(
            g,
            Level::Ok,
            format!(
                "{cpus} CPU cores, {} of memory free",
                util::fmt_bytes(free_memory as f64)
            ),
            "",
        ));
    }
    out
}

/// Whether the report will have the cluster's figures.
pub fn data(workloads: &BTreeSet<WorkloadRef>, metrics: Option<bool>) -> Vec<Finding> {
    let g = Group::Data;
    let mut out = Vec::new();
    if workloads.is_empty() {
        out.push(finding(
            g,
            Level::Warn,
            "No workload is selected",
            "The report will have no workload CPU, memory, restarts or events. Choose the workloads under test.",
        ));
    } else {
        out.push(finding(
            g,
            Level::Ok,
            format!(
                "Watching {}",
                workloads.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ")
            ),
            "",
        ));
    }
    out.push(match metrics {
        Some(true) => finding(g, Level::Ok, "metrics-server is answering", ""),
        Some(false) => finding(
            g,
            Level::Warn,
            "metrics-server is not answering",
            "The report will have no CPU or memory figures.",
        ),
        None => finding(g, Level::Pending, "Asking metrics-server…", ""),
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::loadtest::k6::Scenario;
    use serde_json::json;

    fn object(value: Value) -> Arc<DynamicObject> {
        Arc::new(serde_json::from_value(value).unwrap())
    }

    fn inspect(vus: u64, thresholds: &[(&str, &str)]) -> Inspect {
        Inspect {
            scenarios: vec![Scenario {
                name: "default".into(),
                executor: "ramping-vus".into(),
                max_vus: vus,
                ..Default::default()
            }],
            thresholds: thresholds
                .iter()
                .map(|(m, e)| ((*m).to_string(), vec![(*e).to_string()]))
                .collect(),
            total_secs: 900.0,
            max_vus: vus,
            insecure_tls: false,
        }
    }

    fn titles(findings: &[Finding], level: Level) -> Vec<&str> {
        findings
            .iter()
            .filter(|f| f.level == level)
            .map(|f| f.title.as_str())
            .collect()
    }

    const RISKY: &str = r#"
import http from 'k6/http';
// const OLD_TOKEN = 'commented-out-secret';
const TOKEN = 'sk-live-0123456789';
export default function () {
  http.get(`${BASE}/api/cart/${__ITER}`, { headers: { Authorization: `Bearer ${TOKEN}` } });
  /* check( */
  http.post(`${BASE}/api/checkout`, '{}');
}
"#;

    const SOUND: &str = r#"
import http from 'k6/http';
import { check, sleep } from 'k6';
const TOKEN = __ENV.API_TOKEN;
export default function () {
  const res = http.get(`${__ENV.BASE_URL}/api/cart/${__ITER}`, { tags: { name: '/api/cart/:id' } });
  check(res, { ok: (r) => r.status === 200 });
  sleep(1);
}
"#;

    #[test]
    fn a_risky_script_is_flagged_without_showing_its_secret() {
        let findings = script(RISKY, &inspect(200, &[("http_req_duration", "p(95)<300")]), None);
        assert_eq!(
            titles(&findings, Level::Warn),
            [
                "A secret seems to be written into the script",
                "No threshold on errors",
                "No check() on any response",
                "No sleep() between iterations",
                "URLs with changing values have no name",
            ]
        );
        let all: String = findings.iter().map(|f| f.detail.as_str()).collect();
        assert!(!all.contains("0123456789"), "{all}");
        assert!(!all.contains("commented-out"), "comments are ignored: {all}");
        assert!(all.contains("line 4"), "{all}");
        assert!(writes_data(RISKY));
        assert!(!writes_data(SOUND));
    }

    #[test]
    fn a_sound_script_raises_no_warning() {
        let thresholds = [("http_req_duration", "p(95)<300"), ("http_req_failed", "rate<0.01")];
        let findings = script(SOUND, &inspect(10, &thresholds), None);
        assert!(titles(&findings, Level::Warn).is_empty(), "{findings:?}");
        assert!(titles(&findings, Level::Block).is_empty());
    }

    fn shop(limit: Option<&str>, ready: &str) -> Cluster {
        let mut annotations = json!({});
        if let Some(limit) = limit {
            annotations = json!({"nginx.ingress.kubernetes.io/limit-rps": limit});
        }
        Cluster {
            context: "uat".into(),
            ingresses: vec![object(json!({
                "apiVersion": "networking.k8s.io/v1", "kind": "Ingress",
                "metadata": {"name": "web", "namespace": "shop", "annotations": annotations},
                "spec": {"rules": [{"host": "*.example.com", "http": {"paths": [
                    {"path": "/api", "pathType": "Prefix", "backend": {"service": {"name": "cart"}}},
                    {"path": "/api/checkout", "pathType": "Prefix", "backend": {"service": {"name": "checkout"}}}
                ]}}]}
            }))],
            services: ["cart", "checkout"]
                .map(|n| {
                    object(json!({"apiVersion": "v1", "kind": "Service",
                    "metadata": {"name": n, "namespace": "shop"}, "spec": {"selector": {"app": n}}}))
                })
                .to_vec(),
            pods: ["cart", "checkout"]
                .map(|n| {
                    object(json!({"apiVersion": "v1", "kind": "Pod",
                    "metadata": {"name": format!("{n}-abc-1"), "namespace": "shop",
                        "labels": {"app": n, "pod-template-hash": "abc"},
                        "ownerReferences": [{"apiVersion": "apps/v1", "kind": "ReplicaSet", "name": format!("{n}-abc"), "uid": "u", "controller": true}]},
                    "spec": {"containers": [{"name": "c", "resources": {}}]},
                    "status": {"conditions": [{"type": "Ready", "status": ready}]}}))
                })
                .to_vec(),
            ..Default::default()
        }
    }

    fn trial() -> Smoke {
        let request = |path: &str| SmokeRequest {
            scenario: "default".into(),
            method: "GET".into(),
            origin: "https://shop.example.com:443".into(),
            path: path.into(),
            status: 200,
            ..Default::default()
        };
        Smoke {
            requests: vec![request("/api/cart/1"), request("/api/checkout"), request("/apix")],
            iterations: BTreeMap::from([("default".to_string(), (1.0, 3))]),
            ..Default::default()
        }
    }

    #[test]
    fn requests_follow_the_most_specific_route_to_their_pods() {
        let (findings, routes) = cluster(&shop(None, "True"), Some(&inspect(10, &[])), Some(&trial()));
        let paths: Vec<_> = routes
            .iter()
            .map(|r| (r.request.as_str(), r.service.as_str(), r.workloads.clone(), r.ready))
            .collect();
        assert_eq!(
            paths,
            [
                ("shop.example.com/api/cart/1", "cart", vec!["cart".to_string()], 1),
                (
                    "shop.example.com/api/checkout",
                    "checkout",
                    vec!["checkout".to_string()],
                    1
                ),
            ]
        );
        let warnings = titles(&findings, Level::Warn);
        assert!(
            warnings.iter().any(|t| t.starts_with("1 requested path")),
            "{warnings:?}"
        );
        assert!(warnings.contains(&"A workload has no CPU request"));
        assert!(warnings.contains(&"A workload runs a single pod"));
    }

    #[test]
    fn ingress_routing_does_not_change_when_the_longer_match_has_no_pods() {
        let mut cluster = shop(None, "True");
        cluster.pods.retain(|pod| util::name(pod).starts_with("cart"));
        let (_, _, routes, _) = focus_workloads(&cluster, &trial().requests);
        assert_eq!(routes[1].service, "checkout");
        assert_eq!(routes[1].ready, 0);
        assert!(routes[1].workloads.is_empty());
    }

    #[test]
    fn overlapping_istio_routes_show_both_workloads_including_scaled_to_zero() {
        let mut cluster = shop(None, "True");
        let gateway_selector = json!({"app": "proxy"});
        cluster.istio_gateways = vec![object(json!({
            "metadata": {"namespace": "infra", "name": "edge"},
            "spec": {"selector": gateway_selector, "servers": [{"hosts": ["shop.example.com"], "port": {"protocol": "HTTP"}}]}
        }))];
        cluster.ingresses = vec![object(json!({
            "metadata": {"namespace": "infra", "name": "public"},
            "spec": {"rules": [{"host": "shop.example.com", "http": {"paths": [{
                "path": "/*", "pathType": "ImplementationSpecific", "backend": {"service": {"name": "proxy"}}
            }]}}]}
        }))];
        cluster.services.push(object(json!({
            "metadata": {"namespace": "infra", "name": "proxy"},
            "spec": {"selector": gateway_selector}
        })));
        cluster.pods.retain(|pod| util::name(pod).starts_with("cart"));
        cluster.workload_specs.push(object(json!({
            "metadata": {"namespace": "shop", "name": "checkout-web"},
            "spec": {"replicas": 0, "template": {"metadata": {"labels": {"app": "checkout"}},
                "spec": {"containers": [{"resources": {"requests": {"cpu": "200m"}}}]}}}
        })));
        cluster.virtual_services = ["cart", "checkout", "unrelated"].map(|name| {
            object(json!({
                "metadata": {"namespace": "shop", "name": name},
                "spec": {"hosts": ["shop.example.com"],
                    "gateways": [if name == "unrelated" {"infra/other"} else {"infra/edge"}],
                    "http": [
                        {"match": [{"uri": {"prefix": "/"}}], "route": [{"destination": {"host": name}}]},
                        {"match": [{"uri": {"exact": "/api/checkout"}}], "route": [{"destination": {"host": "wrong"}}]}
                    ]}
            }))
        }).to_vec();
        let smoke = Smoke {
            requests: vec![trial().requests[1].clone()],
            ..Default::default()
        };
        let (focus, chains, routes, missing) = focus_workloads(&cluster, &smoke.requests);
        assert_eq!(
            routes.iter().map(|r| r.service.as_str()).collect::<Vec<_>>(),
            ["cart", "checkout"]
        );
        assert!(routes.iter().all(|r| r.ambiguous));
        assert!(missing.is_empty());
        assert_eq!(
            chains[1].hops.iter().map(|hop| hop.kind).collect::<Vec<_>>(),
            ["Ingress", "Istio Gateway", "Istio VS", "Service", "Workload"]
        );
        assert_eq!(focus[1].name, "checkout-web");
        assert_eq!(focus[1].pods, 0);
        assert_eq!(focus[1].cpu_request, "200m");
        let (findings, _) = super::cluster(&cluster, None, Some(&smoke));
        assert!(titles(&findings, Level::Block).is_empty());
        assert!(
            titles(&findings, Level::Warn)
                .iter()
                .any(|title| title.contains("possible route"))
        );
    }

    #[test]
    fn a_rate_limit_below_the_expected_load_blocks() {
        // 200 VUs, one second and three requests per iteration: about 600 req/s.
        let (findings, _) = cluster(&shop(Some("100"), "True"), Some(&inspect(200, &[])), Some(&trial()));
        let blocked = titles(&findings, Level::Block);
        assert_eq!(blocked.len(), 1, "{blocked:?}");
        assert!(
            blocked[0].contains("100 req/s") && blocked[0].contains("600"),
            "{blocked:?}"
        );
        let (findings, _) = cluster(&shop(Some("1000"), "True"), Some(&inspect(200, &[])), Some(&trial()));
        assert!(titles(&findings, Level::Block).is_empty());
    }

    #[test]
    fn a_service_without_ready_pods_blocks() {
        let (findings, _) = cluster(&shop(None, "False"), Some(&inspect(1, &[])), Some(&trial()));
        assert_eq!(
            titles(&findings, Level::Block),
            ["A service behind these URLs has no ready pod"]
        );
    }

    #[test]
    fn without_a_trial_the_routes_are_pending() {
        let (findings, routes) = cluster(&shop(None, "True"), None, None);
        assert_eq!(findings.iter().filter(|f| f.level == Level::Pending).count(), 1);
        assert!(routes.is_empty());
    }
}
