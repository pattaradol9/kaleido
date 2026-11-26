//! The `k6` program: finding it, reading a script without running it, trying it once, and the
//! command a load test runs.
//!
//! Variables for the script are passed in k6's environment rather than with `-e`, so a token never
//! shows up in the process list, and secrets for `k6/secrets` in a file only this user can read.
//! k6 gets only those variables and what it needs to run: a script, edited by hand or by AI,
//! can't read the rest of this computer's environment.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::Value;
use tokio::process::Command;

use super::stats;

/// How long reading a script may take: its init code runs, and may hang.
const INSPECT_TIMEOUT: Duration = Duration::from_secs(60);

/// How long one trial iteration may take.
const SMOKE_TIMEOUT: Duration = Duration::from_secs(120);

/// How many scenarios are tried one by one.
const SMOKE_SCENARIOS: usize = 8;

/// How many requests of a trial are listed.
const SMOKE_REQUESTS: usize = 200;

/// The number of open files k6 is given room for.
const OPEN_FILES: u64 = 10_240;

/// k6's exit code when a threshold was crossed.
pub const EXIT_THRESHOLDS: i32 = 99;
/// k6's exit code when it was interrupted.
pub const EXIT_INTERRUPTED: i32 = 105;

fn program() -> &'static str {
    if cfg!(windows) { "k6.exe" } else { "k6" }
}

/// The first `k6` on `PATH` or in the folders its installers use.
pub fn find() -> Option<PathBuf> {
    let mut places: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    places.extend(["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"].map(PathBuf::from));
    if cfg!(windows) {
        places.push(PathBuf::from(r"C:\Program Files\k6"));
    }
    places.into_iter().map(|dir| dir.join(program())).find(|p| p.is_file())
}

/// The k6 to use and its version, such as `2.4.0`.
pub async fn locate() -> Result<(PathBuf, String)> {
    let path = find().context("k6 was not found. Install it (for example `brew install k6`) and check again")?;
    let out = command(&path)
        .arg("version")
        .output()
        .await
        .context("couldn't run k6")?;
    let text = String::from_utf8_lossy(&out.stdout);
    let version = text
        .split_whitespace()
        .find_map(|word| word.strip_prefix('v'))
        .context("couldn't read k6's version")?;
    Ok((path, version.to_string()))
}

fn command(k6: &Path) -> Command {
    let mut command = Command::new(k6);
    command.stdin(Stdio::null()).kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    command
}

/// What a script is given to run with.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Vars {
    /// Read as `__ENV.NAME`.
    pub env: Vec<(String, String)>,
    /// Read with `secrets.get("name")` from `k6/secrets`.
    pub secrets: Vec<(String, String)>,
}

/// The variables of this process that k6 needs to work: finding programs and certificates,
/// reaching the network through a proxy, and its own settings.
fn passed_on(name: &str) -> bool {
    const KEPT: [&str; 22] = [
        "PATH",
        "HOME",
        "USER",
        "TMPDIR",
        "TMP",
        "TEMP",
        "LANG",
        "LC_ALL",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "NO_PROXY",
        "ALL_PROXY",
        "SYSTEMROOT",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "XDG_CONFIG_HOME",
        "XDG_CACHE_HOME",
        "XDG_RUNTIME_DIR",
        "DISPLAY",
    ];
    let upper = name.to_ascii_uppercase();
    KEPT.contains(&upper.as_str()) || (upper.starts_with("K6_") && !super::is_secret_name(name))
}

/// A command for `script`, run from its folder with `vars.env` set.
fn for_script(k6: &Path, script: &Path, vars: &Vars) -> Command {
    let mut command = command(k6);
    if let Some(dir) = script.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        command.current_dir(dir);
    }
    command.env_clear();
    command.envs(std::env::vars_os().filter(|(name, _)| name.to_str().is_some_and(passed_on)));
    command.envs(
        vars.env
            .iter()
            .filter(|(name, value)| {
                !name.is_empty() && !value.is_empty() && !name.contains('=') && !name.contains('\0')
            })
            .map(|(name, value)| (name, value)),
    );
    command
}

