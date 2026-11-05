//! The config maps and secrets a workload's pods use, read from its pod template.

use std::collections::BTreeMap;

use kube::api::DynamicObject;
use serde_json::Value;

use super::util::{get, varr, vstr};

/// One config map or secret, and the ways the pod template uses it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reference {
    pub name: String,
    /// Short phrases such as `env DB_HOST` or `mounted at /etc/app`, in the order they were found.
    pub uses: Vec<String>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct References {
    pub config_maps: Vec<Reference>,
    pub secrets: Vec<Reference>,
}

impl References {
    pub fn is_empty(&self) -> bool {
        self.config_maps.is_empty() && self.secrets.is_empty()
    }
}

/// The pod spec of a Pod, or the pod template of a Deployment, Job, CronJob and the like.
fn pod_spec(obj: &DynamicObject) -> Option<&Value> {
    ["/spec/template/spec", "/spec/jobTemplate/spec/template/spec"]
        .iter()
        .find_map(|pointer| get(obj, pointer))
        .or_else(|| get(obj, "/spec").filter(|spec| spec.get("containers").is_some()))
}

#[derive(Default)]
struct Found(BTreeMap<String, Vec<String>>);

impl Found {
    fn add(&mut self, name: &str, usage: String) {
        if name.is_empty() {
            return;
        }
        let uses = self.0.entry(name.to_string()).or_default();
        if !uses.contains(&usage) {
            uses.push(usage);
        }
    }

    fn into_list(self) -> Vec<Reference> {
        self.0
            .into_iter()
            .map(|(name, uses)| Reference { name, uses })
            .collect()
    }
}

