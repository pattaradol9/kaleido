//! Istio's own figures for the dashboard: istiod's metrics and the gateways' request counters, read
//! through the API server's pod proxy, so no Prometheus is needed in the cluster.
//!
//! Each pod is read on its own and its counters are turned into rates against its previous
//! reading, so a pod that restarts (its counters start again from zero) or one that is new does
//! not show up as a burst. Only the page asks for figures: polling stops a minute after it was
//! last on screen.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result};
use eframe::egui;
use futures::StreamExt;
use kube::api::DynamicObject;
use tokio::task::JoinHandle;

use super::conn::Connection;
use super::util;

/// How often istiod and the gateways are read.
pub const INTERVAL: Duration = Duration::from_secs(15);

/// Points kept for the graphs: half an hour at [`INTERVAL`].
pub const HISTORY: usize = 120;

/// Polling stops when the page has not been on screen for this long.
const IDLE: Duration = Duration::from_secs(60);

/// How long one pod may take to answer.
const TIMEOUT: Duration = Duration::from_secs(10);

/// How many pods are read at once.
const PARALLEL: usize = 6;

/// istiod's monitoring port, which serves `/metrics`.
const ISTIOD_PORT: u16 = 15014;

/// The Envoy stats port of every proxy, which serves `/stats/prometheus`.
const ENVOY_PORT: u16 = 15090;

/// Envoy's stat names (not the Prometheus ones) that a gateway is asked for. The request
/// histograms are left out on purpose: on a busy gateway they run to tens of megabytes.
const GATEWAY_FILTER: &str = "istio_requests_total|istio_tcp_sent_bytes_total|istio_tcp_received_bytes_total";

/// One line of the Prometheus text format.
#[derive(Debug, Clone, PartialEq)]
pub struct Sample {
    pub name: String,
    pub labels: Vec<(String, String)>,
    pub value: f64,
}

impl Sample {
    pub fn label(&self, key: &str) -> &str {
        self.labels
            .iter()
            .find(|(k, _)| k == key)
            .map_or("", |(_, v)| v.as_str())
    }
}

/// The samples of a Prometheus text exposition. Comments and lines that don't parse are skipped.
pub fn parse(text: &str) -> Vec<Sample> {
    parse_matching(text, |_| true)
}

/// Parses only series whose metric name satisfies `want`, skipping ignored lines without
/// allocating strings for their names or labels.
fn parse_matching(text: &str, want: impl Fn(&str) -> bool) -> Vec<Sample> {
    text.lines().filter_map(|line| parse_line(line, &want)).collect()
}

fn parse_line(line: &str, want: &impl Fn(&str) -> bool) -> Option<Sample> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let name_end = line.find(|c: char| c == '{' || c.is_whitespace())?;
    let name = &line[..name_end];
    if !want(name) {
        return None;
    }
    let mut rest = &line[name_end..];
    let mut labels = Vec::new();
    if let Some(after) = rest.strip_prefix('{') {
        let mut chars = after.char_indices().peekable();
        let end = loop {
            // Skip separators before a key.
            while let Some(&(_, c)) = chars.peek() {
                if c == ',' || c.is_whitespace() {
                    chars.next();
                } else {
                    break;
                }
            }
            let &(start, c) = chars.peek()?;
            if c == '}' {
                break start + 1;
            }
            let eq = after[start..].find('=')? + start;
            let key = after[start..eq].trim().to_string();
            while chars.peek().is_some_and(|&(i, _)| i <= eq) {
                chars.next();
            }
            if chars.next()?.1 != '"' {
                return None;
            }
            let mut value = String::new();
            loop {
                let (_, c) = chars.next()?;
                match c {
                    '"' => break,
                    '\\' => match chars.next()?.1 {
                        'n' => value.push('\n'),
                        other => value.push(other),
                    },
                    c => value.push(c),
                }
            }
            labels.push((key, value));
        };
        rest = &after[end..];
    }
    let value = rest.split_whitespace().next()?;
    let value = match value {
        "+Inf" => f64::INFINITY,
        "-Inf" => f64::NEG_INFINITY,
        v => v.parse().ok()?,
    };
    Some(Sample {
        name: name.to_string(),
        labels,
        value,
    })
}

/// What one pod said: counters (which only grow until the pod restarts) and gauges, under the
/// keys the dashboard reads.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Reading {
    pub counters: BTreeMap<String, f64>,
    pub gauges: BTreeMap<String, f64>,
}

