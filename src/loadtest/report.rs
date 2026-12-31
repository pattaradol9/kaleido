//! The report of one run: built from k6's figures and the recording, kept on disk so it can be
//! opened again, and written out as a self-contained HTML file on request.
//!
//! A report holds no request or response body, header, query string or variable value.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::record::{Event, GeneratorSample, Node, Recording, Workload, WorkloadRef};
use super::stats::{Aggregator, Endpoint, Phase, Point};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Passed,
    Failed,
    /// The script sets no threshold, so there is nothing to pass.
    #[default]
    NoThresholds,
    /// Stopped by the person before the script ended.
    Stopped,
    /// k6 ended with an error.
    Error,
}

impl Verdict {
    pub fn label(self) -> &'static str {
        match self {
            Verdict::Passed => "Passed",
            Verdict::Failed => "Failed",
            Verdict::NoThresholds => "No thresholds",
            Verdict::Stopped => "Stopped early",
            Verdict::Error => "k6 error",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Totals {
    pub requests: u64,
    pub rps: f64,
    pub iterations: Option<u64>,
    pub iterations_per_second: Option<f64>,
    pub p50: Option<f64>,
    pub p95: Option<f64>,
    pub p99: Option<f64>,
    /// Share of requests that failed, in percent.
    pub errors: f64,
    pub max_vus: u64,
    /// Iterations k6 could not start in time.
    pub dropped: u64,
    pub checks_passed: u64,
    pub checks_failed: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Threshold {
    pub metric: String,
    pub expression: String,
    /// The measured value as words, such as `362 ms` or `0.20 %`.
    pub actual: String,
    pub passed: bool,
}

/// The load the system took before p95 first stayed over its threshold.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Knee {
    pub limit_ms: f64,
    pub t: f64,
    pub vus: f64,
    /// The highest requests per second reached while still within the limit.
    pub rps_within: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Report {
    pub id: String,
    pub cluster_id: String,
    pub context: String,
    /// The script's file name.
    pub script: String,
    /// The version of Kaleido's copy that ran.
    pub script_version: u32,
    /// Unix milliseconds at which k6 started; every `t` in the report counts from it.
    pub started_ms: i64,
    /// How long k6 ran, in seconds.
    pub duration_secs: f64,
    pub k6_version: String,
    pub targets: Vec<String>,
    pub namespaces: Vec<String>,
    /// None identifies reports saved before individual workload selection.
    pub selected_workloads: Option<Vec<WorkloadRef>>,
    pub verdict: Verdict,
    /// Why, when k6 ended with an error.
    pub message: String,
    pub tester: String,
    pub notes: String,
    pub totals: Totals,
    pub thresholds: Vec<Threshold>,
    pub knee: Option<Knee>,
    pub bucket_secs: i64,
    pub points: Vec<Point>,
    pub phases: Vec<Phase>,
    pub endpoints: Vec<Endpoint>,
    pub workloads: Vec<Workload>,
    pub nodes: Vec<Node>,
    pub generator: Vec<GeneratorSample>,
    pub events: Vec<Event>,
    /// What the report is missing.
    pub warnings: Vec<String>,
}

/// How k6 ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ending {
    /// With this exit code.
    Exit(i32),
    /// Stopped by the person.
    Stopped,
}

/// Fills in everything that comes from k6: the samples in `figures` and the `--summary-export`
/// JSON, which holds the exact totals and which thresholds were crossed.
pub fn from_k6(report: &mut Report, figures: &Aggregator, summary: Option<&Value>, ending: Ending) {
    let metric = |name: &str, key: &str| summary?.get("metrics")?.get(name)?.get(key)?.as_f64();
    let h = &figures.durations;
    report.duration_secs = report.duration_secs.max(figures.span_secs());
    let requests = metric("http_reqs", "count").map_or(figures.requests, |n| n as u64);
    let iterations = metric("iterations", "count").map_or(figures.iterations, |n| n as u64);
    report.totals = Totals {
        requests,
        iterations: Some(iterations),
        iterations_per_second: metric("iterations", "rate")
            .or_else(|| (report.duration_secs > 0.0).then_some(iterations as f64 / report.duration_secs)),
        rps: metric("http_reqs", "rate").unwrap_or_else(|| requests as f64 / figures.span_secs().max(1.0)),
        p50: metric("http_req_duration", "med").or_else(|| h.quantile(0.50)),
        p95: metric("http_req_duration", "p(95)").or_else(|| h.quantile(0.95)),
        p99: metric("http_req_duration", "p(99)").or_else(|| h.quantile(0.99)),
        errors: metric("http_req_failed", "value").map_or_else(|| figures.error_percent(), |v| v * 100.0),
        max_vus: figures.max_vus as u64,
        dropped: metric("dropped_iterations", "count").unwrap_or(figures.dropped) as u64,
        checks_passed: figures.checks_passed,
        checks_failed: figures.checks_failed,
    };
    report.bucket_secs = super::stats::BUCKET_SECS;
    report.points = figures.points();
    report.phases = figures.phases();
    report.endpoints = figures.endpoints();
    report.targets = figures.targets.iter().cloned().collect();
    report.thresholds = summary.map(thresholds).unwrap_or_default();
    report.knee = knee(report);
    let crossed = report.thresholds.iter().any(|t| !t.passed);
    report.verdict = match ending {
        Ending::Stopped | Ending::Exit(super::k6::EXIT_INTERRUPTED) => Verdict::Stopped,
        Ending::Exit(super::k6::EXIT_THRESHOLDS) => Verdict::Failed,
        Ending::Exit(0) if crossed => Verdict::Failed,
        Ending::Exit(0) if report.thresholds.is_empty() => Verdict::NoThresholds,
        Ending::Exit(0) => Verdict::Passed,
        Ending::Exit(_) => Verdict::Error,
    };
}

pub fn from_recording(report: &mut Report, recording: &Recording) {
    report.workloads = recording.workloads();
    let missed_p95 = report.thresholds.iter().any(|threshold| {
        threshold.metric == "http_req_duration" && threshold.expression.starts_with("p(95)") && !threshold.passed
    });
    super::scaling::analyze_workloads(&mut report.workloads, report.duration_secs, missed_p95);
    report.nodes = recording.nodes();
    report.generator = recording.generator.clone();
    report.events = recording.events.clone();
    report.events.sort_by(|a, b| a.t.total_cmp(&b.t));
    report.warnings.extend(recording.gaps.iter().cloned());
}

/// The thresholds in a `--summary-export` file. There, `true` means the threshold was crossed.
fn thresholds(summary: &Value) -> Vec<Threshold> {
    let mut out = Vec::new();
    for (name, values) in summary["metrics"].as_object().into_iter().flatten() {
        for (expression, crossed) in values["thresholds"].as_object().into_iter().flatten() {
            out.push(Threshold {
                metric: name.clone(),
                expression: expression.clone(),
                actual: actual(name, expression, values),
                passed: crossed.as_bool() == Some(false),
            });
        }
    }
    out
}

/// The measured value a threshold expression such as `p(95)<300` compares.
fn actual(metric: &str, expression: &str, values: &Value) -> String {
    let stat: String = expression
        .split(['<', '>', '=', '!'])
        .next()
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    // A rate metric keeps its share under `value`; a counter has a `rate` per second.
    let is_rate = values.get("passes").is_some();
    let key = if is_rate && stat == "rate" { "value" } else { &stat };
    let Some(number) = values.get(key).and_then(Value::as_f64) else {
        return "—".into();
    };
    let base = metric.split('{').next().unwrap_or(metric);
    if is_rate {
        format!("{:.2} %", number * 100.0)
    } else if stat == "count" {
        format!("{number:.0}")
    } else if stat == "rate" {
        format!("{number:.1}/s")
    } else if base.ends_with("duration") || (base.starts_with("http_req_")) {
        format!("{} ms", figure(number))
    } else {
        figure(number)
    }
}

/// A number with as many decimals as it needs to be read.
pub fn figure(number: f64) -> String {
    let size = number.abs();
    if size >= 100.0 || number == number.trunc() {
        let whole = format!("{:.0}", number);
        // Thousands separators.
        let (sign, digits) = whole.strip_prefix('-').map_or(("", whole.as_str()), |d| ("-", d));
        let mut grouped = String::new();
        for (index, c) in digits.chars().enumerate() {
            if index > 0 && (digits.len() - index).is_multiple_of(3) {
                grouped.push(',');
            }
            grouped.push(c);
        }
        format!("{sign}{grouped}")
    } else if size >= 10.0 {
        format!("{number:.1}")
    } else {
        format!("{number:.2}")
    }
}

/// How many points in a row must be over the limit for it to count as staying over.
const KNEE_POINTS: usize = 3;

fn knee(report: &Report) -> Option<Knee> {
    let limit_ms = report
        .thresholds
        .iter()
        .filter(|t| t.metric == "http_req_duration")
        .find_map(|t| {
            let compact: String = t.expression.chars().filter(|c| !c.is_whitespace()).collect();
            let rest = compact.strip_prefix("p(95)<")?;
            rest.trim_start_matches('=').parse::<f64>().ok()
        })?;
    let over = |p: &Point| p.p95.is_some_and(|v| v > limit_ms);
    let at = report.points.windows(KNEE_POINTS).position(|w| w.iter().all(over))?;
    let rps_within = report.points[..at]
        .iter()
        .filter(|p| !over(p))
        .map(|p| p.rps)
        .fold(None, |best: Option<f64>, rps| Some(best.map_or(rps, |b| b.max(rps))))?;
    Some(Knee {
        limit_ms,
        t: report.points[at].t,
        vus: report.points[at].vus,
        rps_within,
    })
}

/// A new report id, which sorts by time.
pub fn new_id() -> String {
    format!(
        "{}-{:04x}",
        jiff::ZonedDateTime::now().strftime("%Y%m%d-%H%M%S"),
        rand::random::<u16>()
    )
}

pub fn dir() -> PathBuf {
    crate::settings::Settings::dir().join("loadtests")
}

/// Writes the report to `folder`, replacing an earlier copy of it.
pub fn save_in(folder: &Path, report: &Report) -> Result<()> {
    if report.id.is_empty() || !report.id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        bail!("not a report id: {:?}", report.id);
    }
    std::fs::create_dir_all(folder).context("couldn't create the reports folder")?;
    let staged = folder.join(format!(".{}.new", report.id));
    std::fs::write(&staged, serde_json::to_vec(report)?).context("couldn't write the report")?;
    std::fs::rename(&staged, folder.join(format!("{}.json", report.id))).context("couldn't save the report")
}

/// The saved reports of a cluster, the newest first. Files that can't be read are left alone.
pub fn list_in(folder: &Path, cluster_id: &str) -> Vec<Report> {
    let mut reports: Vec<Report> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|e| e == "json"))
        .filter_map(|path| serde_json::from_slice::<Report>(&std::fs::read(path).ok()?).ok())
        .filter(|report| report.cluster_id == cluster_id)
        .collect();
    reports.sort_by_key(|report| std::cmp::Reverse(report.started_ms));
    reports
}

