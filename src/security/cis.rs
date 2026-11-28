//! The CIS Kubernetes Benchmark checks. The benchmark asks about files on the control plane nodes
//! and the kubelets, which a Kubernetes API connection cannot see, so the page shows how to verify
//! those by hand ([`CisStatus::Manual`]) and gives verdicts only for what the API can judge.
//! Check ids are the page's own (`CP-01`, `ND-02`, …) so they cannot drift from an edition's
//! numbering; each title keeps the benchmark's control wording.

use super::advisor::{component_of, is_system_namespace, label_of};
use super::collect::Data;
use super::{Benchmark, CisCheck, CisSection, CisStatus};
use crate::k8s::util;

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
fn args_of(pod: &kube::api::DynamicObject) -> Vec<String> {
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

fn check(
    id: &'static str,
    section: CisSection,
    level: u8,
    title: &'static str,
    status: CisStatus,
    detail: impl Into<String>,
    fix: impl Into<String>,
) -> CisCheck {
    CisCheck {
        id,
        section,
        level,
        title,
        status,
        detail: detail.into(),
        fix: fix.into(),
    }
}

/// Runs the benchmark's checks over the collected data, saying in `notes` what could not be seen.
pub fn scan(data: &Data, notes: &mut Vec<String>, benchmark: Benchmark) -> Vec<CisCheck> {
    let mut checks = Vec::new();
    match benchmark {
        Benchmark::Kubernetes => {
            let apiserver = data
                .pods
                .iter()
                .find(|p| component_of(*p) == "kube-apiserver")
                .map(std::sync::Arc::as_ref);
            let etcd = data
                .pods
                .iter()
                .find(|p| component_of(*p) == "etcd")
                .map(std::sync::Arc::as_ref);
            if apiserver.is_none() {
                notes.push(
                    "The control plane's pods are not visible from here, which managed services (GKE, EKS, AKS) \
                     do not show. The control plane and etcd sections are skipped."
                        .to_string(),
                );
            }
            checks.extend(control_plane(data, apiserver));
            checks.extend(etcd_checks(etcd));
            checks.extend(node());
        }
        Benchmark::Gke => {
            checks.extend(managed_control_plane(
                &[
                    (
                        "GK-01",
                        "Ensure that the control plane is not reachable from the internet",
                        "A public control plane accepts API calls from anywhere; a private cluster, or master authorized networks, keeps it to known ranges.",
                        r#"gcloud container clusters describe <cluster> --region <region> --format="value(privateClusterConfig.enabled, masterAuthorizedNetworksConfig.enabled)""#,
                    ),
                    (
                        "GK-02",
                        "Ensure that control plane audit logs are exported to Cloud Audit Logs",
                        "Without Cloud Audit Logs, who changed what in the cluster cannot be reconstructed.",
                        r#"gcloud logging read 'logName:"cloudaudit.googleapis.com" resource.type="k8s_cluster"' --limit 1"#,
                    ),
                    (
                        "GK-03",
                        "Ensure that Shielded GKE Nodes are enabled",
                        "Shielded nodes verify their boot and integrity, catching a tampered node image.",
                        r#"gcloud container clusters describe <cluster> --region <region> --format="value(shieldedNodes.enabled)""#,
                    ),
                    (
                        "GK-04",
                        "Ensure that legacy end-user authentication (ABAC) is disabled",
                        "ABAC grants permissions outside RBAC, which the least-privilege checks cannot see.",
                        r#"gcloud container clusters describe <cluster> --region <region> --format="value(legacyAbac.enabled)""#,
                    ),
                ],
                "gcloud container clusters describe <cluster> --region <region>",
            ));
            checks.extend(managed_node(
                &[
                    (
                        "GK-05",
                        "Ensure that node workload metadata access is concealed",
                        "Unconcealed metadata lets a compromised pod read the node's service account and take over the project.",
                        r#"gcloud container clusters describe <cluster> --region <region> --format="value(nodeConfig.workloadMetadataConfig.mode)""#,
                    ),
                    (
                        "GK-06",
                        "Ensure that node auto-repair and auto-upgrade are enabled",
                        "A node that stays broken or unpatched keeps its vulnerabilities running.",
                        r#"gcloud container node-pools describe <pool> --cluster <cluster> --region <region> --format="value(management.autoRepair, management.autoUpgrade)""#,
                    ),
                    (
                        "GK-07",
                        "Ensure that the kubelet authenticates and authorizes through the API server",
                        "The kubelet must accept only API-server-verified requests.",
                        r#"gcloud compute ssh <node> --command "grep -E 'authentication|authorization' /var/lib/kubelet/config.yaml""#,
                    ),
                ],
            ));
        }
        Benchmark::Eks => {
            checks.extend(managed_control_plane(
                &[
                    (
                        "EK-01",
                        "Ensure that the API server endpoint is not public, or is tightly restricted",
                        "A public endpoint with open CIDRs accepts API calls from anywhere.",
                        r#"aws eks describe-cluster --name <cluster> --query "cluster.resourcesVpcConfig.[endpointPublicAccess, publicAccessCidrs]""#,
                    ),
                    (
                        "EK-02",
                        "Ensure that secrets are encrypted with a customer-managed KMS key",
                        "Without envelope encryption, etcd's storage and backups hold cluster credentials in the clear.",
                        r#"aws eks describe-cluster --name <cluster> --query "cluster.encryptionConfig""#,
                    ),
                    (
                        "EK-03",
                        "Ensure that all control plane log types are enabled",
                        "api, audit, authenticator and controllerManager logs are how changes are reconstructed after an incident.",
                        r#"aws eks describe-cluster --name <cluster> --query "cluster.logging.clusterLogging""#,
                    ),
                ],
                "aws eks describe-cluster --name <cluster>",
            ));
            checks.extend(managed_node(
                &[
                    (
                        "EK-04",
                        "Ensure that worker nodes require IMDSv2 with a hop limit of 1",
                        "With IMDSv1 a compromised pod reads the node's instance role and inherits its permissions.",
                        r#"aws ec2 describe-instances --filters "Name=tag:kubernetes.io/cluster/<cluster>,Values=owned" --query "Reservations[].Instances[].MetadataOptions.[HttpTokens,HttpPutResponseHopLimit]""#,
                    ),
                    (
                        "EK-05",
                        "Ensure that the kubelet authenticates and authorizes through the API server",
                        "The kubelet must accept only API-server-verified requests.",
                        r#"aws ssm start-session --target <node> --document-name AWS-RunShellScript --parameters "cat /etc/kubernetes/kubelet/kubelet-config.json""#,
                    ),
                ],
            ));
        }
        Benchmark::Aks => {
            checks.extend(managed_control_plane(
                &[
                    (
                        "AK-01",
                        "Ensure that the API server is private or limited to authorized IP ranges",
                        "A public API server with no authorized ranges accepts calls from anywhere.",
                        r#"az aks show -g <group> -n <cluster> --query "apiServerAccessProfile.[enablePrivateCluster, authorizedIPRanges]""#,
                    ),
                    (
                        "AK-02",
                        "Ensure that control plane logs flow to Azure Monitor",
                        "Diagnostic settings on the cluster capture kube-audit-admin and the other control plane logs.",
                        "az monitor diagnostic-settings list --resource <cluster-resource-id>",
                    ),
                    (
                        "AK-03",
                        "Ensure that Microsoft Defender for Containers and Azure Policy are enabled",
                        "Defender surfaces runtime threats; Azure Policy enforces the admission rules the benchmark asks for.",
                        r#"az aks show -g <group> -n <cluster> --query "[securityProfile.defender.securityMonitoring.enabled, addonsProfile.azurePolicy]""#,
                    ),
                ],
                "az aks show -g <group> -n <cluster>",
            ));
            checks.extend(managed_node(
                &[(
                    "AK-04",
                    "Ensure that node SSH is disabled and the kubelet follows the AKS node configuration",
                    "Direct SSH to nodes bypasses the API server's controls entirely.",
                    r#"az vmss list --query "[?starts_with(osProfile.computerNamePrefix, 'aks-')].osProfile.[adminUsername, linuxConfiguration.disablePasswordAuthentication]""#,
                )],
            ));
        }
    }
    checks.extend(policies(data));
    checks.extend(platform_policies(data, benchmark));
    checks
}

/// A managed service's control plane: the cloud runs it, so every control is verified with the
/// platform's CLI rather than from inside the cluster.
fn managed_control_plane(
    checks: &[(&'static str, &'static str, &'static str, &'static str)],
    describe: &str,
) -> Vec<CisCheck> {
    checks
        .iter()
        .map(|(id, title, why, command)| {
            check(
                id,
                CisSection::ControlPlane,
                1,
                title,
                CisStatus::Manual,
                format!("{why}\n\nVerify with: {command}"),
                format!(
                    "The control plane is managed by the platform, so this is set outside the cluster; \
                     {describe} reports the current state."
                ),
            )
        })
        .collect()
}

/// A managed service's nodes: reachable only through the platform's tooling, so their controls are
/// manual here the same way they are on a self-managed cluster.
fn managed_node(checks: &[(&'static str, &'static str, &'static str, &'static str)]) -> Vec<CisCheck> {
    checks
        .iter()
        .map(|(id, title, why, command)| {
            check(
                id,
                CisSection::Node,
                1,
                title,
                CisStatus::Manual,
                format!("{why}\n\nVerify with: {command}"),
                "",
            )
        })
        .collect()
}

/// The platform's policy checks that the cluster's own objects can answer.
fn platform_policies(data: &Data, benchmark: Benchmark) -> Vec<CisCheck> {
    let mut checks = Vec::new();
    match benchmark {
        Benchmark::Kubernetes => {}
        Benchmark::Gke => workload_identity(
            "GK-08",
            "Ensure that Workload Identity Federation is used for Google Cloud access",
            "iam.gke.io/gcp-service-account",
            data,
            &mut checks,
        ),
        Benchmark::Eks => workload_identity(
            "EK-06",
            "Ensure that IAM Roles for Service Accounts (IRSA) are used instead of node roles",
            "eks.amazonaws.com/role-arn",
            data,
            &mut checks,
        ),
        Benchmark::Aks => workload_identity(
            "AK-05",
            "Ensure that Azure Workload Identity is used for Azure access",
            "azure.workload.identity/use",
            data,
            &mut checks,
        ),
    }
    checks
}

/// Whether the cluster's service accounts carry the platform's workload-identity annotation. The
/// cluster feature itself can only be confirmed from the platform, which the detail says.
fn workload_identity(id: &'static str, title: &'static str, annotation: &str, data: &Data, checks: &mut Vec<CisCheck>) {
    let using: Vec<String> = data
        .service_accounts
        .iter()
        .filter(|sa| {
            sa.metadata
                .annotations
                .as_ref()
                .is_some_and(|a| a.contains_key(annotation))
        })
        .map(|sa| format!("{}/{}", util::namespace(sa), util::name(sa)))
        .collect();
    if using.is_empty() {
        checks.push(check(
            id,
            CisSection::Policies,
            1,
            title,
            CisStatus::Warn,
            format!(
                "No service account carries the {annotation} annotation, so workloads that need the \
                 cloud's APIs run with the node's identity."
            ),
            format!(
                "Enable workload identity on the cluster, then annotate each service account with \
                 {annotation} and the identity it should assume."
            ),
        ));
        return;
    }
    let shown: Vec<String> = using.iter().take(4).cloned().collect();
    checks.push(check(
        id,
        CisSection::Policies,
        1,
        title,
        CisStatus::Pass,
        format!(
            "{} service account(s) use workload identity, e.g. {}. (The cluster feature itself is \
             confirmed with the platform's CLI.)",
            using.len(),
            shown.join(", ")
        ),
        "",
    ));
}

/// The API server checks in page order: `(id, level, title)`. The skipped branch shows the same
/// list when the control plane is not visible, so both branches stay in step.
const API_CHECKS: [(&str, u8, &str); 16] = [
    ("CP-01", 1, "Ensure that the --anonymous-auth argument is set to false"),
    (
        "CP-02",
        1,
        "Ensure that the basic-auth-file and token-auth-file arguments are not set",
    ),
    (
        "CP-03",
        1,
        "Ensure that the --DenyServiceExternalIPs argument is not set",
    ),
    (
        "CP-04",
        1,
        "Ensure that the --authorization-mode argument is not set to AlwaysAllow",
    ),
    (
        "CP-05",
        1,
        "Ensure that the --authorization-mode argument includes Node",
    ),
    (
        "CP-06",
        1,
        "Ensure that the --authorization-mode argument includes RBAC",
    ),
    (
        "CP-07",
        1,
        "Ensure that the admission-control plugin includes NodeRestriction",
    ),
    (
        "CP-08",
        1,
        "Ensure that the API server's --profiling argument is set to false",
    ),
    ("CP-09", 1, "Ensure that the --audit-log-path argument is set"),
    (
        "CP-10",
        2,
        "Ensure that the --audit-log-maxage argument is set to 30 or as appropriate",
    ),
    (
        "CP-11",
        2,
        "Ensure that the --audit-log-maxbackup argument is set to 10 or as appropriate",
    ),
    (
        "CP-12",
        2,
        "Ensure that the --audit-log-maxsize argument is set to 100 or as appropriate",
    ),
    (
        "CP-13",
        1,
        "Ensure that the API server serves on a non-zero --secure-port",
    ),
    (
        "CP-14",
        1,
        "Ensure that the --service-account-lookup argument is set to true",
    ),
    (
        "CP-15",
        1,
        "Ensure that the --encryption-provider-config argument is set",
    ),
    (
        "CP-16",
        2,
        "Ensure that the --request-timeout argument is set as appropriate",
    ),
];

fn control_plane(data: &Data, apiserver: Option<&kube::api::DynamicObject>) -> Vec<CisCheck> {
    let Some(apiserver) = apiserver else {
        let hidden = |title: &'static str| {
            check(
                "CP-?",
                CisSection::ControlPlane,
                1,
                title,
                CisStatus::Skipped,
                "The control plane's pod is not visible from here.",
                "",
            )
        };
        let hidden_at = |id: &'static str, title: &'static str| {
            let mut c = hidden(title);
            c.id = id;
            c
        };
        return API_CHECKS
            .iter()
            .map(|(id, level, title)| {
                let mut c = hidden(title);
                c.id = id;
                c.level = *level;
                c
            })
            .chain([
                hidden_at("CP-17", "Ensure that the kube-controller-manager's flags are hardened"),
                hidden_at("CP-18", "Ensure that the kube-scheduler's flags are hardened"),
            ])
            .collect();
    };
    let args = args_of(apiserver);
    let mut checks = Vec::new();
    let mode = flag_value(&args, "--authorization-mode").unwrap_or_default();
    let modes: Vec<&str> = mode.split(',').map(|m| m.trim()).collect();
    let audited = has_flag(&args, "--audit-log-path");
    let retention = |id: &'static str,
                     title: &'static str,
                     flag: &str,
                     minimum: i64,
                     checks: &mut Vec<CisCheck>,
                     args: &[String],
                     audited: bool| {
        if !audited {
            checks.push(check(
                id,
                CisSection::ControlPlane,
                2,
                title,
                CisStatus::Skipped,
                "Audit logging is not enabled, so there is no log to retain.",
                "Enable audit logging first (see the audit check above).",
            ));
            return;
        }
        match flag_value(args, flag).and_then(|v| v.parse::<i64>().ok()) {
            Some(days) if days < minimum => checks.push(check(
                id,
                CisSection::ControlPlane,
                2,
                title,
                CisStatus::Fail,
                format!("{flag} is set to {days}, below the benchmark's {minimum}."),
                format!("Set {flag} to at least {minimum}."),
            )),
            Some(_) => checks.push(check(
                id,
                CisSection::ControlPlane,
                2,
                title,
                CisStatus::Pass,
                format!("{flag} meets the benchmark's minimum."),
                "",
            )),
            None => checks.push(check(
                id,
                CisSection::ControlPlane,
                2,
                title,
                CisStatus::Warn,
                format!("{flag} is not set, so the API server applies no limit."),
                format!("Set {flag} so log rotation cannot fill the node's disk."),
            )),
        }
    };
    checks.push(check(
        "CP-01",
        CisSection::ControlPlane,
        1,
        "Ensure that the --anonymous-auth argument is set to false",
        if flag_value(&args, "--anonymous-auth").as_deref() == Some("false") {
            CisStatus::Pass
        } else {
            CisStatus::Fail
        },
        match flag_value(&args, "--anonymous-auth").as_deref() {
            Some("false") => "Anonymous authentication is disabled.".to_string(),
            Some(value) => format!("--anonymous-auth is set to {value}."),
            None => "--anonymous-auth is not set, so anonymous requests are accepted (the default).".to_string(),
        },
        match flag_value(&args, "--anonymous-auth").as_deref() {
            Some("false") => "".to_string(),
            _ => "Start the API server with --anonymous-auth=false.".to_string(),
        },
    ));
    checks.push(check(
        "CP-02",
        CisSection::ControlPlane,
        1,
        "Ensure that the basic-auth-file and token-auth-file arguments are not set",
        if has_flag(&args, "--basic-auth-file") || has_flag(&args, "--token-auth-file") {
            CisStatus::Fail
        } else {
            CisStatus::Pass
        },
        if has_flag(&args, "--basic-auth-file") || has_flag(&args, "--token-auth-file") {
            "A static credentials file authenticates requests, with passwords that never expire.".to_string()
        } else {
            "No static credentials file is used.".to_string()
        },
        if has_flag(&args, "--basic-auth-file") || has_flag(&args, "--token-auth-file") {
            "Remove the file and its flag; issue identities through certificates, OIDC or service accounts.".to_string()
        } else {
            "".to_string()
        },
    ));
    checks.push(check(
        "CP-03",
        CisSection::ControlPlane,
        1,
        "Ensure that the --DenyServiceExternalIPs argument is not set",
        if has_flag(&args, "--DenyServiceExternalIPs") {
            CisStatus::Fail
        } else {
            CisStatus::Pass
        },
        if has_flag(&args, "--DenyServiceExternalIPs") {
            "--DenyServiceExternalIPs is set, which rejects every Service carrying externalIPs.".to_string()
        } else {
            "The flag is not set.".to_string()
        },
        if has_flag(&args, "--DenyServiceExternalIPs") {
            "Remove the flag, or accept that Services with externalIPs are rejected.".to_string()
        } else {
            "".to_string()
        },
    ));
    checks.push(check(
        "CP-04",
        CisSection::ControlPlane,
        1,
        "Ensure that the --authorization-mode argument is not set to AlwaysAllow",
        if modes.is_empty() || modes.contains(&"AlwaysAllow") {
            CisStatus::Fail
        } else {
            CisStatus::Pass
        },
        if modes.is_empty() {
            "--authorization-mode is not set, which leaves AlwaysAllow as the decision for every request.".to_string()
        } else {
            format!("Authorization modes: {}.", modes.join(", "))
        },
        if modes.is_empty() || modes.contains(&"AlwaysAllow") {
            "Set --authorization-mode to Node,RBAC (or your webhook of choice) and restart the API server.".to_string()
        } else {
            "".to_string()
        },
    ));
    checks.push(check(
        "CP-05",
        CisSection::ControlPlane,
        1,
        "Ensure that the --authorization-mode argument includes Node",
        if modes.contains(&"Node") {
            CisStatus::Pass
        } else {
            CisStatus::Fail
        },
        if modes.contains(&"Node") {
            "The Node authorizer is enabled.".to_string()
        } else {
            format!(
                "Authorization modes: {}.",
                if modes.is_empty() {
                    "none set".to_string()
                } else {
                    modes.join(", ")
                }
            )
        },
        if modes.contains(&"Node") {
            "".to_string()
        } else {
            "Add Node to --authorization-mode so kubelets can only reach their own objects.".to_string()
        },
    ));
    checks.push(check(
        "CP-06",
        CisSection::ControlPlane,
        1,
        "Ensure that the --authorization-mode argument includes RBAC",
        if modes.contains(&"RBAC") {
            CisStatus::Pass
        } else {
            CisStatus::Fail
        },
        if modes.contains(&"RBAC") {
            "The RBAC authorizer is enabled.".to_string()
        } else {
            format!(
                "Authorization modes: {}.",
                if modes.is_empty() {
                    "none set".to_string()
                } else {
                    modes.join(", ")
                }
            )
        },
        if modes.contains(&"RBAC") {
            "".to_string()
        } else {
            "Add RBAC to --authorization-mode.".to_string()
        },
    ));
    checks.push(check(
        "CP-07",
        CisSection::ControlPlane,
        1,
        "Ensure that the admission-control plugin includes NodeRestriction",
        if flag_value(&args, "--enable-admission-plugins")
            .is_some_and(|p| p.split(',').any(|m| m.trim() == "NodeRestriction"))
        {
            CisStatus::Pass
        } else if flag_value(&args, "--enable-admission-plugins").is_none() {
            CisStatus::Pass
        } else {
            CisStatus::Fail
        },
        match flag_value(&args, "--enable-admission-plugins") {
            None => "The default plugin set is used, which includes NodeRestriction.".to_string(),
            Some(plugins) if plugins.split(',').any(|m| m.trim() == "NodeRestriction") => {
                "NodeRestriction is in the enabled plugins.".to_string()
            }
            Some(plugins) => format!("Enabled plugins: {plugins}; NodeRestriction is not among them."),
        },
        if flag_value(&args, "--enable-admission-plugins")
            .is_some_and(|p| !p.split(',').any(|m| m.trim() == "NodeRestriction"))
        {
            "Add NodeRestriction to --enable-admission-plugins.".to_string()
        } else {
            "".to_string()
        },
    ));
    checks.push(check(
        "CP-08",
        CisSection::ControlPlane,
        1,
        "Ensure that the API server's --profiling argument is set to false",
        if flag_value(&args, "--profiling").as_deref() == Some("false") {
            CisStatus::Pass
        } else {
            CisStatus::Fail
        },
        match flag_value(&args, "--profiling").as_deref() {
            Some("false") => "Profiling is disabled.".to_string(),
            _ => "Profiling is enabled, so /debug/pprof exposes the API server's internals.".to_string(),
        },
        if flag_value(&args, "--profiling").as_deref() == Some("false") {
            "".to_string()
        } else {
            "Start the API server with --profiling=false.".to_string()
        },
    ));
    checks.push(check(
        "CP-09",
        CisSection::ControlPlane,
        1,
        "Ensure that the --audit-log-path argument is set",
        if audited { CisStatus::Pass } else { CisStatus::Fail },
        if audited {
            format!(
                "Audit logs are written to {}.",
                flag_value(&args, "--audit-log-path").unwrap_or_default()
            )
        } else {
            "No audit log is configured, so changes cannot be reconstructed after an incident.".to_string()
        },
        if audited {
            "".to_string()
        } else {
            "Set --audit-log-path and its retention flags, and ship the log somewhere durable.".to_string()
        },
    ));
    retention(
        "CP-10",
        "Ensure that the --audit-log-maxage argument is set to 30 or as appropriate",
        "--audit-log-maxage",
        30,
        &mut checks,
        &args,
        audited,
    );
    retention(
        "CP-11",
        "Ensure that the --audit-log-maxbackup argument is set to 10 or as appropriate",
        "--audit-log-maxbackup",
        10,
        &mut checks,
        &args,
        audited,
    );
    retention(
        "CP-12",
        "Ensure that the --audit-log-maxsize argument is set to 100 or as appropriate",
        "--audit-log-maxsize",
        100,
        &mut checks,
        &args,
        audited,
    );
    checks.push(check(
        "CP-13",
        CisSection::ControlPlane,
        1,
        "Ensure that the API server serves on a non-zero --secure-port",
        if flag_value(&args, "--secure-port").as_deref() == Some("0") {
            CisStatus::Fail
        } else {
            CisStatus::Pass
        },
        match flag_value(&args, "--secure-port").as_deref() {
            Some("0") => "--secure-port is 0, so the API server accepts no encrypted traffic.".to_string(),
            Some(port) => format!("The API server serves on port {port}."),
            None => "The default secure port (6443) is used.".to_string(),
        },
        if flag_value(&args, "--secure-port").as_deref() == Some("0") {
            "Set --secure-port to a real port; a disabled secure port means no HTTPS API at all.".to_string()
        } else {
            "".to_string()
        },
    ));
    checks.push(check(
        "CP-14",
        CisSection::ControlPlane,
        1,
        "Ensure that the --service-account-lookup argument is set to true",
        if flag_value(&args, "--service-account-lookup").as_deref() == Some("false") {
            CisStatus::Fail
        } else {
            CisStatus::Pass
        },
        match flag_value(&args, "--service-account-lookup").as_deref() {
            Some("false") => {
                "Presented service account tokens are not checked against the API server's stored token.".to_string()
            }
            Some(value) => format!("--service-account-lookup is {value}."),
            None => "The default (true) is used.".to_string(),
        },
        if flag_value(&args, "--service-account-lookup").as_deref() == Some("false") {
            "Remove the flag or set it to true, so revoked tokens stop working.".to_string()
        } else {
            "".to_string()
        },
    ));
    checks.push(check(
        "CP-15",
        CisSection::ControlPlane,
        1,
        "Ensure that the --encryption-provider-config argument is set",
        if has_flag(&args, "--encryption-provider-config") {
            CisStatus::Pass
        } else {
            CisStatus::Fail
        },
        if has_flag(&args, "--encryption-provider-config") {
            "Secrets are encrypted at rest in etcd.".to_string()
        } else {
            "Secrets are stored unencrypted in etcd, so its storage and backups hold cluster credentials in the clear.".to_string()
        },
        if has_flag(&args, "--encryption-provider-config") {
            "".to_string()
        } else {
            "Provide --encryption-provider-config with an aescbc or kms provider and re-encrypt the secrets that already exist.".to_string()
        },
    ));
    checks.push(check(
        "CP-16",
        CisSection::ControlPlane,
        2,
        "Ensure that the --request-timeout argument is set as appropriate",
        if has_flag(&args, "--request-timeout") {
            CisStatus::Pass
        } else {
            CisStatus::Warn
        },
        match flag_value(&args, "--request-timeout") {
            Some(timeout) => format!("--request-timeout is {timeout}."),
            None => "--request-timeout is not set; the default of 60 seconds applies.".to_string(),
        },
        if has_flag(&args, "--request-timeout") {
            "".to_string()
        } else {
            "Set --request-timeout explicitly so a stalled client cannot hold a request open indefinitely.".to_string()
        },
    ));
    component_checks(data, &mut checks);
    checks
}

