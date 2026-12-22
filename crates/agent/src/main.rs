//! The Kaleido traffic agent. It runs on every node, reads the traffic of the pods there, and
//! streams what it understands to the Kaleido app over a port-forward.

mod capture;
mod db;
mod dns;
mod engine;
mod h2;
mod http;
mod mysql;
mod netns;
mod packet;
mod pg;
mod reassembly;
mod redis;
mod server;
mod tls;
mod web;

use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tracing_subscriber::EnvFilter;

fn env_flag(name: &str, default: bool) -> bool {
    match std::env::var(name) {
        Ok(v) => !matches!(v.to_ascii_lowercase().as_str(), "0" | "false" | "no" | "off"),
        Err(_) => default,
    }
}

/// Container health check: the image has no shell or curl, so the agent checks itself.
async fn probe() -> i32 {
    let connect = TcpStream::connect(server::default_bind());
    match tokio::time::timeout(Duration::from_secs(2), connect).await {
        Ok(Ok(mut stream)) => {
            let _ = stream.write_all(b"{\"probe\":true}\n").await;
            let mut first = [0u8; 1];
            // The hello back means the agent is serving. A probe never starts a capture.
            match tokio::time::timeout(Duration::from_secs(2), stream.read(&mut first)).await {
                Ok(Ok(n)) if n > 0 => 0,
                _ => 1,
            }
        }
        _ => 1,
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let arg = std::env::args().nth(1);
    match arg.as_deref() {
        Some("--version") => {
            println!("kaleido-agent {}", kaleido_observe_proto::AGENT_VERSION);
            return Ok(());
        }
        Some("--probe") => std::process::exit(probe().await),
        _ => {}
    }
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .init();
    let node = std::env::var("KALEIDO_NODE")
        .ok()
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "unknown".into());
    let redact = env_flag("KALEIDO_REDACT", true);
    tracing::info!(%node, redact, tls = env_flag("KALEIDO_TLS", false), version = kaleido_observe_proto::AGENT_VERSION, "kaleido-agent starting");
    let tls = env_flag("KALEIDO_TLS", false);
    let mesh = env_flag("KALEIDO_MESH", false);
    let hub = server::Hub::new(server::Config {
        node,
        redact,
        tls,
        mesh,
    });
    let bind = std::env::var("KALEIDO_BIND").unwrap_or_else(|_| server::default_bind());
    if let Ok(addr) = bind.parse::<std::net::SocketAddr>()
        && !addr.ip().is_loopback()
    {
        tracing::warn!(%addr, "KALEIDO_BIND is non-loopback; traffic stream has no authentication");
    }
    tokio::select! {
        result = server::serve(hub, &bind) => result,
        _ = tokio::signal::ctrl_c() => Ok(()),
    }
}