pub fn remove_from(folder: &Path, id: &str) -> Result<()> {
    if !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        bail!("not a report id: {id:?}");
    }
    std::fs::remove_file(folder.join(format!("{id}.json"))).context("couldn't delete the report")
}

const TEMPLATE: &str = include_str!("report.html");

/// The report as one HTML file that needs nothing from the network.
pub fn html(report: &Report) -> Result<String> {
    let mut value = serde_json::to_value(report)?;
    let when = jiff::Timestamp::from_millisecond(report.started_ms)
        .map(|t| {
            t.to_zoned_datetime(jiff::tz::TimeZone::system())
                .strftime("%-d %b %Y %H:%M")
                .to_string()
        })
        .unwrap_or_default();
    let extra: BTreeMap<&str, Value> = BTreeMap::from([
        ("when", Value::from(when)),
        ("verdict_label", Value::from(report.verdict.label())),
    ]);
    if let Some(object) = value.as_object_mut() {
        object.extend(extra.into_iter().map(|(k, v)| (k.to_string(), v)));
    }
    // Inside a <script> block only "<" can end it early; names from the cluster could hold one.
    let data = serde_json::to_string(&value)?.replace('<', "\\u003c");
    Ok(TEMPLATE.replacen("__DATA__", &data, 1))
}

