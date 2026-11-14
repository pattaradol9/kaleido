//! Write operations on cluster objects: the actions in Lens' object menus.

use std::sync::Arc;

use anyhow::{Context as _, Result, bail};
use k8s_openapi::api::core::v1::Pod;
use kube::Api;
use kube::api::{DeleteParams, DynamicObject, EvictParams, ListParams, Patch, PatchParams, PostParams};
use serde_json::{Value, json};

use super::conn::{Connection, kind_key};

/// One SelfSubjectAccessReview, asked exactly like the MCP `kaleido_can_i` tool asks it: the
/// answer is what the API server would decide for this connection's kubeconfig identity.
pub async fn access_review(
    conn: &Connection,
    verb: &str,
    group: &str,
    resource: &str,
    namespace: Option<&str>,
    name: Option<&str>,
    subresource: Option<&str>,
) -> Result<k8s_openapi::api::authorization::v1::SubjectAccessReviewStatus> {
    anyhow::ensure!(
        !conn.is_offline(),
        "authorization checks are unavailable in the offline demo"
    );
    let review: k8s_openapi::api::authorization::v1::SelfSubjectAccessReview =
        serde_json::from_value(json!({
            "spec": {"resourceAttributes": {
                "verb": verb,
                "group": group,
                "resource": resource,
                "namespace": namespace,
                "name": name,
                "subresource": subresource,
            }}
        }))?;
    let api: Api<k8s_openapi::api::authorization::v1::SelfSubjectAccessReview> = Api::all(conn.client.clone());
    api.create(&PostParams::default(), &review)
        .await?
        .status
        .context("the API server returned no authorization decision")
}

fn api(conn: &Connection, key: &str, namespace: &str) -> Result<Api<DynamicObject>> {
    conn.api(key, Some(namespace))
        .with_context(|| format!("the cluster does not serve {key}"))
}

pub async fn delete(conn: Arc<Connection>, key: String, namespace: String, name: String) -> Result<()> {
    let params = DeleteParams::background();
    match api(&conn, &key, &namespace)?.delete(&name, &params).await {
        // Already gone (deleted elsewhere, or a second click): what was asked for is done.
        Err(kube::Error::Api(status)) if status.is_not_found() => Ok(()),
        result => result.map(|_| ()).map_err(Into::into),
    }
}

async fn merge_patch(conn: &Connection, key: &str, namespace: &str, name: &str, patch: Value) -> Result<()> {
    api(conn, key, namespace)?
        .patch(name, &PatchParams::default(), &Patch::Merge(patch))
        .await?;
    Ok(())
}

/// Applies a merge patch, after the API server has validated it with a dry run, so a rejected
/// change is reported without touching the object.
pub async fn patch(conn: Arc<Connection>, key: String, namespace: String, name: String, patch: Value) -> Result<()> {
    let api = api(&conn, &key, &namespace)?;
    api.patch(&name, &PatchParams::default().dry_run(), &Patch::Merge(patch.clone()))
        .await
        .context("The cluster rejected this change")?;
    api.patch(&name, &PatchParams::default(), &Patch::Merge(patch)).await?;
    Ok(())
}

/// Server-side apply with the same reviewed object used for the dry run and the write.
pub async fn apply(conn: Arc<Connection>, key: String, namespace: String, name: String, object: Value) -> Result<()> {
    let api = api(&conn, &key, &namespace)?;
    let params = PatchParams::apply("kaleido-mcp");
    api.patch(&name, &params.clone().dry_run(), &Patch::Apply(object.clone()))
        .await?;
    api.patch(&name, &params, &Patch::Apply(object)).await?;
    Ok(())
}

pub async fn scale(conn: Arc<Connection>, key: String, namespace: String, name: String, replicas: i64) -> Result<()> {
    merge_patch(&conn, &key, &namespace, &name, json!({"spec": {"replicas": replicas}})).await
}

