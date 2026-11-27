//! A load test end to end: the real k6 against a web server in this process. Skipped on a machine
//! without k6.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::http::StatusCode;
use axum::routing::get;
use eframe::egui;
use kaleido::loadtest::report::{self, Verdict};
use kaleido::loadtest::stats::Failure;
use kaleido::loadtest::{k6, preflight, run};

const SCRIPT: &str = r#"
import http from 'k6/http';
import { check, sleep } from 'k6';
export const options = {
  scenarios: {
    browse: { executor: 'constant-vus', vus: 3, duration: __ENV.LENGTH, exec: 'browse' },
    steady: { executor: 'constant-arrival-rate', rate: 10, timeUnit: '1s', duration: __ENV.LENGTH, preAllocatedVUs: 5, exec: 'steady' },
  },
  thresholds: { http_req_duration: ['p(95)<2000'], http_req_failed: ['rate<0.01'] },
};
export function browse() {
  const res = http.get(`${__ENV.BASE_URL}/items/${__ITER}?token=${__ENV.API_TOKEN}`);
  check(res, { ok: (r) => r.status === 200 });
  console.log(`used ${__ENV.API_TOKEN}`);
  sleep(0.2);
}
export function steady() { http.get(`${__ENV.BASE_URL}/missing`); }
"#;