/// Gives `k6 run` the secrets, through a file in `dir`.
fn add_secrets(command: &mut Command, vars: &Vars, dir: &Path) -> Result<()> {
    let lines: String = vars
        .secrets
        .iter()
        .filter(|(name, value)| !name.is_empty() && !value.is_empty())
        .map(|(name, value)| format!("{name}={}\n", value.replace(['\r', '\n'], "")))
        .collect();
    if lines.is_empty() {
        return Ok(());
    }
    let path = dir.join("secrets.env");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
        .open(&path)
        .and_then(|mut file| std::io::Write::write_all(&mut file, lines.as_bytes()))
        .context("couldn't write the secrets for k6")?;
    command.arg(format!("--secret-source=file={}", path.display()));
    Ok(())
}

/// The last lines of what k6 printed, which is where it says what went wrong.
fn tail(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(6)..].join("\n")
}

/// One of a script's scenarios.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Scenario {
    pub name: String,
    pub executor: String,
    pub max_vus: u64,
    /// The highest rate of iterations per second, for the executors that set one.
    pub max_rate: Option<f64>,
    /// `(seconds, VUs)` over time, for the executors that set the number of VUs.
    pub vus_plan: Vec<(f64, f64)>,
    /// When the scenario stops starting iterations, in seconds, for those that run for a set time.
    pub ends: Option<f64>,
}

/// What `k6 inspect` says about a script.
#[derive(Debug, Clone, Default)]
pub struct Inspect {
    pub scenarios: Vec<Scenario>,
    /// Threshold expressions by metric.
    pub thresholds: BTreeMap<String, Vec<String>>,
    pub total_secs: f64,
    pub max_vus: u64,
    pub insecure_tls: bool,
}

impl Inspect {
    /// How long the load is planned to last. k6's own total adds the time it allows the last
    /// iterations to finish, which a run rarely uses; it is the answer only when a scenario has no
    /// set length.
    pub fn planned_secs(&self) -> f64 {
        self.scenarios
            .iter()
            .map(|s| s.ends)
            .try_fold(0.0_f64, |longest, end| Some(longest.max(end?)))
            .filter(|secs| *secs > 0.0)
            .unwrap_or(self.total_secs)
    }
}

pub async fn inspect(k6: &Path, script: &Path, vars: &Vars) -> Result<Inspect> {
    let run = for_script(k6, script, vars)
        .args(["inspect", "--execution-requirements", "--include-system-env-vars"])
        .arg(script)
        .output();
    let out = tokio::time::timeout(INSPECT_TIMEOUT, run)
        .await
        .context("reading the script took too long; its init code may be waiting for something")?
        .context("couldn't run k6")?;
    if !out.status.success() {
        bail!("k6 can't read this script:\n{}", tail(&out.stderr));
    }
    parse_inspect(&serde_json::from_slice(&out.stdout).context("couldn't read k6 inspect's answer")?)
}

