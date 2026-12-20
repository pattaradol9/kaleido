//! Istio upgrades: how a mesh is installed, and the ordered steps that move it to another version.
//!
//! Everything here is plain data and pure functions, so the plans can be tested without a cluster.
//! The steps follow <https://istio.io/latest/docs/setup/upgrade/>: in-place, and canary with
//! revisions and revision tags. The UI shows each step's [`Action::command`] and runs the step.

use std::collections::BTreeMap;
use std::sync::Arc;

use anyhow::{Context as _, Result, bail};
use kube::api::{DynamicObject, ListParams};
use semver::Version;
use serde::{Deserialize, Serialize};
use tokio::process::Command;

use super::conn::{Connection, kind_key};
use super::helm::{Helm, Release, split_chart};
use super::ops;
use super::util;
use crate::catalog::ClusterEntry;

/// The Helm repository the Istio docs install the charts from.
/// Not `istio`, which people often already have pointing at the older chart bucket that stopped at 1.30.
pub const REPO_NAME: &str = "istio-release";
pub const REPO_URL: &str = "https://blob.istio.io/istio-release/charts";
pub const SYSTEM_NAMESPACE: &str = "istio-system";

pub const REVISION_LABEL: &str = "istio.io/rev";
pub const INJECTION_LABEL: &str = "istio-injection";
pub const TAG_LABEL: &str = "istio.io/tag";

/// The revision name of a control plane that was installed without one.
pub const DEFAULT_REVISION: &str = "default";

/// The `revision` value the Istio charts take for a control plane: none for one installed without a
/// revision, whose service is `istiod`, not `istiod-default`.
pub fn chart_revision(revision: &str) -> &str {
    if revision == DEFAULT_REVISION { "" } else { revision }
}

/// What the install config file is called in a displayed command.
pub const INSTALL_CONFIG: &str = "<install config>";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Strategy {
    /// Replace the running control plane with the new version.
    InPlace,
    /// Run the new version next to the old one and move namespaces over.
    Canary,
}

impl Strategy {
    pub fn label(self) -> &'static str {
        match self {
            Strategy::InPlace => "In-place",
            Strategy::Canary => "Canary",
        }
    }
}

/// The program that installed the mesh, and so the one that upgrades it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Driver {
    Helm,
    Istioctl,
}

impl Driver {
    pub fn label(self) -> &'static str {
        match self {
            Driver::Helm => "Helm",
            Driver::Istioctl => "istioctl",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Tool {
    Helm,
    Istioctl,
}

impl Tool {
    fn program(self) -> &'static str {
        match self {
            Tool::Helm => "helm",
            Tool::Istioctl => "istioctl",
        }
    }
}

/// A Helm release of one of the Istio charts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseRef {
    pub name: String,
    pub namespace: String,
}

/// An `istiod` Deployment: one control plane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlPlane {
    pub revision: String,
    pub namespace: String,
    /// From the image tag of the `discovery` container; empty when it can't be read.
    pub version: String,
    pub ready: i64,
    pub replicas: i64,
    /// The Helm release that owns the Deployment, when Helm installed it.
    pub release: Option<ReleaseRef>,
}

/// What a namespace asks for through its labels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Binding {
    /// No injection, or injection switched off.
    None,
    /// `istio-injection=enabled`: the default revision injects.
    Default,
    /// `istio.io/rev=<revision or tag>`.
    Revision(String),
}

impl Binding {
    pub fn label(&self) -> String {
        match self {
            Binding::None => "—".into(),
            Binding::Default => format!("{INJECTION_LABEL}=enabled"),
            Binding::Revision(r) => format!("{REVISION_LABEL}={r}"),
        }
    }
}

/// Reads a namespace's labels. As the docs say, `istio-injection` wins over `istio.io/rev`.
pub fn binding(labels: &BTreeMap<String, String>) -> Binding {
    match labels.get(INJECTION_LABEL).map(String::as_str) {
        Some("enabled") => Binding::Default,
        Some("disabled") => Binding::None,
        _ => match labels.get(REVISION_LABEL) {
            Some(rev) if !rev.is_empty() => Binding::Revision(rev.clone()),
            _ => Binding::None,
        },
    }
}

/// The revision a binding ends up with: a tag is followed to its revision, and `istio-injection`
/// goes to whatever the `default` tag points at.
pub fn resolve_revision(binding: &Binding, tags: &BTreeMap<String, String>) -> Option<String> {
    match binding {
        Binding::None => None,
        Binding::Default => Some(tags.get("default").cloned().unwrap_or_else(|| DEFAULT_REVISION.into())),
        Binding::Revision(name) => Some(tags.get(name).cloned().unwrap_or_else(|| name.clone())),
    }
}

/// The revision an object is labelled with; installs without one are `default`.
pub fn revision_of(labels: &BTreeMap<String, String>) -> String {
    labels
        .get(REVISION_LABEL)
        .filter(|r| !r.is_empty())
        .cloned()
        .unwrap_or_else(|| DEFAULT_REVISION.into())
}

/// The version in an image reference: `docker.io/istio/pilot:1.24.0-distroless` is `1.24.0`.
pub fn image_version(image: &str) -> Option<String> {
    // A digest pins the image without saying its version; a tag in front of it still does.
    let image = image.split_once('@').map_or(image, |(name, _)| name);
    // A registry port (`host:5000/img`) is not a tag.
    let tag = image.rsplit_once(':').map(|(_, t)| t).filter(|t| !t.contains('/'))?;
    let tag = tag
        .strip_suffix("-distroless")
        .or_else(|| tag.strip_suffix("-debug"))
        .unwrap_or(tag);
    parse_version(tag).map(|_| tag.to_string())
}

/// `1.24`, `v1.24.3` and `1.24.0-rc.1` all parse; only the numbers matter for comparing.
pub fn parse_version(text: &str) -> Option<Version> {
    let text = text.trim().trim_start_matches('v');
    let core = text.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next().map_or(Some(0), |p| p.parse().ok())?;
    Some(Version::new(major, minor, patch))
}

/// `1.31.3` as a revision name: revisions are DNS labels, so no dots.
pub fn revision_name(version: &str) -> String {
    version
        .trim()
        .trim_start_matches('v')
        .split(['-', '+'])
        .next()
        .unwrap_or_default()
        .replace('.', "-")
}

