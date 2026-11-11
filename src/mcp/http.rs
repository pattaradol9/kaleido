//! Loopback-only MCP over streamable HTTP.

use std::sync::Arc;

use anyhow::{Context, Result};
use axum::{
    Router,
    extract::State,
    http::{Request, StatusCode, header},
    middleware::{self, Next},
    response::Response,
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
};
use tokio_util::sync::CancellationToken;

use crate::{catalog, settings::Settings};

struct Credentials {
    authorization: String,
    host: String,
}

async fn authorize(
    State(credentials): State<Arc<Credentials>>,
    req: Request<axum::body::Body>,
    next: Next,
) -> Result<Response, StatusCode> {
    let headers = req.headers();
    if headers.contains_key(header::ORIGIN)
        || headers.get(header::HOST).and_then(|h| h.to_str().ok()) != Some(credentials.host.as_str())
        || headers.get(header::AUTHORIZATION).and_then(|h| h.to_str().ok()) != Some(credentials.authorization.as_str())
    {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(next.run(req).await)
}

pub async fn serve(demo: bool) -> Result<()> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let token = URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>());
    let dir = Settings::dir();
    std::fs::create_dir_all(&dir)?;
    let path = dir.join("mcp-http.json");
    let details =
        serde_json::json!({"url": format!("http://127.0.0.1:{port}/mcp"), "token": token, "pid":std::process::id()});
    catalog::write_private(&path, &serde_json::to_vec_pretty(&details)?)?;
    let credentials = Arc::new(Credentials {
        authorization: format!("Bearer {token}"),
        host: format!("127.0.0.1:{port}"),
    });
    let cancellation = CancellationToken::new();
    let service = StreamableHttpService::new(
        move || Ok(super::server::Server::new(demo)),
        LocalSessionManager::default().into(),
        StreamableHttpServerConfig::default().with_cancellation_token(cancellation.child_token()),
    );
    let router = Router::new()
        .nest_service("/mcp", service)
        .layer(middleware::from_fn_with_state(credentials, authorize));
    let result = axum::serve(listener, router)
        .with_graceful_shutdown(async {
            if let Err(err) = tokio::signal::ctrl_c().await {
                tracing::warn!("waiting for shutdown: {err}");
            }
        })
        .await
        .context("MCP HTTP server");
    cancellation.cancel();
    // Do not remove another instance's connection details.
    if let Ok(bytes) = std::fs::read(&path)
        && serde_json::from_slice::<serde_json::Value>(&bytes).ok().as_ref() == Some(&details)
        && let Err(err) = std::fs::remove_file(&path)
    {
        tracing::warn!("removing MCP HTTP connection details: {err}");
    }
    result
}
