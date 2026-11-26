//! A load test from start to report: a quiet stretch before, k6 itself, a quiet stretch after,
//! with the cluster and this computer recorded throughout.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use eframe::egui;
use regex::Regex;
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use super::k6::{self, TempDir};
use super::record::{self, Recording, WorkloadRef};
use super::report::{self, Ending, Report};
use super::stats::{Aggregator, HttpBatch, Point};
use crate::k8s::conn::Connection;

/// How long k6 may take to finish up after being asked to stop, before it is killed.
const STOP_GRACE: Duration = Duration::from_secs(40);

/// How often k6's output is read and the live figures renewed.
const TICK: Duration = Duration::from_secs(1);

/// Retain recent failures long enough to read them on the live page.
pub const TRAFFIC_WINDOW: Duration = Duration::from_secs(6);
const MAX_TRAFFIC_BATCHES: usize = 8;

pub struct TrafficSample {
    pub at: Instant,
    pub activity: HttpBatch,
}

/// Lines of k6's own output kept to show.
const LOG_LINES: usize = 200;

/// What to run.
pub struct Plan {
    pub k6: PathBuf,
    pub k6_version: String,
    pub script: PathBuf,
    /// The library version of the script, for the report.
    pub script_version: u32,
    pub vars: k6::Vars,
    pub thresholds: BTreeMap<String, Vec<String>>,
    pub workloads: Vec<WorkloadRef>,
    /// How long to record before the load starts and after it ends.
    pub quiet: Duration,
    pub cluster_id: String,
    pub context: String,
    pub tester: String,
    /// Where the finished report is saved; `None` keeps it in memory only.
    pub save_to: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Before,
    Load,
    After,
}

/// What a run is doing now, shared with the page.
#[derive(Default)]
pub struct Live {
    pub stage: Option<(Stage, Instant)>,
    pub points: Vec<Point>,
    pub requests: u64,
    pub iterations: u64,
    /// Share of requests that failed, in percent.
    pub errors: f64,
    pub dropped: u64,
    pub log: VecDeque<String>,
    pub traffic: VecDeque<Arc<TrafficSample>>,
}

/// Aborts a task when dropped, so nothing keeps recording after a run ends or is abandoned.
struct Aborted(JoinHandle<()>);