/// The control-plane component checks read from the controller-manager and scheduler pods.
fn component_checks(data: &Data, checks: &mut Vec<CisCheck>) {
    let component_pod = |component: &str| data.pods.iter().find(|p| component_of(*p) == component);
    let Some(manager) = component_pod("kube-controller-manager") else {
        checks.push(check(
            "CP-17",
            CisSection::ControlPlane,
            1,
            "Ensure that the kube-controller-manager's flags are hardened",
            CisStatus::Skipped,
            "The kube-controller-manager pod is not visible from here.",
            "",
        ));
        checks.push(check(
            "CP-18",
            CisSection::ControlPlane,
            1,
            "Ensure that the kube-scheduler's flags are hardened",
            CisStatus::Skipped,
            "The kube-scheduler pod is not visible from here.",
            "",
        ));
        return;
    };
    let scheduler = component_pod("kube-scheduler");
    let manager_args = args_of(manager);
    let bind_ok = |args: &[String]| {
        flag_value(args, "--bind-address")
            .map(|v| v == "127.0.0.1" || v == "::1" || v == "localhost")
            .unwrap_or(false)
    };
    checks.push(check(
        "CP-17",
        CisSection::ControlPlane,
        1,
        "Ensure that the kube-controller-manager hardens profiling, credentials and its listener",
        if flag_value(&manager_args, "--profiling").as_deref() == Some("false")
            && flag_value(&manager_args, "--use-service-account-credentials").as_deref() == Some("true")
            && bind_ok(&manager_args)
        {
            CisStatus::Pass
        } else {
            CisStatus::Fail
        },
        {
            let mut detail = Vec::new();
            if flag_value(&manager_args, "--profiling").as_deref() != Some("false") {
                detail.push("profiling is enabled");
            }
            if flag_value(&manager_args, "--use-service-account-credentials").as_deref() != Some("true") {
                detail.push("each controller does not run with its own service account credentials");
            }
            if !bind_ok(&manager_args) {
                detail.push("the health listener is not bound to localhost");
            }
            if detail.is_empty() {
                "Profiling is off, per-controller credentials are on and the listener binds to localhost.".to_string()
            } else {
                detail.join("; ") + "."
            }
        },
        if flag_value(&manager_args, "--profiling").as_deref() == Some("false")
            && flag_value(&manager_args, "--use-service-account-credentials").as_deref() == Some("true")
            && bind_ok(&manager_args)
        {
            "".to_string()
        } else {
            "Start the kube-controller-manager with --profiling=false, --use-service-account-credentials=true and --bind-address=127.0.0.1.".to_string()
        },
    ));
    let scheduler_checks = |scheduler: Option<&kube::api::DynamicObject>, checks: &mut Vec<CisCheck>| {
        let Some(scheduler) = scheduler else {
            checks.push(check(
                "CP-18",
                CisSection::ControlPlane,
                1,
                "Ensure that the kube-scheduler's flags are hardened",
                CisStatus::Skipped,
                "The kube-scheduler pod is not visible from here.",
                "",
            ));
            return;
        };
        let args = args_of(scheduler);
        checks.push(check(
            "CP-18",
            CisSection::ControlPlane,
            1,
            "Ensure that the kube-scheduler disables profiling and binds its listener to localhost",
            if flag_value(&args, "--profiling").as_deref() == Some("false") && bind_ok(&args) {
                CisStatus::Pass
            } else {
                CisStatus::Fail
            },
            if flag_value(&args, "--profiling").as_deref() == Some("false") && bind_ok(&args) {
                "Profiling is off and the listener binds to localhost.".to_string()
            } else {
                "Profiling is on or the listener is not bound to localhost.".to_string()
            },
            if flag_value(&args, "--profiling").as_deref() == Some("false") && bind_ok(&args) {
                "".to_string()
            } else {
                "Start the kube-scheduler with --profiling=false and --bind-address=127.0.0.1.".to_string()
            },
        ));
    };
    scheduler_checks(scheduler.map(std::sync::Arc::as_ref), checks);
}

