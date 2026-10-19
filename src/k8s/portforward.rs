//! Local port forwards to pods and services, like Lens' Port Forwarding page.

use std::sync::{Arc, Mutex};

use anyhow::{Context as _, Result, bail};
use eframe::egui;
use k8s_openapi::api::core::v1::{Pod, Service};
use kube::Api;
use kube::api::ListParams;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use super::conn::Connection;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Pod,
    Service,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ForwardState {
    Active,
    Error(String),
}

pub struct Forward {
    pub cluster_id: String,
    pub target: Target,
    pub namespace: String,
    pub name: String,
    pub remote_port: u16,
    pub local_port: u16,
    pub state: Arc<Mutex<ForwardState>>,
    pub connections: Arc<Mutex<u64>>,
    task: JoinHandle<()>,
}

impl Drop for Forward {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Forward {
    pub fn url(&self) -> String {
        let scheme = if self.remote_port == 443 || self.remote_port == 8443 {
            "https"
        } else {
            "http"
        };
        format!("{scheme}://localhost:{}", self.local_port)
    }

    pub fn state(&self) -> ForwardState {
        self.state.lock().unwrap().clone()
    }

    /// Binds the local port and starts accepting connections. `local_port == 0` picks a free port.
    pub async fn start(
        conn: Arc<Connection>,
        target: Target,
        namespace: String,
        name: String,
        remote_port: u16,
        local_port: u16,
        ctx: egui::Context,
    ) -> Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", local_port))
            .await
            .with_context(|| format!("binding localhost:{local_port}"))?;
        let local_port = listener.local_addr()?.port();
        let state = Arc::new(Mutex::new(ForwardState::Active));
        let connections = Arc::new(Mutex::new(0));
        let task = tokio::spawn(accept_loop(
            listener,
            conn.clone(),
            target,
            namespace.clone(),
            name.clone(),
            remote_port,
            state.clone(),
            connections.clone(),
            ctx,
        ));
        Ok(Self {
            cluster_id: conn.entry.id.clone(),
            target,
            namespace,
            name,
            remote_port,
            local_port,
            state,
            connections,
            task,
        })
    }
}

#[allow(clippy::too_many_arguments)]
async fn accept_loop(
    listener: TcpListener,
    conn: Arc<Connection>,
    target: Target,
    namespace: String,
    name: String,
    remote_port: u16,
    state: Arc<Mutex<ForwardState>>,
    connections: Arc<Mutex<u64>>,
    ctx: egui::Context,
) {
    loop {
        let Ok((mut socket, _)) = listener.accept().await else {
            continue;
        };
        *connections.lock().unwrap() += 1;
        let (conn, namespace, name, state, ctx) = (
            conn.clone(),
            namespace.clone(),
            name.clone(),
            state.clone(),
            ctx.clone(),
        );
        tokio::spawn(async move {
            let result = async {
                let (pod, port) = resolve(&conn, target, &namespace, &name, remote_port).await?;
                let pods: Api<Pod> = Api::namespaced(conn.client.clone(), &namespace);
                let mut forwarder = pods.portforward(&pod, &[port]).await?;
                let mut upstream = forwarder.take_stream(port).context("port-forward stream missing")?;
                tokio::io::copy_bidirectional(&mut socket, &mut upstream).await?;
                drop(upstream);
                forwarder.join().await?;
                anyhow::Ok(())
            }
            .await;
            let mut s = state.lock().unwrap();
            match result {
                Ok(()) => *s = ForwardState::Active,
                Err(err) => {
                    // A client hanging up mid-transfer is routine, not a broken forward.
                    let text = err.to_string();
                    if !text.contains("reset by peer") && !text.contains("Broken pipe") {
                        *s = ForwardState::Error(text);
                    }
                }
            }
            ctx.request_repaint();
        });
    }
}

/// Picks the pod and container port behind a forward target. Services go to a ready pod matching
/// their selector, with the service port mapped through `targetPort`.
async fn resolve(conn: &Connection, target: Target, namespace: &str, name: &str, port: u16) -> Result<(String, u16)> {
    if target == Target::Pod {
        return Ok((name.to_string(), port));
    }
    let services: Api<Service> = Api::namespaced(conn.client.clone(), namespace);
    let svc = services.get(name).await?;
    let spec = svc.spec.context("service has no spec")?;
    let selector = spec.selector.unwrap_or_default();
    if selector.is_empty() {
        bail!("service {name} has no selector, so there is no pod to forward to");
    }
    let label_selector = selector
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join(",");
    let pods: Api<Pod> = Api::namespaced(conn.client.clone(), namespace);
    let list = pods.list(&ListParams::default().labels(&label_selector)).await?;
    let pod = list
        .items
        .iter()
        .find(|p| {
            p.status
                .as_ref()
                .and_then(|s| s.conditions.as_ref())
                .is_some_and(|c| c.iter().any(|c| c.type_ == "Ready" && c.status == "True"))
        })
        .or(list.items.first())
        .context("no pods back this service")?;

    let svc_port = spec
        .ports
        .unwrap_or_default()
        .into_iter()
        .find(|p| p.port == i32::from(port));
    let target_port = match svc_port.and_then(|p| p.target_port) {
        None => port,
        Some(k8s_openapi::apimachinery::pkg::util::intstr::IntOrString::Int(n)) => n as u16,
        Some(k8s_openapi::apimachinery::pkg::util::intstr::IntOrString::String(named)) => pod
            .spec
            .iter()
            .flat_map(|s| &s.containers)
            .flat_map(|c| c.ports.iter().flatten())
            .find(|p| p.name.as_deref() == Some(named.as_str()))
            .map(|p| p.container_port as u16)
            .with_context(|| format!("no container port named {named}"))?,
    };
    Ok((pod.metadata.name.clone().unwrap_or_default(), target_port))
}
