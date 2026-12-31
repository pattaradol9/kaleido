//! Turning k6's stream of samples into the figures a report shows, without keeping the samples:
//! a long run produces millions of them.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

/// The width of one point of a run's time series.
pub const BUCKET_SECS: i64 = 5;

/// How many different endpoints are listed before the rest are counted together.
const MAX_ENDPOINTS: usize = 100;

/// The endpoint that requests past [`MAX_ENDPOINTS`] are counted under.
pub const OTHER: &str = "(other endpoints)";

/// Each bucket of a [`Histogram`] is this much wider than the one before it, so a quantile is
/// within about half a percent of the true value.
const GROWTH: f64 = 1.01;
const SMALLEST: f64 = 0.001;

/// Durations in milliseconds, kept as counts per bucket.
#[derive(Debug, Clone, Default)]
pub struct Histogram {
    buckets: BTreeMap<u16, u64>,
    count: u64,
    sum: f64,
    min: f64,
    max: f64,
}

impl Histogram {
    pub fn add(&mut self, value: f64) {
        if !value.is_finite() || value < 0.0 {
            return;
        }
        let index = if value <= SMALLEST {
            0
        } else {
            ((value / SMALLEST).ln() / GROWTH.ln()).floor() as u16 + 1
        };
        *self.buckets.entry(index).or_default() += 1;
        if self.count == 0 {
            (self.min, self.max) = (value, value);
        } else {
            (self.min, self.max) = (self.min.min(value), self.max.max(value));
        }
        self.count += 1;
        self.sum += value;
    }

    pub fn mean(&self) -> Option<f64> {
        (self.count > 0).then_some(self.sum / self.count as f64)
    }

    /// The value that the share `q` (0 to 1) of the durations are at or below.
    pub fn quantile(&self, q: f64) -> Option<f64> {
        if self.count == 0 {
            return None;
        }
        let rank = ((self.count as f64 * q).ceil() as u64).clamp(1, self.count);
        let mut seen = 0;
        for (&index, &n) in &self.buckets {
            seen += n;
            if seen >= rank {
                let middle = if index == 0 {
                    SMALLEST
                } else {
                    SMALLEST * GROWTH.powf(f64::from(index) - 0.5)
                };
                return Some(middle.clamp(self.min, self.max));
            }
        }
        Some(self.max)
    }
}

/// One step of a run's time series. `t` is in seconds from the moment k6 started.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Point {
    pub t: f64,
    pub vus: f64,
    pub rps: f64,
    pub iterations_per_second: Option<f64>,
    pub p50: Option<f64>,
    pub p95: Option<f64>,
    pub p99: Option<f64>,
    /// Share of requests that failed, in percent.
    pub errors: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Endpoint {
    pub method: String,
    pub path: String,
    pub requests: u64,
    pub p50: f64,
    pub p95: f64,
    pub p99: f64,
    /// Share of requests that failed, in percent.
    pub errors: f64,
}

/// The HTTP target reported by k6, independently of the script's grouping tag.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct HttpTarget {
    pub origin: String,
    pub path: String,
    pub method: String,
}