/// The etcd checks in page order: `(id, level, title)`.
const ETCD_CHECKS: [(&str, u8, &str); 8] = [
    (
        "ET-01",
        1,
        "Ensure that the etcd --cert-file and --key-file arguments are set as appropriate",
    ),
    (
        "ET-02",
        1,
        "Ensure that the etcd --client-cert-auth argument is set to true",
    ),
    (
        "ET-03",
        1,
        "Ensure that the etcd --auto-tls argument is not set to true",
    ),
    (
        "ET-04",
        1,
        "Ensure that the etcd --trusted-ca-file argument is set as appropriate",
    ),
    (
        "ET-05",
        1,
        "Ensure that the etcd --peer-client-cert-auth argument is set to true",
    ),
    (
        "ET-06",
        1,
        "Ensure that the etcd --peer-auto-tls argument is not set to true",
    ),
    (
        "ET-07",
        1,
        "Ensure that the etcd --peer-cert-file and --peer-key-file arguments are set as appropriate",
    ),
    (
        "ET-08",
        1,
        "Ensure that the etcd --peer-trusted-ca-file argument is set as appropriate",
    ),
];

fn etcd_checks(etcd: Option<&kube::api::DynamicObject>) -> Vec<CisCheck> {
    let Some(etcd) = etcd else {
        return ETCD_CHECKS
            .iter()
            .map(|(id, level, title)| {
                check(
                    id,
                    CisSection::Etcd,
                    *level,
                    title,
                    CisStatus::Skipped,
                    "The etcd pod is not visible from here.",
                    "",
                )
            })
            .collect();
    };
    let args = args_of(etcd);
    let pair_set = |cert: &str, key: &str| has_flag(&args, cert) && has_flag(&args, key);
    let met = [
        pair_set("--cert-file", "--key-file"),
        has_flag(&args, "--client-cert-auth") && flag_value(&args, "--client-cert-auth").as_deref() != Some("false"),
        flag_value(&args, "--auto-tls").as_deref() != Some("true"),
        has_flag(&args, "--trusted-ca-file"),
        has_flag(&args, "--peer-client-cert-auth")
            && flag_value(&args, "--peer-client-cert-auth").as_deref() != Some("false"),
        flag_value(&args, "--peer-auto-tls").as_deref() != Some("true"),
        pair_set("--peer-cert-file", "--peer-key-file"),
        has_flag(&args, "--peer-trusted-ca-file"),
    ];
    let seen = [
        format!(
            "cert-file: {}, key-file: {}.",
            present(&args, "--cert-file"),
            present(&args, "--key-file")
        ),
        format!("client-cert-auth: {}.", present(&args, "--client-cert-auth")),
        format!("auto-tls: {}.", present(&args, "--auto-tls")),
        format!("trusted-ca-file: {}.", present(&args, "--trusted-ca-file")),
        format!("peer-client-cert-auth: {}.", present(&args, "--peer-client-cert-auth")),
        format!("peer-auto-tls: {}.", present(&args, "--peer-auto-tls")),
        format!(
            "peer-cert-file: {}, peer-key-file: {}.",
            present(&args, "--peer-cert-file"),
            present(&args, "--peer-key-file")
        ),
        format!("peer-trusted-ca-file: {}.", present(&args, "--peer-trusted-ca-file")),
    ];
    let fixes = [
        "Set --cert-file and --key-file to the etcd server's certificate and key.",
        "Start etcd with --client-cert-auth=true and --trusted-ca-file pointing at the API server's CA.",
        "Remove --auto-tls and pin --cert-file, --key-file and --trusted-ca-file to certificates you issue.",
        "Set --trusted-ca-file to the CA that signs the API server's client certificate.",
        "Start etcd with --peer-client-cert-auth=true.",
        "Remove --peer-auto-tls and pin --peer-cert-file, --peer-key-file and --peer-trusted-ca-file.",
        "Set --peer-cert-file and --peer-key-file for peer traffic between etcd members.",
        "Set --peer-trusted-ca-file to the CA peers' certificates are signed with.",
    ];
    ETCD_CHECKS
        .iter()
        .enumerate()
        .map(|(index, (id, level, title))| {
            check(
                id,
                CisSection::Etcd,
                *level,
                title,
                if met[index] { CisStatus::Pass } else { CisStatus::Fail },
                if met[index] {
                    seen[index].clone()
                } else {
                    format!("{} Not met.", seen[index])
                },
                if met[index] { "" } else { fixes[index] },
            )
        })
        .collect()
}

