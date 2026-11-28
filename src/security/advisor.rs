//! The Advisor's checks: fixed rules over the collected objects, each saying what it saw, why it
//! matters and how to fix it. Nothing here changes the cluster.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use kube::api::DynamicObject;
use regex::Regex;

use super::collect::Data;
use super::{Category, Finding, Severity};
use crate::k8s::util;

/// Capabilities that give near-total control of the node or the host.
const DANGEROUS_CAPS: [&str; 15] = [
    "SYS_ADMIN",
    "NET_ADMIN",
    "DAC_OVERRIDE",
    "SYS_PTRACE",
    "SYS_MODULE",
    "SYS_RAWIO",
    "SYS_BOOT",
    "SYS_TIME",
    "IPC_OWNER",
    "LEASE",
    "LINUX_IMMUTABLE",
    "MAC_ADMIN",
    "MAC_OVERRIDE",
    "BLOCK_SUSPEND",
    "PERFMON",
];

/// Capabilities that widen what a container can do without taking the whole host.
const RISKY_CAPS: [&str; 10] = [
    "NET_RAW",
    "MKNOD",
    "CHOWN",
    "SETUID",
    "SETGID",
    "SETFCAP",
    "SYS_CHROOT",
    "AUDIT_WRITE",
    "KILL",
    "IPC_LOCK",
];

/// Paths a hostPath volume may mount that expose the node itself or a container runtime.
const DANGEROUS_HOST_PATHS: [&str; 8] = [
    "/",
    "/etc",
    "/proc",
    "/sys",
    "/var/run/docker.sock",
    "/var/run/containerd/containerd.sock",
    "/var/lib/kubelet",
    "/root",
];

/// Where a credential-looking key names a value worth keeping out of a config map.
static SENSITIVE_KEY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)(password|passwd|secret|token|credential|api[-_]?key|private[-_]?key)").unwrap());

/// Kubernetes' default user-facing roles, which hold wildcards by design; a check that asks for
/// least privilege skips them.
pub fn is_default_role(name: &str) -> bool {
    matches!(name, "cluster-admin" | "admin" | "edit" | "view")
}

/// Namespaces Kubernetes itself runs in; a check that asks for hardening skips them.
pub fn is_system_namespace(ns: &str) -> bool {
    ns == "kube-system" || ns == "kube-public" || ns == "kube-node-lease"
}

/// Namespaces the platform, not the user, runs: Kubernetes' own and the managed services' system
/// namespaces. Their components are built the way the platform builds them, so the Advisor folds
/// them away unless it is asked to include them.
pub fn is_platform_namespace(ns: &str) -> bool {
    ns.starts_with("kube-") || ns.starts_with("gke-managed") || ns == "cos-auditd"
}

/// Whether the finding's target sits in a platform namespace, read back out of its target string.
fn target_platform(target: &str) -> bool {
    let Some((kind, rest)) = target.split_once(' ') else {
        return false;
    };
    let rest = rest.split(" (").next().unwrap_or(rest);
    let ns = match rest.split_once('/') {
        Some((ns, _)) => ns,
        None if kind == "Namespace" => rest,
        _ => return false,
    };
    is_platform_namespace(ns)
}

fn finding(
    check: &'static str,
    category: Category,
    severity: Severity,
    target: impl Into<String>,
    why: impl Into<String>,
    fix: impl Into<String>,
) -> Finding {
    Finding {
        check,
        category,
        severity,
        target: target.into(),
        why: why.into(),
        fix: fix.into(),
        platform: false,
    }
}

/// The pod-spec-bearing objects the workload checks go over: every workload and every pod with no
/// controller, so a `kubectl run` pod is scanned too.
struct Subject<'a> {
    kind: &'static str,
    ns: String,
    name: String,
    spec: &'a serde_json::Value,
    /// A bare pod, whose findings are reported on the pod rather than a controller.
    bare: bool,
}

impl Subject<'_> {
    /// Where the finding sits: the object, or one of its containers as `ns/name:container`.
    fn target(&self, container: &str) -> String {
        let name = if container.is_empty() {
            format!("{}/{}", self.ns, self.name)
        } else {
            format!("{}/{}:{}", self.ns, self.name, container)
        };
        if self.bare {
            format!("Pod {name}")
        } else {
            format!("{} {name}", self.kind)
        }
    }
}

/// Runs every Advisor check over the collected data.
pub fn scan(data: &Data) -> Vec<Finding> {
    let mut findings = Vec::new();
    for subject in subjects(data) {
        workload(&mut findings, &subject);
    }
    namespaces(&mut findings, data);
    network(&mut findings, data);
    services(&mut findings, data);
    config_maps(&mut findings, data);
    rbac(&mut findings, data);
    control_plane(&mut findings, data);
    for finding in &mut findings {
        finding.platform = target_platform(&finding.target);
    }
    findings.sort_by(|a, b| {
        a.severity
            .cmp(&b.severity)
            .then_with(|| a.target.cmp(&b.target))
            .then_with(|| a.check.cmp(b.check))
    });
    findings
}

fn subjects(data: &Data) -> Vec<Subject<'_>> {
    let mut subjects = Vec::new();
    for workload in &data.workloads {
        if let Some(spec) = &workload.spec {
            subjects.push(Subject {
                kind: workload.kind,
                ns: util::namespace(&workload.obj).to_string(),
                name: util::name(&workload.obj).to_string(),
                spec,
                bare: false,
            });
        }
    }
    for pod in &data.pods {
        let owned = pod
            .metadata
            .owner_references
            .as_ref()
            .is_some_and(|owners| !owners.is_empty());
        if owned {
            continue;
        }
        if let Some(spec) = super::collect::pod_spec(pod) {
            subjects.push(Subject {
                kind: "Pod",
                ns: util::namespace(pod).to_string(),
                name: util::name(pod).to_string(),
                spec,
                bare: true,
            });
        }
    }
    subjects
}

/// The containers of a pod spec, init containers included: they run with the same risks.
fn containers(spec: &serde_json::Value) -> Vec<&serde_json::Value> {
    util::varr(spec, "/containers")
        .iter()
        .chain(util::varr(spec, "/initContainers").iter())
        .collect()
}

/// A container's effective security context, falling back to the pod's.
fn security<'a>(pod: &'a serde_json::Value, container: &'a serde_json::Value) -> Option<&'a serde_json::Value> {
    util::vget(container, "/securityContext").or_else(|| util::vget(pod, "/securityContext"))
}

fn workload(findings: &mut Vec<Finding>, subject: &Subject<'_>) {
    for container in containers(subject.spec) {
        let name = util::vstr(container, "/name");
        let security = security(subject.spec, container);
        privileged(findings, subject, &name, security);
        capabilities(findings, subject, &name, security);
        image(findings, subject, &name, container);
        escalations(findings, subject, &name, container, security);
        probes_and_resources(findings, subject, &name, container, subject.bare);
        host_port(findings, subject, &name, container);
    }
    run_as_root(findings, subject, subject.spec);
    seccomp(findings, subject, subject.spec);
    volumes(findings, subject, subject.spec);
    service_account(findings, subject, subject.spec);
    secret_env(findings, subject, subject.spec);
    if subject.bare {
        findings.push(finding(
            "POD-BARE",
            Category::General,
            Severity::Low,
            subject.target(""),
            "This pod was created directly instead of through a workload, so nothing restarts it when it dies and no version history keeps it reproducible.",
            "Run pods through a Deployment, Job or similar so a controller keeps them healthy and their spec is versioned.",
        ));
    }
}