/// Whether `name` can be a revision or tag: a lowercase DNS label.
pub fn valid_revision(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 63
        && !name.starts_with('-')
        && !name.ends_with('-')
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Severity {
    /// Something to input before there is a plan; not an error yet.
    Pending,
    Warning,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Issue {
    pub severity: Severity,
    pub message: String,
}

fn pending(message: impl Into<String>) -> Issue {
    Issue {
        severity: Severity::Pending,
        message: message.into(),
    }
}

fn warn(message: impl Into<String>) -> Issue {
    Issue {
        severity: Severity::Warning,
        message: message.into(),
    }
}

fn error(message: impl Into<String>) -> Issue {
    Issue {
        severity: Severity::Error,
        message: message.into(),
    }
}

/// Whether moving from `current` to `target` is a step the docs support for this strategy.
pub fn check_skew(current: &str, target: &str, strategy: Strategy) -> Vec<Issue> {
    let (Some(from), Some(to)) = (parse_version(current), parse_version(target)) else {
        return vec![warn(
            "Could not compare the versions, so the supported upgrade path is not checked",
        )];
    };
    if from == to {
        return vec![warn(format!("Istio {current} is already running"))];
    }
    if from.major != to.major {
        return vec![warn("Upgrading across major versions is not covered by the Istio docs")];
    }
    let distance = from.minor.abs_diff(to.minor);
    match strategy {
        Strategy::InPlace if distance > 1 => vec![error(format!(
            "In-place upgrades move one minor version at a time ({current} to {target} is {distance}). Use a canary upgrade, or go through the versions in between."
        ))],
        Strategy::Canary if distance > 2 => vec![warn(format!(
            "Upgrading across more than two minor versions ({current} to {target}) is not officially tested or recommended"
        ))],
        _ => Vec::new(),
    }
}

/// Problems with the current install that matter for the chosen strategy.
pub fn check_install(strategy: Strategy, planes: &[ControlPlane]) -> Vec<Issue> {
    let mut issues = Vec::new();
    if planes.is_empty() {
        issues.push(error("No istiod found in the cluster"));
        return issues;
    }
    if strategy == Strategy::InPlace {
        if planes.iter().all(|p| p.revision != DEFAULT_REVISION) {
            issues.push(error(
                "Every control plane has a revision. In-place upgrades only work for an install without one; use a canary upgrade.",
            ));
        }
        if let Some(p) = planes.iter().find(|p| p.replicas < 2) {
            issues.push(warn(format!(
                "istiod ({}) runs {} replica{}. The docs ask for at least two and a PodDisruptionBudget, or traffic can be interrupted.",
                p.revision,
                p.replicas,
                if p.replicas == 1 { "" } else { "s" }
            )));
        }
    }
    issues
}

/// What the wizard knows when it builds the steps.
#[derive(Debug, Clone)]
pub struct PlanInput {
    pub strategy: Strategy,
    pub driver: Driver,
    /// The version to move to, such as `1.31.3`.
    pub target_version: String,
    /// The new control plane's revision (canary only).
    pub revision: String,
    /// The revision being replaced and later removed (canary only); `None` keeps the old one.
    pub old_revision: Option<String>,
    /// A revision tag the namespaces are bound to, or empty to label them with the revision.
    pub tag: String,
    /// Namespaces to restart so their sidecars come from the new revision.
    pub namespaces: Vec<String>,
    /// Namespaces labelled with a revision of their own, which are relabelled; namespaces that follow
    /// a tag need no label change.
    pub relabel: Vec<String>,
    /// Existing tags to move to the new revision, so the namespaces on them follow.
    pub move_tags: Vec<String>,
    /// The IstioOperator that `istioctl` installs with: the mesh's own settings, kept across the upgrade.
    pub overlay: String,
    /// Helm releases, when `driver` is [`Driver::Helm`].
    pub base: Option<ReleaseRef>,
    pub istiod: Option<ReleaseRef>,
    pub gateways: Vec<ReleaseRef>,
    /// The old control plane's release to remove after the move (canary only).
    pub old_istiod: Option<ReleaseRef>,
    /// `-f file` / `--set k=v` the mesh was installed with, which `istioctl` needs again.
    pub istioctl_args: Vec<String>,
    /// Also make the new revision the default.
    pub make_default: bool,
    /// Whether the sidecars get their network rules from istio-cni instead of an init container
    /// with NET_ADMIN, which clusters such as GKE don't allow.
    pub cni: bool,
    /// The istio-cni Helm release, when Helm installed it.
    pub cni_release: Option<ReleaseRef>,
}

impl Default for PlanInput {
    fn default() -> Self {
        Self {
            strategy: Strategy::InPlace,
            driver: Driver::Helm,
            target_version: String::new(),
            revision: String::new(),
            old_revision: None,
            tag: String::new(),
            namespaces: Vec::new(),
            relabel: Vec::new(),
            move_tags: Vec::new(),
            overlay: String::new(),
            base: None,
            istiod: None,
            gateways: Vec::new(),
            old_istiod: None,
            istioctl_args: Vec::new(),
            make_default: false,
            cni: false,
            cni_release: None,
        }
    }
}

fn default_system_namespace() -> String {
    SYSTEM_NAMESPACE.into()
}

/// What one step does when it runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Action {
    /// Runs the program with these arguments as they are.
    Cli(Tool, Vec<String>),
    /// `helm upgrade` of an existing release to the target chart version, with its current values.
    HelmUpgrade {
        release: ReleaseRef,
        chart: String,
        version: String,
        set: Vec<String>,
        /// Values inspected on the Review page; older histories read them at execution time.
        #[serde(default)]
        values: Option<String>,
    },
    /// `helm install` of a new release, starting from the values of `values_from`.
    HelmInstall {
        release: ReleaseRef,
        chart: String,
        version: String,
        set: Vec<String>,
        values_from: Option<ReleaseRef>,
        #[serde(default)]
        values: Option<String>,
    },
    /// `istioctl install` or `istioctl upgrade` with the mesh's own IstioOperator (`overlay`) as `-f`.
    IstioctlApply {
        verb: String,
        args: Vec<String>,
        overlay: String,
    },
    /// Creates or moves a revision tag (Helm renders the webhook, Kaleido applies it).
    HelmTag {
        tag: String,
        revision: String,
        version: String,
        #[serde(default = "default_system_namespace")]
        namespace: String,
    },
    /// Points namespaces at a revision or tag and drops `istio-injection`.
    Relabel { namespaces: Vec<String>, target: String },
    /// `kubectl rollout restart` of every workload in the namespaces, so sidecars are injected anew.
    Restart { namespaces: Vec<String> },
    /// Waits for healthy rollouts and proxies on the target version.
    Verify { namespaces: Vec<String> },
}

impl Action {
    /// The command line a person would type for this step, as the docs show it.
    pub fn command(&self) -> String {
        self.command_limited(Some(3))
    }

    /// Every line of the command, for copying.
    pub fn full_command(&self) -> String {
        self.command_limited(None)
    }

    /// The command, with at most `limit` namespaces spelled out when it repeats per namespace.
    fn command_limited(&self, limit: Option<usize>) -> String {
        match self {
            Action::Cli(tool, args) => shell_line(tool.program(), args),
            Action::HelmUpgrade {
                release,
                chart,
                version,
                set,
                values,
            } => {
                let mut args = vec![
                    "upgrade".to_string(),
                    release.name.clone(),
                    chart.clone(),
                    "-n".into(),
                    release.namespace.clone(),
                    "--version".into(),
                    version.clone(),
                    "-f".into(),
                    if values.is_some() {
                        "<reviewed values>"
                    } else {
                        "<current values>"
                    }
                    .into(),
                ];
                for s in set {
                    args.extend(["--set".into(), s.clone()]);
                }
                args.extend(["--wait", "--wait-for-jobs", "--timeout", "10m"].map(String::from));
                shell_line("helm", &args)
            }
            Action::HelmInstall {
                release,
                chart,
                version,
                set,
                values,
                ..
            } => {
                let mut args = vec![
                    "install".to_string(),
                    release.name.clone(),
                    chart.clone(),
                    "-n".into(),
                    release.namespace.clone(),
                    "--version".into(),
                    version.clone(),
                ];
                if values.is_some() {
                    args.extend(["-f".into(), "<reviewed values>".into()]);
                }
                for s in set {
                    args.extend(["--set".into(), s.clone()]);
                }
                args.extend(["--wait", "--wait-for-jobs", "--timeout", "10m"].map(String::from));
                shell_line("helm", &args)
            }
            Action::IstioctlApply { verb, args, overlay } => {
                let mut all = vec![verb.clone()];
                if !overlay.trim().is_empty() {
                    all.extend(["-f".into(), INSTALL_CONFIG.into()]);
                }
                all.extend(args.iter().cloned());
                all.push("--readiness-timeout=10m".into());
                all.push("-y".into());
                shell_line("istioctl", &all)
            }
            Action::HelmTag {
                tag,
                revision,
                version,
                namespace,
            } => {
                let revision = chart_revision(revision);
                format!(
                    "helm template istiod {REPO_NAME}/istiod --version {version} -s templates/revision-tags-mwc.yaml --set revisionTags={{{tag}}} --set revision={revision} -n {namespace} | kubectl apply -f -"
                )
            }
            Action::Relabel { namespaces, target } => per_namespace(namespaces, limit, |ns| {
                if target == DEFAULT_REVISION {
                    format!("kubectl label namespace {ns} {REVISION_LABEL}- {INJECTION_LABEL}=enabled --overwrite")
                } else {
                    format!("kubectl label namespace {ns} {INJECTION_LABEL}- {REVISION_LABEL}={target} --overwrite")
                }
            }),
            Action::Restart { namespaces } => per_namespace(namespaces, limit, |ns| {
                format!("kubectl rollout restart deployment,statefulset,daemonset -n {ns}")
            }),
            Action::Verify { .. } => "istioctl proxy-status".into(),
        }
    }
}

/// One command per namespace, shortened to `limit` lines and a note of how many were left out.
fn per_namespace(namespaces: &[String], limit: Option<usize>, command: impl Fn(&str) -> String) -> String {
    let shown = limit.map_or(namespaces.len(), |l| l.min(namespaces.len()));
    let mut lines: Vec<String> = namespaces[..shown].iter().map(|ns| command(ns)).collect();
    if shown < namespaces.len() {
        lines.push(format!(
            "# … and the same for {} more namespaces",
            namespaces.len() - shown
        ));
    }
    lines.join("\n")
}

fn shell_word(word: &str) -> String {
    let plain = !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./=:@,{}<>".contains(c));
    if plain {
        word.to_string()
    } else {
        format!("'{}'", word.replace('\'', "'\\''"))
    }
}

fn shell_line(program: &str, args: &[String]) -> String {
    std::iter::once(program.to_string())
        .chain(args.iter().map(|a| shell_word(a)))
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Step {
    pub title: String,
    /// Why the step is there, in a sentence.
    pub why: String,
    pub action: Action,
    /// Removes or replaces something running, so the UI asks before it runs.
    pub destructive: bool,
    /// The revision this step removes, which must have no users left when it runs.
    pub retires: Option<String>,
}

fn step(title: &str, why: &str, action: Action) -> Step {
    Step {
        title: title.into(),
        why: why.into(),
        action,
        destructive: false,
        retires: None,
    }
}

fn destructive(title: &str, why: &str, action: Action) -> Step {
    Step {
        destructive: true,
        ..step(title, why, action)
    }
}

fn chart(name: &str) -> String {
    format!("{REPO_NAME}/{name}")
}

fn precheck() -> Step {
    step(
        "Check the cluster",
        "Reports anything in the cluster that would make installing or upgrading Istio unsafe.",
        Action::Cli(Tool::Istioctl, vec!["x".into(), "precheck".into()]),
    )
}

fn restart_and_verify(input: &PlanInput, steps: &mut Vec<Step>) {
    if input.namespaces.is_empty() {
        return;
    }
    steps.push(destructive(
        "Restart the workloads",
        "Sidecars keep their old version until the pod is replaced. This restarts every Deployment, StatefulSet and DaemonSet in the namespaces.",
        Action::Restart {
            namespaces: input.namespaces.clone(),
        },
    ));
    steps.push(step(
        "Check the proxies",
        "Lists the version each sidecar runs now.",
        Action::Verify {
            namespaces: input.namespaces.clone(),
        },
    ));
}

/// The steps for the strategy and driver in `input`, in the order the docs run them.
pub fn plan(input: &PlanInput) -> Vec<Step> {
    match input.strategy {
        Strategy::InPlace => plan_in_place(input),
        Strategy::Canary => plan_canary(input),
    }
}

/// The istiod chart value that turns istio-cni on for the sidecars. Off leaves the release's own
/// values alone, as it always has.
fn cni_set(enabled: bool) -> Vec<String> {
    if enabled {
        vec!["pilot.cni.enabled=true".into()]
    } else {
        Vec::new()
    }
}

/// Moves the istio-cni release to the target version, when istio-cni is wanted and Helm has it.
fn cni_upgrade(input: &PlanInput, version: &str) -> Option<Step> {
    if !input.cni {
        return None;
    }
    let release = input.cni_release.clone()?;
    Some(destructive(
        "Upgrade the istio-cni chart",
        "The CNI plugin runs on every node and sets up the sidecars' traffic rules, so it moves before istiod.",
        Action::HelmUpgrade {
            release,
            values: None,
            chart: chart("cni"),
            version: version.into(),
            set: Vec::new(),
        },
    ))
}

fn plan_in_place(input: &PlanInput) -> Vec<Step> {
    let version = input.target_version.clone();
    let mut steps = vec![precheck()];
    match input.driver {
        Driver::Helm => {
            let upgrade = |release: &ReleaseRef, chart_name: &str| Action::HelmUpgrade {
                release: release.clone(),
                values: None,
                chart: chart(chart_name),
                version: version.clone(),
                set: Vec::new(),
            };
            if let Some(base) = &input.base {
                steps.push(destructive(
                    "Upgrade the base chart",
                    "Updates the CRDs and cluster-wide resources first.",
                    upgrade(base, "base"),
                ));
            }
            if let Some(cni) = cni_upgrade(input, &version) {
                steps.push(cni);
            }
            if let Some(istiod) = &input.istiod {
                steps.push(destructive(
                    "Upgrade istiod",
                    "Replaces the control plane with the new version, keeping the release's values.",
                    Action::HelmUpgrade {
                        release: istiod.clone(),
                        values: None,
                        chart: chart("istiod"),
                        version: version.clone(),
                        set: cni_set(input.cni),
                    },
                ));
            }
            for gateway in &input.gateways {
                steps.push(destructive(
                    &format!("Upgrade gateway {}", gateway.name),
                    "Gateways are separate releases and keep the old proxy until upgraded.",
                    upgrade(gateway, "gateway"),
                ));
            }
        }
        Driver::Istioctl => {
            steps.push(destructive(
                "Upgrade the control plane and gateways",
                "Run with the istioctl of the version you are moving to. The mesh's own settings are passed again, or they would be reverted.",
                Action::IstioctlApply {
                    verb: "upgrade".into(),
                    args: input.istioctl_args.clone(),
                    overlay: input.overlay.clone(),
                },
            ));
        }
    }
    restart_and_verify(input, &mut steps);
    steps
}

fn plan_canary(input: &PlanInput) -> Vec<Step> {
    let version = input.target_version.clone();
    let revision = input.revision.clone();
    let target = if input.tag.is_empty() {
        revision.clone()
    } else {
        input.tag.clone()
    };
    let mut steps = vec![precheck()];
    match input.driver {
        Driver::Helm => {
            if let Some(base) = &input.base {
                steps.push(destructive(
                    "Upgrade the base chart",
                    "The CRDs are shared by every revision, so they move to the new version first.",
                    Action::HelmUpgrade {
                        release: base.clone(),
                        values: None,
                        chart: chart("base"),
                        version: version.clone(),
                        set: Vec::new(),
                    },
                ));
            }
            if let Some(cni) = cni_upgrade(input, &version) {
                steps.push(cni);
            }
            let namespace = input
                .istiod
                .as_ref()
                .map_or_else(|| SYSTEM_NAMESPACE.to_string(), |r| r.namespace.clone());
            steps.push(step(
                &format!("Install istiod for revision {revision}"),
                "Runs the new control plane next to the old one. Existing sidecars are not touched.",
                Action::HelmInstall {
                    release: ReleaseRef {
                        name: format!("istiod-{revision}"),
                        namespace: namespace.clone(),
                    },
                    values: None,
                    chart: chart("istiod"),
                    version: version.clone(),
                    set: [vec![format!("revision={revision}")], cni_set(input.cni)].concat(),
                    values_from: input.istiod.clone(),
                },
            ));
            if !input.tag.is_empty() {
                steps.push(step(
                    &format!("Point tag {} at {revision}", input.tag),
                    "A tag lets later upgrades move many namespaces by changing one pointer.",
                    Action::HelmTag {
                        tag: input.tag.clone(),
                        revision: revision.clone(),
                        version: version.clone(),
                        namespace: namespace.clone(),
                    },
                ));
            }
        }
        Driver::Istioctl => {
            let mut args = vec!["--set".to_string(), format!("revision={revision}")];
            args.extend(input.istioctl_args.iter().cloned());
            steps.push(step(
                &format!("Install the control plane for revision {revision}"),
                "Run with the istioctl of the version you are moving to. The mesh's own settings are installed again; the old control plane keeps running.",
                Action::IstioctlApply {
                    verb: "install".into(),
                    args,
                    overlay: input.overlay.clone(),
                },
            ));
            if !input.tag.is_empty() {
                steps.push(step(
                    &format!("Point tag {} at {revision}", input.tag),
                    "A tag lets later upgrades move many namespaces by changing one pointer.",
                    Action::Cli(
                        Tool::Istioctl,
                        vec![
                            "tag".into(),
                            "set".into(),
                            input.tag.clone(),
                            "--revision".into(),
                            revision.clone(),
                            "--overwrite".into(),
                        ],
                    ),
                ));
            }
        }
    }
    let tag_namespace = input.istiod.as_ref().map_or(SYSTEM_NAMESPACE, |r| r.namespace.as_str());
    for tag in &input.move_tags {
        steps.push(destructive(
            &format!("Move tag {tag} to {revision}"),
            "Namespaces on this tag get the new revision the next time their pods are created, with no relabelling.",
            move_tag_action(input.driver, tag, &revision, &version, tag_namespace),
        ));
    }
    if !input.relabel.is_empty() {
        steps.push(step(
            &format!("Move the namespaces to {target}"),
            "These namespaces name a revision directly. Removes istio-injection, which would override it, and sets istio.io/rev.",
            Action::Relabel {
                namespaces: input.relabel.clone(),
                target,
            },
        ));
    }
    // Upgrade gateways before restart_and_verify so gateway pods inside selected namespaces
    // move to the target version before wait_for_namespaces checks proxy versions.
    if input.driver == Driver::Helm {
        for gateway in &input.gateways {
            steps.push(destructive(
                &format!("Move gateway {} to {revision}", gateway.name),
                "A gateway is injected by an istiod as well. Upgrading its release with the new revision makes the new control plane inject it, and keeps its name, labels and Service, so Gateways and routes carry on working.",
                Action::HelmUpgrade {
                    release: gateway.clone(),
                    values: None,
                    chart: chart("gateway"),
                    version: version.clone(),
                    set: vec![format!("revision={revision}")],
                },
            ));
        }
    }
    restart_and_verify(input, &mut steps);
    if let Some(old) = input.old_revision.as_deref().filter(|o| *o != revision) {
        steps.extend(retire(input, old));
    }
    // After the old control plane is gone: while both exist, two of them would inject the
    // namespaces on `istio-injection=enabled`.
    if input.make_default {
        steps.extend(make_default(
            input.driver,
            &revision,
            &version,
            input.base.as_ref(),
            tag_namespace,
        ));
    }
    steps
}

fn make_default(
    driver: Driver,
    revision: &str,
    version: &str,
    base: Option<&ReleaseRef>,
    namespace: &str,
) -> Vec<Step> {
    let why = "Namespaces labelled istio-injection=enabled are injected by the default revision.";
    let title = format!("Make {revision} the default revision");
    match driver {
        Driver::Helm => {
            let mut steps = Vec::new();
            if let Some(base) = base {
                steps.push(step(
                    &format!("{title}: validation"),
                    "The base chart's defaultRevision sets which control plane validates Istio resources.",
                    Action::HelmUpgrade {
                        release: base.clone(),
                        values: None,
                        chart: chart("base"),
                        version: version.to_string(),
                        set: vec![format!("defaultRevision={revision}")],
                    },
                ));
            }
            steps.push(step(
                &format!("{title}: injection"),
                why,
                move_tag_action(driver, DEFAULT_REVISION, revision, version, namespace),
            ));
            steps
        }
        Driver::Istioctl => vec![step(
            &title,
            why,
            move_tag_action(driver, DEFAULT_REVISION, revision, version, namespace),
        )],
    }
}

/// Removes the old control plane, once nothing uses it any more.
fn retire(input: &PlanInput, old: &str) -> Vec<Step> {
    let mut steps = retire_steps(input, old);
    for step in &mut steps {
        step.retires = Some(old.to_string());
    }
    steps
}

fn retire_steps(input: &PlanInput, old: &str) -> Vec<Step> {
    let why = "Only after the control plane and the data plane both run the new version.";
    match input.driver {
        Driver::Helm => {
            let mut steps = Vec::new();
            if let Some(istiod) = &input.old_istiod {
                steps.push(destructive(
                    &format!("Remove the old control plane ({old})"),
                    why,
                    Action::Cli(Tool::Helm, uninstall_args(istiod)),
                ));
            }
            steps
        }
        Driver::Istioctl => vec![destructive(
            &format!("Remove the old control plane ({old})"),
            why,
            Action::Cli(
                Tool::Istioctl,
                vec!["uninstall".into(), "--revision".into(), old.into(), "-y".into()],
            ),
        )],
    }
}

/// Why a control plane can't be removed yet; `None` when it can. A control plane goes only when no
/// namespace, tag or proxy uses it, and never when it is the only one.
pub fn removal_blocker(mesh: &Mesh, plane: &ControlPlane) -> Option<String> {
    if mesh.planes.len() <= 1 {
        return Some("It is the only control plane".into());
    }
    let reasons = mesh.in_use(&plane.revision);
    if reasons.is_empty() {
        None
    } else {
        Some(reasons.join("; "))
    }
}

/// Removes a control plane the way the canary abort does: Helm uninstalls its release, istioctl
/// uninstalls the revision.
pub fn removal_action(plane: &ControlPlane) -> Action {
    match &plane.release {
        Some(release) => Action::Cli(Tool::Helm, uninstall_args(release)),
        None => Action::Cli(
            Tool::Istioctl,
            vec![
                "uninstall".into(),
                "--revision".into(),
                plane.revision.clone(),
                "-y".into(),
            ],
        ),
    }
}

/// Everything a clean uninstall of Istio does to a cluster, worked out before anything is touched so
/// the confirmation can list it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UninstallPlan {
    /// Namespaces whose injection labels are removed.
    pub unlabel: Vec<String>,
    /// Namespaces with sidecars whose workloads are restarted so the pods come back without them.
    pub restart: Vec<String>,
    /// Helm releases to uninstall, in the order they go: gateways, control planes, then the base chart.
    pub releases: Vec<ReleaseRef>,
    /// Control planes that Helm doesn't own are removed with `istioctl uninstall --purge`.
    pub purge: bool,
}

/// What removing Istio from the cluster takes, from what is installed now.
pub fn uninstall_plan(mesh: &Mesh, releases: &[Release]) -> UninstallPlan {
    let rank = |chart: &str| match chart {
        "gateway" => Some(0),
        "istiod" => Some(1),
        "ztunnel" => Some(2),
        "cni" => Some(3),
        "base" => Some(4),
        _ => None,
    };
    let mut found: Vec<(u8, ReleaseRef)> = Vec::new();
    let mut add = |rank: u8, r: ReleaseRef| {
        if !found.iter().any(|(_, f)| *f == r) {
            found.push((rank, r));
        }
    };
    for plane in &mesh.planes {
        if let Some(r) = &plane.release {
            add(1, r.clone());
        }
    }
    for g in &mesh.gateways {
        add(0, g.clone());
    }
    for r in releases {
        let Some(rank) = rank(&split_chart(&r.chart).0) else {
            continue;
        };
        // Gateways live in application namespaces too; only the ones the mesh found are Istio's.
        if rank == 0
            && !mesh
                .gateways
                .iter()
                .any(|g| g.name == r.name && g.namespace == r.namespace)
        {
            continue;
        }
        add(
            rank,
            ReleaseRef {
                name: r.name.clone(),
                namespace: r.namespace.clone(),
            },
        );
    }
    found.sort_by_key(|(rank, _)| *rank);
    let in_system = |n: &str| n == SYSTEM_NAMESPACE;
    UninstallPlan {
        unlabel: mesh
            .namespaces
            .iter()
            .filter(|n| !in_system(&n.name))
            .map(|n| n.name.clone())
            .collect(),
        restart: {
            let mut namespaces: Vec<String> = mesh
                .proxies
                .iter()
                .filter(|p| !in_system(&p.namespace))
                .map(|p| p.namespace.clone())
                .collect();
            namespaces.sort();
            namespaces.dedup();
            namespaces
        },
        releases: found.into_iter().map(|(_, r)| r).collect(),
        purge: mesh.planes.iter().any(|p| p.release.is_none()),
    }
}

/// Whether a webhook configuration belongs to Istio: injectors, revision tags and validators.
fn istio_webhook(name: &str, labels: &BTreeMap<String, String>) -> bool {
    labels.contains_key(REVISION_LABEL)
        || labels.contains_key(TAG_LABEL)
        || name.starts_with("istio-sidecar-injector")
        || name.starts_with("istio-revision-tag-")
        || name.starts_with("istio-validator-")
        || name.starts_with("istiod-default-validator")
}

/// Removes Istio from the cluster completely: the labels that inject sidecars, the sidecars
/// themselves (workloads restart), every Istio Helm release, whatever `istioctl` installed, then
/// the webhooks and CRDs left behind and the `istio-system` namespace. Returns a log.
pub async fn uninstall_all(
    plan: UninstallPlan,
    version: String,
    helm: Helm,
    istioctl: Istioctl,
    conn: Arc<Connection>,
) -> Result<String> {
    let mut log: Vec<String> = Vec::new();
    for ns in &plan.unlabel {
        let labels = serde_json::json!({"metadata": {"labels": {INJECTION_LABEL: null, REVISION_LABEL: null}}});
        ops::patch(conn.clone(), "Namespace".into(), String::new(), ns.clone(), labels).await?;
        log.push(format!("namespace/{ns}: injection labels removed"));
    }
    for ns in &plan.restart {
        let n = ops::restart_namespace(conn.clone(), ns.clone()).await?;
        log.push(format!("{ns}: restarted {n} workload{}", if n == 1 { "" } else { "s" }));
    }
    for release in &plan.releases {
        helm.clone().exec(uninstall_args(release)).await?;
        log.push(format!(
            "helm release {}/{} uninstalled",
            release.namespace, release.name
        ));
    }
    if plan.purge {
        istioctl
            .run_for(&version, &["uninstall".into(), "--purge".into(), "-y".into()])
            .await?;
        log.push("istioctl uninstall --purge done".into());
    }
    for key in [
        "MutatingWebhookConfiguration.admissionregistration.k8s.io",
        "ValidatingWebhookConfiguration.admissionregistration.k8s.io",
    ] {
        let Some(api) = conn.api(key, None) else { continue };
        for obj in api.list(&ListParams::default()).await?.items {
            let name = obj.metadata.name.clone().unwrap_or_default();
            if istio_webhook(&name, &labels(&obj)) {
                ops::delete(conn.clone(), key.into(), String::new(), name.clone()).await?;
                log.push(format!("{} {name} deleted", key.split('.').next().unwrap_or(key)));
            }
        }
    }
    let crd = "CustomResourceDefinition.apiextensions.k8s.io";
    if let Some(api) = conn.api(crd, None) {
        for obj in api.list(&ListParams::default()).await?.items {
            let name = obj.metadata.name.clone().unwrap_or_default();
            if name.ends_with(".istio.io") {
                ops::delete(conn.clone(), crd.into(), String::new(), name.clone()).await?;
                log.push(format!("crd {name} deleted"));
            }
        }
    }
    ops::delete(conn, "Namespace".into(), String::new(), SYSTEM_NAMESPACE.into()).await?;
    log.push(format!("namespace/{SYSTEM_NAMESPACE} deleted"));
    Ok(log.join("\n"))
}

fn uninstall_args(release: &ReleaseRef) -> Vec<String> {
    vec![
        "uninstall".into(),
        release.name.clone(),
        "-n".into(),
        release.namespace.clone(),
        "--ignore-not-found".into(),
        "--wait".into(),
        "--timeout".into(),
        "10m".into(),
    ]
}

/// Points `tag` at `revision`, creating it when it doesn't exist.
fn move_tag_action(driver: Driver, tag: &str, revision: &str, version: &str, namespace: &str) -> Action {
    match driver {
        Driver::Helm => Action::HelmTag {
            tag: tag.into(),
            revision: revision.into(),
            version: version.into(),
            namespace: if namespace.is_empty() {
                SYSTEM_NAMESPACE.into()
            } else {
                namespace.into()
            },
        },
        Driver::Istioctl => Action::Cli(
            Tool::Istioctl,
            vec![
                "tag".into(),
                "set".into(),
                tag.into(),
                "--revision".into(),
                revision.into(),
                "--overwrite".into(),
            ],
        ),
    }
}

/// Moves `tag` to another revision and restarts what it serves: the promote step of a canary.
pub fn plan_promote(driver: Driver, tag: &str, revision: &str, version: &str, namespaces: &[String]) -> Vec<Step> {
    plan_promote_in(driver, tag, revision, version, SYSTEM_NAMESPACE, namespaces)
}

/// Like [`plan_promote`], targeting a control plane in `namespace`.
pub fn plan_promote_in(
    driver: Driver,
    tag: &str,
    revision: &str,
    version: &str,
    namespace: &str,
    namespaces: &[String],
) -> Vec<Step> {
    let mut steps = vec![destructive(
        &format!("Move tag {tag} to {revision}"),
        "Namespaces labelled with the tag follow it, with no relabelling.",
        move_tag_action(driver, tag, revision, version, namespace),
    )];
    let input = PlanInput {
        namespaces: namespaces.to_vec(),
        ..PlanInput::default()
    };
    restart_and_verify(&input, &mut steps);
    steps
}

/// Backs out of a canary: namespaces return to the old revision, restart, and the canary is removed.
pub fn plan_abort(input: &PlanInput, back_to: &str) -> Vec<Step> {
    let revision = &input.revision;
    let tag_namespace = input.istiod.as_ref().map_or(SYSTEM_NAMESPACE, |r| r.namespace.as_str());
    let mut steps = Vec::new();
    for tag in &input.move_tags {
        steps.push(destructive(
            &format!("Move tag {tag} back to {back_to}"),
            "Namespaces on this tag return to the old control plane the next time their pods are created.",
            move_tag_action(input.driver, tag, back_to, &input.target_version, tag_namespace),
        ));
    }
    if !input.relabel.is_empty() {
        steps.push(step(
            &format!("Move the namespaces back to {back_to}"),
            "Points them at the old control plane again.",
            Action::Relabel {
                namespaces: input.relabel.clone(),
                target: back_to.to_string(),
            },
        ));
    }
    // Move gateways back before restart_and_verify so gateway pods inside selected namespaces
    // return to the old version before wait_for_namespaces checks proxy versions.
    if input.driver == Driver::Helm {
        for gateway in &input.gateways {
            steps.push(destructive(
                &format!("Move gateway {} back to {back_to}", gateway.name),
                "Its release goes back to being injected by the old control plane.",
                Action::HelmUpgrade {
                    release: gateway.clone(),
                    values: None,
                    chart: chart("gateway"),
                    version: input.target_version.clone(),
                    set: vec![format!("revision={}", chart_revision(back_to))],
                },
            ));
        }
    }
    restart_and_verify(input, &mut steps);
    let removals_from = steps.len();
    match input.driver {
        Driver::Helm => {
            if let Some(istiod) = &input.istiod {
                steps.push(destructive(
                    &format!("Remove the canary control plane ({revision})"),
                    "Only after the old control plane serves everything again.",
                    Action::Cli(Tool::Helm, uninstall_args(istiod)),
                ));
            }
        }
        Driver::Istioctl => steps.push(destructive(
            &format!("Remove the canary control plane ({revision})"),
            "Only after the old control plane serves everything again.",
            Action::Cli(
                Tool::Istioctl,
                vec!["uninstall".into(), "--revision".into(), revision.clone(), "-y".into()],
            ),
        )),
    }
    for step in &mut steps[removals_from..] {
        step.retires = Some(revision.clone());
    }
    steps
}

/// Whether anything still depends on `revision`, so removing it would drop injection or break proxies.
pub fn revision_in_use(
    revision: &str,
    tags: &BTreeMap<String, String>,
    namespaces: &[(String, Binding)],
    proxy_revisions: &[String],
) -> Vec<String> {
    let mut reasons = Vec::new();
    for (tag, target) in tags {
        if target == revision {
            reasons.push(format!("tag {tag} points at it"));
        }
    }
    let bound = namespaces
        .iter()
        .filter(|(_, b)| resolve_revision(b, tags).as_deref() == Some(revision))
        .count();
    if bound > 0 {
        reasons.push(if bound == 1 {
            "1 namespace still uses it".to_string()
        } else {
            format!("{bound} namespaces still use it")
        });
    }
    let proxies = proxy_revisions.iter().filter(|r| r.as_str() == revision).count();
    if proxies > 0 {
        reasons.push(if proxies == 1 {
            "1 proxy is connected to it".to_string()
        } else {
            format!("{proxies} proxies are connected to it")
        });
    }
    reasons
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Mode {
    InPlace,
    Canary,
    /// Move a revision tag to another revision.
    Promote,
    /// Back out of a canary.
    Abort,
}

impl Mode {
    pub const ALL: [Mode; 4] = [Mode::InPlace, Mode::Canary, Mode::Promote, Mode::Abort];

    pub fn label(self) -> &'static str {
        match self {
            Mode::InPlace => "In-place upgrade",
            Mode::Canary => "Canary upgrade",
            Mode::Promote => "Promote a tag",
            Mode::Abort => "Abort a canary",
        }
    }

    /// Why this mode can't be used on `mesh`, or `None` when it can.
    pub fn unavailable(self, mesh: &Mesh) -> Option<&'static str> {
        match self {
            Mode::InPlace if mesh.planes.iter().all(|p| p.revision != DEFAULT_REVISION) => {
                Some("every control plane here has a revision, and in-place upgrades only work without one")
            }
            Mode::Abort if mesh.planes.len() < 2 => Some("there is no second control plane to go back from"),
            _ => None,
        }
    }

    pub fn summary(self) -> &'static str {
        match self {
            Mode::InPlace => {
                "Replaces the running control plane with the new version. Simple, but traffic can be interrupted, and it only moves one minor version."
            }
            Mode::Canary => {
                "Runs the new version beside the old one and moves namespaces over, one at a time or by revision tag. Recommended by Istio."
            }
            Mode::Promote => "Moves a revision tag to another revision, so every namespace on the tag follows.",
            Mode::Abort => "Returns namespaces to the old revision and removes the canary control plane.",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum IngressService {
    LoadBalancer,
    ClusterIP,
    NodePort,
}

impl IngressService {
    pub const ALL: [Self; 3] = [Self::LoadBalancer, Self::ClusterIP, Self::NodePort];

    pub fn name(self) -> &'static str {
        match self {
            Self::LoadBalancer => "LoadBalancer",
            Self::ClusterIP => "ClusterIP",
            Self::NodePort => "NodePort",
        }
    }
}

pub const INGRESS_NAME: &str = "istio-ingressgateway";

/// Target the standard ingress by name. A custom gateway may be first in the list.
pub fn set_ingress(spec: &mut serde_json::Map<String, serde_json::Value>, service: IngressService) -> Result<()> {
    use serde_json::json;
    let gateways = spec
        .entry("components")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .context("components must be a mapping")?
        .entry("ingressGateways")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .context("ingressGateways must be a list")?;
    let i = gateways
        .iter()
        .position(|g| g["name"] == INGRESS_NAME)
        .unwrap_or_else(|| {
            gateways.push(json!({"name":INGRESS_NAME}));
            gateways.len() - 1
        });
    let gateway = gateways[i].as_object_mut().context("invalid gateway")?;
    gateway.insert("enabled".into(), json!(true));
    let svc = gateway
        .entry("k8s")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .context("gateway k8s must be a mapping")?
        .entry("service")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .context("gateway service must be a mapping")?;
    svc.insert("type".into(), json!(service.name()));
    Ok(())
}

/// What the wizard collects; [`Config::plan`] turns it into steps.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Config {
    pub mode: Mode,
    pub driver: Driver,
    /// The version to move to (upgrades).
    pub version: String,
    /// The new revision (canary), the revision a tag moves to (promote), or the canary to remove (abort).
    pub revision: String,
    /// The tag namespaces are bound to (canary, optional) or the tag to move (promote).
    pub tag: String,
    /// The revision being replaced (in-place, canary) or returned to (abort).
    pub from: String,
    pub retire_old: bool,
    pub make_default: bool,
    /// Namespaces to restart (upgrades, promote) or to return (abort).
    pub namespaces: Vec<String>,
    /// Tags that move to the new revision (canary) or back from the canary (abort).
    pub move_tags: Vec<String>,
    /// An empty profile leaves the install configuration or Helm values in charge.
    #[serde(default)]
    pub profile: String,
    #[serde(default)]
    pub ingress: Option<IngressService>,
    #[serde(default)]
    pub ingress_release: Option<ReleaseRef>,
    /// Extra `-f` / `--set` flags for istioctl, as typed.
    pub istioctl_args: String,
    /// The IstioOperator istioctl installs with: the mesh's own settings, read from the cluster.
    pub overlay: String,
    /// Sidecars get their network rules from istio-cni, which needs no NET_ADMIN in the pod.
    pub cni: bool,
}

impl Config {
    pub fn new(mesh: &Mesh) -> Self {
        let from = mesh
            .plane(DEFAULT_REVISION)
            .or_else(|| mesh.planes.first())
            .map(|p| p.revision.clone())
            .unwrap_or_else(|| DEFAULT_REVISION.into());
        let driver = mesh.driver();
        let profile = mesh.upgrade_profile(driver).to_string();
        let mut cfg = Self {
            mode: Mode::Canary,
            driver,
            version: String::new(),
            revision: String::new(),
            tag: String::new(),
            namespaces: Vec::new(),
            move_tags: Vec::new(),
            from,
            retire_old: true,
            make_default: false,
            profile,
            ingress: None,
            ingress_release: None,
            istioctl_args: String::new(),
            overlay: String::new(),
            cni: mesh.uses_cni(),
        };
        cfg.reset_selection(mesh);
        cfg
    }

    /// Chooses the namespaces and tags a mode starts from: those on the revision being left
    /// (or, when aborting, on the canary), so the common case needs no ticking.
    pub fn reset_selection(&mut self, mesh: &Mesh) {
        let leaving = if self.mode == Mode::Abort {
            &self.revision
        } else {
            &self.from
        };
        self.move_tags = match self.mode {
            Mode::Canary | Mode::Abort => tags_of(mesh, leaving),
            _ => Vec::new(),
        };
        self.namespaces = match self.mode {
            Mode::InPlace | Mode::Canary | Mode::Abort => namespaces_on(mesh, leaving),
            Mode::Promote => mesh
                .namespaces
                .iter()
                .filter(|n| n.binding == Binding::Revision(self.tag.clone()))
                .map(|n| n.name.clone())
                .collect(),
        };
    }

    /// The selected namespaces whose label has to change for them to get the new revision: those
    /// that name a revision themselves, and (when upgrading) those on `istio-injection=enabled`,
    /// which follows the default revision, unless the new revision becomes the default.
    /// Namespaces that follow a tag that moves need nothing.
    fn relabel(&self, mesh: &Mesh) -> Vec<String> {
        // make_default is applied after retirement. Until then, default-bound namespaces
        // must move by label, or they keep the old control plane alive forever.
        let default_moves = self.move_tags.iter().any(|t| t == DEFAULT_REVISION);
        self.namespaces
            .iter()
            .filter(|ns| {
                mesh.namespaces.iter().any(|n| {
                    n.name == **ns
                        && match &n.binding {
                            Binding::Revision(x) => !(mesh.tags.contains_key(x) && self.move_tags.contains(x)),
                            Binding::Default => !default_moves,
                            Binding::None => false,
                        }
                })
            })
            .cloned()
            .collect()
    }
}

