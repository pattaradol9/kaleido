//! Authenticated loopback bridge between an MCP process and the running application.

use std::sync::{Arc, mpsc};
use std::time::Duration;

use anyhow::{Context, Result};
use axum::{
    Json, Router,
    extract::State,
    http::{Request, StatusCode, header},
    middleware::{self, Next},
    response::Response,
    routing::post,
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use eframe::egui;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::oneshot;

use crate::{catalog, settings::Settings};

#[derive(Debug, Deserialize, Serialize)]
pub struct Message {
    pub tool: String,
    pub cluster: String,
    pub arguments: Value,
}

/// Kubernetes object names shown in the confirmation dialog must not contain control characters.
pub fn valid_name(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && value.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && value.as_bytes().last().is_some_and(u8::is_ascii_alphanumeric)
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || (max > 63 && b == b'.'))
}

pub fn is_mutation(tool: &str) -> bool {
    matches!(
        tool,
        "kaleido_scale_resource"
            | "kaleido_delete_resource"
            | "kaleido_exec_pod"
            | "kaleido_port_forward"
            | "kaleido_patch_resource"
            | "kaleido_apply_resource"
            | "kaleido_restart_resource"
            | "kaleido_cordon_node"
            | "kaleido_uncordon_node"
            | "kaleido_drain_node"
    )
}

/// Validate the precise target and payload before asking for or accepting approval.
pub fn validate_mutation(tool: &str, args: &Value, conn: &crate::k8s::conn::Connection) -> Result<()> {
    let namespace = args["namespace"].as_str().unwrap_or_default();
    let name = args["name"].as_str().unwrap_or_default();
    let kind = args["kind"].as_str().unwrap_or_default();
    anyhow::ensure!(
        valid_name(name, 253) && (namespace.is_empty() || valid_name(namespace, 63)),
        "invalid namespace or resource name"
    );
    anyhow::ensure!(
        kind.len() <= 253
            && !kind.is_empty()
            && kind
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-'),
        "invalid resource kind"
    );
    let info = conn.resource(kind).context("unknown resource kind")?;
    anyhow::ensure!(
        info.namespaced == !namespace.is_empty(),
        "namespace does not match resource scope"
    );
    match tool {
        "kaleido_scale_resource" => anyhow::ensure!(
            matches!(
                kind,
                "Deployment.apps" | "StatefulSet.apps" | "ReplicaSet.apps" | "ReplicationController"
            ) && args["replicas"].as_u64().is_some_and(|n| u32::try_from(n).is_ok()),
            "invalid scale request"
        ),
        "kaleido_delete_resource" => anyhow::ensure!(info.namespaced, "only namespaced resources can be deleted"),
        "kaleido_port_forward" => {
            anyhow::ensure!(
                kind == "Pod" && !namespace.is_empty(),
                "port forward requires a namespaced pod"
            );
            anyhow::ensure!(
                args["remote_port"].as_u64().is_some_and(|p| (1..=65535).contains(&p)),
                "invalid remote port"
            );
            anyhow::ensure!(
                args["local_port"].as_u64().is_some_and(|p| p <= 65535),
                "invalid local port"
            );
        }
        "kaleido_exec_pod" => {
            anyhow::ensure!(kind == "Pod" && !namespace.is_empty(), "invalid pod command");
            if let Some(script) = args["script"].as_str() {
                // A script is one JSON string, so the confirmation dialog shows it whole; real
                // newlines are fine for sh, carriage returns would hide a second line.
                anyhow::ensure!(
                    args["command"].as_array().is_none_or(Vec::is_empty),
                    "specify either command or script"
                );
                anyhow::ensure!(
                    !script.is_empty()
                        && script.len() <= 8192
                        && script.bytes().all(|b| b == b'\n' || (0x20..0x7f).contains(&b)),
                    "invalid pod script"
                );
            } else {
                let command = args["command"].as_array().context("command must be an array")?;
                anyhow::ensure!(!command.is_empty() && command.len() <= 64, "invalid pod command");
                anyhow::ensure!(
                    serde_json::to_vec(command)?.len() <= 8192
                        && command.iter().all(|v| v
                            .as_str()
                            .is_some_and(|s| !s.is_empty() && !s.chars().any(char::is_control))),
                    "invalid command arguments"
                );
            }
            if let Some(container) = args["container"].as_str() {
                anyhow::ensure!(valid_name(container, 63), "invalid container");
            }
        }
        "kaleido_restart_resource" => anyhow::ensure!(
            matches!(kind, "Deployment.apps" | "StatefulSet.apps" | "DaemonSet.apps"),
            "unsupported rollout kind"
        ),
        "kaleido_cordon_node" | "kaleido_uncordon_node" | "kaleido_drain_node" => {
            anyhow::ensure!(kind == "Node" && namespace.is_empty(), "node operation requires a Node")
        }
        "kaleido_patch_resource" | "kaleido_apply_resource" => {
            let payload = &args["payload"];
            anyhow::ensure!(payload.is_object(), "payload must be a JSON object");
            anyhow::ensure!(
                serde_json::to_vec(payload)?.len() <= 8192,
                "payload exceeds the confirmation limit of 8192 bytes"
            );
            for (pointer, expected) in [
                ("/metadata/name", name),
                ("/metadata/namespace", namespace),
                ("/kind", info.resource.kind.as_str()),
                ("/apiVersion", info.resource.api_version.as_str()),
            ] {
                if let Some(value) = payload.pointer(pointer) {
                    anyhow::ensure!(
                        value.as_str() == Some(expected),
                        "payload {pointer} does not match the target"
                    );
                }
            }
            if tool == "kaleido_apply_resource" {
                anyhow::ensure!(
                    payload["apiVersion"].as_str() == Some(info.resource.api_version.as_str())
                        && payload["kind"].as_str() == Some(info.resource.kind.as_str())
                        && payload.pointer("/metadata/name").and_then(Value::as_str) == Some(name),
                    "apply requires matching apiVersion, kind and metadata.name"
                );
            }
        }
        _ => anyhow::bail!("unsupported operation"),
    }
    Ok(())
}