fn privileged(
    findings: &mut Vec<Finding>,
    subject: &Subject<'_>,
    container: &str,
    security: Option<&serde_json::Value>,
) {
    if security
        .and_then(|s| util::vget(s, "/privileged"))
        .and_then(|v| v.as_bool())
        == Some(true)
    {
        findings.push(finding(
            "POD-PRIVILEGED",
            Category::Workloads,
            Severity::Critical,
            subject.target(container),
            "The container runs with every host capability, which is one escape away from node takeover.",
            "Set privileged: false and add only the capabilities the container really needs.",
        ));
    }
}

fn capabilities(
    findings: &mut Vec<Finding>,
    subject: &Subject<'_>,
    container: &str,
    security: Option<&serde_json::Value>,
) {
    let Some(security) = security else { return };
    let added: Vec<&str> = util::varr(security, "/capabilities/add")
        .iter()
        .map(|v| util::vstr(v, ""))
        .collect();
    let all = added.iter().any(|c| *c == "ALL" || *c == "*");
    if all {
        findings.push(finding(
            "POD-CAPS-ALL",
            Category::Workloads,
            Severity::Critical,
            subject.target(container),
            "The container adds the ALL capability set, which is a shorter route to node takeover than listing one.",
            "Replace capabilities.add: [ALL] with the specific capabilities the container needs, or drop the list.",
        ));
        return;
    }
    let dangerous: Vec<&str> = added.iter().filter(|c| DANGEROUS_CAPS.contains(c)).copied().collect();
    if !dangerous.is_empty() {
        findings.push(finding(
            "POD-CAPS-DANGER",
            Category::Workloads,
            Severity::High,
            subject.target(container),
            format!("The container adds capabilities that can take over a node or its kernel: {}.", dangerous.join(", ")),
            "Drop these capabilities and add back only what the container needs; NET_ADMIN and SYS_ADMIN in particular are escape vectors.",
        ));
        return;
    }
    let risky: Vec<&str> = added.iter().filter(|c| RISKY_CAPS.contains(c)).copied().collect();
    if !risky.is_empty() {
        findings.push(finding(
            "POD-CAPS-RISKY",
            Category::Workloads,
            Severity::Medium,
            subject.target(container),
            format!(
                "The container adds capabilities beyond a minimal set: {}.",
                risky.join(", ")
            ),
            "Review each one; a container rarely needs more than NET_BIND_SERVICE, if any.",
        ));
    }
}

fn image(findings: &mut Vec<Finding>, subject: &Subject<'_>, container: &str, container_obj: &serde_json::Value) {
    let image = util::vstr(container_obj, "/image");
    if image.is_empty() {
        return;
    }
    let reference = image.rsplit('/').next().unwrap_or(&image);
    let pinned = reference.contains('@');
    let tag = reference.split_once(':').map(|(_, t)| t).unwrap_or("");
    if !pinned && (tag.is_empty() || tag == "latest") {
        findings.push(finding(
            "POD-IMAGE-LATEST",
            Category::Workloads,
            Severity::Medium,
            subject.target(container),
            "The image is not pinned, so a pull can run different code than the last one, and a rollback has nothing exact to return to.",
            "Pin the image to a version tag, or better to a digest, and keep upgrades deliberate.",
        ));
    }
}

fn escalations(
    findings: &mut Vec<Finding>,
    subject: &Subject<'_>,
    container: &str,
    container_obj: &serde_json::Value,
    security: Option<&serde_json::Value>,
) {
    if security
        .and_then(|s| util::vget(s, "/privileged"))
        .and_then(|v| v.as_bool())
        == Some(true)
    {
        return;
    }
    let escalation = util::vget(container_obj, "/securityContext/allowPrivilegeEscalation").and_then(|v| v.as_bool());
    if escalation != Some(false) {
        findings.push(finding(
            "POD-PRIV-ESCALATION",
            Category::Workloads,
            Severity::Medium,
            subject.target(container),
            "The container may gain more privileges than its image was started with, through a setuid binary or a file capability.",
            "Set allowPrivilegeEscalation: false unless the image is known to need it.",
        ));
    }
}

fn probes_and_resources(
    findings: &mut Vec<Finding>,
    subject: &Subject<'_>,
    container: &str,
    container_obj: &serde_json::Value,
    bare: bool,
) {
    if util::vget(container_obj, "/livenessProbe").is_none() {
        findings.push(finding(
            "POD-LIVENESS",
            Category::Workloads,
            Severity::Low,
            subject.target(container),
            "The container has no liveness probe, so a wedged process keeps serving instead of being restarted.",
            "Add a livenessProbe that answers whether the process is healthy, not just whether it is listening.",
        ));
    }
    if util::vget(container_obj, "/readinessProbe").is_none() && !bare {
        findings.push(finding(
            "POD-READINESS",
            Category::Workloads,
            Severity::Low,
            subject.target(container),
            "The container has no readiness probe, so traffic can reach it before it can serve and during restarts.",
            "Add a readinessProbe on the endpoint the service routes to.",
        ));
    }
    if util::vget(container_obj, "/resources/limits").is_none() {
        findings.push(finding(
            "POD-LIMITS",
            Category::Workloads,
            Severity::Medium,
            subject.target(container),
            "The container has no resource limits, so it can starve every other workload on its node.",
            "Set limits for cpu and memory; a limit range on the namespace can supply defaults.",
        ));
    }
    if util::vget(container_obj, "/resources/requests").is_none() {
        findings.push(finding(
            "POD-REQUESTS",
            Category::Workloads,
            Severity::Low,
            subject.target(container),
            "The container sets no resource requests, so the scheduler places it without knowing what it needs.",
            "Set requests for cpu and memory so scheduling and node pressure stay predictable.",
        ));
    }
}

fn host_port(findings: &mut Vec<Finding>, subject: &Subject<'_>, container: &str, container_obj: &serde_json::Value) {
    let ports: Vec<String> = util::varr(container_obj, "/ports")
        .iter()
        .filter(|p| util::vget(p, "/hostPort").is_some())
        .map(|p| util::vstr(p, "/containerPort").to_string())
        .collect();
    if !ports.is_empty() {
        findings.push(finding(
            "POD-HOSTPORT",
            Category::Network,
            Severity::Medium,
            subject.target(container),
            format!("The container binds port(s) {} on the node itself, bypassing services and their network policies.", ports.join(", ")),
            "Expose the port through a Service instead, or remove the hostPort if nothing connects to the node directly.",
        ));
    }
}