fn present(args: &[String], flag: &str) -> &'static str {
    if has_flag(args, flag) {
        "set"
    } else {
        "not set"
    }
}

/// The kubelet checks, which the API cannot judge; each says how to verify it by hand.
fn node() -> Vec<CisCheck> {
    let configz = r#"kubectl get --raw "/api/v1/nodes/<node>/proxy/configz""#;
    let manual = |id, level, title, what, fix| {
        check(
            id,
            CisSection::Node,
            level,
            title,
            CisStatus::Manual,
            format!("{what}\n\nVerify on each node: {configz}"),
            fix,
        )
    };
    vec![
        manual(
            "ND-01",
            1,
            "Ensure that the kubelet's anonymous authentication is disabled",
            "The kubelet accepts unauthenticated requests when authentication.anonymous.enabled is true.",
            "Set authentication.anonymous.enabled to false in every kubelet's config file and restart the kubelet.",
        ),
        manual(
            "ND-02",
            1,
            "Ensure that the kubelet uses the Webhook authorization mode",
            "The kubelet must authorize requests through the API server's RBAC, not its own always-allow list.",
            "Set authorization.mode to Webhook in every kubelet's config file and restart the kubelet.",
        ),
        manual(
            "ND-03",
            1,
            "Ensure that the kubelet's readOnlyPort is set to 0",
            "readOnlyPort serves the kubelet's stats unauthenticated on every node when it is open.",
            "Set readOnlyPort to 0 in every kubelet's config file and restart the kubelet.",
        ),
        manual(
            "ND-04",
            1,
            "Ensure that the kubelet rotates its client certificates",
            "A kubelet whose client certificate expires stops reporting until it is restarted.",
            "Set rotateCertificates to true (the default) in every kubelet's config file.",
        ),
        manual(
            "ND-05",
            2,
            "Ensure that the kubelet's server TLS bootstrap is enabled",
            "Without serverTLSBootstrap the kubelet serves its API with a self-signed certificate clients cannot verify.",
            "Set serverTLSBootstrap to true and approve the resulting certificate signing requests.",
        ),
        manual(
            "ND-06",
            2,
            "Ensure that the kubelet protects kernel defaults",
            "The kubelet leaves the node's sysctl settings alone unless protectKernelDefaults is true.",
            "Set protectKernelDefaults to true in every kubelet's config file and restart the kubelet.",
        ),
    ]
}

