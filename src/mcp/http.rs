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
    if is_authorized(req.headers(), &credentials) {
        Ok(next.run(req).await)
    } else {
        Err(StatusCode::FORBIDDEN)
    }
}

/// A browser page can reach loopback, so a request must come from this client: no Origin header,
/// the Host this server is bound to, and the bearer token from the connection details file.
fn is_authorized(headers: &axum::http::HeaderMap, credentials: &Credentials) -> bool {
    let host_ok = headers.get(header::HOST).and_then(|h| h.to_str().ok()) == Some(credentials.host.as_str());
    let token_ok = headers
        .get(header::AUTHORIZATION)
        .is_some_and(|h| same_secret(h.as_bytes(), credentials.authorization.as_bytes()));
    !headers.contains_key(header::ORIGIN) && host_ok && token_ok
}

/// Compares every byte, so the time taken never shows how much of a guess was right.
pub(super) fn same_secret(given: &[u8], expected: &[u8]) -> bool {
    given.len() == expected.len() && given.iter().zip(expected).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0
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

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn credentials() -> Credentials {
        Credentials {
            authorization: "Bearer secret-token".into(),
            host: "127.0.0.1:7000".into(),
        }
    }

    fn request(host: Option<&str>, auth: Option<&str>, origin: Option<&str>) -> axum::http::HeaderMap {
        let mut headers = axum::http::HeaderMap::new();
        if let Some(host) = host {
            headers.insert(header::HOST, HeaderValue::from_str(host).unwrap());
        }
        if let Some(auth) = auth {
            headers.insert(header::AUTHORIZATION, HeaderValue::from_str(auth).unwrap());
        }
        if let Some(origin) = origin {
            headers.insert(header::ORIGIN, HeaderValue::from_str(origin).unwrap());
        }
        headers
    }

    #[test]
    fn only_this_client_is_let_in() {
        let c = credentials();
        assert!(is_authorized(
            &request(Some("127.0.0.1:7000"), Some("Bearer secret-token"), None),
            &c
        ));
        // A browser page always sends an Origin; it is refused even with the right token.
        assert!(!is_authorized(
            &request(
                Some("127.0.0.1:7000"),
                Some("Bearer secret-token"),
                Some("https://evil.test")
            ),
            &c
        ));
        // A page that reaches the port by another name (DNS rebinding) fails the Host check.
        assert!(!is_authorized(
            &request(Some("evil.test:7000"), Some("Bearer secret-token"), None),
            &c
        ));
        assert!(!is_authorized(&request(None, Some("Bearer secret-token"), None), &c));
        assert!(!is_authorized(&request(Some("127.0.0.1:7000"), None, None), &c));
        assert!(!is_authorized(
            &request(Some("127.0.0.1:7000"), Some("Bearer wrong-token"), None),
            &c
        ));
        assert!(!is_authorized(
            &request(Some("127.0.0.1:7000"), Some("Bearer secret-toke"), None),
            &c
        ));
    }

    #[test]
    fn secrets_compare_in_full() {
        assert!(same_secret(b"abc", b"abc"));
        assert!(!same_secret(b"abc", b"abd"));
        assert!(!same_secret(b"abc", b"ab"));
        assert!(!same_secret(b"", b"x"));
        assert!(same_secret(b"", b""));
    }
}
