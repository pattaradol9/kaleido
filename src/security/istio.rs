//! The Istio mesh checks: every VirtualService and AuthorizationPolicy, read the way Envoy and the
//! policy engine judge them. The rules look for breadth that does not match what the author meant —
//! prefix matches that swallow neighbouring paths, routes that shadow the ones after them, and
//! allow rules that constrain what may be called but not who may call it. Deny rules are left
//! alone: breadth is the point of a deny.

use super::collect::Data;
use super::{Category, Finding, Severity};
use crate::k8s::util;

fn finding(
    check: &'static str,
    severity: Severity,
    target: impl Into<String>,
    why: impl Into<String>,
    fix: impl Into<String>,
) -> Finding {
    Finding {
        check,
        category: Category::Mesh,
        severity,
        target: target.into(),
        why: why.into(),
        fix: fix.into(),
        platform: false,
    }
}

/// Runs every mesh check over the collected VirtualServices and AuthorizationPolicies.
pub fn scan(data: &Data) -> Vec<Finding> {
    let mut findings = Vec::new();
    virtual_services(&mut findings, data);
    authorization_policies(&mut findings, data);
    findings
}

fn virtual_services(findings: &mut Vec<Finding>, data: &Data) {
    for vs in &data.virtual_services {
        let target = format!("VirtualService {}/{}", util::namespace(vs), util::name(vs));
        let http = util::arr_at(vs, "/spec/http");
        let gateways: Vec<&str> = util::arr_at(vs, "/spec/gateways")
            .iter()
            .map(|v| util::vstr(v, ""))
            .collect();
        wildcard_host(findings, &target, vs, &gateways);
        for (index, route) in http.iter().enumerate() {
            let last = index + 1 == http.len();
            route_matches(findings, &target, route, index, last);
        }
    }
}

/// A VirtualService that reaches the outside through a gateway and accepts any Host header routes
/// whatever hostname reached the gateway, which makes host-header based access controls meaningless.
fn wildcard_host(findings: &mut Vec<Finding>, target: &str, vs: &kube::api::DynamicObject, gateways: &[&str]) {
    let on_gateway = gateways.iter().any(|g| *g != "mesh");
    let any_host = util::arr_at(vs, "/spec/hosts").iter().any(|h| util::vstr(h, "") == "*");
    if on_gateway && any_host {
        findings.push(finding(
            "MESH-VS-HOST-WILDCARD",
            Severity::Medium,
            target,
            "The VirtualService accepts every hostname: on a gateway, hosts: [\"*\"] routes requests whatever Host header they carry, so a host-header based allow list upstream is meaningless.",
            "Name the hosts the gateway actually serves (exact names, or one wildcard per known domain), and keep catch-all hosts out of gateways.",
        ));
    }
}

