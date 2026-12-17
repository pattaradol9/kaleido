//! A live, in-memory mirror of one resource kind, fed by the Kubernetes watch API.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use eframe::egui;
use futures::StreamExt;
use kube::api::{ApiResource, DynamicObject};
use kube::runtime::watcher;
use kube::{Api, Client};
use tokio::task::JoinHandle;

/// `(namespace, name)`; namespace is empty for cluster-scoped objects.
pub type Key = (String, String);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreState {
    Loading,
    Ready,
    /// The API rejected a list or watch request; retained items may be stale.
    AccessDenied {
        operation: &'static str,
        unauthorized: bool,
        detail: String,
    },
    /// The last watch attempt failed; items may be stale. The watcher keeps retrying with backoff.
    Error(String),
}

pub struct Snapshot {
    pub items: BTreeMap<Key, Arc<DynamicObject>>,
    pub state: StoreState,
    /// Bumped on every change, so views can cache derived data.
    pub revision: u64,
}

pub struct Store {
    inner: Arc<RwLock<Snapshot>>,
    /// Whether anyone read the store since its last repaint; see [`Store::read`].
    looked_at: Arc<AtomicBool>,
    /// The watch feeding the store; `None` for a fixed store.
    task: Option<JoinHandle<()>>,
}

/// Discovery can replace a watch with a different store at the same revision.
/// A cached view must recognize that change without keeping the old watch alive.
#[derive(Clone)]
pub(crate) struct StoreVersion {
    source: std::sync::Weak<Store>,
    revision: u64,
}

impl StoreVersion {
    pub(crate) fn same_store(&self, other: &Self) -> bool {
        self.source.ptr_eq(&other.source)
    }
}

impl PartialEq for StoreVersion {
    fn eq(&self, other: &Self) -> bool {
        self.revision == other.revision && self.same_store(other)
    }
}
impl Eq for StoreVersion {}

impl Drop for Store {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

impl Store {
    pub(crate) fn version(self: &Arc<Self>) -> StoreVersion {
        StoreVersion {
            source: Arc::downgrade(self),
            revision: self.read().revision,
        }
    }

    pub fn start(client: Client, resource: ApiResource, ctx: egui::Context) -> Self {
        Self::start_trimmed(client, resource, ctx, slim)
    }

    /// Like [`Store::start`], keeping only what `trim` leaves of each object. Such a store must
    /// never feed an editor: saving a trimmed object would delete the rest from the cluster.
    pub fn start_trimmed(
        client: Client,
        resource: ApiResource,
        ctx: egui::Context,
        trim: fn(DynamicObject) -> DynamicObject,
    ) -> Self {
        let inner = Arc::new(RwLock::new(Snapshot {
            items: BTreeMap::new(),
            state: StoreState::Loading,
            revision: 0,
        }));
        let api: Api<DynamicObject> = Api::all_with(client, &resource);
        let looked_at = Arc::new(AtomicBool::new(true));
        let task = tokio::spawn(run(api, inner.clone(), looked_at.clone(), ctx, trim));
        Self {
            inner,
            looked_at,
            task: Some(task),
        }
    }

    /// A ready store holding `items` that never changes, for demo mode and tests.
    pub fn fixed(items: impl IntoIterator<Item = DynamicObject>) -> Self {
        let items = items.into_iter().map(|obj| (key(&obj), Arc::new(obj))).collect();
        let inner = Arc::new(RwLock::new(Snapshot {
            items,
            state: StoreState::Ready,
            revision: 1,
        }));
        Self {
            inner,
            looked_at: Default::default(),
            task: None,
        }
    }

    /// The current objects. Reading them asks for a repaint on the next change: a store nothing
    /// on screen reads (another cluster's, a page left long ago) changes without drawing a frame.
    pub fn read(&self) -> std::sync::RwLockReadGuard<'_, Snapshot> {
        // Set before locking, so a change that this read misses is one that sees the flag.
        self.looked_at.store(true, Ordering::Relaxed);
        self.inner.read().unwrap()
    }

    /// How many objects are held, without counting as a look at them.
    pub fn count(&self) -> usize {
        self.inner.read().unwrap().items.len()
    }

    pub fn get(&self, namespace: &str, name: &str) -> Option<Arc<DynamicObject>> {
        self.read()
            .items
            .get(&(namespace.to_string(), name.to_string()))
            .cloned()
    }