impl HttpTarget {
    pub fn display(&self) -> String {
        let host = self
            .origin
            .split_once("://")
            .map_or(self.origin.as_str(), |(_, host)| host);
        format!("{host}{}", self.path)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Failure {
    Dns,
    Tcp,
    Tls,
    Timeout,
    Http(u16),
    Other,
}

impl Failure {
    fn from_tags(status: Option<u16>, code: Option<u16>, expected: &str) -> Option<Self> {
        match code {
            Some(1100..=1199) => return Some(Self::Dns),
            Some(1200..=1299) => return Some(Self::Tcp),
            Some(1300..=1399) => return Some(Self::Tls),
            Some(1050) => return Some(Self::Timeout),
            _ => {}
        }
        match (status, expected) {
            (Some(100..=599), "true") => None,
            (Some(code @ 100..=599), "false") | (Some(code @ 400..=599), _) => Some(Self::Http(code)),
            (_, "false") | (Some(0), _) => Some(Self::Other),
            (_, _) if code.is_some_and(|n| n > 0) => Some(Self::Other),
            _ => None,
        }
    }

    pub fn label(self) -> String {
        match self {
            Self::Dns => "DNS error".into(),
            Self::Tcp => "TCP error".into(),
            Self::Tls => "TLS error".into(),
            Self::Timeout => "Request timed out".into(),
            Self::Http(status) => format!("HTTP {status}"),
            Self::Other => "Request failed".into(),
        }
    }
}

/// Observations since the previous read of the k6 output. The optional target also covers omitted
/// URL tags and excess URL cardinality.
#[derive(Debug, Clone, Default)]
pub struct HttpActivity {
    pub requests: u64,
    pub responses: u64,
    pub failures: BTreeMap<Failure, u64>,
    pub protocol: Option<&'static str>,
}

impl HttpActivity {
    fn record(&mut self, n: u64, status: Option<u16>, code: Option<u16>, expected: &str, proto: &str) {
        self.requests += n;
        if let Some(failure) = Failure::from_tags(status, code, expected) {
            *self.failures.entry(failure).or_default() += n;
        } else if status.is_some_and(|n| (100..=599).contains(&n)) {
            self.responses += n;
        }
        let protocol = match proto {
            "HTTP/1.0" => Some("HTTP/1.0"),
            "HTTP/1.1" => Some("HTTP/1.1"),
            "HTTP/2" | "HTTP/2.0" => Some("HTTP/2"),
            "HTTP/3" | "HTTP/3.0" => Some("HTTP/3"),
            _ => None,
        };
        if let Some(protocol) = protocol {
            self.protocol = Some(match self.protocol {
                Some(previous) if previous != protocol => "Mixed HTTP",
                _ => protocol,
            });
        }
    }
}

pub type HttpBatch = BTreeMap<Option<HttpTarget>, HttpActivity>;

/// Where the average request spent its time, in milliseconds.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Phase {
    pub name: String,
    pub avg: f64,
}

/// The phases k6 measures, in the order they happen.
const PHASES: [(&str, &str); 6] = [
    ("http_req_blocked", "Blocked"),
    ("http_req_connecting", "Connecting"),
    ("http_req_tls_handshaking", "TLS handshake"),
    ("http_req_sending", "Sending"),
    ("http_req_waiting", "Waiting for the server"),
    ("http_req_receiving", "Receiving"),
];

#[derive(Default)]
struct Bucket {
    durations: Histogram,
    requests: u64,
    iterations: u64,
    outcomes: u64,
    failed: u64,
    vus: Option<f64>,
}

#[derive(Default)]
struct EndpointSum {
    durations: Histogram,
    requests: u64,
    outcomes: u64,
    failed: u64,
}

/// One line of `k6 run --out json`.
#[derive(Deserialize)]
struct Line {
    metric: String,
    #[serde(rename = "type")]
    kind: String,
    data: Data,
}

#[derive(Deserialize)]
struct Data {
    time: Option<String>,
    value: Option<f64>,
    tags: Option<BTreeMap<String, String>>,
}

/// The running figures of one k6 run.
#[derive(Default)]
pub struct Aggregator {
    /// Unix milliseconds of the moment times are counted from.
    origin: i64,
    first: Option<i64>,
    last: i64,
    /// When the latest request finished; samples such as VUs go on a little after it.
    last_sent: i64,
    last_iteration: i64,
    buckets: BTreeMap<i64, Bucket>,
    /// Keyed by `(method, origin, path)`. The origin stays in the key even while the report
    /// shows paths without one, so an endpoint's figures do not split in two when a request
    /// for a second target arrives part-way through the run.
    endpoints: BTreeMap<(String, String, String), EndpointSum>,
    pub durations: Histogram,
    phases: [(f64, u64); 6],
    pub requests: u64,
    pub iterations: u64,
    outcomes: u64,
    failed: u64,
    pub dropped: f64,
    pub max_vus: f64,
    pub checks_passed: u64,
    pub checks_failed: u64,
    /// `scheme://host[:port]` of every request.
    pub targets: BTreeSet<String>,
    http_activity: HttpBatch,
}

impl Aggregator {
    pub fn new(origin_ms: i64) -> Self {
        Self {
            origin: origin_ms,
            ..Default::default()
        }
    }