impl Reading {
    fn count(&mut self, key: impl Into<String>, value: f64) {
        *self.counters.entry(key.into()).or_default() += value;
    }

    fn gauge(&mut self, key: impl Into<String>, value: f64) {
        *self.gauges.entry(key.into()).or_default() += value;
    }
}

/// Gauges whose key starts with this are combined across pods by their smallest value rather than
/// added up: a deadline or an uptime, not an amount.
pub const MIN: &str = "min.";

/// istiod's figures, from its `/metrics`.
pub fn istiod_reading(samples: &[Sample]) -> Reading {
    let mut r = Reading::default();
    for s in samples {
        let v = s.value;
        match s.name.as_str() {
            "pilot_xds" => {
                r.gauge("proxies", v);
                r.gauge(format!("proxies.version.{}", s.label("version")), v);
            }
            "pilot_xds_pushes" => {
                if s.label("type").ends_with("_senderr") {
                    r.count("push.errors", v);
                } else {
                    r.count("pushes", v);
                }
            }
            "pilot_total_xds_rejects" => r.count("rejects", v),
            "pilot_total_xds_internal_errors" => r.count("internal_errors", v),
            "pilot_xds_write_timeout" => r.count("write_timeouts", v),
            "pilot_proxy_convergence_time_count" => r.count("convergence.count", v),
            "pilot_proxy_convergence_time_sum" => r.count("convergence.sum", v),
            "pilot_proxy_convergence_time_bucket" => r.count(format!("convergence.le.{}", s.label("le")), v),
            "citadel_server_success_cert_issuance_count" => r.count("certs", v),
            "citadel_server_csr_count" => r.count("csrs", v),
            "sidecar_injection_requests_total" => r.count("injections", v),
            "sidecar_injection_failure_total" => r.count("injection.failures", v),
            "galley_validation_config_update_error" => r.count("validation.errors", v),
            "process_cpu_seconds_total" => r.count("cpu", v),
            "process_resident_memory_bytes" => r.gauge("memory", v),
            "pilot_services" => r.gauge("services", v),
            "pilot_virt_services" => r.gauge("virtual_services", v),
            "pilot_destrule_subsets" => r.gauge("subsets", v),
            "pilot_no_ip" => r.gauge("no_ip", v),
            "pilot_eds_no_instances" => r.gauge("eds_no_instances", v),
            "pilot_endpoint_not_ready" => r.gauge("endpoints_not_ready", v),
            "istiod_uptime_seconds" => r.gauge(format!("{MIN}uptime"), v),
            "citadel_server_root_cert_expiry_timestamp" => r.gauge(format!("{MIN}root_expiry"), v),
            name if name.starts_with("pilot_conflict_") || name == "pilot_vservice_dup_domain" => {
                r.gauge("conflicts", v)
            }
            _ => {}
        }
    }
    r
}

/// Whether a response code counts as a failure: a server error, or no response at all (`0`).
fn failed(code: &str) -> bool {
    code == "0" || code.starts_with('5')
}

/// A gateway's figures, from its Envoy `istio_requests_total` and TCP byte counters.
pub fn gateway_reading(samples: &[Sample]) -> Reading {
    let mut r = Reading::default();
    for s in samples {
        let v = s.value;
        match s.name.as_str() {
            "istio_requests_total" => {
                let code = s.label("response_code");
                let service = service_key(s);
                r.count("req", v);
                r.count(format!("svc.req.{service}"), v);
                r.count(format!("code.{code}"), v);
                if failed(code) {
                    r.count("req.failed", v);
                    r.count(format!("svc.failed.{service}"), v);
                } else if code.starts_with('4') {
                    r.count("req.4xx", v);
                    r.count(format!("svc.4xx.{service}"), v);
                }
                let flags = s.label("response_flags");
                if !flags.is_empty() && flags != "-" {
                    for flag in flags.split(',') {
                        r.count(format!("flag.{flag}"), v);
                    }
                }
            }
            "istio_tcp_sent_bytes_total" => r.count("tcp.sent", v),
            "istio_tcp_received_bytes_total" => r.count("tcp.received", v),
            _ => {}
        }
    }
    r
}

/// `name.namespace` of the service a request went to, or its host when it is not a known service.
fn service_key(s: &Sample) -> String {
    let (name, namespace) = (
        s.label("destination_service_name"),
        s.label("destination_service_namespace"),
    );
    if !name.is_empty() && name != "unknown" && !namespace.is_empty() && namespace != "unknown" {
        format!("{name}.{namespace}")
    } else {
        let host = s.label("destination_service");
        if host.is_empty() {
            "unknown".into()
        } else {
            host.to_string()
        }
    }
}