fn route_matches(findings: &mut Vec<Finding>, target: &str, route: &serde_json::Value, index: usize, last: bool) {
    let matches = util::varr(route, "/match");
    if matches.is_empty() {
        if !last {
            findings.push(finding(
                "MESH-VS-CATCH-ALL",
                Severity::High,
                target,
                format!(
                    "Route {} has no match, so it takes every request and the routes after it are never reached. Whoever placed them there meant them to work.",
                    index + 1
                ),
                "Move the matchless route last, or give it a match; Envoy picks the first route that matches and stops looking.",
            ));
        }
        return;
    }
    for m in matches {
        let prefix = util::vstr(m, "/uri/prefix");
        if prefix == "/" && !last {
            findings.push(finding(
                "MESH-VS-CATCH-ALL",
                Severity::High,
                target,
                format!(
                    "Route {} matches every path (prefix \"/\"), so the routes after it are never reached.",
                    index + 1
                ),
                "Move the catch-all route last, or narrow its prefix; Envoy picks the first route that matches.",
            ));
        } else if prefix.ends_with('*') && prefix != "/" {
            findings.push(finding(
                "MESH-VS-PREFIX-STAR",
                Severity::Medium,
                target,
                format!(
                    "Route {} matches by the prefix \"{}\" character for character, so it matches \"/api/*x\" literally rather than every path under /api — not what the wildcard was meant to do.",
                    index + 1, prefix
                ),
                format!("Write the prefix without the star and end it with a slash (\"{}\"), or use an exact match.", prefix.trim_end_matches('*')),
            ));
        } else if !prefix.is_empty() && prefix != "/" && !prefix.ends_with('/') {
            findings.push(finding(
                "MESH-VS-PREFIX-UNSEGMENTED",
                Severity::Medium,
                target,
                format!(
                    "Route {} matches by the prefix \"{}\" character for character, so it also takes \"/{}v2\" and \"/{}-secret\" — Istio's prefix matching has no path-segment awareness.",
                    index + 1, prefix, prefix.trim_start_matches('/'), prefix.trim_start_matches('/')
                ),
                format!("End the prefix with a slash (\"{}/\") or match exact paths, so the route cannot swallow a neighbouring path.", prefix),
            ));
        }
        let regex = util::vstr(m, "/uri/regex");
        if regex.contains(".*") || regex == ".+" {
            findings.push(finding(
                "MESH-VS-REGEX-ANY",
                Severity::Low,
                target,
                format!("Route {} matches paths by the regex \"{}\", which is broad enough that the route's reach is hard to review.", index + 1, regex),
                "Prefer prefix or exact matches; if a regex is needed, anchor it and keep it as narrow as the route's real paths.",
            ));
        }
    }
}

fn authorization_policies(findings: &mut Vec<Finding>, data: &Data) {
    for policy in &data.authz_policies {
        let target = format!("AuthorizationPolicy {}/{}", util::namespace(policy), util::name(policy));
        // An AuthorizationPolicy without an action is an ALLOW policy, and breadth in an allow rule
        // is exposure. Deny and audit rules are left alone: breadth is the point of a deny.
        let action = util::str_at(policy, "/spec/action");
        if action == "DENY" || action == "AUDIT" {
            continue;
        }
        let rules = util::arr_at(policy, "/spec/rules");
        if rules.is_empty() {
            continue;
        }
        for (index, rule) in rules.iter().enumerate() {
            let rule_target = format!("{target} (rule {})", index + 1);
            let from = util::varr(rule, "/from");
            let to = util::varr(rule, "/to");
            if from.is_empty() && to.is_empty() {
                findings.push(finding(
                    "MESH-AUTHZ-ALLOW-ALL",
                    Severity::Critical,
                    rule_target,
                    "The rule has neither a from nor a to section, so it matches every request: this one rule allows every caller to call everything on the workload, and defeats every other allow policy on it.",
                    "Give the rule its real from and to, or delete it; an allow policy set should have no rule that matches everything.",
                ));
                continue;
            }
            if from.is_empty() {
                no_from(findings, &rule_target, to);
            }
            sources(findings, &rule_target, rule);
            operations(findings, &rule_target, to);
        }
    }
}

/// The user's case: a rule constrains what may be called (`to`) but not who (`from` absent), so any
/// source — anyone on the mesh, or whatever the gateway lets through — passes the path check.
fn no_from(findings: &mut Vec<Finding>, rule_target: &str, to: &[serde_json::Value]) {
    let mut paths: Vec<&str> = Vec::new();
    for to_el in to {
        if let Some(operation) = util::vget(to_el, "/operation") {
            for v in util::varr(operation, "/paths") {
                let path = util::vstr(v, "");
                if !path.is_empty() {
                    paths.push(path);
                }
            }
        }
    }
    let scope = if paths.is_empty() {
        "everything on the workload".to_string()
    } else {
        format!("the paths {}", paths.join(", "))
    };
    findings.push(finding(
        "MESH-AUTHZ-ALLOW-NO-FROM",
        Severity::High,
        rule_target,
        format!(
            "The rule constrains what may be called ({}) but not who, because it has no from section — so every source is allowed. A path wildcard here reads like an access control but is only a router: anyone on the mesh, or through the gateway, passes it.",
            scope
        ),
        format!(
            "Add a from section naming the callers that may reach {} (principals, namespaces or service accounts). If the workload really serves everyone, say so in the review instead of leaving the rule to imply it.",
            if paths.is_empty() { "the workload" } else { "these paths" }
        ),
    ));
}

