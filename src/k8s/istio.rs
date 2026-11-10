//! Istio upgrades: how a mesh is installed, and the ordered steps that move it to another version.
//!
//! Everything here is plain data and pure functions, so the plans can be tested without a cluster.
//! The steps follow <https://istio.io/latest/docs/setup/upgrade/>: in-place, and canary with
//! revisions and revision tags. The UI shows each step's [`Action::command`] and runs the step.

use std::collections::BTreeMap;
use std::sync::Arc;

use anyhow::{Context as _, Result, bail};
use kube::api::DynamicObject;
use semver::Version;
use tokio::process::Command;

use super::conn::Connection;
use super::helm::{Helm, Release, split_chart};
use super::ops;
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
#[derive(Debug, Clone, PartialEq, Eq)]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    /// Something to input before there is a plan; not an error yet.
    Pending,
    Warning,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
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
        }
    }
}

/// What one step does when it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Runs the program with these arguments as they are.
    Cli(Tool, Vec<String>),
    /// `helm upgrade` of an existing release to the target chart version, with its current values.
    HelmUpgrade {
        release: ReleaseRef,
        chart: String,
        version: String,
        set: Vec<String>,
    },
    /// `helm install` of a new release, starting from the values of `values_from`.
    HelmInstall {
        release: ReleaseRef,
        chart: String,
        version: String,
        set: Vec<String>,
        values_from: Option<ReleaseRef>,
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
    },
    /// Points namespaces at a revision or tag and drops `istio-injection`.
    Relabel { namespaces: Vec<String>, target: String },
    /// `kubectl rollout restart` of every workload in the namespaces, so sidecars are injected anew.
    Restart { namespaces: Vec<String> },
    /// Reads back which proxies run which version.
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
                    "<current values>".into(),
                ];
                for s in set {
                    args.extend(["--set".into(), s.clone()]);
                }
                shell_line("helm", &args)
            }
            Action::HelmInstall {
                release,
                chart,
                version,
                set,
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
                for s in set {
                    args.extend(["--set".into(), s.clone()]);
                }
                shell_line("helm", &args)
            }
            Action::IstioctlApply { verb, args, overlay } => {
                let mut all = vec![verb.clone()];
                if !overlay.trim().is_empty() {
                    all.extend(["-f".into(), INSTALL_CONFIG.into()]);
                }
                all.extend(args.iter().cloned());
                all.push("-y".into());
                shell_line("istioctl", &all)
            }
            Action::HelmTag { tag, revision, version } => {
                let revision = chart_revision(revision);
                format!(
                    "helm template istiod {REPO_NAME}/istiod --version {version} -s templates/revision-tags-mwc.yaml --set revisionTags={{{tag}}} --set revision={revision} -n {SYSTEM_NAMESPACE} | kubectl apply -f -"
                )
            }
            Action::Relabel { namespaces, target } => per_namespace(namespaces, limit, |ns| {
                format!("kubectl label namespace {ns} {INJECTION_LABEL}- {REVISION_LABEL}={target} --overwrite")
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

#[derive(Debug, Clone, PartialEq, Eq)]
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

fn plan_in_place(input: &PlanInput) -> Vec<Step> {
    let version = input.target_version.clone();
    let mut steps = vec![precheck()];
    match input.driver {
        Driver::Helm => {
            let upgrade = |release: &ReleaseRef, chart_name: &str| Action::HelmUpgrade {
                release: release.clone(),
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
            if let Some(istiod) = &input.istiod {
                steps.push(destructive(
                    "Upgrade istiod",
                    "Replaces the control plane with the new version, keeping the release's values.",
                    upgrade(istiod, "istiod"),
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
                        chart: chart("base"),
                        version: version.clone(),
                        set: Vec::new(),
                    },
                ));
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
                        namespace,
                    },
                    chart: chart("istiod"),
                    version: version.clone(),
                    set: vec![format!("revision={revision}")],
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
    for tag in &input.move_tags {
        steps.push(destructive(
            &format!("Move tag {tag} to {revision}"),
            "Namespaces on this tag get the new revision the next time their pods are created, with no relabelling.",
            move_tag_action(input.driver, tag, &revision, &version),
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
    restart_and_verify(input, &mut steps);
    if input.driver == Driver::Helm {
        for gateway in &input.gateways {
            steps.push(destructive(
                &format!("Move gateway {} to {revision}", gateway.name),
                "A gateway is injected by an istiod as well. Upgrading its release with the new revision makes the new control plane inject it, and keeps its name, labels and Service, so Gateways and routes carry on working.",
                Action::HelmUpgrade {
                    release: gateway.clone(),
                    chart: chart("gateway"),
                    version: version.clone(),
                    set: vec![format!("revision={revision}")],
                },
            ));
        }
    }
    if let Some(old) = input.old_revision.as_deref().filter(|o| *o != revision) {
        steps.extend(retire(input, old));
    }
    // After the old control plane is gone: while both exist, two of them would inject the
    // namespaces on `istio-injection=enabled`.
    if input.make_default {
        steps.extend(make_default(input.driver, &revision, &version, input.base.as_ref()));
    }
    steps
}

fn make_default(driver: Driver, revision: &str, version: &str, base: Option<&ReleaseRef>) -> Vec<Step> {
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
                        chart: chart("base"),
                        version: version.to_string(),
                        set: vec![format!("defaultRevision={revision}")],
                    },
                ));
            }
            steps.push(step(
                &format!("{title}: injection"),
                why,
                move_tag_action(driver, DEFAULT_REVISION, revision, version),
            ));
            steps
        }
        Driver::Istioctl => vec![step(
            &title,
            why,
            move_tag_action(driver, DEFAULT_REVISION, revision, version),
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

fn uninstall_args(release: &ReleaseRef) -> Vec<String> {
    vec![
        "uninstall".into(),
        release.name.clone(),
        "-n".into(),
        release.namespace.clone(),
    ]
}

/// Points `tag` at `revision`, creating it when it doesn't exist.
fn move_tag_action(driver: Driver, tag: &str, revision: &str, version: &str) -> Action {
    match driver {
        Driver::Helm => Action::HelmTag {
            tag: tag.into(),
            revision: revision.into(),
            version: version.into(),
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
    let mut steps = vec![destructive(
        &format!("Move tag {tag} to {revision}"),
        "Namespaces labelled with the tag follow it, with no relabelling.",
        move_tag_action(driver, tag, revision, version),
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
    let mut steps = Vec::new();
    for tag in &input.move_tags {
        steps.push(destructive(
            &format!("Move tag {tag} back to {back_to}"),
            "Namespaces on this tag return to the old control plane the next time their pods are created.",
            move_tag_action(input.driver, tag, back_to, &input.target_version),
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
    restart_and_verify(input, &mut steps);
    if input.driver == Driver::Helm {
        for gateway in &input.gateways {
            steps.push(destructive(
                &format!("Move gateway {} back to {back_to}", gateway.name),
                "Its release goes back to being injected by the old control plane.",
                Action::HelmUpgrade {
                    release: gateway.clone(),
                    chart: chart("gateway"),
                    version: input.target_version.clone(),
                    set: vec![format!("revision={}", chart_revision(back_to))],
                },
            ));
        }
    }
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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

/// What the wizard collects; [`Config::plan`] turns it into steps.
#[derive(Debug, Clone)]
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
    /// Extra `-f` / `--set` flags for istioctl, as typed.
    pub istioctl_args: String,
    /// The IstioOperator istioctl installs with: the mesh's own settings, read from the cluster.
    pub overlay: String,
}

impl Config {
    pub fn new(mesh: &Mesh) -> Self {
        let from = mesh
            .plane(DEFAULT_REVISION)
            .or_else(|| mesh.planes.first())
            .map(|p| p.revision.clone())
            .unwrap_or_else(|| DEFAULT_REVISION.into());
        let mut cfg = Self {
            mode: Mode::Canary,
            driver: mesh.driver(),
            version: String::new(),
            revision: String::new(),
            tag: String::new(),
            namespaces: Vec::new(),
            move_tags: Vec::new(),
            from,
            retire_old: true,
            make_default: false,
            istioctl_args: String::new(),
            overlay: String::new(),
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
        let default_moves = self.make_default || self.move_tags.iter().any(|t| t == DEFAULT_REVISION);
        self.namespaces
            .iter()
            .filter(|ns| {
                mesh.namespaces.iter().any(|n| {
                    n.name == **ns
                        && match &n.binding {
                            Binding::Revision(x) => !(mesh.tags.contains_key(x) && self.move_tags.contains(x)),
                            Binding::Default => self.mode == Mode::Canary && !default_moves,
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
#[derive(Debug, Clone, Default)]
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
                    issues.push(warn(
                        "No install configuration was found. istioctl will install the default profile, which resets anything that was customised.",
                    ));
                }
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
                    issues.push(warn(
                        "Both control planes would inject namespaces on istio-injection=enabled. Remove the old one too, or leave the default alone.",
                    ));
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
                        self.move_tags.clone()
                    } else {
                        Vec::new()
                    },
                    overlay: if self.driver == Driver::Istioctl {
                        self.overlay.clone()
                    } else {
                        String::new()
                    },
                    base: mesh.base.clone(),
                    istiod: from.release.clone(),
                    gateways: if self.mode == Mode::Canary {
                        mesh.gateways_on(&self.from)
                    } else {
                        mesh.gateways.clone()
                    },
                    old_istiod: from.release.clone(),
                    istioctl_args: split_args(&self.istioctl_args),
                    make_default: self.mode == Mode::Canary && self.make_default,
                };
                plan(&input)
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
                plan_promote(self.driver, &self.tag, &self.revision, &to.version, &self.namespaces)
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
                if mesh.plane(&self.from).is_none() {
                    issues.push(error("Choose the revision to return to"));
                    return Vec::new();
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
                    target_version: mesh.plane(&self.from).map(|p| p.version.clone()).unwrap_or_default(),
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
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamespaceInfo {
    pub name: String,
    pub binding: Binding,
    /// The revision the binding ends up at, once tags are followed.
    pub revision: Option<String>,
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
}

impl Mesh {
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

    /// Fills in the Helm releases: the base chart and gateways, and the release behind each
    /// control plane that the Deployment's annotations didn't name.
    pub fn with_releases(mut self, releases: &[Release]) -> Self {
        let chart_of = |r: &Release| split_chart(&r.chart).0;
        let as_ref = |r: &Release| ReleaseRef {
            name: r.name.clone(),
            namespace: r.namespace.clone(),
        };
        self.base = releases.iter().find(|r| chart_of(r) == "base").map(as_ref);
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
    let image = container_image(pod, "istio-proxy", "/containers")
        .or_else(|| container_image(pod, "istio-proxy", "/initContainers"))?;
    let l = labels(pod);
    let revision = l
        .get(REVISION_LABEL)
        .map(String::as_str)
        .or_else(|| annotation(pod, REVISION_LABEL))
        .filter(|r| !r.is_empty())
        .unwrap_or(DEFAULT_REVISION);
    Some(Proxy {
        namespace: pod.metadata.namespace.clone().unwrap_or_default(),
        pod: pod.metadata.name.clone().unwrap_or_default(),
        version: image_version(image).unwrap_or_default(),
        revision: revision.into(),
    })
}

/// Builds the picture of the mesh from the cluster's objects.
pub fn discover(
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
    }
}

const WATCHED: [&str; 4] = [
    "Deployment.apps",
    "MutatingWebhookConfiguration.admissionregistration.k8s.io",
    "Namespace",
    "Pod",
];

/// Changes whenever any object [`discover_in`] reads changes, so the mesh is rebuilt only then.
pub fn fingerprint(conn: &Connection) -> u64 {
    WATCHED
        .iter()
        .filter_map(|key| conn.store(key))
        .map(|store| store.read().revision)
        .fold(0u64, |sum, revision| sum.wrapping_mul(31).wrapping_add(revision + 1))
}

/// [`discover`] over the connection's live stores.
pub fn discover_in(conn: &Connection) -> Mesh {
    let list = |key: &str| conn.store(key).map(|s| s.list()).unwrap_or_default();
    discover(
        &list(WATCHED[0]),
        &list(WATCHED[1]),
        &list(WATCHED[2]),
        &list(WATCHED[3]),
    )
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
pub async fn ensure_repo(helm: &Helm, refresh: bool) -> Result<()> {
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
        } => {
            ensure_repo(&helm, false).await?;
            let values = current_values(&helm, &release.namespace, &release.name).await?;
            helm.upgrade(release.namespace, release.name, chart, version, values, set)
                .await
        }
        Action::HelmInstall {
            release,
            chart,
            version,
            set,
            values_from,
        } => {
            ensure_repo(&helm, false).await?;
            let values = match values_from {
                Some(from) => current_values(&helm, &from.namespace, &from.name).await?,
                None => String::new(),
            };
            helm.install_with(chart, version, release.name, release.namespace, values, set)
                .await
        }
        Action::HelmTag { tag, revision, version } => {
            ensure_repo(&helm, false).await?;
            let yaml = helm
                .template(
                    SYSTEM_NAMESPACE.into(),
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
            Ok(ops::apply_yaml(conn, yaml, SYSTEM_NAMESPACE.into()).await?.join("\n"))
        }
        Action::Relabel { namespaces, target } => {
            let mut lines = Vec::new();
            for ns in namespaces {
                ops::relabel_namespace(conn.clone(), ns.clone(), target.clone()).await?;
                lines.push(format!("namespace/{ns} labeled {}={target}", REVISION_LABEL));
            }
            Ok(lines.join("\n"))
        }
        Action::Restart { namespaces } => {
            let mut lines = Vec::new();
            for ns in namespaces {
                let n = ops::restart_namespace(conn.clone(), ns.clone()).await?;
                lines.push(format!("{ns}: restarted {n} workload{}", if n == 1 { "" } else { "s" }));
            }
            Ok(lines.join("\n"))
        }
        Action::Verify { .. } => Ok(String::new()),
    }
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
                "helm upgrade istio-base istio-release/base -n istio-system --version 1.31.3 -f '<current values>'",
                "helm upgrade istiod istio-release/istiod -n istio-system --version 1.31.3 -f '<current values>'",
                "helm upgrade istio-ingress istio-release/gateway -n istio-ingress --version 1.31.3 -f '<current values>'",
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
                "istioctl upgrade -f 'my overlay.yaml' --set profile=demo -y"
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
                "helm upgrade istio-base istio-release/base -n istio-system --version 1.31.3 -f '<current values>'",
                "helm install istiod-1-31-3 istio-release/istiod -n istio-system --version 1.31.3 --set revision=1-31-3",
                "helm template istiod istio-release/istiod --version 1.31.3 -s templates/revision-tags-mwc.yaml --set revisionTags={prod-canary} --set revision=1-31-3 -n istio-system | kubectl apply -f -",
                "kubectl label namespace shop istio-injection- istio.io/rev=prod-canary --overwrite",
                "kubectl rollout restart deployment,statefulset,daemonset -n shop",
                "istioctl proxy-status",
                "helm upgrade istio-ingress istio-release/gateway -n istio-ingress --version 1.31.3 -f '<current values>' --set revision=1-31-3",
                "helm uninstall istiod -n istio-system",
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
                "istioctl install --set revision=1-31-3 -y",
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
            &"helm upgrade istio-base istio-release/base -n istio-system --version 1.31.3 -f '<current values>' --set defaultRevision=1-31-3"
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
                "kubectl label namespace shop istio-injection- istio.io/rev=default --overwrite",
                "kubectl rollout restart deployment,statefulset,daemonset -n shop",
                "istioctl proxy-status",
                "helm upgrade istio-ingress-1-31-3 istio-release/gateway -n istio-ingress --version 1.31.3 -f '<current values>' --set revision=",
                "helm uninstall istiod-1-31-3 -n istio-system",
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
                .any(|s| s.action.command().starts_with("helm install istiod-1-31-3 "))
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
        assert!(commands.iter().any(
            |c| c.starts_with("helm upgrade istio-ingress istio-release/gateway") && c.ends_with("--set revision=")
        ));
        assert!(
            !commands.iter().any(|c| c.contains("istio-egress")),
            "that gateway was never moved"
        );
        assert_eq!(commands.last().unwrap(), "helm uninstall istiod-1-31-3 -n istio-system");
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
                "istioctl install -f '<install config>' --set revision=1-31-3 -y",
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
        assert!(relabels(&default).is_empty(), "the new default injects them already");
    }

    #[test]
    fn a_tag_on_the_default_control_plane_has_no_chart_revision() {
        // `--set revision=default` renders a webhook for a service called istiod-default.
        let to_default = Action::HelmTag {
            tag: "stable".into(),
            revision: "default".into(),
            version: "1.30.3".into(),
        };
        assert!(
            to_default.command().contains("--set revision= -n"),
            "{}",
            to_default.command()
        );
        let to_rev = Action::HelmTag {
            tag: "stable".into(),
            revision: "1-31-3".into(),
            version: "1.31.3".into(),
        };
        assert!(to_rev.command().contains("--set revision=1-31-3 -n"));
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
}