/// The tags that point at `revision`.
pub fn tags_of(mesh: &Mesh, revision: &str) -> Vec<String> {
    mesh.tags
        .iter()
        .filter(|(_, rev)| rev.as_str() == revision)
        .map(|(tag, _)| tag.clone())
        .collect()
}

/// Namespaces that inject from `revision`, which is where a move starts.
pub fn namespaces_on(mesh: &Mesh, revision: &str) -> Vec<String> {
    mesh.namespaces
        .iter()
        .filter(|n| n.binding != Binding::None && n.revision.as_deref() == Some(revision))
        .map(|n| n.name.clone())
        .collect()
}

fn istioctl_conflicts(args: &[String], check_profile: bool, check_ingress: bool) -> bool {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        let value = match arg.as_str() {
            "--set" | "-s" => iter.next().map(String::as_str),
            a if a.starts_with("--set=") => a.strip_prefix("--set="),
            a if a.starts_with("-s=") => a.strip_prefix("-s="),
            a if check_profile && (a == "--profile" || a.starts_with("--profile=")) => return true,
            _ => None,
        };
        if let Some(kv) = value
            && let Some((key, _)) = kv.split_once('=')
        {
            let key = key.trim();
            if check_profile && key == "profile" {
                return true;
            }
            if check_ingress
                && (key == "components.ingressGateways"
                    || key.starts_with("components.ingressGateways[")
                    || key.starts_with("components.ingressGateways."))
            {
                return true;
            }
        }
    }
    false
}

/// Splits flags as a shell would, so `-f "my file.yaml" --set a=b` is three arguments and a value.
pub fn split_args(text: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut started = false;
    for c in text.chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => current.push(c),
            (None, '"' | '\'') => {
                quote = Some(c);
                started = true;
            }
            (None, c) if c.is_whitespace() => {
                if started || !current.is_empty() {
                    args.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            (None, c) => current.push(c),
        }
    }
    if started || !current.is_empty() {
        args.push(current);
    }
    args
}

/// The steps for a configuration, with what is wrong with it. Steps are empty while any issue is an error.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Planned {
    pub steps: Vec<Step>,
    pub issues: Vec<Issue>,
}

impl Planned {
    pub fn blocked(&self) -> bool {
        self.issues
            .iter()
            .any(|i| matches!(i.severity, Severity::Error | Severity::Pending))
    }
}

impl Config {
    /// Promote and abort have no version field in the form, but their checks and CLI still
    /// need the version of the control plane they move workloads to.
    pub fn target_version(&self, mesh: &Mesh) -> String {
        match self.mode {
            Mode::Promote => mesh.plane(&self.revision).map(|p| p.version.clone()),
            Mode::Abort => mesh.plane(&self.from).map(|p| p.version.clone()),
            _ => None,
        }
        .unwrap_or_else(|| self.version.clone())
    }

    pub fn gateway_choices(&self, mesh: &Mesh) -> Vec<ReleaseRef> {
        if self.mode == Mode::Canary {
            mesh.gateways_on(&self.from)
        } else {
            mesh.gateways.clone()
        }
    }

    fn install_overlay(&self) -> Result<String> {
        let overlay = overlay_with_cni(&self.overlay, self.cni)?;
        if self.profile.is_empty() && self.ingress.is_none() {
            return Ok(overlay);
        }
        let mut doc: serde_json::Value = if overlay.is_empty() {
            serde_json::json!({"apiVersion":"install.istio.io/v1alpha1","kind":"IstioOperator","spec":{}})
        } else {
            serde_yaml_ng::from_str(&overlay)?
        };
        let spec = doc["spec"].as_object_mut().context("spec must be a mapping")?;
        if !self.profile.is_empty() {
            spec.insert("profile".into(), self.profile.clone().into());
        }
        if let Some(service) = self.ingress {
            set_ingress(spec, service)?;
        }
        Ok(serde_yaml_ng::to_string(&doc)?)
    }

    fn helm_overrides(&self, steps: &mut [Step], issues: &mut Vec<Issue>) {
        let mut applied = false;
        for step in steps {
            let (name, release, set) = match &mut step.action {
                Action::HelmUpgrade {
                    chart, release, set, ..
                }
                | Action::HelmInstall {
                    chart, release, set, ..
                } => (chart, release, set),
                _ => continue,
            };
            if name == &chart("istiod") && !self.profile.is_empty() {
                if self.profile == "default" {
                    // Chart defaults mean no profile. "default" isn't a Helm profile file.
                    set.extend(["profile=".into(), "global.profile=".into()]);
                } else {
                    set.push(format!("profile={}", self.profile));
                }
            }
            if name == &chart("gateway")
                && self.ingress_release.as_ref() == Some(release)
                && let Some(service) = self.ingress
            {
                set.push(format!("service.type={}", service.name()));
                applied = true;
            }
        }
        if self.ingress.is_some() && !applied {
            issues.push(error("Choose an ingress gateway release on the selected revision."));
        }
    }

    pub fn plan(&self, mesh: &Mesh) -> Planned {
        let mut issues = Vec::new();
        let steps = self.steps(mesh, &mut issues);
        let planned = Planned { steps, issues };
        if planned.blocked() {
            Planned {
                steps: Vec::new(),
                ..planned
            }
        } else {
            planned
        }
    }

    fn steps(&self, mesh: &Mesh, issues: &mut Vec<Issue>) -> Vec<Step> {
        let helm = self.driver == Driver::Helm;
        let from = mesh.plane(&self.from);
        let release_of = |revision: &str| mesh.plane(revision).and_then(|p| p.release.clone());
        if mesh.planes.is_empty() {
            issues.push(error("No istiod found in the cluster"));
            return Vec::new();
        }
        let named = |what: &str, name: &str| -> Option<Issue> {
            (!valid_revision(name)).then(|| {
                error(format!(
                    "{what} \"{name}\" must be lowercase letters, digits and dashes"
                ))
            })
        };
        match self.mode {
            Mode::InPlace | Mode::Canary => {
                let strategy = if self.mode == Mode::InPlace {
                    Strategy::InPlace
                } else {
                    Strategy::Canary
                };
                if parse_version(&self.version).is_none() {
                    issues.push(pending("Enter the version to move to, such as 1.31.3"));
                    return Vec::new();
                }
                let Some(from) = from else {
                    issues.push(error(format!("No control plane with revision {}", self.from)));
                    return Vec::new();
                };
                if !from.version.is_empty() && parse_version(&self.version).is_some() {
                    issues.extend(check_skew(&from.version, &self.version, strategy));
                }
                issues.extend(check_install(strategy, &mesh.planes));
                if self.driver == Driver::Istioctl
                    && self.overlay.trim().is_empty()
                    && self.istioctl_args.trim().is_empty()
                {
                    issues.push(warn(if self.profile.is_empty() {
                        "No install configuration was found. istioctl will install the default profile, which resets anything that was customised.".to_string()
                    } else {
                        format!(
                            "No install configuration was found. istioctl will apply only the {} profile, which resets anything that was customised.",
                            self.profile
                        )
                    }));
                }
                if mesh.uses_cni() && !self.cni {
                    issues.push(error(format!(
                        "{} proxies here run istio-cni, because the cluster does not let pods have NET_ADMIN. Without it the new pods are rejected. Tick Use istio-cni in the istio-cni section to keep it.",
                        mesh.cni_proxies()
                    )));
                }
                if self.cni && helm && mesh.cni.is_none() {
                    issues.push(error(
                        "istio-cni is on, but no istio-cni Helm release was found. Install it with Helm first, or turn istio-cni off.",
                    ));
                }
                if self.cni && !helm && !mesh.uses_cni() {
                    issues.push(warn(
                        "No proxy uses istio-cni yet. istioctl installs the istio-cni DaemonSet, and existing pods keep their init container until they are restarted.",
                    ));
                }
                let overlay = if self.driver == Driver::Istioctl {
                    match self.install_overlay() {
                        Ok(overlay) => overlay,
                        Err(e) => {
                            issues.push(error(format!(
                                "Cannot apply the install settings to the IstioOperator YAML: {e:#}"
                            )));
                            return Vec::new();
                        }
                    }
                } else {
                    String::new()
                };
                if helm && from.release.is_none() {
                    issues.push(error(format!(
                        "istiod ({}) is not a Helm release. Choose istioctl, or install it with Helm first.",
                        from.revision
                    )));
                }
                let revision = if self.mode == Mode::Canary {
                    self.revision.clone()
                } else {
                    String::new()
                };
                if self.mode == Mode::Canary {
                    issues.extend(named("Revision", &revision));
                    if mesh.plane(&revision).is_some() {
                        issues.push(error(format!("Revision {revision} is already installed")));
                    }
                    if !self.tag.is_empty() {
                        issues.extend(named("Tag", &self.tag));
                    }
                }
                if self.mode == Mode::Canary && self.make_default && !self.retire_old && self.from == DEFAULT_REVISION {
                    issues.push(error(
                        "Both control planes would inject namespaces on istio-injection=enabled. Remove the old one too, or leave the default alone.",
                    ));
                }
                let mut move_tags = self.move_tags.clone();
                if self.mode == Mode::Canary
                    && self.make_default
                    && mesh.tags.get(DEFAULT_REVISION) == Some(&self.from)
                    && !move_tags.iter().any(|t| t == DEFAULT_REVISION)
                {
                    move_tags.push(DEFAULT_REVISION.into());
                }
                if self.mode == Mode::Canary && self.retire_old {
                    let remaining = tags_of(mesh, &self.from)
                        .into_iter()
                        .filter(|tag| !move_tags.contains(tag) && *tag != self.tag)
                        .collect::<Vec<_>>();
                    if !remaining.is_empty() {
                        issues.push(error(format!(
                            "Move these tags before removing the old control plane, or keep it installed: {}",
                            remaining.join(", ")
                        )));
                    }
                }
                let input = PlanInput {
                    strategy,
                    driver: self.driver,
                    target_version: self.version.clone(),
                    revision,
                    old_revision: (self.mode == Mode::Canary && self.retire_old).then(|| self.from.clone()),
                    tag: if self.mode == Mode::Canary {
                        self.tag.clone()
                    } else {
                        String::new()
                    },
                    namespaces: self.namespaces.clone(),
                    relabel: if self.mode == Mode::Canary {
                        self.relabel(mesh)
                    } else {
                        Vec::new()
                    },
                    move_tags: if self.mode == Mode::Canary {
                        move_tags
                    } else {
                        Vec::new()
                    },
                    overlay,
                    base: mesh.base.clone(),
                    istiod: from.release.clone(),
                    gateways: self.gateway_choices(mesh),
                    old_istiod: from.release.clone(),
                    istioctl_args: split_args(&self.istioctl_args),
                    make_default: self.mode == Mode::Canary && self.make_default,
                    cni: self.cni,
                    cni_release: mesh.cni.clone(),
                };
                let mut steps = plan(&input);
                let parsed_args = split_args(&self.istioctl_args);
                if helm {
                    self.helm_overrides(&mut steps, issues);
                } else if istioctl_conflicts(&parsed_args, !self.profile.is_empty(), self.ingress.is_some()) {
                    issues.push(error(
                        "Remove conflicting profile or ingress overrides from Extra flags.",
                    ));
                }
                if self.ingress.is_some() {
                    issues.push(warn(
                        "Changing the ingress Service type can interrupt traffic or replace its external IP.",
                    ));
                }
                steps
            }
            Mode::Promote => {
                issues.extend(named("Tag", &self.tag));
                let Some(to) = mesh.plane(&self.revision) else {
                    issues.push(error("Choose the revision the tag should point at"));
                    return Vec::new();
                };
                if mesh.tags.get(&self.tag) == Some(&self.revision) {
                    issues.push(warn(format!("Tag {} already points at {}", self.tag, self.revision)));
                }
                if helm && to.version.is_empty() {
                    issues.push(error(format!(
                        "Could not read the version of control plane {}. Helm needs a chart version to move tags.",
                        to.revision
                    )));
                    return Vec::new();
                }
                plan_promote_in(
                    self.driver,
                    &self.tag,
                    &self.revision,
                    &to.version,
                    &to.namespace,
                    &self.namespaces,
                )
            }
            Mode::Abort => {
                if self.revision == self.from {
                    issues.push(error("The canary and the revision to return to are the same"));
                    return Vec::new();
                }
                if mesh.plane(&self.revision).is_none() {
                    issues.push(error("Choose the canary revision to remove"));
                    return Vec::new();
                }
                let Some(back_to) = mesh.plane(&self.from) else {
                    issues.push(error("Choose the revision to return to"));
                    return Vec::new();
                };
                if helm && back_to.version.is_empty() {
                    issues.push(error(format!(
                        "Could not read the version of control plane {}. Helm needs a chart version to move tags or gateways back.",
                        back_to.revision
                    )));
                    return Vec::new();
                }
                let remaining = tags_of(mesh, &self.revision)
                    .into_iter()
                    .filter(|tag| !self.move_tags.contains(tag))
                    .collect::<Vec<_>>();
                if !remaining.is_empty() {
                    issues.push(error(format!(
                        "Select these tags to move back before removing the canary: {}",
                        remaining.join(", ")
                    )));
                }
                let canary_release = release_of(&self.revision);
                if helm && canary_release.is_none() {
                    issues.push(error(format!(
                        "istiod ({}) is not a Helm release. Choose istioctl.",
                        self.revision
                    )));
                }
                let input = PlanInput {
                    strategy: Strategy::Canary,
                    driver: self.driver,
                    revision: self.revision.clone(),
                    namespaces: self.namespaces.clone(),
                    relabel: self.relabel(mesh),
                    move_tags: self.move_tags.clone(),
                    target_version: back_to.version.clone(),
                    istiod: canary_release,
                    gateways: mesh.gateways_on(&self.revision),
                    ..PlanInput::default()
                };
                plan_abort(&input, &self.from)
            }
        }
    }
}

/// A pod running an Istio proxy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proxy {
    pub namespace: String,
    pub pod: String,
    pub version: String,
    /// The revision that injected it; `default` when the pod doesn't say.
    pub revision: String,
    /// Set up by istio-cni (`istio-validation`), not by an init container that needs NET_ADMIN (`istio-init`).
    pub cni: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamespaceInfo {
    pub name: String,
    pub binding: Binding,
    /// The revision the binding ends up at, once tags are followed.
    pub revision: Option<String>,
}

/// The Istio components running in the cluster, as far as their Deployments and DaemonSets show.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Components {
    pub ingress: bool,
    pub egress: bool,
    pub ztunnel: bool,
    pub cni: bool,
}

impl Components {
    pub fn is_empty(&self) -> bool {
        !self.ingress && !self.egress && !self.ztunnel && !self.cni
    }

    /// The names of the components that are running, for the UI.
    pub fn describe(&self) -> String {
        let mut names = Vec::new();
        if self.ingress {
            names.push("istio-ingressgateway");
        }
        if self.egress {
            names.push("istio-egressgateway");
        }
        if self.ztunnel {
            names.push("ztunnel");
        }
        if self.cni {
            names.push("istio-cni");
        }
        names.join(", ")
    }
}

/// What runs in the cluster now.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Mesh {
    pub planes: Vec<ControlPlane>,
    /// Revision tag to revision.
    pub tags: BTreeMap<String, String>,
    /// Namespaces that are bound to a revision or run proxies.
    pub namespaces: Vec<NamespaceInfo>,
    pub proxies: Vec<Proxy>,
    /// Helm releases of the Istio charts, found when Helm is available.
    pub base: Option<ReleaseRef>,
    pub gateways: Vec<ReleaseRef>,
    pub cni: Option<ReleaseRef>,
    /// Deployments and DaemonSets of the Istio components.
    pub components: Components,
}

impl Mesh {
    /// The Istio profile whose components match what runs now, or `None` when nothing shows it.
    pub fn detected_profile(&self) -> Option<&'static str> {
        let c = self.components;
        if c.ztunnel {
            Some("ambient")
        } else if c.egress {
            Some("demo")
        } else if c.ingress {
            Some("default")
        } else if c.cni || self.uses_cni() || !self.planes.is_empty() {
            Some("minimal")
        } else {
            None
        }
    }

    /// The profile to carry into an upgrade, or empty when no override should be set.
    /// Helm has no `minimal` profile file; its chart defaults already install the control plane alone.
    pub fn upgrade_profile(&self, driver: Driver) -> &'static str {
        let Some(profile) = self.detected_profile() else {
            return "";
        };
        match driver {
            Driver::Istioctl => profile,
            Driver::Helm if profile == "minimal" => "",
            Driver::Helm => profile,
        }
    }

    /// The install method: Helm when a control plane belongs to a Helm release, else istioctl.
    pub fn driver(&self) -> Driver {
        if self.planes.iter().any(|p| p.release.is_some()) {
            Driver::Helm
        } else {
            Driver::Istioctl
        }
    }

    /// The gateway releases whose pods are injected by `revision`, read from the pods' own revision.
    pub fn gateways_on(&self, revision: &str) -> Vec<ReleaseRef> {
        self.gateways
            .iter()
            .filter(|g| {
                let prefix = format!("{}-", g.name);
                self.proxies
                    .iter()
                    .any(|p| p.namespace == g.namespace && p.pod.starts_with(&prefix) && p.revision == revision)
            })
            .cloned()
            .collect()
    }

    pub fn plane(&self, revision: &str) -> Option<&ControlPlane> {
        self.planes.iter().find(|p| p.revision == revision)
    }

    /// Proxies whose traffic rules come from istio-cni.
    pub fn cni_proxies(&self) -> usize {
        self.proxies.iter().filter(|p| p.cni).count()
    }

    /// Proxies that need NET_ADMIN for their init container.
    pub fn init_proxies(&self) -> usize {
        self.proxies.iter().filter(|p| !p.cni).count()
    }

    /// Whether the running proxies were injected with istio-cni.
    pub fn uses_cni(&self) -> bool {
        self.cni_proxies() > 0
    }

    /// The proxies of one namespace, counted by version.
    pub fn proxy_versions(&self, namespace: &str) -> BTreeMap<String, usize> {
        let mut counts = BTreeMap::new();
        for p in self.proxies.iter().filter(|p| p.namespace == namespace) {
            *counts.entry(p.version.clone()).or_insert(0) += 1;
        }
        counts
    }

    /// Why `revision` can't be removed yet; empty when nothing uses it.
    pub fn in_use(&self, revision: &str) -> Vec<String> {
        let namespaces: Vec<(String, Binding)> = self
            .namespaces
            .iter()
            .map(|n| (n.name.clone(), n.binding.clone()))
            .collect();
        let proxies: Vec<String> = self.proxies.iter().map(|p| p.revision.clone()).collect();
        revision_in_use(revision, &self.tags, &namespaces, &proxies)
    }

    /// Fills in the Helm releases for the base chart, istio-cni, and gateways in proxy namespaces.
    pub fn with_releases(mut self, releases: &[Release]) -> Self {
        let chart_of = |r: &Release| split_chart(&r.chart).0;
        let as_ref = |r: &Release| ReleaseRef {
            name: r.name.clone(),
            namespace: r.namespace.clone(),
        };
        self.base = releases.iter().find(|r| chart_of(r) == "base").map(as_ref);
        self.cni = releases.iter().find(|r| chart_of(r) == "cni").map(as_ref);
        let proxy_namespaces: Vec<&str> = self.proxies.iter().map(|p| p.namespace.as_str()).collect();
        self.gateways = releases
            .iter()
            .filter(|r| chart_of(r) == "gateway" && proxy_namespaces.contains(&r.namespace.as_str()))
            .map(as_ref)
            .collect();
        self
    }
}

fn labels(obj: &DynamicObject) -> BTreeMap<String, String> {
    obj.metadata.labels.clone().unwrap_or_default()
}

fn annotation<'a>(obj: &'a DynamicObject, key: &str) -> Option<&'a str> {
    obj.metadata.annotations.as_ref()?.get(key).map(String::as_str)
}

fn container_image<'a>(obj: &'a DynamicObject, name: &str, section: &str) -> Option<&'a str> {
    obj.data["spec"]
        .pointer(section)?
        .as_array()?
        .iter()
        .find(|c| c["name"] == name)?["image"]
        .as_str()
}

/// An `istiod` Deployment, read as a control plane.
fn control_plane(d: &DynamicObject) -> Option<ControlPlane> {
    let l = labels(d);
    let named = d.metadata.name.as_deref().is_some_and(|n| n.starts_with("istiod"));
    if l.get("app").map(String::as_str) != Some("istiod") && !(named && l.contains_key("istio")) {
        return None;
    }
    let version = container_image(d, "discovery", "/template/spec/containers")
        .and_then(image_version)
        .unwrap_or_default();
    let release = match (
        annotation(d, "meta.helm.sh/release-name"),
        annotation(d, "meta.helm.sh/release-namespace"),
    ) {
        (Some(name), Some(namespace)) => Some(ReleaseRef {
            name: name.into(),
            namespace: namespace.into(),
        }),
        _ => None,
    };
    Some(ControlPlane {
        revision: revision_of(&l),
        namespace: d.metadata.namespace.clone().unwrap_or_default(),
        version,
        ready: d.data["status"]["readyReplicas"].as_i64().unwrap_or(0),
        replicas: d.data["spec"]["replicas"].as_i64().unwrap_or(1),
        release,
    })
}

/// A pod's `istio-proxy`, whether it is a regular or a native sidecar container.
fn proxy(pod: &DynamicObject) -> Option<Proxy> {
    if matches!(pod.data["status"]["phase"].as_str(), Some("Succeeded" | "Failed")) {
        return None;
    }
    let image = container_image(pod, "istio-proxy", "/containers")
        .or_else(|| container_image(pod, "istio-proxy", "/initContainers"))?;
    let l = labels(pod);
    let revision = l
        .get(REVISION_LABEL)
        .map(String::as_str)
        .or_else(|| annotation(pod, REVISION_LABEL))
        .filter(|r| !r.is_empty())
        .unwrap_or(DEFAULT_REVISION);
    let cni = pod.data["spec"]["initContainers"]
        .as_array()
        .is_some_and(|cs| cs.iter().any(|c| c["name"] == "istio-validation"));
    Some(Proxy {
        namespace: pod.metadata.namespace.clone().unwrap_or_default(),
        pod: pod.metadata.name.clone().unwrap_or_default(),
        version: image_version(image).unwrap_or_default(),
        revision: revision.into(),
        cni,
    })
}

/// Where a namespace's sidecars can come from: the control planes and tags of the cluster.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Targets {
    /// `(revision, version)` of each control plane, by revision.
    pub revisions: Vec<(String, String)>,
    /// Tag to the revision it points at.
    pub tags: BTreeMap<String, String>,
}

/// The control planes and tags in the cluster, or `None` when Istio is not installed.
pub fn targets_in(conn: &Connection) -> Option<Targets> {
    let list = |key: &str| conn.store(key).map(|s| s.list()).unwrap_or_default();
    let mut planes: Vec<ControlPlane> = list(WATCHED[0]).iter().filter_map(|d| control_plane(d)).collect();
    if planes.is_empty() {
        return None;
    }
    planes.sort_by(|a, b| a.revision.cmp(&b.revision));
    let mut tags = BTreeMap::new();
    for w in list(WATCHED[1]) {
        let l = labels(&w);
        if let (Some(tag), Some(rev)) = (l.get(TAG_LABEL), l.get(REVISION_LABEL)) {
            tags.insert(tag.clone(), rev.clone());
        }
    }
    Some(Targets {
        revisions: planes.into_iter().map(|p| (p.revision, p.version)).collect(),
        tags,
    })
}