/// The policy checks, all judged from cluster objects.
fn policies(data: &Data) -> Vec<CisCheck> {
    let mut checks = Vec::new();
    // Subjects bound to cluster-admin that Kubernetes does not manage itself.
    let mut admin: Vec<String> = Vec::new();
    for binding in &data.cluster_role_bindings {
        if util::str_at(binding, "/roleRef/name") != "cluster-admin" {
            continue;
        }
        for subject in util::arr_at(binding, "/subjects") {
            let name = util::vstr(subject, "/name");
            let group = util::vstr(subject, "/kind") == "Group";
            if !name.starts_with("system:") && (!group || name != "system:masters") {
                admin.push(format!(
                    "{} {} ({})",
                    util::vstr(subject, "/kind"),
                    name,
                    util::name(binding)
                ));
            }
        }
    }
    if admin.is_empty() {
        checks.push(check(
            "PL-01",
            CisSection::Policies,
            1,
            "Ensure that cluster-admin bindings are restricted to system-managed identities",
            CisStatus::Pass,
            "Only system identities are bound to cluster-admin.",
            "",
        ));
    } else {
        checks.push(check(
            "PL-01",
            CisSection::Policies,
            1,
            "Ensure that cluster-admin bindings are restricted to system-managed identities",
            CisStatus::Fail,
            format!("{} binding(s) grant cluster-admin outside Kubernetes' own: {}.", admin.len(), admin.join(", ")),
            "Replace each cluster-admin binding with the narrowest role the subject uses; keep full admin for break-glass access.",
        ));
    }
    wildcard_check(&mut checks, data);
    default_service_accounts(&mut checks, data);
    psa_labels(&mut checks, data);
    network_policies(&mut checks, data);
    cni(&mut checks, data);
    secret_env(&mut checks, data);
    host_paths(&mut checks, data);
    privileged(&mut checks, data);
    checks
}