/// Splits a `svc.*` key into the service's name and namespace, as [`service_key`] built it.
pub fn split_service(key: &str) -> (&str, &str) {
    key.split_once('.').unwrap_or((key, ""))
}

/// Which pods are read, and what for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Role {
    Istiod,
    Gateway,
}

/// A pod to read: its role, namespace and name.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Target {
    pub role: Role,
    pub namespace: String,
    pub pod: String,
}

impl Target {
    pub fn key(&self) -> String {
        format!("{}/{}", self.namespace, self.pod)
    }

    fn path(&self) -> String {
        match self.role {
            Role::Istiod => format!(
                "/api/v1/namespaces/{}/pods/{}:{ISTIOD_PORT}/proxy/metrics",
                self.namespace, self.pod
            ),
            Role::Gateway => format!(
                "/api/v1/namespaces/{}/pods/{}:{ENVOY_PORT}/proxy/stats/prometheus?filter={}",
                self.namespace,
                self.pod,
                GATEWAY_FILTER.replace('|', "%7C")
            ),
        }
    }
}

/// Whether a pod is a running gateway: an `istio-proxy` container started as `proxy router`.
pub fn is_gateway(pod: &DynamicObject) -> bool {
    util::arr_at(pod, "/spec/containers").iter().any(|c| {
        c["name"] == "istio-proxy"
            && c["args"]
                .as_array()
                .is_some_and(|args| args.iter().any(|a| a == "router"))
    })
}

fn running(pod: &DynamicObject) -> bool {
    util::str_at(pod, "/status/phase") == "Running" && !util::str_at(pod, "/status/podIP").is_empty()
}

/// The istiod and gateway pods to read, from the live pod list.
pub fn targets(pods: &[Arc<DynamicObject>]) -> Vec<Target> {
    let mut out: Vec<Target> = pods
        .iter()
        .filter(|p| running(p))
        .filter_map(|p| {
            let role = if p
                .metadata
                .labels
                .as_ref()
                .and_then(|l| l.get("app"))
                .map(String::as_str)
                == Some("istiod")
            {
                Role::Istiod
            } else if is_gateway(p) {
                Role::Gateway
            } else {
                return None;
            };
            Some(Target {
                role,
                namespace: util::namespace(p).to_string(),
                pod: util::name(p).to_string(),
            })
        })
        .collect();
    out.sort();
    out
}

/// Every pod's reading from one round, and when the round was taken.
#[derive(Debug, Clone)]
pub struct Round {
    pub at: Instant,
    pub readings: BTreeMap<String, (Role, Reading)>,
}

/// Rates between two rounds: per second, added up over the pods that answered both times.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Point {
    pub rates: BTreeMap<String, f64>,
    /// Requests per second through each gateway pod, by `namespace/pod`.
    pub gateway_rates: BTreeMap<String, f64>,
}

impl Point {
    pub fn rate(&self, key: &str) -> f64 {
        self.rates.get(key).copied().unwrap_or(0.0)
    }
}

/// The rates from `prev` to `cur`. A counter that went down belongs to a pod that restarted, so
/// all of its new value is counted; a pod missing from `prev` is left out until its next round.
pub fn rates(prev: &Round, cur: &Round) -> Point {
    let dt = cur.at.saturating_duration_since(prev.at).as_secs_f64();
    let mut point = Point::default();
    if dt <= 0.0 {
        return point;
    }
    for (pod, (role, reading)) in &cur.readings {
        let Some((_, old)) = prev.readings.get(pod) else {
            continue;
        };
        for (key, &value) in &reading.counters {
            let before = old.counters.get(key).copied().unwrap_or(0.0);
            let delta = if value >= before { value - before } else { value };
            *point.rates.entry(key.clone()).or_default() += delta / dt;
        }
        if *role == Role::Gateway {
            let before = old.counters.get("req").copied().unwrap_or(0.0);
            let now = reading.counters.get("req").copied().unwrap_or(0.0);
            let delta = if now >= before { now - before } else { now };
            point.gateway_rates.insert(pod.clone(), delta / dt);
        }
    }
    point
}