/// Where a namespace is sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// A revision or a tag, through `istio.io/rev`.
    Revision(String),
    /// `istio-injection=enabled`: the default revision.
    Default,
    /// `istio-injection=disabled`: no sidecars.
    Disabled,
}

/// The labels that send a namespace to `target`. `istio-injection` wins over `istio.io/rev`, so the
/// label that doesn't apply is removed.
pub fn label_patch(target: &Target) -> serde_json::Value {
    let labels = match target {
        Target::Revision(r) => serde_json::json!({INJECTION_LABEL: null, REVISION_LABEL: r}),
        Target::Default => serde_json::json!({INJECTION_LABEL: "enabled", REVISION_LABEL: null}),
        Target::Disabled => serde_json::json!({INJECTION_LABEL: "disabled", REVISION_LABEL: null}),
    };
    serde_json::json!({"metadata": {"labels": labels}})
}

/// The target a namespace's labels already name; `None` when it has no Istio label.
pub fn target_of(labels: &BTreeMap<String, String>) -> Option<Target> {
    match binding(labels) {
        Binding::Revision(r) => Some(Target::Revision(r)),
        Binding::Default => Some(Target::Default),
        Binding::None => {
            (labels.get(INJECTION_LABEL).map(String::as_str) == Some("disabled")).then_some(Target::Disabled)
        }
    }
}

/// The Istio components a Deployment or DaemonSet runs, read from its own labels (the operator
/// marks them `operator.istio.io/component`, and the charts label `app`/`istio`).
fn component_of(obj: &DynamicObject) -> Option<&'static str> {
    let l = labels(obj);
    let get = |key: &str| l.get(key).map(String::as_str).unwrap_or("");
    match get("operator.istio.io/component") {
        "IngressGateways" => return Some("ingress"),
        "EgressGateways" => return Some("egress"),
        "Cni" => return Some("cni"),
        _ => {}
    }
    let name = obj.metadata.name.as_deref().unwrap_or("");
    if get("app") == "ztunnel" || get("app.kubernetes.io/name") == "ztunnel" || name.starts_with("ztunnel") {
        Some("ztunnel")
    } else if get("istio") == "ingressgateway" || get("app") == "istio-ingressgateway" {
        Some("ingress")
    } else if get("istio") == "egressgateway" || get("app") == "istio-egressgateway" {
        Some("egress")
    } else if get("k8s-app") == "istio-cni-node"
        || get("app.kubernetes.io/name") == "istio-cni"
        || name == "istio-cni-node"
    {
        Some("cni")
    } else {
        None
    }
}

/// Builds the picture of the mesh from the cluster's objects.
///
/// `workloads` holds the Deployments and DaemonSets: the Deployments also carry the control
/// planes, and together they tell which gateways and istio-cni run.
pub fn discover(
    deployments: &[Arc<DynamicObject>],
    webhooks: &[Arc<DynamicObject>],
    namespaces: &[Arc<DynamicObject>],
    pods: &[Arc<DynamicObject>],
) -> Mesh {
    discover_with_components(deployments, &[], webhooks, namespaces, pods)
}

/// [`discover`] with the DaemonSets too, for the istio-cni and ztunnel components.
pub fn discover_with_components(
    deployments: &[Arc<DynamicObject>],
    daemonsets: &[Arc<DynamicObject>],
    webhooks: &[Arc<DynamicObject>],
    namespaces: &[Arc<DynamicObject>],
    pods: &[Arc<DynamicObject>],
) -> Mesh {
    let mut mesh = discover_planes(deployments, webhooks, namespaces, pods);
    let mut components = Components::default();
    for obj in deployments.iter().chain(daemonsets.iter()) {
        match component_of(obj) {
            Some("ingress") => components.ingress = true,
            Some("egress") => components.egress = true,
            Some("ztunnel") => components.ztunnel = true,
            Some("cni") => components.cni = true,
            _ => {}
        }
    }
    // A gateway pod whose Deployment labels don't say so still shows in the proxies.
    for link in &mesh.proxies {
        let lower = link.pod.to_ascii_lowercase();
        if link.pod.contains("ingressgateway") || lower.contains("ingress-gateway") {
            components.ingress = true;
        }
        if link.pod.contains("egressgateway") || lower.contains("egress-gateway") {
            components.egress = true;
        }
    }
    mesh.components = components;
    mesh
}

fn discover_planes(
    deployments: &[Arc<DynamicObject>],
    webhooks: &[Arc<DynamicObject>],
    namespaces: &[Arc<DynamicObject>],
    pods: &[Arc<DynamicObject>],
) -> Mesh {
    let mut planes: Vec<ControlPlane> = deployments.iter().filter_map(|d| control_plane(d)).collect();
    planes.sort_by(|a, b| (&a.revision, &a.namespace).cmp(&(&b.revision, &b.namespace)));

    let mut tags = BTreeMap::new();
    for w in webhooks {
        let l = labels(w);
        if let (Some(tag), Some(rev)) = (l.get(TAG_LABEL), l.get(REVISION_LABEL)) {
            tags.insert(tag.clone(), rev.clone());
        }
    }

    let proxies: Vec<Proxy> = pods.iter().filter_map(|p| proxy(p)).collect();
    let mut infos = Vec::new();
    for ns in namespaces {
        let name = ns.metadata.name.clone().unwrap_or_default();
        let b = binding(&labels(ns));
        if b == Binding::None && !proxies.iter().any(|p| p.namespace == name) {
            continue;
        }
        let revision = resolve_revision(&b, &tags);
        infos.push(NamespaceInfo {
            name,
            binding: b,
            revision,
        });
    }
    infos.sort_by(|a, b| a.name.cmp(&b.name));

    Mesh {
        planes,
        tags,
        namespaces: infos,
        proxies,
        base: None,
        gateways: Vec::new(),
        cni: None,
        components: Components::default(),
    }
}

/// The mesh's status as the assistant and the MCP server report it: control planes, revision tags,
/// namespace bindings, proxy versions and the proxies older than their control plane, each list
/// capped at 100 with `truncated` saying whether anything was cut.
pub fn status_json(mesh: &Mesh) -> serde_json::Value {
    use serde_json::json;
    let mut proxies = BTreeMap::<String, usize>::new();
    for proxy in &mesh.proxies {
        *proxies.entry(proxy.version.clone()).or_default() += 1;
    }
    let outdated: Vec<_> = mesh
        .proxies
        .iter()
        .filter_map(|proxy| {
            let plane = mesh.plane(&proxy.revision)?;
            let actual = parse_version(&proxy.version)?;
            let target = parse_version(&plane.version)?;
            (actual < target).then(|| {
                json!({"namespace":proxy.namespace,"pod":proxy.pod,"revision":proxy.revision,"version":proxy.version,"control_plane_version":plane.version})
            })
        })
        .collect();
    let truncated = mesh.planes.len() > 100
        || mesh.namespaces.len() > 100
        || mesh.tags.len() > 100
        || proxies.len() > 100
        || outdated.len() > 100;
    let planes: Vec<_> = mesh.planes.iter().take(100).map(|p| json!({"revision":p.revision,"namespace":p.namespace,"version":p.version,"ready":p.ready,"replicas":p.replicas,"release":p.release})).collect();
    let namespaces: Vec<_> = mesh
        .namespaces
        .iter()
        .take(100)
        .map(|n| json!({"name":n.name,"binding":n.binding.label(),"revision":n.revision}))
        .collect();
    let tags: Vec<_> = mesh
        .tags
        .iter()
        .take(100)
        .map(|(tag, revision)| json!({"tag":tag,"revision":revision}))
        .collect();
    let proxies: Vec<_> = proxies
        .iter()
        .take(100)
        .map(|(version, count)| json!({"version":version,"count":count}))
        .collect();
    json!({"planes":planes,"namespaces":namespaces,"tags":tags,"proxy_versions":proxies,"outdated_proxies":outdated.into_iter().take(100).collect::<Vec<_>>(),"truncated":truncated})
}

const WATCHED: [&str; 4] = [
    "Deployment.apps",
    "MutatingWebhookConfiguration.admissionregistration.k8s.io",
    "Namespace",
    "Pod",
];

/// The DaemonSet watch the components are read from; not part of [`WATCHED`], whose indexes the
/// mesh rebuild depends on.
const DAEMONSETS: &str = "DaemonSet.apps";

/// Changes whenever any object [`discover_in`] reads changes, so the mesh is rebuilt only then.
pub fn fingerprint(conn: &Connection) -> u64 {
    WATCHED
        .iter()
        .copied()
        .chain(std::iter::once(DAEMONSETS))
        .filter_map(|key| conn.store(key))
        .map(|store| store.read().revision)
        .fold(0u64, |sum, revision| sum.wrapping_mul(31).wrapping_add(revision + 1))
}

/// [`discover`] over the connection's live stores.
pub fn discover_in(conn: &Connection) -> Mesh {
    let list = |key: &str| conn.store(key).map(|s| s.list()).unwrap_or_default();
    discover_with_components(
        &list(WATCHED[0]),
        &list(DAEMONSETS),
        &list(WATCHED[1]),
        &list(WATCHED[2]),
        &list(WATCHED[3]),
    )
}

/// Whether an `istiod` runs in the cluster, from the Deployment watch; `None` until that watch has
/// loaded, or when it cannot be read.
pub fn installed(conn: &Connection) -> Option<bool> {
    let store = conn.store(WATCHED[0])?;
    let snapshot = store.read();
    if snapshot.state != super::store::StoreState::Ready {
        return None;
    }
    Some(snapshot.items.values().any(|d| control_plane(d).is_some()))
}

/// The revision number of the Deployment watch, to tell cheaply whether [`planes_in`] has changed.
pub fn planes_revision(conn: &Connection) -> Option<u64> {
    conn.store(WATCHED[0]).map(|s| s.read().revision)
}

/// How much a cluster needs istio-cni. Without it every sidecar pod runs an init container that
/// holds NET_ADMIN and NET_RAW, which restricted environments refuse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum CniNeed {
    /// Nothing in the cluster asks for it.
    #[default]
    Optional,
    /// Namespaces enforce a policy that would reject the sidecars' init container.
    Recommended,
    /// The platform or the namespace for Istio refuses NET_ADMIN outright.
    Required,
}

/// What the cluster says about istio-cni, read from the live watches.
#[derive(Debug, Clone, Default)]
pub struct CniCheck {
    /// False until the nodes and namespaces have loaded.
    pub ready: bool,
    /// "GKE Autopilot", "OpenShift", "k3s", ... or empty when it isn't recognised.
    pub platform: String,
    pub need: CniNeed,
    /// Why, one line each.
    pub reasons: Vec<String>,
    /// Things to know that don't change the recommendation.
    pub notes: Vec<String>,
    /// The `global.platform` value istio-cni needs here, so its paths match the nodes.
    pub chart_platform: Option<&'static str>,
    /// The OpenShift profile exists for this.
    pub openshift: bool,
    /// An istio-cni DaemonSet already runs.
    pub installed: bool,
}

/// Reads the cluster for what decides whether istio-cni is needed: the platform (from the nodes
/// and the APIs served), the Pod Security level of the namespaces, policy engines, and any CNI
/// already there.
pub fn check_cni(conn: &Connection) -> CniCheck {
    let mut c = CniCheck::default();
    let (Some(nodes), Some(namespaces)) = (conn.store("Node"), conn.store("Namespace")) else {
        return c;
    };
    if nodes.read().state != super::store::StoreState::Ready
        || namespaces.read().state != super::store::StoreState::Ready
    {
        return c;
    }
    c.ready = true;
    let nodes = nodes.list();
    let node_label = |key: &str| nodes.iter().any(|n| labels(n).contains_key(key));
    let provider = |prefix: &str| {
        nodes
            .iter()
            .any(|n| util::str_at(n, "/spec/providerID").starts_with(prefix))
    };
    let kubelet = |needle: &str| {
        nodes
            .iter()
            .any(|n| util::str_at(n, "/status/nodeInfo/kubeletVersion").contains(needle))
    };
    let named = |prefix: &str| {
        nodes
            .iter()
            .any(|n| n.metadata.name.as_deref().is_some_and(|name| name.starts_with(prefix)))
    };
    let mut need = CniNeed::Optional;
    let mut raise = |level: CniNeed, why: String, c: &mut CniCheck| {
        if level > need {
            need = level;
        }
        c.reasons.push(why);
    };

    let scc = conn
        .resource(&kind_key("security.openshift.io", "SecurityContextConstraints"))
        .is_some();
    if scc || node_label("node.openshift.io/os_id") {
        c.platform = "OpenShift".into();
        c.openshift = true;
        raise(
            CniNeed::Required,
            "OpenShift's default security constraints don't allow NET_ADMIN, so sidecars can't set up traffic redirection themselves. The openshift profile installs istio-cni.".into(),
            &mut c,
        );
    } else if node_label("cloud.google.com/gke-nodepool") || named("gk3-") {
        c.chart_platform = Some("gke");
        if named("gk3-") {
            c.platform = "GKE Autopilot".into();
            raise(
                CniNeed::Required,
                "GKE Autopilot doesn't allow NET_ADMIN. istio-cni is required, and goes in kube-system because of GKE's resource quota.".into(),
                &mut c,
            );
        } else {
            c.platform = "GKE".into();
            c.notes.push(
                "On GKE istio-cni must be installed in kube-system: its priority class is only allowed there.".into(),
            );
        }
    } else if node_label("eks.amazonaws.com/nodegroup")
        || node_label("eks.amazonaws.com/compute-type")
        || kubelet("-eks-")
    {
        c.platform = "EKS".into();
        if node_label("eks.amazonaws.com/compute-type")
            && nodes
                .iter()
                .any(|n| labels(n).get("eks.amazonaws.com/compute-type").map(String::as_str) == Some("fargate"))
        {
            c.notes.push("Fargate nodes run pods unprivileged: sidecars there need istio-cni, which can't run on Fargate itself, so mesh workloads are better kept on managed nodes.".into());
        }
    } else if node_label("kubernetes.azure.com/cluster") || provider("azure://") {
        c.platform = "AKS".into();
    } else if kubelet("+k3s")
        || node_label("node.kubernetes.io/instance-type")
            && nodes
                .iter()
                .any(|n| labels(n).get("node.kubernetes.io/instance-type").map(String::as_str) == Some("k3s"))
    {
        c.platform = "k3s".into();
        c.chart_platform = Some("k3s");
        c.notes
            .push("k3s keeps its CNI files in its own folders; istio-cni is told so with global.platform=k3s.".into());
    } else if kubelet("+rke2") {
        c.platform = "RKE2".into();
    }

    // Pod Security Admission: baseline and restricted both refuse NET_ADMIN and NET_RAW.
    let strict = |level: &str| matches!(level, "baseline" | "restricted");
    let mut blocked: Vec<String> = Vec::new();
    for ns in namespaces.list() {
        let name = ns.metadata.name.clone().unwrap_or_default();
        let l = labels(&ns);
        let level = l
            .get("pod-security.kubernetes.io/enforce")
            .map(String::as_str)
            .unwrap_or("");
        if !strict(level) || name.starts_with("kube-") {
            continue;
        }
        if name == SYSTEM_NAMESPACE {
            raise(
                CniNeed::Required,
                format!(
                    "{SYSTEM_NAMESPACE} enforces the {level} Pod Security level, which rejects istio-init (NET_ADMIN, NET_RAW). Use istio-cni."
                ),
                &mut c,
            );
        } else {
            blocked.push(format!("{name} ({level})"));
        }
    }
    if !blocked.is_empty() {
        let shown: Vec<&str> = blocked.iter().take(4).map(String::as_str).collect();
        let more = if blocked.len() > 4 {
            format!(" and {} more", blocked.len() - 4)
        } else {
            String::new()
        };
        raise(
            CniNeed::Recommended,
            format!(
                "Namespaces that enforce baseline or restricted Pod Security reject sidecars without istio-cni: {}{more}.",
                shown.join(", ")
            ),
            &mut c,
        );
    }
    c.need = need;

    for (group, kind, what) in [
        ("kyverno.io", "ClusterPolicy", "Kyverno"),
        ("templates.gatekeeper.sh", "ConstraintTemplate", "Gatekeeper"),
    ] {
        if conn.resource(&kind_key(group, kind)).is_some() {
            c.notes.push(format!(
                "{what} is installed. Its policies may also refuse NET_ADMIN or privileged pods; check them if sidecar pods are rejected."
            ));
        }
    }
    if let Some(sets) = conn.store("DaemonSet.apps") {
        let list = sets.list();
        let ds = |name: &str| list.iter().any(|d| d.metadata.name.as_deref() == Some(name));
        c.installed = ds("istio-cni-node");
        if ds("cilium") {
            c.notes
                .push("Cilium is the CNI: istio-cni chains with it only when Cilium has cni.exclusive=false.".into());
        }
    }
    c
}

/// The control planes of the cluster, read from the Deployment watch, with the watch's revision
/// number so a caller can tell when it changed. `None` until the watch has loaded.
pub fn planes_in(conn: &Connection) -> Option<(u64, Vec<ControlPlane>)> {
    let store = conn.store(WATCHED[0])?;
    let snapshot = store.read();
    if snapshot.state != super::store::StoreState::Ready {
        return None;
    }
    let mut planes: Vec<ControlPlane> = snapshot.items.values().filter_map(|d| control_plane(d)).collect();
    planes.sort_by(|a, b| a.revision.cmp(&b.revision));
    Some((snapshot.revision, planes))
}

/// The IstioOperator that reinstalls a mesh with its own settings, rebuilt from the
/// `original-values` of the `values-<revision>` ConfigMap, which holds what was passed at install.
///
/// The image tag is dropped so the new istioctl chooses its own, and so is the revision, which the
/// plan sets. The profile and `components` overrides are not stored in the cluster, so they are
/// not here: the wizard shows the result for review.
pub fn overlay_from_values(original: &str, revision: &str) -> Result<String> {
    let mut values: serde_json::Value = serde_json::from_str(original).context("the stored values are not JSON")?;
    let obj = values.as_object_mut().context("the stored values are not an object")?;
    let mesh_config = obj.remove("meshConfig");
    obj.remove("revision");
    if obj.get("defaultRevision").is_some_and(|v| v == "") {
        obj.remove("defaultRevision");
    }
    if let Some(global) = obj.get_mut("global").and_then(|g| g.as_object_mut()) {
        global.remove("tag");
        if global.is_empty() {
            obj.remove("global");
        }
    }
    let mut spec = serde_json::Map::new();
    if let Some(mesh_config) = mesh_config.filter(|m| m.as_object().is_none_or(|o| !o.is_empty())) {
        spec.insert("meshConfig".into(), mesh_config);
    }
    if !obj.is_empty() {
        spec.insert("values".into(), serde_json::Value::Object(std::mem::take(obj)));
    }
    let doc = serde_json::json!({
        "apiVersion": "install.istio.io/v1alpha1",
        "kind": "IstioOperator",
        "spec": spec,
    });
    Ok(format!(
        "# Rebuilt from the values-{revision} ConfigMap, which keeps what was passed at install.\n\
         # The profile and any components overrides are not stored in the cluster: add them here if you had them.\n{}",
        serde_yaml_ng::to_string(&doc)?
    ))
}

/// The install configuration with `components.cni.enabled` set, so istioctl installs istio-cni and
/// the sidecars need no NET_ADMIN. Comment lines at the top are kept. An empty configuration stays
/// empty unless istio-cni is wanted, which makes a new one.
pub fn overlay_with_cni(overlay: &str, enabled: bool) -> Result<String> {
    if overlay.trim().is_empty() {
        if !enabled {
            return Ok(String::new());
        }
        let doc = serde_json::json!({
            "apiVersion": "install.istio.io/v1alpha1",
            "kind": "IstioOperator",
            "spec": {"components": {"cni": {"enabled": true}}},
        });
        return Ok(serde_yaml_ng::to_string(&doc)?);
    }
    let mut doc: serde_json::Value =
        serde_yaml_ng::from_str(overlay).context("the install configuration is not YAML")?;
    let cni = doc
        .as_object_mut()
        .context("the install configuration is not a mapping")?
        .entry("spec")
        .or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .context("spec is not a mapping")?
        .entry("components")
        .or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .context("components is not a mapping")?
        .entry("cni")
        .or_insert_with(|| serde_json::json!({}))
        .as_object_mut()
        .context("components.cni is not a mapping")?;
    cni.insert("enabled".into(), serde_json::Value::Bool(enabled));
    let header: String = overlay
        .lines()
        .take_while(|line| line.starts_with('#'))
        .map(|line| format!("{line}\n"))
        .collect();
    Ok(format!("{header}{}", serde_yaml_ng::to_string(&doc)?))
}

/// Reads the install settings of a revision from the cluster, as an IstioOperator.
pub async fn installed_overlay(conn: Arc<Connection>, namespace: String, revision: String) -> Result<String> {
    let api = conn
        .api("ConfigMap", Some(&namespace))
        .context("the cluster does not serve ConfigMap")?;
    for name in [format!("values-{revision}"), "values".to_string()] {
        if let Some(map) = api.get_opt(&name).await?
            && let Some(text) = map.data["data"]["original-values"].as_str()
        {
            return overlay_from_values(text, &revision);
        }
    }
    bail!("no ConfigMap values-{revision} with the install values in {namespace}")
}

/// An `istioctl` invocation bound to one cluster's kubeconfig and context.
#[derive(Clone)]
pub struct Istioctl {
    pub binary: String,
    /// No path was set in Preferences: look for the `istioctl` that fits the version being
    /// installed (see [`super::istioctl`]) instead of running `binary` from `PATH`.
    pub auto: bool,
    pub entry: Option<ClusterEntry>,
}

impl Istioctl {
    /// Runs `istioctl` and returns what it printed. It reports progress on stderr, so both
    /// streams are kept; a failure carries them as the error.
    pub async fn run(&self, args: &[String]) -> Result<String> {
        self.run_with(&self.binary, args).await
    }

    async fn run_with(&self, binary: &str, args: &[String]) -> Result<String> {
        let mut cmd = Command::new(binary);
        cmd.args(args);
        if let Some(entry) = &self.entry {
            cmd.arg("--kubeconfig").arg(&entry.kubeconfig);
            cmd.arg("--context").arg(&entry.context);
        }
        let out = cmd
            .output()
            .await
            .with_context(|| format!("running `{binary}` (set the istioctl path in Preferences)"))?;
        let text = join_output(&out.stdout, &out.stderr);
        if !out.status.success() {
            bail!("istioctl {}: {}", args.first().map_or("", String::as_str), text);
        }
        Ok(text)
    }

    /// The program to run for `target_version`: the path from Preferences when there is one,
    /// otherwise the `istioctl` found on this machine that fits the version.
    async fn program_for(&self, target_version: &str) -> Result<String> {
        if !self.auto {
            return Ok(self.binary.clone());
        }
        match super::istioctl::find(target_version).await {
            Some(found) => Ok(found.path.to_string_lossy().into_owned()),
            None => bail!(
                "No istioctl was found on this computer. Install istioctl {target_version} in Preferences > Helm, \
                 then retry."
            ),
        }
    }

