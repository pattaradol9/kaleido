//! Local port forwards to pods and services, like Lens' Port Forwarding page.

use std::sync::{Arc, Mutex};

use anyhow::{Context as _, Result, bail};
use eframe::egui;
use k8s_openapi::api::core::v1::{Pod, Service};
use kube::Api;
use kube::api::ListParams;
use tokio::net::TcpListener;
use tokio::task::{JoinHandle, JoinSet};

use super::conn::Connection;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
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
    // The set owns every accepted connection: stopping the listener aborts the transfers too.
    // Reap completed tasks as we go so a long-lived forward does not accumulate handles.
    let mut transfers = JoinSet::new();
    loop {
        let accepted = tokio::select! {
            accepted = listener.accept() => accepted,
            _ = transfers.join_next(), if !transfers.is_empty() => continue,
        };
        let (mut socket, _) = match accepted {
            Ok(accepted) => accepted,
            // A client that gave up before we accepted it says nothing about the listener.
            Err(err) if accept_error_is_transient(&err) => continue,
            Err(err) => {
                // Out of file descriptors and the like: show it, wait, and keep the listener and
                // the open connections instead of tearing the whole forward down.
                *state.lock().unwrap() = ForwardState::Error(err.to_string());
                ctx.request_repaint();
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                continue;
            }
        };
        // A new client reached the local listener, so an error from an earlier transfer is stale.
        // The transfer task below will publish a fresh error if this attempt also fails.
        *state.lock().unwrap() = ForwardState::Active;
        *connections.lock().unwrap() += 1;
        let (conn, namespace, name, state, connections, ctx) = (
            conn.clone(),
            namespace.clone(),
            name.clone(),
            state.clone(),
            connections.clone(),
            ctx.clone(),
        );
        transfers.spawn(async move {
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
            {
                let mut count = connections.lock().unwrap();
                *count = count.saturating_sub(1);
            }
            let mut s = state.lock().unwrap();
            match result {
                Ok(()) => *s = ForwardState::Active,
                // Browser reloads and clients that close early can reset one TCP stream while
                // the listener and Kubernetes tunnel remain healthy. Do not leave the whole
                // forward in Error for these per-connection disconnects.
                Err(err) if transfer_error_is_transient(&err) => *s = ForwardState::Active,
                Err(err) => *s = ForwardState::Error(format!("{err:#}")),
            }
            ctx.request_repaint();
        });
    }
}

fn accept_error_is_transient(err: &std::io::Error) -> bool {
    use std::io::ErrorKind::*;
    matches!(
        err.kind(),
        ConnectionAborted | ConnectionReset | Interrupted | WouldBlock
    )
}

fn transfer_error_is_transient(err: &anyhow::Error) -> bool {
    use std::io::ErrorKind::*;
    err.downcast_ref::<std::io::Error>().is_some_and(|err| {
        matches!(
            err.kind(),
            BrokenPipe | ConnectionAborted | ConnectionReset | Interrupted | UnexpectedEof | WouldBlock
        )
    })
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
    // Forward only to a pod Kubernetes currently considers a ready service endpoint. Falling
    // back to the first selector match can pick a starting, terminating, or unhealthy pod; the
    // local listener then appears healthy while every request fails with a reset from that pod.
    let pod = list
        .items
        .iter()
        .find(|p| {
            p.metadata.deletion_timestamp.is_none()
                && p.status.as_ref().is_some_and(|status| {
                    status.phase.as_deref() == Some("Running")
                        && status.conditions.as_ref().is_some_and(|conditions| {
                            conditions
                                .iter()
                                .any(|condition| condition.type_ == "Ready" && condition.status == "True")
                        })
                })
        })
        .with_context(|| format!("service {name} has no ready pods matching its selector"))?;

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

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;
    use tokio::net::TcpStream;
    use tokio::time::{Duration, timeout};

    #[tokio::test]
    async fn stopping_a_forward_closes_connections_waiting_on_the_api() {
        let api = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ctx = egui::Context::default();
        let mut conn = Connection::offline(
            crate::demo::entry(),
            "test",
            Default::default(),
            Default::default(),
            Default::default(),
            ctx.clone(),
        )
        .unwrap();
        conn.client = kube::Client::try_from(kube::Config::new(
            format!("http://{}", api.local_addr().unwrap()).parse().unwrap(),
        ))
        .unwrap();
        let forward = Forward::start(Arc::new(conn), Target::Pod, "test".into(), "pod".into(), 80, 0, ctx)
            .await
            .unwrap();
        let mut client = TcpStream::connect(("127.0.0.1", forward.local_port)).await.unwrap();
        let (mut upstream, _) = timeout(Duration::from_secs(5), api.accept()).await.unwrap().unwrap();
        let mut bytes = [0; 1024];
        assert!(
            timeout(Duration::from_secs(5), upstream.read(&mut bytes))
                .await
                .unwrap()
                .unwrap()
                > 0
        );
        drop(forward);
        assert_eq!(
            timeout(Duration::from_secs(5), client.read(&mut bytes))
                .await
                .unwrap()
                .unwrap(),
            0
        );
    }
}