    /// Adds one line of k6's JSON output. Lines that are not samples are skipped.
    pub fn line(&mut self, line: &str) {
        let Ok(line) = serde_json::from_str::<Line>(line) else {
            return;
        };
        if line.kind != "Point" {
            return;
        }
        let (Some(time), Some(value)) = (line.data.time, line.data.value) else {
            return;
        };
        let Ok(at) = time.parse::<jiff::Timestamp>() else {
            return;
        };
        let at = at.as_millisecond();
        self.first = Some(self.first.map_or(at, |first| first.min(at)));
        self.last = self.last.max(at);
        let tags = line.data.tags.unwrap_or_default();
        let tag = |name: &str| tags.get(name).map_or("", String::as_str);
        let step = (at - self.origin).div_euclid(BUCKET_SECS * 1000);
        match line.metric.as_str() {
            "http_reqs" => {
                self.last_sent = self.last_sent.max(at);
                self.requests += value as u64;
                self.buckets.entry(step).or_default().requests += value as u64;
                self.endpoint(tag("method"), tag("name"), tag("url")).requests += value as u64;
                if value >= 1.0 {
                    let target = super::targets::url_parts(tag("url")).map(|(origin, path)| HttpTarget {
                        origin,
                        path,
                        method: tag("method").to_string(),
                    });
                    let key = target.filter(|key| {
                        self.http_activity.len() < MAX_ENDPOINTS || self.http_activity.contains_key(&Some(key.clone()))
                    });
                    self.http_activity.entry(key).or_default().record(
                        value as u64,
                        tag("status").parse().ok(),
                        tag("error_code").parse().ok(),
                        tag("expected_response"),
                        tag("proto"),
                    );
                }
                if let Some(target) = origin_of(tag("url")) {
                    self.targets.insert(target);
                }
            }
            "http_req_duration" => {
                self.durations.add(value);
                self.buckets.entry(step).or_default().durations.add(value);
                self.endpoint(tag("method"), tag("name"), tag("url"))
                    .durations
                    .add(value);
            }
            "http_req_failed" => {
                let failed = u64::from(value > 0.0);
                self.outcomes += 1;
                self.failed += failed;
                let bucket = self.buckets.entry(step).or_default();
                bucket.outcomes += 1;
                bucket.failed += failed;
                let endpoint = self.endpoint(tag("method"), tag("name"), tag("url"));
                endpoint.outcomes += 1;
                endpoint.failed += failed;
            }
            "vus" => {
                self.max_vus = self.max_vus.max(value);
                self.buckets.entry(step).or_default().vus = Some(value);
            }
            "iterations" => {
                self.last_iteration = self.last_iteration.max(at);
                self.iterations += value as u64;
                self.buckets.entry(step).or_default().iterations += value as u64;
            }
            "dropped_iterations" => self.dropped += value,
            "checks" => {
                if value > 0.0 {
                    self.checks_passed += 1;
                } else {
                    self.checks_failed += 1;
                }
            }
            other => {
                if let Some(index) = PHASES.iter().position(|(metric, _)| *metric == other) {
                    self.phases[index].0 += value;
                    self.phases[index].1 += 1;
                }
            }
        }
    }

    fn endpoint(&mut self, method: &str, name: &str, url: &str) -> &mut EndpointSum {
        let text = if name.is_empty() || name == url { url } else { name };
        let origin = split_url(text).map_or_else(String::new, |(origin, _)| origin);
        let mut key = (method.to_string(), origin, endpoint_path(name, url, false));
        if !self.endpoints.contains_key(&key) && self.endpoints.len() >= MAX_ENDPOINTS {
            key = (String::new(), String::new(), OTHER.to_string());
        }
        self.endpoints.entry(key).or_default()
    }