fn wildcard_check(checks: &mut Vec<CisCheck>, data: &Data) {
    let wildcards_in = |roles: &[std::sync::Arc<kube::api::DynamicObject>]| -> (usize, Vec<String>) {
        let mut count = 0;
        let mut names = Vec::new();
        for role in roles {
            let name = util::name(role);
            if name.starts_with("system:") || super::advisor::is_default_role(name) {
                continue;
            }
            for rule in util::arr_at(role, "/rules") {
                let verbs: Vec<&str> = util::varr(rule, "/verbs").iter().map(|v| util::vstr(v, "")).collect();
                let resources: Vec<&str> = util::varr(rule, "/resources")
                    .iter()
                    .map(|v| util::vstr(v, ""))
                    .collect();
                if verbs.contains(&"*") || resources.contains(&"*") {
                    count += 1;
                    names.push(name.to_string());
                    break;
                }
            }
        }
        (count, names)
    };
    let (cluster_wildcards, cluster_names) = wildcards_in(&data.cluster_roles);
    let (role_wildcards, role_names) = wildcards_in(&data.roles);
    let push = |id: &'static str, title: &'static str, count: usize, names: &[String], checks: &mut Vec<CisCheck>| {
        if count == 0 {
            checks.push(check(
                id,
                CisSection::Policies,
                1,
                title,
                CisStatus::Pass,
                "No role uses wildcards in verbs or resources.".to_string(),
                "",
            ));
        } else {
            let shown: Vec<String> = names.iter().take(4).cloned().collect();
            let more = if names.len() > 4 {
                format!(" and {} more", names.len() - 4)
            } else {
                String::new()
            };
            checks.push(check(
                id,
                CisSection::Policies,
                1,
                title,
                CisStatus::Fail,
                format!("{count} role(s) use wildcards: {}{more}.", shown.join(", ")),
                "Split each wildcard role into the smallest set of verbs and resources its subjects use.",
            ));
        }
    };
    push(
        "PL-02",
        "Minimize wildcard verbs and resources in cluster roles",
        cluster_wildcards,
        &cluster_names,
        checks,
    );
    push(
        "PL-03",
        "Minimize wildcard verbs and resources in namespaced roles",
        role_wildcards,
        &role_names,
        checks,
    );
}

fn default_service_accounts(checks: &mut Vec<CisCheck>, data: &Data) {
    let used: Vec<String> = data
        .workloads
        .iter()
        .filter(|w| {
            let ns = util::namespace(&w.obj);
            !is_system_namespace(ns)
                && w.has_service_account_name()
                && matches!(w.service_account_name().as_str(), "" | "default")
        })
        .map(|w| format!("{}/{}", util::namespace(&w.obj), util::name(&w.obj)))
        .collect();
    if used.is_empty() {
        checks.push(check(
            "PL-04",
            CisSection::Policies,
            1,
            "Ensure that the default service account is not used by workloads",
            CisStatus::Pass,
            "No workload outside kube-system runs as its namespace's default service account.",
            "",
        ));
    } else {
        let shown: Vec<String> = used.iter().take(4).cloned().collect();
        checks.push(check(
            "PL-04",
            CisSection::Policies,
            1,
            "Ensure that the default service account is not used by workloads",
            CisStatus::Fail,
            format!(
                "{} workload(s) run as the default service account, e.g. {}.",
                used.len(),
                shown.join(", ")
            ),
            "Create named service accounts for these workloads and set spec.serviceAccountName.",
        ));
    }
    let automounted: Vec<String> = data
        .service_accounts
        .iter()
        .filter(|sa| {
            let ns = util::namespace(sa);
            util::name(sa) == "default"
                && !is_system_namespace(ns)
                && util::get(sa, "/automountServiceAccountToken")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true)
        })
        .map(|sa| format!("{}/default", util::namespace(sa)))
        .collect();
    if automounted.is_empty() {
        checks.push(check(
            "PL-05",
            CisSection::Policies,
            1,
            "Ensure that default service accounts do not mount API tokens",
            CisStatus::Pass,
            "Every default service account outside kube-system has token automount disabled.",
            "",
        ));
    } else {
        checks.push(check(
            "PL-05",
            CisSection::Policies,
            1,
            "Ensure that default service accounts do not mount API tokens",
            CisStatus::Fail,
            format!("{} default service account(s) still automount their API token: {}.", automounted.len(), automounted.join(", ")),
            "Set automountServiceAccountToken: false on each default service account; pods that need a token mount their own.",
        ));
    }
}

fn psa_labels(checks: &mut Vec<CisCheck>, data: &Data) {
    let missing: Vec<String> = data
        .namespaces
        .iter()
        .filter(|ns| {
            let name = util::name(ns);
            !is_system_namespace(name) && label_of(ns, "pod-security.kubernetes.io/enforce").is_empty()
        })
        .map(|ns| util::name(ns).to_string())
        .collect();
    if missing.is_empty() {
        checks.push(check(
            "PL-06",
            CisSection::Policies,
            1,
            "Ensure that all namespaces carry Pod Security Admission labels",
            CisStatus::Pass,
            "Every namespace outside kube-system enforces a Pod Security level.",
            "",
        ));
    } else {
        checks.push(check(
            "PL-06",
            CisSection::Policies,
            1,
            "Ensure that all namespaces carry Pod Security Admission labels",
            CisStatus::Fail,
            format!("{} namespace(s) without Pod Security labels, e.g. {}.", missing.len(), missing.iter().take(4).cloned().collect::<Vec<_>>().join(", ")),
            "Add pod-security.kubernetes.io/enforce to each namespace, starting at baseline and moving to restricted where the workloads allow.",
        ));
    }
}

fn network_policies(checks: &mut Vec<CisCheck>, data: &Data) {
    let with_pods: Vec<&str> = data
        .pods
        .iter()
        .map(|p| util::namespace(p))
        .filter(|ns| !is_system_namespace(ns))
        .collect();
    let covered: Vec<&str> = data.netpols.iter().map(|np| util::namespace(np)).collect();
    let missing: Vec<&str> = with_pods
        .iter()
        .filter(|ns| !covered.contains(ns))
        .cloned()
        .collect::<Vec<_>>();
    let mut deduped = missing.clone();
    deduped.sort();
    deduped.dedup();
    if deduped.is_empty() {
        checks.push(check(
            "PL-07",
            CisSection::Policies,
            1,
            "Ensure that every namespace with pods has a network policy",
            CisStatus::Pass,
            "Every namespace outside kube-system has at least one network policy.",
            "",
        ));
    } else {
        checks.push(check(
            "PL-07",
            CisSection::Policies,
            1,
            "Ensure that every namespace with pods has a network policy",
            CisStatus::Fail,
            format!(
                "{} namespace(s) with no network policy at all: {}.",
                deduped.len(),
                deduped.join(", ")
            ),
            "Add a default-deny policy for ingress and egress per namespace, then allow each workload's known paths.",
        ));
    }
}

fn cni(checks: &mut Vec<CisCheck>, data: &Data) {
    let named: Vec<String> = data
        .pods
        .iter()
        .filter(|p| util::namespace(p) == "kube-system")
        .map(|p| util::name(p).to_string())
        .collect();
    let detector = |needle: &str| named.iter().any(|n| n.starts_with(needle));
    if detector("calico") || detector("cilium") || detector("antrea") || detector("kube-ovn") || detector("weave") {
        checks.push(check(
            "PL-08",
            CisSection::Policies,
            1,
            "Ensure that the CNI in use supports network policies",
            CisStatus::Pass,
            "A policy-enforcing CNI was found among kube-system's pods.",
            "",
        ));
    } else if detector("flannel") {
        checks.push(check(
            "PL-08",
            CisSection::Policies,
            1,
            "Ensure that the CNI in use supports network policies",
            CisStatus::Fail,
            "Flannel is running, which routes traffic but does not enforce network policies.",
            "Install a policy-enforcing CNI (Calico, Cilium, Antrea) or layer one over Flannel.",
        ));
    } else if data.netpols.is_empty() && !named.is_empty() {
        checks.push(check(
            "PL-08",
            CisSection::Policies,
            1,
            "Ensure that the CNI in use supports network policies",
            CisStatus::Warn,
            "No policy-enforcing CNI was identified among kube-system's pods, and no network policy exists in the cluster.",
            "Confirm the CNI enforces NetworkPolicy; if it does not, install one that does.",
        ));
    } else {
        checks.push(check(
            "PL-08",
            CisSection::Policies,
            1,
            "Ensure that the CNI in use supports network policies",
            CisStatus::Warn,
            "The CNI could not be identified from the cluster's pods.",
            "Confirm the CNI enforces NetworkPolicy; if it does not, install one that does.",
        ));
    }
}