async fn server() -> String {
    let app = Router::new()
        .route("/items/{id}", get(|| async { "item" }))
        .route("/missing", get(|| async { StatusCode::NOT_FOUND }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

struct Setup {
    k6: std::path::PathBuf,
    version: String,
    script: std::path::PathBuf,
    vars: k6::Vars,
    _dir: tempfile::TempDir,
}

async fn setup(length: &str) -> Option<Setup> {
    if k6::find("").is_none() {
        eprintln!("k6 is not installed; skipping");
        return None;
    }
    let (path, version) = k6::locate("").await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("flow with space.js");
    std::fs::write(&script, SCRIPT).unwrap();
    let vars = k6::Vars {
        env: vec![
            ("BASE_URL".to_string(), server().await),
            ("API_TOKEN".to_string(), "super-secret-value".to_string()),
            ("LENGTH".to_string(), length.to_string()),
        ],
        secrets: Vec::new(),
    };
    Some(Setup {
        k6: path,
        version,
        script,
        vars,
        _dir: dir,
    })
}

fn plan(setup: &Setup, thresholds: k6::Inspect, quiet: Duration, save: &std::path::Path) -> run::Plan {
    run::Plan {
        k6: setup.k6.clone(),
        k6_version: setup.version.clone(),
        script: setup.script.clone(),
        vars: setup.vars.clone(),
        script_version: 1,
        thresholds: thresholds.thresholds,
        workloads: vec![kaleido::loadtest::record::WorkloadRef::new("shop", "web")],
        quiet,
        cluster_id: "demo".into(),
        context: "demo".into(),
        tester: "tester".into(),
        save_to: Some(save.to_path_buf()),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn inspect_trial_run_and_report() {
    let Some(setup) = setup("6s").await else { return };
    let ctx = egui::Context::default();

    let inspect = k6::inspect(&setup.k6, &setup.script, &setup.vars).await.unwrap();
    assert_eq!(inspect.max_vus, 8);
    assert_eq!(inspect.scenarios.len(), 2);

    let smoke = k6::smoke(&setup.k6, &setup.script, &setup.vars, &inspect.scenarios)
        .await
        .unwrap();
    assert!(smoke.errors.is_empty(), "{:?}", smoke.errors);
    let seen: Vec<_> = smoke
        .requests
        .iter()
        .map(|r| (r.scenario.as_str(), r.path.as_str(), r.status))
        .collect();
    assert_eq!(seen, [("browse", "/items/0", 200), ("steady", "/missing", 404)]);
    assert!(smoke.requests.iter().all(|r| r.ms > 0.0));
    assert!(preflight::estimated_rps(&inspect, &smoke).unwrap() > 10.0);

    let live = Arc::new(Mutex::new(run::Live::default()));
    let (_stop, stopped) = tokio::sync::watch::channel(0);
    let conn = Arc::new(kaleido::demo::connection(ctx.clone()).unwrap());
    let saved = tempfile::tempdir().unwrap();
    let plan = plan(&setup, inspect, Duration::ZERO, saved.path());
    let report = tokio::time::timeout(
        Duration::from_secs(60),
        run::run(plan, conn, live.clone(), stopped, ctx),
    )
    .await
    .unwrap()
    .unwrap();

    // Every request of one scenario answers 404, so the error threshold is crossed.
    assert_eq!(report.verdict, Verdict::Failed, "{report:#?}");
    let passed: Vec<_> = report
        .thresholds
        .iter()
        .map(|t| (t.metric.as_str(), t.passed))
        .collect();
    assert_eq!(passed, [("http_req_duration", true), ("http_req_failed", false)]);
    assert!(report.totals.requests > 60, "{:?}", report.totals);
    assert_eq!(report.totals.iterations, Some(report.totals.requests));
    assert!(report.totals.iterations_per_second.is_some_and(|rate| rate > 0.0));
    assert_eq!(report.workloads.len(), 1);
    assert_eq!(report.workloads[0].name, "web");
    assert!(report.totals.p99.is_some());
    assert!(report.totals.errors > 10.0);
    assert!(!report.points.is_empty());
    assert_eq!(
        report.points.iter().map(|p| p.vus).fold(0.0, f64::max),
        report.totals.max_vus as f64
    );
    let paths: Vec<&str> = report.endpoints.iter().map(|e| e.path.as_str()).collect();
    assert!(
        paths.contains(&"/items/:id") && paths.contains(&"/missing"),
        "{paths:?}"
    );

    // Nothing secret is kept: not in the report, not in the file, not in the shown output.
    let kept = serde_json::to_string(&report).unwrap() + &report::html(&report).unwrap();
    assert!(!kept.contains("super-secret-value") && !kept.contains("token="));
    let log: String = live.lock().unwrap().log.iter().cloned().collect();
    assert!(
        log.contains("used ••••••••") && !log.contains("super-secret-value"),
        "{log}"
    );
    assert_eq!(report::list_in(saved.path(), "demo").len(), 1);
}

/// A script that declares no scenario, and one that declares a single one with its own function:
/// k6 takes a scenario's name only in other shapes of script.
#[tokio::test(flavor = "multi_thread")]
async fn a_trial_works_with_and_without_a_named_scenario() {
    let Some(setup) = setup("1s").await else { return };
    let declared = [
        "export const options = { stages: [{ duration: '1m', target: 5 }] };\nexport default function () { go(); }",
        "export const options = { scenarios: { only: { executor: 'constant-vus', vus: 2, duration: '1m', exec: 'run' } } };\nexport function run() { go(); }",
    ];
    for body in declared {
        let script = format!(
            "import http from 'k6/http';\nfunction go() {{ http.get(`${{__ENV.BASE_URL}}/items/1`); }}\n{body}\n"
        );
        std::fs::write(&setup.script, script).unwrap();
        let inspect = k6::inspect(&setup.k6, &setup.script, &setup.vars).await.unwrap();
        let smoke = k6::smoke(&setup.k6, &setup.script, &setup.vars, &inspect.scenarios)
            .await
            .unwrap();
        assert!(smoke.errors.is_empty(), "{:?}", smoke.errors);
        assert_eq!(smoke.requests.len(), 1, "{body}");
        assert_eq!(smoke.requests[0].status, 200);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn stopping_a_run_still_gives_a_report() {
    let Some(setup) = setup("60s").await else { return };
    let ctx = egui::Context::default();
    let inspect = k6::inspect(&setup.k6, &setup.script, &setup.vars).await.unwrap();
    let live = Arc::new(Mutex::new(run::Live::default()));
    let (stop, stopped) = tokio::sync::watch::channel(0);
    let conn = Arc::new(kaleido::demo::connection(ctx.clone()).unwrap());
    let saved = tempfile::tempdir().unwrap();
    let plan = plan(&setup, inspect, Duration::ZERO, saved.path());
    let task = tokio::spawn(run::run(plan, conn, live.clone(), stopped, ctx));
    tokio::time::timeout(Duration::from_secs(30), async {
        while live.lock().unwrap().requests < 20 {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("the live figures arrive while k6 runs");
    {
        let live = live.lock().unwrap();
        let requests = live
            .traffic
            .iter()
            .flat_map(|sample| &sample.activity)
            .collect::<Vec<_>>();
        assert!(requests.iter().any(|(target, activity)| {
            target
                .as_ref()
                .is_some_and(|t| t.path.starts_with("/items/") && !t.path.contains('?'))
                && activity.responses > 0
        }));
        assert!(requests.iter().any(|(target, activity)| {
            target.as_ref().is_some_and(|t| t.path == "/missing") && activity.failures.contains_key(&Failure::Http(404))
        }));
    }
    stop.send_modify(|n| *n += 1);
    let report = tokio::time::timeout(Duration::from_secs(45), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(report.verdict, Verdict::Stopped);
    assert!(report.duration_secs < 40.0);
    assert!(!report.thresholds.is_empty(), "k6 wrote its summary on interrupt");
}