/// Every config map and secret the object's pods read: through environment variables, mounted
/// volumes and image pull secrets. Objects that run no pods give nothing.
pub fn references(obj: &DynamicObject) -> References {
    let Some(spec) = pod_spec(obj) else {
        return References::default();
    };
    let (mut config_maps, mut secrets) = (Found::default(), Found::default());
    let containers = || varr(spec, "/containers").iter().chain(varr(spec, "/initContainers"));

    let mut mounts: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for container in containers() {
        for mount in varr(container, "/volumeMounts") {
            mounts
                .entry(vstr(mount, "/name"))
                .or_default()
                .push(vstr(mount, "/mountPath"));
        }
    }
    for volume in varr(spec, "/volumes") {
        let name = vstr(volume, "/name");
        let usage = match mounts.get(name) {
            Some(paths) => format!("mounted at {}", paths.join(", ")),
            None => format!("volume {name}"),
        };
        config_maps.add(vstr(volume, "/configMap/name"), usage.clone());
        secrets.add(vstr(volume, "/secret/secretName"), usage.clone());
        for source in varr(volume, "/projected/sources") {
            config_maps.add(vstr(source, "/configMap/name"), usage.clone());
            secrets.add(vstr(source, "/secret/name"), usage.clone());
        }
    }

    for container in containers() {
        for env in varr(container, "/env") {
            let usage = format!("env {}", vstr(env, "/name"));
            config_maps.add(vstr(env, "/valueFrom/configMapKeyRef/name"), usage.clone());
            secrets.add(vstr(env, "/valueFrom/secretKeyRef/name"), usage);
        }
        for source in varr(container, "/envFrom") {
            let prefix = vstr(source, "/prefix");
            let usage = if prefix.is_empty() {
                "all keys as env".to_string()
            } else {
                format!("all keys as env, prefixed {prefix}")
            };
            config_maps.add(vstr(source, "/configMapRef/name"), usage.clone());
            secrets.add(vstr(source, "/secretRef/name"), usage);
        }
    }
    for pull in varr(spec, "/imagePullSecrets") {
        secrets.add(vstr(pull, "/name"), "image pull".into());
    }

    References {
        config_maps: config_maps.into_list(),
        secrets: secrets.into_list(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn object(value: Value) -> DynamicObject {
        serde_json::from_value(value).unwrap()
    }

    fn deployment() -> DynamicObject {
        object(json!({
            "apiVersion": "apps/v1", "kind": "Deployment", "metadata": {"name": "web"},
            "spec": {"template": {"spec": {
                "imagePullSecrets": [{"name": "registry"}],
                "containers": [{
                    "name": "app",
                    "env": [
                        {"name": "DB_HOST", "valueFrom": {"configMapKeyRef": {"name": "db", "key": "host"}}},
                        {"name": "DB_PASS", "valueFrom": {"secretKeyRef": {"name": "db-creds", "key": "pass"}}},
                        {"name": "PLAIN", "value": "x"},
                        {"name": "FIELD", "valueFrom": {"fieldRef": {"fieldPath": "metadata.name"}}}
                    ],
                    "envFrom": [{"configMapRef": {"name": "common"}}, {"secretRef": {"name": "db-creds"}, "prefix": "DB_"}],
                    "volumeMounts": [{"name": "conf", "mountPath": "/etc/app"}, {"name": "tls", "mountPath": "/etc/tls"}]
                }],
                "initContainers": [{"name": "init", "volumeMounts": [{"name": "conf", "mountPath": "/init"}]}],
                "volumes": [
                    {"name": "conf", "configMap": {"name": "app-config"}},
                    {"name": "tls", "secret": {"secretName": "app-tls"}},
                    {"name": "scratch", "emptyDir": {}},
                    {"name": "bundle", "projected": {"sources": [{"configMap": {"name": "common"}}, {"secret": {"name": "extra"}}]}}
                ]
            }}}
        }))
    }

    fn names(list: &[Reference]) -> Vec<&str> {
        list.iter().map(|r| r.name.as_str()).collect()
    }

    #[test]
    fn finds_config_maps_in_env_volumes_and_projections() {
        let refs = references(&deployment());
        assert_eq!(names(&refs.config_maps), ["app-config", "common", "db"]);
        let uses = |name: &str| refs.config_maps.iter().find(|r| r.name == name).unwrap().uses.clone();
        assert_eq!(uses("app-config"), ["mounted at /etc/app, /init"]);
        assert_eq!(uses("db"), ["env DB_HOST"]);
        assert_eq!(uses("common"), ["volume bundle", "all keys as env"]);
    }

    #[test]
    fn finds_secrets_including_image_pull_secrets() {
        let refs = references(&deployment());
        assert_eq!(names(&refs.secrets), ["app-tls", "db-creds", "extra", "registry"]);
        let creds = refs.secrets.iter().find(|r| r.name == "db-creds").unwrap();
        assert_eq!(creds.uses, ["env DB_PASS", "all keys as env, prefixed DB_"]);
        let pull = refs.secrets.iter().find(|r| r.name == "registry").unwrap();
        assert_eq!(pull.uses, ["image pull"]);
    }

    #[test]
    fn reads_pods_and_cron_jobs_too() {
        let pod = object(json!({
            "kind": "Pod", "metadata": {"name": "p"},
            "spec": {"containers": [{"name": "c", "envFrom": [{"configMapRef": {"name": "cm"}}]}]}
        }));
        assert_eq!(names(&references(&pod).config_maps), ["cm"]);
        let cron = object(json!({
            "kind": "CronJob", "metadata": {"name": "c"},
            "spec": {"jobTemplate": {"spec": {"template": {"spec": {
                "containers": [{"name": "c", "envFrom": [{"secretRef": {"name": "s"}}]}]
            }}}}}
        }));
        assert_eq!(names(&references(&cron).secrets), ["s"]);
    }

    #[test]
    fn objects_without_pods_and_unused_templates_give_nothing() {
        let service = object(json!({"kind": "Service", "metadata": {"name": "s"}, "spec": {"ports": []}}));
        assert!(references(&service).is_empty());
        let plain = object(json!({
            "kind": "Deployment", "metadata": {"name": "d"},
            "spec": {"template": {"spec": {"containers": [{"name": "c", "env": [{"name": "A", "value": "1"}]}]}}}
        }));
        assert!(references(&plain).is_empty());
    }
}