/// Whether the pod's spec guarantees a non-root run, per the pod context or every container's.
fn run_as_root(findings: &mut Vec<Finding>, subject: &Subject<'_>, spec: &serde_json::Value) {
    let pod_security = util::vget(spec, "/securityContext");
    let pinned_root = pod_security.is_some_and(|s| {
        util::vget(s, "/runAsUser").and_then(|v| v.as_i64()) == Some(0)
            || util::vget(s, "/runAsNonRoot").and_then(|v| v.as_bool()) == Some(false)
    });
    let pod_non_root = pod_security
        .and_then(|s| util::vget(s, "/runAsNonRoot"))
        .and_then(|v| v.as_bool())
        == Some(true);
    if pinned_root {
        findings.push(finding(
            "POD-RUN-AS-ROOT",
            Category::Workloads,
            Severity::High,
            subject.target(""),
            "The pod spec pins its containers to run as root, so a code path that escapes the app runs as root too.",
            "Set runAsUser to an unprivileged user and runAsNonRoot: true, at the pod or the container level.",
        ));
        return;
    }
    if pod_non_root {
        return;
    }
    let mut says_root = Vec::new();
    for container in containers(spec) {
        let security = util::vget(container, "/securityContext");
        let root = security.is_some_and(|s| {
            util::vget(s, "/runAsUser").and_then(|v| v.as_i64()) == Some(0)
                || util::vget(s, "/runAsNonRoot").and_then(|v| v.as_bool()) == Some(false)
        });
        if root {
            let name = util::vstr(container, "/name");
            says_root.push((name.to_string(), subject.target(&name)));
        }
    }
    for (_, target) in &says_root {
        findings.push(finding(
            "POD-RUN-AS-ROOT",
            Category::Workloads,
            Severity::High,
            target.clone(),
            "The container is pinned to run as root.",
            "Set runAsUser to an unprivileged user and runAsNonRoot: true.",
        ));
    }
    let any_non_root = containers(spec)
        .iter()
        .any(|c| util::vget(c, "/securityContext/runAsNonRoot").and_then(|v| v.as_bool()) == Some(true))
        || pod_security.is_some_and(|s| util::vget(s, "/runAsNonRoot").is_some());
    if says_root.is_empty() && !any_non_root {
        findings.push(finding(
            "POD-NONROOT-UNSET",
            Category::Workloads,
            Severity::Low,
            subject.target(""),
            "Nothing in the pod spec says the containers must not run as root, so an image whose default user is root will.",
            "Set runAsNonRoot: true on the pod spec; images with a default root user are then refused at start.",
        ));
    }
}

fn seccomp(findings: &mut Vec<Finding>, subject: &Subject<'_>, spec: &serde_json::Value) {
    let mut unconfined = util::vstr(spec, "/securityContext/seccompProfile/type") == "Unconfined";
    let mut any_set = !util::vstr(spec, "/securityContext/seccompProfile/type").is_empty();
    for container in containers(spec) {
        let kind = util::vstr(container, "/securityContext/seccompProfile/type");
        any_set = any_set || !kind.is_empty();
        unconfined = unconfined || kind == "Unconfined";
    }
    if unconfined {
        findings.push(finding(
            "POD-SECCOMP-UNCONFINED",
            Category::Workloads,
            Severity::High,
            subject.target(""),
            "A seccomp profile is explicitly set to Unconfined, which turns off the kernel's system-call filter entirely.",
            "Set seccompProfile.type to RuntimeDefault, or Localhost with a profile you maintain.",
        ));
    } else if !any_set {
        findings.push(finding(
            "POD-SECCOMP-UNSET",
            Category::Workloads,
            Severity::Low,
            subject.target(""),
            "No seccomp profile is set, so the container runs with whatever filter its runtime applies rather than the cluster's chosen one.",
            "Set seccompProfile.type: RuntimeDefault on the pod spec; RuntimeDefault is also what Pod Security (restricted) requires.",
        ));
    }
}

fn volumes(findings: &mut Vec<Finding>, subject: &Subject<'_>, spec: &serde_json::Value) {
    for volume in util::varr(spec, "/volumes") {
        let name = util::vstr(volume, "/name");
        let Some(host_path) = util::vget(volume, "/hostPath") else {
            continue;
        };
        let path = util::vstr(host_path, "/path");
        let dangerous = DANGEROUS_HOST_PATHS
            .iter()
            .any(|r| path == *r || (r.ends_with(".sock") && path.starts_with(r)));
        let shown = if path.is_empty() { "a host path" } else { path };
        let extra = if dangerous {
            " a path that can reach the host itself,"
        } else {
            ""
        };
        findings.push(finding(
            if dangerous { "POD-HOSTPATH-NODE" } else { "POD-HOSTPATH" },
            Category::Workloads,
            if dangerous { Severity::Critical } else { Severity::High },
            subject.target(&name),
            format!("The volume mounts {shown} from the node,{extra} which links the pod to one node and can expose host files or the container runtime."),
            "Use a PersistentVolumeClaim, an emptyDir or an object store instead of node paths; if the host path is unavoidable, mount the narrowest subdirectory read-only.",
        ));
    }
}

fn service_account(findings: &mut Vec<Finding>, subject: &Subject<'_>, spec: &serde_json::Value) {
    let account = util::vstr(spec, "/serviceAccountName");
    let automount = util::vget(spec, "/automountServiceAccountToken")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    if !automount {
        return;
    }
    if account.is_empty() || account == "default" {
        findings.push(finding(
            "POD-DEFAULT-SA",
            Category::Rbac,
            Severity::High,
            subject.target(""),
            "The pod runs as the namespace's default service account with an API token mounted, so anything that escapes the container holds a credential.",
            "Create a dedicated service account with no permissions and set automountServiceAccountToken: false; mount a token only for workloads that call the API.",
        ));
    } else {
        findings.push(finding(
            "POD-AUTOMOUNT",
            Category::Rbac,
            Severity::Medium,
            subject.target(""),
            "The pod mounts its service account's API token although the workload may not call the Kubernetes API at all.",
            "Set automountServiceAccountToken: false unless the workload needs the API; its service account can also opt out for every pod.",
        ));
    }
}

fn secret_env(findings: &mut Vec<Finding>, subject: &Subject<'_>, spec: &serde_json::Value) {
    let mut names: Vec<String> = Vec::new();
    for container in containers(spec) {
        for env in util::varr(container, "/env") {
            let name = util::vstr(env, "/valueFrom/secretKeyRef/name");
            if !name.is_empty() {
                names.push(name.to_string());
            }
        }
        for from in util::varr(container, "/envFrom") {
            let name = util::vstr(from, "/secretRef/name");
            if !name.is_empty() {
                names.push(name.to_string());
            }
        }
    }
    names.sort();
    names.dedup();
    if !names.is_empty() {
        findings.push(finding(
            "POD-SECRET-ENV",
            Category::Secrets,
            Severity::Info,
            subject.target(""),
            format!(
                "Secrets are passed as environment variables ({}), where they leak through process listings, crash dumps and anything that records the environment.",
                names.join(", ")
            ),
            "Prefer mounting secrets as files under a volume; if the app only reads env, keep the secret usage and rotate it on a schedule.",
        ));
    }
}

fn namespaces(findings: &mut Vec<Finding>, data: &Data) {
    let with_pods: BTreeMap<&str, ()> = data
        .pods
        .iter()
        .map(|p| (util::namespace(p), ()))
        .filter(|(ns, _)| !is_system_namespace(ns))
        .collect();
    for ns in with_pods.keys() {
        let obj = data.namespaces.iter().find(|o| util::name(o) == *ns);
        let enforce = obj
            .and_then(|o| o.metadata.labels.as_ref())
            .and_then(|l| l.get("pod-security.kubernetes.io/enforce").map(String::as_str))
            .unwrap_or_default();
        if enforce.is_empty() {
            findings.push(finding(
                "NS-PSA-UNSET",
                Category::General,
                Severity::Medium,
                format!("Namespace {ns}"),
                "Pod Security Admission labels are not set, so any workload can run privileged or as root here.",
                "Set pod-security.kubernetes.io/enforce (start at baseline, move to restricted) and warn on the next level up.",
            ));
        }
    }
}

