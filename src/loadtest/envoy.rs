//! Read the active Istio gateway route order through Kubernetes pod port-forwarding.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use http_body_util::{BodyExt, Empty, Limited};
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use k8s_openapi::api::core::v1::Pod;
use kube::{Api, Client};
use serde::Deserialize;
use serde_json::Value;

use super::preflight::{Cluster, TrafficChain, host_of, pod_ready};
use super::stats::HttpTarget;
use crate::k8s::util;

const ADMIN_PORT: u16 = 15000;
const READ_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_GATEWAY_PODS: usize = 8;
const MAX_ROUTE_DUMP: usize = 4 * 1024 * 1024;

type ObjectName = (String, String);
pub(crate) type Sources = BTreeMap<ObjectName, Gateway>;

#[derive(Debug, Default, PartialEq, Eq, Clone)]
pub(crate) struct Gateway {
    pods: BTreeSet<ObjectName>,
    listeners: BTreeSet<String>,
}

pub(crate) fn sources(cluster: &Cluster, chains: &[TrafficChain]) -> Sources {
    if cluster.loading || cluster.unreadable.iter().any(|kind| kind == "Pods") {
        return Sources::new();
    }
    let gateways: BTreeSet<_> = chains
        .iter()
        .filter(|chain| chain.ambiguous)
        .flat_map(|chain| &chain.hops)
        .filter(|hop| hop.kind == "Istio Gateway")
        .map(|hop| (hop.namespace.as_str(), hop.name.as_str()))
        .collect();
    cluster
        .istio_gateways
        .iter()
        .filter_map(|gateway| {
            let id = (util::namespace(gateway), util::name(gateway));
            if !gateways.contains(&id) {
                return None;
            }
            let selector = util::get(gateway, "/spec/selector")?;
            let pods: BTreeSet<_> = cluster
                .pods
                .iter()
                .filter(|pod| {
                    pod_ready(pod)
                        && util::selector_matches(selector, pod)
                        && util::arr_at(pod, "/spec/containers")
                            .iter()
                            .any(|c| util::vstr(c, "/name") == "istio-proxy")
                })
                .map(|pod| (util::namespace(pod).to_string(), util::name(pod).to_string()))
                .collect();
            if pods.is_empty() || pods.len() > MAX_GATEWAY_PODS {
                return None;
            }
            let listeners: BTreeSet<_> = util::arr_at(gateway, "/spec/servers")
                .iter()
                .filter_map(|server| {
                    let port = server.pointer("/port/number")?.as_u64()?;
                    let name = util::vstr(server, "/port/name");
                    match util::vstr(server, "/port/protocol") {
                        "HTTP" | "HTTP2" | "GRPC" => Some(format!("http.{port}")),
                        "HTTPS" if !matches!(util::vstr(server, "/tls/mode"), "PASSTHROUGH" | "AUTO_PASSTHROUGH") => {
                            Some(format!("https.{port}.{name}.{}.{}", id.1, id.0))
                        }
                        _ => None,
                    }
                })
                .collect();
            (!listeners.is_empty()).then(|| ((id.0.to_string(), id.1.to_string()), Gateway { pods, listeners }))
        })
        .collect()
}

#[derive(Default)]
pub(crate) struct Routes {
    sources: Sources,
    pods: BTreeMap<ObjectName, Vec<Listener>>,
}

pub(crate) async fn read(client: Client, sources: Sources) -> Routes {
    let pods: BTreeSet<_> = sources
        .values()
        .flat_map(|gateway| gateway.pods.iter().cloned())
        .collect();
    let reads = futures::future::join_all(pods.into_iter().map(|(namespace, pod)| {
        let client = client.clone();
        async move {
            let result = tokio::time::timeout(READ_TIMEOUT, read_pod(client, &namespace, &pod)).await;
            match result {
                Ok(Ok(listeners)) => Some(((namespace, pod), listeners)),
                Ok(Err(err)) => {
                    tracing::debug!(%namespace, %pod, %err, "could not read Istio gateway routes");
                    None
                }
                Err(_) => {
                    tracing::debug!(%namespace, %pod, "reading Istio gateway routes timed out");
                    None
                }
            }
        }
    }))
    .await;
    Routes {
        sources,
        pods: reads.into_iter().flatten().collect(),
    }
}

async fn read_pod(client: Client, namespace: &str, pod: &str) -> Result<Vec<Listener>> {
    let pods: Api<Pod> = Api::namespaced(client, namespace);
    let mut forward = pods.portforward(pod, &[ADMIN_PORT]).await?;
    let stream = forward.take_stream(ADMIN_PORT).context("missing Envoy admin stream")?;
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
    let drive = tokio::spawn(connection);
    let response = async {
        let request = http::Request::builder()
            .uri("/config_dump?resource=dynamic_route_configs")
            .header(http::header::HOST, "localhost")
            .header(http::header::CONNECTION, "close")
            .body(Empty::<Bytes>::new())?;
        let response = sender.send_request(request).await?;
        ensure!(response.status().is_success(), "Envoy returned {}", response.status());
        let body = Limited::new(response.into_body(), MAX_ROUTE_DUMP)
            .collect()
            .await
            .map_err(|err| anyhow::anyhow!("reading Envoy route dump: {err}"))?;
        let dump: Dump = serde_json::from_slice(&body.to_bytes()).context("decoding the Envoy route dump")?;
        Ok(dump.configs.into_iter().map(|config| config.route_config).collect())
    }
    .await;
    drive.abort();
    response
}