impl Drop for Aborted {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// A count of the times the person asked to stop. The sender going away also stops the run.
pub type Stop = watch::Receiver<u32>;

/// Runs `plan`. Dropping the returned future kills k6.
pub async fn run(
    plan: Plan,
    conn: Arc<Connection>,
    live: Arc<Mutex<Live>>,
    mut stop: Stop,
    ctx: egui::Context,
) -> Result<Report> {
    let stage = |stage| {
        live.lock().unwrap().stage = Some((stage, Instant::now()));
        ctx.request_repaint();
    };
    let dir = TempDir::new("run")?;
    let points = dir.path().join("points.json");
    let summary = dir.path().join("summary.json");
    let namespaces: Vec<_> = plan
        .workloads
        .iter()
        .map(|w| w.namespace.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let recording = Arc::new(Mutex::new(Recording::focused(now_ms(), &plan.workloads)));
    let _cluster = Aborted(tokio::spawn(record::watch_cluster(
        conn,
        namespaces.clone(),
        recording.clone(),
    )));
    let _generator = Aborted(tokio::spawn(record::watch_generator(recording.clone())));

    stage(Stage::Before);
    if !plan.quiet.is_zero() {
        tokio::select! {
            () = tokio::time::sleep(plan.quiet) => {}
            _ = stop.changed() => bail!("Stopped before the load started"),
        }
    }

    let started = now_ms();
    recording.lock().unwrap().rebase(started);
    let mut figures = Aggregator::new(started);
    let mut child = k6::load_command(
        &plan.k6,
        &plan.script,
        &plan.vars,
        &k6::trend_stats(&plan.thresholds),
        dir.path(),
        &points,
        &summary,
    )?
    .spawn()
    .context("couldn't start k6")?;
    let hide = hidden_values(&plan.vars);
    let mut readers = Vec::new();
    if let Some(out) = child.stdout.take() {
        readers.push(tokio::spawn(collect(out, live.clone(), hide.clone())));
    }
    if let Some(err) = child.stderr.take() {
        readers.push(tokio::spawn(collect(err, live.clone(), hide.clone())));
    }
    stage(Stage::Load);

    let mut tail = Tail::new(&points);
    let mut asked: Option<Instant> = None;
    let mut forced = false;
    let mut listening = true;
    let mut tick = tokio::time::interval(TICK);
    let status = loop {
        tokio::select! {
            status = child.wait() => break status.context("lost track of k6")?,
            changed = stop.changed(), if listening => {
                match (changed, asked) {
                    // The page is gone: nobody can watch or stop this run any more.
                    (Err(_), _) => {
                        listening = false;
                        forced = true;
                        let _ = child.start_kill();
                    }
                    (Ok(()), None) => {
                        asked = Some(Instant::now());
                        interrupt(&mut child);
                    }
                    // Asked twice: don't wait for the requests in flight.
                    (Ok(()), Some(_)) => {
                        forced = true;
                        let _ = child.start_kill();
                    }
                }
            }
            _ = tick.tick() => {
                if !forced && asked.is_some_and(|at| at.elapsed() >= STOP_GRACE) {
                    forced = true;
                    let _ = child.start_kill();
                }
                tail.read(&mut figures);
                publish(&live, &mut figures);
                ctx.request_repaint();
            }
        }
    };
    for reader in readers {
        // A process k6 started could keep the pipe open; don't wait on it forever.
        let _ = tokio::time::timeout(Duration::from_secs(2), reader).await;
    }
    tail.read(&mut figures);
    publish(&live, &mut figures);
    let finished = now_ms();
    let summary: Option<serde_json::Value> = std::fs::read(&summary)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok());
    let ending = match status.code() {
        _ if asked.is_some() || forced => Ending::Stopped,
        Some(code) => Ending::Exit(code),
        None => Ending::Stopped,
    };

    let log_tail = {
        let live = live.lock().unwrap();
        let lines: Vec<&str> = live.log.iter().map(String::as_str).collect();
        lines[lines.len().saturating_sub(6)..].join("\n")
    };
    if figures.requests == 0 && matches!(ending, Ending::Exit(code) if code != 0 && code != k6::EXIT_THRESHOLDS) {
        bail!("k6 ended with an error before sending a request:\n{log_tail}");
    }

    // A stopped run still records the aftermath, unless asked to stop once more.
    stage(Stage::After);
    if !plan.quiet.is_zero() && listening {
        stop.mark_unchanged();
        tokio::select! {
            () = tokio::time::sleep(plan.quiet) => {}
            _ = stop.changed() => {}
        }
    }

    // The report id names the saved file; it is picked again if one exists, so a run can never
    // quietly replace an earlier report of this cluster.
    let mut id = report::new_id();
    if let Some(folder) = &plan.save_to {
        while folder.join(format!("{id}.json")).exists() {
            id = report::new_id();
        }
    }

    let mut result = Report {
        id,
        cluster_id: plan.cluster_id,
        context: plan.context,
        script: plan
            .script
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        started_ms: started,
        duration_secs: (finished - started) as f64 / 1000.0,
        k6_version: plan.k6_version,
        script_version: plan.script_version,
        namespaces,
        selected_workloads: Some(plan.workloads),
        tester: plan.tester,
        ..Default::default()
    };
    report::from_k6(&mut result, &figures, summary.as_ref(), ending);
    report::from_recording(&mut result, &recording.lock().unwrap());
    if result.verdict == report::Verdict::Error {
        result.message = log_tail;
    }
    if summary.is_none() {
        result
            .warnings
            .push("k6 wrote no summary, so thresholds are unknown and totals are estimated".into());
    }
    if let Some(folder) = &plan.save_to
        && let Err(err) = report::save_in(folder, &result)
    {
        result.warnings.push(format!("this report was not saved: {err:#}"));
    }
    Ok(result)
}

fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

/// Asks k6 to end the test and write its summary, as Ctrl+C does.
fn interrupt(child: &mut tokio::process::Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id().and_then(|id| i32::try_from(id).ok()) {
        // SAFETY: signals the child that is still ours: it has not been waited for.
        unsafe { libc::kill(pid, libc::SIGINT) };
        return;
    }
    // Windows has no way to send Ctrl+C to one process.
    let _ = child.start_kill();
}

fn publish(live: &Mutex<Live>, figures: &mut Aggregator) {
    let points = figures.points();
    let mut live = live.lock().unwrap();
    live.points = points;
    live.requests = figures.requests;
    live.iterations = figures.iterations;
    live.errors = figures.error_percent();
    live.dropped = figures.dropped as u64;
    let activity = figures.take_http_activity();
    let at = Instant::now();
    while live
        .traffic
        .front()
        .is_some_and(|batch| at.duration_since(batch.at) > TRAFFIC_WINDOW || live.traffic.len() >= MAX_TRAFFIC_BATCHES)
    {
        live.traffic.pop_front();
    }
    if !activity.is_empty() {
        live.traffic.push_back(Arc::new(TrafficSample { at, activity }));
    }
}

/// Follows a file k6 is still writing.
struct Tail {
    path: PathBuf,
    offset: u64,
    /// The start of a line whose end has not been written yet.
    partial: Vec<u8>,
}

impl Tail {
    fn new(path: &Path) -> Self {
        Self {
            path: path.to_path_buf(),
            offset: 0,
            partial: Vec::new(),
        }
    }

