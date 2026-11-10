//! Tries the Istio upgrade wizard's logic against a real kubeconfig context, without the window.
//!
//! Read-only by default: shows what the wizard sees and the steps it would plan.
//!
//!   cargo run --example istio_try -- <context> show
//!   cargo run --example istio_try -- <context> plan <mode> <version> [--namespaces a,b] [--tag T] [--keep-old]
//!   cargo run --example istio_try -- <context> run <mode> <version> --steps 1,2 [same options]
//!
//! `<mode>` is `in-place`, `canary`, `promote` or `abort`. `run` executes the listed steps (1-based,
//! in order, stopping at the first failure) with the same code the wizard's Run button uses: it
//! changes the cluster, so only use it on one you may change.

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use eframe::egui;
use kaleido::catalog;
use kaleido::k8s::conn::Connection;
use kaleido::k8s::helm::Helm;
use kaleido::k8s::istio::{self, Config, Istioctl, Mesh, Mode, Severity};
use kaleido::k8s::store::StoreState;

async fn wait_ready(conn: &Connection, key: &str) -> Result<()> {
    let Some(store) = conn.store(key) else { return Ok(()) };
    let start = Instant::now();
    while store.read().state == StoreState::Loading {
        if start.elapsed() > Duration::from_secs(30) {
            bail!("{key} did not load in 30s");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Ok(())
}

async fn mesh_of(conn: &Connection, helm: &Helm) -> Result<Mesh> {
    for key in [
        "Deployment.apps",
        "Namespace",
        "Pod",
        "MutatingWebhookConfiguration.admissionregistration.k8s.io",
    ] {
        wait_ready(conn, key).await?;
    }
    let releases = helm.clone().releases().await.unwrap_or_default();
    Ok(istio::discover_in(conn).with_releases(&releases))
}

fn print_mesh(mesh: &Mesh) {
    println!("driver detected: {}", mesh.driver().label());
    for p in &mesh.planes {
        println!(
            "control plane  revision={} version={} ready={}/{} ns={} helm={:?}",
            p.revision,
            p.version,
            p.ready,
            p.replicas,
            p.namespace,
            p.release.as_ref().map(|r| &r.name)
        );
    }
    println!("tags           {:?}", mesh.tags);
    println!(
        "base release   {:?}",
        mesh.base.as_ref().map(|r| (&r.name, &r.namespace))
    );
    println!(
        "gateways       {:?}",
        mesh.gateways
            .iter()
            .map(|g| (&g.name, &g.namespace))
            .collect::<Vec<_>>()
    );
    for n in &mesh.namespaces {
        println!(
            "namespace      {:<20} {:<28} -> {:?}  proxies {:?}",
            n.name,
            n.binding.label(),
            n.revision,
            mesh.proxy_versions(&n.name)
        );
    }
}

fn parse_mode(text: &str) -> Result<Mode> {
    Ok(match text {
        "in-place" => Mode::InPlace,
        "canary" => Mode::Canary,
        "promote" => Mode::Promote,
        "abort" => Mode::Abort,
        other => bail!("mode must be in-place, canary, promote or abort, not {other}"),
    })
}

fn option(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let context = args
        .first()
        .context("usage: istio_try <context> show|plan|run ...")?
        .clone();
    let command = args.get(1).map(String::as_str).unwrap_or("show");

    let found = catalog::load(&[]);
    let entry = found
        .clusters
        .iter()
        .find(|c| c.context == context)
        .with_context(|| format!("no context named {context} in the kubeconfig"))?
        .clone();
    let conn = Arc::new(Connection::connect(entry.clone(), egui::Context::default()).await?);
    let helm = Helm {
        binary: "helm".into(),
        entry: Some(entry.clone()),
    };
    let istioctl = Istioctl {
        binary: std::env::var("ISTIOCTL").unwrap_or_else(|_| "istioctl".into()),
        auto: std::env::var_os("ISTIOCTL").is_none(),
        entry: Some(entry),
    };

    let mesh = mesh_of(&conn, &helm).await?;
    if command == "show" {
        print_mesh(&mesh);
        return Ok(());
    }

    let mode = parse_mode(args.get(2).context("mode")?)?;
    let mut cfg = Config::new(&mesh);
    cfg.mode = mode;
    cfg.version = args.get(3).cloned().unwrap_or_default();
    cfg.revision = istio::revision_name(&cfg.version);
    cfg.retire_old = !args.iter().any(|a| a == "--keep-old");
    cfg.make_default = args.iter().any(|a| a == "--make-default");
    if let Some(revision) = option(&args, "--revision") {
        cfg.revision = revision;
    }
    if let Some(tag) = option(&args, "--tag") {
        cfg.tag = tag;
    }
    cfg.reset_selection(&mesh);
    if let Some(list) = option(&args, "--namespaces") {
        cfg.namespaces = list.split(',').filter(|s| !s.is_empty()).map(String::from).collect();
    }
    if option(&args, "--tags").is_some() {
        cfg.move_tags = option(&args, "--tags")
            .unwrap()
            .split(',')
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect();
    }

    // The wizard computes its plan once and keeps it, so steps after "install the new revision"
    // still run once that revision exists. `--replan` mimics that by planning as if it didn't.
    let mut planning_mesh = mesh.clone();
    if args.iter().any(|a| a == "--replan") && mode == Mode::Canary {
        planning_mesh.planes.retain(|p| p.revision != cfg.revision);
    }
    let planned = cfg.plan(&planning_mesh);
    for issue in &planned.issues {
        let mark = match issue.severity {
            Severity::Error => "ERROR",
            Severity::Warning => "warn ",
            Severity::Pending => "todo ",
        };
        println!("[{mark}] {}", issue.message);
    }
    for (i, step) in planned.steps.iter().enumerate() {
        println!(
            "\n{}. {}{}",
            i + 1,
            step.title,
            if step.destructive { "  (destructive)" } else { "" }
        );
        for line in step.action.command().lines() {
            println!("     $ {line}");
        }
    }
    if command != "run" {
        return Ok(());
    }

    let wanted: Vec<usize> = option(&args, "--steps")
        .context("run needs --steps 1,2")?
        .split(',')
        .map(|s| s.trim().parse().context("--steps takes numbers"))
        .collect::<Result<_>>()?;
    for n in wanted {
        let step = planned.steps.get(n - 1).with_context(|| format!("no step {n}"))?;
        println!("\n=== running step {n}: {}", step.title);
        match istio::run_step(
            step.action.clone(),
            cfg.version.clone(),
            helm.clone(),
            istioctl.clone(),
            conn.clone(),
        )
        .await
        {
            Ok(out) => println!("{out}\n=== step {n} done"),
            Err(e) => {
                println!("{e:#}\n=== step {n} FAILED");
                bail!("stopped at step {n}");
            }
        }
    }
    Ok(())
}