/// The gauges of a round, added up over its pods, or the smallest value for [`MIN`] keys.
pub fn gauges(round: &Round) -> BTreeMap<String, f64> {
    let mut out: BTreeMap<String, f64> = BTreeMap::new();
    for (_, reading) in round.readings.values() {
        for (key, &value) in &reading.gauges {
            out.entry(key.clone())
                .and_modify(|v| {
                    if key.starts_with(MIN) {
                        *v = v.min(value)
                    } else {
                        *v += value
                    }
                })
                .or_insert(value);
        }
    }
    out
}

/// A quantile of a histogram given as `convergence.le.<bound>` rates, interpolated inside the
/// bucket it falls in, as Prometheus' `histogram_quantile` does. `None` with no observations.
pub fn quantile(point: &Point, prefix: &str, q: f64) -> Option<f64> {
    let mut buckets: Vec<(f64, f64)> = point
        .rates
        .iter()
        .filter_map(|(k, &v)| {
            let bound = k.strip_prefix(prefix)?;
            let le = if bound == "+Inf" {
                f64::INFINITY
            } else {
                bound.parse().ok()?
            };
            Some((le, v))
        })
        .collect();
    buckets.sort_by(|a, b| a.0.total_cmp(&b.0));
    let total = buckets.last()?.1;
    if total <= 0.0 {
        return None;
    }
    let rank = q * total;
    let (mut lower, mut below) = (0.0, 0.0);
    for (le, count) in buckets {
        if count >= rank {
            if le.is_infinite() {
                return Some(lower);
            }
            let within = count - below;
            let share = if within > 0.0 { (rank - below) / within } else { 1.0 };
            return Some(lower + (le - lower) * share);
        }
        lower = le;
        below = count;
    }
    Some(lower)
}

/// What the dashboard shows, kept by the polling task.
#[derive(Default)]
pub struct Figures {
    /// Rates between consecutive rounds, oldest first.
    pub history: VecDeque<Point>,
    /// The gauges of the latest round.
    pub gauges: BTreeMap<String, f64>,
    /// The pods read in the latest round, by role.
    pub istiod_pods: usize,
    pub gateway_pods: usize,
    /// Pods that could not be read in the latest round, with why.
    pub failures: Vec<(Target, String)>,
    /// Rounds finished so far; 0 until the first one is in.
    pub rounds: u64,
    pub updated: Option<jiff::Timestamp>,
    last: Option<Round>,
}

struct Shared {
    figures: Figures,
    seen: Instant,
}

/// Reads istiod and the gateways every [`INTERVAL`] while the dashboard is looked at.
pub struct Poller {
    shared: Arc<Mutex<Shared>>,
    task: Option<JoinHandle<()>>,
}

impl Default for Poller {
    fn default() -> Self {
        Self {
            shared: Arc::new(Mutex::new(Shared {
                figures: Figures::default(),
                seen: Instant::now(),
            })),
            task: None,
        }
    }
}

impl Drop for Poller {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

impl Poller {
    /// Marks the dashboard as on screen and starts polling when it is not running.
    pub fn ensure(&mut self, conn: &Arc<Connection>, ctx: &egui::Context) {
        self.shared.lock().unwrap().seen = Instant::now();
        if conn.is_offline() || self.task.as_ref().is_some_and(|t| !t.is_finished()) {
            return;
        }
        let shared = self.shared.clone();
        let conn = Arc::downgrade(conn);
        let ctx = ctx.clone();
        self.task = Some(tokio::spawn(poll(conn, shared, ctx)));
    }