fn network(findings: &mut Vec<Finding>, data: &Data) {
    let with_pods: BTreeMap<&str, ()> = data
        .pods
        .iter()
        .map(|p| (util::namespace(p), ()))
        .filter(|(ns, _)| !is_system_namespace(ns))
        .collect();
    let covered: BTreeMap<&str, ()> = data.netpols.iter().map(|np| (util::namespace(np), ())).collect();
    for ns in with_pods.keys() {
        if !covered.contains_key(ns) {
            findings.push(finding(
                "NS-NETPOL",
                Category::Network,
                Severity::Medium,
                format!("Namespace {ns}"),
                "No network policy applies in this namespace, so every pod can reach every other pod and service in the cluster.",
                "Add a default-deny NetworkPolicy for ingress and egress, then allow each workload's known paths.",
            ));
        }
    }
}

fn services(findings: &mut Vec<Finding>, data: &Data) {
    for svc in &data.services {
        let ns = util::namespace(svc);
        let name = util::name(svc);
        if is_system_namespace(ns) {
            continue;
        }
        let target = format!("Service {ns}/{name}");
        match util::str_at(svc, "/spec/type") {
            "NodePort" => findings.push(finding(
                "SVC-NODEPORT",
                Category::Network,
                Severity::Info,
                target.clone(),
                "The service is reachable on a NodePort on every node, a path network policies do not guard and that usually bypasses ingress controls.",
                "Keep it for tooling only; prefer an Ingress or a Gateway in front, and restrict node ports at the load balancer or firewall.",
            )),
            "LoadBalancer" => findings.push(finding(
                "SVC-LB",
                Category::Network,
                Severity::Info,
                target.clone(),
                "The service publishes a load balancer on the cluster's cloud or network, reachable from outside by default.",
                "Confirm each published service is meant to be public; add source ranges or an internal balancer for the ones that are not.",
            )),
            _ => {}
        }
        let external: Vec<&str> = util::arr_at(svc, "/spec/externalIPs")
            .iter()
            .map(|v| util::vstr(v, ""))
            .collect();
        if !external.is_empty() {
            findings.push(finding(
                "SVC-EXTERNAL-IP",
                Category::Network,
                Severity::Medium,
                target,
                format!("The service claims external IP(s) {} directly on the cluster's network.", external.join(", ")),
                "Route through an ingress or load balancer instead; a direct external IP has no health checks and no access controls of its own.",
            ));
        }
    }
}

fn config_maps(findings: &mut Vec<Finding>, data: &Data) {
    for cm in &data.configmaps {
        let ns = util::namespace(cm);
        let name = util::name(cm);
        if is_system_namespace(ns) {
            continue;
        }
        let sensitive: Vec<String> = util::get(cm, "/data")
            .and_then(|d| d.as_object())
            .map(|entries| entries.keys().filter(|k| SENSITIVE_KEY.is_match(k)).cloned().collect())
            .unwrap_or_default();
        if !sensitive.is_empty() {
            findings.push(finding(
                "CM-SENSITIVE-KEY",
                Category::Secrets,
                Severity::Info,
                format!("ConfigMap {ns}/{name}"),
                format!(
                    "Config map keys look like credentials ({}). Config maps are not encrypted and are readable by anyone who can list config maps in the namespace.",
                    sensitive.join(", ")
                ),
                "Move the values into a Secret, or rename the keys to what the value really holds; rotate anything already in a config map.",
            ));
        }
    }
}

/// Whether a role's rules grant `verbs` on `resources`, by exact or prefix-wildcard match.
fn grants(rules: &[&serde_json::Value], verbs: &[&str], resources: &[&str]) -> bool {
    rules.iter().any(|rule| {
        let rule_verbs: Vec<&str> = util::varr(rule, "/verbs").iter().map(|v| util::vstr(v, "")).collect();
        let rule_resources: Vec<&str> = util::varr(rule, "/resources")
            .iter()
            .map(|v| util::vstr(v, ""))
            .collect();
        let verb_hit = rule_verbs.contains(&"*") || verbs.iter().any(|v| rule_verbs.contains(v));
        let resource_hit = rule_resources.contains(&"*")
            || resources.iter().any(|r| {
                rule_resources
                    .iter()
                    .any(|rr| rr == r || (rr.ends_with('*') && r.starts_with(rr.trim_end_matches('*'))))
            });
        verb_hit && resource_hit
    })
}

fn rules_of(obj: &DynamicObject) -> Vec<&serde_json::Value> {
    util::arr_at(obj, "/rules").iter().collect()
}