    fn read(&mut self, figures: &mut Aggregator) {
        let Ok(mut file) = std::fs::File::open(&self.path) else {
            return;
        };
        if file.seek(SeekFrom::Start(self.offset)).is_err() {
            return;
        }
        let mut buffer = vec![0; 1 << 20];
        loop {
            let n = match file.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            self.offset += n as u64;
            let mut rest = &buffer[..n];
            while let Some(end) = rest.iter().position(|&b| b == b'\n') {
                self.partial.extend_from_slice(&rest[..end]);
                figures.line(&String::from_utf8_lossy(&self.partial));
                self.partial.clear();
                rest = &rest[end + 1..];
            }
            self.partial.extend_from_slice(rest);
        }
    }
}

/// The values never to show: every secret, and the variables that look like one.
fn hidden_values(vars: &k6::Vars) -> Vec<String> {
    vars.env
        .iter()
        .filter(|(name, _)| super::is_secret_name(name))
        .chain(&vars.secrets)
        .filter(|(_, value)| value.len() >= 4)
        .map(|(_, value)| value.clone())
        .collect()
}

static QUERY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(https?://[^\s"'?]+)\?[^\s"'\\]+"#).expect("valid pattern"));

/// A line of k6's output without query strings or secret values.
pub fn redact(line: &str, hide: &[String]) -> String {
    let mut line = QUERY.replace_all(line, "${1}?…").into_owned();
    for value in hide {
        line = line.replace(value, "••••••••");
    }
    line
}

async fn collect(source: impl AsyncRead + Unpin, live: Arc<Mutex<Live>>, hide: Vec<String>) {
    let mut lines = BufReader::new(source).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let line = redact(&line, &hide);
        if line.trim().is_empty() {
            continue;
        }
        let mut live = live.lock().unwrap();
        if live.log.len() == LOG_LINES {
            live.log.pop_front();
        }
        live.log.push_back(line.chars().take(500).collect());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_loses_queries_and_secrets() {
        let hide = hidden_values(&k6::Vars {
            env: vec![
                ("API_TOKEN".into(), "abcd1234".into()),
                ("BASE_URL".into(), "https://a.test".into()),
            ],
            secrets: Vec::new(),
        });
        let line = r#"error="Get \"https://a.test/x?key=zzz\": refused" token abcd1234"#;
        assert_eq!(
            redact(line, &hide),
            r#"error="Get \"https://a.test/x?…\": refused" token ••••••••"#
        );
    }
}
