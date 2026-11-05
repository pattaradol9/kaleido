//! End-to-end check of the traffic agent on a disposable cluster: installs it, captures real
//! requests between two pods, and uninstalls it.
//!
//! `cargo run --example traffic -- <context> --write`. It creates the `kaleido-observe` namespace and
//! a `kaleido-traffic-test` namespace, and deletes both at the end, so use it only on a cluster you
//! can throw away. Needs `kubectl` on `PATH` and an agent image the cluster can pull (set
//! `KALEIDO_AGENT_IMAGE`, or it uses the default).

use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use eframe::egui;
use kaleido::catalog;
use kaleido::k8s::conn::Connection;
use kaleido::k8s::observe::{self, Capture, InstallOptions, NodeState, Recording, Scope, Traffic};
use kaleido::ui::service_map;

fn kubectl(context: &str, args: &[&str]) -> Result<String> {
    let out = Command::new("kubectl")
        .arg("--context")
        .arg(context)
        .args(args)
        .output()?;
    if !out.status.success() {
        bail!("kubectl {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

async fn until<F, Fut>(what: &str, secs: u64, mut check: F) -> Result<()>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let start = Instant::now();
    while !check().await {
        if start.elapsed() > Duration::from_secs(secs) {
            bail!("timed out waiting for {what}");
        }
        tokio::time::sleep(Duration::from_millis(700)).await;
    }
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let context = args
        .iter()
        .find(|a| !a.starts_with("--"))
        .context("usage: traffic <context> --write")?
        .clone();
    if !args.iter().any(|a| a == "--write") {
        bail!("this installs and removes things in {context}; pass --write to confirm it is disposable");
    }
    let entry = catalog::load(&[])
        .clusters
        .into_iter()
        .find(|c| c.context == context)
        .context("context not in kubeconfig")?;
    let conn = Arc::new(Connection::connect(entry, egui::Context::default()).await?);
    println!("connected to {context}, Kubernetes {}", conn.server_version);

    let image = std::env::var("KALEIDO_AGENT_IMAGE").unwrap_or_else(|_| kaleido_observe_proto::default_image());
    let tls = args.iter().any(|a| a == "--tls");
    let istio = args.iter().any(|a| a == "--istio");
    observe::install(
        conn.clone(),
        InstallOptions {
            image,
            redact: true,
            tls,
            mesh: istio,
        },
    )
    .await?;
    println!("installed");
    until("the agent to be ready", 90, || {
        let conn = conn.clone();
        async move {
            observe::status(conn)
                .await
                .is_ok_and(|s| s.desired > 0 && s.ready == s.desired)
        }
    })
    .await?;
    let status = observe::status(conn.clone()).await?;
    println!(
        "agent ready on {}/{} nodes, image {}",
        status.ready, status.desired, status.image
    );

    if istio {
        return istio_check(&conn, &context).await;
    }

    // Two pods that talk to each other: nginx and a client that curls it once a second.
    let ns = "kaleido-traffic-test";
    kubectl(&context, &["create", "namespace", ns])?;
    kubectl(
        &context,
        &["-n", ns, "run", "web", "--image=nginx:alpine", "--port=80", "--expose"],
    )?;
    kubectl(
        &context,
        &["-n", ns, "wait", "--for=condition=Ready", "pod/web", "--timeout=120s"],
    )?;
    kubectl(
        &context,
        &[
            "-n",
            ns,
            "run",
            "client",
            "--image=curlimages/curl",
            "--restart=Never",
            "--command",
            "--",
            "sh",
            "-c",
            "while true; do curl -s -o /dev/null -H 'Authorization: Bearer secret' http://web/hello?x=1; \
             curl -s -o /dev/null -X POST -d 'a=b' http://web/missing; sleep 1; done",
        ],
    )?;
    kubectl(
        &context,
        &[
            "-n",
            ns,
            "wait",
            "--for=condition=Ready",
            "pod/client",
            "--timeout=120s",
        ],
    )?;
    // And a Redis with a client, for the database protocols.
    kubectl(
        &context,
        &[
            "-n",
            ns,
            "run",
            "redis",
            "--image=redis:alpine",
            "--port=6379",
            "--expose",
        ],
    )?;
    kubectl(
        &context,
        &["-n", ns, "wait", "--for=condition=Ready", "pod/redis", "--timeout=120s"],
    )?;
    kubectl(
        &context,
        &[
            "-n",
            ns,
            "run",
            "rclient",
            "--image=redis:alpine",
            "--restart=Never",
            "--command",
            "--",
            "sh",
            "-c",
            "while true; do redis-cli -h redis SET session:1 secret-token; redis-cli -h redis GET session:1; sleep 1; done",
        ],
    )?;
    kubectl(
        &context,
        &[
            "-n",
            ns,
            "wait",
            "--for=condition=Ready",
            "pod/rclient",
            "--timeout=120s",
        ],
    )?;
    if tls {
        // A client that makes an HTTPS request, for the TLS decryption.
        kubectl(
            &context,
            &[
                "-n",
                ns,
                "run",
                "tlsclient",
                "--image=curlimages/curl",
                "--restart=Never",
                "--command",
                "--",
                "sh",
                "-c",
                "while true; do curl -s -o /dev/null -H 'Authorization: Bearer secret' https://example.com/; sleep 2; done",
            ],
        )?;
        kubectl(
            &context,
            &[
                "-n",
                ns,
                "wait",
                "--for=condition=Ready",
                "pod/tlsclient",
                "--timeout=120s",
            ],
        )?;
    }
    println!("traffic generators running");

    let pods = observe::agent_pods(&conn).await?;
    println!("agent pods: {pods:?}");
    let resolver = observe::resolver_when_ready(&conn).await;
    let capture = Capture::start(conn.clone(), pods.clone(), Vec::new(), egui::Context::default());
    let want_tls = tls;
    let result = until("traffic between the pods", 90, || {
        let feed = capture.feed.clone();
        async move {
            let feed = feed.lock().unwrap();
            let get = feed
                .rows
                .iter()
                .any(|t| matches!(&**t, Traffic::Http(h) if h.path.starts_with("/hello")));
            let post = feed
                .rows
                .iter()
                .any(|t| matches!(&**t, Traffic::Http(h) if h.method == "POST" && h.status == 404));
            let redis = feed
                .rows
                .iter()
                .any(|t| matches!(&**t, Traffic::Query(q) if q.protocol == "redis" && q.operation == "SET"));
            let secure = !want_tls || feed.rows.iter().any(|t| matches!(&**t, Traffic::Http(h) if h.tls));
            get && post && redis && secure
        }
    })
    .await;
    {
        let feed = capture.feed.lock().unwrap();
        println!("captured {} exchanges; nodes: {:?}", feed.total, feed.nodes);
        for t in feed.rows.iter().rev().take(6) {
            if let Traffic::Http(h) = &**t {
                println!(
                    "  {} {} -> {} {} {} {}us auth={:?}",
                    h.method,
                    h.path,
                    h.status,
                    h.client.ip,
                    h.server.ip,
                    h.latency_us,
                    HttpHeader::get(&h.request_headers, "authorization"),
                );
            }
        }
        if feed.nodes.values().any(|s| matches!(s, NodeState::Failed(_))) {
            println!("a node failed: {:?}", feed.nodes);
        }
    }
    // The same rows as a service map: the pod behind each address, and the service in front of it,
    // should come out as one box each.
    let rows: Vec<_> = capture.feed.lock().unwrap().rows.iter().rev().cloned().collect();
    let graph = service_map::build(&rows, Some(&resolver), false);
    for e in &graph.edges {
        println!(
            "  map: {} -> {} ({} requests, {} errors)",
            graph.nodes[e.from].name, graph.nodes[e.to].name, e.requests, e.errors
        );
    }
    let mapped = graph
        .edges
        .iter()
        .any(|e| graph.nodes[e.from].name == "client" && graph.nodes[e.to].name == "web");
    let redis_seen = {
        let feed = capture.feed.lock().unwrap();
        for t in feed
            .rows
            .iter()
            .rev()
            .filter(|t| matches!(&***t, Traffic::Query(_)))
            .take(3)
        {
            if let Traffic::Query(q) = &**t {
                println!(
                    "  {} {} -> {} ({}) {}us",
                    q.protocol, q.statement, q.result, q.ok, q.latency_us
                );
            }
        }
        feed.rows
            .iter()
            .any(|t| matches!(&**t, Traffic::Query(q) if q.statement == "SET session:1 ?"))
    };
    let tls_seen = {
        let feed = capture.feed.lock().unwrap();
        println!("agent notes: {:?}", feed.notes);
        let seen = feed.rows.iter().find_map(|t| match &**t {
            Traffic::Http(h) if h.tls => Some(h.clone()),
            _ => None,
        });
        if let Some(h) = &seen {
            println!(
                "  decrypted: {} https://{}{} -> {} auth={:?}",
                h.method,
                h.host().unwrap_or(""),
                h.path,
                h.status,
                HttpHeader::get(&h.request_headers, "authorization"),
            );
        }
        seen
    };
    drop(capture);

    // A capture limited to the web workload: its pods and the service in front of them.
    let scope = Scope::Workload {
        namespace: ns.into(),
        name: "web".into(),
    };
    let ips = resolver.addresses_of(&scope);
    println!("scope {} covers {ips:?}", scope.label());
    let scoped = Capture::start(conn.clone(), pods.clone(), ips, egui::Context::default());
    // A pcap of the same traffic, to a file.
    let pcap = std::env::temp_dir().join("kaleido-example.pcap");
    let recording = Recording::start(conn.clone(), pods, Vec::new(), pcap.clone(), egui::Context::default())?;
    tokio::time::sleep(Duration::from_secs(8)).await;
    let (only_web, redis_leaked) = {
        let feed = scoped.feed.lock().unwrap();
        let involves_web = |t: &Traffic| match t {
            Traffic::Http(h) => {
                resolver.get(&h.client.ip).is_some_and(|n| n.name == "web")
                    || resolver.get(&h.server.ip).is_some_and(|n| n.name == "web")
            }
            _ => false,
        };
        let http = feed.rows.iter().filter(|t| matches!(&***t, Traffic::Http(_))).count();
        let ok = http > 0
            && feed
                .rows
                .iter()
                .filter(|t| matches!(&***t, Traffic::Http(_)))
                .all(|t| involves_web(t));
        (ok, feed.rows.iter().any(|t| matches!(&**t, Traffic::Query(_))))
    };
    println!("scoped capture: only web traffic = {only_web}, redis queries leaked in = {redis_leaked}");
    drop(scoped);
    let (packets, bytes) = {
        let st = recording.state.lock().unwrap();
        (st.packets, st.bytes)
    };
    drop(recording);
    let file = std::fs::read(&pcap)?;
    let magic_ok = file.get(..4) == Some(&[0xd4, 0xc3, 0xb2, 0xa1][..]);
    println!(
        "pcap: {packets} packets, {bytes} bytes, {} on disk, header ok = {magic_ok}",
        file.len()
    );
    let _ = std::fs::remove_file(&pcap);

    kubectl(&context, &["delete", "namespace", ns, "--wait=false"])?;
    observe::uninstall(conn.clone()).await?;
    until("the agent namespace to be gone", 90, || {
        let conn = conn.clone();
        async move { !observe::status(conn).await.is_ok_and(|s| s.installed) }
    })
    .await?;
    println!("uninstalled");
    result?;
    if !mapped {
        bail!("the map has no line from client to web");
    }
    if !redis_seen {
        bail!("no redacted Redis command was captured");
    }
    if tls && tls_seen.is_none() {
        bail!("no TLS request was read inside its process");
    }
    if !only_web || redis_leaked {
        bail!("the scoped capture wasn't limited to the web workload");
    }
    if packets == 0 || !magic_ok || file.len() < 100 {
        bail!("the pcap recording is empty or damaged");
    }
    Ok(())
}

struct HttpHeader;

impl HttpHeader {
    fn get<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
        headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// With Istio installed in the cluster: two meshed pods that call each other, and the agents reading
/// the plaintext between each application and its sidecar.
async fn istio_check(conn: &Arc<Connection>, context: &str) -> Result<()> {
    let ns = "kaleido-mesh-test";
    kubectl(context, &["create", "namespace", ns])?;
    kubectl(context, &["label", "namespace", ns, "istio-injection=enabled"])?;
    kubectl(
        context,
        &["-n", ns, "run", "web", "--image=nginx:alpine", "--port=80", "--expose"],
    )?;
    kubectl(
        context,
        &["-n", ns, "wait", "--for=condition=Ready", "pod/web", "--timeout=180s"],
    )?;
    // The client runs as an account of its own, so the web pod's sidecar can say who called.
    kubectl(context, &["-n", ns, "create", "serviceaccount", "caller"])?;
    kubectl(
        context,
        &[
            "-n",
            ns,
            "run",
            "client",
            "--image=curlimages/curl",
            "--restart=Never",
            "--overrides={\"spec\":{\"serviceAccountName\":\"caller\"}}",
            "--command",
            "--",
            "sh",
            "-c",
            "while true; do curl -s -o /dev/null -H 'Authorization: Bearer secret' http://web/hello; \
             curl -s -o /dev/null -X POST -d 'a=b' http://web/missing; sleep 1; done",
        ],
    )?;
    kubectl(
        context,
        &[
            "-n",
            ns,
            "wait",
            "--for=condition=Ready",
            "pod/client",
            "--timeout=180s",
        ],
    )?;
    let containers = kubectl(
        context,
        &[
            "-n",
            ns,
            "get",
            "pod",
            "web",
            "-o",
            "jsonpath={.spec.containers[*].name}",
        ],
    )?;
    println!("pod web has containers: {containers}");

    let pods = observe::agent_pods(conn).await?;
    let capture = Capture::start(conn.clone(), pods, Vec::new(), egui::Context::default());
    let result = until("mesh traffic", 90, || {
        let feed = capture.feed.clone();
        async move {
            let feed = feed.lock().unwrap();
            let out = feed
                .rows
                .iter()
                .any(|t| matches!(&**t, Traffic::Http(h) if h.mesh.as_ref().is_some_and(|m| m.leg == "out")));
            let inbound = feed
                .rows
                .iter()
                .any(|t| matches!(&**t, Traffic::Http(h) if h.mesh.as_ref().is_some_and(|m| m.leg == "in")));
            out && inbound
        }
    })
    .await;
    {
        let feed = capture.feed.lock().unwrap();
        println!("agent notes: {:?}", feed.notes);
        for t in feed.rows.iter().rev().take(12) {
            if let Traffic::Http(h) = &**t {
                println!(
                    "  {} {} -> {} {}:{} -> {}:{} mesh={:?} auth={:?} xfcc={:?}",
                    h.method,
                    h.path,
                    h.status,
                    h.client.ip,
                    h.client.port,
                    h.server.ip,
                    h.server.port,
                    h.mesh,
                    HttpHeader::get(&h.request_headers, "authorization"),
                    HttpHeader::get(&h.request_headers, "x-forwarded-client-cert"),
                );
            }
        }
    }
    // What the app would show: the caller of an incoming call by its service account, and the service
    // an outgoing call was for.
    let resolver = observe::resolver_when_ready(conn).await;
    let (caller, service) = {
        let feed = capture.feed.lock().unwrap();
        let named = |leg: &str, client: bool| {
            feed.rows
                .iter()
                .filter(|t| t.mesh().is_some_and(|m| m.leg == leg))
                .find_map(|t| resolver.named_end(t, client).map(|n| n.name))
        };
        (named("in", true), named("out", false))
    };
    println!("incoming call came from: {caller:?}; outgoing call was for: {service:?}");
    drop(capture);
    kubectl(context, &["delete", "namespace", ns, "--wait=false"])?;
    observe::uninstall(conn.clone()).await?;
    println!("uninstalled");
    result?;
    if caller.as_deref() != Some("client") || service.as_deref() != Some("web") {
        bail!("the mesh calls weren't attributed to client and web");
    }
    Ok(())
}