fn rbac(findings: &mut Vec<Finding>, data: &Data) {
    // Roles worth flagging, resolved by name for the binding checks. Kubernetes' own roles use
    // wildcards legitimately and are left out, or every cluster would report hundreds of findings.
    let cluster_rules: BTreeMap<&str, Vec<&serde_json::Value>> = data
        .cluster_roles
        .iter()
        .filter(|r| !util::name(r).starts_with("system:"))
        .map(|r| (util::name(r), rules_of(r)))
        .collect();
    let namespaced_rules: BTreeMap<(&str, &str), Vec<&serde_json::Value>> = data
        .roles
        .iter()
        .filter(|r| !util::name(r).starts_with("system:"))
        .map(|r| ((util::namespace(r), util::name(r)), rules_of(r)))
        .collect();
    for role in &data.cluster_roles {
        let name = util::name(role);
        if name.starts_with("system:") || is_default_role(name) {
            continue;
        }
        let rules = rules_of(role);
        if grants(&rules, &["*"], &["*"]) {
            findings.push(finding(
                "RBAC-WILDCARD",
                Category::Rbac,
                Severity::High,
                format!("ClusterRole {name}"),
                "The cluster role grants every verb on every resource, cluster-wide.",
                "Split the role into the smallest set of verbs and resources its subjects use; wildcards stop the API server from judging each grant.",
            ));
        }
        if grants(&rules, &["escalate", "bind", "impersonate"], &["*"]) {
            findings.push(finding(
                "RBAC-ESCALATE",
                Category::Rbac,
                Severity::High,
                format!("ClusterRole {name}"),
                "The role grants escalate, bind or impersonate, each of which can hand out permissions the role itself does not have.",
                "Restrict these verbs to the exact resources and names that need them, or remove them.",
            ));
        }
    }
    for role in &data.roles {
        let name = util::name(role);
        if name.starts_with("system:") {
            continue;
        }
        let ns = util::namespace(role);
        let rules = rules_of(role);
        if grants(&rules, &["*"], &["*"]) {
            findings.push(finding(
                "RBAC-WILDCARD",
                Category::Rbac,
                Severity::High,
                format!("Role {ns}/{name}"),
                "The role grants every verb on every resource within its namespace.",
                "Replace the wildcard with the verbs and resources the role's subjects need.",
            ));
        }
        if grants(&rules, &["escalate", "bind", "impersonate"], &["*"]) {
            findings.push(finding(
                "RBAC-ESCALATE",
                Category::Rbac,
                Severity::High,
                format!("Role {ns}/{name}"),
                "The role grants escalate, bind or impersonate, each of which can hand out permissions the role itself does not have.",
                "Restrict these verbs to the exact resources and names that need them, or remove them.",
            ));
        }
    }
    for binding in data.cluster_role_bindings.iter().chain(&data.role_bindings) {
        let subjects = util::arr_at(binding, "/subjects");
        for subject in subjects {
            let subject_name = util::vstr(subject, "/name");
            let subject_kind = util::vstr(subject, "/kind");
            if subject_name == "system:anonymous" || subject_name == "system:unauthenticated" {
                findings.push(finding(
                    "RBAC-ANON",
                    Category::Rbac,
                    Severity::Critical,
                    binding_target(binding),
                    format!("The binding gives {subject_kind} {subject_name}, meaning unauthenticated callers, a role in the cluster."),
                    "Remove the anonymous subject; if something must call without a token, bind it to the narrowest role that serves it.",
                ));
            }
            if subject_kind == "ServiceAccount" && subject_name == "default" {
                findings.push(finding(
                    "RBAC-DEFAULT-SA",
                    Category::Rbac,
                    Severity::High,
                    binding_target(binding),
                    "The binding grants permissions to a namespace's default service account, so every workload without its own account holds them.",
                    "Create named service accounts for the workloads that need the role, and bind it to them instead.",
                ));
            }
        }
        let non_system = subjects.iter().any(|s| {
            let name = util::vstr(s, "/name");
            let group = util::vstr(s, "/kind") == "Group";
            !name.starts_with("system:") && (!group || name != "system:masters")
        });
        if !non_system {
            continue;
        }
        let role_name = util::str_at(binding, "/roleRef/name").to_string();
        let rules = if util::str_at(binding, "/roleRef/kind") == "ClusterRole" {
            cluster_rules.get(role_name.as_str()).cloned().unwrap_or_default()
        } else {
            namespaced_rules
                .get(&(util::namespace(binding), role_name.as_str()))
                .cloned()
                .unwrap_or_default()
        };
        if role_name == "cluster-admin" {
            findings.push(finding(
                "RBAC-ADMIN-BINDING",
                Category::Rbac,
                Severity::Critical,
                binding_target(binding),
                format!(
                    "The binding grants cluster-admin, full control of the cluster, to {}.",
                    subjects
                        .iter()
                        .map(|s| format!("{} {}", util::vstr(s, "/kind"), util::vstr(s, "/name")))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                "Bind the narrower role the subject actually uses; keep cluster-admin for break-glass access held by few identities.",
            ));
        }
        if !is_default_role(&role_name) && grants(&rules, &["get", "list", "watch"], &["secrets"]) {
            findings.push(finding(
                "RBAC-SECRETS-READ",
                Category::Rbac,
                Severity::Medium,
                binding_target(binding),
                "The binding's role can read secrets, so its subjects hold every credential the cluster stores.",
                "Scope secret reads to one namespace through a Role, or name the secrets the subject needs through a narrower role.",
            ));
        }
    }
}

fn binding_target(binding: &DynamicObject) -> String {
    let role = util::str_at(binding, "/roleRef/name");
    if util::str_at(binding, "/roleRef/kind") == "ClusterRole" {
        format!("ClusterRoleBinding {} ({role})", util::name(binding))
    } else {
        format!(
            "RoleBinding {}/{} ({role})",
            util::namespace(binding),
            util::name(binding)
        )
    }
}

/// Whether the check's fix is a mechanical patch the app can build from the object itself,
/// instead of advice for a person.
pub fn is_fixable(check: &str) -> bool {
    matches!(
        check,
        "POD-SECCOMP-UNSET"
            | "POD-NONROOT-UNSET"
            | "POD-PRIV-ESCALATION"
            | "POD-AUTOMOUNT"
            | "POD-DEFAULT-SA"
            | "NS-PSA-UNSET"
    )
}

/// The merge patch that applies one finding's mechanical fix to the object as it stands now, and
/// the caveat the confirmation shows with it.
///
/// The patch is built from the live object so complete arrays survive the JSON merge patch — a
/// partial `containers` array would replace the whole list. `containers` names the containers a
/// per-container check fixes. `None` when the check needs judgement rather than a patch.
pub fn auto_fix(
    check: &str,
    obj: &DynamicObject,
    containers: &[&str],
) -> Option<(serde_json::Value, &'static str)> {
    let kind = obj.types.as_ref().map(|t| t.kind.as_str()).unwrap_or("");
    let spec_pointer = match kind {
        "Pod" => "/spec",
        "CronJob" => "/spec/jobTemplate/spec/template/spec",
        "Deployment" | "StatefulSet" | "DaemonSet" | "Job" => "/spec/template/spec",
        // The namespace's own fix patches its metadata, not a pod spec.
        "Namespace" if check == "NS-PSA-UNSET" => "/metadata",
        _ => return None,
    };
    match check {
        "POD-SECCOMP-UNSET" => Some((
            nested(
                &format!("{spec_pointer}/securityContext"),
                serde_json::json!({"seccompProfile": {"type": "RuntimeDefault"}}),
            ),
            "Sets seccompProfile.type to RuntimeDefault on the pod spec. Container-level profiles, if any, are left alone.",
        )),
        "POD-NONROOT-UNSET" => Some((
            nested(spec_pointer, serde_json::json!({"runAsNonRoot": true})),
            "The pod spec will refuse images whose default user is root. A container that must run as root fails to start until its own runAsUser is set.",
        )),
        "POD-AUTOMOUNT" | "POD-DEFAULT-SA" => Some((
            nested(spec_pointer, serde_json::json!({"automountServiceAccountToken": false})),
            "Pods stop receiving the service account's API token. Workloads that call the Kubernetes API lose access until they get a token another way.",
        )),
        "POD-PRIV-ESCALATION" => {
            let spec = util::get(obj, spec_pointer)?;
            let existing = util::varr(spec, "/containers");
            let mut updated: Vec<serde_json::Value> = Vec::with_capacity(existing.len());
            let mut hit = false;
            for value in existing {
                let mut one = value.clone();
                if containers.contains(&util::vstr(&one, "/name")) {
                    one["securityContext"]["allowPrivilegeEscalation"] = serde_json::json!(false);
                    hit = true;
                }
                updated.push(one);
            }
            if !hit {
                return None;
            }
            Some((
                nested(&format!("{spec_pointer}/containers"), serde_json::Value::Array(updated)),
                "Sets allowPrivilegeEscalation: false on the container. Images that rely on setuid or file capabilities lose it.",
            ))
        }
        "NS-PSA-UNSET" => Some((
            nested(
                "/metadata/labels",
                serde_json::json!({"pod-security.kubernetes.io/enforce": "baseline"}),
            ),
            "The namespace starts enforcing the baseline Pod Security policy. Pods that break it are rejected on their next update; running pods are unaffected.",
        )),
        _ => None,
    }
}

/// A merge patch body with `leaf` placed at `pointer`'s depth, so one value lands inside the object.
fn nested(pointer: &str, leaf: serde_json::Value) -> serde_json::Value {
    let mut value = leaf;
    for part in pointer.trim_start_matches('/').split('/').into_iter().rev() {
        value = serde_json::json!({ part: value });
    }
    value
}

/// A label on an object's metadata, which lives outside the object body the API serves.
pub fn label_of<'a>(obj: &'a DynamicObject, key: &str) -> &'a str {
    obj.metadata
        .labels
        .as_ref()
        .and_then(|labels| labels.get(key).map(String::as_str))
        .unwrap_or("")
}

/// A pod's control-plane component label, empty when the pod is not one.
pub fn component_of(pod: &DynamicObject) -> &str {
    label_of(pod, "component")
}

