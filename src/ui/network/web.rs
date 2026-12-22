//! The browser uses the same parser, completion catalog and Kubernetes names as the Traffic page.
use axum::{
    Json, Router,
    body::Body,
    extract::{DefaultBodyLimit, State},
    http::{Request, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::post,
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use kaleido_observe_proto::Event;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

use super::{
    CHIPS, EXAMPLES, FilterKey, Query, Resolver, Traffic, ai_context, dynamic_values, observe::Feed, service_map,
    traffic_query,
};

struct Session {
    origin: String,
    host: String,
    authorization: String,
    stop: CancellationToken,
    resolver: Resolver,
    feed: Arc<Mutex<Feed>>,
    ai: Vec<crate::ai::Connection>,
    asking: tokio::sync::Mutex<()>,
}

impl super::observe::WebFilters {
    pub fn start(
        origin: String,
        resolver: Resolver,
        feed: Arc<Mutex<Feed>>,
        ai: Vec<crate::ai::Connection>,
    ) -> anyhow::Result<Self> {
        let port = origin
            .strip_prefix("http://127.0.0.1:")
            .and_then(|s| s.parse::<u16>().ok());
        anyhow::ensure!(port.is_some(), "Invalid local Traffic origin");
        let socket = std::net::TcpListener::bind("127.0.0.1:0")?;
        socket.set_nonblocking(true)?;
        let listener = tokio::net::TcpListener::from_std(socket)?;
        let host = listener.local_addr()?;
        let key = URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>());
        let stop = CancellationToken::new();
        let session = Arc::new(Session {
            origin: origin.clone(),
            host: host.to_string(),
            authorization: format!("Bearer {key}"),
            stop: stop.clone(),
            resolver,
            feed,
            ai,
            asking: Default::default(),
        });
        let app = Router::new()
            .route("/filter", post(filter))
            .route("/help", post(help))
            .route("/agents", post(agents))
            .route("/suggest", post(suggest))
            .route("/ask", post(ask))
            .layer(DefaultBodyLimit::max(32 * 1024 * 1024))
            .layer(middleware::from_fn_with_state(session.clone(), authorize))
            .with_state(session);
        let guard = stop.clone().drop_guard();
        tokio::spawn(async move {
            if let Err(e) = axum::serve(listener, app)
                .with_graceful_shutdown(stop.cancelled_owned())
                .await
            {
                tracing::warn!("Traffic filter server stopped: {e}");
            }
        });
        Ok(Self {
            origin,
            address: format!("{}.{key}", host.port()),
            _stop: guard,
        })
    }
}

async fn authorize(State(s): State<Arc<Session>>, req: Request<Body>, next: Next) -> Response {
    let headers = req.headers();
    let value = |name| headers.get(name).and_then(|v| v.to_str().ok());
    if s.stop.is_cancelled() || value(header::HOST) != Some(&s.host) || value(header::ORIGIN) != Some(&s.origin) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let mut res = if req.method() == axum::http::Method::OPTIONS {
        StatusCode::NO_CONTENT.into_response()
    } else if value(header::AUTHORIZATION) == Some(&s.authorization) {
        next.run(req).await
    } else {
        StatusCode::UNAUTHORIZED.into_response()
    };
    let headers = res.headers_mut();
    headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, s.origin.parse().unwrap());
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        "authorization,content-type".parse().unwrap(),
    );
    headers.insert(header::ACCESS_CONTROL_ALLOW_METHODS, "POST".parse().unwrap());
    headers.insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    res
}

async fn agents(State(s): State<Arc<Session>>) -> Json<Value> {
    let feed = s.feed.lock().unwrap();
    let nodes = feed
        .nodes
        .iter()
        .map(|(node, state)| {
            let status = match state {
                super::NodeState::Connecting => "Connecting",
                super::NodeState::Capturing => "Capturing",
                super::NodeState::Failed(_) => "Disconnected",
            };
            let notes = feed
                .notes
                .iter()
                .filter(|((name, _), _)| name == node)
                .map(|(_, note)| note)
                .collect::<Vec<_>>();
            json!({"name":node,"status":status,"notes":notes})
        })
        .collect::<Vec<_>>();
    Json(json!({"nodes":nodes,"sidecars":feed.notes.keys().any(|(_,topic)|topic=="Sidecars")}))
}

async fn help(State(s): State<Arc<Session>>) -> Json<Value> {
    let fields = traffic_query::FIELDS
        .iter()
        .map(|f| json!([f.name, f.help, f.values]))
        .collect::<Vec<_>>();
    Json(json!({"fields":fields, "chips":CHIPS, "examples":EXAMPLES, "ai": !s.ai.is_empty()}))
}

