//! The checks made before a load test: what in the script, the cluster or this computer would
//! spoil the result. Every rule is fixed, so the same input always gives the same findings, and
//! each says what it saw. Nothing here changes the script or the cluster.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, LazyLock};

use kube::api::DynamicObject;
use regex::Regex;
use serde_json::Value;

use super::k6::{Inspect, Smoke, SmokeRequest};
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
}

/// A rule of a route object: which hosts and paths it sends to which service.
struct Rule<'a> {
    object: &'a DynamicObject,
    kind: &'static str,
    /// Empty means any host.
    host: String,
    path: String,
    exact: bool,
    namespace: String,
    service: String,
}

fn rules(cluster: &Cluster) -> Vec<Rule<'_>> {
    let mut rules = Vec::new();
    for object in &cluster.ingresses {
        let ns = util::namespace(object).to_string();
        let mut add = |host: &str, path: &str, exact: bool, backend: &Value| {
            let service = util::vstr(backend, "/service/name");
            if !service.is_empty() {
                rules.push(Rule {
                    object,
                    kind: "Ingress",
                    host: host.to_string(),
                    path: path.to_string(),
                    exact,
                    namespace: ns.clone(),
                    service: service.to_string(),
                });
            }
        };
        for rule in util::arr_at(object, "/spec/rules") {
            for path in util::varr(rule, "/http/paths") {
                // A regular expression is matched by the plain text before it.
                let text = util::vstr(path, "/path");
                let plain = text.split(['(', '[', '*', '$']).next().unwrap_or_default();
                add(
                    util::vstr(rule, "/host"),
                    plain,
                    util::vstr(path, "/pathType") == "Exact",
                    &path["backend"],
                );
            }
        }
        if let Some(backend) = util::get(object, "/spec/defaultBackend") {
            add("", "", false, backend);
        }
    }
    for object in &cluster.virtual_services {
        let ns = util::namespace(object);
        let hosts = util::arr_at(object, "/spec/hosts");
        for http in util::arr_at(object, "/spec/http") {
            let Some(destination) = util::varr(http, "/route")
                .first()
                .map(|r| util::vstr(r, "/destination/host"))
            else {
                continue;
            };
            let mut parts = destination.split('.');
            let service = parts.next().unwrap_or_default();
            let namespace = parts.next().unwrap_or(ns);
            let matches = util::varr(http, "/match");
            let paths: Vec<(String, bool)> = if matches.is_empty() {
                vec![(String::new(), false)]
            } else {
                matches
                    .iter()
                    .map(|m| {
                        let exact = util::vstr(m, "/uri/exact");
                        if exact.is_empty() {
                            (util::vstr(m, "/uri/prefix").to_string(), false)
                        } else {
                            (exact.to_string(), true)
                        }
                    })
                    .collect()
            };
            for host in hosts.iter().filter_map(Value::as_str) {
                for (path, exact) in &paths {
                    rules.push(Rule {
                        object,
                        kind: "VirtualService",
                        host: host.to_string(),
                        path: path.clone(),
                        exact: *exact,
                        namespace: namespace.to_string(),
                        service: service.to_string(),
                    });
                }
            }
        }
    }
    for object in &cluster.http_routes {
        let ns = util::namespace(object);
        let mut hosts: Vec<&str> = util::arr_at(object, "/spec/hostnames")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        if hosts.is_empty() {
            hosts.push("");
        }
        for rule in util::arr_at(object, "/spec/rules") {
            let Some(backend) = util::varr(rule, "/backendRefs").first() else {
                continue;
            };
            let namespace = Some(util::vstr(backend, "/namespace"))
                .filter(|n| !n.is_empty())
                .unwrap_or(ns);
            let matches = util::varr(rule, "/matches");
            let paths: Vec<(String, bool)> = if matches.is_empty() {
                vec![(String::new(), false)]
            } else {
                matches
                    .iter()
                    .map(|m| {
                        (
                            util::vstr(m, "/path/value").to_string(),
                            util::vstr(m, "/path/type") == "Exact",
                        )
                    })
                    .collect()
            };
            for host in &hosts {
                for (path, exact) in &paths {
                    rules.push(Rule {
                        object,
                        kind: "HTTPRoute",
                        host: (*host).to_string(),
                        path: path.clone(),
                        exact: *exact,
                        namespace: namespace.to_string(),
                        service: util::vstr(backend, "/name").to_string(),
                    });
                }
            }
        }
    }
    rules
}

