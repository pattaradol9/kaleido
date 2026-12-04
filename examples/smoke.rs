//! End-to-end check of Kaleido's cluster layer against a real kubeconfig context.
//!
//! Read-only by default: `cargo run --example smoke -- <context>`.
//! `--write` also creates, scales, edits, execs into, port-forwards and deletes objects in a
//! throwaway `kaleido-smoke` namespace. Only use it on a disposable cluster.

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use eframe::egui;
use kaleido::catalog;
use kaleido::k8s::columns::{self, Ctx};
use kaleido::k8s::conn::Connection;
use kaleido::k8s::helm::Helm;
use kaleido::k8s::logs::{LogQuery, LogStream, LogTarget};
use kaleido::k8s::portforward::{Forward, Target};
use kaleido::k8s::store::StoreState;
use kaleido::k8s::{ops, util};
use kaleido::term::TermSession;

async fn wait_ready(conn: &Connection, key: &str) -> Result<usize> {
    let store = conn.store(key).with_context(|| format!("{key} not served"))?;
    let start = Instant::now();
    loop {
        let (state, n) = {
            let snap = store.read();
            (snap.state.clone(), snap.items.len())
        };
        match state {
            StoreState::Ready => return Ok(n),
            StoreState::Error(e) if start.elapsed() > Duration::from_secs(10) => bail!("{key}: {e}"),
            _ => {}
        }
        if start.elapsed() > Duration::from_secs(60) {
            bail!("{key}: timed out waiting for the initial list");
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn wait_for<F: Fn() -> bool>(what: &str, f: F) -> Result<()> {
    let start = Instant::now();
    while !f() {
        if start.elapsed() > Duration::from_secs(120) {
            bail!("timed out waiting for {what}");
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let context = args
        .iter()
        .find(|a| !a.starts_with("--"))
        .context("usage: smoke <context> [--write]")?;
    let write = args.iter().any(|a| a == "--write");

    let cat = catalog::load(&[]);
    let entry = cat
        .clusters
        .iter()
        .find(|c| &c.context == context)
        .cloned()
        .context("context not in kubeconfig")?;
    let ctx = egui::Context::default();
    let started = Instant::now();
    let conn = Arc::new(Connection::connect(entry.clone(), ctx.clone()).await?);
    println!(
        "connected to {} (Kubernetes {}) in {:?}; {} kinds discovered",
        entry.context,
        conn.server_version,
        started.elapsed(),
        conn.resources().len()
    );

    for key in [
        "Pod",
        "Deployment.apps",
        "Service",
        "Node",
        "Namespace",
        "Event",
        "ConfigMap",
        kaleido::k8s::kinds::CRD_KEY,
    ] {
        let n = wait_ready(&conn, key).await?;
        let info = conn.resource(key).unwrap();
        let cols = columns::columns_for(key, info.namespaced, None);
        let metrics = conn.metrics.read().unwrap();
        let cctx = Ctx { metrics: &metrics };
        let first = conn.store(key).unwrap().list().into_iter().next();
        let sample = first
            .map(|o| {
                cols.iter()
                    .map(|c| format!("{}={}", c.title, (c.value)(&o, &cctx).text))
                    .collect::<Vec<_>>()
                    .join(" | ")
            })
            .unwrap_or_default();
        println!("  {key:<55} {n:>5} items   {sample}");
    }

    conn.ensure_metrics();
    tokio::time::sleep(Duration::from_secs(4)).await;
    {
        let m = conn.metrics.read().unwrap();
        println!(
            "metrics-server available={:?} pods={} nodes={}",
            m.available,
            m.pods.len(),
            m.nodes.len()
        );
    }

    let running = conn
        .store("Pod")
        .unwrap()
        .list()
        .into_iter()
        .find(|p| util::pod_status(p) == "Running");
    if let Some(pod) = running {
        let namespace = util::namespace(&pod);
        let name = util::name(&pod);
        let container = util::vstr(&util::arr_at(&pod, "/spec/containers")[0], "/name");
        let query = LogQuery {
            namespace: namespace.into(),
            target: LogTarget::Pod {
                name: name.into(),
                container: container.into(),
            },
            tail_lines: 5,
            timestamps: true,
            previous: false,
            follow: false,
        };
        let stream = LogStream::start(&conn, query, ctx.clone());
        wait_for("log stream", || stream.buffer.lock().unwrap().finished).await?;
        let buf = stream.buffer.lock().unwrap();
        println!(
            "logs {namespace}/{name} [{container}]: {} lines, error={:?}",
            buf.lines.len(),
            buf.error
        );
    }

    let helm = Helm {
        binary: "helm".into(),
        entry: Some(entry.clone()),
    };
    match helm.releases().await {
        Ok(r) => println!("helm releases: {}", r.len()),
        Err(e) => println!("helm releases failed: {e:#}"),
    }

    if write {
        write_checks(conn.clone(), ctx).await?;
    }
    println!("smoke test passed");
    Ok(())
}

async fn write_checks(conn: Arc<Connection>, ctx: egui::Context) -> Result<()> {
    const NS: &str = "kaleido-smoke";
    let manifest = format!(
        "apiVersion: v1\nkind: Namespace\nmetadata:\n  name: {NS}\n---\n\
apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: web\n  namespace: {NS}\nspec:\n  replicas: 1\n  selector:\n    matchLabels: {{app: web}}\n  template:\n    metadata:\n      labels: {{app: web}}\n    spec:\n      containers:\n        - name: web\n          image: nginx:alpine\n          ports: [{{containerPort: 80}}]\n---\n\
apiVersion: v1\nkind: Service\nmetadata:\n  name: web\n  namespace: {NS}\nspec:\n  selector: {{app: web}}\n  ports: [{{port: 8080, targetPort: 80}}]\n"
    );
    let created = ops::create_yaml(conn.clone(), manifest, NS.into()).await?;
    println!("created {created:?}");

    let pods = conn.store("Pod").unwrap();
    let ready_pods = |want: usize| {
        let pods = pods.clone();
        move || {
            pods.list()
                .iter()
                .filter(|p| {
                    util::namespace(p) == NS
                        && util::pod_status(p) == "Running"
                        && p.metadata.deletion_timestamp.is_none()
                })
                .count()
                == want
        }
    };
    wait_for("1 running pod", ready_pods(1)).await?;

    ops::scale(conn.clone(), "Deployment.apps".into(), NS.into(), "web".into(), 2).await?;
    wait_for("2 running pods", ready_pods(2)).await?;
    println!("scaled to 2");

    let deploy = conn
        .store("Deployment.apps")
        .unwrap()
        .get(NS, "web")
        .context("deployment missing")?;
    let mut changed = (*deploy).clone();
    changed
        .metadata
        .labels
        .get_or_insert_with(Default::default)
        .insert("edited-by".into(), "kaleido".into());
    let edited = util::to_yaml(&changed, conn.resource("Deployment.apps").map(|i| i.resource).as_ref());
    let after = ops::replace_yaml(conn.clone(), edited).await?;
    let label = after.metadata.labels.as_ref().and_then(|l| l.get("edited-by")).cloned();
    anyhow::ensure!(label.as_deref() == Some("kaleido"), "edit did not apply: {label:?}");
    println!("edited labels via YAML replace");

    ops::restart(conn.clone(), "Deployment.apps".into(), NS.into(), "web".into()).await?;
    println!("restart patch applied");
    tokio::time::sleep(Duration::from_secs(3)).await;
    wait_for("2 running pods after restart", ready_pods(2)).await?;

    let pod = pods
        .list()
        .into_iter()
        .find(|p| {
            util::namespace(p) == NS && util::pod_status(p) == "Running" && p.metadata.deletion_timestamp.is_none()
        })
        .context("no running pod")?;
    let pod_name = util::name(&pod).to_string();

    let shell = TermSession::pod_exec(conn.clone(), NS.into(), pod_name.clone(), "web".into(), ctx.clone()).await?;
    shell.write(b"echo kaleido-$((40+2))\r");
    let parser = shell.parser.clone();
    wait_for("shell output", || {
        parser.lock().unwrap().screen().contents().contains("kaleido-42")
    })
    .await?;
    println!("pod shell works");
    drop(shell);

    let fwd = Forward::start(
        conn.clone(),
        Target::Service,
        NS.into(),
        "web".into(),
        8080,
        0,
        ctx.clone(),
    )
    .await?;
    let url = format!("{}/", fwd.url());
    let body = tokio::task::spawn_blocking(move || -> Result<String> {
        use std::io::{Read, Write};
        let addr = url
            .trim_start_matches("http://")
            .trim_end_matches('/')
            .replace("localhost", "127.0.0.1");
        let mut s = std::net::TcpStream::connect(addr)?;
        s.write_all(b"GET / HTTP/1.0\r\nHost: localhost\r\n\r\n")?;
        let mut out = String::new();
        s.read_to_string(&mut out)?;
        Ok(out)
    })
    .await??;
    anyhow::ensure!(
        body.contains("Welcome to nginx"),
        "unexpected response through port-forward"
    );
    println!("service port-forward on localhost:{} serves nginx", fwd.local_port);
    drop(fwd);

    ops::delete(conn.clone(), "Namespace".into(), String::new(), NS.into()).await?;
    println!("deleted namespace {NS}");
    Ok(())
}