/// Same patch as `kubectl rollout restart`: bump an annotation on the pod template.
pub async fn restart(conn: Arc<Connection>, key: String, namespace: String, name: String) -> Result<()> {
    let now = jiff::Timestamp::now().to_string();
    let patch = json!({"spec": {"template": {"metadata": {"annotations": {
        "kubectl.kubernetes.io/restartedAt": now
    }}}}});
    merge_patch(&conn, &key, &namespace, &name, patch).await
}

/// Points a namespace at an Istio revision or tag and drops `istio-injection`, which would
/// otherwise override the revision. The API server validates it first, as for any patch.
pub async fn relabel_namespace(conn: Arc<Connection>, name: String, revision: String) -> Result<()> {
    let labels = json!({"metadata": {"labels": {"istio-injection": null, "istio.io/rev": revision}}});
    patch(conn, "Namespace".into(), String::new(), name, labels).await
}

/// `kubectl rollout restart` for every Deployment, StatefulSet and DaemonSet in a namespace;
/// returns how many were restarted.
pub async fn restart_namespace(conn: Arc<Connection>, namespace: String) -> Result<usize> {
    let mut restarted = 0;
    for key in ["Deployment.apps", "StatefulSet.apps", "DaemonSet.apps"] {
        let Some(api) = conn.api(key, Some(&namespace)) else {
            continue;
        };
        for obj in api.list(&ListParams::default()).await?.items {
            let name = obj.metadata.name.unwrap_or_default();
            restart(conn.clone(), key.into(), namespace.clone(), name).await?;
            restarted += 1;
        }
    }
    Ok(restarted)
}

pub async fn set_unschedulable(conn: Arc<Connection>, node: String, unschedulable: bool) -> Result<()> {
    merge_patch(
        &conn,
        "Node",
        "",
        &node,
        json!({"spec": {"unschedulable": unschedulable}}),
    )
    .await
}

/// Cordons the node and evicts its pods, skipping DaemonSet-managed and mirror pods like `kubectl drain`.
pub async fn drain(conn: Arc<Connection>, node: String) -> Result<usize> {
    set_unschedulable(conn.clone(), node.clone(), true).await?;
    let pods: Api<Pod> = Api::all(conn.client.clone());
    let list = pods
        .list(&ListParams::default().fields(&format!("spec.nodeName={node}")))
        .await?;
    let mut evicted = 0;
    for pod in list.items {
        let owned_by_ds = pod
            .metadata
            .owner_references
            .iter()
            .flatten()
            .any(|o| o.kind == "DaemonSet");
        let mirror = pod
            .metadata
            .annotations
            .as_ref()
            .is_some_and(|a| a.contains_key("kubernetes.io/config.mirror"));
        if owned_by_ds || mirror {
            continue;
        }
        let (Some(ns), Some(name)) = (pod.metadata.namespace, pod.metadata.name) else {
            continue;
        };
        let eviction = Api::<Pod>::namespaced(conn.client.clone(), &ns)
            .evict(&name, &EvictParams::default())
            .await;
        match eviction {
            Ok(_) => evicted += 1,
            // Gone since the list was read (its Job finished, someone deleted it): nothing is
            // left of it to evict, and the rest of the node still has to be drained.
            Err(kube::Error::Api(status)) if status.is_not_found() => {}
            Err(err) => return Err(err).with_context(|| format!("evicting {ns}/{name}")),
        }
    }
    Ok(evicted)
}

pub async fn set_suspend(conn: Arc<Connection>, namespace: String, name: String, suspend: bool) -> Result<()> {
    merge_patch(
        &conn,
        "CronJob.batch",
        &namespace,
        &name,
        json!({"spec": {"suspend": suspend}}),
    )
    .await
}