pub struct Pending {
    pub message: Message,
    pub reply: oneshot::Sender<Value>,
}

struct StateData {
    sender: mpsc::SyncSender<Pending>,
    authorization: String,
    host: String,
    ctx: egui::Context,
}

async fn authorize(
    State(state): State<Arc<StateData>>,
    request: Request<axum::body::Body>,
    next: Next,
) -> Result<Response, StatusCode> {
    let headers = request.headers();
    let host_ok = headers.get(header::HOST).and_then(|h| h.to_str().ok()) == Some(state.host.as_str());
    let token_ok = headers
        .get(header::AUTHORIZATION)
        .is_some_and(|h| super::http::same_secret(h.as_bytes(), state.authorization.as_bytes()));
    if headers.contains_key(header::ORIGIN) || !host_ok || !token_ok {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(next.run(request).await)
}

async fn receive(State(state): State<Arc<StateData>>, Json(message): Json<Message>) -> Result<Json<Value>, StatusCode> {
    let timeout = if is_mutation(&message.tool) { 120 } else { 10 };
    let (reply, response) = oneshot::channel();
    state
        .sender
        .try_send(Pending { message, reply })
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    state.ctx.request_repaint();
    let result = tokio::time::timeout(Duration::from_secs(timeout), response)
        .await
        .map_err(|_| StatusCode::GATEWAY_TIMEOUT)?
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    Ok(Json(result))
}

pub struct Bridge {
    receiver: mpsc::Receiver<Pending>,
    task: tokio::task::JoinHandle<()>,
    details: Value,
}

impl Bridge {
    pub fn start(ctx: egui::Context) -> Result<Self> {
        tokio::runtime::Handle::try_current().context("MCP bridge needs an async runtime")?;
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let token = URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>());
        let details = serde_json::json!({"port":port,"token":token,"pid":std::process::id()});
        let dir = Settings::dir();
        std::fs::create_dir_all(&dir)?;
        catalog::write_private(&dir.join("mcp-bridge.json"), &serde_json::to_vec(&details)?)?;
        let (sender, receiver) = mpsc::sync_channel(32);
        let state = Arc::new(StateData {
            sender,
            authorization: format!("Bearer {token}"),
            host: format!("127.0.0.1:{port}"),
            ctx,
        });
        let router = Router::new()
            .route("/", post(receive))
            .layer(axum::extract::DefaultBodyLimit::max(64 * 1024))
            .layer(middleware::from_fn_with_state(state.clone(), authorize))
            .with_state(state);
        let listener = tokio::net::TcpListener::from_std(listener)?;
        let task = tokio::spawn(async move {
            if let Err(err) = axum::serve(listener, router).await {
                tracing::warn!("MCP bridge stopped: {err}");
            }
        });
        Ok(Self {
            receiver,
            task,
            details,
        })
    }

    pub fn next(&self) -> Option<Pending> {
        self.receiver.try_recv().ok()
    }
}