    /// Returns a human-readable warning when no matching `istioctl` is available for `target_version`.
    pub async fn check_version(&self, target_version: &str) -> Option<String> {
        if target_version.trim().is_empty() || parse_version(target_version).is_none() {
            return None;
        }
        let binary = match self.program_for(target_version).await {
            Ok(b) => b,
            Err(e) => return Some(e.to_string()),
        };
        let Some(client) = super::istioctl::probe(std::path::Path::new(&binary)).await else {
            return Some(format!(
                "Could not run `{binary}` to check its version. Verify the path in Preferences > Helm."
            ));
        };
        client_mismatch(&client, target_version)
    }

    /// Like [`run`](Self::run), but runs the `istioctl` of the version being installed (found by
    /// itself unless Preferences names one), and checks that commands which install or upgrade
    /// really come from it, as the docs require.
    pub async fn run_for(&self, target_version: &str, args: &[String]) -> Result<String> {
        let binary = self.program_for(target_version).await?;
        if matches!(args.first().map(String::as_str), Some("install" | "upgrade")) {
            let version = self
                .run_with(&binary, &["version", "--remote=false", "-o", "json"].map(String::from))
                .await?;
            let client = client_version_from(&version).context("could not read the istioctl version")?;
            if let Some(issue) = client_mismatch(&client, target_version) {
                bail!("{issue}");
            }
        }
        self.run_with(&binary, args).await
    }
}

fn join_output(stdout: &[u8], stderr: &[u8]) -> String {
    let out = String::from_utf8_lossy(stdout);
    let err = String::from_utf8_lossy(stderr);
    [out.trim(), err.trim()]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// `istioctl version -o json` prints `{"clientVersion": {"version": "1.31.3", ...}}`.
pub(crate) fn client_version_from(json: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(json.trim()).ok()?;
    value["clientVersion"]["version"].as_str().map(str::to_string)
}

/// Why this `istioctl` can't install `target`, or `None` when it can.
pub fn client_mismatch(client: &str, target: &str) -> Option<String> {
    let (Some(c), Some(t)) = (parse_version(client), parse_version(target)) else {
        return None;
    };
    (c.major != t.major || c.minor != t.minor).then(|| {
        format!(
            "istioctl is {client}, but the target is {target}. Use the istioctl of the release you are installing: install it in Preferences > Helm, or set its path there."
        )
    })
}

/// The Istio chart repository, added (or pointed at the right URL) when the machine doesn't have it.
/// Verified results are cached per Helm binary when `refresh` is false, avoiding repeated
/// `helm repo list` subprocesses across steps of the same upgrade.
pub async fn ensure_repo(helm: &Helm, refresh: bool) -> Result<()> {
    static VERIFIED: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> =
        std::sync::OnceLock::new();
    let cache = VERIFIED.get_or_init(Default::default);
    if !refresh && cache.lock().is_ok_and(|set| set.contains(&helm.binary)) {
        return Ok(());
    }
    let repos = helm.clone().repos().await?;
    let current = repos
        .iter()
        .any(|r| r.name == REPO_NAME && r.url.trim_end_matches('/') == REPO_URL);
    if !current {
        let add = ["repo", "add", REPO_NAME, REPO_URL, "--force-update"]
            .map(String::from)
            .to_vec();
        helm.clone().exec(add).await?;
    }
    if !current || refresh {
        helm.clone()
            .exec(vec!["repo".into(), "update".into(), REPO_NAME.into()])
            .await?;
    }
    if let Ok(mut set) = cache.lock() {
        set.insert(helm.binary.clone());
    }
    Ok(())
}

/// A release's own values, which `helm get values` prints as `null` when there are none.
async fn current_values(helm: &Helm, namespace: &str, name: &str) -> Result<String> {
    let values = helm.clone().values(namespace.into(), name.into(), false).await?;
    Ok(if values.trim() == "null" { String::new() } else { values })
}

/// Runs one step and returns what it printed.
pub async fn run_step(
    action: Action,
    target_version: String,
    helm: Helm,
    istioctl: Istioctl,
    conn: Arc<Connection>,
) -> Result<String> {
    match action {
        Action::Cli(Tool::Helm, args) => helm.exec(args).await,
        Action::Cli(Tool::Istioctl, args) => istioctl.run_for(&target_version, &args).await,
        Action::IstioctlApply { verb, args, overlay } => {
            let mut all = vec![verb];
            let file = if overlay.trim().is_empty() {
                None
            } else {
                let path =
                    std::env::temp_dir().join(format!("kaleido-istio-{}.yaml", jiff::Timestamp::now().as_nanosecond()));
                crate::catalog::write_private(&path, overlay.as_bytes())?;
                all.extend(["-f".into(), path.to_string_lossy().into_owned()]);
                Some(path)
            };
            all.extend(args);
            all.push("--readiness-timeout=10m".into());
            all.push("-y".into());
            let result = istioctl.run_for(&target_version, &all).await;
            if let Some(path) = file {
                let _ = std::fs::remove_file(path);
            }
            result
        }
        Action::HelmUpgrade {
            release,
            chart,
            version,
            set,
            values,
        } => {
            ensure_repo(&helm, false).await?;
            let values = match values {
                Some(values) => values,
                None => current_values(&helm, &release.namespace, &release.name).await?,
            };
            helm.upgrade_wait(release.namespace, release.name, chart, version, values, set)
                .await
        }
        Action::HelmInstall {
            release,
            chart,
            version,
            set,
            values_from,
            values,
        } => {
            ensure_repo(&helm, false).await?;
            let values = match (values, values_from) {
                (Some(values), _) => values,
                (None, Some(from)) => current_values(&helm, &from.namespace, &from.name).await?,
                (None, None) => String::new(),
            };
            // An interrupted install may already have created the release. Resume it with
            // upgrade rather than failing with "cannot re-use a name" on every retry.
            let exists = helm
                .clone()
                .releases()
                .await?
                .iter()
                .any(|r| r.name == release.name && r.namespace == release.namespace);
            if exists {
                helm.upgrade_wait(release.namespace, release.name, chart, version, values, set)
                    .await
            } else {
                helm.install_with_wait(chart, version, release.name, release.namespace, values, set)
                    .await
            }
        }
        Action::HelmTag {
            tag,
            revision,
            version,
            namespace,
        } => {
            ensure_repo(&helm, false).await?;
            let ns = if namespace.is_empty() {
                SYSTEM_NAMESPACE.to_string()
            } else {
                namespace
            };
            let yaml = helm
                .template(
                    ns.clone(),
                    "istiod".into(),
                    format!("{REPO_NAME}/istiod"),
                    version,
                    "templates/revision-tags-mwc.yaml".into(),
                    vec![
                        format!("revisionTags={{{tag}}}"),
                        format!("revision={}", chart_revision(&revision)),
                    ],
                )
                .await?;
            Ok(ops::apply_yaml(conn, yaml, ns).await?.join("\n"))
        }
        Action::Relabel { namespaces, target } => {
            let mut lines = Vec::new();
            for ns in namespaces {
                if target == DEFAULT_REVISION {
                    ops::patch(
                        conn.clone(),
                        "Namespace".into(),
                        String::new(),
                        ns.clone(),
                        label_patch(&Target::Default),
                    )
                    .await?;
                } else {
                    ops::relabel_namespace(conn.clone(), ns.clone(), target.clone()).await?;
                }
                lines.push(format!("namespace/{ns} moved to {target}"));
            }
            Ok(lines.join("\n"))
        }
        Action::Restart { namespaces } => {
            let mut lines = Vec::new();
            for ns in &namespaces {
                let n = ops::restart_namespace(conn.clone(), ns.clone()).await?;
                lines.push(format!("{ns}: restarted {n} workload{}", if n == 1 { "" } else { "s" }));
            }
            lines.push(wait_for_namespaces(conn, &namespaces, &target_version).await?);
            Ok(lines.join("\n"))
        }
        Action::Verify { namespaces } => wait_for_namespaces(conn, &namespaces, &target_version).await,
    }
}

/// Revalidate retirement using the API, rather than a possibly stale UI store.
pub async fn run_planned_step(
    step: Step,
    target_version: String,
    helm: Helm,
    istioctl: Istioctl,
    conn: Arc<Connection>,
) -> Result<String> {
    // Also covers histories created before installs waited for readiness: never move a
    // tag, a namespace, or a gateway onto a control plane that is still starting.
    let target = match &step.action {
        Action::HelmTag { revision, .. } => Some((revision.clone(), false)),
        Action::Relabel { target, .. } => Some((target.clone(), true)),
        Action::Cli(Tool::Istioctl, args) if args.first().is_some_and(|a| a == "tag") => args
            .windows(2)
            .find(|a| a[0] == "--revision")
            .map(|a| (a[1].clone(), false)),
        Action::HelmUpgrade { set, .. } => set.iter().find_map(|s| {
            s.strip_prefix("revision=").map(|r| {
                (
                    if r.is_empty() {
                        DEFAULT_REVISION.into()
                    } else {
                        r.to_string()
                    },
                    false,
                )
            })
        }),
        _ => None,
    };
    if let Some((target, resolve_tag)) = target {
        wait_for_control_plane(conn.clone(), &target, resolve_tag).await?;
    }
    if let Some(revision) = &step.retires {
        let mut objects = Vec::new();
        for key in WATCHED {
            let api = conn
                .api(key, None)
                .with_context(|| format!("the cluster does not serve {key}"))?;
            objects.push(
                api.list(&ListParams::default())
                    .await?
                    .items
                    .into_iter()
                    .map(Arc::new)
                    .collect::<Vec<_>>(),
            );
        }
        let mesh = discover(&objects[0], &objects[1], &objects[2], &objects[3]);
        if let Some(plane) = mesh.plane(revision)
            && let Some(reason) = removal_blocker(&mesh, plane)
        {
            bail!("Cannot remove {revision}: {reason}");
        }
    }
    let output = run_step(step.action, target_version, helm, istioctl, conn.clone()).await?;
    if let Some(revision) = step.retires {
        wait_until_ready(
            std::time::Duration::from_secs(600),
            std::time::Duration::from_secs(2),
            || async {
                let deployments = list_istiod_deployments(&conn).await?;
                let webhooks = conn
                    .api(WATCHED[1], None)
                    .context("the cluster does not serve MutatingWebhookConfigurations")?
                    .list(&ListParams::default())
                    .await?
                    .items;
                let still_present = deployments
                    .iter()
                    .any(|d| control_plane(d).is_some_and(|p| p.revision == revision))
                    || webhooks.iter().any(|w| {
                        labels(w).get(REVISION_LABEL) == Some(&revision)
                            || (revision == DEFAULT_REVISION
                                && w.metadata.name.as_deref() == Some("istio-sidecar-injector"))
                    });
                Ok(if still_present {
                    vec![format!("Control plane {revision} is still being removed")]
                } else {
                    vec![]
                })
            },
        )
        .await?;
    }
    Ok(output)
}

async fn list_istiod_deployments(conn: &Connection) -> Result<Vec<DynamicObject>> {
    let api = conn
        .api(WATCHED[0], None)
        .context("the cluster does not serve Deployments")?;
    let filtered = api.list(&ListParams::default().labels("app=istiod")).await?.items;
    if !filtered.is_empty() {
        return Ok(filtered);
    }
    Ok(api.list(&ListParams::default()).await?.items)
}

async fn wait_for_control_plane(conn: Arc<Connection>, target: &str, resolve_tag: bool) -> Result<()> {
    wait_until_ready(
        std::time::Duration::from_secs(600),
        std::time::Duration::from_secs(2),
        || async {
            let deployments = list_istiod_deployments(&conn).await?;
            let webhook_params = if resolve_tag {
                ListParams::default().labels(TAG_LABEL)
            } else {
                ListParams::default()
            };
            let webhooks = conn
                .api(WATCHED[1], None)
                .context("the cluster does not serve MutatingWebhookConfigurations")?
                .list(&webhook_params)
                .await?
                .items;
            let revision = webhooks
                .iter()
                .find_map(|w| {
                    let l = labels(w);
                    (resolve_tag && l.get(TAG_LABEL).is_some_and(|tag| tag == target))
                        .then(|| l.get(REVISION_LABEL).cloned())
                        .flatten()
                })
                .unwrap_or_else(|| target.to_string());
            let ready = deployments.iter().any(|d| {
                control_plane(d)
                    .is_some_and(|p| p.revision == revision && p.replicas > 0 && workload_ready("Deployment.apps", d))
            });
            Ok(if ready {
                vec![]
            } else {
                vec![format!("Control plane {revision} is not ready")]
            })
        },
    )
    .await
}

fn workload_ready(key: &str, obj: &DynamicObject) -> bool {
    if rollout_pending(key, obj) {
        return false;
    }
    let status = &obj.data["status"];
    let want = obj.data["spec"]["replicas"].as_i64().unwrap_or(1);
    match key {
        "Deployment.apps" => {
            status["availableReplicas"].as_i64().unwrap_or(0) >= want
                && status["readyReplicas"].as_i64().unwrap_or(0) >= want
        }
        "StatefulSet.apps" => status["readyReplicas"].as_i64().unwrap_or(0) >= want,
        "DaemonSet.apps" => {
            let want = status["desiredNumberScheduled"].as_i64().unwrap_or(0);
            status["numberReady"].as_i64().unwrap_or(0) >= want
                && status["numberAvailable"].as_i64().unwrap_or(0) >= want
        }
        _ => false,
    }
}

async fn namespace_pending(conn: &Connection, namespace: &str, target: &str) -> Result<Vec<String>> {
    let mut pending = Vec::new();
    for key in ["Deployment.apps", "StatefulSet.apps", "DaemonSet.apps"] {
        let api = api_for(conn, key, namespace)?;
        for obj in api.list(&ListParams::default()).await?.items {
            let name = obj.metadata.name.as_deref().unwrap_or_default();
            if let Some(reason) = replica_failure(key, &obj) {
                bail!("{namespace}/{name}: {reason}");
            }
            if !workload_ready(key, &obj) {
                if obj.data["spec"]["updateStrategy"]["type"] == "OnDelete" {
                    bail!("{namespace}/{name} uses OnDelete; replace its pods manually, then retry");
                }
                pending.push(format!("{namespace}/{name}: rollout is not ready"));
            }
        }
    }
    for pod in api_for(conn, "Pod", namespace)?
        .list(&ListParams::default())
        .await?
        .items
    {
        if matches!(pod.data["status"]["phase"].as_str(), Some("Succeeded" | "Failed")) {
            continue;
        }
        let Some(sidecar) = proxy(&pod) else { continue };
        let ready = pod.data["status"]["conditions"]
            .as_array()
            .is_some_and(|cs| cs.iter().any(|c| c["type"] == "Ready" && c["status"] == "True"));
        if pod.metadata.deletion_timestamp.is_some() || !ready || (!target.is_empty() && sidecar.version != target) {
            pending.push(format!(
                "{namespace}/{}: proxy {} is not ready on {target}",
                sidecar.pod, sidecar.version
            ));
        }
    }
    Ok(pending)
}

async fn wait_until_ready<F, Fut>(
    timeout: std::time::Duration,
    interval: std::time::Duration,
    mut check: F,
) -> Result<()>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<Vec<String>>>,
{
    let mut pending = Vec::new();
    let mut delay = interval;
    let max_delay = interval
        .saturating_mul(5)
        .min(std::time::Duration::from_secs(10))
        .max(interval);
    let result = tokio::time::timeout(timeout, async {
        loop {
            pending = check().await?;
            if pending.is_empty() {
                return Ok::<_, anyhow::Error>(());
            }
            tokio::time::sleep(delay).await;
            delay = delay.saturating_mul(2).min(max_delay);
        }
    })
    .await;
    match result {
        Ok(result) => result,
        Err(_) => bail!(
            "Timed out waiting for readiness. Check the cluster, then retry. {}",
            pending.iter().take(10).cloned().collect::<Vec<_>>().join("; ")
        ),
    }
}

/// A restart request alone is not completion. Wait for the controllers, ready pods, and
/// sidecar versions before another step is allowed to retire their old control plane.
/// Already-ready namespaces are skipped on subsequent ticks, and remaining namespaces are
/// checked with bounded concurrency to avoid overwhelming the API server.
async fn wait_for_namespaces(conn: Arc<Connection>, namespaces: &[String], target: &str) -> Result<String> {
    const MAX_CONCURRENCY: usize = 8;
    let remaining = std::sync::Arc::new(tokio::sync::Mutex::new(namespaces.to_vec()));
    wait_until_ready(
        std::time::Duration::from_secs(600),
        std::time::Duration::from_secs(2),
        || {
            let conn = conn.clone();
            let remaining = remaining.clone();
            async move {
                let batch_list = remaining.lock().await.clone();
                let mut still_pending_ns = Vec::new();
                let mut pending = Vec::new();
                for chunk in batch_list.chunks(MAX_CONCURRENCY) {
                    let mut set = tokio::task::JoinSet::new();
                    for ns in chunk {
                        let ns = ns.clone();
                        let conn = conn.clone();
                        let target = target.to_string();
                        set.spawn(async move {
                            let res = namespace_pending(&conn, &ns, &target).await;
                            (ns, res)
                        });
                    }
                    while let Some(joined) = set.join_next().await {
                        let (ns, res) = joined.context("namespace readiness task failed")?;
                        let ns_pending = res?;
                        if !ns_pending.is_empty() {
                            still_pending_ns.push(ns);
                            pending.extend(ns_pending);
                        }
                    }
                }
                *remaining.lock().await = still_pending_ns;
                Ok(pending)
            }
        },
    )
    .await?;
    Ok(format!("Rollouts and proxies are ready on {target}"))
}

/// What a re-check did about one workload that owns pods still on another version.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Outcome {
    /// Its pod template was bumped, so its pods are replaced.
    Restarted,
    /// A rollout is already under way; it is left to finish.
    Rolling,
    /// The controller cannot create its pods, so a restart would only add another failing ReplicaSet.
    /// Carries the reason the controller gave.
    Failing(String),
    /// Gone since it was listed, so its pods are going too.
    Gone,
    /// Its pods are not replaced by a restart (`OnDelete`), so they have to be deleted by hand.
    Manual,
}

/// The reason a Deployment's controller gives when it cannot create pods, if it has one.
fn replica_failure(key: &str, obj: &DynamicObject) -> Option<String> {
    if key != "Deployment.apps" {
        return None;
    }
    obj.data["status"]["conditions"]
        .as_array()?
        .iter()
        .find(|c| c["type"] == "ReplicaFailure" && c["status"] == "True")
        .map(|c| c["message"].as_str().unwrap_or("pods cannot be created").to_string())
}

/// Whether a Deployment, StatefulSet or DaemonSet is still replacing its pods. A restart that was
/// just sent shows here too, before the controller has seen it.
fn rollout_pending(key: &str, obj: &DynamicObject) -> bool {
    let status = &obj.data["status"];
    let generation = obj.metadata.generation.unwrap_or(0);
    if status["observedGeneration"].as_i64().unwrap_or(0) < generation {
        return true;
    }
    let want = obj.data["spec"]["replicas"].as_i64().unwrap_or(1);
    let updated = status["updatedReplicas"].as_i64().unwrap_or(0);
    match key {
        "Deployment.apps" => updated < want || status["replicas"].as_i64().unwrap_or(0) > updated,
        "StatefulSet.apps" => status["currentRevision"] != status["updateRevision"] || updated < want,
        "DaemonSet.apps" => {
            let desired = status["desiredNumberScheduled"].as_i64().unwrap_or(0);
            status["updatedNumberScheduled"].as_i64().unwrap_or(0) < desired
        }
        _ => false,
    }
}

fn is_not_found(e: &anyhow::Error) -> bool {
    e.downcast_ref::<kube::Error>()
        .is_some_and(|e| matches!(e, kube::Error::Api(status) if status.is_not_found()))
}

fn api_for(conn: &Connection, key: &str, namespace: &str) -> Result<kube::Api<DynamicObject>> {
    conn.api(key, Some(namespace))
        .with_context(|| format!("the cluster does not serve {key}"))
}

/// The workload a rollout restart reaches for this pod, as `(kind key, name)`: the Deployment above
/// its ReplicaSet, or the StatefulSet or DaemonSet itself. `None` for pods nothing restarts.
async fn rollout_owner(
    conn: &Connection,
    namespace: &str,
    pod: &DynamicObject,
    deployment_of: &mut BTreeMap<String, Option<String>>,
) -> Result<Option<(&'static str, String)>> {
    let Some(owner) = pod
        .metadata
        .owner_references
        .iter()
        .flatten()
        .find(|o| o.controller == Some(true))
    else {
        return Ok(None);
    };
    Ok(match owner.kind.as_str() {
        "StatefulSet" => Some(("StatefulSet.apps", owner.name.clone())),
        "DaemonSet" => Some(("DaemonSet.apps", owner.name.clone())),
        "ReplicaSet" => {
            if !deployment_of.contains_key(&owner.name) {
                let replica_set = api_for(conn, "ReplicaSet.apps", namespace)?
                    .get_opt(&owner.name)
                    .await?;
                let deployment = replica_set.and_then(|rs| {
                    rs.metadata
                        .owner_references
                        .iter()
                        .flatten()
                        .find(|o| o.controller == Some(true) && o.kind == "Deployment")
                        .map(|o| o.name.clone())
                });
                deployment_of.insert(owner.name.clone(), deployment);
            }
            deployment_of
                .get(&owner.name)
                .cloned()
                .flatten()
                .map(|name| ("Deployment.apps", name))
        }
        _ => None,
    })
}

/// Restarts one workload unless its rollout is already under way, which makes a repeat harmless.
async fn restart_unless_rolling(conn: Arc<Connection>, key: &str, namespace: &str, name: &str) -> Result<Outcome> {
    let Some(obj) = api_for(&conn, key, namespace)?.get_opt(name).await? else {
        return Ok(Outcome::Gone);
    };
    if obj.data["spec"]["updateStrategy"]["type"].as_str() == Some("OnDelete") {
        return Ok(Outcome::Manual);
    }
    if let Some(reason) = replica_failure(key, &obj) {
        return Ok(Outcome::Failing(reason));
    }
    if rollout_pending(key, &obj) {
        return Ok(Outcome::Rolling);
    }
    match ops::restart(conn, key.into(), namespace.into(), name.into()).await {
        Ok(()) => Ok(Outcome::Restarted),
        Err(e) if is_not_found(&e) => Ok(Outcome::Gone),
        Err(e) => Err(e),
    }
}

