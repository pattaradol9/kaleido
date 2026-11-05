//! A live, in-memory mirror of one resource kind, fed by the Kubernetes watch API.

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use eframe::egui;
use futures::StreamExt;
use kube::api::{ApiResource, DynamicObject};
use kube::runtime::{WatchStreamExt, watcher};
use kube::{Api, Client};
use tokio::task::JoinHandle;

/// `(namespace, name)`; namespace is empty for cluster-scoped objects.
pub type Key = (String, String);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreState {
    Loading,
    Ready,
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
    /// The watch feeding the store; `None` for a fixed store.
    task: Option<JoinHandle<()>>,
}

impl Drop for Store {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

impl Store {
    pub fn start(client: Client, resource: ApiResource, ctx: egui::Context) -> Self {
        let inner = Arc::new(RwLock::new(Snapshot {
            items: BTreeMap::new(),
            state: StoreState::Loading,
            revision: 0,
        }));
        let api: Api<DynamicObject> = Api::all_with(client, &resource);
        let task = tokio::spawn(run(api, inner.clone(), ctx));
        Self {
            inner,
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
        Self { inner, task: None }
    }

    pub fn read(&self) -> std::sync::RwLockReadGuard<'_, Snapshot> {
        self.inner.read().unwrap()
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

async fn run(api: Api<DynamicObject>, inner: Arc<RwLock<Snapshot>>, ctx: egui::Context) {
    let mut stream = watcher(api, watcher::Config::default()).default_backoff().boxed();
    // Objects of an in-progress relist; swapped in at InitDone so the view never sees half a list.
    let mut pending: BTreeMap<Key, Arc<DynamicObject>> = BTreeMap::new();

    while let Some(event) = stream.next().await {
        let mut snap = inner.write().unwrap();
        match event {
            Ok(watcher::Event::Init) => pending.clear(),
            Ok(watcher::Event::InitApply(obj)) => {
                pending.insert(key(&obj), Arc::new(slim(obj)));
                continue;
            }
            Ok(watcher::Event::InitDone) => {
                snap.items = std::mem::take(&mut pending);
                snap.state = StoreState::Ready;
            }
            Ok(watcher::Event::Apply(obj)) => {
                snap.items.insert(key(&obj), Arc::new(slim(obj)));
                snap.state = StoreState::Ready;
            }
            Ok(watcher::Event::Delete(obj)) => {
                snap.items.remove(&key(&obj));
            }
            Err(err) => {
                snap.state = StoreState::Error(describe_error(&err));
            }
        }
        snap.revision += 1;
        drop(snap);
        // A busy cluster sends many events a second; one repaint covers a burst of them.
        ctx.request_repaint_after(REPAINT_DELAY);
    }
}

fn describe_error(err: &watcher::Error) -> String {
    let text = err.to_string();
    if text.contains("403") || text.to_lowercase().contains("forbidden") {
        format!("Access denied: {text}")
    } else {
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