impl Drop for Bridge {
    fn drop(&mut self) {
        self.task.abort();
        let path = Settings::dir().join("mcp-bridge.json");
        if let Ok(bytes) = std::fs::read(&path)
            && serde_json::from_slice::<Value>(&bytes).ok().as_ref() == Some(&self.details)
            && let Err(err) = std::fs::remove_file(path)
        {
            tracing::warn!("removing MCP bridge details: {err}");
        }
    }
}

pub fn call(message: &Message) -> Result<Value> {
    let path = Settings::dir().join("mcp-bridge.json");
    let details: Value = serde_json::from_slice(&std::fs::read(path).context("open Kaleido to use this tool")?)?;
    let port = details["port"]
        .as_u64()
        .filter(|n| *n > 0 && *n <= 65535)
        .context("invalid bridge port")?;
    let token = details["token"].as_str().context("invalid bridge token")?;
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(125)))
        .build()
        .into();
    let mut response = agent
        .post(format!("http://127.0.0.1:{port}/"))
        .header("Authorization", &format!("Bearer {token}"))
        .header("Content-Type", "application/json")
        .send(serde_json::to_string(message)?)
        .context("Kaleido bridge unavailable; open the app")?;
    Ok(serde_json::from_str(&response.body_mut().read_to_string()?)?)
}

#[cfg(test)]
mod tests {
    use super::valid_name;

    #[tokio::test]
    async fn mutation_validation_binds_payload_to_reviewed_resource() {
        let conn = crate::demo::connection(eframe::egui::Context::default()).unwrap();
        let patch = serde_json::json!({"kind":"ConfigMap", "namespace":"default", "name":"config", "payload":{"metadata":{"labels":{"team":"blue"}}}});
        assert!(super::validate_mutation("kaleido_patch_resource", &patch, &conn).is_ok());
        let mut wrong = patch.clone();
        wrong["payload"]["metadata"]["name"] = serde_json::json!("another");
        assert!(super::validate_mutation("kaleido_patch_resource", &wrong, &conn).is_err());
        let mut oversized = patch.clone();
        oversized["payload"]["data"] = serde_json::json!("x".repeat(8192));
        assert!(super::validate_mutation("kaleido_patch_resource", &oversized, &conn).is_err());
        let apply = serde_json::json!({"kind":"ConfigMap", "namespace":"default", "name":"config", "payload":{"apiVersion":"v1", "kind":"ConfigMap", "metadata":{"name":"config"}}});
        assert!(super::validate_mutation("kaleido_apply_resource", &apply, &conn).is_ok());
        assert!(super::validate_mutation("kaleido_apply_resource", &patch, &conn).is_err());
        let command =
            serde_json::json!({"kind":"Pod", "namespace":"default", "name":"pod", "command":["sh", "-c", "whoami"]});
        assert!(super::validate_mutation("kaleido_exec_pod", &command, &conn).is_ok());
        let mut spoofed = command.clone();
        spoofed["command"][0] = serde_json::json!("sh\nAllow once");
        assert!(super::validate_mutation("kaleido_exec_pod", &spoofed, &conn).is_err());
        let script = serde_json::json!({"kind":"Pod", "namespace":"default", "name":"pod", "command":[], "script":"for i in 1 2 3\ndo\n  echo $i\ndone"});
        assert!(super::validate_mutation("kaleido_exec_pod", &script, &conn).is_ok());
        let mut carriage = script.clone();
        carriage["script"] = serde_json::json!("echo a\r\nrm -rf /");
        assert!(super::validate_mutation("kaleido_exec_pod", &carriage, &conn).is_err());
        let mut both = script.clone();
        both["command"] = serde_json::json!(["ls"]);
        assert!(super::validate_mutation("kaleido_exec_pod", &both, &conn).is_err());
        let mut oversized = script.clone();
        oversized["script"] = serde_json::json!("x".repeat(8193));
        assert!(super::validate_mutation("kaleido_exec_pod", &oversized, &conn).is_err());
    }

    #[test]
    fn object_names_cannot_spoof_confirmation_text() {
        assert!(valid_name("web-1.example", 253));
        assert!(valid_name("production", 63));
        assert!(!valid_name("prod\nCluster: another", 63));
        assert!(!valid_name("-foo", 253));
        assert!(!valid_name("", 63));
        assert!(!valid_name("other.ns", 63));
    }
}
