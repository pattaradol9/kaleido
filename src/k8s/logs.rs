//! Streams pod and deployment logs into a bounded buffer the log view renders.

use std::collections::{BTreeSet, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Context as _;
use eframe::egui;
use futures::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, Stream, StreamExt, stream::FuturesUnordered};
use k8s_openapi::api::apps::v1::ReplicaSet;
use k8s_openapi::api::core::v1::Pod;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use kube::api::{ListParams, LogParams};
use kube::{Api, Client};
use tokio::sync::Semaphore;
use tokio::task::JoinHandle;
use tokio::time::timeout;

use super::conn::Connection;
use crate::task::Looked;

/// Lines kept in memory per log tab.
const MAX_LINES: usize = 50_000;
/// Total text bytes kept in memory per log tab (caps huge JSON log lines).
const MAX_BYTES: usize = 64 * 1024 * 1024;
/// Repaint coalescing interval while streaming logs.
const REPAINT_DELAY: Duration = Duration::from_millis(80);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const CONCURRENT_LOG_REQUESTS: usize = 8;

#[derive(Debug, Clone, PartialEq)]
pub enum LogTarget {
    Pod {
        name: String,
        container: String,
    },
    /// `selector` is the workload's label selector, so that only its own objects are listed; empty
    /// lists the whole namespace. Ownership is checked by `uid` either way.
    Deployment {
        name: String,
        uid: String,
        selector: String,
    },
    StatefulSet {
        name: String,
        uid: String,
        selector: String,
    },
}