#[derive(Deserialize)]
struct Dump {
    configs: Vec<DynamicRoute>,
}

#[derive(Deserialize)]
struct DynamicRoute {
    #[serde(alias = "routeConfig")]
    route_config: Listener,
}

#[derive(Deserialize)]
struct Listener {
    name: String,
    #[serde(default, alias = "ignorePortInHostMatching")]
    ignore_port_in_host_matching: bool,
    #[serde(alias = "virtualHosts")]
    virtual_hosts: Vec<VirtualHost>,
}

#[derive(Deserialize)]
struct VirtualHost {
    domains: Vec<String>,
    routes: Vec<EnvoyRoute>,
}

#[derive(Deserialize)]
struct EnvoyRoute {
    #[serde(rename = "match")]
    matcher: Value,
    #[serde(default)]
    route: Value,
    #[serde(default)]
    metadata: Value,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Destination<'a> {
    pub namespace: &'a str,
    pub service: &'a str,
    pub virtual_service: Option<(&'a str, &'a str)>,
}

impl Routes {
    /// A single first-match destination agreed by all ready gateway replicas.
    pub(crate) fn destination(&self, namespace: &str, gateway: &str, target: &HttpTarget) -> Option<Destination<'_>> {
        let gateway = self.sources.get(&(namespace.to_string(), gateway.to_string()))?;
        let mut destination = None;
        for pod in &gateway.pods {
            let mut seen = false;
            for listener in self
                .pods
                .get(pod)?
                .iter()
                .filter(|l| gateway.listeners.contains(&l.name))
            {
                let Some(host) = listener.virtual_host(&target.origin) else {
                    continue;
                };
                let matched = host.destination(target)?;
                if destination.as_ref().is_some_and(|previous| *previous != matched) {
                    return None;
                }
                destination = Some(matched);
                seen = true;
            }
            if !seen {
                return None;
            }
        }
        destination
    }
}

impl Listener {
    fn virtual_host(&self, origin: &str) -> Option<&VirtualHost> {
        let authority = origin.split_once("://")?.1;
        let authority = if self.ignore_port_in_host_matching {
            host_of(origin)
        } else {
            authority
        };
        let authority = authority.to_ascii_lowercase();
        self.virtual_hosts
            .iter()
            .filter_map(|host| {
                let score = host
                    .domains
                    .iter()
                    .filter_map(|domain| domain_score(domain, &authority))
                    .max()?;
                Some((score, host))
            })
            .max_by_key(|(score, _)| *score)
            .map(|(_, host)| host)
    }
}

fn domain_score(domain: &str, authority: &str) -> Option<(u8, usize)> {
    let domain = domain.to_ascii_lowercase();
    if domain == authority {
        Some((3, domain.len()))
    } else if domain == "*" {
        Some((0, 0))
    } else if let Some(suffix) = domain.strip_prefix('*') {
        (authority.len() > suffix.len() && authority.ends_with(suffix)).then_some((2, suffix.len()))
    } else if let Some(prefix) = domain.strip_suffix('*') {
        (authority.len() > prefix.len() && authority.starts_with(prefix)).then_some((1, prefix.len()))
    } else {
        None
    }
}

impl VirtualHost {
    fn destination(&self, target: &HttpTarget) -> Option<Destination<'_>> {
        for route in &self.routes {
            if route_matches(&route.matcher, target)? {
                return route.destination();
            }
        }
        None
    }
}

