//! The cluster's own OpenAPI schemas, read to complete field names in the YAML editor. Each group
//! version is fetched once per session. A failed fetch is remembered too, so the editor does not
//! retry on every frame.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use kube::Client;
use serde_json::Value;

/// Documents by apiVersion for one connection. Clusters may serve different schemas for the
/// same version, and a failed fetch on one cluster must not disable completion on another.
#[derive(Default)]
pub struct Cache(Mutex<HashMap<String, Option<Arc<Value>>>>);

impl Cache {
    /// `None` before a fetch has finished; `Some(None)` after one failed.
    pub fn cached(&self, api_version: &str) -> Option<Option<Arc<Value>>> {
        self.0.lock().unwrap().get(api_version).cloned()
    }

    pub fn remember(&self, api_version: &str, doc: Option<Arc<Value>>) {
        self.0.lock().unwrap().insert(api_version.to_string(), doc);
    }
}

/// Fetches the OpenAPI v3 document for `api_version`, such as `apps/v1` or `v1`.
pub async fn fetch(client: Client, api_version: String) -> Result<Arc<Value>> {
    let path = if api_version.contains('/') {
        format!("/openapi/v3/apis/{api_version}")
    } else {
        format!("/openapi/v3/api/{api_version}")
    };
    let request = http::Request::get(path)
        .header(http::header::ACCEPT, "application/json")
        .body(Vec::new())?;
    let text = client
        .request_text(request)
        .await
        .with_context(|| format!("couldn't read the schema for {api_version}"))?;
    Ok(Arc::new(serde_json::from_str(&text).context("the schema isn't JSON")?))
}

/// The object schema of `kind`, found by the group-version-kind each schema declares.
pub fn kind_schema<'a>(doc: &'a Value, api_version: &str, kind: &str) -> Option<&'a Value> {
    let (group, version) = api_version.rsplit_once('/').unwrap_or(("", api_version));
    doc.pointer("/components/schemas")?
        .as_object()?
        .values()
        .find(|schema| {
            schema
                .get("x-kubernetes-group-version-kind")
                .and_then(Value::as_array)
                .is_some_and(|gvks| {
                    gvks.iter()
                        .any(|gvk| gvk["group"] == group && gvk["version"] == version && gvk["kind"] == kind)
                })
        })
}

/// Follows `$ref`s and `allOf` wrappers to the schema they stand for.
pub fn resolve<'a>(doc: &'a Value, mut schema: &'a Value) -> &'a Value {
    // The bound stops a schema that refers to itself.
    for _ in 0..16 {
        if let Some(target) = schema.get("$ref").and_then(Value::as_str) {
            match doc.pointer(target.trim_start_matches('#')) {
                Some(next) => schema = next,
                None => break,
            }
        } else if let Some(first) = schema.get("allOf").and_then(|all| all.get(0)) {
            schema = first;
        } else {
            break;
        }
    }
    schema
}

/// One step down a manifest: a field of a map, or an element of a list.
#[derive(Clone, Debug, PartialEq)]
pub enum Seg {
    Field(String),
    Item,
}

/// The schema reached by following `path` from `root`.
pub fn at<'a>(doc: &'a Value, root: &'a Value, path: &[Seg]) -> Option<&'a Value> {
    let mut schema = resolve(doc, root);
    for seg in path {
        schema = match seg {
            Seg::Field(name) => resolve(doc, schema.get("properties")?.get(name)?),
            Seg::Item => resolve(doc, schema.get("items")?),
        };
    }
    Some(schema)
}

/// The fields of a map schema as `(name, type)`, sorted by name.
pub fn fields(doc: &Value, schema: &Value) -> Vec<(String, String)> {
    let Some(props) = schema.get("properties").and_then(Value::as_object) else {
        return Vec::new();
    };
    let sorted: BTreeMap<&String, &Value> = props.iter().collect();
    sorted
        .into_iter()
        .map(|(name, field)| {
            let ty = resolve(doc, field)
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("object");
            (name.clone(), ty.to_string())
        })
        .collect()
}

/// The allowed values of a schema, when it is an enum of strings.
pub fn enum_values(doc: &Value, schema: &Value) -> Vec<String> {
    resolve(doc, schema)
        .get("enum")
        .and_then(Value::as_array)
        .map(|values| values.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn doc() -> Value {
        json!({
            "components": { "schemas": {
                "io.k8s.api.apps.v1.Deployment": {
                    "x-kubernetes-group-version-kind": [{"group": "apps", "version": "v1", "kind": "Deployment"}],
                    "properties": {
                        "spec": {"$ref": "#/components/schemas/Spec"},
                        "status": {"type": "object"}
                    }
                },
                "Spec": {
                    "properties": {
                        "replicas": {"type": "integer"},
                        "strategy": {"allOf": [{"$ref": "#/components/schemas/Strategy"}]}
                    }
                },
                "Strategy": {"properties": {"type": {"type": "string", "enum": ["Recreate", "RollingUpdate"]}}}
            }}
        })
    }

    #[test]
    fn finds_the_kind_and_walks_refs() {
        let doc = doc();
        let root = kind_schema(&doc, "apps/v1", "Deployment").expect("Deployment schema");
        let names: Vec<String> = fields(&doc, root).into_iter().map(|(n, _)| n).collect();
        assert_eq!(names, ["spec", "status"]);
        let spec = at(&doc, root, &[Seg::Field("spec".into())]).unwrap();
        assert_eq!(fields(&doc, spec)[0], ("replicas".to_string(), "integer".to_string()));
        let strategy = at(
            &doc,
            root,
            &[
                Seg::Field("spec".into()),
                Seg::Field("strategy".into()),
                Seg::Field("type".into()),
            ],
        )
        .unwrap();
        assert_eq!(enum_values(&doc, strategy), ["Recreate", "RollingUpdate"]);
    }

    #[test]
    fn a_kind_from_another_group_is_not_found() {
        assert!(kind_schema(&doc(), "v1", "Deployment").is_none());
    }

    #[test]
    fn connection_caches_keep_schemas_and_failures_apart() {
        let a = Cache::default();
        let b = Cache::default();
        a.remember("example.io/v1", Some(Arc::new(json!({"cluster": "a"}))));
        assert!(b.cached("example.io/v1").is_none());
        b.remember("example.io/v1", None);
        assert_eq!(a.cached("example.io/v1").flatten().unwrap()["cluster"], "a");
        assert_eq!(b.cached("example.io/v1"), Some(None));
    }
}