/// Source selectors that name nothing: a star, or the whole internet by IP.
fn sources(findings: &mut Vec<Finding>, rule_target: &str, rule: &serde_json::Value) {
    for from_el in util::varr(rule, "/from") {
        let Some(source) = util::vget(from_el, "/source") else {
            continue;
        };
        for (field, what) in [
            ("/principals", "principals"),
            ("/namespaces", "namespaces"),
            ("/serviceAccounts", "service accounts"),
        ] {
            let stars: Vec<&str> = util::varr(source, field)
                .iter()
                .filter(|v| util::vstr(v, "") == "*")
                .map(|_| what)
                .collect();
            if !stars.is_empty() {
                findings.push(finding(
                    "MESH-AUTHZ-SOURCE-WILDCARD",
                    Severity::High,
                    rule_target,
                    format!(
                        "The rule's from section lists \"*\" in its {}, which matches every source the mesh knows — the rule allows anyone, whatever the rest of it says.",
                        stars.join(" and ")
                    ),
                    "Name the principals, namespaces or service accounts that may call, or remove the from section if the rule really means everyone.",
                ));
            }
        }
        let open: Vec<&str> = util::varr(source, "/ipBlocks")
            .iter()
            .filter(|v| util::vstr(v, "") == "0.0.0.0/0")
            .map(|_| "0.0.0.0/0")
            .collect();
        if !open.is_empty() {
            findings.push(finding(
                "MESH-AUTHZ-ALLOW-ALL",
                Severity::Critical,
                rule_target,
                "The rule's from section allows 0.0.0.0/0, which is every IPv4 address — the rule allows anyone who can reach the workload.",
                "Replace 0.0.0.0/0 with the real source ranges, or drop the ipBlock and name the callers' identities.",
            ));
        }
    }
}