/// Finds the pods in the namespaces still on a version other than `target` and restarts the
/// workloads that own them, skipping any whose rollout is already running. Safe to repeat: a
/// second check while the first is still rolling out restarts nothing.
pub async fn recheck_restart(conn: Arc<Connection>, namespaces: Vec<String>, target: String) -> Result<String> {
    let mut lines = Vec::new();
    for namespace in &namespaces {
        let pods = api_for(&conn, "Pod", namespace)?
            .list(&ListParams::default())
            .await?
            .items;
        let mut deployment_of = BTreeMap::new();
        let mut outcomes: BTreeMap<(&'static str, String), Outcome> = BTreeMap::new();
        let mut stale = 0;
        let mut manual = Vec::new();
        for pod in &pods {
            // Finished or deleting pods are not serving traffic on any version.
            if pod.metadata.deletion_timestamp.is_some()
                || matches!(pod.data["status"]["phase"].as_str(), Some("Succeeded" | "Failed"))
            {
                continue;
            }
            let Some(sidecar) = proxy(pod) else { continue };
            if sidecar.version == target {
                continue;
            }
            stale += 1;
            let pod_name = sidecar.pod;
            let Some((key, workload)) = rollout_owner(&conn, namespace, pod, &mut deployment_of).await? else {
                manual.push(pod_name);
                continue;
            };
            let outcome = match outcomes.get(&(key, workload.clone())) {
                Some(outcome) => outcome.clone(),
                None => {
                    let outcome = restart_unless_rolling(conn.clone(), key, namespace, &workload).await?;
                    outcomes.insert((key, workload), outcome.clone());
                    outcome
                }
            };
            if outcome == Outcome::Manual {
                manual.push(pod_name);
            }
        }
        if stale == 0 {
            continue;
        }
        let restarted = outcomes.values().filter(|o| **o == Outcome::Restarted).count();
        let rolling = outcomes.values().filter(|o| **o == Outcome::Rolling).count();
        lines.push(format!(
            "{namespace}: {stale} pod{} on another version; {restarted} workload{} restarted, {rolling} already rolling out",
            if stale == 1 { "" } else { "s" },
            if restarted == 1 { "" } else { "s" },
        ));
        let failing: Vec<&String> = outcomes
            .values()
            .filter_map(|o| match o {
                Outcome::Failing(reason) => Some(reason),
                _ => None,
            })
            .collect();
        if let Some(reason) = failing.first() {
            lines.push(format!(
                "{namespace}: {} workload{} cannot create pods, so they were not restarted. The controller says: {reason}. Fix that, then roll out again.",
                failing.len(),
                if failing.len() == 1 { " is" } else { "s are" },
            ));
        }
        if !manual.is_empty() {
            let shown = manual.iter().take(5).cloned().collect::<Vec<_>>().join(", ");
            let more = manual.len().saturating_sub(5);
            let rest = if more > 0 {
                format!(" and {more} more")
            } else {
                String::new()
            };
            lines.push(format!(
                "{namespace}: no restart replaces {shown}{rest}; delete them by hand or they stay on the old version"
            ));
        }
    }
    if lines.is_empty() {
        return Ok(format!("Every proxy in these namespaces runs {target}."));
    }
    Ok(lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    fn release(name: &str, namespace: &str) -> ReleaseRef {
        ReleaseRef {
            name: name.into(),
            namespace: namespace.into(),
        }
    }

    fn helm_input(strategy: Strategy) -> PlanInput {
        PlanInput {
            strategy,
            driver: Driver::Helm,
            target_version: "1.31.3".into(),
            revision: "1-31-3".into(),
            old_revision: Some("default".into()),
            namespaces: vec!["shop".into()],
            relabel: vec!["shop".into()],
            base: Some(release("istio-base", "istio-system")),
            istiod: Some(release("istiod", "istio-system")),
            gateways: vec![release("istio-ingress", "istio-ingress")],
            old_istiod: Some(release("istiod", "istio-system")),
            ..PlanInput::default()
        }
    }

    fn commands(steps: &[Step]) -> Vec<String> {
        steps.iter().map(|s| s.action.command()).collect()
    }

    #[test]
    fn a_clean_uninstall_goes_from_gateways_to_the_base_chart() {
        let plane = |revision: &str, release: Option<ReleaseRef>| ControlPlane {
            revision: revision.into(),
            namespace: "istio-system".into(),
            version: "1.31.3".into(),
            ready: 1,
            replicas: 1,
            release,
        };
        let proxy = |namespace: &str| Proxy {
            namespace: namespace.into(),
            pod: format!("{namespace}-pod"),
            version: "1.31.3".into(),
            revision: "1-31-3".into(),
            cni: false,
        };
        let mesh = Mesh {
            planes: vec![
                plane("1-31-3", Some(release("istiod-1-31-3", "istio-system"))),
                plane("1-30-4", None),
            ],
            namespaces: vec![
                NamespaceInfo {
                    name: "shop".into(),
                    binding: Binding::Default,
                    revision: Some("1-31-3".into()),
                },
                NamespaceInfo {
                    name: "istio-system".into(),
                    binding: Binding::None,
                    revision: None,
                },
            ],
            proxies: vec![proxy("shop"), proxy("shop"), proxy("istio-system")],
            gateways: vec![release("ingress", "istio-system")],
            ..Mesh::default()
        };
        let chart = |name: &str, namespace: &str, chart: &str| Release {
            name: name.into(),
            namespace: namespace.into(),
            chart: chart.into(),
            revision: String::new(),
            updated: String::new(),
            status: String::new(),
            app_version: String::new(),
        };
        let releases = vec![
            chart("istio-base", "istio-system", "base-1.31.3"),
            chart("ingress", "istio-system", "gateway-1.31.3"),
            chart("istiod-1-31-3", "istio-system", "istiod-1.31.3"),
            chart("web", "shop", "gateway-1.2.0"),
            chart("redis", "shop", "redis-19.0.0"),
        ];
        let plan = uninstall_plan(&mesh, &releases);
        assert_eq!(plan.unlabel, ["shop"]);
        assert_eq!(plan.restart, ["shop"]);
        assert!(plan.purge);
        let names: Vec<&str> = plan.releases.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["ingress", "istiod-1-31-3", "istio-base"]);
    }

    #[test]
    fn only_istio_webhooks_are_swept_up() {
        assert!(istio_webhook("istio-sidecar-injector-1-31-3", &BTreeMap::new()));
        assert!(istio_webhook("anything", &labels(&[(REVISION_LABEL, "x")])));
        assert!(istio_webhook("istiod-default-validator", &BTreeMap::new()));
        assert!(!istio_webhook("cert-manager-webhook", &BTreeMap::new()));
    }

    #[test]
    fn revision_names_have_no_dots() {
        assert_eq!(revision_name("1.31.3"), "1-31-3");
        assert_eq!(revision_name("v1.31.3-rc.1"), "1-31-3");
        assert!(valid_revision("1-31-3"));
        assert!(valid_revision("canary"));
        assert!(!valid_revision("1.31.3"));
        assert!(!valid_revision("Canary"));
        assert!(!valid_revision("-x"));
        assert!(!valid_revision(""));
    }

    #[test]
    fn versions_are_read_from_images() {
        assert_eq!(image_version("docker.io/istio/pilot:1.24.0").as_deref(), Some("1.24.0"));
        assert_eq!(
            image_version("gcr.io/istio-release/proxyv2:1.24.0-distroless").as_deref(),
            Some("1.24.0")
        );
        assert_eq!(image_version("registry:5000/istio/pilot").as_deref(), None);
        assert_eq!(
            image_version("docker.io/istio/pilot:1.24.0@sha256:0f1e2d3c").as_deref(),
            Some("1.24.0")
        );
        assert_eq!(image_version("docker.io/istio/pilot@sha256:0f1e2d3c").as_deref(), None);
        assert_eq!(
            image_version("registry:5000/istio/pilot:1.20.1").as_deref(),
            Some("1.20.1")
        );
        assert_eq!(image_version("istio/pilot:latest"), None);
        assert_eq!(image_version("istio/pilot@sha256:abc"), None);
    }

    #[test]
    fn versions_compare_by_number() {
        assert_eq!(parse_version("1.24"), Some(Version::new(1, 24, 0)));
        assert_eq!(parse_version("v1.24.3"), Some(Version::new(1, 24, 3)));
        assert_eq!(parse_version("1.24.0-rc.1"), Some(Version::new(1, 24, 0)));
        assert_eq!(parse_version("latest"), None);
    }

    #[test]
    fn injection_label_wins_over_revision() {
        let both = labels(&[("istio-injection", "enabled"), ("istio.io/rev", "canary")]);
        assert_eq!(binding(&both), Binding::Default);
        assert_eq!(
            binding(&labels(&[("istio.io/rev", "canary")])),
            Binding::Revision("canary".into())
        );
        assert_eq!(binding(&labels(&[("istio-injection", "disabled")])), Binding::None);
        assert_eq!(binding(&labels(&[])), Binding::None);
    }

    #[test]
    fn tags_resolve_to_their_revision() {
        let tags = labels(&[("prod-stable", "1-30-1"), ("default", "1-30-1")]);
        assert_eq!(
            resolve_revision(&Binding::Revision("prod-stable".into()), &tags).as_deref(),
            Some("1-30-1")
        );
        assert_eq!(resolve_revision(&Binding::Default, &tags).as_deref(), Some("1-30-1"));
        assert_eq!(
            resolve_revision(&Binding::Default, &labels(&[])).as_deref(),
            Some("default")
        );
        assert_eq!(
            resolve_revision(&Binding::Revision("canary".into()), &tags).as_deref(),
            Some("canary")
        );
        assert_eq!(resolve_revision(&Binding::None, &tags), None);
    }

    #[test]
    fn in_place_moves_one_minor() {
        assert!(check_skew("1.30.2", "1.31.0", Strategy::InPlace).is_empty());
        assert!(check_skew("1.31.0", "1.30.5", Strategy::InPlace).is_empty());
        let far = check_skew("1.28.0", "1.30.0", Strategy::InPlace);
        assert_eq!(far.len(), 1);
        assert_eq!(far[0].severity, Severity::Error);
    }

    #[test]
    fn canary_may_skip_a_minor_but_not_much_more() {
        assert!(check_skew("1.28.0", "1.30.0", Strategy::Canary).is_empty());
        let far = check_skew("1.26.0", "1.30.0", Strategy::Canary);
        assert_eq!(far[0].severity, Severity::Warning);
        assert_eq!(
            check_skew("1.30.0", "1.30.0", Strategy::Canary)[0].severity,
            Severity::Warning
        );
        assert_eq!(
            check_skew("junk", "1.30.0", Strategy::Canary)[0].severity,
            Severity::Warning
        );
    }

    #[test]
    fn in_place_needs_an_unrevisioned_install() {
        let plane = |revision: &str, replicas| ControlPlane {
            revision: revision.into(),
            namespace: "istio-system".into(),
            version: "1.30.1".into(),
            ready: replicas,
            replicas,
            release: None,
        };
        let revisioned = check_install(Strategy::InPlace, &[plane("1-30-1", 2)]);
        assert!(revisioned.iter().any(|i| i.severity == Severity::Error));
        assert!(check_install(Strategy::Canary, &[plane("1-30-1", 1)]).is_empty());
        let single = check_install(Strategy::InPlace, &[plane("default", 1)]);
        assert_eq!(single.len(), 1);
        assert_eq!(single[0].severity, Severity::Warning);
        assert!(check_install(Strategy::InPlace, &[plane("default", 2)]).is_empty());
        assert!(check_install(Strategy::Canary, &[])[0].severity == Severity::Error);
    }

    #[test]
    fn in_place_with_helm_upgrades_each_release_then_restarts() {
        let steps = plan(&helm_input(Strategy::InPlace));
        assert_eq!(
            commands(&steps),
            vec![
                "istioctl x precheck",
                "helm upgrade istio-base istio-release/base -n istio-system --version 1.31.3 -f '<current values>' --wait --wait-for-jobs --timeout 10m",
                "helm upgrade istiod istio-release/istiod -n istio-system --version 1.31.3 -f '<current values>' --wait --wait-for-jobs --timeout 10m",
                "helm upgrade istio-ingress istio-release/gateway -n istio-ingress --version 1.31.3 -f '<current values>' --wait --wait-for-jobs --timeout 10m",
                "kubectl rollout restart deployment,statefulset,daemonset -n shop",
                "istioctl proxy-status",
            ]
        );
        assert!(!steps[0].destructive);
        assert!(steps[2].destructive);
    }

    #[test]
    fn in_place_with_istioctl_keeps_the_install_flags() {
        let input = PlanInput {
            driver: Driver::Istioctl,
            istioctl_args: vec![
                "-f".into(),
                "my overlay.yaml".into(),
                "--set".into(),
                "profile=demo".into(),
            ],
            namespaces: vec![],
            ..helm_input(Strategy::InPlace)
        };
        assert_eq!(
            commands(&plan(&input)),
            vec![
                "istioctl x precheck",
                "istioctl upgrade -f 'my overlay.yaml' --set profile=demo --readiness-timeout=10m -y"
            ]
        );
    }

    #[test]
    fn canary_with_helm_installs_beside_the_old_one() {
        let input = PlanInput {
            tag: "prod-canary".into(),
            ..helm_input(Strategy::Canary)
        };
        let steps = plan(&input);
        assert_eq!(
            commands(&steps),
            vec![
                "istioctl x precheck",
                "helm upgrade istio-base istio-release/base -n istio-system --version 1.31.3 -f '<current values>' --wait --wait-for-jobs --timeout 10m",
                "helm install istiod-1-31-3 istio-release/istiod -n istio-system --version 1.31.3 --set revision=1-31-3 --wait --wait-for-jobs --timeout 10m",
                "helm template istiod istio-release/istiod --version 1.31.3 -s templates/revision-tags-mwc.yaml --set revisionTags={prod-canary} --set revision=1-31-3 -n istio-system | kubectl apply -f -",
                "kubectl label namespace shop istio-injection- istio.io/rev=prod-canary --overwrite",
                "helm upgrade istio-ingress istio-release/gateway -n istio-ingress --version 1.31.3 -f '<current values>' --set revision=1-31-3 --wait --wait-for-jobs --timeout 10m",
                "kubectl rollout restart deployment,statefulset,daemonset -n shop",
                "istioctl proxy-status",
                "helm uninstall istiod -n istio-system --ignore-not-found --wait --timeout 10m",
            ]
        );
        // The new control plane is added; only removing the old one is destructive.
        assert!(!steps[2].destructive);
        assert!(steps.last().unwrap().destructive);
    }

    #[test]
    fn canary_without_a_tag_labels_with_the_revision() {
        let steps = plan(&helm_input(Strategy::Canary));
        assert!(
            commands(&steps)
                .contains(&"kubectl label namespace shop istio-injection- istio.io/rev=1-31-3 --overwrite".to_string())
        );
        assert!(!commands(&steps).iter().any(|c| c.contains("revision-tags-mwc")));
    }

    #[test]
    fn canary_with_istioctl_uses_install_and_tag_set() {
        let input = PlanInput {
            driver: Driver::Istioctl,
            tag: "prod-canary".into(),
            make_default: true,
            old_revision: Some("1-30-1".into()),
            ..helm_input(Strategy::Canary)
        };
        assert_eq!(
            commands(&plan(&input)),
            vec![
                "istioctl x precheck",
                "istioctl install --set revision=1-31-3 --readiness-timeout=10m -y",
                "istioctl tag set prod-canary --revision 1-31-3 --overwrite",
                "kubectl label namespace shop istio-injection- istio.io/rev=prod-canary --overwrite",
                "kubectl rollout restart deployment,statefulset,daemonset -n shop",
                "istioctl proxy-status",
                "istioctl uninstall --revision 1-30-1 -y",
                "istioctl tag set default --revision 1-31-3 --overwrite",
            ]
        );
    }

    #[test]
    fn canary_keeps_the_old_revision_when_none_is_given() {
        let input = PlanInput {
            old_revision: None,
            ..helm_input(Strategy::Canary)
        };
        assert!(!commands(&plan(&input)).iter().any(|c| c.contains("uninstall")));
    }

    #[test]
    fn default_revision_goes_through_the_base_chart_with_helm() {
        let input = PlanInput {
            make_default: true,
            old_revision: None,
            ..helm_input(Strategy::Canary)
        };
        assert!(commands(&plan(&input)).contains(
            &"helm upgrade istio-base istio-release/base -n istio-system --version 1.31.3 -f '<current values>' --set defaultRevision=1-31-3 --wait --wait-for-jobs --timeout 10m"
                .to_string()
        ));
    }

    #[test]
    fn promoting_moves_the_tag_then_restarts() {
        let steps = plan_promote(Driver::Istioctl, "prod-stable", "1-31-3", "1.31.3", &["shop".into()]);
        assert_eq!(
            commands(&steps),
            vec![
                "istioctl tag set prod-stable --revision 1-31-3 --overwrite",
                "kubectl rollout restart deployment,statefulset,daemonset -n shop",
                "istioctl proxy-status",
            ]
        );
        let steps = plan_promote(Driver::Helm, "prod-stable", "1-31-3", "1.31.3", &[]);
        assert_eq!(steps.len(), 1);
        assert!(steps[0].action.command().contains("revisionTags={prod-stable}"));
    }

    #[test]
    fn aborting_returns_namespaces_before_removing_the_canary() {
        let input = PlanInput {
            istiod: Some(release("istiod-1-31-3", "istio-system")),
            gateways: vec![release("istio-ingress-1-31-3", "istio-ingress")],
            move_tags: vec![],
            ..helm_input(Strategy::Canary)
        };
        assert_eq!(
            commands(&plan_abort(&input, "default")),
            vec![
                "kubectl label namespace shop istio.io/rev- istio-injection=enabled --overwrite",
                "helm upgrade istio-ingress-1-31-3 istio-release/gateway -n istio-ingress --version 1.31.3 -f '<current values>' --set revision= --wait --wait-for-jobs --timeout 10m",
                "kubectl rollout restart deployment,statefulset,daemonset -n shop",
                "istioctl proxy-status",
                "helm uninstall istiod-1-31-3 -n istio-system --ignore-not-found --wait --timeout 10m",
            ]
        );
        let input = PlanInput {
            driver: Driver::Istioctl,
            ..input
        };
        assert_eq!(
            commands(&plan_abort(&input, "default")).last().map(String::as_str),
            Some("istioctl uninstall --revision 1-31-3 -y")
        );
    }

    #[test]
    fn a_revision_in_use_is_reported() {
        let tags = labels(&[("prod-stable", "1-30-1")]);
        let namespaces = vec![
            ("shop".to_string(), Binding::Revision("prod-stable".into())),
            ("batch".to_string(), Binding::Revision("1-31-3".into())),
            ("off".to_string(), Binding::None),
        ];
        let proxies = vec!["1-30-1".to_string(), "1-30-1".to_string(), "1-31-3".to_string()];
        let reasons = revision_in_use("1-30-1", &tags, &namespaces, &proxies);
        assert_eq!(
            reasons,
            vec![
                "tag prod-stable points at it",
                "1 namespace still uses it",
                "2 proxies are connected to it"
            ]
        );
        assert!(revision_in_use("1-29-0", &tags, &namespaces, &proxies).is_empty());
    }

    fn object(value: serde_json::Value) -> Arc<DynamicObject> {
        Arc::new(serde_json::from_value(value).unwrap())
    }

    fn istiod(name: &str, rev: Option<&str>, image: &str, helm: bool) -> Arc<DynamicObject> {
        let mut labels = serde_json::json!({"app": "istiod"});
        if let Some(rev) = rev {
            labels["istio.io/rev"] = rev.into();
        }
        let annotations = if helm {
            serde_json::json!({"meta.helm.sh/release-name": name, "meta.helm.sh/release-namespace": "istio-system"})
        } else {
            serde_json::json!({})
        };
        object(serde_json::json!({
            "apiVersion": "apps/v1", "kind": "Deployment",
            "metadata": {"name": name, "namespace": "istio-system", "labels": labels, "annotations": annotations},
            "spec": {"replicas": 2, "template": {"spec": {"containers": [{"name": "discovery", "image": image}]}}},
            "status": {"readyReplicas": 1}
        }))
    }

    fn pod(ns: &str, name: &str, image: &str, rev: Option<&str>) -> Arc<DynamicObject> {
        let labels = rev.map_or(serde_json::json!({}), |r| serde_json::json!({"istio.io/rev": r}));
        object(serde_json::json!({
            "apiVersion": "v1", "kind": "Pod",
            "metadata": {"name": name, "namespace": ns, "labels": labels},
            "spec": {"containers": [{"name": "app", "image": "app:1"}, {"name": "istio-proxy", "image": image}]}
        }))
    }

    fn namespace(name: &str, labels: serde_json::Value) -> Arc<DynamicObject> {
        object(
            serde_json::json!({"apiVersion": "v1", "kind": "Namespace", "metadata": {"name": name, "labels": labels}}),
        )
    }

    #[test]
    fn the_mesh_is_read_from_the_cluster_objects() {
        let deployments = vec![
            istiod("istiod", None, "docker.io/istio/pilot:1.30.1", true),
            istiod(
                "istiod-1-31-3",
                Some("1-31-3"),
                "docker.io/istio/pilot:1.31.3-distroless",
                true,
            ),
            object(
                serde_json::json!({"apiVersion": "apps/v1", "kind": "Deployment", "metadata": {"name": "web", "namespace": "shop"}}),
            ),
        ];
        let webhooks = vec![
            object(
                serde_json::json!({"apiVersion": "admissionregistration.k8s.io/v1", "kind": "MutatingWebhookConfiguration",
                "metadata": {"name": "istio-revision-tag-prod", "labels": {"istio.io/tag": "prod", "istio.io/rev": "1-31-3"}}}),
            ),
            object(
                serde_json::json!({"apiVersion": "admissionregistration.k8s.io/v1", "kind": "MutatingWebhookConfiguration",
                "metadata": {"name": "istio-sidecar-injector-1-31-3", "labels": {"istio.io/rev": "1-31-3"}}}),
            ),
        ];
        let namespaces = vec![
            namespace("shop", serde_json::json!({"istio.io/rev": "prod"})),
            namespace("batch", serde_json::json!({"istio-injection": "enabled"})),
            namespace("plain", serde_json::json!({})),
            namespace("istio-ingress", serde_json::json!({})),
        ];
        let pods = vec![
            pod("shop", "web-1", "docker.io/istio/proxyv2:1.30.1", None),
            pod("shop", "web-2", "docker.io/istio/proxyv2:1.31.3", Some("1-31-3")),
            pod("istio-ingress", "gw-1", "docker.io/istio/proxyv2:1.30.1", None),
        ];
        let mesh = discover(&deployments, &webhooks, &namespaces, &pods);

        assert_eq!(mesh.planes.len(), 2);
        assert_eq!(mesh.plane("default").unwrap().version, "1.30.1");
        assert_eq!(mesh.plane("1-31-3").unwrap().version, "1.31.3");
        assert_eq!(mesh.plane("1-31-3").unwrap().ready, 1);
        assert_eq!(
            mesh.plane("1-31-3").unwrap().release.as_ref().unwrap().name,
            "istiod-1-31-3"
        );
        assert_eq!(mesh.driver(), Driver::Helm);
        assert_eq!(mesh.tags, labels(&[("prod", "1-31-3")]));

        let names: Vec<&str> = mesh.namespaces.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(
            names,
            ["batch", "istio-ingress", "shop"],
            "unbound namespaces without proxies are left out"
        );
        let shop = mesh.namespaces.iter().find(|n| n.name == "shop").unwrap();
        assert_eq!(
            shop.revision.as_deref(),
            Some("1-31-3"),
            "a tag is followed to its revision"
        );
        assert_eq!(mesh.proxy_versions("shop").get("1.30.1"), Some(&1));
        assert_eq!(mesh.proxy_versions("shop").get("1.31.3"), Some(&1));
        assert_eq!(
            mesh.in_use("default"),
            vec!["1 namespace still uses it", "2 proxies are connected to it"],
            "batch injects from default, and two proxies were injected by it"
        );
        assert_eq!(
            mesh.in_use("1-31-3"),
            vec![
                "tag prod points at it",
                "1 namespace still uses it",
                "1 proxy is connected to it"
            ]
        );
    }

    #[test]
    fn istioctl_installs_have_no_helm_release() {
        let mesh = discover(&[istiod("istiod", None, "istio/pilot:1.30.1", false)], &[], &[], &[]);
        assert_eq!(mesh.driver(), Driver::Istioctl);
    }

    #[test]
    fn helm_releases_are_found_by_chart() {
        let release = |name: &str, namespace: &str, chart: &str| Release {
            name: name.into(),
            namespace: namespace.into(),
            revision: "1".into(),
            updated: String::new(),
            status: "deployed".into(),
            chart: chart.into(),
            app_version: String::new(),
        };
        let mesh = discover(
            &[istiod("istiod", None, "istio/pilot:1.30.1", true)],
            &[],
            &[],
            &[pod("istio-ingress", "gw-1", "istio/proxyv2:1.30.1", None)],
        )
        .with_releases(&[
            release("istio-base", "istio-system", "base-1.30.1"),
            release("istiod", "istio-system", "istiod-1.30.1"),
            release("istio-ingress", "istio-ingress", "gateway-1.30.1"),
            release("other", "elsewhere", "gateway-9.9.9"),
        ]);
        assert_eq!(mesh.base.unwrap().name, "istio-base");
        assert_eq!(
            mesh.gateways.len(),
            1,
            "a gateway chart outside any proxy namespace is not Istio's"
        );
        assert_eq!(mesh.gateways[0].name, "istio-ingress");
    }

    fn helm_mesh() -> Mesh {
        discover(
            &[istiod("istiod", None, "docker.io/istio/pilot:1.30.1", true)],
            &[],
            &[
                namespace("shop", serde_json::json!({"istio-injection": "enabled"})),
                namespace("plain", serde_json::json!({})),
            ],
            &[pod("shop", "web-1", "istio/proxyv2:1.30.1", None)],
        )
        .with_releases(&[Release {
            name: "istio-base".into(),
            namespace: "istio-system".into(),
            revision: "1".into(),
            updated: String::new(),
            status: "deployed".into(),
            chart: "base-1.30.1".into(),
            app_version: String::new(),
        }])
    }

    fn severities(p: &Planned) -> Vec<Severity> {
        p.issues.iter().map(|i| i.severity).collect()
    }

    #[test]
    fn upgrade_picks_the_profile_the_running_components_show() {
        let mut mesh = helm_mesh();
        assert_eq!(mesh.driver(), Driver::Helm);
        assert_eq!(mesh.detected_profile(), Some("minimal"));
        assert_eq!(mesh.upgrade_profile(Driver::Helm), "");
        assert_eq!(Config::new(&mesh).profile, "");

        mesh.components.ingress = true;
        assert_eq!(mesh.detected_profile(), Some("default"));
        assert_eq!(Config::new(&mesh).profile, "default");

        mesh.components.egress = true;
        assert_eq!(mesh.detected_profile(), Some("demo"));
        assert_eq!(Config::new(&mesh).profile, "demo");

        mesh.components.ztunnel = true;
        assert_eq!(mesh.detected_profile(), Some("ambient"));
        assert_eq!(Config::new(&mesh).profile, "ambient");

        let plain = discover(
            &[istiod("istiod", None, "docker.io/istio/pilot:1.30.1", false)],
            &[],
            &[],
            &[],
        );
        assert_eq!(plain.detected_profile(), Some("minimal"));
        assert_eq!(Config::new(&plain).profile, "minimal");

        let empty = Mesh::default();
        assert_eq!(empty.detected_profile(), None);
        assert_eq!(empty.upgrade_profile(Driver::Istioctl), "");
        assert_eq!(Config::new(&empty).profile, "");
    }

    #[test]
    fn upgrade_overrides_keep_other_gateways_and_settings() {
        let mesh = helm_mesh();
        for mode in [Mode::Canary, Mode::InPlace] {
            let cfg = Config { mode, driver:Driver::Istioctl, version:"1.31.3".into(), revision:"1-31-3".into(),
                profile:"minimal".into(), ingress:Some(IngressService::ClusterIP),
                overlay:"spec:\n  components:\n    ingressGateways:\n      - name: internal\n        enabled: false\n      - name: istio-ingressgateway\n        k8s:\n          replicaCount: 3".into(),
                ..Config::new(&mesh) };
            let planned = cfg.plan(&mesh);
            assert!(!planned.blocked(), "{:?}", planned.issues);
            let yaml = planned
                .steps
                .iter()
                .find_map(|s| match &s.action {
                    Action::IstioctlApply { overlay, .. } => Some(overlay),
                    _ => None,
                })
                .unwrap();
            let doc: serde_json::Value = serde_yaml_ng::from_str(yaml).unwrap();
            assert_eq!(doc["spec"]["profile"], "minimal");
            let gateways = &doc["spec"]["components"]["ingressGateways"];
            assert_eq!(gateways[0]["enabled"], false);
            assert_eq!(gateways[1]["k8s"]["replicaCount"], 3);
            assert_eq!(gateways[1]["k8s"]["service"]["type"], "ClusterIP");
        }
    }

    #[test]
    fn gateway_type_only_changes_the_chosen_helm_release() {
        let mut mesh = helm_mesh();
        mesh.gateways = vec![release("public", "istio-system"), release("other", "istio-system")];
        let mut cfg = Config {
            mode: Mode::InPlace,
            version: "1.31.3".into(),
            profile: "demo".into(),
            ingress: Some(IngressService::NodePort),
            ..Config::new(&mesh)
        };
        assert!(cfg.plan(&mesh).blocked());
        cfg.ingress_release = Some(mesh.gateways[0].clone());
        let plan = cfg.plan(&mesh);
        assert!(!plan.blocked(), "{:?}", plan.issues);
        let commands: Vec<_> = plan.steps.iter().map(|s| s.action.command()).collect();
        assert!(
            commands
                .iter()
                .any(|c| c.contains("/istiod ") && c.contains("profile=demo"))
        );
        assert!(
            commands
                .iter()
                .any(|c| c.starts_with("helm upgrade public ") && c.contains("service.type=NodePort"))
        );
        assert!(
            commands
                .iter()
                .any(|c| c.starts_with("helm upgrade other ") && !c.contains("service.type"))
        );
    }

    #[test]
    fn flags_split_like_a_shell() {
        assert_eq!(
            split_args("-f \"my file.yaml\" --set a=b"),
            ["-f", "my file.yaml", "--set", "a=b"]
        );
        assert_eq!(split_args("  --set 'x=1 2'  "), ["--set", "x=1 2"]);
        assert_eq!(split_args("a \"\" b"), ["a", "", "b"]);
        assert!(split_args("   ").is_empty());
    }

    #[test]
    fn a_new_wizard_starts_on_the_namespaces_of_the_default_revision() {
        let mesh = helm_mesh();
        let cfg = Config::new(&mesh);
        assert_eq!(cfg.from, "default");
        assert_eq!(cfg.driver, Driver::Helm);
        assert_eq!(cfg.namespaces, ["shop"]);
    }

    #[test]
    fn the_wizard_needs_a_version_and_a_valid_revision() {
        let mesh = helm_mesh();
        let cfg = Config::new(&mesh);
        let planned = cfg.plan(&mesh);
        assert!(planned.blocked() && planned.steps.is_empty());

        let cfg = Config {
            version: "1.31.3".into(),
            revision: "1.31.3".into(),
            ..cfg
        };
        assert!(cfg.plan(&mesh).blocked(), "a revision can't contain dots");

        let cfg = Config {
            revision: revision_name("1.31.3"),
            ..cfg
        };
        let planned = cfg.plan(&mesh);
        assert!(!planned.blocked(), "{:?}", planned.issues);
        assert!(
            planned
                .steps
                .iter()
                .any(|s| { s.action.command().starts_with("helm install istiod-1-31-3 ") })
        );
        // The last step removes the old control plane, and says which revision must be unused first.
        let last = planned.steps.last().unwrap();
        assert_eq!(last.retires.as_deref(), Some("default"));
    }

    #[test]
    fn in_place_is_refused_more_than_one_minor_away() {
        let mesh = helm_mesh();
        let cfg = Config {
            mode: Mode::InPlace,
            version: "1.33.0".into(),
            ..Config::new(&mesh)
        };
        let planned = cfg.plan(&mesh);
        assert_eq!(severities(&planned), vec![Severity::Error]);
        let cfg = Config {
            version: "1.31.0".into(),
            ..cfg
        };
        assert!(!cfg.plan(&mesh).blocked());
    }

    #[test]
    fn helm_needs_a_helm_release_for_istiod() {
        let mesh = discover(&[istiod("istiod", None, "istio/pilot:1.30.1", false)], &[], &[], &[]);
        let cfg = Config {
            mode: Mode::InPlace,
            driver: Driver::Helm,
            version: "1.31.0".into(),
            ..Config::new(&mesh)
        };
        assert!(
            cfg.plan(&mesh)
                .issues
                .iter()
                .any(|i| i.message.contains("not a Helm release"))
        );
        let cfg = Config {
            driver: Driver::Istioctl,
            ..cfg
        };
        assert!(!cfg.plan(&mesh).blocked());
    }

    #[test]
    fn aborting_moves_back_only_the_gateways_the_canary_injects() {
        let mut mesh = helm_mesh();
        mesh.planes.push(ControlPlane {
            revision: "1-31-3".into(),
            namespace: "istio-system".into(),
            version: "1.31.3".into(),
            ready: 2,
            replicas: 2,
            release: Some(release("istiod-1-31-3", "istio-system")),
        });
        // Two gateways: one injected by the canary, one still by the old control plane.
        mesh.gateways = vec![
            release("istio-ingress", "istio-ingress"),
            release("istio-egress", "istio-ingress"),
        ];
        let proxy = |pod: &str, revision: &str| Proxy {
            namespace: "istio-ingress".into(),
            pod: pod.into(),
            version: "1.31.3".into(),
            revision: revision.into(),
            cni: false,
        };
        mesh.proxies = vec![
            proxy("istio-ingress-6d8f", "1-31-3"),
            proxy("istio-egress-77aa", "default"),
        ];
        let cfg = Config {
            mode: Mode::Abort,
            revision: "1-31-3".into(),
            from: "default".into(),
            namespaces: vec!["shop".into()],
            ..Config::new(&mesh)
        };
        let planned = cfg.plan(&mesh);
        let commands: Vec<String> = planned.steps.iter().map(|s| s.action.command()).collect();
        assert!(
            commands
                .iter()
                .any(|c| c.starts_with("helm upgrade istio-ingress istio-release/gateway")
                    && c.contains("--set revision= --wait"))
        );
        assert!(
            !commands.iter().any(|c| c.contains("istio-egress")),
            "that gateway was never moved"
        );
        assert_eq!(
            commands.last().unwrap(),
            "helm uninstall istiod-1-31-3 -n istio-system --ignore-not-found --wait --timeout 10m"
        );
        assert_eq!(planned.steps.last().unwrap().retires.as_deref(), Some("1-31-3"));
        let same = Config {
            from: "1-31-3".into(),
            ..cfg
        };
        assert!(same.plan(&mesh).blocked());
    }

    #[test]
    fn promoting_uses_the_version_of_the_target_revision() {
        let mut mesh = helm_mesh();
        mesh.planes.push(ControlPlane {
            revision: "1-31-3".into(),
            namespace: "istio-system".into(),
            version: "1.31.3".into(),
            ready: 2,
            replicas: 2,
            release: None,
        });
        let cfg = Config {
            mode: Mode::Promote,
            tag: "prod-stable".into(),
            revision: "1-31-3".into(),
            namespaces: vec!["shop".into()],
            ..Config::new(&mesh)
        };
        let planned = cfg.plan(&mesh);
        assert!(!planned.blocked());
        assert!(planned.steps[0].action.command().contains("--version 1.31.3"));
    }

    /// The shape of tagthai-dev: one revisioned istiod, installed by istioctl, with namespaces that
    /// follow the tag `stable` and one that names the revision itself.
    fn tagged_mesh() -> Mesh {
        discover(
            &[istiod(
                "istiod-1-30-4",
                Some("1-30-4"),
                "docker.io/istio/pilot:1.30.4",
                false,
            )],
            &[object(serde_json::json!({
                "apiVersion": "admissionregistration.k8s.io/v1", "kind": "MutatingWebhookConfiguration",
                "metadata": {"name": "istio-revision-tag-stable", "labels": {"istio.io/tag": "stable", "istio.io/rev": "1-30-4"}}}))],
            &[
                namespace("shop", serde_json::json!({"istio.io/rev": "stable"})),
                namespace("pay", serde_json::json!({"istio.io/rev": "stable"})),
                namespace("direct", serde_json::json!({"istio.io/rev": "1-30-4"})),
            ],
            &[],
        )
    }

    #[test]
    fn a_canary_moves_the_tag_the_namespaces_follow_instead_of_relabelling_them() {
        let mesh = tagged_mesh();
        let cfg = Config {
            driver: Driver::Istioctl,
            version: "1.31.3".into(),
            revision: "1-31-3".into(),
            overlay: "apiVersion: x\n".into(),
            ..Config::new(&mesh)
        };
        assert_eq!(cfg.move_tags, ["stable"]);
        assert_eq!(cfg.namespaces, ["direct", "pay", "shop"]);
        let planned = cfg.plan(&mesh);
        assert!(!planned.blocked(), "{:?}", planned.issues);
        assert_eq!(
            commands(&planned.steps),
            vec![
                "istioctl x precheck",
                "istioctl install -f '<install config>' --set revision=1-31-3 --readiness-timeout=10m -y",
                "istioctl tag set stable --revision 1-31-3 --overwrite",
                // Only the namespace that names the revision itself is relabelled.
                "kubectl label namespace direct istio-injection- istio.io/rev=1-31-3 --overwrite",
                "kubectl rollout restart deployment,statefulset,daemonset -n direct\nkubectl rollout restart deployment,statefulset,daemonset -n pay\nkubectl rollout restart deployment,statefulset,daemonset -n shop",
                "istioctl proxy-status",
                "istioctl uninstall --revision 1-30-4 -y",
            ]
        );
    }

    #[test]
    fn a_tag_left_in_place_has_its_namespaces_relabelled() {
        let mesh = tagged_mesh();
        let cfg = Config {
            driver: Driver::Istioctl,
            version: "1.31.3".into(),
            revision: "1-31-3".into(),
            move_tags: vec![],
            retire_old: false,
            ..Config::new(&mesh)
        };
        let planned = cfg.plan(&mesh);
        let relabel = planned
            .steps
            .iter()
            .find(|s| matches!(s.action, Action::Relabel { .. }))
            .unwrap();
        assert!(relabel.action.command().contains("namespace shop "));
        assert!(!commands(&planned.steps).iter().any(|c| c.contains("tag set")));
    }

    #[test]
    fn aborting_a_canary_moves_its_tags_back() {
        let mut mesh = tagged_mesh();
        mesh.planes.push(ControlPlane {
            revision: "1-31-3".into(),
            namespace: "istio-system".into(),
            version: "1.31.3".into(),
            ready: 1,
            replicas: 1,
            release: None,
        });
        mesh.tags.insert("stable".into(), "1-31-3".into());
        for n in &mut mesh.namespaces {
            n.revision = Some("1-31-3".into());
        }
        let cfg = Config {
            mode: Mode::Abort,
            driver: Driver::Istioctl,
            revision: "1-31-3".into(),
            from: "1-30-4".into(),
            ..Config::new(&mesh)
        };
        let mut cfg = cfg;
        cfg.reset_selection(&mesh);
        let planned = cfg.plan(&mesh);
        let commands = commands(&planned.steps);
        assert_eq!(commands[0], "istioctl tag set stable --revision 1-30-4 --overwrite");
        assert_eq!(commands.last().unwrap(), "istioctl uninstall --revision 1-31-3 -y");
    }

    #[test]
    fn the_install_values_of_a_mesh_are_kept_without_its_image_tag() {
        let stored = r#"{
            "cni": {"cniBinDir": "/home/kubernetes/bin"},
            "defaultRevision": "",
            "global": {"hub": "docker.io/istio", "platform": "gke", "tag": "1.30.4"},
            "meshConfig": {"holdApplicationUntilProxyStarts": true, "extensionProviders": [{"name": "ext-authz"}]},
            "revision": "1-30-4"
        }"#;
        let yaml = overlay_from_values(stored, "1-30-4").unwrap();
        let doc: serde_json::Value = serde_yaml_ng::from_str(&yaml).unwrap();
        assert_eq!(doc["kind"], "IstioOperator");
        assert_eq!(doc["spec"]["meshConfig"]["extensionProviders"][0]["name"], "ext-authz");
        assert_eq!(doc["spec"]["values"]["global"]["hub"], "docker.io/istio");
        assert_eq!(doc["spec"]["values"]["cni"]["cniBinDir"], "/home/kubernetes/bin");
        assert!(
            doc["spec"]["values"]["global"].get("tag").is_none(),
            "the new istioctl picks the image tag"
        );
        assert!(
            doc["spec"]["values"].get("revision").is_none(),
            "the plan sets the revision"
        );
        assert!(doc["spec"]["values"].get("defaultRevision").is_none());
        assert!(yaml.starts_with("# Rebuilt from the values-1-30-4 ConfigMap"));
        assert!(overlay_from_values("not json", "x").is_err());
        let only_tag = overlay_from_values(r#"{"global": {"tag": "1.30.4"}}"#, "x").unwrap();
        assert!(!only_tag.contains("values:"), "an emptied section is left out");
    }

    #[test]
    fn istioctl_without_an_install_config_warns_before_it_resets_settings() {
        let mesh = tagged_mesh();
        let cfg = Config {
            driver: Driver::Istioctl,
            version: "1.31.3".into(),
            revision: "1-31-3".into(),
            ..Config::new(&mesh)
        };
        assert!(
            cfg.plan(&mesh)
                .issues
                .iter()
                .any(|i| i.message.contains("No install configuration"))
        );
        let cfg = Config {
            overlay: "x".into(),
            ..cfg
        };
        assert!(
            !cfg.plan(&mesh)
                .issues
                .iter()
                .any(|i| i.message.contains("No install configuration"))
        );
    }

    #[test]
    fn a_long_list_of_namespaces_is_shortened_on_screen_but_not_when_copied() {
        let namespaces: Vec<String> = (0..10).map(|i| format!("ns{i}")).collect();
        let restart = Action::Restart { namespaces };
        let shown = restart.command();
        assert_eq!(shown.lines().count(), 4);
        assert!(shown.ends_with("# … and the same for 7 more namespaces"));
        assert_eq!(restart.full_command().lines().count(), 10);
    }

    #[test]
    fn namespaces_on_default_injection_move_by_label_unless_the_default_moves() {
        let mesh = helm_mesh(); // `shop` has istio-injection=enabled
        let cfg = Config {
            version: "1.31.3".into(),
            revision: "1-31-3".into(),
            ..Config::new(&mesh)
        };
        let relabels = |c: &Config| {
            commands(&c.plan(&mesh).steps)
                .into_iter()
                .filter(|c| c.starts_with("kubectl label"))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            relabels(&cfg),
            ["kubectl label namespace shop istio-injection- istio.io/rev=1-31-3 --overwrite"],
            "restarting alone would inject from the old default again"
        );
        let default = Config {
            make_default: true,
            ..cfg.clone()
        };
        assert_eq!(
            relabels(&default),
            relabels(&cfg),
            "default moves only after retirement, so namespaces must migrate first"
        );
    }

    #[test]
    fn a_tag_on_the_default_control_plane_has_no_chart_revision() {
        // `--set revision=default` renders a webhook for a service called istiod-default.
        let to_default = Action::HelmTag {
            tag: "stable".into(),
            revision: "default".into(),
            version: "1.30.3".into(),
            namespace: SYSTEM_NAMESPACE.into(),
        };
        assert!(
            to_default.command().contains("--set revision= -n istio-system"),
            "{}",
            to_default.command()
        );
        let to_rev = Action::HelmTag {
            tag: "stable".into(),
            revision: "1-31-3".into(),
            version: "1.31.3".into(),
            namespace: "custom-istio".into(),
        };
        assert!(to_rev.command().contains("--set revision=1-31-3 -n custom-istio"));
        assert_eq!(chart_revision("default"), "");
        assert_eq!(chart_revision("1-31-3"), "1-31-3");
    }

    #[test]
    fn making_the_default_with_helm_validates_and_injects_after_the_old_one_is_gone() {
        let input = PlanInput {
            make_default: true,
            ..helm_input(Strategy::Canary)
        };
        let commands = commands(&plan(&input));
        let at = |needle: &str| commands.iter().position(|c| c.contains(needle)).unwrap_or(usize::MAX);
        assert!(at("uninstall istiod") < at("defaultRevision=1-31-3"));
        assert!(at("defaultRevision=1-31-3") < at("revisionTags={default}"));
        assert!(
            commands
                .iter()
                .any(|c| c.contains("revisionTags={default} --set revision=1-31-3"))
        );
    }

    #[test]
    fn a_gateway_belongs_to_the_revision_that_injects_its_pods() {
        let proxy = |pod: &str, version: &str, revision: &str| Proxy {
            namespace: "gw".into(),
            pod: pod.into(),
            version: version.into(),
            revision: revision.into(),
            cni: false,
        };
        let mesh = Mesh {
            gateways: vec![release("ingress", "gw")],
            proxies: vec![
                proxy("ingress-5d4f", "1.30.3", "default"),
                proxy("ingress-extra-1", "1.31.3", "1-31-3"),
            ],
            ..Mesh::default()
        };
        // A pod belongs to a release by its name prefix. That is enough for pods named after their
        // release, but a longer release name sharing the prefix would be mistaken for it.
        assert_eq!(mesh.gateways_on("default").len(), 1);
        assert!(mesh.gateways_on("1-30-1").is_empty());
    }

    #[test]
    fn making_default_while_keeping_the_old_control_plane_is_flagged() {
        let mesh = helm_mesh();
        let cfg = Config {
            version: "1.31.3".into(),
            revision: "1-31-3".into(),
            make_default: true,
            retire_old: false,
            ..Config::new(&mesh)
        };
        assert!(
            cfg.plan(&mesh)
                .issues
                .iter()
                .any(|i| i.message.contains("Both control planes"))
        );
    }

    #[test]
    fn istioctl_must_match_the_target() {
        assert_eq!(client_mismatch("1.31.0", "1.31.3"), None);
        assert!(client_mismatch("1.30.2", "1.31.3").unwrap().contains("1.30.2"));
        assert_eq!(client_mismatch("dev", "1.31.3"), None);
        assert_eq!(
            client_version_from(r#"{"clientVersion":{"version":"1.31.3","revision":"x"}}"#).as_deref(),
            Some("1.31.3")
        );
        assert_eq!(client_version_from("not json"), None);
    }

    #[test]
    fn shell_words_are_quoted_when_needed() {
        assert_eq!(shell_word("a-b_c/d.e=f"), "a-b_c/d.e=f");
        assert_eq!(shell_word("my file"), "'my file'");
        assert_eq!(shell_word("it's"), "'it'\\''s'");
        assert_eq!(shell_word(""), "''");
    }

    fn cni_pod(ns: &str, name: &str, cni: bool) -> Arc<DynamicObject> {
        let init = if cni { "istio-validation" } else { "istio-init" };
        object(serde_json::json!({
            "apiVersion": "v1", "kind": "Pod",
            "metadata": {"name": name, "namespace": ns},
            "spec": {
                "initContainers": [{"name": init}],
                "containers": [{"name": "app", "image": "app:1"}, {"name": "istio-proxy", "image": "docker.io/istio/proxyv2:1.30.4"}]
            }
        }))
    }

    #[test]
    fn istio_cni_is_read_from_the_proxies_and_set_in_the_install_configuration() {
        let mesh = discover(
            &[istiod("istiod", None, "docker.io/istio/pilot:1.30.4", false)],
            &[],
            &[],
            &[cni_pod("shop", "a", true), cni_pod("shop", "b", false)],
        );
        assert_eq!((mesh.cni_proxies(), mesh.init_proxies()), (1, 1));
        assert!(mesh.uses_cni());

        // Turned off while the proxies use istio-cni: the plan is blocked until it is confirmed.
        let mut cfg = Config {
            mode: Mode::InPlace,
            driver: Driver::Istioctl,
            version: "1.31.4".into(),
            ..Config::new(&mesh)
        };
        assert!(cfg.cni);
        cfg.cni = false;
        let planned = cfg.plan(&mesh);
        assert!(planned.blocked());
        assert!(planned.issues.iter().any(|i| i.message.contains("istio-cni")));

        cfg.cni = true;
        let planned = cfg.plan(&mesh);
        assert!(!planned.blocked());
        let overlay = planned
            .steps
            .iter()
            .find_map(|s| match &s.action {
                Action::IstioctlApply { overlay, .. } => Some(overlay.clone()),
                _ => None,
            })
            .expect("an istioctl upgrade");
        let doc: serde_json::Value = serde_yaml_ng::from_str(&overlay).unwrap();
        assert_eq!(doc["spec"]["components"]["cni"]["enabled"], true);
    }

    #[test]
    fn the_overlay_gets_components_cni_and_keeps_its_comments_and_other_settings() {
        let kept = "# Rebuilt from values-1-30-4\n# note\napiVersion: install.istio.io/v1alpha1\nkind: IstioOperator\nspec:\n  values:\n    cni:\n      cniBinDir: /home/kubernetes/bin\n  components:\n    cni:\n      enabled: false\n";
        let on = overlay_with_cni(kept, true).unwrap();
        assert!(on.starts_with("# Rebuilt from values-1-30-4\n# note\n"));
        let doc: serde_json::Value = serde_yaml_ng::from_str(&on).unwrap();
        assert_eq!(doc["spec"]["components"]["cni"]["enabled"], true);
        assert_eq!(doc["spec"]["values"]["cni"]["cniBinDir"], "/home/kubernetes/bin");

        let off = overlay_with_cni(kept, false).unwrap();
        let doc: serde_json::Value = serde_yaml_ng::from_str(&off).unwrap();
        assert_eq!(doc["spec"]["components"]["cni"]["enabled"], false);

        let fresh: serde_json::Value = serde_yaml_ng::from_str(&overlay_with_cni("", true).unwrap()).unwrap();
        assert_eq!(fresh["spec"]["components"]["cni"]["enabled"], true);
        assert_eq!(overlay_with_cni("", false).unwrap(), "");
        assert!(overlay_with_cni("spec: [", true).is_err());
    }

    #[test]
    fn a_namespace_is_labelled_for_its_target_and_read_back_from_its_labels() {
        let to_rev = label_patch(&Target::Revision("1-31-4".into()));
        assert_eq!(to_rev["metadata"]["labels"]["istio.io/rev"], "1-31-4");
        assert!(to_rev["metadata"]["labels"]["istio-injection"].is_null());

        let on_default = label_patch(&Target::Default);
        assert_eq!(on_default["metadata"]["labels"]["istio-injection"], "enabled");
        assert!(on_default["metadata"]["labels"]["istio.io/rev"].is_null());

        assert_eq!(
            target_of(&labels(&[("istio.io/rev", "stable")])),
            Some(Target::Revision("stable".into()))
        );
        assert_eq!(
            target_of(&labels(&[("istio-injection", "enabled")])),
            Some(Target::Default)
        );
        assert_eq!(
            target_of(&labels(&[("istio-injection", "disabled")])),
            Some(Target::Disabled)
        );
        assert_eq!(target_of(&labels(&[("team", "x")])), None);
    }

    fn workload(status: serde_json::Value, generation: i64, replicas: i64) -> DynamicObject {
        serde_json::from_value(serde_json::json!({
            "apiVersion": "apps/v1", "kind": "Deployment",
            "metadata": {"name": "web", "namespace": "shop", "generation": generation},
            "spec": {"replicas": replicas, "updateStrategy": {"type": "RollingUpdate"}},
            "status": status
        }))
        .unwrap()
    }

    #[test]
    fn a_settled_workload_has_no_rollout_pending_and_one_being_replaced_does() {
        let settled = workload(
            serde_json::json!({"observedGeneration": 3, "replicas": 2, "updatedReplicas": 2}),
            3,
            2,
        );
        assert!(!rollout_pending("Deployment.apps", &settled));

        // A restart just sent: the controller has not seen the new generation yet.
        let unseen = workload(
            serde_json::json!({"observedGeneration": 2, "replicas": 2, "updatedReplicas": 2}),
            3,
            2,
        );
        assert!(rollout_pending("Deployment.apps", &unseen));

        // Old pods still running next to the new ones.
        let mid = workload(
            serde_json::json!({"observedGeneration": 3, "replicas": 3, "updatedReplicas": 2}),
            3,
            2,
        );
        assert!(rollout_pending("Deployment.apps", &mid));

        let sts = workload(
            serde_json::json!({"observedGeneration": 1, "currentRevision": "a", "updateRevision": "b", "updatedReplicas": 1}),
            1,
            2,
        );
        assert!(rollout_pending("StatefulSet.apps", &sts));

        let ds = workload(
            serde_json::json!({"observedGeneration": 1, "desiredNumberScheduled": 3, "updatedNumberScheduled": 1}),
            1,
            0,
        );
        assert!(rollout_pending("DaemonSet.apps", &ds));
    }

    #[test]
    fn making_default_migrates_namespaces_before_retirement() {
        let mut mesh = helm_mesh();
        let cfg = Config {
            version: "1.31.3".into(),
            revision: "1-31-3".into(),
            make_default: true,
            ..Config::new(&mesh)
        };
        let planned = cfg.plan(&mesh);
        assert!(!planned.blocked());
        let retire = planned
            .steps
            .iter()
            .position(|s| s.retires.as_deref() == Some("default"))
            .unwrap();
        let relabel = planned
            .steps
            .iter()
            .position(|s| matches!(s.action, Action::Relabel { .. }))
            .unwrap();
        let restart = planned
            .steps
            .iter()
            .position(|s| matches!(s.action, Action::Restart { .. }))
            .unwrap();
        let make_default = planned
            .steps
            .iter()
            .position(|s| s.title.ends_with(": injection"))
            .unwrap();
        assert!(relabel < restart && restart < retire && retire < make_default);
        // Once these migrations finish, the runtime retirement guard must be satisfiable.
        mesh.namespaces[0].binding = Binding::Revision(cfg.revision.clone());
        mesh.namespaces[0].revision = Some(cfg.revision.clone());
        mesh.proxies[0].revision = cfg.revision.clone();
        assert!(mesh.in_use("default").is_empty());
    }

    #[test]
    fn abort_relabels_default_namespaces_when_the_tag_is_left_in_place() {
        let mut mesh = tagged_mesh();
        let mut canary = mesh.planes[0].clone();
        canary.revision = "1-31-3".into();
        canary.version = "1.31.3".into();
        mesh.planes.push(canary);
        mesh.tags.insert("default".into(), "1-31-3".into());
        mesh.namespaces = vec![NamespaceInfo {
            name: "shop".into(),
            binding: Binding::Default,
            revision: Some("1-31-3".into()),
        }];
        let mut cfg = Config {
            mode: Mode::Abort,
            revision: "1-31-3".into(),
            from: "1-30-4".into(),
            ..Config::new(&mesh)
        };
        cfg.reset_selection(&mesh);
        cfg.move_tags.clear();
        assert_eq!(cfg.relabel(&mesh), ["shop"]);
        let blocked = cfg.plan(&mesh);
        assert!(
            blocked.blocked(),
            "a tag left on the canary must be caught before running"
        );
        assert!(blocked.issues.iter().any(|i| i.message.contains("Select these tags")));
        cfg.move_tags.push("default".into());
        assert!(!cfg.plan(&mesh).blocked());
        assert_eq!(cfg.target_version(&mesh), "1.30.4");
    }

    #[test]
    fn a_new_default_moves_an_existing_default_tag_even_if_unchecked() {
        let mesh = tagged_mesh();
        let mut mesh = mesh;
        mesh.tags.insert("default".into(), "1-30-4".into());
        let cfg = Config {
            version: "1.31.3".into(),
            revision: "1-31-3".into(),
            make_default: true,
            move_tags: vec!["stable".into()],
            ..Config::new(&mesh)
        };
        let planned = cfg.plan(&mesh);
        assert!(!planned.blocked());
        let move_default = planned
            .steps
            .iter()
            .position(|s| s.title == "Move tag default to 1-31-3")
            .unwrap();
        let retire = planned.steps.iter().position(|s| s.retires.is_some()).unwrap();
        assert!(move_default < retire);
    }

    #[test]
    fn updated_replicas_are_not_ready_until_the_workload_is_healthy() {
        let mut deployment = workload(
            serde_json::json!({
                "observedGeneration": 3, "replicas": 2, "updatedReplicas": 2,
                "readyReplicas": 1, "availableReplicas": 1,
            }),
            3,
            2,
        );
        assert!(!workload_ready("Deployment.apps", &deployment));
        deployment.data["status"]["readyReplicas"] = 2.into();
        deployment.data["status"]["availableReplicas"] = 2.into();
        assert!(workload_ready("Deployment.apps", &deployment));
        deployment.metadata.generation = Some(4);
        assert!(!workload_ready("Deployment.apps", &deployment));
        let sts = workload(
            serde_json::json!({"observedGeneration": 1, "updatedReplicas": 2,
            "currentRevision": "b", "updateRevision": "b", "readyReplicas": 1}),
            1,
            2,
        );
        assert!(!workload_ready("StatefulSet.apps", &sts));
        let ds = workload(
            serde_json::json!({"observedGeneration": 1, "desiredNumberScheduled": 2,
            "updatedNumberScheduled": 2, "numberReady": 2, "numberAvailable": 1}),
            1,
            0,
        );
        assert!(!workload_ready("DaemonSet.apps", &ds));
    }

    #[tokio::test]
    async fn readiness_waits_for_completion_and_propagates_timeouts_and_failures() {
        use std::time::Duration;
        let mut attempts = 0;
        wait_until_ready(Duration::from_secs(1), Duration::from_millis(1), || {
            attempts += 1;
            let pending = if attempts < 3 {
                vec!["istiod starting".into()]
            } else {
                vec![]
            };
            async move { Ok(pending) }
        })
        .await
        .unwrap();
        assert_eq!(attempts, 3);
        let timeout = wait_until_ready(Duration::from_millis(20), Duration::from_millis(1), || async {
            Ok(vec!["shop/web: rollout is not ready".into()])
        })
        .await
        .unwrap_err()
        .to_string();
        assert!(timeout.contains("Timed out") && timeout.contains("shop/web"));
        let failure = wait_until_ready(Duration::from_secs(1), Duration::from_millis(1), || async {
            anyhow::bail!("API access denied")
        })
        .await
        .unwrap_err()
        .to_string();
        assert_eq!(failure, "API access denied");
    }

    #[test]
    fn finished_job_proxies_do_not_block_retiring_a_revision() {
        let live = pod("shop", "job-1", "istio/proxyv2:1.30.4", Some("1-30-4"));
        assert!(proxy(&live).is_some());
        for phase in ["Succeeded", "Failed"] {
            let mut finished = (*live).clone();
            finished.data["status"] = serde_json::json!({"phase": phase});
            assert!(proxy(&finished).is_none());
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn helm_execution_uses_reviewed_values_without_reading_them_again() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!(
            "kaleido-reviewed-values-{}",
            jiff::Timestamp::now().as_nanosecond()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let binary = dir.join("helm");
        std::fs::write(
            &binary,
            r#"#!/bin/sh
case "$1" in
  repo) printf '[{"name":"istio-release","url":"https://blob.istio.io/istio-release/charts"}]' ;;
  list) printf '[]' ;;
  install|upgrade)
    while [ "$#" -gt 0 ]; do
      if [ "$1" = '-f' ]; then shift; cat "$1"; exit 0; fi
      shift
    done
    exit 1 ;;
  *) echo 'Unexpected values read' >&2; exit 1 ;;
esac
"#,
        )
        .unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
        let conn = Arc::new(
            Connection::offline(
                crate::demo::entry(),
                "test",
                BTreeMap::new(),
                Default::default(),
                Default::default(),
                eframe::egui::Context::default(),
            )
            .unwrap(),
        );
        let helm = Helm {
            binary: binary.to_string_lossy().into(),
            entry: None,
        };
        let cli = Istioctl {
            binary: "unused".into(),
            auto: false,
            entry: None,
        };
        let reviewed = "meshConfig:\n  holdApplicationUntilProxyStarts: true\n".to_string();
        let release = release("istiod", "mesh");
        for action in [
            Action::HelmUpgrade {
                release: release.clone(),
                chart: chart("istiod"),
                version: "1.31.4".into(),
                set: vec![],
                values: Some(reviewed.clone()),
            },
            Action::HelmInstall {
                release: release.clone(),
                chart: chart("istiod"),
                version: "1.31.4".into(),
                set: vec![],
                values_from: Some(release.clone()),
                values: Some(reviewed.clone()),
            },
        ] {
            let output = run_step(action, "1.31.4".into(), helm.clone(), cli.clone(), conn.clone())
                .await
                .unwrap();
            assert_eq!(output, reviewed);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn istioctl_conflict_check_parses_flags_instead_of_substrings() {
        assert!(!istioctl_conflicts(
            &split_args("-f /tmp/profile=custom.yaml --set meshConfig.accessLogFile=/dev/stdout"),
            true,
            true
        ));
        assert!(istioctl_conflicts(&split_args("--set profile=demo"), true, false));
        assert!(istioctl_conflicts(&split_args("-s profile=minimal"), true, false));
        assert!(istioctl_conflicts(&split_args("--profile=ambient"), true, false));
        assert!(istioctl_conflicts(&split_args("--profile default"), true, false));
        assert!(istioctl_conflicts(
            &split_args("--set=components.ingressGateways[0].enabled=true"),
            false,
            true
        ));
        assert!(!istioctl_conflicts(
            &split_args("--set components.egressGateways[0].enabled=true"),
            false,
            true
        ));
    }

    #[test]
    fn helm_abort_and_promote_require_a_known_target_version() {
        let mut mesh = helm_mesh();
        mesh.planes[0].version.clear();
        mesh.planes.push(ControlPlane {
            revision: "1-31-3".into(),
            namespace: "istio-system".into(),
            version: "1.31.3".into(),
            ready: 2,
            replicas: 2,
            release: Some(release("istiod-1-31-3", "istio-system")),
        });
        let abort = Config {
            mode: Mode::Abort,
            driver: Driver::Helm,
            revision: "1-31-3".into(),
            from: "default".into(),
            ..Config::new(&mesh)
        };
        assert!(abort.plan(&mesh).blocked());
        let promote = Config {
            mode: Mode::Promote,
            driver: Driver::Helm,
            tag: "prod".into(),
            revision: "default".into(),
            ..Config::new(&mesh)
        };
        assert!(promote.plan(&mesh).blocked());
    }

    #[test]
    fn helm_tag_deserializes_without_namespace_and_defaults_to_istio_system() {
        let json = serde_json::json!({
            "HelmTag": {
                "tag": "stable",
                "revision": "1-31-4",
                "version": "1.31.4"
            }
        });
        let action: Action = serde_json::from_value(json).unwrap();
        assert_eq!(
            action,
            Action::HelmTag {
                tag: "stable".into(),
                revision: "1-31-4".into(),
                version: "1.31.4".into(),
                namespace: SYSTEM_NAMESPACE.into(),
            }
        );
    }

    #[test]
    fn plan_promote_in_uses_the_control_plane_namespace() {
        let steps = plan_promote_in(Driver::Helm, "stable", "1-31-4", "1.31.4", "mesh-cp", &["shop".into()]);
        assert!(steps[0].action.command().contains("-n mesh-cp"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn ensure_repo_caches_verified_helm_binary_when_refresh_is_false() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("kaleido-repo-cache-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let count_file = dir.join("calls");
        let binary = dir.join("helm");
        let script = format!(
            "#!/bin/sh\necho x >> '{}'\nif [ \"$1\" = \"repo\" ] && [ \"$2\" = \"list\" ]; then\n  echo '[{{\"name\":\"{REPO_NAME}\",\"url\":\"{REPO_URL}\"}}]' \nfi\n",
            count_file.display()
        );
        std::fs::write(&binary, script).unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        let helm = Helm {
            binary: binary.to_string_lossy().into(),
            entry: None,
        };
        ensure_repo(&helm, false).await.unwrap();
        let after_first = std::fs::read_to_string(&count_file).unwrap().lines().count();
        ensure_repo(&helm, false).await.unwrap();
        let after_second = std::fs::read_to_string(&count_file).unwrap().lines().count();
        assert_eq!(after_first, after_second, "second non-refresh call should hit cache");
        ensure_repo(&helm, true).await.unwrap();
        let after_refresh = std::fs::read_to_string(&count_file).unwrap().lines().count();
        assert!(after_refresh > after_second, "refresh=true should bypass cache");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn istioctl_check_version_reports_mismatch_missing_and_empty_targets() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("kaleido-ic-check-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let binary = dir.join("istioctl");
        let script = "#!/bin/sh\necho '{\"clientVersion\":{\"version\":\"1.30.4\"}}'\n";
        std::fs::write(&binary, script).unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        let cli = Istioctl {
            binary: binary.to_string_lossy().into(),
            auto: false,
            entry: None,
        };
        assert!(cli.check_version("").await.is_none());
        assert!(cli.check_version("not-a-version").await.is_none());
        assert!(cli.check_version("1.30.9").await.is_none());
        assert!(cli.check_version("1.31.4").await.unwrap().contains("1.30.4"));
        let missing = Istioctl {
            binary: dir.join("missing").to_string_lossy().into(),
            auto: false,
            entry: None,
        };
        assert!(missing.check_version("1.31.4").await.unwrap().contains("Could not run"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn workload_ready_and_replica_failure_handle_all_workload_kinds() {
        let sts: DynamicObject = serde_json::from_value(serde_json::json!({
            "apiVersion": "apps/v1",
            "kind": "StatefulSet",
            "metadata": {"name": "db", "generation": 2},
            "spec": {"replicas": 2},
            "status": {
                "observedGeneration": 2,
                "currentRevision": "rev-1",
                "updateRevision": "rev-1",
                "updatedReplicas": 2,
                "readyReplicas": 2
            }
        }))
        .unwrap();
        assert!(workload_ready("StatefulSet.apps", &sts));
        assert!(replica_failure("StatefulSet.apps", &sts).is_none());

        let ds: DynamicObject = serde_json::from_value(serde_json::json!({
            "apiVersion": "apps/v1",
            "kind": "DaemonSet",
            "metadata": {"name": "agent", "generation": 1},
            "status": {
                "observedGeneration": 1,
                "desiredNumberScheduled": 3,
                "updatedNumberScheduled": 3,
                "numberReady": 3,
                "numberAvailable": 3
            }
        }))
        .unwrap();
        assert!(workload_ready("DaemonSet.apps", &ds));
        assert!(!workload_ready("Job.batch", &ds));

        let failed_dep: DynamicObject = serde_json::from_value(serde_json::json!({
            "apiVersion": "apps/v1",
            "kind": "Deployment",
            "metadata": {"name": "web", "generation": 1},
            "spec": {"replicas": 1},
            "status": {
                "observedGeneration": 1,
                "conditions": [
                    {"type": "ReplicaFailure", "status": "True", "message": "quota exceeded"}
                ]
            }
        }))
        .unwrap();
        assert_eq!(
            replica_failure("Deployment.apps", &failed_dep).as_deref(),
            Some("quota exceeded")
        );
    }

    #[test]
    fn status_json_reports_outdated_proxies_and_enum_labels_are_readable() {
        let mut mesh = helm_mesh();
        mesh.proxies.push(Proxy {
            namespace: "shop".into(),
            pod: "web-1".into(),
            version: "1.29.0".into(),
            revision: "default".into(),
            cni: false,
        });
        let report = status_json(&mesh);
        assert_eq!(report["outdated_proxies"].as_array().unwrap().len(), 1);
        assert_eq!(report["outdated_proxies"][0]["version"], "1.29.0");
        assert_eq!(report["truncated"], false);

        assert_eq!(Strategy::InPlace.label(), "In-place");
        assert_eq!(Strategy::Canary.label(), "Canary");
        assert_eq!(Driver::Helm.label(), "Helm");
        assert_eq!(Driver::Istioctl.label(), "istioctl");
        for mode in Mode::ALL {
            assert!(!mode.label().is_empty());
            assert!(!mode.summary().is_empty());
        }
        assert!(Mode::Abort.unavailable(&mesh).is_some());
        assert_eq!(IngressService::LoadBalancer.name(), "LoadBalancer");
        assert_eq!(IngressService::ClusterIP.name(), "ClusterIP");
        assert_eq!(IngressService::NodePort.name(), "NodePort");
    }

    #[test]
    fn overlay_with_cni_handles_empty_yaml_and_preserves_header_comments() {
        assert_eq!(overlay_with_cni("", false).unwrap(), "");
        let created = overlay_with_cni("", true).unwrap();
        assert!(created.contains("enabled: true"));
        let commented = "# keep me\napiVersion: install.istio.io/v1alpha1\nkind: IstioOperator\nspec: {}\n";
        let updated = overlay_with_cni(commented, true).unwrap();
        assert!(updated.starts_with("# keep me\n"));
        assert!(updated.contains("enabled: true"));
        assert!(overlay_with_cni("not: [valid", true).is_err());
    }

    #[test]
    fn join_output_and_removal_action_cover_all_branches() {
        assert_eq!(join_output(b"out\n", b""), "out");
        assert_eq!(join_output(b"", b"err\n"), "err");
        assert_eq!(join_output(b"out", b"err"), "out\nerr");

        let helm_plane = ControlPlane {
            revision: "1-31-4".into(),
            namespace: "istio-system".into(),
            version: "1.31.4".into(),
            ready: 1,
            replicas: 1,
            release: Some(release("istiod-1-31-4", "istio-system")),
        };
        assert!(removal_action(&helm_plane).command().starts_with("helm uninstall"));

        let ic_plane = ControlPlane {
            release: None,
            ..helm_plane
        };
        assert_eq!(
            removal_action(&ic_plane).command(),
            "istioctl uninstall --revision 1-31-4 -y"
        );

        let single_mesh = Mesh {
            planes: vec![ic_plane.clone()],
            ..Mesh::default()
        };
        assert!(removal_blocker(&single_mesh, &ic_plane).is_some());
    }

    #[test]
    fn is_not_found_detects_kube_404_and_ignores_other_errors() {
        let not_found = anyhow::Error::new(kube::Error::Api(Box::new(
            kube::core::Status::failure("not found", "NotFound").with_code(404),
        )));
        assert!(is_not_found(&not_found));
        assert!(!is_not_found(&anyhow::anyhow!("boom")));
    }
}