/// A short label for a check id, for the pages' tables and the exported report.
pub fn title(check: &str) -> &'static str {
    match check {
        "POD-PRIVILEGED" => "Privileged container",
        "POD-CAPS-ALL" => "All capabilities added",
        "POD-CAPS-DANGER" => "Dangerous capabilities",
        "POD-CAPS-RISKY" => "Extra capabilities",
        "POD-RUN-AS-ROOT" => "Runs as root",
        "POD-NONROOT-UNSET" => "Root not forbidden",
        "POD-PRIV-ESCALATION" => "Privilege escalation allowed",
        "POD-SECCOMP-UNCONFINED" => "Seccomp disabled",
        "POD-SECCOMP-UNSET" => "No seccomp profile",
        "POD-IMAGE-LATEST" => "Unpinned image",
        "POD-LIMITS" => "No resource limits",
        "POD-REQUESTS" => "No resource requests",
        "POD-LIVENESS" => "No liveness probe",
        "POD-READINESS" => "No readiness probe",
        "POD-HOSTPORT" => "Host port bound",
        "POD-HOSTPATH" => "hostPath volume",
        "POD-HOSTPATH-NODE" => "Sensitive hostPath",
        "POD-DEFAULT-SA" => "Default service account used",
        "POD-AUTOMOUNT" => "API token mounted",
        "POD-SECRET-ENV" => "Secrets in env vars",
        "POD-BARE" => "Bare pod",
        "NS-PSA-UNSET" => "No Pod Security labels",
        "NS-NETPOL" => "No network policy",
        "SVC-NODEPORT" => "NodePort service",
        "SVC-LB" => "Published load balancer",
        "SVC-EXTERNAL-IP" => "Direct external IPs",
        "CM-SENSITIVE-KEY" => "Credential-like config map",
        "RBAC-WILDCARD" => "Wildcard RBAC role",
        "RBAC-ESCALATE" => "Escalation verbs granted",
        "RBAC-ANON" => "Anonymous subject bound",
        "RBAC-DEFAULT-SA" => "Default account granted a role",
        "RBAC-ADMIN-BINDING" => "cluster-admin granted",
        "RBAC-SECRETS-READ" => "Cluster-wide secret reads",
        "CP-ANON-AUTH" => "Anonymous API requests",
        "CP-AUTHZ-RBAC" => "RBAC not enforced",
        "CP-AUDIT" => "No audit log",
        "CP-ENCRYPT" => "Secrets unencrypted in etcd",
        "CP-PROFILE" => "Profiling endpoints on",
        "CP-ETCD-CERT" => "etcd without client certs",
        "CP-ETCD-AUTO-TLS" => "etcd self-signed TLS",
        "MESH-VS-CATCH-ALL" => "Catch-all route shadows routes",
        "MESH-VS-PREFIX-STAR" => "Prefix with a star is literal",
        "MESH-VS-PREFIX-UNSEGMENTED" => "Prefix swallows neighbouring paths",
        "MESH-VS-REGEX-ANY" => "Broad regex match",
        "MESH-VS-HOST-WILDCARD" => "Gateway accepts any host",
        "MESH-AUTHZ-ALLOW-ALL" => "Allow rule matches everything",
        "MESH-AUTHZ-ALLOW-NO-FROM" => "Allow rule has no from",
        "MESH-AUTHZ-SOURCE-WILDCARD" => "Wildcard source",
        "MESH-AUTHZ-PATH-WILDCARD" => "Path wildcard",
        "MESH-AUTHZ-METHOD-WILDCARD" => "Method wildcard",
        _ => "Finding",
    }
}

/// The value of a `--flag=value` argument, `None` when the flag is absent.
fn flag_value(args: &[String], name: &str) -> Option<String> {
    args.iter().find_map(|arg| {
        arg.strip_prefix(name)
            .filter(|rest| rest.starts_with('='))
            .map(|rest| rest[1..].to_string())
    })
}

/// Whether the flag appears at all, in `--flag` or `--flag=value` form.
fn has_flag(args: &[String], name: &str) -> bool {
    args.iter()
        .any(|arg| arg == name || arg.starts_with(&format!("{name}=")))
}

/// A control-plane pod's flattened container arguments.
fn args_of(pod: &DynamicObject) -> Vec<String> {
    util::arr_at(pod, "/spec/containers")
        .iter()
        .flat_map(|c| {
            util::varr(c, "/args")
                .iter()
                .map(|v| util::vstr(v, "").to_string())
                .collect::<Vec<_>>()
        })
        .collect()
}