fn route_matches(matcher: &Value, target: &HttpTarget) -> Option<bool> {
    let fields = matcher.as_object()?;
    let sensitive = fields
        .get("case_sensitive")
        .or_else(|| fields.get("caseSensitive"))
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let path = if sensitive {
        target.path.clone()
    } else {
        target.path.to_ascii_lowercase()
    };
    let normalize = |p: &str| {
        if sensitive {
            p.to_string()
        } else {
            p.to_ascii_lowercase()
        }
    };
    let matches = if let Some(prefix) = fields.get("prefix").and_then(Value::as_str) {
        path.starts_with(&normalize(prefix))
    } else if let Some(exact) = fields.get("path").and_then(Value::as_str) {
        path == normalize(exact)
    } else if let Some(prefix) = fields
        .get("path_separated_prefix")
        .or_else(|| fields.get("pathSeparatedPrefix"))
        .and_then(Value::as_str)
    {
        path.strip_prefix(&normalize(prefix))
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    } else if let Some(regex) = matcher
        .pointer("/safe_regex/regex")
        .or_else(|| matcher.pointer("/safeRegex/regex"))
        .and_then(Value::as_str)
    {
        regex::Regex::new(&format!("^(?:{regex})$"))
            .ok()?
            .is_match(&target.path)
    } else {
        return None;
    };
    if !matches {
        return Some(false);
    }
    for header in fields.get("headers").and_then(Value::as_array).into_iter().flatten() {
        if header.get("name").and_then(Value::as_str) != Some(":method")
            || header.as_object()?.keys().any(|key| {
                !matches!(
                    key.as_str(),
                    "name" | "exact_match" | "exactMatch" | "string_match" | "stringMatch"
                )
            })
            || target.method.is_empty()
        {
            return None;
        }
        let expected = header
            .get("exact_match")
            .or_else(|| header.get("exactMatch"))
            .or_else(|| header.pointer("/string_match/exact"))
            .or_else(|| header.pointer("/stringMatch/exact"))?
            .as_str()?;
        if expected != target.method {
            return Some(false);
        }
    }
    fields
        .keys()
        .all(|key| {
            matches!(
                key.as_str(),
                "prefix"
                    | "path"
                    | "safe_regex"
                    | "safeRegex"
                    | "path_separated_prefix"
                    | "pathSeparatedPrefix"
                    | "case_sensitive"
                    | "caseSensitive"
                    | "headers"
            )
        })
        .then_some(true)
}

impl EnvoyRoute {
    fn destination(&self) -> Option<Destination<'_>> {
        let cluster = self.route.get("cluster")?.as_str()?;
        let mut parts = cluster.split('|');
        if parts.next()? != "outbound" {
            return None;
        }
        let mut host = parts.nth(2)?.split('.');
        let service = host.next()?;
        let namespace = host.next()?;
        if host.next()? != "svc" {
            return None;
        }
        let virtual_service = self
            .metadata
            .pointer("/filter_metadata/istio/config")
            .or_else(|| self.metadata.pointer("/filterMetadata/istio/config"))
            .and_then(Value::as_str)
            .and_then(|path| {
                let (_, path) = path.split_once("/namespaces/")?;
                path.split_once("/virtual-service/")
            });
        Some(Destination {
            namespace,
            service,
            virtual_service,
        })
    }
}

#[cfg(test)]
pub(crate) fn test_routes() -> Routes {
    let listener = serde_json::from_value(serde_json::json!({
        "name": "http.8080",
        "ignore_port_in_host_matching": true,
        "virtual_hosts": [{
            "domains": ["shop.test"],
            "routes": [
                {"match": {"prefix": "/", "case_sensitive": true},
                 "route": {"cluster": "outbound|3000||landing-web.test.svc.cluster.local"},
                 "metadata": {"filter_metadata": {"istio": {
                     "config": "/apis/networking.istio.io/v1/namespaces/test/virtual-service/landing-web"
                 }}}},
                {"match": {"prefix": "/"},
                 "route": {"cluster": "outbound|80||redirector.test.svc.cluster.local"}}
            ]
        }]
    }))
    .unwrap();
    let pod = ("test".to_string(), "gateway-1".to_string());
    Routes {
        sources: Sources::from([(
            ("test".into(), "gateway".into()),
            Gateway {
                pods: BTreeSet::from([pod.clone()]),
                listeners: BTreeSet::from(["http.8080".into()]),
            },
        )]),
        pods: BTreeMap::from([(pod, vec![listener])]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn uses_envoys_first_match_and_keeps_conditional_or_unsynced_routes_unresolved() {
        let target = HttpTarget {
            origin: "https://shop.test:443".into(),
            path: "/assets/main.js".into(),
            method: "GET".into(),
        };
        let mut routes = test_routes();
        let destination = routes.destination("test", "gateway", &target).unwrap();
        assert_eq!(destination.service, "landing-web");
        assert_eq!(destination.virtual_service, Some(("test", "landing-web")));

        let pod = ("test".to_string(), "gateway-1".to_string());
        let first = &mut routes.pods.get_mut(&pod).unwrap()[0].virtual_hosts[0].routes[0];
        first.matcher["headers"] = json!([{"name": "x-app", "exact_match": "landing"}]);
        assert!(routes.destination("test", "gateway", &target).is_none());

        routes.pods.get_mut(&pod).unwrap()[0].virtual_hosts[0].routes[0].matcher["headers"] =
            json!([{"name": ":method", "exact_match": "GET"}]);
        assert!(routes.destination("test", "gateway", &target).is_some());

        routes
            .sources
            .get_mut(&("test".into(), "gateway".into()))
            .unwrap()
            .pods
            .insert(("test".into(), "gateway-2".into()));
        assert!(routes.destination("test", "gateway", &target).is_none());
    }
}