#[derive(serde::Deserialize)]
struct Input {
    query: String,
    #[serde(default)]
    caret: usize,
    #[serde(default)]
    question: String,
    #[serde(default)]
    rows: Vec<Event>,
    #[serde(default)]
    view: ViewOptions,
}

#[derive(Default, serde::Deserialize)]
#[serde(default)]
struct ViewOptions {
    map: bool,
    dns: bool,
    inbound: bool,
    both: bool,
    pair: Option<(String, String)>,
}

async fn suggest(State(s): State<Arc<Session>>, Json(input): Json<Input>) -> Json<Value> {
    let results = traffic_query::suggest(&input.query, input.caret, &|field| {
        dynamic_values(Some(&s.feed), Some(&s.resolver), field)
    });
    let items = results
        .items
        .iter()
        .map(|i| json!([i.insert, i.help]))
        .collect::<Vec<_>>();
    Json(json!({"start":results.start,"end":results.end,"items":items}))
}

async fn ask(State(s): State<Arc<Session>>, Json(input): Json<Input>) -> Json<Value> {
    let Ok(_lock) = s.asking.try_lock() else {
        return Json(json!({"error":"Another suggestion is in progress."}));
    };
    if input.question.trim().is_empty() || input.question.len() > 4096 || input.query.len() > 4096 || s.ai.is_empty() {
        return Json(json!({"error":"Check the question and the AI connection in Preferences."}));
    }
    let context = ai_context(Some(&s.feed), Some(&s.resolver), &input.query);
    // The HTML is provided by a cluster image. A browser request alone cannot spend a provider credential.
    let approved = rfd::AsyncMessageDialog::new()
        .set_title("Kaleido · Traffic Web")
        .set_description(format!(
            "Send this question and query context to your configured AI provider?\n\n{}\n\n{context}",
            input.question
        ))
        .set_buttons(rfd::MessageButtons::YesNo)
        .show()
        .await;
    if approved != rfd::MessageDialogResult::Yes || s.stop.is_cancelled() {
        return Json(json!({"error":"Suggestion cancelled."}));
    }
    let result = crate::ai::with_failover(s.ai.clone(), |c, key| {
        crate::ai::suggest_query(
            c.provider,
            c.endpoint,
            c.model,
            key,
            input.question.clone(),
            context.clone(),
        )
    })
    .await;
    Json(match result {
        Ok(text) if Query::parse(&text).is_ok() => json!({"query":text}),
        _ => json!({"error":"No valid suggestion. Check the connection in Preferences → AI."}),
    })
}