fn control_plane(findings: &mut Vec<Finding>, data: &Data) {
    let mut apiserver: Option<&DynamicObject> = None;
    let mut etcd: Option<&DynamicObject> = None;
    let mut managers: Vec<&DynamicObject> = Vec::new();
    for pod in &data.pods {
        let component = component_of(pod);
        match component {
            "kube-apiserver" if apiserver.is_none() => apiserver = Some(pod),
            "etcd" if etcd.is_none() => etcd = Some(pod),
            "kube-controller-manager" | "kube-scheduler" => managers.push(pod),
            _ => {}
        }
    }
    let Some(apiserver) = apiserver else {
        // The control plane is not visible from here; the CIS page says the same in its notes.
        return;
    };
    let args = args_of(apiserver);
    if flag_value(&args, "--anonymous-auth").as_deref() != Some("false") {
        findings.push(finding(
            "CP-ANON-AUTH",
            Category::ControlPlane,
            Severity::High,
            "API server",
            "Anonymous requests to the API server are allowed (the default unless --anonymous-auth=false), so unauthenticated callers reach whatever the authorizer permits them.",
            "Start the API server with --anonymous-auth=false and keep what calls it without a token authenticated instead.",
        ));
    }
    let mode = flag_value(&args, "--authorization-mode").unwrap_or_default();
    if !mode.split(',').any(|m| m.trim() == "RBAC") {
        findings.push(finding(
            "CP-AUTHZ-RBAC",
            Category::ControlPlane,
            Severity::High,
            "API server",
            "The API server's authorization modes do not include RBAC, so role-based access control is not what decides requests.",
            "Add RBAC (with Node) to --authorization-mode and restart the API server.",
        ));
    }
    if !has_flag(&args, "--audit-log-path") {
        findings.push(finding(
            "CP-AUDIT",
            Category::ControlPlane,
            Severity::Medium,
            "API server",
            "The API server writes no audit log, so who changed what cannot be reconstructed after an incident.",
            "Start the API server with --audit-log-path, --audit-log-maxage, --audit-log-maxbackup and --audit-log-maxsize, and ship the log somewhere durable.",
        ));
    }
    if !has_flag(&args, "--encryption-provider-config") {
        findings.push(finding(
            "CP-ENCRYPT",
            Category::ControlPlane,
            Severity::Medium,
            "API server",
            "Secrets are stored unencrypted in etcd, so etcd's storage or backups hold every cluster credential in the clear.",
            "Provide --encryption-provider-config with an aescbc or kms provider and re-encrypt the secrets that already exist.",
        ));
    }
    let mut unprofiled: Vec<&str> = Vec::new();
    for pod in managers.iter().chain(std::iter::once(&apiserver)) {
        if flag_value(&args_of(pod), "--profiling").as_deref() != Some("false") {
            unprofiled.push(util::name(pod));
        }
    }
    if !unprofiled.is_empty() {
        findings.push(finding(
            "CP-PROFILE",
            Category::ControlPlane,
            Severity::Low,
            format!("Control plane ({})", unprofiled.join(", ")),
            "The control plane component's profiling endpoint (/debug/pprof) is enabled, which leaks internals if it is ever reached anonymously.",
            "Start each component with --profiling=false.",
        ));
    }
    if let Some(etcd) = etcd {
        let etcd_args = args_of(etcd);
        let cert_auth = has_flag(&etcd_args, "--client-cert-auth")
            && flag_value(&etcd_args, "--client-cert-auth").as_deref() != Some("false");
        if !cert_auth {
            findings.push(finding(
                "CP-ETCD-CERT",
                Category::ControlPlane,
                Severity::Critical,
                "etcd",
                "etcd does not require client certificates, so anyone who can reach its port reads and writes the cluster's state.",
                "Start etcd with --client-cert-auth=true and --trusted-ca-file pointing at the API server's CA.",
            ));
        }
        if flag_value(&etcd_args, "--auto-tls").as_deref() == Some("true") {
            findings.push(finding(
                "CP-ETCD-AUTO-TLS",
                Category::ControlPlane,
                Severity::High,
                "etcd",
                "etcd generates its own self-signed certificates, which no client can verify and which often pair with an open listener.",
                "Remove --auto-tls and pin --cert-file, --key-file and --trusted-ca-file to certificates you issue.",
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::testing::{empty_data, obj, workload};
    use super::*;

    /// The first finding of one check, owned, so tests can read its fields.
    fn one(data: &Data, check: &str) -> Option<Finding> {
        scan(data).into_iter().find(|f| f.check == check)
    }

    #[test]
    fn a_privileged_container_is_critical() {
        let data = empty_data("v1.31.0");
        let mut data = data;
        data.workloads = vec![workload(
            "Deployment",
            serde_json::json!({
                "apiVersion": "apps/v1", "kind": "Deployment",
                "metadata": {"name": "agent", "namespace": "ops"},
                "spec": {"template": {"spec": {"containers": [
                    {"name": "agent", "image": "agent:1.2", "securityContext": {"privileged": true}}
                ]}}}
            }),
        )];
        let finding = one(&data, "POD-PRIVILEGED").expect("privileged must be reported");
        assert_eq!(finding.severity, Severity::Critical);
        assert_eq!(finding.target, "Deployment ops/agent:agent");
    }

    #[test]
    fn a_latest_image_and_missing_limits_are_reported() {
        let mut data = empty_data("v1.31.0");
        data.workloads = vec![workload(
            "Deployment",
            serde_json::json!({
                "apiVersion": "apps/v1", "kind": "Deployment",
                "metadata": {"name": "web", "namespace": "app"},
                "spec": {"template": {"spec": {"containers": [
                    {"name": "web", "image": "nginx"}
                ]}}}
            }),
        )];
        assert!(one(&data, "POD-IMAGE-LATEST").is_some());
        assert!(one(&data, "POD-LIMITS").is_some());
        assert!(one(&data, "POD-LIVENESS").is_some());
    }

    #[test]
    fn a_docker_socket_host_path_is_critical() {
        let mut data = empty_data("v1.31.0");
        data.workloads = vec![workload(
            "Deployment",
            serde_json::json!({
                "apiVersion": "apps/v1", "kind": "Deployment",
                "metadata": {"name": "builder", "namespace": "ci"},
                "spec": {"template": {"spec": {
                    "containers": [{"name": "builder", "image": "builder:1"}],
                    "volumes": [{"name": "sock", "hostPath": {"path": "/var/run/docker.sock"}}]
                }}}
            }),
        )];
        let finding = one(&data, "POD-HOSTPATH-NODE").expect("docker.sock must be reported");
        assert_eq!(finding.severity, Severity::Critical);
    }

    #[test]
    fn the_default_service_account_token_is_flagged() {
        let mut data = empty_data("v1.31.0");
        data.workloads = vec![workload(
            "StatefulSet",
            serde_json::json!({
                "apiVersion": "apps/v1", "kind": "StatefulSet",
                "metadata": {"name": "db", "namespace": "app"},
                "spec": {"template": {"spec": {"containers": [{"name": "db", "image": "pg:16"}]}}}
            }),
        )];
        let finding = one(&data, "POD-DEFAULT-SA").expect("default SA token must be flagged");
        assert_eq!(finding.severity, Severity::High);
    }

    #[test]
    fn namespaces_without_psa_labels_or_network_policies_are_reported() {
        let mut data = empty_data("v1.31.0");
        data.pods = vec![obj(serde_json::json!({
            "apiVersion": "v1", "kind": "Pod",
            "metadata": {"name": "p", "namespace": "app"},
            "spec": {"containers": [{"name": "p", "image": "app:1"}]}
        }))];
        data.namespaces = vec![obj(serde_json::json!({
            "apiVersion": "v1", "kind": "Namespace", "metadata": {"name": "app"}
        }))];
        assert!(one(&data, "NS-PSA-UNSET").is_some(), "missing PSA labels");
        assert!(one(&data, "NS-NETPOL").is_some(), "missing network policy");

        data.netpols = vec![obj(serde_json::json!({
            "apiVersion": "networking.k8s.io/v1", "kind": "NetworkPolicy",
            "metadata": {"name": "default-deny", "namespace": "app"}
        }))];
        assert!(one(&data, "NS-NETPOL").is_none(), "a policy answers the check");
    }

    #[test]
    fn wildcards_and_admin_bindings_are_reported() {
        let mut data = empty_data("v1.31.0");
        data.cluster_roles = vec![obj(serde_json::json!({
            "apiVersion": "rbac.authorization.k8s.io/v1", "kind": "ClusterRole",
            "metadata": {"name": "everything"},
            "rules": [{"apiGroups": ["*"], "resources": ["*"], "verbs": ["*"]}]
        }))];
        data.cluster_role_bindings = vec![obj(serde_json::json!({
            "apiVersion": "rbac.authorization.k8s.io/v1", "kind": "ClusterRoleBinding",
            "metadata": {"name": "everything-bound"},
            "roleRef": {"kind": "ClusterRole", "name": "cluster-admin", "apiGroup": "rbac.authorization.k8s.io"},
            "subjects": [{"kind": "User", "name": "alice", "apiGroup": "rbac.authorization.k8s.io"}]
        }))];
        assert!(one(&data, "RBAC-WILDCARD").is_some(), "wildcard role");
        let binding = one(&data, "RBAC-ADMIN-BINDING").expect("cluster-admin to a user");
        assert_eq!(binding.severity, Severity::Critical);
        // system: subjects are left alone.
        data.cluster_role_bindings[0] = obj(serde_json::json!({
            "apiVersion": "rbac.authorization.k8s.io/v1", "kind": "ClusterRoleBinding",
            "metadata": {"name": "system-bound"},
            "roleRef": {"kind": "ClusterRole", "name": "cluster-admin", "apiGroup": "rbac.authorization.k8s.io"},
            "subjects": [{"kind": "Group", "name": "system:masters", "apiGroup": "rbac.authorization.k8s.io"}]
        }));
        assert!(
            one(&data, "RBAC-ADMIN-BINDING").is_none(),
            "system:masters is expected to hold cluster-admin"
        );
    }

    #[test]
    fn an_unhardened_api_server_is_reported() {
        let mut data = empty_data("v1.31.0");
        data.pods = vec![obj(serde_json::json!({
            "apiVersion": "v1", "kind": "Pod",
            "metadata": {"name": "kube-apiserver", "namespace": "kube-system", "labels": {"component": "kube-apiserver"}},
            "spec": {"containers": [{"name": "apiserver", "image": "registry/kube-apiserver:v1.31.0"}]}
        }))];
        assert!(one(&data, "CP-ANON-AUTH").is_some(), "anonymous auth defaults to on");
        assert!(one(&data, "CP-AUTHZ-RBAC").is_some(), "no authorization mode");
        assert!(one(&data, "CP-AUDIT").is_some(), "no audit log");
        // The checks stay quiet when the flags are right.
        data.pods[0] = obj(serde_json::json!({
            "apiVersion": "v1", "kind": "Pod",
            "metadata": {"name": "kube-apiserver", "namespace": "kube-system", "labels": {"component": "kube-apiserver"}},
            "spec": {"containers": [{"name": "apiserver", "image": "registry/kube-apiserver:v1.31.0", "args": [
                "--anonymous-auth=false", "--authorization-mode=Node,RBAC", "--audit-log-path=/var/log/audit.log",
                "--encryption-provider-config=/etc/kubernetes/pki/enc.yaml", "--profiling=false"
            ]}]}
        }));
        assert!(one(&data, "CP-ANON-AUTH").is_none());
        assert!(one(&data, "CP-AUTHZ-RBAC").is_none());
        assert!(one(&data, "CP-AUDIT").is_none());
        assert!(one(&data, "CP-ENCRYPT").is_none());
    }

    #[test]
    fn a_config_map_with_a_password_key_is_reported() {
        let mut data = empty_data("v1.31.0");
        data.configmaps = vec![obj(serde_json::json!({
            "apiVersion": "v1", "kind": "ConfigMap",
            "metadata": {"name": "settings", "namespace": "app"},
            "data": {"db_password": "hunter2", "log_level": "info"}
        }))];
        let finding = one(&data, "CM-SENSITIVE-KEY").expect("password key");
        assert!(finding.why.contains("db_password"));
    }

    #[test]
    fn findings_sort_most_severe_first() {
        let mut data = empty_data("v1.31.0");
        data.workloads = vec![workload(
            "Deployment",
            serde_json::json!({
                "apiVersion": "apps/v1", "kind": "Deployment",
                "metadata": {"name": "web", "namespace": "app"},
                "spec": {"template": {"spec": {"containers": [
                    {"name": "web", "image": "nginx", "securityContext": {"privileged": true}}
                ]}}}
            }),
        )];
        let findings = scan(&data);
        assert!(findings.windows(2).all(|w| w[0].severity <= w[1].severity));
    }
}

#[cfg(test)]
mod platform_tests {
    use super::super::testing::{empty_data, workload};
    use super::*;

    #[test]
    fn platform_components_are_marked_in_their_own_namespaces() {
        let mut data = empty_data("v1.31.0");
        data.workloads = vec![
            workload(
                "DaemonSet",
                serde_json::json!({
                    "apiVersion": "apps/v1", "kind": "DaemonSet",
                    "metadata": {"name": "kube-proxy", "namespace": "kube-system"},
                    "spec": {"template": {"spec": {"containers": [
                        {"name": "kube-proxy", "image": "registry/kp:v1", "securityContext": {"privileged": true}}
                    ]}}}
                }),
            ),
            workload(
                "DaemonSet",
                serde_json::json!({
                    "apiVersion": "apps/v1", "kind": "DaemonSet",
                    "metadata": {"name": "agent", "namespace": "gke-managed-system"},
                    "spec": {"template": {"spec": {"containers": [
                        {"name": "agent", "image": "registry/a:v1", "securityContext": {"privileged": true}}
                    ]}}}
                }),
            ),
            workload(
                "Deployment",
                serde_json::json!({
                    "apiVersion": "apps/v1", "kind": "Deployment",
                    "metadata": {"name": "app", "namespace": "payments"},
                    "spec": {"template": {"spec": {"containers": [
                        {"name": "app", "image": "app:1", "securityContext": {"privileged": true}}
                    ]}}}
                }),
            ),
        ];
        let findings = scan(&data);
        for finding in &findings {
            let expected = finding.target.contains("kube-system")
                || finding.target.contains("gke-managed-system");
            assert_eq!(
                finding.platform, expected,
                "{:?} on {} should be platform={expected}",
                finding.check, finding.target
            );
        }
        // A target without a namespace, like a cluster role, is never platform.
        assert!(!target_platform("ClusterRole custom"));
        assert!(target_platform("Namespace kube-public"));
        assert!(!target_platform("API server"));
    }
}

#[cfg(test)]
mod auto_fix_tests {
    use super::super::testing::obj;
    use super::*;

    #[test]
    fn a_container_fix_carries_the_whole_containers_array() {
        let deployment = obj(serde_json::json!({
            "apiVersion": "apps/v1", "kind": "Deployment",
            "metadata": {"name": "web", "namespace": "app"},
            "spec": {"template": {"spec": {"containers": [
                {"name": "web", "image": "web:1"},
                {"name": "proxy", "image": "proxy:1"}
            ]}}}
        }));
        let (patch, warning) = auto_fix("POD-PRIV-ESCALATION", &deployment, &["web"]).expect("fixable");
        assert!(warning.contains("allowPrivilegeEscalation"));
        // The patch reaches the template's containers through the deployment's spec...
        let containers = &patch["spec"]["template"]["spec"]["containers"];
        // ...and carries BOTH containers, since a merge patch would otherwise replace the list.
        assert_eq!(containers.as_array().unwrap().len(), 2);
        assert_eq!(
            containers[0]["securityContext"]["allowPrivilegeEscalation"],
            serde_json::json!(false)
        );
        // The untouched container keeps its own keys, untouched.
        assert!(containers[1].get("securityContext").is_none());
    }

    #[test]
    fn pod_level_fixes_reach_the_right_pointer_per_kind() {
        let cron = obj(serde_json::json!({
            "apiVersion": "batch/v1", "kind": "CronJob",
            "metadata": {"name": "c", "namespace": "n"},
            "spec": {"jobTemplate": {"spec": {"template": {"spec": {"containers": [{"name": "x"}]}}}}}
        }));
        let (patch, _) = auto_fix("POD-NONROOT-UNSET", &cron, &[]).expect("fixable");
        assert_eq!(
            patch["spec"]["jobTemplate"]["spec"]["template"]["spec"]["runAsNonRoot"],
            serde_json::json!(true)
        );

        let pod = obj(serde_json::json!({
            "apiVersion": "v1", "kind": "Pod",
            "metadata": {"name": "p", "namespace": "n"},
            "spec": {"containers": [{"name": "p", "image": "p:1"}]}
        }));
        let (patch, _) = auto_fix("POD-AUTOMOUNT", &pod, &[]).expect("fixable");
        assert_eq!(patch["spec"]["automountServiceAccountToken"], serde_json::json!(false));
    }

    #[test]
    fn a_namespace_fix_sets_the_baseline_label() {
        let ns = obj(serde_json::json!({
            "apiVersion": "v1", "kind": "Namespace",
            "metadata": {"name": "app", "labels": {"team": "payments"}}
        }));
        let (patch, warning) = auto_fix("NS-PSA-UNSET", &ns, &[]).expect("fixable");
        assert_eq!(
            patch["metadata"]["labels"]["pod-security.kubernetes.io/enforce"],
            serde_json::json!("baseline")
        );
        // The other labels are not in the patch, so the merge patch leaves them alone.
        assert!(patch["metadata"]["labels"].get("team").is_none());
        assert!(warning.contains("baseline"));
    }

    #[test]
    fn unfixable_checks_and_objects_answer_none() {
        let deployment = obj(serde_json::json!({
            "apiVersion": "apps/v1", "kind": "Deployment",
            "metadata": {"name": "web", "namespace": "app"},
            "spec": {"template": {"spec": {"containers": [{"name": "web", "image": "web:1"}]}}}
        }));
        assert!(auto_fix("POD-IMAGE-LATEST", &deployment, &[]).is_none());
        assert!(auto_fix("POD-PRIV-ESCALATION", &deployment, &["no-such-container"]).is_none());
        // A namespace cannot take a workload fix.
        let ns = obj(serde_json::json!({"apiVersion": "v1", "kind": "Namespace", "metadata": {"name": "app"}}));
        assert!(auto_fix("POD-NONROOT-UNSET", &ns, &[]).is_none());
    }
}