impl LogTarget {
    pub fn name(&self) -> &str {
        match self {
            Self::Pod { name, .. } | Self::Deployment { name, .. } | Self::StatefulSet { name, .. } => name,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct LogQuery {
    pub namespace: String,
    pub target: LogTarget,
    pub tail_lines: i64,
    pub timestamps: bool,
    pub previous: bool,
    pub follow: bool,
}

#[derive(Default)]
pub struct LogBuffer {
    pub lines: VecDeque<Arc<LogLine>>,
    /// Total byte length of `text` across `lines`.
    pub(crate) total_bytes: usize,
    /// The ID of the first retained row, incremented as old lines are dropped.
    pub first_line: usize,
    /// The pods discovered for a deployment, including pods that haven't produced a log yet.
    pub pods: Option<Vec<String>>,
    /// The containers discovered for a deployment, across its pods.
    pub containers: Option<Vec<String>>,
    /// The containers discovered for each pod in a deployment.
    pub pod_containers: Option<std::collections::BTreeMap<String, Vec<String>>>,
    pub error: Option<String>,
    pub finished: bool,
    pub revision: u64,
}

#[derive(Debug)]
pub struct LogLine {
    pub text: String,
    pub pod: Option<Arc<str>>,
    pub container: Option<Arc<str>>,
}

pub struct LogStream {
    pub buffer: Arc<Mutex<LogBuffer>>,
    looked: Arc<Looked>,
    task: JoinHandle<()>,
}

impl Drop for LogStream {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl LogStream {
    pub fn start(conn: &Connection, query: LogQuery, ctx: egui::Context) -> Self {
        let buffer = Arc::new(Mutex::new(LogBuffer::default()));
        let out = buffer.clone();
        let client = conn.client.clone();
        let looked = Arc::new(Looked::default());
        let seen = looked.clone();
        let task = tokio::spawn(async move {
            let result = read_logs(client, &query, &out, &seen, &ctx).await;
            let mut buf = out.lock().unwrap();
            buf.finished = true;
            if let Err(err) = result {
                buf.error = Some(format!("{err:#}"));
            }
            buf.revision += 1;
            ctx.request_repaint();
        });
        Self { buffer, looked, task }
    }

    /// Call before drawing the lines, so that new ones redraw the window.
    pub fn look(&self) {
        self.looked.look();
    }
}

async fn read_logs(
    client: Client,
    query: &LogQuery,
    out: &Mutex<LogBuffer>,
    looked: &Looked,
    ctx: &egui::Context,
) -> anyhow::Result<()> {
    let repaint = || {
        if looked.take() {
            ctx.request_repaint_after(REPAINT_DELAY);
        }
    };
    let api: Api<Pod> = Api::namespaced(client.clone(), &query.namespace);
    let mut params = LogParams {
        follow: query.follow && !query.previous,
        tail_lines: Some(query.tail_lines).filter(|n| *n > 0),
        timestamps: query.timestamps,
        previous: query.previous,
        ..Default::default()
    };
    match &query.target {
        LogTarget::Pod { name, container } => {
            params.container = Some(container.clone()).filter(|c| !c.is_empty());
            let stream = api.log_stream(name, &params).await?;
            pump(lossy_lines(Box::pin(stream)), out, None, None, repaint).await
        }
        LogTarget::Deployment { uid, selector, .. } | LogTarget::StatefulSet { uid, selector, .. } => {
            let list = ListParams {
                label_selector: Some(selector.clone()).filter(|s| !s.is_empty()),
                ..Default::default()
            };
            let sources = if matches!(query.target, LogTarget::StatefulSet { .. }) {
                // A StatefulSet controls its pods itself; a Deployment does so through ReplicaSets.
                pod_sources(&api, &list, "StatefulSet", &HashSet::from([uid.clone()])).await?
            } else {
                deployment_sources(client, &api, &query.namespace, &list, uid).await?
            };
            let mut pods = BTreeSet::new();
            let mut containers = BTreeSet::new();
            let mut pod_containers: std::collections::BTreeMap<String, BTreeSet<String>> =
                std::collections::BTreeMap::new();
            for (pod, container) in &sources {
                pods.insert(pod.to_owned());
                containers.insert(container.to_owned());
                pod_containers
                    .entry(pod.to_owned())
                    .or_default()
                    .insert(container.to_owned());
            }
            {
                let mut buf = out.lock().unwrap();
                buf.pods = Some(pods.into_iter().collect());
                buf.containers = Some(containers.into_iter().collect());
                buf.pod_containers = Some(
                    pod_containers
                        .into_iter()
                        .map(|(p, cs)| (p, cs.into_iter().collect()))
                        .collect(),
                );
            }
            ctx.request_repaint();
            // Bound connection setup. Once opened, every stream can be followed concurrently.
            let requests = Semaphore::new(CONCURRENT_LOG_REQUESTS);
            let mut streams: FuturesUnordered<_> = sources
                .into_iter()
                .map(|(pod, container)| {
                    let mut params = params.clone();
                    params.container = Some(container.clone());
                    let (api, requests, repaint) = (&api, &requests, &repaint);
                    async move {
                        let pod: Arc<str> = pod.into();
                        let container_arc: Arc<str> = container.clone().into();
                        let source = format!("[{pod}/{container}]");
                        let result = async {
                            let permit = requests.acquire().await?;
                            let stream = timeout(REQUEST_TIMEOUT, api.log_stream(&pod, &params))
                                .await
                                .context("timed out opening the log stream")??;
                            drop(permit);
                            let lines =
                                lossy_lines(Box::pin(stream)).map(|line| line.map(|line| format!("{source} {line}")));
                            pump(lines, out, Some(&pod), Some(&container_arc), repaint).await
                        }
                        .await;
                        if let Err(err) = result {
                            publish(
                                out,
                                [format!("{source} Couldn't read logs: {err:#}")],
                                Some(&pod),
                                Some(&container_arc),
                            );
                            ctx.request_repaint();
                        }
                    }
                })
                .collect();
            while streams.next().await.is_some() {}
            Ok(())
        }
    }
}

async fn deployment_sources(
    client: Client,
    pods: &Api<Pod>,
    namespace: &str,
    list: &ListParams,
    deployment_uid: &str,
) -> anyhow::Result<Vec<(String, String)>> {
    let replica_sets: Api<ReplicaSet> = Api::namespaced(client, namespace);
    let owned: HashSet<String> = timeout(REQUEST_TIMEOUT, replica_sets.list(list))
        .await
        .context("timed out listing ReplicaSets")?
        .context("listing ReplicaSets")?
        .items
        .into_iter()
        .filter(|rs| controller_uid(&rs.metadata, "Deployment") == Some(deployment_uid))
        .filter_map(|rs| rs.metadata.uid)
        .collect();
    if owned.is_empty() {
        return Ok(Vec::new());
    }
    pod_sources(pods, list, "ReplicaSet", &owned).await
}

/// Every container of the pods controlled by one of the `kind` objects in `owners`.
async fn pod_sources(
    pods: &Api<Pod>,
    list: &ListParams,
    kind: &str,
    owners: &HashSet<String>,
) -> anyhow::Result<Vec<(String, String)>> {
    let pods = timeout(REQUEST_TIMEOUT, pods.list(list))
        .await
        .context("timed out listing Pods")?
        .context("listing Pods")?;
    let mut sources = Vec::new();
    for pod in pods.items {
        let Some(owner) = controller_uid(&pod.metadata, kind) else {
            continue;
        };
        if !owners.contains(owner) {
            continue;
        }
        if let (Some(name), Some(spec)) = (pod.metadata.name, pod.spec) {
            sources.extend(spec.containers.into_iter().map(|c| (name.clone(), c.name)));
            sources.extend(
                spec.init_containers
                    .into_iter()
                    .flatten()
                    .map(|c| (name.clone(), c.name)),
            );
            sources.extend(
                spec.ephemeral_containers
                    .into_iter()
                    .flatten()
                    .map(|c| (name.clone(), c.name)),
            );
        }
    }
    Ok(sources)
}

fn controller_uid<'a>(meta: &'a ObjectMeta, kind: &str) -> Option<&'a str> {
    meta.owner_references
        .as_ref()?
        .iter()
        .find(|owner| owner.controller == Some(true) && owner.kind == kind)
        .map(|owner| owner.uid.as_str())
}

fn publish(
    out: &Mutex<LogBuffer>,
    lines: impl IntoIterator<Item = String>,
    pod: Option<&Arc<str>>,
    container: Option<&Arc<str>>,
) {
    let mut buf = out.lock().unwrap();
    for text in lines {
        buf.total_bytes = buf.total_bytes.saturating_add(text.len());
        buf.lines.push_back(Arc::new(LogLine {
            text,
            pod: pod.cloned(),
            container: container.cloned(),
        }));
    }
    let mut dropped = 0usize;
    while buf.lines.len() > MAX_LINES || (buf.total_bytes > MAX_BYTES && buf.lines.len() > 1) {
        if let Some(old) = buf.lines.pop_front() {
            buf.total_bytes = buf.total_bytes.saturating_sub(old.text.len());
            dropped += 1;
        }
    }
    buf.first_line += dropped;
    buf.revision += 1;
}

/// Moves the lines of a log into `out` until the log ends or fails, publishing whatever has
/// arrived together under one lock.
///
/// The stream's last word, its end or an error, is kept until what came before it is published,
/// and the stream is not asked again after it: the end often arrives along with the last lines (a
/// short log, a container that has exited), and a finished [`lossy_lines`] panics when polled.
async fn pump(
    mut lines: impl Stream<Item = std::io::Result<String>> + Unpin,
    out: &Mutex<LogBuffer>,
    pod: Option<&Arc<str>>,
    container: Option<&Arc<str>>,
    repaint: impl Fn(),
) -> anyhow::Result<()> {
    let mut batch = Vec::new();
    loop {
        let mut ended = match lines.next().await {
            Some(Ok(line)) => {
                batch.push(line);
                None
            }
            Some(Err(err)) => Some(Err(err)),
            None => Some(Ok(())),
        };
        // Drain whatever else is immediately available.
        while ended.is_none() && batch.len() < 2000 {
            match futures::FutureExt::now_or_never(lines.next()) {
                Some(Some(Ok(line))) => batch.push(line),
                Some(Some(Err(err))) => ended = Some(Err(err)),
                Some(None) => ended = Some(Ok(())),
                None => break,
            }
        }
        publish(out, batch.drain(..), pod, container);
        repaint();
        if let Some(result) = ended {
            return result.map_err(Into::into);
        }
        tokio::task::yield_now().await;
    }
}

/// The most one line holds. A longer one, or output that never ends its line, arrives as several,
/// so that [`MAX_BYTES`] still bounds what a container can make Kaleido keep.
const MAX_LINE_BYTES: u64 = 1024 * 1024;

/// The lines of `reader` without their `\n` or `\r\n`. Containers can log any bytes, as
/// `kubectl logs` shows: bytes that aren't UTF-8 become U+FFFD instead of ending the stream, which
/// is what `AsyncBufReadExt::lines` does with them.
fn lossy_lines<R: AsyncBufRead + Unpin>(reader: R) -> impl Stream<Item = std::io::Result<String>> + Unpin {
    Box::pin(futures::stream::unfold(
        (reader, Vec::new()),
        |(mut reader, mut line)| async move {
            line.clear();
            // One very long line must not leave its buffer behind.
            line.shrink_to(64 * 1024);
            match (&mut reader).take(MAX_LINE_BYTES).read_until(b'\n', &mut line).await {
                Ok(0) => None,
                Ok(_) => {
                    if line.ends_with(b"\n") {
                        line.pop();
                        if line.ends_with(b"\r") {
                            line.pop();
                        }
                    }
                    Some((Ok(String::from_utf8_lossy(&line).into_owned()), (reader, line)))
                }
                Err(err) => Some((Err(err), (reader, line))),
            }
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_line_that_never_ends_arrives_in_pieces() {
        let long = vec![b'x'; MAX_LINE_BYTES as usize * 2 + 10];
        let lines: Vec<_> = lossy_lines(futures::io::Cursor::new(long))
            .map(|line| line.unwrap().len())
            .collect()
            .await;
        assert_eq!(lines, [MAX_LINE_BYTES as usize, MAX_LINE_BYTES as usize, 10]);
    }

    #[tokio::test]
    async fn deployment_logs_cover_both_rollout_replicasets_and_keep_other_streams_on_error() {
        use serde_json::json;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let owner = |kind: &str, name: &str, uid: &str| json!([{"apiVersion": "apps/v1", "kind": kind, "name": name, "uid": uid, "controller": true}]);
        let replica_set = |name: &str, deployment_uid: &str| json!({"metadata": {"name": name, "uid": name, "ownerReferences": owner("Deployment", "web", deployment_uid)}});
        let pod = |name: &str, replica_set: &str, containers, init_containers| {
            json!({
                "metadata": {"name": name, "ownerReferences": owner("ReplicaSet", replica_set, replica_set)},
                "spec": {"containers": containers, "initContainers": init_containers}
            })
        };
        let replica_sets = json!({"metadata": {}, "items": [
            replica_set("old-rs", "web-uid"),
            replica_set("new-rs", "web-uid"),
            replica_set("other-rs", "different-uid")
        ]});
        let pods = json!({"metadata": {}, "items": [
            pod("old-pod", "old-rs", json!([{"name": "app"}]), json!([{"name": "setup"}])),
            pod("new-pod", "new-rs", json!([{"name": "app"}, {"name": "sidecar"}]), json!([])),
            pod("other-pod", "other-rs", json!([{"name": "app"}]), json!([]))
        ]});

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let client = Client::try_from(kube::Config::new(url.parse().unwrap())).unwrap();
        let server = tokio::spawn(async move {
            for _ in 0..6 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let mut bytes = [0; 1024];
                while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = socket.read(&mut bytes).await.unwrap();
                    assert!(n > 0);
                    request.extend_from_slice(&bytes[..n]);
                }
                let request = std::str::from_utf8(&request).unwrap();
                let uri = request.split_whitespace().nth(1).unwrap();
                let (path, params) = uri.split_once('?').unwrap_or((uri, ""));
                let (status, body) = match path {
                    "/apis/apps/v1/namespaces/shop/replicasets" => ("200 OK", replica_sets.to_string()),
                    "/api/v1/namespaces/shop/pods" => ("200 OK", pods.to_string()),
                    "/api/v1/namespaces/shop/pods/old-pod/log" if params.contains("container=setup") => {
                        ("200 OK", "setup complete\n".into())
                    }
                    "/api/v1/namespaces/shop/pods/old-pod/log" => ("200 OK", "old replica\n".into()),
                    "/api/v1/namespaces/shop/pods/new-pod/log" if params.contains("container=sidecar") => (
                        "400 Bad Request",
                        json!({"kind": "Status", "status": "Failure", "code": 400, "message": "container is waiting"})
                            .to_string(),
                    ),
                    "/api/v1/namespaces/shop/pods/new-pod/log" => ("200 OK", "new replica\n".into()),
                    _ => panic!("unexpected request: {uri}"),
                };
                if path.ends_with("/log") {
                    assert!(params.contains("tailLines=5"), "{uri}");
                } else {
                    assert!(params.contains("labelSelector=app%3Dweb"), "{uri}");
                }
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });
        let query = LogQuery {
            namespace: "shop".into(),
            target: LogTarget::Deployment {
                name: "web".into(),
                uid: "web-uid".into(),
                selector: "app=web".into(),
            },
            tail_lines: 5,
            timestamps: false,
            previous: false,
            follow: false,
        };
        let out = Mutex::new(LogBuffer::default());
        let ctx = egui::Context::default();
        let looked = Looked::default();
        let (result, served) = timeout(Duration::from_secs(5), async {
            tokio::join!(read_logs(client, &query, &out, &looked, &ctx), server)
        })
        .await
        .expect("all owned containers should be requested");
        result.unwrap();
        served.unwrap();

        let buf = out.lock().unwrap();
        assert_eq!(buf.pods.as_deref().unwrap(), ["new-pod", "old-pod"]);
        assert_eq!(buf.lines.len(), 4, "{:?}", buf.lines);
        for (pod, expected) in [
            ("old-pod", "[old-pod/app] old replica"),
            ("old-pod", "[old-pod/setup] setup complete"),
            ("new-pod", "[new-pod/app] new replica"),
        ] {
            assert!(
                buf.lines
                    .iter()
                    .any(|line| line.pod.as_deref() == Some(pod) && line.text == expected),
                "{:?}",
                buf.lines
            );
        }
        assert!(
            buf.lines
                .iter()
                .any(|line| line.text.starts_with("[new-pod/sidecar]") && line.text.contains("container is waiting"))
        );
    }

    #[tokio::test]
    async fn stateful_set_logs_read_the_pods_it_controls_itself() {
        use serde_json::json;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let pod = |name: &str, uid: &str| {
            json!({
                "metadata": {"name": name, "ownerReferences": [{"apiVersion": "apps/v1", "kind": "StatefulSet", "name": "db", "uid": uid, "controller": true}]},
                "spec": {"containers": [{"name": "app"}]}
            })
        };
        let pods = json!({"metadata": {}, "items": [pod("db-0", "db-uid"), pod("other-0", "different-uid")]});
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let client = Client::try_from(kube::Config::new(url.parse().unwrap())).unwrap();
        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let mut bytes = [0; 1024];
                while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = socket.read(&mut bytes).await.unwrap();
                    assert!(n > 0);
                    request.extend_from_slice(&bytes[..n]);
                }
                let request = std::str::from_utf8(&request).unwrap();
                let uri = request.split_whitespace().nth(1).unwrap();
                if uri.split('?').next().unwrap().ends_with("/pods") {
                    assert!(uri.contains("labelSelector=app%3Ddb"), "{uri}");
                }
                let body = match uri.split('?').next().unwrap() {
                    "/api/v1/namespaces/shop/pods" => pods.to_string(),
                    "/api/v1/namespaces/shop/pods/db-0/log" => "ready\n".into(),
                    _ => panic!("unexpected request: {uri}"),
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });
        let query = LogQuery {
            namespace: "shop".into(),
            target: LogTarget::StatefulSet {
                name: "db".into(),
                uid: "db-uid".into(),
                selector: "app=db".into(),
            },
            tail_lines: 5,
            timestamps: false,
            previous: false,
            follow: false,
        };
        let out = Mutex::new(LogBuffer::default());
        let ctx = egui::Context::default();
        let looked = Looked::default();
        let (result, served) = timeout(Duration::from_secs(5), async {
            tokio::join!(read_logs(client, &query, &out, &looked, &ctx), server)
        })
        .await
        .expect("the pod's log should be requested");
        result.unwrap();
        served.unwrap();

        let buf = out.lock().unwrap();
        assert_eq!(buf.pods.as_deref().unwrap(), ["db-0"]);
        assert_eq!(buf.lines.len(), 1);
        assert_eq!(buf.lines[0].text, "[db-0/app] ready");
    }

    #[tokio::test]
    async fn bytes_that_are_not_utf8_do_not_end_the_log() {
        let reader = futures::io::Cursor::new(b"first\r\nbad \xff\xfe byte\nlast".to_vec());
        let lines: Vec<String> = lossy_lines(reader).map(Result::unwrap).collect().await;
        assert_eq!(lines, ["first", "bad \u{fffd}\u{fffd} byte", "last"]);
    }

    #[tokio::test]
    async fn a_log_whose_end_arrives_with_its_last_lines_finishes_cleanly() {
        // Lines and end are all there at once, so the end is met while draining.
        let reader = futures::io::Cursor::new(b"one\ntwo\nthree\n".to_vec());
        let out = Mutex::new(LogBuffer::default());
        pump(lossy_lines(reader), &out, None, None, || {}).await.unwrap();
        assert!(
            out.lock()
                .unwrap()
                .lines
                .iter()
                .map(|line| line.text.as_str())
                .eq(["one", "two", "three"])
        );

        let empty = futures::io::Cursor::new(Vec::new());
        pump(lossy_lines(empty), &out, None, None, || {}).await.unwrap();
        assert_eq!(out.lock().unwrap().lines.len(), 3);
    }

    #[tokio::test]
    async fn lines_read_before_a_failure_are_kept() {
        let lines = futures::stream::iter(vec![
            Ok("one".to_string()),
            Ok("two".to_string()),
            Err(std::io::Error::other("connection reset")),
        ]);
        let out = Mutex::new(LogBuffer::default());
        let err = pump(lines, &out, None, None, || {}).await.unwrap_err();
        assert!(err.to_string().contains("connection reset"), "{err}");
        assert!(
            out.lock()
                .unwrap()
                .lines
                .iter()
                .map(|line| line.text.as_str())
                .eq(["one", "two"])
        );
    }

    #[tokio::test]
    async fn only_the_newest_lines_are_kept() {
        let lines = futures::stream::iter((0..MAX_LINES + 5).map(|n| Ok(n.to_string())));
        let out = Mutex::new(LogBuffer::default());
        pump(lines, &out, None, None, || {}).await.unwrap();
        let buf = out.lock().unwrap();
        assert_eq!(buf.lines.len(), MAX_LINES);
        assert_eq!(buf.lines.front().map(|line| line.text.as_str()), Some("5"));
        assert_eq!(buf.first_line, 5);
    }
}