async fn filter(State(s): State<Arc<Session>>, Json(input): Json<Input>) -> Result<Json<Value>, StatusCode> {
    if input.rows.len() > 1000 || input.query.len() > 4096 {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    tokio::task::spawn_blocking(move || evaluate(&s.resolver, input))
        .await
        .map(Json)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

fn evaluate(resolver: &Resolver, input: Input) -> Value {
    if input.query.matches(['(', '-']).count() + input.query.split_whitespace().count() > 128 {
        return json!({"error":"Too many query terms or nested expressions."});
    }
    let query = match Query::parse(&input.query) {
        Ok(q) => q,
        Err(e) => return json!({"error":format!("{} (at character {})",e.message,e.start+1)}),
    };
    let key = FilterKey {
        inbound: input.view.inbound,
        hide_duplicates: !input.view.both,
        pair: if input.view.map { None } else { input.view.pair },
        ..Default::default()
    };
    let mut calls = Vec::new();
    let mut matched = Vec::new();
    for (i, event) in input.rows.into_iter().enumerate() {
        let traffic = match event {
            Event::Http(h) => Traffic::Http(*h),
            Event::Dns(d) => Traffic::Dns(*d),
            Event::Query(q) => Traffic::Query(*q),
            _ => continue,
        };
        if input.view.map && !input.view.dns && matches!(traffic, Traffic::Dns(_)) {
            continue;
        }
        if super::matches(&traffic, &key, &query, Some(resolver)) {
            matched.push(i);
            if input.view.map {
                calls.push(Arc::new(traffic));
            }
        }
    }
    let mut result = json!({"matched":matched,"timed":query.uses_time()});
    if input.view.map {
        calls.sort_by_key(|t| std::cmp::Reverse(t.time_ms()));
        result["graph"] = map_data(&calls, resolver, input.view.dns);
    }
    result
}

fn map_data(calls: &[Arc<Traffic>], resolver: &Resolver, dns: bool) -> Value {
    let graph = service_map::build(calls, Some(resolver), dns);
    let layout = service_map::layout(&graph);
    let nodes = graph
        .nodes
        .iter()
        .zip(layout.cells)
        .map(|(n, (column, row))| {
            json!({
                "key":n.key,"name":n.name,"scope":n.scope,"column":column,"row":row
            })
        })
        .collect::<Vec<_>>();
    let edges = graph
        .edges
        .iter()
        .map(|e| {
            json!({
                "from":e.from,"to":e.to,"requests":e.requests,"errors":e.errors,
                "average":e.average_us(),"p95":e.percentile_us(95),
                "kind":if e.dns {"DNS"} else if e.db {"Database"} else if e.grpc {"gRPC"} else {"HTTP"}
            })
        })
        .collect::<Vec<_>>();
    json!({"nodes":nodes,"edges":edges,"layers":layout.per_layer})
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn browser_filters_require_the_origin_and_key_and_expire() {
        let origin = "http://127.0.0.1:31234";
        let filters =
            super::super::observe::WebFilters::start(origin.into(), Default::default(), Default::default(), vec![])
                .unwrap();
        let (port, key) = filters.address.split_once('.').unwrap();
        let host = format!("127.0.0.1:{port}");
        let send = |origin: String, key: String, host: String| async move {
            let mut socket = tokio::net::TcpStream::connect(&host).await.unwrap();
            let body = r#"{"query":"status:5xx"}"#;
            socket.write_all(format!("POST /filter HTTP/1.1\r\nHost: {host}\r\nOrigin: {origin}\r\nAuthorization: Bearer {key}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
            let mut res = String::new();
            socket.read_to_string(&mut res).await.unwrap();
            res
        };
        assert!(send(origin.into(), key.into(), host.clone()).await.contains("200 OK"));
        assert!(
            send("http://127.0.0.1:31235".into(), key.into(), host.clone())
                .await
                .contains("403 Forbidden")
        );
        assert!(
            send(origin.into(), "wrong".into(), host.clone())
                .await
                .contains("401 Unauthorized")
        );
        drop(filters);
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while tokio::net::TcpStream::connect(&host).await.is_ok() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }

    #[test]
    fn browser_filters_use_desktop_syntax_and_preserve_row_indices() {
        let resolver = Resolver::default();
        let run = |q: &str| {
            evaluate(&resolver,serde_json::from_value(json!({"query":q,"rows":[
            {"type":"notice","message":"hello"},
            {"type":"dns","id":u64::MAX,"node":"first","client":{"ip":"10.1.2.3","port":42111},"server":{"ip":"10.0.0.1","port":53},"qtype":"A","name":"demo.local","rcode":"NXDOMAIN","answers":[],"latency_us":600000,"time_ms":0}
        ]})).unwrap())
        };
        assert_eq!(
            run("(status:5xx OR proto:dns) error:true latency:>500ms src.ip:10.1.*")["matched"],
            json!([1])
        );
        assert_eq!(run("-dns:demo*")["matched"], json!([]));
        assert!(run("age:<5m")["timed"].as_bool().unwrap());
        assert!(run("status:>oops")["error"].is_string());
    }

    #[test]
    fn map_groups_calls_and_drills_down_with_the_same_filters() {
        use crate::k8s::observe::{Group, Named};
        let resolver = Resolver::from_pairs(["10.1.2.3", "10.1.2.4"].map(|ip| {
            (
                ip.into(),
                Named {
                    kind: "Pod",
                    name: ip.into(),
                    namespace: "shop".into(),
                    meshed: false,
                    group: Group {
                        kind: "Deployment".into(),
                        name: "cart".into(),
                        namespace: "shop".into(),
                    },
                },
            )
        }));
        let run = |view: Value| {
            let rows = ["10.1.2.3", "10.1.2.4", "192.0.2.1"].map(|ip| {
                json!({
                    "type":"dns","id":1,"node":"node","client":{"ip":ip,"port":42111},
                    "server":{"ip":"10.0.0.1","port":53},"qtype":"A","name":"demo.local",
                    "rcode":"NXDOMAIN","answers":[],"latency_us":500,"time_ms":0
                })
            });
            evaluate(
                &resolver,
                serde_json::from_value(json!({"query":"","rows":rows,"view":view})).unwrap(),
            )
        };
        assert_eq!(run(json!({"map":true}))["graph"]["edges"], json!([]));
        let graph = run(json!({"map":true,"dns":true}));
        let edges = graph["graph"]["edges"].as_array().unwrap();
        assert_eq!(edges.len(), 2);
        assert!(
            edges
                .iter()
                .any(|e| e["requests"] == 2 && e["errors"] == 2 && e["p95"] == 500)
        );
        assert_eq!(run(json!({"inbound":true}))["matched"], json!([2]));
        assert_eq!(run(json!({"pair":["shop/cart","10.0.0.1"]}))["matched"], json!([0, 1]));
    }
}