    /// Reads the figures under the lock.
    pub fn with<R>(&self, read: impl FnOnce(&Figures) -> R) -> R {
        read(&self.shared.lock().unwrap().figures)
    }
}

async fn poll(conn: Weak<Connection>, shared: Arc<Mutex<Shared>>, ctx: egui::Context) {
    loop {
        if shared.lock().unwrap().seen.elapsed() > IDLE {
            return;
        }
        let Some(c) = conn.upgrade() else { return };
        let pods = c.store("Pod").map(|s| s.list()).unwrap_or_default();
        let client = c.client.clone();
        drop(c);
        let targets = targets(&pods);
        let results: Vec<(Target, Result<Reading>)> = futures::stream::iter(targets.clone())
            .map(|target| {
                let client = client.clone();
                async move {
                    let reading = read(&client, &target).await;
                    (target, reading)
                }
            })
            .buffer_unordered(PARALLEL)
            .collect()
            .await;
        let mut round = Round {
            at: Instant::now(),
            readings: BTreeMap::new(),
        };
        let mut failures = Vec::new();
        for (target, result) in results {
            match result {
                Ok(reading) => {
                    round.readings.insert(target.key(), (target.role, reading));
                }
                Err(err) => failures.push((target, format!("{err:#}"))),
            }
        }
        failures.sort_by(|a, b| a.0.cmp(&b.0));
        {
            let mut s = shared.lock().unwrap();
            let f = &mut s.figures;
            if let Some(prev) = &f.last {
                f.history.push_back(rates(prev, &round));
                while f.history.len() > HISTORY {
                    f.history.pop_front();
                }
            }
            f.gauges = gauges(&round);
            f.istiod_pods = targets.iter().filter(|t| t.role == Role::Istiod).count();
            f.gateway_pods = targets.iter().filter(|t| t.role == Role::Gateway).count();
            f.failures = failures;
            f.rounds += 1;
            f.updated = Some(jiff::Timestamp::now());
            f.last = Some(round);
        }
        ctx.request_repaint();
        tokio::time::sleep(INTERVAL).await;
    }
}

fn is_istiod_metric(name: &str) -> bool {
    matches!(
        name,
        "pilot_xds"
            | "pilot_xds_pushes"
            | "pilot_total_xds_rejects"
            | "pilot_total_xds_internal_errors"
            | "pilot_xds_write_timeout"
            | "pilot_proxy_convergence_time_count"
            | "pilot_proxy_convergence_time_sum"
            | "pilot_proxy_convergence_time_bucket"
            | "citadel_server_success_cert_issuance_count"
            | "citadel_server_csr_count"
            | "sidecar_injection_requests_total"
            | "sidecar_injection_failure_total"
            | "galley_validation_config_update_error"
            | "process_cpu_seconds_total"
            | "process_resident_memory_bytes"
            | "pilot_services"
            | "pilot_virt_services"
            | "pilot_destrule_subsets"
            | "pilot_no_ip"
            | "pilot_eds_no_instances"
            | "pilot_endpoint_not_ready"
            | "istiod_uptime_seconds"
            | "citadel_server_root_cert_expiry_timestamp"
            | "pilot_vservice_dup_domain"
    ) || name.starts_with("pilot_conflict_")
}

fn is_gateway_metric(name: &str) -> bool {
    matches!(
        name,
        "istio_requests_total" | "istio_tcp_sent_bytes_total" | "istio_tcp_received_bytes_total"
    )
}

async fn read(client: &kube::Client, target: &Target) -> Result<Reading> {
    let request = http::Request::get(target.path()).body(Vec::new())?;
    let text = tokio::time::timeout(TIMEOUT, client.request_text(request))
        .await
        .map_err(|_| anyhow::anyhow!("no answer in {} s", TIMEOUT.as_secs()))?
        .with_context(|| match target.role {
            Role::Istiod => format!("reading istiod's metrics on port {ISTIOD_PORT}"),
            Role::Gateway => format!("reading the gateway's stats on port {ENVOY_PORT}"),
        })?;
    Ok(match target.role {
        Role::Istiod => istiod_reading(&parse_matching(&text, is_istiod_metric)),
        Role::Gateway => gateway_reading(&parse_matching(&text, is_gateway_metric)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_names_labels_and_values() {
        let text = "# HELP pilot_xds Connected proxies\n\
                    # TYPE pilot_xds gauge\n\
                    pilot_xds{version=\"1.30.2\"} 12\n\
                    pilot_services 6\n\
                    citadel_server_root_cert_expiry_timestamp 2.110176661e+09\n\
                    x_bucket{le=\"+Inf\",a=\"q\\\"uote, here\"} 3 1700000000\n\
                    envoy_server_live{} 1\n";
        let samples = parse(text);
        assert_eq!(samples.len(), 5);
        assert_eq!(samples[0].name, "pilot_xds");
        assert_eq!(samples[0].label("version"), "1.30.2");
        assert_eq!(samples[0].value, 12.0);
        assert_eq!(samples[1].labels, vec![]);
        assert_eq!(samples[2].value, 2_110_176_661.0);
        assert_eq!(samples[3].label("le"), "+Inf");
        assert_eq!(samples[3].label("a"), "q\"uote, here");
        assert_eq!(samples[3].value, 3.0);
        assert_eq!(samples[4].name, "envoy_server_live");
    }

    fn request(service: &str, namespace: &str, code: &str, flags: &str, value: f64) -> String {
        format!(
            "istio_requests_total{{reporter=\"source\",destination_service=\"{service}.{namespace}.svc.cluster.local\",\
             destination_service_name=\"{service}\",destination_service_namespace=\"{namespace}\",\
             response_code=\"{code}\",response_flags=\"{flags}\"}} {value}\n"
        )
    }

    #[test]
    fn a_gateway_reading_counts_requests_failures_and_flags_by_service() {
        let text = [
            request("web", "shop", "200", "-", 90.0),
            request("web", "shop", "503", "UH", 6.0),
            request("api", "shop", "404", "NR", 3.0),
            request("api", "shop", "0", "DC", 1.0),
        ]
        .concat();
        let r = gateway_reading(&parse(&text));
        assert_eq!(r.counters["req"], 100.0);
        assert_eq!(r.counters["req.failed"], 7.0);
        assert_eq!(r.counters["req.4xx"], 3.0);
        assert_eq!(r.counters["svc.req.web.shop"], 96.0);
        assert_eq!(r.counters["svc.failed.web.shop"], 6.0);
        assert_eq!(r.counters["svc.failed.api.shop"], 1.0);
        assert_eq!(r.counters["flag.UH"], 6.0);
        assert_eq!(r.counters["code.503"], 6.0);
        assert!(!r.counters.contains_key("flag.-"));
        assert_eq!(split_service("web.shop"), ("web", "shop"));
    }

    #[test]
    fn istiod_pushes_and_send_errors_are_kept_apart() {
        let text = "pilot_xds_pushes{type=\"cds\"} 10\n\
                    pilot_xds_pushes{type=\"eds\"} 30\n\
                    pilot_xds_pushes{type=\"eds_senderr\"} 2\n\
                    pilot_xds{version=\"1.30.2\"} 4\n\
                    pilot_conflict_inbound_listener 1\n\
                    istiod_uptime_seconds 100\n";
        let r = istiod_reading(&parse(text));
        assert_eq!(r.counters["pushes"], 40.0);
        assert_eq!(r.counters["push.errors"], 2.0);
        assert_eq!(r.gauges["proxies"], 4.0);
        assert_eq!(r.gauges["proxies.version.1.30.2"], 4.0);
        assert_eq!(r.gauges["conflicts"], 1.0);
        assert_eq!(r.gauges["min.uptime"], 100.0);
    }

    type PodCounters<'a> = (&'a str, Role, &'a [(&'a str, f64)]);

    fn round(at: Instant, pods: &[PodCounters]) -> Round {
        Round {
            at,
            readings: pods
                .iter()
                .map(|(pod, role, counters)| {
                    let mut r = Reading::default();
                    for (k, v) in *counters {
                        r.count(*k, *v);
                    }
                    r.gauge(format!("{MIN}uptime"), 10.0);
                    r.gauge("proxies", 2.0);
                    (pod.to_string(), (*role, r))
                })
                .collect(),
        }
    }

    #[test]
    fn rates_survive_restarts_and_skip_new_pods() {
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_secs(10);
        let prev = round(
            t0,
            &[
                ("a", Role::Gateway, &[("req", 100.0)]),
                ("b", Role::Gateway, &[("req", 500.0)]),
            ],
        );
        let cur = round(
            t1,
            &[
                ("a", Role::Gateway, &[("req", 150.0)]),
                // Restarted: the counter began again.
                ("b", Role::Gateway, &[("req", 20.0)]),
                // New: nothing to compare with yet.
                ("c", Role::Gateway, &[("req", 9000.0)]),
            ],
        );
        let p = rates(&prev, &cur);
        assert_eq!(p.rate("req"), 5.0 + 2.0);
        assert_eq!(p.gateway_rates["a"], 5.0);
        assert!(!p.gateway_rates.contains_key("c"));
        let g = gauges(&cur);
        assert_eq!(g["proxies"], 6.0);
        assert_eq!(g["min.uptime"], 10.0);
    }

    #[test]
    fn quantiles_interpolate_within_a_bucket() {
        let mut p = Point::default();
        for (le, v) in [("0.1", 50.0), ("0.5", 90.0), ("1", 100.0), ("+Inf", 100.0)] {
            p.rates.insert(format!("convergence.le.{le}"), v);
        }
        assert_eq!(quantile(&p, "convergence.le.", 0.5), Some(0.1));
        let p90 = quantile(&p, "convergence.le.", 0.9).unwrap();
        assert!((p90 - 0.5).abs() < 1e-9);
        let p95 = quantile(&p, "convergence.le.", 0.95).unwrap();
        assert!((p95 - 0.75).abs() < 1e-9);
        assert_eq!(quantile(&Point::default(), "convergence.le.", 0.5), None);
    }
}