/// Runs a CronJob now by creating a Job from its template, like `kubectl create job --from=cronjob/x`.
pub async fn trigger_cronjob(conn: Arc<Connection>, namespace: String, name: String) -> Result<String> {
    let cronjobs = api(&conn, "CronJob.batch", &namespace)?;
    let cj = cronjobs.get(&name).await?;
    let template = cj.data.pointer("/spec/jobTemplate").cloned().unwrap_or(json!({}));
    let job_name = manual_job_name(&name, jiff::Timestamp::now().as_second() % 100_000);
    let mut annotations = template.pointer("/metadata/annotations").cloned().unwrap_or(json!({}));
    annotations["cronjob.kubernetes.io/instantiate"] = json!("manual");
    let job = json!({
        "apiVersion": "batch/v1",
        "kind": "Job",
        "metadata": {
            "name": job_name,
            "namespace": namespace,
            "labels": template.pointer("/metadata/labels").cloned().unwrap_or(json!({})),
            "annotations": annotations,
            "ownerReferences": [{
                "apiVersion": "batch/v1",
                "kind": "CronJob",
                "name": name,
                "uid": cj.metadata.uid,
                "controller": true,
                "blockOwnerDeletion": true,
            }],
        },
        "spec": template.pointer("/spec").cloned().unwrap_or(json!({})),
    });
    let job: DynamicObject = serde_json::from_value(job)?;
    api(&conn, "Job.batch", &namespace)?
        .create(&PostParams::default(), &job)
        .await?;
    Ok(job_name)
}

/// `<cronjob>-manual-<stamp>`, cut to the 63 characters a Job name may have: the Job controller
/// copies the name into a label value, so a longer one is rejected. A CronJob name can be 52 long.
fn manual_job_name(cronjob: &str, stamp: i64) -> String {
    let suffix = format!("-manual-{stamp}");
    let base: String = cronjob.chars().take(63usize.saturating_sub(suffix.len())).collect();
    // A cut can leave a `.` just before the suffix's `-`, which a DNS name doesn't allow.
    format!("{}{suffix}", base.trim_end_matches(['-', '.']))
}

fn key_of(obj: &DynamicObject) -> Result<String> {
    let types = obj.types.as_ref().context("document has no apiVersion/kind")?;
    let group = types.api_version.rsplit_once('/').map(|(g, _)| g).unwrap_or("");
    Ok(kind_key(group, &types.kind))
}

/// Parses one or more YAML documents into objects.
pub fn parse_yaml(text: &str) -> Result<Vec<DynamicObject>> {
    let mut objects = Vec::new();
    for doc in serde_yaml_ng::Deserializer::from_str(text) {
        let value: Value = serde::Deserialize::deserialize(doc).context("invalid YAML")?;
        if value.is_null() {
            continue;
        }
        objects.push(serde_json::from_value(value).context("not a Kubernetes object")?);
    }
    if objects.is_empty() {
        bail!("no objects in the document");
    }
    Ok(objects)
}

/// Creates every object in a YAML stream; returns `Kind/name` for each one created.
pub async fn create_yaml(conn: Arc<Connection>, text: String, default_namespace: String) -> Result<Vec<String>> {
    let mut created = Vec::new();
    for mut obj in parse_yaml(&text)? {
        let key = key_of(&obj)?;
        let info = conn
            .resource(&key)
            .with_context(|| format!("the cluster does not serve {key}"))?;
        let namespace = if info.namespaced {
            let ns = obj.metadata.namespace.clone().unwrap_or(default_namespace.clone());
            obj.metadata.namespace = Some(ns.clone());
            ns
        } else {
            String::new()
        };
        let made = api(&conn, &key, &namespace)?
            .create(&PostParams::default(), &obj)
            .await
            .with_context(|| format!("creating {key} {}", obj.metadata.name.clone().unwrap_or_default()))
            // Objects made before the failure stay in the cluster: say which, so creating the
            // document again (which would trip over them) isn't the obvious next step.
            .map_err(|err| {
                if created.is_empty() {
                    err
                } else {
                    err.context(format!("{} created, then", created.join(", ")))
                }
            })?;
        created.push(format!(
            "{}/{}",
            info.resource.kind,
            made.metadata.name.unwrap_or_default()
        ));
    }
    Ok(created)
}