/// Path and method breadth inside a to section.
fn operations(findings: &mut Vec<Finding>, rule_target: &str, to: &[serde_json::Value]) {
    for to_el in to {
        let Some(operation) = util::vget(to_el, "/operation") else {
            continue;
        };
        for v in util::varr(operation, "/paths") {
            let path = util::vstr(v, "");
            if path == "*" {
                findings.push(finding(
                    "MESH-AUTHZ-PATH-WILDCARD",
                    Severity::Medium,
                    rule_target,
                    "The rule's to section allows every path (\"*\"), so the rule's protection is only as good as its from section.",
                    "List the paths the rule really guards, one per entry, and keep \"*\" out of allow rules.",
                ));
            } else if path.ends_with('*') && path != "*" {
                findings.push(finding(
                    "MESH-AUTHZ-PATH-WILDCARD",
                    Severity::Medium,
                    rule_target,
                    format!(
                        "The rule allows paths by the prefix \"{}\", which matches every path under it — one rule now guards a whole subtree, and a path added under it later joins the rule without a review.",
                        path
                    ),
                    "Prefer exact path entries for what the callers really use; if a subtree is meant to be open under the same rule, say so in the rule's comment or a review note.".to_string(),
                ));
            }
        }
        let methods: Vec<&str> = util::varr(operation, "/methods")
            .iter()
            .map(|v| util::vstr(v, ""))
            .collect();
        if methods.contains(&"*") {
            findings.push(finding(
                "MESH-AUTHZ-METHOD-WILDCARD",
                Severity::Low,
                rule_target,
                "The rule allows every HTTP method, so a caller that should only read can also write whenever it reaches the path.",
                "List the methods the caller uses (GET, POST, ...); writes and reads rarely share one rule.",
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::{empty_data, obj};
    use super::*;

    fn vs(value: serde_json::Value) -> std::sync::Arc<kube::api::DynamicObject> {
        obj(value)
    }

    #[test]
    fn a_catch_all_route_before_the_last_one_shadows_the_rest() {
        let mut data = empty_data("v1.31.0");
        data.virtual_services = vec![vs(serde_json::json!({
            "apiVersion": "networking.istio.io/v1", "kind": "VirtualService",
            "metadata": {"name": "web", "namespace": "app"},
            "spec": {"hosts": ["web.app"], "http": [
                {"route": [{"destination": {"host": "web"}}]},
                {"match": [{"uri": {"prefix": "/admin"}}], "route": [{"destination": {"host": "admin"}}]}
            ]}
        }))];
        let findings = scan(&data);
        let catch_all = findings
            .iter()
            .find(|f| f.check == "MESH-VS-CATCH-ALL")
            .expect("catch-all");
        assert_eq!(catch_all.severity, Severity::High);
        // The catch-all as the only route is normal; nothing else fires on it.
        let mut data2 = empty_data("v1.31.0");
        data2.virtual_services = vec![vs(serde_json::json!({
            "apiVersion": "networking.istio.io/v1", "kind": "VirtualService",
            "metadata": {"name": "web", "namespace": "app"},
            "spec": {"hosts": ["web.app"], "http": [
                {"route": [{"destination": {"host": "web"}}]}
            ]}
        }))];
        assert!(scan(&data2).is_empty());
    }

    #[test]
    fn prefix_matches_without_a_segment_boundary_are_reported() {
        let mut data = empty_data("v1.31.0");
        data.virtual_services = vec![vs(serde_json::json!({
            "apiVersion": "networking.istio.io/v1", "kind": "VirtualService",
            "metadata": {"name": "web", "namespace": "app"},
            "spec": {"hosts": ["web.app"], "http": [
                {"match": [{"uri": {"prefix": "/api"}}], "route": [{"destination": {"host": "api"}}]},
                {"match": [{"uri": {"prefix": "/api/*"}}], "route": [{"destination": {"host": "api"}}]},
                {"match": [{"uri": {"prefix": "/ok/"}}], "route": [{"destination": {"host": "ok"}}]}
            ]}
        }))];
        let findings = scan(&data);
        assert!(
            findings.iter().any(|f| f.check == "MESH-VS-PREFIX-UNSEGMENTED"),
            "/api swallows /apiv2"
        );
        assert!(
            findings.iter().any(|f| f.check == "MESH-VS-PREFIX-STAR"),
            "/api/* is a literal prefix"
        );
        assert!(!findings.iter().any(|f| f.why.contains("/ok/")), "/ok/ is segment-safe");
    }

    #[test]
    fn a_wildcard_host_on_a_gateway_is_reported_but_not_on_the_mesh() {
        let mut data = empty_data("v1.31.0");
        data.virtual_services = vec![
            vs(serde_json::json!({
                "apiVersion": "networking.istio.io/v1", "kind": "VirtualService",
                "metadata": {"name": "gw", "namespace": "app"},
                "spec": {"hosts": ["*"], "gateways": ["ingress"], "http": [
                    {"route": [{"destination": {"host": "web"}}]}
                ]}
            })),
            vs(serde_json::json!({
                "apiVersion": "networking.istio.io/v1", "kind": "VirtualService",
                "metadata": {"name": "mesh", "namespace": "app"},
                "spec": {"hosts": ["*"], "gateways": ["mesh"], "http": [
                    {"route": [{"destination": {"host": "web"}}]}
                ]}
            })),
        ];
        let findings = scan(&data);
        let hosts: Vec<&Finding> = findings.iter().filter(|f| f.check == "MESH-VS-HOST-WILDCARD").collect();
        assert_eq!(hosts.len(), 1, "only the gateway one is reported");
        assert_eq!(hosts[0].target, "VirtualService app/gw");
    }

    #[test]
    fn an_allow_rule_without_a_from_is_reported() {
        let mut data = empty_data("v1.31.0");
        data.authz_policies = vec![obj(serde_json::json!({
            "apiVersion": "security.istio.io/v1", "kind": "AuthorizationPolicy",
            "metadata": {"name": "api", "namespace": "app"},
            "spec": {"selector": {"matchLabels": {"app": "api"}}, "rules": [
                {"to": [{"operation": {"paths": ["/api/xxx/*"], "methods": ["GET"]}}]}
            ]}
        }))];
        let findings = scan(&data);
        let no_from = findings
            .iter()
            .find(|f| f.check == "MESH-AUTHZ-ALLOW-NO-FROM")
            .expect("no from");
        assert_eq!(no_from.severity, Severity::High);
        assert!(
            no_from.why.contains("/api/xxx/*"),
            "the paths are named: {}",
            no_from.why
        );
        // The wildcard path is its own finding on top.
        assert!(findings.iter().any(|f| f.check == "MESH-AUTHZ-PATH-WILDCARD"));
        assert_eq!(
            findings
                .iter()
                .filter(|f| f.check == "MESH-AUTHZ-PATH-WILDCARD")
                .count(),
            1
        );
    }

    #[test]
    fn an_empty_rule_allows_everything() {
        let mut data = empty_data("v1.31.0");
        data.authz_policies = vec![obj(serde_json::json!({
            "apiVersion": "security.istio.io/v1", "kind": "AuthorizationPolicy",
            "metadata": {"name": "open", "namespace": "app"},
            "spec": {"selector": {"matchLabels": {"app": "api"}}, "rules": [{}]}
        }))];
        let findings = scan(&data);
        let allow_all = findings
            .iter()
            .find(|f| f.check == "MESH-AUTHZ-ALLOW-ALL")
            .expect("allow all");
        assert_eq!(allow_all.severity, Severity::Critical);
    }

    #[test]
    fn wildcard_sources_and_open_ip_blocks_are_reported() {
        let mut data = empty_data("v1.31.0");
        data.authz_policies = vec![obj(serde_json::json!({
            "apiVersion": "security.istio.io/v1", "kind": "AuthorizationPolicy",
            "metadata": {"name": "api", "namespace": "app"},
            "spec": {"rules": [
                {"from": [{"source": {"principals": ["*"], "namespaces": ["other"]}}],
                 "to": [{"operation": {"paths": ["/x"]}}]},
                {"from": [{"source": {"ipBlocks": ["0.0.0.0/0"]}}],
                 "to": [{"operation": {"paths": ["/y"]}}]}
            ]}
        }))];
        let findings = scan(&data);
        assert!(
            findings.iter().any(|f| f.check == "MESH-AUTHZ-SOURCE-WILDCARD"),
            "principals star"
        );
        let open = findings
            .iter()
            .find(|f| f.check == "MESH-AUTHZ-ALLOW-ALL")
            .expect("ip allow all");
        assert_eq!(open.severity, Severity::Critical);
    }

    #[test]
    fn deny_policies_and_clean_allow_policies_stay_quiet() {
        let mut data = empty_data("v1.31.0");
        data.authz_policies = vec![
            obj(serde_json::json!({
                "apiVersion": "security.istio.io/v1", "kind": "AuthorizationPolicy",
                "metadata": {"name": "deny-all", "namespace": "app"},
                "spec": {"action": "DENY", "rules": [{}]}
            })),
            obj(serde_json::json!({
                "apiVersion": "security.istio.io/v1", "kind": "AuthorizationPolicy",
                "metadata": {"name": "good", "namespace": "app"},
                "spec": {"rules": [
                    {"from": [{"source": {"namespaces": ["app"]}}],
                     "to": [{"operation": {"paths": ["/api/orders"], "methods": ["GET"]}}]}
                ]}
            })),
        ];
        assert!(
            scan(&data).is_empty(),
            "a deny's breadth is the point, and the clean allow raises nothing"
        );
    }
}