    /// All objects, in key order.
    pub fn list(&self) -> Vec<Arc<DynamicObject>> {
        self.read().items.values().cloned().collect()
    }
}

fn key(obj: &DynamicObject) -> Key {
    (
        obj.metadata.namespace.clone().unwrap_or_default(),
        obj.metadata.name.clone().unwrap_or_default(),
    )
}

/// How long to wait for more changes before redrawing for one.
const REPAINT_DELAY: std::time::Duration = std::time::Duration::from_millis(80);

/// Drops what the app never shows, which is a large part of what the API sends: the field
/// ownership records.
fn slim(mut obj: DynamicObject) -> DynamicObject {
    obj.metadata.managed_fields = None;
    obj
}

/// What the sidebar and the custom resource lists read of a CRD: its names and, per version, the
/// printer columns. The OpenAPI schemas it leaves out were nearly half of all objects in memory.
pub fn crd_summary(mut obj: DynamicObject) -> DynamicObject {
    use serde_json::{Map, Value};
    fn pick(from: &mut Value, fields: &[&str]) -> Value {
        let picked = fields.iter().filter_map(|&field| {
            let value = from.get_mut(field)?.take();
            Some((field.to_string(), value))
        });
        Value::Object(picked.collect::<Map<_, _>>())
    }
    obj.metadata.managed_fields = None;
    obj.metadata.annotations = None;
    let mut spec = obj.data.get_mut("spec").map(Value::take).unwrap_or_default();
    if let Some(versions) = spec.get_mut("versions").and_then(Value::as_array_mut) {
        for version in versions {
            *version = pick(version, &["name", "served", "storage", "additionalPrinterColumns"]);
        }
    }
    obj.data = serde_json::json!({ "spec": pick(&mut spec, &["group", "names", "scope", "versions"]) });
    obj
}

async fn run(
    api: Api<DynamicObject>,
    inner: Arc<RwLock<Snapshot>>,
    looked_at: Arc<AtomicBool>,
    ctx: egui::Context,
    trim: fn(DynamicObject) -> DynamicObject,
) {
    let mut stream = watcher(api.clone(), watcher::Config::default()).boxed();
    // Objects of an in-progress relist; swapped in at InitDone so the view never sees half a list.
    let mut pending: BTreeMap<Key, Arc<DynamicObject>> = BTreeMap::new();
    let mut retry_delay = std::time::Duration::from_secs(1);
    let mut last_error: Option<std::time::Instant> = None;

    while let Some(event) = stream.next().await {
        let failed = event.is_err();
        {
            let mut snap = inner.write().unwrap();
            match event {
                Ok(watcher::Event::Init) => pending.clear(),
                Ok(watcher::Event::InitApply(obj)) => {
                    pending.insert(key(&obj), Arc::new(trim(obj)));
                    continue;
                }
                Ok(watcher::Event::InitDone) => {
                    snap.items = std::mem::take(&mut pending);
                    snap.state = StoreState::Ready;
                }
                Ok(watcher::Event::Apply(obj)) => {
                    snap.items.insert(key(&obj), Arc::new(trim(obj)));
                    snap.state = StoreState::Ready;
                }
                Ok(watcher::Event::Delete(obj)) => {
                    snap.items.remove(&key(&obj));
                    snap.state = StoreState::Ready;
                }
                Err(err) => {
                    tracing::warn!(error = %err, "Kubernetes watch interrupted; retrying with a fresh list");
                    snap.state = error_state(&err);
                }
            }
            snap.revision += 1;
        }
        // A busy cluster sends many events a second; one repaint covers a burst of them.
        // Nobody has read the store since the last one: nothing on screen shows the change.
        if looked_at.swap(false, Ordering::Relaxed) {
            ctx.request_repaint_after(REPAINT_DELAY);
        }
        if failed {
            // Resuming a watch can be silent (bookmarks are hidden by kube-runtime), so
            // waiting for Apply to clear the error can leave a healthy idle cluster red
            // forever. Start a new list/watch to verify recovery and refresh the snapshot.
            // Keep the previous items until InitDone, and back off repeated failures.
            if last_error.is_none_or(|at| at.elapsed() >= std::time::Duration::from_secs(60)) {
                retry_delay = std::time::Duration::from_secs(1);
            }
            last_error = Some(std::time::Instant::now());
            pending.clear();
            drop(stream);
            tokio::time::sleep(retry_delay).await;
            retry_delay = (retry_delay * 2).min(std::time::Duration::from_secs(30));
            stream = watcher(api.clone(), watcher::Config::default()).boxed();
        }
    }
}