fn parse_inspect(value: &Value) -> Result<Inspect> {
    let scenarios = value["scenarios"]
        .as_object()
        .context("k6 inspect listed no scenarios")?
        .iter()
        .map(|(name, s)| scenario(name, s))
        .collect();
    let thresholds = value["thresholds"]
        .as_object()
        .map(|all| {
            all.iter()
                .map(|(metric, list)| {
                    let list = list
                        .as_array()
                        .into_iter()
                        .flatten()
                        // Either "p(95)<300" or {"threshold": "p(95)<300", "abortOnFail": true}.
                        .filter_map(|t| t.as_str().or_else(|| t["threshold"].as_str()))
                        .map(str::to_string)
                        .collect();
                    (metric.clone(), list)
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(Inspect {
        scenarios,
        thresholds,
        total_secs: duration_secs(value["totalDuration"].as_str().unwrap_or_default()),
        max_vus: value["maxVUs"].as_u64().unwrap_or_default(),
        insecure_tls: value["insecureSkipTLSVerify"].as_bool().unwrap_or_default(),
    })
}

fn scenario(name: &str, s: &Value) -> Scenario {
    let executor = s["executor"].as_str().unwrap_or_default().to_string();
    let number = |key: &str| s[key].as_f64();
    let stages: Vec<(f64, f64)> = s["stages"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|stage| {
            (
                duration_secs(stage["duration"].as_str().unwrap_or_default()),
                stage["target"].as_f64().unwrap_or_default(),
            )
        })
        .collect();
    let per = duration_secs(s["timeUnit"].as_str().unwrap_or("1s")).max(0.001);
    let start = duration_secs(s["startTime"].as_str().unwrap_or_default());
    let mut vus_plan = Vec::new();
    let max_rate = match executor.as_str() {
        "constant-arrival-rate" => number("rate").map(|rate| rate / per),
        "ramping-arrival-rate" => {
            let first = number("startRate").unwrap_or_default();
            Some(stages.iter().map(|(_, target)| *target).fold(first, f64::max) / per)
        }
        _ => None,
    };
    match executor.as_str() {
        "constant-vus" => {
            let (vus, length) = (
                number("vus").unwrap_or(1.0),
                duration_secs(s["duration"].as_str().unwrap_or_default()),
            );
            vus_plan = vec![(start, vus), (start + length, vus)];
        }
        "ramping-vus" => {
            let mut at = start;
            vus_plan.push((at, number("startVUs").unwrap_or(1.0)));
            for (length, target) in &stages {
                at += length;
                vus_plan.push((at, *target));
            }
        }
        _ => {}
    }
    let max_vus = match executor.as_str() {
        "constant-arrival-rate" | "ramping-arrival-rate" => number("maxVUs")
            .or_else(|| number("preAllocatedVUs"))
            .unwrap_or_default() as u64,
        "ramping-vus" => vus_plan.iter().map(|(_, v)| *v as u64).max().unwrap_or_default(),
        _ => number("vus").unwrap_or(1.0) as u64,
    };
    let timed = match executor.as_str() {
        "constant-vus" | "constant-arrival-rate" => Some(duration_secs(s["duration"].as_str().unwrap_or_default())),
        "ramping-vus" | "ramping-arrival-rate" => Some(stages.iter().map(|(length, _)| length).sum()),
        _ => None,
    };
    Scenario {
        ends: timed.map(|length: f64| start + length),
        name: name.to_string(),
        executor,
        max_vus,
        max_rate,
        vus_plan,
    }
}

/// A k6 duration such as `1h2m3s`, `13m30s` or `500ms`, in seconds; zero if it can't be read.
pub fn duration_secs(text: &str) -> f64 {
    let mut total = 0.0;
    let mut rest = text.trim();
    while !rest.is_empty() {
        let digits = rest
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .unwrap_or(rest.len());
        let Ok(number) = rest[..digits].parse::<f64>() else {
            return 0.0;
        };
        rest = &rest[digits..];
        let unit = rest
            .find(|c: char| c.is_ascii_digit() || c == '.')
            .unwrap_or(rest.len());
        total += number
            * match &rest[..unit] {
                "d" => 86_400.0,
                "h" => 3600.0,
                "m" => 60.0,
                "s" => 1.0,
                // k6 reads a bare number as milliseconds.
                "ms" | "" => 0.001,
                _ => return 0.0,
            };
        rest = &rest[unit..];
    }
    total
}

/// One request of a trial run.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SmokeRequest {
    pub scenario: String,
    pub method: String,
    /// `scheme://host[:port]`.
    pub origin: String,
    /// The path as requested, without the query.
    pub path: String,
    /// The `name` tag when the script set one.
    pub name: Option<String>,
    pub status: u16,
    pub ms: f64,
    pub failed: bool,
    pub error: String,
}

/// What one iteration of each scenario did.
#[derive(Debug, Clone, Default)]
pub struct Smoke {
    pub requests: Vec<SmokeRequest>,
    /// `(iteration seconds, requests)` of each scenario that finished.
    pub iterations: BTreeMap<String, (f64, usize)>,
    pub checks_failed: Vec<String>,
    /// Exceptions the script threw and other reasons a scenario did not run, as `(scenario,
    /// message)`. k6 exits successfully after most of them, so they are read from its log.
    pub errors: Vec<(String, String)>,
    /// What the script and k6 printed.
    pub log: Vec<String>,
    /// Something was sent that is not an HTTP request: gRPC, a WebSocket or a browser.
    pub other_traffic: bool,
}

/// Lines of k6's log kept from a trial.
const SMOKE_LOG: usize = 80;

/// Runs one iteration of every scenario with one VU. This sends real requests.
pub async fn smoke(k6: &Path, script: &Path, vars: &Vars, scenarios: &[Scenario]) -> Result<Smoke> {
    let dir = TempDir::new("smoke")?;
    let mut smoke = Smoke::default();
    for (index, scenario) in scenarios.iter().take(SMOKE_SCENARIOS).enumerate() {
        let output = dir.path().join(format!("{index}.json"));
        let mut command = for_script(k6, script, vars);
        command.args([
            "run",
            "--once",
            "--no-usage-report",
            "--no-thresholds",
            "--quiet",
            "--log-format=json",
        ]);
        add_secrets(&mut command, vars, dir.path())?;
        // `--once` takes one scenario. k6 only knows the names of those a script declares, and a
        // script with a single one, declared or not, needs no name.
        if scenarios.len() > 1 {
            command.args(["--scenario", &scenario.name]);
        }
        let run = command
            .arg("--out")
            .arg(format!("json={}", output.display()))
            .arg(script)
            .output();
        let Ok(out) = tokio::time::timeout(SMOKE_TIMEOUT, run).await else {
            smoke.errors.push((
                scenario.name.clone(),
                "one iteration took more than two minutes and was stopped".into(),
            ));
            continue;
        };
        let out = out.context("couldn't run k6")?;
        let before = smoke.errors.len();
        read_log(&mut smoke, &scenario.name, &out.stderr);
        if !out.status.success() && smoke.errors.len() == before {
            let said = tail(&out.stderr);
            let message = if said.is_empty() {
                format!("k6 ended with {}", out.status)
            } else {
                said
            };
            smoke.errors.push((scenario.name.clone(), message));
        }
        let text = std::fs::read_to_string(&output).unwrap_or_default();
        read_smoke(&mut smoke, &scenario.name, &text);
    }
    Ok(smoke)
}

/// Takes the script's exceptions, and what else was printed, from k6's JSON log.
fn read_log(smoke: &mut Smoke, scenario: &str, stderr: &[u8]) {
    for line in String::from_utf8_lossy(stderr).lines() {
        let Ok(entry) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let message: String = entry["msg"].as_str().unwrap_or_default().chars().take(2000).collect();
        if message.is_empty() {
            continue;
        }
        let thrown = entry["level"] == "error" && entry["source"] != "console";
        if thrown && !smoke.errors.iter().any(|(_, m)| *m == message) {
            smoke.errors.push((scenario.to_string(), message.clone()));
        }
        if smoke.log.len() < SMOKE_LOG {
            smoke.log.push(message);
        }
    }
}

fn read_smoke(smoke: &mut Smoke, scenario: &str, text: &str) {
    let before = smoke.requests.len();
    let mut iteration = None;
    let mut made = 0usize;
    // k6 writes a request's samples together: `http_reqs` first, its duration right after.
    for line in text.lines() {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if value["type"] != "Point" {
            continue;
        }
        let data = &value["data"];
        let tag = |name: &str| data["tags"][name].as_str().unwrap_or_default().to_string();
        let number = data["value"].as_f64().unwrap_or_default();
        match value["metric"].as_str().unwrap_or_default() {
            "http_reqs" => {
                made += 1;
                if smoke.requests.len() >= SMOKE_REQUESTS {
                    continue;
                }
                let url = tag("url");
                let (origin, path) = stats::split_url(&url).unwrap_or_default();
                let name = tag("name");
                smoke.requests.push(SmokeRequest {
                    scenario: scenario.to_string(),
                    method: tag("method"),
                    origin,
                    path,
                    name: (!name.is_empty() && name != url).then_some(name),
                    status: tag("status").parse().unwrap_or_default(),
                    ms: 0.0,
                    failed: tag("expected_response") == "false",
                    error: tag("error"),
                });
            }
            "http_req_duration" => {
                let url = tag("url");
                let origin_path = stats::split_url(&url).unwrap_or_default();
                if let Some(request) = smoke.requests[before..]
                    .iter_mut()
                    .find(|r| r.ms == 0.0 && (r.origin.as_str(), r.path.as_str()) == (&origin_path.0, &origin_path.1))
                {
                    request.ms = number;
                }
            }
            "iteration_duration" => iteration = Some(number / 1000.0),
            "grpc_req_duration" | "ws_sessions" | "ws_connecting" | "browser_http_req_duration" => {
                smoke.other_traffic = true;
            }
            "checks" if number == 0.0 => {
                let check = tag("check");
                if !smoke.checks_failed.contains(&check) {
                    smoke.checks_failed.push(check);
                }
            }
            _ => {}
        }
    }
    if let Some(seconds) = iteration {
        smoke.iterations.insert(scenario.to_string(), (seconds, made));
    }
}

/// The open-file limit k6 will run with: `(this process's limit, k6's)`. Apps started from the
/// desktop often get 256 on macOS, which a few hundred VUs exhaust.
pub fn open_file_limit() -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: `limit` is a valid, writable rlimit.
        if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } != 0 {
            return None;
        }
        #[allow(clippy::unnecessary_cast)]
        let (now, most) = (limit.rlim_cur as u64, limit.rlim_max as u64);
        Some((now, now.max(most.min(OPEN_FILES))))
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// The command of a load test, writing every sample to `points` and the summary to `summary`,
/// both in the folder `dir`.
pub fn load_command(
    k6: &Path,
    script: &Path,
    vars: &Vars,
    trend_stats: &str,
    dir: &Path,
    points: &Path,
    summary: &Path,
) -> Result<Command> {
    let mut command = for_script(k6, script, vars);
    command.args(["run", "--no-usage-report", "--quiet"]);
    add_secrets(&mut command, vars, dir)?;
    command
        .arg("--summary-export")
        .arg(summary)
        .args(["--summary-trend-stats", trend_stats])
        .arg("--out")
        .arg(format!("json={}", points.display()))
        .arg(script)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    if let Some((now, wanted)) = open_file_limit()
        && wanted > now
    {
        // SAFETY: only async-signal-safe calls (getrlimit, setrlimit) run between fork and exec.
        unsafe {
            command.pre_exec(move || {
                let mut limit = libc::rlimit {
                    rlim_cur: 0,
                    rlim_max: 0,
                };
                if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) == 0 {
                    limit.rlim_cur = wanted as libc::rlim_t;
                    // A refusal leaves the limit as it was; the run still starts.
                    libc::setrlimit(libc::RLIMIT_NOFILE, &limit);
                }
                Ok(())
            });
        }
    }
    Ok(command)
}

/// The trend statistics to ask for: the usual ones, p99, and every percentile a threshold names.
pub fn trend_stats(thresholds: &BTreeMap<String, Vec<String>>) -> String {
    let mut stats: Vec<String> = ["avg", "min", "med", "max", "p(90)", "p(95)", "p(99)"]
        .map(str::to_string)
        .to_vec();
    for expression in thresholds.values().flatten() {
        let compact: String = expression.chars().filter(|c| !c.is_whitespace()).collect();
        if compact.starts_with("p(")
            && let Some(end) = compact.find(')')
        {
            let stat = compact[..=end].to_string();
            if stat[2..stat.len() - 1].parse::<f64>().is_ok() && !stats.contains(&stat) {
                stats.push(stat);
            }
        }
    }
    stats.join(",")
}

/// A folder only this user can read, removed when dropped: k6's output holds full request URLs.
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(kind: &str) -> Result<Self> {
        let path = std::env::temp_dir().join(format!(
            "kaleido-k6-{kind}-{}-{:016x}",
            std::process::id(),
            rand::random::<u64>()
        ));
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(&path).context("couldn't create a temporary folder")?;
        Ok(Self(path))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_scripts_exceptions_are_read_from_the_log() {
        let log = [
            r#"{"level":"info","msg":"hello","source":"console"}"#,
            r#"{"level":"error","msg":"printed by the script","source":"console"}"#,
            r#"{"level":"error","msg":"TypeError: x is undefined","source":"stacktrace"}"#,
            r#"{"level":"warning","msg":"Request Failed"}"#,
            "not json",
        ]
        .join("\n");
        let mut smoke = Smoke::default();
        read_log(&mut smoke, "default", log.as_bytes());
        assert_eq!(
            smoke.errors,
            [("default".to_string(), "TypeError: x is undefined".to_string())]
        );
        assert_eq!(smoke.log.len(), 4);
    }

    #[test]
    fn only_what_k6_needs_is_passed_on() {
        for name in [
            "PATH",
            "Path",
            "HTTPS_PROXY",
            "https_proxy",
            "K6_BROWSER_HEADLESS",
            "HOME",
        ] {
            assert!(passed_on(name), "{name}");
        }
        for name in [
            "AWS_SECRET_ACCESS_KEY",
            "GITHUB_TOKEN",
            "K6_CLOUD_TOKEN",
            "OPENAI_API_KEY",
            "FOO",
        ] {
            assert!(!passed_on(name), "{name}");
        }
    }

    #[test]
    fn durations_are_read() {
        assert_eq!(duration_secs("13m30s"), 810.0);
        assert_eq!(duration_secs("1h2m3s"), 3723.0);
        assert_eq!(duration_secs("500ms"), 0.5);
        assert_eq!(duration_secs("1m0s"), 60.0);
        assert_eq!(duration_secs("1.5s"), 1.5);
        assert_eq!(duration_secs("nonsense"), 0.0);
    }

    #[test]
    fn inspect_output_gives_the_load_plan() {
        let found = parse_inspect(&json!({
            "scenarios": {
                "ramp": {"executor": "ramping-vus", "startVUs": 0,
                         "stages": [{"duration": "6m0s", "target": 200}, {"duration": "1m", "target": 0}]},
                "steady": {"executor": "constant-arrival-rate", "rate": 300, "timeUnit": "1m",
                           "duration": "2m", "preAllocatedVUs": 5, "maxVUs": null}
            },
            "thresholds": {"http_req_duration": ["p(95)<300", {"threshold": "p(99.9)<900", "abortOnFail": true}]},
            "totalDuration": "7m30s", "maxVUs": 205
        }))
        .unwrap();
        let ramp = found.scenarios.iter().find(|s| s.name == "ramp").unwrap();
        assert_eq!(ramp.vus_plan, [(0.0, 0.0), (360.0, 200.0), (420.0, 0.0)]);
        assert_eq!(ramp.max_vus, 200);
        let steady = found.scenarios.iter().find(|s| s.name == "steady").unwrap();
        assert_eq!((steady.max_rate, steady.max_vus), (Some(5.0), 5));
        assert_eq!(found.thresholds["http_req_duration"], ["p(95)<300", "p(99.9)<900"]);
        assert_eq!((found.total_secs, found.max_vus), (450.0, 205));
        assert_eq!(found.planned_secs(), 420.0);
        assert_eq!(
            trend_stats(&found.thresholds),
            "avg,min,med,max,p(90),p(95),p(99),p(99.9)"
        );
    }

    #[test]
    fn a_trial_lists_each_request_with_its_time() {
        let point = |metric: &str, value: f64, url: &str, extra: Value| {
            let mut tags =
                json!({"url": url, "name": url, "method": "GET", "status": "200", "expected_response": "true"});
            tags.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            json!({"type": "Point", "metric": metric, "data": {"value": value, "tags": tags}}).to_string()
        };
        let text = [
            point("http_reqs", 1.0, "https://a.test/x?q=1", json!({})),
            point("http_req_duration", 41.0, "https://a.test/x?q=1", json!({})),
            point(
                "http_reqs",
                1.0,
                "https://a.test/y",
                json!({"status": "404", "expected_response": "false", "name": "why"}),
            ),
            point("http_req_duration", 7.0, "https://a.test/y", json!({})),
            point("checks", 0.0, "", json!({"check": "found"})),
            point("iteration_duration", 1220.0, "", json!({})),
        ]
        .join("\n");
        let mut smoke = Smoke::default();
        read_smoke(&mut smoke, "default", &text);
        assert_eq!(smoke.requests.len(), 2);
        assert_eq!((smoke.requests[0].path.as_str(), smoke.requests[0].ms), ("/x", 41.0));
        assert_eq!(smoke.requests[0].name, None);
        assert_eq!(smoke.requests[1].name.as_deref(), Some("why"));
        assert!(smoke.requests[1].failed);
        assert_eq!(smoke.iterations["default"], (1.22, 2));
        assert_eq!(smoke.checks_failed, ["found"]);
    }
}