/// Replaces an object with edited YAML. The resourceVersion in the text guards against lost updates.
pub async fn replace_yaml(conn: Arc<Connection>, text: String) -> Result<DynamicObject> {
    let mut objects = parse_yaml(&text)?;
    anyhow::ensure!(objects.len() == 1, "edit one object at a time");
    let obj = objects.remove(0);
    let key = key_of(&obj)?;
    let name = obj.metadata.name.clone().context("metadata.name is required")?;
    let namespace = obj.metadata.namespace.clone().unwrap_or_default();
    Ok(api(&conn, &key, &namespace)?
        .replace(&name, &PostParams::default(), &obj)
        .await?)
}

/// Applies every object in a YAML stream with server-side apply, so running it again with
/// changes updates the objects instead of failing; returns `Kind/name` for each one.
pub async fn apply_yaml(conn: Arc<Connection>, text: String, default_namespace: String) -> Result<Vec<String>> {
    let mut applied = Vec::new();
    for mut obj in parse_yaml(&text)? {
        let key = key_of(&obj)?;
        let info = conn
            .resource(&key)
            .with_context(|| format!("the cluster does not serve {key}"))?;
        let name = obj.metadata.name.clone().context("metadata.name is required")?;
        let namespace = if info.namespaced {
            let ns = obj.metadata.namespace.clone().unwrap_or(default_namespace.clone());
            obj.metadata.namespace = Some(ns.clone());
            ns
        } else {
            String::new()
        };
        api(&conn, &key, &namespace)?
            .patch(&name, &PatchParams::apply("kaleido").force(), &Patch::Apply(&obj))
            .await
            .with_context(|| format!("applying {key} {name}"))?;
        applied.push(format!("{}/{name}", info.resource.kind));
    }
    Ok(applied)
}

/// A bounded, non-interactive exec. Approval happens in the application before this is called.
pub async fn mcp_exec(
    conn: Arc<Connection>,
    namespace: String,
    name: String,
    container: Option<String>,
    command: Vec<String>,
) -> Result<Value> {
    use tokio::io::AsyncReadExt;
    let pods: Api<Pod> = Api::namespaced(conn.client.clone(), &namespace);
    let params = kube::api::AttachParams {
        container,
        ..Default::default()
    };
    let mut process =
        tokio::time::timeout(std::time::Duration::from_secs(15), pods.exec(&name, command, &params)).await??;
    let stdout = process.stdout().context("exec stdout unavailable")?;
    let stderr = process.stderr().context("exec stderr unavailable")?;
    let status = process.take_status().context("exec status unavailable")?;
    let read = async {
        let mut out = Vec::new();
        let mut err = Vec::new();
        let mut stdout = stdout.take(100_001);
        let mut stderr = stderr.take(100_001);
        let (a, b, status) = tokio::join!(stdout.read_to_end(&mut out), stderr.read_to_end(&mut err), status);
        a?;
        b?;
        Ok::<_, anyhow::Error>((out, err, status))
    };
    let (out, err, status) = match tokio::time::timeout(std::time::Duration::from_secs(30), read).await {
        Ok(result) => result?,
        Err(_) => {
            process.abort();
            bail!("exec timed out; remote process may continue");
        }
    };
    let truncated = out.len() > 100_000 || err.len() > 100_000;
    if truncated {
        process.abort();
    } else {
        process.join().await?;
    }
    Ok(
        json!({"stdout":String::from_utf8_lossy(&out[..out.len().min(100_000)]),"stderr":String::from_utf8_lossy(&err[..err.len().min(100_000)]),"status":status,"truncated":truncated}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_manual_job_name_fits_a_label_value() {
        assert_eq!(manual_job_name("backup", 4242), "backup-manual-4242");
        let longest = "a".repeat(52);
        let name = manual_job_name(&longest, 99_999);
        assert_eq!(name.len(), 63);
        assert!(name.ends_with("-manual-99999"));
        // Cut after 50 chars, right after the dot.
        let dotted = format!("{}.bc", "a".repeat(49));
        assert_eq!(
            manual_job_name(&dotted, 99_999),
            format!("{}-manual-99999", "a".repeat(49))
        );
    }
}