/// How well `pattern` covers `host`: higher is more specific, `None` not at all.
fn host_score(pattern: &str, host: &str) -> Option<usize> {
    if pattern.is_empty() || pattern == "*" {
        return Some(0);
    }
    if pattern.eq_ignore_ascii_case(host) {
        return Some(2);
    }
    let suffix = pattern.strip_prefix('*')?;
    host.to_ascii_lowercase()
        .ends_with(&suffix.to_ascii_lowercase())
        .then_some(1)
}

fn path_matches(rule: &Rule, path: &str) -> bool {
    if rule.exact {
        return rule.path == path;
    }
    let prefix = rule.path.trim_end_matches('/');
    path.starts_with(prefix)
        && (path.len() == prefix.len() || path[prefix.len()..].starts_with('/') || rule.path.is_empty())
}

/// The host of an origin, without the port.
fn host_of(origin: &str) -> &str {
    let authority = origin.split_once("://").map_or(origin, |(_, a)| a);
    if let Some(v6) = authority.strip_prefix('[') {
        return v6.split(']').next().unwrap_or_default();
    }
    authority.split(':').next().unwrap_or_default()
}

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

fn pod_ready(pod: &DynamicObject) -> bool {
    util::arr_at(pod, "/status/conditions")
        .iter()
        .any(|c| util::vstr(c, "/type") == "Ready" && util::vstr(c, "/status") == "True")
}

/// The route of each distinct requested path, and the requests no route object covers.
fn routes<'a>(cluster: &'a Cluster, requests: &[SmokeRequest]) -> (Vec<(Route, &'a DynamicObject)>, Vec<String>) {
    let rules = rules(cluster);
    let mut found = Vec::new();
    let mut missing = Vec::new();
    let mut seen = BTreeSet::new();
    for request in requests {
        let host = host_of(&request.origin);
        let text = format!("{host}{}", request.path);
        if !seen.insert(text.clone()) {
            continue;
        }
        let best = rules
            .iter()
            .filter(|r| path_matches(r, &request.path))
            .filter_map(|r| Some(((host_score(&r.host, host)?, r.exact, r.path.len()), r)))
            // Of equally specific rules, the first listed wins.
            .rev()
            .max_by_key(|(score, _)| *score);
        let Some((_, rule)) = best else {
            missing.push(text);
            continue;
        };
        let selector = cluster
            .services
            .iter()
            .find(|s| util::namespace(s) == rule.namespace && util::name(s) == rule.service)
            .and_then(|s| util::get(s, "/spec/selector"));
        let backing: Vec<&Arc<DynamicObject>> = cluster
            .pods
            .iter()
            .filter(|pod| util::namespace(pod) == rule.namespace)
            .filter(|pod| selector.is_some_and(|s| util::selector_matches(s, pod)))
            .collect();
        let workloads: BTreeSet<String> = backing.iter().map(|p| workload_of(p)).collect();
        found.push((
            Route {
                request: text,
                via: format!(
                    "{} {}/{}",
                    rule.kind,
                    util::namespace(rule.object),
                    util::name(rule.object)
                ),
                namespace: rule.namespace.clone(),
                service: rule.service.clone(),
                workloads: workloads.into_iter().collect(),
                ready: backing.iter().filter(|p| pod_ready(p)).count(),
                // A service without a selector is fed by something these checks can't follow.
                pods: if selector.is_some() { backing.len() } else { usize::MAX },
            },
            rule.object,
        ));
    }
    (found, missing)
}

/// What the cluster says about the requests the trial made.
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
    let (found, missing) = routes(cluster, &smoke.requests);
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
        .filter(|(r, _)| r.ready == 0 && r.pods != usize::MAX)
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
    } else if !found.is_empty() {
        out.push(
            finding(
                g,
                Level::Ok,
                format!("{} path(s) lead to services with ready pods", found.len()),
                "",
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
    let total = util::pod_resource(pod, field, resource);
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
pub fn data(namespaces: &BTreeSet<String>, metrics: Option<bool>) -> Vec<Finding> {
    let g = Group::Data;
    let mut out = Vec::new();
    if namespaces.is_empty() {
        out.push(finding(
            g,
            Level::Warn,
            "No namespace is watched",
            "The report will have no workload CPU, memory, restarts or events. Choose the namespaces under test.",
        ));
    } else {
        out.push(finding(
            g,
            Level::Ok,
            format!("Watching {}", namespaces.iter().cloned().collect::<Vec<_>>().join(", ")),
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