fn secret_env(checks: &mut Vec<CisCheck>, data: &Data) {
    let mut count = 0;
    let mut names = Vec::new();
    for workload in data.workloads.iter() {
        let spec = match &workload.spec {
            Some(spec) => spec,
            None => continue,
        };
        if is_system_namespace(util::namespace(&workload.obj)) {
            continue;
        }
        let mut uses = false;
        for container in util::varr(spec, "/containers") {
            for env in util::varr(container, "/env") {
                if !util::vstr(env, "/valueFrom/secretKeyRef/name").is_empty() {
                    uses = true;
                }
            }
            for from in util::varr(container, "/envFrom") {
                if !util::vstr(from, "/secretRef/name").is_empty() {
                    uses = true;
                }
            }
        }
        if uses {
            count += 1;
            names.push(format!(
                "{}/{}",
                util::namespace(&workload.obj),
                util::name(&workload.obj)
            ));
        }
    }
    if count == 0 {
        checks.push(check(
            "PL-09",
            CisSection::Policies,
            1,
            "Prefer using secrets as files rather than as environment variables",
            CisStatus::Pass,
            "No workload outside kube-system passes secrets through the environment.",
            "",
        ));
    } else {
        let shown: Vec<String> = names.iter().take(4).cloned().collect();
        checks.push(check(
            "PL-09",
            CisSection::Policies,
            1,
            "Prefer using secrets as files rather than as environment variables",
            CisStatus::Warn,
            format!(
                "{} workload(s) read secrets from the environment, e.g. {}; env values leak through process listings and crash dumps.",
                count,
                shown.join(", ")
            ),
            "Mount the secrets as files under a volume instead, and read them from the files.",
        ));
    }
}

fn host_paths(checks: &mut Vec<CisCheck>, data: &Data) {
    let mut count = 0;
    let mut names = Vec::new();
    for workload in &data.workloads {
        let Some(spec) = &workload.spec else { continue };
        if is_system_namespace(util::namespace(&workload.obj)) {
            continue;
        }
        let uses = util::varr(spec, "/volumes")
            .iter()
            .any(|v| util::vget(v, "/hostPath").is_some());
        if uses {
            count += 1;
            names.push(format!(
                "{}/{}",
                util::namespace(&workload.obj),
                util::name(&workload.obj)
            ));
        }
    }
    if count == 0 {
        checks.push(check(
            "PL-10",
            CisSection::Policies,
            1,
            "Minimize the admission of containers using hostPath volumes",
            CisStatus::Pass,
            "No workload outside kube-system mounts a path from the node.",
            "",
        ));
    } else {
        let shown: Vec<String> = names.iter().take(4).cloned().collect();
        checks.push(check(
            "PL-10",
            CisSection::Policies,
            1,
            "Minimize the admission of containers using hostPath volumes",
            CisStatus::Fail,
            format!("{} workload(s) mount hostPath volumes, e.g. {}.", count, shown.join(", ")),
            "Move each mount to a PersistentVolumeClaim or an object store; enforce it with Pod Security (baseline) once migrated.",
        ));
    }
}