/// A name to suggest for the exported file.
pub fn file_name(report: &Report) -> String {
    let stem: String = Path::new(&report.script)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    format!("nft-{stem}-{}.html", report.id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn summary() -> Value {
        json!({"metrics": {
            "http_reqs": {"count": 1200, "rate": 20.0},
            "http_req_duration": {"med": 64.0, "p(95)": 362.4, "p(99)": 560.0, "thresholds": {"p(95)<300": true}},
            "http_req_failed": {"passes": 3, "fails": 1197, "value": 0.0025, "thresholds": {"rate<0.01": false}},
        }})
    }

    #[test]
    fn a_crossed_threshold_is_a_failure_with_its_measured_value() {
        let mut report = Report::default();
        from_k6(&mut report, &Aggregator::new(0), Some(&summary()), Ending::Exit(99));
        assert_eq!(report.verdict, Verdict::Failed);
        let rows: Vec<_> = report
            .thresholds
            .iter()
            .map(|t| (t.metric.as_str(), t.actual.as_str(), t.passed))
            .collect();
        assert_eq!(
            rows,
            [
                ("http_req_duration", "362 ms", false),
                ("http_req_failed", "0.25 %", true)
            ]
        );
        assert_eq!(report.totals.p95, Some(362.4));
        assert_eq!((report.totals.requests, report.totals.errors), (1200, 0.25));
    }

    #[test]
    fn the_verdict_follows_how_k6_ended() {
        let verdict = |summary: Option<&Value>, ending| {
            let mut report = Report::default();
            from_k6(&mut report, &Aggregator::new(0), summary, ending);
            report.verdict
        };
        assert_eq!(
            verdict(Some(&json!({"metrics": {}})), Ending::Exit(0)),
            Verdict::NoThresholds
        );
        assert_eq!(verdict(None, Ending::Exit(105)), Verdict::Stopped);
        assert_eq!(verdict(Some(&summary()), Ending::Stopped), Verdict::Stopped);
        assert_eq!(verdict(None, Ending::Exit(107)), Verdict::Error);
    }

    #[test]
    fn the_knee_is_where_p95_stays_over_its_limit() {
        let point = |t: f64, rps: f64, p95: f64| Point {
            t,
            rps,
            vus: t,
            p95: Some(p95),
            ..Default::default()
        };
        let mut report = Report {
            thresholds: vec![Threshold {
                metric: "http_req_duration".into(),
                expression: "p(95) < 300".into(),
                ..Default::default()
            }],
            points: vec![
                point(0.0, 100.0, 90.0),
                // A single spike is not staying over.
                point(5.0, 200.0, 400.0),
                point(10.0, 460.0, 250.0),
                point(15.0, 470.0, 310.0),
                point(20.0, 450.0, 350.0),
                point(25.0, 450.0, 390.0),
            ],
            ..Default::default()
        };
        assert_eq!(
            knee(&report),
            Some(Knee {
                limit_ms: 300.0,
                t: 15.0,
                vus: 15.0,
                rps_within: 460.0
            })
        );
        report.points.truncate(4);
        assert_eq!(knee(&report), None);
    }

    #[test]
    fn numbers_are_grouped_and_rounded_to_be_read() {
        assert_eq!(figure(323236.0), "323,236");
        assert_eq!(figure(362.4), "362");
        assert_eq!(figure(41.25), "41.2");
        assert_eq!(figure(0.2), "0.20");
        assert_eq!(figure(-1500.0), "-1,500");
    }

    #[test]
    fn reports_are_saved_listed_per_cluster_and_removed() {
        let folder = tempfile::tempdir().unwrap();
        for (id, cluster, at) in [("a-1", "one", 10), ("b-2", "one", 20), ("c-3", "two", 30)] {
            let report = Report {
                id: id.into(),
                cluster_id: cluster.into(),
                started_ms: at,
                ..Default::default()
            };
            save_in(folder.path(), &report).unwrap();
        }
        std::fs::write(folder.path().join("junk.json"), "{").unwrap();
        let ids: Vec<_> = list_in(folder.path(), "one").into_iter().map(|r| r.id).collect();
        assert_eq!(ids, ["b-2", "a-1"]);
        remove_from(folder.path(), "b-2").unwrap();
        assert_eq!(list_in(folder.path(), "one").len(), 1);
        assert!(remove_from(folder.path(), "../x").is_err());
        let bad = Report {
            id: "../x".into(),
            ..Default::default()
        };
        assert!(save_in(folder.path(), &bad).is_err());
    }

    #[test]
    fn names_from_the_cluster_cannot_break_out_of_the_html() {
        let report = Report {
            id: "x".into(),
            script: "a b.js".into(),
            events: vec![Event {
                t: 1.0,
                text: "</script><img src=x onerror=alert(1)>".into(),
            }],
            ..Default::default()
        };
        let page = html(&report).unwrap();
        assert!(!page.contains("</script><img"));
        assert!(page.contains("\\u003c/script>\\u003cimg"));
        assert!(!page.contains("__DATA__"));
        assert!(!page.contains("src=\"http"), "self-contained");
        assert_eq!(file_name(&report), "nft-a-b-x.html");
    }
}