    pub fn take_http_activity(&mut self) -> HttpBatch {
        std::mem::take(&mut self.http_activity)
    }

    /// Seconds from the first sample to the last.
    pub fn span_secs(&self) -> f64 {
        self.first.map_or(0.0, |first| (self.last - first) as f64 / 1000.0)
    }

    pub fn error_percent(&self) -> f64 {
        percent(self.failed, self.outcomes)
    }

    /// The time series, with a point for every step between the first and last sample.
    pub fn points(&self) -> Vec<Point> {
        // k6 reports its VUs once more as it ends; a last step holding only that would draw the
        // load falling to nothing.
        let sent = self
            .buckets
            .iter()
            .rev()
            .find(|(_, b)| b.requests > 0 || b.iterations > 0)
            .map(|(&step, _)| step);
        let last = sent.or_else(|| self.buckets.keys().next_back().copied());
        let (Some(&from), Some(to)) = (self.buckets.keys().next(), last) else {
            return Vec::new();
        };
        let width = BUCKET_SECS * 1000;
        let first = self.first.unwrap_or(self.origin);
        let mut vus = 0.0;
        (from..=to)
            .map(|step| {
                let bucket = self.buckets.get(&step);
                vus = bucket.and_then(|b| b.vus).unwrap_or(vus);
                // The first and last steps are only partly covered by the run.
                let start = self.origin + step * width;
                let end = if self.last_sent > 0 {
                    self.last_sent.max(self.last_iteration)
                } else {
                    self.last
                };
                let covered = ((start + width).min(end) - start.max(first)).max(1000);
                let quantile = |q| bucket.and_then(|b| b.durations.quantile(q));
                Point {
                    t: (step * BUCKET_SECS) as f64,
                    vus,
                    rps: bucket.map_or(0.0, |b| b.requests as f64 * 1000.0 / covered as f64),
                    iterations_per_second: Some(bucket.map_or(0.0, |b| b.iterations as f64 * 1000.0 / covered as f64)),
                    p50: quantile(0.50),
                    p95: quantile(0.95),
                    p99: quantile(0.99),
                    errors: bucket.map_or(0.0, |b| percent(b.failed, b.outcomes)),
                }
            })
            .collect()
    }

    /// Every endpoint, the busiest first. Requests past the first target are listed with their
    /// host, so two systems serving the same path stay apart; one target keeps paths bare.
    pub fn endpoints(&self) -> Vec<Endpoint> {
        let with_host = self.targets.len() > 1;
        let mut list: Vec<Endpoint> = self
            .endpoints
            .iter()
            .map(|((method, origin, path), sum)| Endpoint {
                method: method.clone(),
                path: if with_host && !origin.is_empty() {
                    format!("{origin}{path}")
                } else {
                    path.clone()
                },
                requests: sum.requests,
                p50: sum.durations.quantile(0.50).unwrap_or_default(),
                p95: sum.durations.quantile(0.95).unwrap_or_default(),
                p99: sum.durations.quantile(0.99).unwrap_or_default(),
                errors: percent(sum.failed, sum.outcomes),
            })
            .collect();
        list.sort_by(|a, b| b.requests.cmp(&a.requests).then_with(|| a.path.cmp(&b.path)));
        list
    }