fn error_state(err: &watcher::Error) -> StoreState {
    let (operation, status) = match err {
        watcher::Error::InitialListFailed(kube::Error::Api(status)) => ("list", status.as_ref()),
        watcher::Error::WatchStartFailed(kube::Error::Api(status))
        | watcher::Error::WatchFailed(kube::Error::Api(status)) => ("watch", status.as_ref()),
        watcher::Error::WatchError(status) => ("watch", status.as_ref()),
        _ => return StoreState::Error(err.to_string()),
    };
    match status.code {
        401 | 403 => StoreState::AccessDenied {
            operation,
            unauthorized: status.code == 401,
            detail: err.to_string(),
        },
        _ => StoreState::Error(err.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_api_authorization_errors_by_operation_and_status() {
        let status = |code| kube::core::Status {
            code,
            message: "server message".into(),
            ..Default::default()
        };
        for (err, operation, unauthorized) in [
            (
                watcher::Error::InitialListFailed(kube::Error::Api(Box::new(status(403)))),
                "list",
                false,
            ),
            (
                watcher::Error::WatchStartFailed(kube::Error::Api(Box::new(status(401)))),
                "watch",
                true,
            ),
            (
                watcher::Error::WatchFailed(kube::Error::Api(Box::new(status(403)))),
                "watch",
                false,
            ),
            (watcher::Error::WatchError(Box::new(status(403))), "watch", false),
        ] {
            assert!(matches!(
                error_state(&err),
                StoreState::AccessDenied { operation: op, unauthorized: auth, .. }
                    if op == operation && auth == unauthorized
            ));
        }
        let transient = watcher::Error::InitialListFailed(kube::Error::Api(Box::new(kube::core::Status {
            code: 503,
            message: "forbidden 403 in unrelated text".into(),
            ..Default::default()
        })));
        assert!(matches!(error_state(&transient), StoreState::Error(_)));
    }

    #[tokio::test]
    async fn a_broken_watch_relists_and_recovers_without_object_changes() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;
        use tokio::time::{Duration, timeout};

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = Client::try_from(kube::Config::new(
            format!("http://{}", listener.local_addr().unwrap()).parse().unwrap(),
        ))
        .unwrap();
        let (recovered_tx, recovered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
        let server = tokio::spawn(async move {
            for step in 0..5 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let mut bytes = [0; 1024];
                while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = socket.read(&mut bytes).await.unwrap();
                    assert!(n > 0);
                    request.extend_from_slice(&bytes[..n]);
                }
                let request = String::from_utf8(request).unwrap();
                if step == 2 {
                    // Kube resumes truncated responses at the last complete version. An expired
                    // version must force a fresh list even when no subsequent object changes.
                    assert!(request.contains("watch=true"));
                    assert!(request.contains("resourceVersion=20"));
                    let body = r#"{"kind":"Status","apiVersion":"v1","status":"Failure","message":"expired","reason":"Expired","code":410}"#;
                    socket.write_all(format!("HTTP/1.1 410 Gone\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
                } else if step == 0 || step == 3 {
                    assert!(!request.contains("watch=true"), "recovery must relist: {request}");
                    let items = if step == 0 {
                        r#"[{"apiVersion":"v1","kind":"ConfigMap","metadata":{"name":"old","resourceVersion":"10"}}]"#
                    } else {
                        "[]"
                    };
                    let body = format!(
                        r#"{{"apiVersion":"v1","kind":"ConfigMapList","metadata":{{"resourceVersion":"20"}},"items":{items}}}"#
                    );
                    socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
                } else {
                    assert!(request.contains("watch=true"));
                    socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n").await.unwrap();
                    if step == 1 {
                        // End the body mid-chunk, as a proxy or broken connection can do.
                        socket.write_all(b"10\r\n{").await.unwrap();
                    } else {
                        recovered_tx.send(()).unwrap();
                        let _ = release_rx.await;
                        return;
                    }
                }
            }
        });
        let store = Store::start(
            client,
            ApiResource::erase::<k8s_openapi::api::core::v1::ConfigMap>(&()),
            egui::Context::default(),
        );
        timeout(Duration::from_secs(5), async {
            loop {
                {
                    let snapshot = store.read();
                    if matches!(snapshot.state, StoreState::Error(_)) {
                        assert_eq!(snapshot.items.len(), 1, "keep the last snapshot while disconnected");
                        break;
                    }
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        timeout(Duration::from_secs(10), recovered_rx).await.unwrap().unwrap();
        // The final watch stays silent: only the successful relist can clear the error.
        {
            let snapshot = store.read();
            assert_eq!(snapshot.state, StoreState::Ready);
            assert!(snapshot.items.is_empty(), "recovery must also remove stale objects");
        }
        drop(store);
        let _ = release_tx.send(());
        server.await.unwrap();
    }

    #[test]
    fn a_crd_summary_keeps_names_and_columns_without_the_schema() {
        let crd: DynamicObject = serde_json::from_value(serde_json::json!({
            "apiVersion": "apiextensions.k8s.io/v1", "kind": "CustomResourceDefinition",
            "metadata": {"name": "certs.example.com", "resourceVersion": "7"},
            "spec": {
                "group": "example.com", "scope": "Namespaced", "conversion": {"strategy": "None"},
                "names": {"kind": "Cert", "plural": "certs"},
                "versions": [{
                    "name": "v1", "served": true, "storage": true,
                    "additionalPrinterColumns": [{"name": "Ready", "type": "string", "jsonPath": ".status.ready"}],
                    "schema": {"openAPIV3Schema": {"type": "object"}}
                }]
            },
            "status": {"acceptedNames": {"kind": "Cert"}}
        }))
        .unwrap();
        let titles = |crd: &DynamicObject| -> Vec<String> {
            crate::k8s::columns::printer_columns(crd)
                .into_iter()
                .map(|c| c.title)
                .collect()
        };
        let summary = crd_summary(crd.clone());
        assert_eq!(titles(&summary), titles(&crd));
        assert_eq!(titles(&summary), ["Ready"]);
        assert_eq!(summary.data["spec"]["names"]["plural"], "certs");
        assert_eq!(summary.data["spec"]["group"], "example.com");
        assert_eq!(summary.metadata.name.as_deref(), Some("certs.example.com"));
        assert!(!summary.data.to_string().contains("openAPIV3Schema"));
        assert!(summary.data.get("status").is_none());
        // A CRD with nothing in it is summarised too, not a panic.
        let bare: DynamicObject = serde_json::from_value(serde_json::json!({"metadata": {"name": "x"}})).unwrap();
        assert_eq!(crd_summary(bare).data["spec"], serde_json::json!({}));
    }

    #[test]
    fn cache_versions_detect_replacements_without_pinning_stores() {
        let original = Arc::new(Store::fixed([]));
        let version = original.version();
        assert!(version == original.version());
        drop(original);
        assert!(version.source.upgrade().is_none());
        assert!(version != Arc::new(Store::fixed([])).version());
    }

    #[test]
    fn counting_is_not_a_look_but_reading_is() {
        let store = Store::fixed([]);
        assert_eq!(store.count(), 0);
        assert!(!store.looked_at.load(Ordering::Relaxed));
        drop(store.read());
        assert!(store.looked_at.load(Ordering::Relaxed));
    }

    #[test]
    fn slim_drops_field_ownership_and_keeps_the_rest() {
        let obj: DynamicObject = serde_json::from_value(serde_json::json!({
            "apiVersion": "v1", "kind": "ConfigMap",
            "metadata": {
                "name": "c", "namespace": "n", "labels": {"a": "b"},
                "managedFields": [{"manager": "kubectl", "operation": "Apply", "fieldsV1": {"f:data": {}}}]
            },
            "data": {"k": "v"}
        }))
        .unwrap();
        assert!(obj.metadata.managed_fields.is_some());
        let slim = slim(obj);
        assert!(slim.metadata.managed_fields.is_none());
        assert_eq!(slim.metadata.name.as_deref(), Some("c"));
        assert_eq!(slim.metadata.labels.as_ref().map(|l| l.len()), Some(1));
        assert_eq!(slim.data["data"]["k"], "v");
    }
}
