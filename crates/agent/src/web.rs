//! Browser subscriptions expire with the desktop connection that authorized them.
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use kaleido_observe_proto::{Event, WEB_PORT};
use tokio::net::TcpListener;
use tokio::sync::{broadcast, watch};

type Events = broadcast::Sender<Arc<Event>>;
type Readers = Arc<Mutex<HashMap<String, watch::Sender<Vec<String>>>>>;

#[derive(Default)]
pub struct Sessions(OnceLock<Readers>);

pub struct Registration(Readers, String);

impl Drop for Registration {
    fn drop(&mut self) {
        self.0.lock().unwrap().remove(&self.1);
    }
}

impl Sessions {
    pub async fn listen(&self, events: Events) -> std::io::Result<()> {
        let listener = TcpListener::bind(("127.0.0.1", WEB_PORT)).await?;
        let readers = self.0.get_or_init(Default::default).clone();
        tokio::spawn(async move {
            if let Err(err) = axum::serve(listener, router(readers, events)).await {
                tracing::warn!("Traffic web stopped: {err}");
            }
        });
        Ok(())
    }

    pub fn register(&self, token: String, ips: Vec<String>) -> Option<Registration> {
        if token.len() != 43
            || !token
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        {
            return None;
        }
        let readers = self.0.get()?;
        if let std::collections::hash_map::Entry::Vacant(entry) = readers.lock().unwrap().entry(token.clone()) {
            entry.insert(watch::channel(ips).0);
        } else {
            return None;
        }
        Some(Registration(readers.clone(), token))
    }
}

fn router(readers: Readers, events: Events) -> Router {
    Router::new()
        .route("/", get(async || {
            ([
                (header::CACHE_CONTROL, "no-store"),
                (header::REFERRER_POLICY, "no-referrer"),
                (header::CONTENT_SECURITY_POLICY, "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src http://127.0.0.1:*; frame-ancestors 'none'; base-uri 'none'"),
            ], Html(include_str!("traffic.html")))
        }))
        .route("/events", get(stream).options(preflight))
        .with_state((readers, events))
}

// Each node has a different forwarded loopback port. Only another local viewer can read its stream.
fn origin(headers: &HeaderMap) -> Result<HeaderMap, StatusCode> {
    let mut response = HeaderMap::new();
    response.insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    if let Some(value) = headers.get(header::ORIGIN) {
        value
            .to_str()
            .ok()
            .and_then(|s| s.strip_prefix("http://127.0.0.1:"))
            .and_then(|s| s.parse::<u16>().ok())
            .ok_or(StatusCode::FORBIDDEN)?;
        response.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, value.clone());
        response.insert(header::VARY, header::ORIGIN.as_str().parse().unwrap());
    }
    Ok(response)
}

async fn preflight(headers: HeaderMap) -> Result<HeaderMap, StatusCode> {
    let mut response = origin(&headers)?;
    response.insert(header::ACCESS_CONTROL_ALLOW_HEADERS, "authorization".parse().unwrap());
    response.insert(header::ACCESS_CONTROL_ALLOW_METHODS, "GET".parse().unwrap());
    Ok(response)
}

async fn stream(
    State((readers, events)): State<(Readers, Events)>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    let mut response = origin(&headers)?;
    let scope = headers
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .and_then(|key| readers.lock().unwrap().get(key).map(watch::Sender::subscribe))
        .ok_or(StatusCode::UNAUTHORIZED)?;
    response.insert(header::CONTENT_TYPE, "application/x-ndjson".parse().unwrap());
    let lines = futures_util::stream::unfold((events.subscribe(), scope), |(mut rx, mut scope)| async move {
        loop {
            tokio::select! {
                biased;
                _ = scope.changed() => return None,
                item = rx.recv() => {
                    let line = match item {
                        Ok(event) if crate::server::wanted(&event, &scope.borrow()) => event.to_line(),
                        Ok(_) => continue,
                        Err(broadcast::error::RecvError::Lagged(missed)) => Event::Lagged { missed }.to_line(),
                        Err(broadcast::error::RecvError::Closed) => return None,
                    };
                    return Some((Ok::<_, std::convert::Infallible>(line), (rx, scope)));
                }
            }
        }
    });
    Ok((response, Body::from_stream(lines)).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    #[tokio::test]
    async fn browser_is_authenticated_scoped_and_ends_with_the_capture() {
        tokio::time::timeout(std::time::Duration::from_secs(4), exercise_browser())
            .await
            .unwrap();
    }

    async fn exercise_browser() {
        let sessions = Sessions::default();
        let readers = sessions.0.get_or_init(Default::default).clone();
        let (events, _) = broadcast::channel(16);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = router(readers, events.clone());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let key = "a".repeat(43);
        let capture = sessions.register(key.clone(), vec!["10.0.0.1".into()]).unwrap();
        assert!(sessions.register(key.clone(), vec![]).is_none());
        let get = |token: String, origin: &'static str| async move {
            let mut socket = tokio::net::TcpStream::connect(addr).await.unwrap();
            socket.write_all(format!("GET /events HTTP/1.1\r\nHost: {addr}\r\nOrigin: {origin}\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
            let mut lines = BufReader::new(socket).lines();
            let status = lines.next_line().await.unwrap().unwrap();
            while !lines.next_line().await.unwrap().unwrap().is_empty() {}
            (status, lines)
        };
        let local = "http://127.0.0.1:34123";
        assert!(get("wrong".into(), local).await.0.contains("401"));
        assert!(get(key.clone(), "https://example.com").await.0.contains("403"));
        let (status, mut lines) = get(key.clone(), local).await;
        assert!(status.contains("200"));
        for ip in ["10.0.0.2", "10.0.0.1"] {
            events
                .send(Arc::new(Event::Dns(Box::new(kaleido_observe_proto::DnsExchange {
                    id: 1,
                    node: "n".into(),
                    time_ms: 1,
                    latency_us: 1,
                    client: kaleido_observe_proto::Endpoint { ip: ip.into(), port: 1 },
                    server: kaleido_observe_proto::Endpoint {
                        ip: "10.0.0.3".into(),
                        port: 53,
                    },
                    name: "test".into(),
                    qtype: "A".into(),
                    rcode: None,
                    answers: vec![],
                }))))
                .unwrap();
        }
        let mut data = String::new();
        while let Some(line) = lines.next_line().await.unwrap() {
            if line.starts_with('{') {
                data = line;
                break;
            }
        }
        assert!(data.contains("10.0.0.1"));
        drop(capture);
        while let Some(line) = lines.next_line().await.unwrap() {
            assert!(!line.starts_with('{'));
        }
        assert!(get(key, local).await.0.contains("401"));
        server.abort();
    }
}