    pub fn phases(&self) -> Vec<Phase> {
        PHASES
            .iter()
            .zip(self.phases)
            .filter(|(_, (_, count))| *count > 0)
            .map(|((_, name), (sum, count))| Phase {
                name: (*name).to_string(),
                avg: sum / count as f64,
            })
            .collect()
    }
}

fn percent(part: u64, whole: u64) -> f64 {
    if whole == 0 {
        0.0
    } else {
        part as f64 * 100.0 / whole as f64
    }
}

/// A URL split into its origin (`scheme://host[:port]`, without any user name or password) and
/// its path (without the query or fragment).
pub fn split_url(url: &str) -> Option<(String, String)> {
    let (scheme, rest) = url.split_once("://")?;
    let rest = rest.split(['?', '#']).next().unwrap_or_default();
    let (authority, path) = match rest.find('/') {
        Some(at) => rest.split_at(at),
        None => (rest, "/"),
    };
    let host = authority.rsplit('@').next().unwrap_or_default();
    (!host.is_empty()).then(|| (format!("{scheme}://{host}"), path.to_string()))
}

fn origin_of(url: &str) -> Option<String> {
    split_url(url).map(|(origin, _)| origin)
}

/// What an endpoint is listed as. A `name` the script chose is kept; a bare URL loses its query,
/// and the parts of its path that look like identifiers become `:id`. Nothing in the result can
/// carry a query string, which is where tokens and personal data tend to be.
pub fn endpoint_path(name: &str, url: &str, with_host: bool) -> String {
    let text = if name.is_empty() { url } else { name };
    let chosen = !name.is_empty() && name != url;
    let (origin, path) = match split_url(text) {
        Some((origin, path)) => (Some(origin), path),
        None => (None, text.split(['?', '#']).next().unwrap_or_default().to_string()),
    };
    let path = if chosen {
        path
    } else {
        path.split('/')
            .map(|part| if is_identifier(part) { ":id" } else { part })
            .collect::<Vec<_>>()
            .join("/")
    };
    match origin {
        Some(origin) if with_host => format!("{origin}{path}"),
        _ => path,
    }
}

fn is_identifier(part: &str) -> bool {
    if part.is_empty() {
        return false;
    }
    let digits = part.chars().filter(char::is_ascii_digit).count();
    if digits == 0 {
        return false;
    }
    let number = digits == part.len();
    let uuid_or_hash = part.len() >= 16 && part.chars().all(|c| c.is_ascii_hexdigit() || c == '-');
    let mostly_digits = part.len() >= 3 && digits * 2 >= part.len();
    // `c-12-4` and `order_2024_991`: two or more separate runs of digits.
    let runs = part
        .split(|c: char| !c.is_ascii_digit())
        .filter(|run| !run.is_empty())
        .count();
    number || uuid_or_hash || mostly_digits || (runs >= 2 && part.contains(['-', '_']))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(metric: &str, ms: i64, value: f64, tags: &[(&str, &str)]) -> String {
        let time = jiff::Timestamp::from_millisecond(ms).unwrap().to_string();
        let tags: BTreeMap<_, _> = tags.iter().copied().collect();
        serde_json::json!({"metric": metric, "type": "Point", "data": {"time": time, "value": value, "tags": tags}})
            .to_string()
    }

    #[test]
    fn an_endpoint_keeps_its_figures_when_a_second_target_appears() {
        let mut agg = Aggregator::new(0);
        let sample = |url: &str| {
            format!(
                r#"{{"metric":"http_reqs","type":"Point","data":{{"time":"1970-01-01T00:00:00Z","value":1,"tags":{{"method":"GET","name":"{url}","url":"{url}"}}}}}}"#
            )
        };
        agg.line(&sample("https://a.test/x"));
        agg.line(&sample("https://b.test/y"));
        agg.line(&sample("https://a.test/x"));
        let endpoints = agg.endpoints();
        assert_eq!(endpoints.len(), 2, "{endpoints:?}");
        let a = endpoints.iter().find(|e| e.requests == 2).unwrap();
        assert_eq!(a.path, "https://a.test/x");
    }

    #[test]
    fn quantiles_are_close_to_the_true_values() {
        let mut h = Histogram::default();
        for v in 1..=1000 {
            h.add(f64::from(v));
        }
        for (q, want) in [(0.5, 500.0), (0.95, 950.0), (0.99, 990.0)] {
            let got = h.quantile(q).unwrap();
            assert!((got - want).abs() / want < 0.01, "p{q}: {got}");
        }
        assert_eq!(Histogram::default().quantile(0.5), None);
        let mut one = Histogram::default();
        one.add(42.0);
        assert_eq!(one.quantile(0.99), Some(42.0));
    }

    #[test]
    fn samples_become_series_endpoints_and_totals() {
        let start = 1_700_000_000_000;
        let mut agg = Aggregator::new(start);
        for i in 0..20 {
            let at = start + i * 500;
            let url = format!("https://shop.test/api/cart/{i}?token=abc");
            let tags = [("method", "GET"), ("name", url.as_str()), ("url", url.as_str())];
            agg.line(&sample("http_reqs", at, 1.0, &tags));
            agg.line(&sample("http_req_duration", at, 100.0, &tags));
            agg.line(&sample("http_req_failed", at, f64::from(u8::from(i < 5)), &tags));
            agg.line(&sample("http_req_waiting", at, 80.0, &tags));
        }
        agg.line(&sample("vus", start + 100, 3.0, &[]));
        agg.line(&sample("dropped_iterations", start + 100, 2.0, &[]));
        agg.line(r#"{"type":"Metric","data":{"name":"vus","type":"gauge"},"metric":"vus"}"#);
        agg.line("not json");
        // After the last request: no step of its own.
        agg.line(&sample("vus", start + 12_000, 0.0, &[]));

        assert_eq!(agg.requests, 20);
        assert_eq!(agg.error_percent(), 25.0);
        assert_eq!(agg.dropped, 2.0);
        assert_eq!(agg.targets.iter().collect::<Vec<_>>(), ["https://shop.test"]);
        let endpoints = agg.endpoints();
        assert_eq!(endpoints.len(), 1, "ids are grouped: {endpoints:?}");
        assert_eq!(endpoints[0].path, "/api/cart/:id");
        assert_eq!(endpoints[0].requests, 20);
        let points = agg.points();
        assert_eq!(points.len(), 2);
        assert_eq!((points[0].t, points[0].vus, points[1].vus), (0.0, 3.0, 3.0));
        assert!((points[0].rps - 2.0).abs() < 0.01, "{}", points[0].rps);
        // The second step is covered from 5 s to 9.5 s only.
        assert!((points[1].rps - 10.0 / 4.5).abs() < 0.01, "{}", points[1].rps);
        assert_eq!(
            agg.phases(),
            [Phase {
                name: "Waiting for the server".into(),
                avg: 80.0
            }]
        );
    }

    #[test]
    fn endpoint_names_never_carry_a_query_or_a_password() {
        let url = "https://user:pass@shop.test:8443/orders/9f8e7d6c-1111-2222-3333-444455556666?key=s3cret#x";
        assert_eq!(endpoint_path(url, url, false), "/orders/:id");
        assert_eq!(endpoint_path(url, url, true), "https://shop.test:8443/orders/:id");
        // A name the script chose is kept as written, minus any query.
        assert_eq!(endpoint_path("/api/v2/item/:sku?x=1", url, false), "/api/v2/item/:sku");
        assert_eq!(endpoint_path("checkout", url, false), "checkout");
    }

    #[test]
    fn version_and_word_segments_are_not_mistaken_for_ids() {
        for kept in ["v1", "v2", "oauth2", "api", "s3-bucket", "http2"] {
            assert!(!is_identifier(kept), "{kept}");
        }
        for id in ["7", "12345", "c-1-0", "a1b2c3d4e5f6a7b8", "usr_19_2024"] {
            assert!(is_identifier(id), "{id}");
        }
    }

    #[test]
    fn endpoints_past_the_limit_are_counted_together() {
        let mut agg = Aggregator::new(0);
        for i in 0..150 {
            let url = format!("http://a.test/page-{}", "x".repeat(i + 1));
            agg.line(&sample(
                "http_reqs",
                1000,
                1.0,
                &[("method", "GET"), ("url", url.as_str())],
            ));
        }
        let endpoints = agg.endpoints();
        assert_eq!(endpoints.len(), MAX_ENDPOINTS + 1);
        assert_eq!(endpoints[0].path, OTHER);
        assert_eq!(endpoints[0].requests, 50);
    }
}