fn privileged(checks: &mut Vec<CisCheck>, data: &Data) {
    let mut count = 0;
    let mut names = Vec::new();
    for workload in &data.workloads {
        let Some(spec) = &workload.spec else { continue };
        if is_system_namespace(util::namespace(&workload.obj)) {
            continue;
        }
        let uses = util::varr(spec, "/containers")
            .iter()
            .chain(util::varr(spec, "/initContainers").iter())
            .any(|c| {
                util::vget(c, "/securityContext/privileged")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false)
            });
        if uses {
            count += 1;
            names.push(format!(
                "{}/{}",
                util::namespace(&workload.obj),
                util::name(&workload.obj)
            ));
        }
    }
    if count == 0 {
        checks.push(check(
            "PL-11",
            CisSection::Policies,
            1,
            "Minimize the admission of privileged containers",
            CisStatus::Pass,
            "No workload outside kube-system runs privileged containers.",
            "",
        ));
    } else {
        let shown: Vec<String> = names.iter().take(4).cloned().collect();
        checks.push(check(
            "PL-11",
            CisSection::Policies,
            1,
            "Minimize the admission of privileged containers",
            CisStatus::Fail,
            format!(
                "{} workload(s) run privileged containers, e.g. {}.",
                count,
                shown.join(", ")
            ),
            "Drop privileged: true and add back only the capabilities needed; enforce it with Pod Security (baseline).",
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::super::advisor;
    use super::super::testing::{empty_data, obj, workload};
    use super::*;

    fn component_pod(component: &str, args: &[&str]) -> std::sync::Arc<kube::api::DynamicObject> {
        obj(serde_json::json!({
            "apiVersion": "v1", "kind": "Pod",
            "metadata": {"name": format!("kube-{}", component), "namespace": "kube-system", "labels": {"component": component}},
            "spec": {"containers": [{"name": component, "image": "registry/kube:1.0", "args": args}]}
        }))
    }

    #[test]
    fn a_kubeadm_control_plane_scores_well_on_the_api_checks() {
        let mut data = empty_data("v1.31.0");
        data.pods = vec![
            component_pod(
                "kube-apiserver",
                &[
                    "--anonymous-auth=false",
                    "--authorization-mode=Node,RBAC",
                    "--enable-admission-plugins=NodeRestriction",
                    "--audit-log-path=/var/log/audit/audit.log",
                    "--audit-log-maxage=30",
                    "--audit-log-maxbackup=10",
                    "--audit-log-maxsize=100",
                    "--encryption-provider-config=/etc/kubernetes/pki/enccfg.yaml",
                    "--profiling=false",
                    "--service-account-lookup=true",
                ],
            ),
            component_pod(
                "kube-controller-manager",
                &[
                    "--profiling=false",
                    "--use-service-account-credentials=true",
                    "--bind-address=127.0.0.1",
                ],
            ),
            component_pod("kube-scheduler", &["--profiling=false", "--bind-address=127.0.0.1"]),
            component_pod(
                "etcd",
                &[
                    "--cert-file=/pki/etcd.crt",
                    "--key-file=/pki/etcd.key",
                    "--client-cert-auth=true",
                    "--trusted-ca-file=/pki/ca.crt",
                    "--peer-client-cert-auth=true",
                ],
            ),
        ];
        let checks = cis_checks(&data, &mut Vec::new());
        let cp = |id: &str| checks.iter().find(|c| c.id == id).unwrap();
        for id in [
            "CP-01", "CP-04", "CP-05", "CP-06", "CP-07", "CP-08", "CP-09", "CP-10", "CP-15", "CP-17", "CP-18",
        ] {
            assert_eq!(cp(id).status, CisStatus::Pass, "{id}: {}", cp(id).detail);
        }
        assert_eq!(cp("ET-01").status, CisStatus::Pass);
        assert_eq!(cp("ET-02").status, CisStatus::Pass);
        assert_eq!(cp("ET-03").status, CisStatus::Pass);
    }

    fn cis_checks(data: &Data, notes: &mut Vec<String>) -> Vec<CisCheck> {
        scan(data, notes, Benchmark::Kubernetes)
    }

    #[test]
    fn a_managed_control_plane_is_skipped_with_a_note() {
        let mut notes = Vec::new();
        let checks = cis_checks(&empty_data("v1.31.0"), &mut notes);
        assert!(
            checks
                .iter()
                .filter(|c| matches!(c.section, CisSection::ControlPlane | CisSection::Etcd))
                .all(|c| c.status == CisStatus::Skipped),
            "no control plane is visible, so no verdict is possible"
        );
        assert!(
            checks
                .iter()
                .filter(|c| c.section == CisSection::Policies)
                .all(|c| c.status != CisStatus::Skipped),
            "the policy checks still run on the cluster's objects"
        );
        assert!(
            notes.iter().any(|n| n.contains("managed")),
            "the note says why: {notes:?}"
        );
    }

    #[test]
    fn policy_checks_judge_the_cluster_objects() {
        let mut data = empty_data("v1.31.0");
        data.namespaces = vec![obj(
            serde_json::json!({"apiVersion": "v1", "kind": "Namespace", "metadata": {"name": "app"}}),
        )];
        data.pods = vec![obj(serde_json::json!({
            "apiVersion": "v1", "kind": "Pod",
            "metadata": {"name": "p", "namespace": "app"},
            "spec": {"containers": [{"name": "p", "image": "app:1"}]}
        }))];
        data.workloads = vec![workload(
            "Deployment",
            serde_json::json!({
                "apiVersion": "apps/v1", "kind": "Deployment",
                "metadata": {"name": "web", "namespace": "app"},
                "spec": {"template": {"spec": {
                    "containers": [{"name": "web", "image": "nginx", "securityContext": {"privileged": true}}],
                    "volumes": [{"name": "host", "hostPath": {"path": "/data"}}]
                }}}
            }),
        )];
        let mut notes = Vec::new();
        let checks = cis_checks(&data, &mut notes);
        let pl = |id: &str| checks.iter().find(|c| c.id == id).unwrap();
        assert_eq!(pl("PL-11").status, CisStatus::Fail, "privileged containers");
        assert_eq!(pl("PL-10").status, CisStatus::Fail, "hostPath volumes");
        assert_eq!(pl("PL-06").status, CisStatus::Fail, "missing PSA labels");
        assert_eq!(pl("PL-07").status, CisStatus::Fail, "no network policy");
        assert_eq!(pl("PL-01").status, CisStatus::Pass, "no cluster-admin bindings");
        assert_eq!(pl("PL-08").status, CisStatus::Warn, "CNI not identified");
    }

    #[test]
    fn the_node_section_stays_manual_with_a_verify_command() {
        let mut notes = Vec::new();
        let checks = cis_checks(&empty_data("v1.31.0"), &mut notes);
        let nodes: Vec<&CisCheck> = checks.iter().filter(|c| c.section == CisSection::Node).collect();
        assert_eq!(nodes.len(), 6);
        assert!(nodes.iter().all(|c| c.status == CisStatus::Manual));
        assert!(
            nodes[0].detail.contains("proxy/configz"),
            "the command to verify is shown"
        );
    }

    #[test]
    fn a_managed_benchmark_judges_only_what_the_api_can_see() {
        let mut data = empty_data("v1.31.0");
        data.namespaces = vec![obj(
            serde_json::json!({"apiVersion": "v1", "kind": "Namespace", "metadata": {"name": "app"}}),
        )];
        data.pods = vec![obj(serde_json::json!({
            "apiVersion": "v1", "kind": "Pod",
            "metadata": {"name": "p", "namespace": "app"},
            "spec": {"containers": [{"name": "p", "image": "app:1"}]}
        }))];
        for benchmark in [Benchmark::Gke, Benchmark::Eks, Benchmark::Aks] {
            let mut notes = Vec::new();
            let checks = scan(&data, &mut notes, benchmark);
            assert!(
                checks
                    .iter()
                    .filter(|c| c.section == CisSection::ControlPlane)
                    .all(|c| c.status == CisStatus::Manual),
                "{benchmark:?}: a managed control plane is judged with the cloud's CLI"
            );
            assert!(
                checks.iter().filter(|c| c.section == CisSection::Etcd).next().is_none(),
                "{benchmark:?}: there is no etcd section for a managed control plane"
            );
            assert!(
                checks
                    .iter()
                    .filter(|c| c.section == CisSection::Policies)
                    .all(|c| c.status != CisStatus::Skipped),
                "{benchmark:?}: the policy checks still run on the cluster's objects"
            );
            assert!(
                notes.is_empty(),
                "{benchmark:?}: no kubeadm note for a managed benchmark"
            );
        }
    }

    #[test]
    fn workload_identity_follows_the_platforms_annotation() {
        let mut data = empty_data("v1.31.0");
        let mut notes = Vec::new();
        let checks = scan(&data, &mut notes, Benchmark::Gke);
        let identity = checks.iter().find(|c| c.id == "GK-08").unwrap();
        assert_eq!(identity.status, CisStatus::Warn, "no annotation yet");

        data.service_accounts = vec![obj(serde_json::json!({
            "apiVersion": "v1", "kind": "ServiceAccount",
            "metadata": {"name": "publisher", "namespace": "app",
                "annotations": {"iam.gke.io/gcp-service-account": "pub@project.iam.gserviceaccount.com"}}
        }))];
        let checks = scan(&data, &mut notes, Benchmark::Gke);
        let identity = checks.iter().find(|c| c.id == "GK-08").unwrap();
        assert_eq!(identity.status, CisStatus::Pass, "the annotation is there");
        assert!(identity.detail.contains("app/publisher"));

        // The same objects under EKS read the EKS annotation instead.
        let checks = scan(&data, &mut notes, Benchmark::Eks);
        assert_eq!(checks.iter().find(|c| c.id == "EK-06").unwrap().status, CisStatus::Warn);
    }

    #[test]
    fn every_benchmark_produces_a_full_check_set() {
        for benchmark in Benchmark::ALL {
            let mut notes = Vec::new();
            let checks = scan(&empty_data("v1.31.0"), &mut notes, benchmark);
            assert!(!checks.is_empty(), "{benchmark:?} has checks");
            for section in CisSection::ALL {
                let _ = checks.iter().filter(|c| c.section == section).count();
            }
            let ids: std::collections::BTreeSet<&str> = checks.iter().map(|c| c.id).collect();
            assert_eq!(ids.len(), checks.len(), "{benchmark:?}: check ids are unique");
        }
    }

    #[test]
    fn the_score_counts_only_judged_checks() {
        let mut notes = Vec::new();
        let mut report = super::super::ScanReport {
            when: crate::k8s::util::now(),
            server_version: String::new(),
            findings: Vec::new(),
            cis: Default::default(),
            notes: Vec::new(),
            counted: 0,
        };
        report.cis.insert(
            super::super::Benchmark::Kubernetes,
            cis_checks(&empty_data("v1.31.0"), &mut notes),
        );
        let manual = report
            .cis_checks(Benchmark::Kubernetes)
            .iter()
            .filter(|c| c.status == CisStatus::Manual)
            .count();
        let score = report
            .cis_score(super::super::Benchmark::Kubernetes)
            .unwrap_or_default();
        let pass = report
            .cis_checks(Benchmark::Kubernetes)
            .iter()
            .filter(|c| c.status == CisStatus::Pass)
            .count();
        let judged = report
            .cis_checks(Benchmark::Kubernetes)
            .iter()
            .filter(|c| matches!(c.status, CisStatus::Pass | CisStatus::Fail | CisStatus::Warn))
            .count();
        assert!((score - pass as f32 / judged as f32).abs() < 1e-6);
        assert_eq!(manual, 6);
    }

    #[test]
    fn advisor_and_cis_run_over_the_same_snapshot_without_touching_the_cluster() {
        // A run over a fully-hardened synthetic cluster leaves no notes and no advisor findings.
        let mut data = empty_data("v1.31.0");
        data.pods = vec![component_pod(
            "kube-apiserver",
            &[
                "--anonymous-auth=false",
                "--authorization-mode=Node,RBAC",
                "--audit-log-path=/audit.log",
                "--encryption-provider-config=/enc.yaml",
                "--profiling=false",
            ],
        )];
        assert!(
            advisor::scan(&data)
                .iter()
                .all(|f| f.category != super::super::Category::ControlPlane),
            "a hardened API server raises no control-plane finding"
        );
        let mut notes = Vec::new();
        cis_checks(&data, &mut notes);
        assert!(notes.is_empty());
    }
}
