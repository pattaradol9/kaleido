//! The Istio Upgrade page: what runs in the cluster, and a wizard that walks an in-place or canary
//! upgrade one step at a time. The steps themselves come from [`crate::k8s::istio`]; this view
//! shows each one with its command, runs it, and keeps the next one waiting until it is done.

use std::collections::BTreeMap;
use std::sync::Arc;

use eframe::egui::{self, Align, Layout, RichText};

use super::helm::{Loadable, helm_for, release_error};
use super::{margin, space};
use crate::app::{Action, ClusterView};
use crate::k8s::conn::Connection;
use crate::k8s::helm::{Chart, Helm, Release};
use crate::k8s::istio::{
    self, Action as StepAction, Config, Driver, Istioctl, Mesh, Mode, NamespaceInfo, Planned, REPO_NAME, ReleaseRef,
    Severity, Step,
};
use crate::k8s::istio_history::{self, Record, StepState};
use crate::settings::Settings;
use crate::theme::Palette;
use crate::theme::Weight as _;

#[derive(Default)]
pub struct IstioState {
    mesh: Mesh,
    /// What the mesh was built from, so it is rebuilt only when the cluster or the releases change.
    key: Option<(u64, u64)>,
    releases: Loadable<Vec<Release>>,
    release_generation: u64,
    /// The run in progress or the last one opened. It keeps running while the overlay is closed.
    wizard: Option<Wizard>,
    /// Whether the wizard overlay is on screen.
    wizard_open: bool,
    /// Every saved run, of every cluster; loaded once, then kept in step with the file.
    history: Vec<Record>,
    history_loaded: bool,
    history_open: bool,
    /// Rollouts started from the namespaces table, by namespace.
    rollouts: BTreeMap<String, Loadable<String>>,
    /// Control plane removals started, by revision.
    removals: BTreeMap<String, Loadable<String>>,
    /// The control plane whose removal waits for a second click.
    confirm_removal: Option<String>,
    /// The mesh is fixed instead of read from the cluster, for tests.
    pinned: bool,
}

impl IstioState {
    /// A page that shows `mesh` as given and never asks the cluster or Helm, for tests.
    pub fn pinned(mesh: Mesh) -> Self {
        Self {
            mesh,
            pinned: true,
            ..Self::default()
        }
    }

    /// Poll and persist runs for every cluster, including when another page is visible.
    pub fn poll_background(&mut self, cluster: &str, actions: &mut Vec<Action>) {
        // Runs go on, and are saved, whether or not the wizard is on screen.
        if let Some(w) = self.wizard.as_mut() {
            poll_runs(w, &mut self.releases, actions);
        }
        sync_history(&mut self.history, self.wizard.as_ref(), cluster, !self.pinned);
        for (revision, load) in self.removals.iter_mut() {
            if load.poll() {
                match &load.value {
                    Some(Ok(_)) => {
                        actions.push(Action::Toast(format!("Removed control plane {revision}"), false));
                        self.releases = Loadable::default();
                    }
                    Some(Err(e)) => actions.push(Action::Toast(
                        format!("Removing {revision} failed: {}", first_line(e)),
                        true,
                    )),
                    None => {}
                }
            }
        }
        // A rollout only stops counting as busy once its result has been polled, so this has to run
        // every frame, or the namespace's Rollout button stays disabled.
        for (namespace, load) in self.rollouts.iter_mut() {
            if load.poll() {
                match &load.value {
                    Some(Ok(summary)) => actions.push(Action::Toast(
                        format!("{namespace}: {}", summary.lines().collect::<Vec<_>>().join(" · ")),
                        false,
                    )),
                    Some(Err(e)) => actions.push(Action::Toast(
                        format!("Rollout in {namespace} failed: {}", first_line(e)),
                        true,
                    )),
                    None => {}
                }
            }
        }
    }

    /// Whether the page is a first-install setup: the cluster runs no control plane and no upgrade is
    /// under way, so upgrade actions have nothing to act on.
    pub fn setup(&self, conn: &Connection) -> bool {
        istio::installed(conn) == Some(false) && !self.upgrade_unfinished()
    }

    fn upgrade_unfinished(&self) -> bool {
        self.wizard.as_ref().is_some_and(|w| !w.terminal())
    }

    /// Opens the upgrade wizard on the current mesh.
    pub fn open_wizard(&mut self) {
        self.wizard = Some(Wizard::new(&self.mesh));
        self.wizard_open = true;
    }

    /// Opens the wizard already filled in and on its steps, as if the user had typed `version` and
    /// asked for them, for tests.
    pub fn open_wizard_at_steps(&mut self, version: &str, overlay: &str) {
        self.open_wizard_at_review(version, overlay);
        let w = self.wizard.as_mut().unwrap();
        let planned = w.review_plan.take().unwrap();
        w.runs = planned.steps.iter().map(|_| StepRun::default()).collect();
        w.planned = Some(planned);
    }

    /// Opens a filled-in review page without reading a cluster, for tests.
    pub fn open_wizard_at_review(&mut self, version: &str, overlay: &str) {
        let mut w = Wizard::new(&self.mesh);
        w.cfg.version = version.into();
        w.cfg.revision = istio::revision_name(version);
        w.cfg.overlay = overlay.into();
        w.overlay_edited = true;
        w.on_settings = true;
        w.review_plan = Some(w.cfg.plan(&self.mesh));
        self.wizard = Some(w);
        self.wizard_open = true;
    }
}

struct Wizard {
    cfg: Config,
    versions: Loadable<Vec<Chart>>,
    /// The revision name still follows the version, until the user types their own.
    revision_auto: bool,
    /// The mesh's install settings, read from the cluster for the revision in `overlay_for`.
    overlay: Loadable<String>,
    overlay_for: Option<String>,
    /// The user changed the settings, so a reload doesn't replace them.
    overlay_edited: bool,
    /// The second page, where the settings are, instead of the first, where a method is chosen.
    on_settings: bool,
    /// A read-only plan to inspect before any executable run is created.
    review_plan: Option<Planned>,
    review_values: Loadable<ReviewValues>,
    /// Set once the steps are shown.
    planned: Option<Planned>,
    runs: Vec<StepRun>,
    /// Identifies the run in the saved history; a downgrade of a run has the run's id as `parent`.
    id: String,
    started: String,
    parent: Option<String>,
    cancelled: bool,
    cancel_requested: bool,
    confirm_cancel: bool,
    /// Steps the user opened or closed by hand. The rest follow the run: the step in progress, or
    /// one that failed, is open; the others are a single line.
    expanded: BTreeMap<usize, bool>,
    /// The step the list was last scrolled to, so it follows the run but not the reader.
    focused: Option<usize>,
}

#[derive(Default)]
struct StepRun {
    load: Loadable<String>,
    /// The last re-check of a restart step: which pods still run an older proxy, and what was restarted.
    check: Loadable<String>,
    done: bool,
    /// A destructive step waits for a second click.
    confirming: bool,
    output: String,
}

#[derive(Default)]
struct ReviewValues {
    custom: Vec<(ReleaseRef, String)>,
    defaults: BTreeMap<(String, String), String>,
}

/// What a step that was running when the app closed is shown as failed with.
const INTERRUPTED: &str = "Kaleido closed while this step was running. Check the cluster before running it again, since it may have finished.";

impl Wizard {
    fn new(mesh: &Mesh) -> Self {
        let now = jiff::Timestamp::now();
        Self {
            cfg: Config::new(mesh),
            versions: Loadable::default(),
            revision_auto: true,
            overlay: Loadable::default(),
            overlay_for: None,
            overlay_edited: false,
            on_settings: false,
            review_plan: None,
            review_values: Loadable::default(),
            planned: None,
            runs: Vec::new(),
            id: now.as_nanosecond().to_string(),
            started: now.to_string(),
            parent: None,
            cancelled: false,
            cancel_requested: false,
            confirm_cancel: false,
            expanded: BTreeMap::new(),
            focused: None,
        }
    }

    fn busy(&self) -> bool {
        self.runs.iter().any(|r| r.load.loading() || r.check.loading())
    }

    fn terminal(&self) -> bool {
        self.cancelled || self.all_settled()
    }

    fn cancellation_impact(&self) -> Vec<String> {
        self.planned
            .as_ref()
            .map(|plan| {
                plan.steps
                    .iter()
                    .zip(&self.runs)
                    .filter(|(step, run)| {
                        (run.done || run.load.loading() || run.load.value.is_some() || run.check.loading())
                            && action_changes_mesh(&step.action)
                    })
                    .map(|(step, _)| step.title.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    fn request_cancel(&mut self) {
        self.confirm_cancel = false;
        self.cancel_requested = self.busy();
        self.cancelled = !self.cancel_requested;
    }

    /// Every planned step has completed successfully.
    fn all_settled(&self) -> bool {
        self.planned.is_some() && self.runs.iter().all(|r| r.done)
    }

    /// The run as it is saved. Nothing is saved before the steps are planned.
    fn record(&self, cluster: &str) -> Option<Record> {
        let planned = self.planned.as_ref()?;
        Some(Record {
            id: self.id.clone(),
            cluster: cluster.into(),
            started: self.started.clone(),
            parent: self.parent.clone(),
            cancelled: self.cancelled,
            cancel_requested: self.cancel_requested,
            config: self.cfg.clone(),
            planned: planned.clone(),
            steps: self
                .runs
                .iter()
                .map(|run| StepState {
                    done: run.done,
                    skipped: false,
                    running: run.load.loading() || run.check.loading(),
                    output: run.output.clone(),
                    error: match &run.load.value {
                        Some(Err(e)) if !run.done => Some(e.clone()),
                        _ => None,
                    },
                })
                .collect(),
        })
    }

    /// A saved run, on its steps as they were left. A step that was running when the app closed
    /// is shown as failed, since only the cluster can say whether it finished.
    fn restore(record: &Record, mesh: &Mesh) -> Self {
        let mut w = Wizard::new(mesh);
        w.id = record.id.clone();
        w.started = record.started.clone();
        w.parent = record.parent.clone();
        w.cancelled = record.cancelled;
        w.cancel_requested = record.cancel_requested;
        w.cfg = record.config.clone();
        w.overlay_edited = true;
        w.runs = (0..record.planned.steps.len())
            .map(|i| {
                let saved = record.steps.get(i).cloned().unwrap_or_default();
                let mut run = StepRun {
                    done: saved.done,
                    output: saved.output.clone(),
                    ..StepRun::default()
                };
                if saved.running {
                    run.load.value = Some(Err(INTERRUPTED.into()));
                } else if let Some(e) = saved.error {
                    run.load.value = Some(Err(e));
                }
                run
            })
            .collect();
        w.planned = Some(record.planned.clone());
        w
    }
}

fn action_changes_mesh(action: &StepAction) -> bool {
    match action {
        StepAction::Verify { .. } => false,
        StepAction::Cli(istio::Tool::Istioctl, args) => {
            !matches!(args.first().map(String::as_str), Some("version" | "proxy-status"))
                && !(args.first().is_some_and(|a| a == "x") && args.get(1).is_some_and(|a| a == "precheck"))
        }
        _ => true,
    }
}

/// Saves the active run whenever it changes, and forgets it when it has no plan (after Back).
fn sync_history(history: &mut Vec<Record>, wizard: Option<&Wizard>, cluster: &str, persist: bool) {
    let Some(w) = wizard else { return };
    match w.record(cluster) {
        Some(record) => {
            if history.iter().find(|r| r.id == record.id) == Some(&record) {
                return;
            }
            if persist && let Err(err) = istio_history::save(&record) {
                tracing::warn!("saving an Istio upgrade: {err:#}");
                return;
            }
            match history.iter_mut().find(|r| r.id == record.id) {
                Some(saved) => *saved = record,
                None => history.push(record),
            }
        }
        None => {
            if history.iter().any(|r| r.id == w.id) {
                if persist && let Err(err) = istio_history::remove(&w.id) {
                    tracing::warn!("forgetting an Istio upgrade: {err:#}");
                }
                history.retain(|r| r.id != w.id);
            }
        }
    }
}

/// Takes in what the steps have returned, on screen or not, so a run goes on while the page is left.
fn poll_runs(w: &mut Wizard, releases: &mut Loadable<Vec<Release>>, actions: &mut Vec<Action>) {
    let titles: Vec<String> = w
        .planned
        .as_ref()
        .map(|pl| pl.steps.iter().map(|s| s.title.clone()).collect())
        .unwrap_or_default();
    for (i, run) in w.runs.iter_mut().enumerate() {
        let title = titles.get(i).map(String::as_str).unwrap_or("Step");
        if run.load.poll() {
            match &run.load.value {
                Some(Ok(out)) => {
                    run.done = true;
                    run.output = out.clone();
                    actions.push(Action::Toast(format!("{title}: done"), false));
                    *releases = Loadable::default();
                }
                Some(Err(e)) => actions.push(Action::Toast(format!("{title} failed: {}", first_line(e)), true)),
                None => {}
            }
        }
        if run.check.poll() {
            match &run.check.value {
                Some(Ok(_)) => actions.push(Action::Toast(format!("{title}: re-checked"), false)),
                Some(Err(e)) => actions.push(Action::Toast(
                    format!("{title} re-check failed: {}", first_line(e)),
                    true,
                )),
                None => {}
            }
        }
    }
    if w.cancel_requested && !w.busy() {
        w.cancel_requested = false;
        w.cancelled = true;
        actions.push(Action::Toast(
            "Upgrade cancelled; existing cluster changes were kept".into(),
            false,
        ));
    }
}

pub fn show(
    ui: &mut egui::Ui,
    view: &mut ClusterView,
    conn: &Arc<Connection>,
    settings: &Settings,
    p: &Palette,
    actions: &mut Vec<Action>,
) {
    let ctx = ui.ctx().clone();
    let helm = helm_for(settings, &conn.entry);
    let istioctl = Istioctl {
        binary: settings.istioctl().to_string(),
        auto: settings.istioctl_path.is_empty(),
        entry: Some(conn.entry.clone()),
    };
    let cluster = conn.entry.id.clone();
    let state = &mut view.istio;

    if !state.pinned && !state.history_loaded {
        state.history = istio_history::load();
        state.history_loaded = true;
    }
    if state.releases.poll() {
        state.release_generation += 1;
    }
    if state.releases.idle() && !state.pinned {
        state.releases.start(&ctx, helm.clone().releases());
    }
    let key = (istio::fingerprint(conn), state.release_generation);
    if !state.pinned && state.key != Some(key) {
        let releases = match &state.releases.value {
            Some(Ok(r)) => r.as_slice(),
            _ => &[],
        };
        state.mesh = istio::discover_in(conn).with_releases(releases);
        state.key = Some(key);
    }

    state.poll_background(&cluster, actions);

    let releases_available = state.pinned || matches!(state.releases.value, Some(Ok(_)));
    if !releases_available {
        state.wizard_open = false;
    }
    // With nothing installed the page is only the first-install guide: no upgrade or its history.
    let setup = state.mesh.planes.is_empty() && !state.upgrade_unfinished();
    if setup {
        state.wizard_open = false;
        state.history_open = false;
    }

    let IstioState {
        mesh,
        releases,
        wizard,
        wizard_open,
        history,
        history_open,
        rollouts,
        removals,
        confirm_removal,
        ..
    } = state;

    if *wizard_open && let Some(w) = wizard.as_mut() {
        let mut close = false;
        let mut open_history = false;
        let area = ctx
            .data(|d| d.get_temp::<egui::Rect>(super::details::page_area_id()))
            .unwrap_or(ui.max_rect());
        super::details::shell(&ctx, area, egui::Id::new("istio-wizard"), p, |ui| {
            egui::Frame::new().inner_margin(margin(space::L)).show(ui, |ui| {
                ui.spacing_mut().item_spacing = egui::vec2(space::S, space::S);
                wizard_ui(
                    ui,
                    w,
                    mesh,
                    &helm,
                    &istioctl,
                    conn,
                    p,
                    actions,
                    &mut close,
                    &mut open_history,
                );
            });
        });
        if close || open_history {
            *wizard_open = false;
        }
        if open_history {
            *history_open = true;
        }
    }

    super::toolbar(ui, |ui| {
        let refreshing = releases.loading();
        if ui
            .add_enabled(
                !refreshing,
                super::Button::new(if refreshing { "Refreshing…" } else { "Refresh" }, p).icon(super::Icon::Reload),
            )
            .clicked()
        {
            *releases = Loadable::default();
        }
        if setup {
            return;
        }
        let active_unfinished = wizard.as_ref().is_some_and(|w| !w.terminal());
        // With no run on screen, the newest unfinished one saved for this cluster is picked up.
        let saved = if wizard.is_none() {
            history
                .iter()
                .filter(|r| r.cluster == cluster && !r.terminal())
                .max_by(|a, b| a.started.cmp(&b.started))
                .cloned()
        } else {
            None
        };
        let label = if active_unfinished || saved.is_some() {
            "Resume upgrade"
        } else {
            "Upgrade"
        };
        let can_start =
            releases_available && (!mesh.planes.is_empty() || active_unfinished || saved.is_some()) && !*wizard_open;
        if ui
            .add_enabled(can_start, super::Button::new(label, p).primary())
            .on_disabled_hover_text(if !releases_available {
                "Helm releases must be loaded before upgrading"
            } else if mesh.planes.is_empty() {
                "No istiod was found in this cluster"
            } else {
                "The upgrade wizard is open"
            })
            .clicked()
        {
            if active_unfinished {
                // Keep the run that is in progress.
            } else if let Some(record) = saved {
                *wizard = Some(Wizard::restore(&record, mesh));
            } else {
                *wizard = Some(Wizard::new(mesh));
            }
            *wizard_open = true;
        }
        if ui
            .add(super::Button::new(
                if *history_open {
                    "Back to overview"
                } else {
                    "Upgrade history"
                },
                p,
            ))
            .clicked()
        {
            *history_open = !*history_open;
            *wizard_open = false;
        }
    });

    if let Some(Err(e)) = &releases.value {
        release_error(ui, e, p);
    } else if !releases_available && !setup {
        ui.label(RichText::new("Loading Helm releases before upgrades can start…").color(p.muted));
    }

    if mesh.planes.is_empty() && !*history_open {
        istio_install_guide(ui, p);
        return;
    }

    let mut removal_requests: Vec<String> = Vec::new();
    let mut history_requests: Vec<HistoryRequest> = Vec::new();
    super::scroll_to_edge(ui, space::XL, |ui| {
        if *history_open {
            history_section(ui, history, &cluster, mesh, &mut history_requests, p);
        } else {
            control_planes(
                ui,
                mesh,
                releases_available,
                removals,
                confirm_removal,
                &mut removal_requests,
                p,
            );
            namespaces(ui, mesh, rollouts, conn, p);
        }
    });

    for revision in removal_requests {
        let Some(plane) = mesh.plane(&revision).cloned() else {
            continue;
        };
        let run = istio::run_step(
            istio::removal_action(&plane),
            plane.version.clone(),
            helm.clone(),
            istioctl.clone(),
            conn.clone(),
        );
        removals.entry(revision).or_default().start(&ctx, run);
        *confirm_removal = None;
    }
    for request in history_requests {
        if !releases_available {
            actions.push(Action::Toast(
                "Load Helm releases before opening an upgrade".into(),
                true,
            ));
            continue;
        }
        let busy = wizard
            .as_ref()
            .is_some_and(|w| w.runs.iter().any(|r| r.load.loading() || r.check.loading()));
        let record = match request {
            HistoryRequest::Open(record) => {
                if wizard.as_ref().is_some_and(|w| w.id == record.id) {
                    *wizard_open = true;
                    continue;
                }
                record
            }
            HistoryRequest::Downgrade(record) => {
                if busy {
                    actions.push(Action::Toast("A step is still running; wait for it first".into(), true));
                    continue;
                }
                *wizard = Some(downgrade_wizard(&record, mesh));
                *wizard_open = true;
                continue;
            }
        };
        if busy {
            actions.push(Action::Toast("A step is still running; wait for it first".into(), true));
            continue;
        }
        *wizard = Some(Wizard::restore(&record, mesh));
        *wizard_open = true;
    }
    sync_history(&mut state.history, state.wizard.as_ref(), &cluster, !state.pinned);
}

/// A useful landing page for clusters where the always-visible Istio section has no control plane.
pub(super) fn istio_install_guide(ui: &mut egui::Ui, p: &Palette) {
    ui.vertical_centered(|ui| {
        ui.add_space((ui.available_height() * 0.18).clamp(space::XXL, 120.0));
        let (rect, _) = ui.allocate_exact_size(egui::vec2(56.0, 56.0), egui::Sense::hover());
        ui.painter().rect_filled(rect, 16.0, p.tint(p.accent, p.bg, 0.12));
        super::Icon::Istio.paint(ui.painter(), rect.center(), 25.0, p.accent);
        ui.add_space(space::M);
        ui.label(RichText::new("Istio is not installed").size(20.0).semibold());
        ui.add_space(space::XS);
        ui.label(
            RichText::new("Install an Istio control plane to get started. Upgrades and Istio resources are managed here once it runs.")
                .color(p.muted),
        );
        ui.add_space(space::L);
        ui.label(RichText::new("Quick start").semibold());
        ui.add_space(space::XS);
        ui.allocate_ui(egui::vec2(ui.available_width().min(560.0), 0.0), |ui| {
            super::command_block(ui, "istioctl install --set profile=default -y", p);
        });
        ui.add_space(space::M);
        ui.hyperlink_to(
            "Read the Istio installation guide",
            "https://istio.io/latest/docs/setup/getting-started/",
        );
    });
}

fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or(text)
}

fn control_planes(
    ui: &mut egui::Ui,
    mesh: &Mesh,
    releases_available: bool,
    removals: &BTreeMap<String, Loadable<String>>,
    confirm: &mut Option<String>,
    requests: &mut Vec<String>,
    p: &Palette,
) {
    super::section(ui, "Control planes", p);
    let headers = [
        ("Revision", None),
        ("Version", Some(110.0)),
        ("Ready", Some(80.0)),
        ("Tags", Some(200.0)),
        ("Installed with", Some(160.0)),
        ("Namespaces", Some(110.0)),
        ("", Some(190.0)),
    ];
    super::card(ui, p, |ui| {
        super::data_table(ui, "istio-planes", &headers, mesh.planes.len(), p, |ui, row, column| {
            let plane = &mesh.planes[row];
            match column {
                0 => {
                    ui.label(RichText::new(&plane.revision).semibold());
                }
                1 => {
                    ui.label(if plane.version.is_empty() {
                        "—"
                    } else {
                        &plane.version
                    });
                }
                2 => {
                    let ok = plane.ready >= plane.replicas;
                    ui.label(
                        RichText::new(format!("{}/{}", plane.ready, plane.replicas)).color(if ok {
                            p.ok
                        } else {
                            p.warning
                        }),
                    );
                }
                3 => {
                    let tags: Vec<&str> = mesh
                        .tags
                        .iter()
                        .filter(|(_, rev)| **rev == plane.revision)
                        .map(|(tag, _)| tag.as_str())
                        .collect();
                    ui.label(if tags.is_empty() {
                        "—".to_string()
                    } else {
                        tags.join(", ")
                    });
                }
                4 => {
                    ui.label(if !releases_available {
                        "Unknown".to_string()
                    } else {
                        match &plane.release {
                            Some(r) => format!("Helm ({})", r.name),
                            None => "istioctl".to_string(),
                        }
                    });
                }
                5 => {
                    let n = mesh
                        .namespaces
                        .iter()
                        .filter(|n| n.revision.as_deref() == Some(plane.revision.as_str()))
                        .count();
                    ui.label(n.to_string());
                }
                _ => {
                    if !releases_available {
                        ui.label(RichText::new("Helm releases unavailable").color(p.muted));
                        return;
                    }
                    if removals.get(&plane.revision).is_some_and(|l| l.loading()) {
                        ui.label(RichText::new("Removing…").color(p.muted));
                        return;
                    }
                    if confirm.as_deref() == Some(plane.revision.as_str()) {
                        ui.horizontal(|ui| {
                            if ui.add(super::Button::new("Confirm", p).danger().small()).clicked() {
                                requests.push(plane.revision.clone());
                            }
                            if ui.add(super::Button::new("Cancel", p).small()).clicked() {
                                *confirm = None;
                            }
                        });
                        return;
                    }
                    let blocker = istio::removal_blocker(mesh, plane);
                    let button = ui.add_enabled(blocker.is_none(), super::Button::new("Delete", p).small());
                    let button = match &blocker {
                        Some(reason) => button.on_disabled_hover_text(format!("Can't delete yet: {reason}")),
                        None => button.on_hover_text("Removes this control plane. Nothing uses it now."),
                    };
                    if button.clicked() {
                        *confirm = Some(plane.revision.clone());
                    }
                }
            }
        });
    });
}

/// The version a namespace's proxies should run, which is its revision's control plane, and how many
/// of its proxies run another version. `None` when either is unknown.
fn behind(mesh: &Mesh, ns: &NamespaceInfo) -> Option<(String, usize)> {
    let versions = mesh.proxy_versions(&ns.name);
    if versions.is_empty() {
        return None;
    }
    let current = ns
        .revision
        .as_deref()
        .and_then(|r| mesh.plane(r))
        .map(|plane| plane.version.as_str())
        .filter(|v| !v.is_empty())?;
    let behind = versions
        .iter()
        .filter(|(v, _)| v.as_str() != current)
        .map(|(_, n)| n)
        .sum();
    Some((current.to_string(), behind))
}

fn namespaces(
    ui: &mut egui::Ui,
    mesh: &Mesh,
    rollouts: &mut BTreeMap<String, Loadable<String>>,
    conn: &Arc<Connection>,
    p: &Palette,
) {
    super::section(ui, "Namespaces and proxies", p);
    if mesh.namespaces.is_empty() {
        super::empty(ui, "No injected namespaces", "", p);
        return;
    }
    let headers = [
        ("Namespace", None),
        ("Label", Some(220.0)),
        ("Revision", Some(120.0)),
        ("Proxies", Some(200.0)),
        ("Status", Some(130.0)),
        ("", Some(110.0)),
    ];
    let ctx = ui.ctx().clone();
    // Rollouts asked for in this frame; started once the table is drawn.
    let mut start: Vec<(String, String)> = Vec::new();
    super::card(ui, p, |ui| {
        super::data_table(
            ui,
            "istio-namespaces",
            &headers,
            mesh.namespaces.len(),
            p,
            |ui, row, column| {
                let ns = &mesh.namespaces[row];
                let versions = mesh.proxy_versions(&ns.name);
                match column {
                    0 => {
                        ui.label(&ns.name);
                    }
                    1 => {
                        ui.label(RichText::new(ns.binding.label()).color(p.muted));
                    }
                    2 => {
                        ui.label(ns.revision.as_deref().unwrap_or("—"));
                    }
                    3 => {
                        let text = versions
                            .iter()
                            .map(|(v, n)| format!("{n}× {}", if v.is_empty() { "?" } else { v }))
                            .collect::<Vec<_>>()
                            .join(", ");
                        ui.label(if text.is_empty() { "—".to_string() } else { text });
                    }
                    4 => {
                        match behind(mesh, ns) {
                            Some((_, 0)) => super::pill(ui, "Up to date", p.ok, p),
                            Some((_, n)) => super::pill(ui, &format!("{n} behind"), p.warning, p),
                            None => ui.label(RichText::new("—").color(p.muted)),
                        };
                    }
                    _ => {
                        let target = behind(mesh, ns);
                        let busy = rollouts.get(&ns.name).is_some_and(|l| l.loading());
                        let (enabled, hover) = match &target {
                            Some((current, 0)) => (
                                !busy,
                                format!(
                                    "Checks for workloads whose pods run another version than {current}. None do right now."
                                ),
                            ),
                            Some((current, n)) => (
                                !busy,
                                format!(
                                    "Restarts the workloads of the {n} proxies on another version, so they come from {current}. Ones already rolling out are left alone."
                                ),
                            ),
                            None => (
                                false,
                                if versions.is_empty() {
                                    "No proxies in this namespace".to_string()
                                } else {
                                    "Its revision has no version to roll out to".to_string()
                                },
                            ),
                        };
                        let button = ui.add_enabled(enabled, super::Button::new("Rollout", p).small());
                        let button = if enabled {
                            button.on_hover_text(hover)
                        } else {
                            button.on_disabled_hover_text(hover)
                        };
                        if button.clicked()
                            && let Some((current, _)) = target
                        {
                            start.push((ns.name.clone(), current));
                        }
                    }
                }
            },
        );
    });
    for (namespace, target) in start {
        let load = rollouts.entry(namespace.clone()).or_default();
        load.start(&ctx, istio::recheck_restart(conn.clone(), vec![namespace], target));
    }
}

/// What the upgrade history asked for.
enum HistoryRequest {
    /// Show the run on its steps, picking it up where it stopped.
    Open(Record),
    /// Start a run that moves the canary's namespaces back to the old control plane.
    Downgrade(Record),
}

/// The runs this cluster has made, newest first, with how far each got and what can be done with it.
fn history_section(
    ui: &mut egui::Ui,
    history: &[Record],
    cluster: &str,
    mesh: &Mesh,
    requests: &mut Vec<HistoryRequest>,
    p: &Palette,
) {
    let mut runs: Vec<&Record> = history
        .iter()
        .filter(|r| r.cluster == cluster && !r.planned.steps.is_empty())
        .collect();
    runs.sort_by(|a, b| b.started.cmp(&a.started));
    super::section(ui, "Upgrade history", p);
    if runs.is_empty() {
        super::empty(
            ui,
            "No upgrade history yet",
            "Runs appear here when you continue from Review to Run, including cancelled runs.",
            p,
        );
        return;
    }
    let headers = [
        ("Started", Some(170.0)),
        ("Upgrade", None),
        ("Steps", Some(90.0)),
        ("Status", Some(120.0)),
        ("", Some(240.0)),
    ];
    super::card(ui, p, |ui| {
        super::data_table(ui, "istio-history", &headers, runs.len(), p, |ui, row, column| {
            let record = runs[row];
            match column {
                0 => {
                    ui.label(RichText::new(started_label(&record.started)).color(p.muted));
                }
                1 => {
                    ui.label(upgrade_label(record));
                }
                2 => {
                    ui.label(format!("{} of {}", record.settled(), record.planned.steps.len()));
                }
                3 => {
                    let (status, color) = if record.cancelled {
                        ("Cancelled", p.muted)
                    } else if record.cancel_requested {
                        ("Cancelling", p.warning)
                    } else if record.finished() {
                        ("Finished", p.ok)
                    } else if record.running() {
                        ("Running", p.pending)
                    } else if record.failed() {
                        ("Stopped", p.error)
                    } else {
                        ("Unfinished", p.warning)
                    };
                    super::pill(ui, status, color, p)
                        .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, status));
                }
                _ => {
                    ui.horizontal(|ui| {
                        let label = if record.terminal() { "Open" } else { "Resume" };
                        if ui.add(super::Button::new(label, p).small()).clicked() {
                            requests.push(HistoryRequest::Open(record.clone()));
                        }
                        if matches!(record.config.mode, Mode::Canary | Mode::InPlace) {
                            let reason = downgrade_blocker(record, mesh);
                            let button = ui.add_enabled(reason.is_none(), super::Button::new("Downgrade", p).small());
                            let button = match &reason {
                                Some(reason) => button.on_disabled_hover_text(reason.clone()),
                                None => button.on_hover_text(
                                    "Moves the namespaces back to the old control plane and removes the new one",
                                ),
                            };
                            if button.clicked() {
                                requests.push(HistoryRequest::Downgrade(record.clone()));
                            }
                        }
                    });
                }
            }
        });
    });
}

fn started_label(started: &str) -> String {
    started
        .parse::<jiff::Timestamp>()
        .map(|t| {
            t.to_zoned(jiff::tz::TimeZone::system())
                .strftime("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_else(|_| started.to_string())
}

fn upgrade_label(record: &Record) -> String {
    let c = &record.config;
    let what = match c.mode {
        Mode::InPlace => format!("In-place upgrade to {}", c.version),
        Mode::Canary => format!("Canary upgrade to {}", c.version),
        Mode::Promote => format!("Move tag {} to {}", c.tag, c.revision),
        Mode::Abort => format!("Move back to {} from {}", c.from, c.revision),
    };
    format!("{what} · {}", c.driver.label())
}

/// Why a run can't be moved back, or `None` when it can. Only a canary leaves the old control plane
/// running, so only a canary can be moved back to it.
fn downgrade_blocker(record: &Record, mesh: &Mesh) -> Option<String> {
    let c = &record.config;
    if c.mode == Mode::InPlace {
        return Some(
            "An in-place upgrade replaces the old control plane, and the Istio docs give no way back from it".into(),
        );
    }
    if mesh.plane(&c.from).is_none() {
        return Some(format!("The old control plane {} is gone", c.from));
    }
    if mesh.plane(&c.revision).is_none() {
        return Some(format!(
            "The new control plane {} is gone, so there is nothing to move back",
            c.revision
        ));
    }
    None
}

/// The wizard that moves back what a canary run moved, as the Abort mode does. It starts from the
/// namespaces and tags that run moved which are still on the new control plane.
fn downgrade_wizard(record: &Record, mesh: &Mesh) -> Wizard {
    let c = &record.config;
    let mut w = Wizard::new(mesh);
    w.cfg.mode = Mode::Abort;
    w.cfg.driver = c.driver;
    w.cfg.revision = c.revision.clone();
    w.cfg.from = c.from.clone();
    w.cfg.istioctl_args = c.istioctl_args.clone();
    w.cfg.namespaces = istio::namespaces_on(mesh, &c.revision)
        .into_iter()
        .filter(|ns| c.namespaces.contains(ns))
        .collect();
    w.cfg.move_tags = istio::tags_of(mesh, &c.revision)
        .into_iter()
        .filter(|tag| c.move_tags.contains(tag))
        .collect();
    w.parent = Some(record.id.clone());
    w.overlay_edited = true;
    w.on_settings = true;
    w.review_plan = Some(w.cfg.plan(mesh));
    w
}

#[allow(clippy::too_many_arguments)]
fn wizard_ui(
    ui: &mut egui::Ui,
    w: &mut Wizard,
    mesh: &Mesh,
    helm: &Helm,
    istioctl: &Istioctl,
    conn: &Arc<Connection>,
    p: &Palette,
    actions: &mut Vec<Action>,
    close: &mut bool,
    show_history: &mut bool,
) {
    w.versions.poll();
    load_install_config(w, mesh, conn, &ui.ctx().clone());
    ui.horizontal(|ui| {
        ui.label(RichText::new("Upgrade Istio").semibold().size(16.0));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if super::icon_button(ui, super::Icon::Close, "Close", p).clicked() {
                *close = true;
            }
            if super::small_button(ui, "History", p).clicked() {
                *show_history = true;
            }
        });
    });
    let page = if w.planned.is_some() {
        3
    } else if w.review_plan.is_some() {
        2
    } else if w.on_settings {
        1
    } else {
        0
    };
    stepper(ui, page, p);
    ui.separator();
    if w.confirm_cancel {
        super::card(ui, p, |ui| {
            ui.label(RichText::new("Cancel this upgrade?").semibold());
            ui.add(egui::Label::new("Existing cluster changes will remain; cancellation does not roll them back. These steps have completed or may have partially applied:").wrap());
            for title in w.cancellation_impact() {
                ui.add(egui::Label::new(format!("• {title}")).wrap());
            }
            if w.busy() {
                ui.add(egui::Label::new("The current step will finish first. No later steps will run.").wrap());
            }
            ui.horizontal(|ui| {
                if ui.add(super::Button::new("Confirm cancellation", p).danger()).clicked() {
                    w.request_cancel();
                    if w.cancelled {
                        *show_history = true;
                    }
                }
                if ui.add(super::Button::new("Keep upgrade", p)).clicked() {
                    w.confirm_cancel = false;
                }
            });
        });
        return;
    }
    if w.cancel_requested {
        ui.add(
            egui::Label::new(
                RichText::new(
                    "Cancellation requested. Waiting for the current step to finish; no later steps will run.",
                )
                .color(p.warning),
            )
            .wrap(),
        );
    }
    if page == 0 {
        method_page(ui, w, mesh, p);
    } else if page == 1 {
        if settings_page(ui, w, mesh, helm, p) {
            w.review_plan = Some(w.cfg.plan(mesh));
            w.review_values = Loadable::default();
        }
    } else if page == 2 {
        review_page(ui, w, mesh, helm, conn.is_offline(), p);
    } else {
        steps(ui, w, mesh, helm, istioctl, conn, p, actions, show_history);
    }
}

/// With istioctl, the mesh's own settings are read from the cluster once per revision, so the
/// upgrade keeps them. Whatever the user has typed in the editor is never overwritten.
fn load_install_config(w: &mut Wizard, mesh: &Mesh, conn: &Arc<Connection>, ctx: &egui::Context) {
    if w.planned.is_some() || w.review_plan.is_some() {
        return;
    }
    if w.overlay.poll() && !w.overlay_edited && w.overlay_for.as_deref() == Some(w.cfg.from.as_str()) {
        w.cfg.overlay = match &w.overlay.value {
            Some(Ok(text)) => text.clone(),
            _ => String::new(),
        };
    }
    if conn.is_offline() {
        return;
    }
    let Some(plane) = install_config_source(w, mesh) else {
        return;
    };
    w.overlay_for = Some(w.cfg.from.clone());
    w.cfg.overlay.clear();
    w.overlay.start(
        ctx,
        istio::installed_overlay(conn.clone(), plane.namespace.clone(), plane.revision.clone()),
    );
}

fn install_config_source<'a>(w: &Wizard, mesh: &'a Mesh) -> Option<&'a istio::ControlPlane> {
    let wanted = w.cfg.driver == Driver::Istioctl && matches!(w.cfg.mode, Mode::InPlace | Mode::Canary);
    if !wanted
        || w.planned.is_some()
        || w.review_plan.is_some()
        || w.overlay_edited
        || w.overlay.loading()
        || w.overlay_for.as_deref() == Some(w.cfg.from.as_str())
    {
        return None;
    }
    mesh.plane(&w.cfg.from)
}

fn set_mode(cfg: &mut Config, mesh: &Mesh, mode: Mode) {
    cfg.mode = mode;
    match mode {
        Mode::Promote => {
            if cfg.tag.is_empty() {
                cfg.tag = mesh.tags.keys().next().cloned().unwrap_or_default();
            }
            if cfg.revision.is_empty() || mesh.plane(&cfg.revision).is_none() {
                cfg.revision = mesh.planes.last().map(|p| p.revision.clone()).unwrap_or_default();
            }
        }
        Mode::Abort => {
            if cfg.revision.is_empty() || cfg.revision == cfg.from || mesh.plane(&cfg.revision).is_none() {
                cfg.revision = mesh
                    .planes
                    .iter()
                    .map(|p| p.revision.clone())
                    .find(|r| *r != cfg.from)
                    .unwrap_or_default();
            }
        }
        // Back from another mode, `revision` may hold one of the existing ones.
        Mode::InPlace => cfg.revision.clear(),
        Mode::Canary => cfg.revision = istio::revision_name(&cfg.version),
    }
    cfg.reset_selection(mesh);
}

/// A drop-down over the control planes' revisions; returns whether the choice changed.
fn revision_select(ui: &mut egui::Ui, value: &mut String, mesh: &Mesh, skip: Option<&str>, p: &Palette) -> bool {
    let mut changed = false;
    let label = if value.is_empty() { "Choose…" } else { value.as_str() }.to_string();
    super::select(ui, &label, 200.0, p, |ui| {
        for plane in mesh.planes.iter().filter(|pl| Some(pl.revision.as_str()) != skip) {
            let text = if plane.version.is_empty() {
                plane.revision.clone()
            } else {
                format!("{} ({})", plane.revision, plane.version)
            };
            if ui.selectable_label(*value == plane.revision, text).clicked() {
                *value = plane.revision.clone();
                changed = true;
                ui.close();
            }
        }
    });
    changed
}

/// One way to upgrade, as a card to pick. Returns true when it was clicked and can be used.
fn mode_card(
    ui: &mut egui::Ui,
    mode: Mode,
    selected: bool,
    recommended: bool,
    unavailable: Option<&str>,
    p: &Palette,
) -> bool {
    let (fill, stroke) = if selected {
        (p.tint(p.accent, p.panel, 0.12), egui::Stroke::new(1.5, p.accent))
    } else {
        (super::field_fill(p), egui::Stroke::new(1.0, p.border))
    };
    let frame = egui::Frame::new()
        .fill(fill)
        .stroke(stroke)
        .corner_radius(super::radius::M)
        .inner_margin(margin(space::S))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let title = RichText::new(mode.label()).semibold();
                ui.label(if unavailable.is_some() {
                    title.color(p.muted)
                } else {
                    title
                });
                if recommended && unavailable.is_none() {
                    super::pill(ui, "Recommended", p.ok, p);
                }
                if unavailable.is_some() {
                    super::tag(ui, "Not available", p.muted, p);
                }
            });
            let (text, color) = match unavailable {
                Some(why) => (why, p.muted),
                None => (mode.summary(), p.muted),
            };
            ui.add(egui::Label::new(RichText::new(text).color(color).size(12.0)).wrap());
        });
    let id = ui.id().with(("istio-mode", mode.label()));
    let click = ui.interact(frame.response.rect, id, egui::Sense::click());
    if unavailable.is_none() {
        click.clone().on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    click.clicked() && unavailable.is_none()
}

/// Checkboxes over tags; `selected` is the tags that will move.
fn tag_checks(ui: &mut egui::Ui, tags: &[String], selected: &mut Vec<String>, p: &Palette) {
    if tags.is_empty() {
        ui.label(RichText::new("none").color(p.muted));
        return;
    }
    ui.vertical(|ui| {
        for tag in tags {
            let mut on = selected.contains(tag);
            if super::checkbox(ui, &mut on, tag, p).changed() {
                if on {
                    selected.push(tag.clone());
                } else {
                    selected.retain(|t| t != tag);
                }
            }
        }
    });
}

/// Where the user is: choose a method, configure, review, then run. One quiet line, so the page
/// under it keeps the room and the eye.
fn stepper(ui: &mut egui::Ui, current: usize, p: &Palette) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = space::S;
        for (index, label) in ["Method", "Settings", "Review", "Run"].into_iter().enumerate() {
            if index > 0 {
                ui.label(RichText::new("›").color(p.muted.gamma_multiply(0.6)));
            }
            let text = RichText::new(format!("{}  {label}", index + 1));
            let (text, status) = match index.cmp(&current) {
                std::cmp::Ordering::Equal => (text.semibold().color(p.accent), "Current"),
                std::cmp::Ordering::Less => (text.color(p.text), "Completed"),
                std::cmp::Ordering::Greater => (text.color(p.muted.gamma_multiply(0.75)), "Waiting"),
            };
            ui.label(text).widget_info(|| {
                egui::WidgetInfo::labeled(
                    egui::WidgetType::Label,
                    true,
                    format!("Step {}: {label} · {status}", index + 1),
                )
            });
        }
    });
}

/// Width of the label column of a setting.
const LABEL_WIDTH: f32 = 150.0;
/// Room kept under a page's content for its footer.
const FOOTER_HEIGHT: f32 = 52.0;

/// One setting in a [`super::card_rows`] card: the label beside the control, a hint under it.
fn setting(ui: &mut egui::Ui, label: &str, hint: &str, p: &Palette, add: impl FnOnce(&mut egui::Ui)) {
    super::row_break(ui, p);
    ui.horizontal_top(|ui| {
        ui.allocate_ui_with_layout(
            egui::vec2(LABEL_WIDTH, super::size::CONTROL),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.set_width(LABEL_WIDTH);
                ui.label(RichText::new(label).color(p.muted));
            },
        );
        ui.vertical(|ui| {
            ui.set_max_width(ui.available_width());
            add(ui);
            if !hint.is_empty() {
                ui.add(egui::Label::new(RichText::new(hint).color(p.muted).size(12.0)).wrap());
            }
        });
    });
}

/// A page's scrolling body, which leaves the bottom of the panel for [`footer`].
fn body(ui: &mut egui::Ui, id: &str, extra: f32, add: impl FnOnce(&mut egui::Ui)) {
    super::scroll_within(
        ui,
        space::M,
        egui::ScrollArea::vertical()
            .id_salt(id)
            .max_height((ui.available_height() - FOOTER_HEIGHT - extra).max(120.0)),
        |area, ui| {
            area.show(ui, |ui| {
                ui.add_space(space::XS);
                add(ui);
                ui.add_space(space::M);
            })
        },
    );
}

/// The bar at the bottom of a page: a way back on the left, the way forward on the right.
fn footer(ui: &mut egui::Ui, left: impl FnOnce(&mut egui::Ui), right: impl FnOnce(&mut egui::Ui)) {
    let line = ui.separator().rect.center().y;
    // The items are centred between the line and the bottom edge of the panel: the panel's own
    // margin below the content counts as part of the bar, not as extra room under it.
    let content = ui.max_rect();
    let bottom = content.bottom() + space::M;
    let bar = egui::Rect::from_min_max(
        egui::pos2(content.left(), line),
        egui::pos2(content.right(), bottom.max(line + super::size::CONTROL)),
    );
    ui.scope_builder(
        egui::UiBuilder::new()
            .max_rect(bar)
            .layout(Layout::left_to_right(Align::Center)),
        |ui| {
            left(ui);
            ui.with_layout(Layout::right_to_left(Align::Center), right);
        },
    );
}

/// What the wizard found, so the choices that follow make sense.
fn mesh_summary(ui: &mut egui::Ui, w: &mut Wizard, mesh: &Mesh, p: &Palette) {
    super::card_rows(ui, p, |ui| {
        super::kv_row(ui, "Control planes", p, |ui| {
            for plane in &mesh.planes {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&plane.revision).semibold());
                    let version = if plane.version.is_empty() {
                        "unknown version".to_string()
                    } else {
                        format!("Istio {}", plane.version)
                    };
                    ui.label(
                        RichText::new(format!("{version} · {}/{} ready", plane.ready, plane.replicas)).color(p.muted),
                    );
                });
            }
        });
        if !mesh.tags.is_empty() {
            super::kv_row(ui, "Revision tags", p, |ui| {
                for (tag, revision) in &mesh.tags {
                    ui.horizontal(|ui| {
                        ui.label(tag);
                        ui.label(RichText::new("points at").color(p.muted));
                        ui.label(RichText::new(revision).semibold());
                    });
                }
            });
        }
        let injected = mesh
            .namespaces
            .iter()
            .filter(|n| n.binding != istio::Binding::None)
            .count();
        super::kv_row(ui, "In use by", p, |ui| {
            ui.label(format!("{injected} namespaces, {} proxies", mesh.proxies.len()));
        });
        super::kv_row(ui, "Installed with", p, |ui| {
            let detected = mesh.driver();
            let drivers = [Driver::Helm, Driver::Istioctl];
            let labels = drivers.map(Driver::label);
            let selected = drivers.iter().position(|d| *d == w.cfg.driver).unwrap_or(0);
            if let Some(index) = super::segmented(ui, &labels, selected, p) {
                w.cfg.driver = drivers[index];
            }
            let note = if w.cfg.driver == detected {
                format!("Detected in this cluster: {}", detected.label())
            } else {
                format!(
                    "Detected in this cluster: {}. The steps use {} instead.",
                    detected.label(),
                    w.cfg.driver.label()
                )
            };
            ui.add(egui::Label::new(RichText::new(note).color(p.muted).size(12.0)).wrap());
        });
    });
}

/// Page 1: what is running, and how to upgrade it.
fn method_page(ui: &mut egui::Ui, w: &mut Wizard, mesh: &Mesh, p: &Palette) {
    body(ui, "istio-method", 0.0, |ui| {
        super::section(ui, "Your mesh", p);
        mesh_summary(ui, w, mesh, p);

        super::section(ui, "How do you want to upgrade?", p);
        for mode in Mode::ALL.into_iter().filter(|m| m.unavailable(mesh).is_none()) {
            if mode_card(ui, mode, w.cfg.mode == mode, mode == Mode::Canary, None, p) && w.cfg.mode != mode {
                set_mode(&mut w.cfg, mesh, mode);
            }
            ui.add_space(space::S);
        }
        for m in Mode::ALL {
            if let Some(why) = m.unavailable(mesh) {
                ui.add(
                    egui::Label::new(
                        RichText::new(format!("{} isn't available: {why}", m.label()))
                            .color(p.muted)
                            .size(12.0),
                    )
                    .wrap(),
                );
            }
        }
    });
    footer(
        ui,
        |_| {},
        |ui| {
            if ui.add(super::Button::new("Continue", p).primary()).clicked() {
                w.on_settings = true;
            }
        },
    );
}

/// Page 2: the details of the chosen method, and what it will do. Returns true once the user asks
/// for the steps.
fn settings_page(ui: &mut egui::Ui, w: &mut Wizard, mesh: &Mesh, helm: &Helm, p: &Palette) -> bool {
    let ctx = ui.ctx().clone();
    let planned = w.cfg.plan(mesh);
    let extra = 18.0 * planned.issues.len() as f32;
    body(ui, "istio-config-scroll", extra, |ui| {
        ui.add_space(space::S);
        ui.label(RichText::new(w.cfg.mode.label()).semibold().size(15.0));
        ui.add(egui::Label::new(RichText::new(w.cfg.mode.summary()).color(p.muted).size(12.0)).wrap());

        basics(ui, w, mesh, helm, &ctx, p);
        if matches!(w.cfg.mode, Mode::Canary | Mode::Abort) {
            tags_section(ui, w, mesh, p);
        }
        namespaces_section(ui, w, mesh, p);
        if w.cfg.mode == Mode::Canary {
            after_section(ui, w, p);
        }
        if matches!(w.cfg.mode, Mode::InPlace | Mode::Canary) {
            cni_section(ui, w, mesh, p);
        }
        if w.cfg.driver == Driver::Istioctl && matches!(w.cfg.mode, Mode::InPlace | Mode::Canary) {
            install_config(ui, w, p);
        }

        super::section(ui, "What will happen", p);
        super::card(ui, p, |ui| {
            ui.set_width(ui.available_width());
            if planned.steps.is_empty() {
                ui.label(RichText::new("Fill in the settings above to see the steps.").color(p.muted));
            }
            for (i, step) in planned.steps.iter().enumerate() {
                ui.label(format!("{}.  {}", i + 1, step.title));
            }
        });
    });

    for issue in &planned.issues {
        let (color, mark) = match issue.severity {
            Severity::Error => (p.error, "✕"),
            Severity::Warning => (p.warning, "!"),
            Severity::Pending => (p.muted, "•"),
        };
        ui.add(
            egui::Label::new(
                RichText::new(format!("{mark}  {}", issue.message))
                    .color(color)
                    .size(12.0),
            )
            .wrap(),
        );
    }
    let mut start = false;
    footer(
        ui,
        |ui| {
            if ui.add(super::Button::new("Back", p)).clicked() {
                w.on_settings = false;
            }
        },
        |ui| {
            start = ui
                .add_enabled(
                    !planned.blocked() && !w.overlay.loading(),
                    super::Button::new("Review configuration", p).primary(),
                )
                .on_disabled_hover_text("Fill in the settings first")
                .clicked();
            ui.label(
                RichText::new("Nothing runs until you press Run.")
                    .color(p.muted)
                    .size(12.0),
            );
        },
    );
    start
}

fn helm_values_source(action: &StepAction) -> Option<(&str, &str, Option<&ReleaseRef>)> {
    match action {
        StepAction::HelmUpgrade {
            chart,
            version,
            release,
            ..
        } => Some((chart, version, Some(release))),
        StepAction::HelmInstall {
            chart,
            version,
            values_from,
            ..
        } => Some((chart, version, values_from.as_ref())),
        _ => None,
    }
}

async fn read_review_values(helm: Helm, steps: Vec<Step>) -> anyhow::Result<ReviewValues> {
    let mut review = ReviewValues::default();
    istio::ensure_repo(&helm, false).await?;
    for step in steps {
        let Some((chart, version, source)) = helm_values_source(&step.action) else {
            continue;
        };
        if let Some(source) = source
            && !review.custom.iter().any(|(r, _)| r == source)
        {
            let values = helm
                .clone()
                .values(source.namespace.clone(), source.name.clone(), false)
                .await?;
            review.custom.push((
                source.clone(),
                if values.trim() == "null" { String::new() } else { values },
            ));
        }
        let key = (chart.to_string(), version.to_string());
        if let std::collections::btree_map::Entry::Vacant(entry) = review.defaults.entry(key) {
            let defaults = helm
                .clone()
                .chart_values(chart.to_string(), version.to_string())
                .await?;
            entry.insert(defaults);
        }
    }
    Ok(review)
}

/// Store the exact values reviewed in the plan, including in its saved history.
fn freeze_review_values(plan: &mut Planned, review: &ReviewValues) -> anyhow::Result<()> {
    for step in &mut plan.steps {
        let Some((_, _, source)) = helm_values_source(&step.action) else {
            continue;
        };
        let text = match source {
            Some(source) => review
                .custom
                .iter()
                .find(|(r, _)| r == source)
                .map(|(_, text)| text.clone())
                .ok_or_else(|| {
                    anyhow::anyhow!("Values for {}/{} have not been reviewed", source.namespace, source.name)
                })?,
            None => String::new(),
        };
        match &mut step.action {
            StepAction::HelmUpgrade { values, .. } | StepAction::HelmInstall { values, .. } => *values = Some(text),
            _ => {}
        }
    }
    Ok(())
}

fn review_yaml(ui: &mut egui::Ui, title: &str, text: &str, expanded: bool, p: &Palette) {
    egui::CollapsingHeader::new(title)
        .default_open(expanded)
        .show(ui, |ui| {
            if super::small_button(ui, "Copy YAML", p).clicked() {
                super::copy(ui.ctx(), text, "YAML");
            }
            ui.add_space(space::XS);
            let height = (ui.ctx().viewport_rect().height() * 0.5).clamp(space::XXL * 10.0, space::XXL * 15.0);
            egui::ScrollArea::vertical()
                .id_salt(title)
                .max_height(height)
                .min_scrolled_height(height)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    super::yaml::view_with_height(ui, text, height, p);
                });
            ui.add_space(space::S);
        });
}

fn review_page(ui: &mut egui::Ui, w: &mut Wizard, mesh: &Mesh, helm: &Helm, offline: bool, p: &Palette) {
    w.review_values.poll();
    let Some(plan) = w.review_plan.as_ref() else { return };
    let needs_values = plan.steps.iter().any(|s| helm_values_source(&s.action).is_some());
    if needs_values && w.review_values.idle() {
        if offline {
            w.review_values.value = Some(Err("Connect to the cluster to review its Helm values.".into()));
        } else {
            w.review_values
                .start(ui.ctx(), read_review_values(helm.clone(), plan.steps.clone()));
        }
    }
    let ready = !plan.blocked() && (!needs_values || matches!(w.review_values.value, Some(Ok(_))));
    let mut retry_values = false;
    body(ui, "istio-review", 0.0, |ui| {
        ui.label(RichText::new("Review Istio configuration").semibold().size(15.0));
        ui.add(
            egui::Label::new("Inspect the settings and commands before continuing. Use Back to edit the settings.")
                .wrap(),
        );
        super::section(ui, "Upgrade summary", p);
        super::card_rows(ui, p, |ui| {
            super::kv_row(ui, "Method", p, |ui| {
                ui.label(format!("{} · {}", w.cfg.mode.label(), w.cfg.driver.label()));
            });
            super::kv_row(ui, "Target", p, |ui| {
                let (from, to) = match w.cfg.mode {
                    Mode::Abort => (w.cfg.revision.as_str(), w.cfg.from.as_str()),
                    Mode::InPlace => (w.cfg.from.as_str(), w.cfg.from.as_str()),
                    Mode::Promote => (
                        mesh.tags.get(&w.cfg.tag).map(String::as_str).unwrap_or("new tag"),
                        w.cfg.revision.as_str(),
                    ),
                    Mode::Canary => (w.cfg.from.as_str(), w.cfg.revision.as_str()),
                };
                ui.label(format!("{} → {} · Istio {}", from, to, w.cfg.target_version(mesh)));
            });
            super::kv_row(ui, "Namespaces", p, |ui| {
                ui.label(format!("{} selected for restart", w.cfg.namespaces.len()));
            });
        });
        egui::CollapsingHeader::new("Selected namespaces").show(ui, |ui| {
            ui.add(egui::Label::new(w.cfg.namespaces.join(", ")).wrap().selectable(true));
        });
        if w.review_values.loading() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Reading Helm values and target chart defaults…");
            });
        }
        if let Some(Err(error)) = &w.review_values.value {
            ui.add(egui::Label::new(RichText::new(error).color(p.error)).wrap());
            retry_values = super::small_button(ui, "Retry reading values", p).clicked();
        }
        for (index, step) in plan.steps.iter().enumerate() {
            super::section(ui, &format!("{}. {}", index + 1, step.title), p);
            ui.add(egui::Label::new(&step.why).wrap());
            match &step.action {
                StepAction::IstioctlApply { overlay, .. } => {
                    if overlay.trim().is_empty() {
                        ui.add(
                            egui::Label::new(
                                RichText::new(
                                    "No install file: istioctl will use profile defaults and the flags below.",
                                )
                                .color(p.warning),
                            )
                            .wrap(),
                        );
                    } else {
                        review_yaml(ui, "Configuration to apply", overlay, true, p);
                    }
                    if !w.cfg.istioctl_args.trim().is_empty() {
                        ui.add(egui::Label::new(format!("Extra flags: {}", w.cfg.istioctl_args)).wrap());
                        ui.add(egui::Label::new("Extra flags take precedence over the install configuration. Check any additional -f files before running.").wrap());
                    }
                }
                StepAction::HelmUpgrade { set, .. } | StepAction::HelmInstall { set, .. } => {
                    if let Some(Ok(review)) = &w.review_values.value {
                        let (chart, version, source) = helm_values_source(&step.action).unwrap();
                        let custom = source
                            .and_then(|source| review.custom.iter().find(|(r, _)| r == source))
                            .map(|(_, text)| text.as_str())
                            .unwrap_or("");
                        if custom.trim().is_empty() {
                            ui.label("No custom values; target chart defaults will be used.");
                        } else {
                            review_yaml(ui, &format!("Values to preserve · step {}", index + 1), custom, true, p);
                        }
                        if let Some(defaults) = review.defaults.get(&(chart.to_string(), version.to_string())) {
                            review_yaml(
                                ui,
                                &format!("Chart defaults · step {} · {chart} {version}", index + 1),
                                defaults,
                                false,
                                p,
                            );
                        }
                    }
                    if !set.is_empty() {
                        ui.add(
                            egui::Label::new(format!("Overrides: {}", set.join(", ")))
                                .wrap()
                                .selectable(true),
                        );
                    }
                }
                _ => {}
            }
            super::command_block(ui, &step.action.full_command(), p);
            ui.add_space(space::S);
        }
        for issue in &plan.issues {
            ui.add(egui::Label::new(RichText::new(&issue.message).color(p.warning)).wrap());
        }
    });
    let mut proceed = false;
    footer(
        ui,
        |ui| {
            if ui.add(super::Button::new("Back", p)).clicked() {
                w.review_plan = None;
                w.review_values = Loadable::default();
            }
        },
        |ui| {
            proceed = ui
                .add_enabled(ready, super::Button::new("Continue to run", p).primary())
                .clicked();
        },
    );
    if retry_values {
        w.review_values = Loadable::default();
    }
    if proceed && let Some(mut plan) = w.review_plan.take() {
        let result = match &w.review_values.value {
            Some(Ok(review)) => freeze_review_values(&mut plan, review),
            _ if !needs_values => Ok(()),
            _ => Err(anyhow::anyhow!("Review Helm values first")),
        };
        if let Err(error) = result {
            w.review_values.value = Some(Err(error.to_string()));
            w.review_plan = Some(plan);
        } else {
            w.runs = plan.steps.iter().map(|_| StepRun::default()).collect();
            w.planned = Some(plan);
        }
    }
}

/// The version, revision and control plane (or tag) the mode is about.
fn basics(ui: &mut egui::Ui, w: &mut Wizard, mesh: &Mesh, helm: &Helm, ctx: &egui::Context, p: &Palette) {
    let mode = w.cfg.mode;
    super::section(
        ui,
        match mode {
            Mode::InPlace | Mode::Canary => "Version",
            Mode::Promote => "Tag",
            Mode::Abort => "Canary",
        },
        p,
    );
    super::card_rows(ui, p, |ui| match mode {
        Mode::InPlace | Mode::Canary => {
            setting(ui, "Upgrade to version", "", p, |ui| {
                version_select(ui, w, helm, ctx, p);
            });
            if mode == Mode::Canary {
                setting(
                    ui,
                    "New revision",
                    "Named after the version unless you change it",
                    p,
                    |ui| {
                        if super::text_field(ui, &mut w.cfg.revision, "from the version", 200.0).changed() {
                            w.revision_auto = false;
                        }
                    },
                );
            }
            setting(ui, "Current control plane", "", p, |ui| {
                if mesh.planes.len() > 1 {
                    let mut from = w.cfg.from.clone();
                    if revision_select(ui, &mut from, mesh, None, p) {
                        w.cfg.from = from;
                        w.cfg.reset_selection(mesh);
                    }
                } else {
                    ui.label(RichText::new(&w.cfg.from).semibold());
                }
            });
        }
        Mode::Promote => {
            setting(ui, "Tag", "", p, |ui| {
                ui.horizontal(|ui| {
                    if super::text_field(ui, &mut w.cfg.tag, "stable", 200.0).changed() {
                        w.cfg.reset_selection(mesh);
                    }
                    if !mesh.tags.is_empty() {
                        super::select(ui, "Existing", 120.0, p, |ui| {
                            for (tag, rev) in &mesh.tags {
                                if ui
                                    .selectable_label(w.cfg.tag == *tag, format!("{tag} -> {rev}"))
                                    .clicked()
                                {
                                    w.cfg.tag = tag.clone();
                                    w.cfg.reset_selection(mesh);
                                    ui.close();
                                }
                            }
                        });
                    }
                });
            });
            setting(ui, "Point it at", "", p, |ui| {
                revision_select(ui, &mut w.cfg.revision, mesh, None, p);
            });
        }
        Mode::Abort => {
            setting(ui, "Canary to remove", "", p, |ui| {
                let mut revision = w.cfg.revision.clone();
                if revision_select(ui, &mut revision, mesh, Some(&w.cfg.from.clone()), p) {
                    w.cfg.revision = revision;
                    w.cfg.reset_selection(mesh);
                }
            });
            setting(ui, "Go back to", "", p, |ui| {
                let mut from = w.cfg.from.clone();
                if revision_select(ui, &mut from, mesh, Some(&w.cfg.revision.clone()), p) {
                    w.cfg.from = from;
                    w.cfg.reset_selection(mesh);
                }
            });
        }
    });
}

/// Which tags move to the other revision.
fn tags_section(ui: &mut egui::Ui, w: &mut Wizard, mesh: &Mesh, p: &Palette) {
    let canary = w.cfg.mode == Mode::Canary;
    let source = if canary {
        w.cfg.from.clone()
    } else {
        w.cfg.revision.clone()
    };
    let tags = istio::tags_of(mesh, &source);
    super::section(ui, "Revision tags", p);
    super::card_rows(ui, p, |ui| {
        let (label, hint) = if canary {
            (
                "Tags to move",
                "Namespaces that follow these tags switch to the new version, with no relabelling",
            )
        } else {
            (
                "Tags to move back",
                "Namespaces that follow these tags return to the old version",
            )
        };
        setting(ui, label, if tags.is_empty() { "" } else { hint }, p, |ui| {
            tag_checks(ui, &tags, &mut w.cfg.move_tags, p);
        });
        if canary && w.cfg.move_tags.is_empty() {
            setting(
                ui,
                "New tag (optional)",
                "Namespaces are labelled with the tag, so later upgrades only move the tag",
                p,
                |ui| {
                    super::text_field(ui, &mut w.cfg.tag, "stable", 200.0);
                },
            );
        }
    });
}

fn namespaces_section(ui: &mut egui::Ui, w: &mut Wizard, mesh: &Mesh, p: &Palette) {
    let hint = match w.cfg.mode {
        Mode::InPlace | Mode::Canary => "Their pods are replaced so the sidecars come from the new version",
        Mode::Promote => "The namespaces on the tag, restarted after it moves",
        Mode::Abort => "The namespaces on the canary, restarted after they return",
    };
    let injected: Vec<&istio::NamespaceInfo> = mesh
        .namespaces
        .iter()
        .filter(|n| n.binding != istio::Binding::None)
        .collect();
    super::section(ui, "Namespaces", p);
    super::card_rows(ui, p, |ui| {
        setting(ui, "Restart", hint, p, |ui| {
            let title = format!("{} of {} namespaces", w.cfg.namespaces.len(), injected.len());
            egui::CollapsingHeader::new(RichText::new(title).semibold())
                .id_salt("istio-config-namespaces")
                .default_open(false)
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        if super::small_button(ui, "All", p).clicked() {
                            w.cfg.namespaces = injected.iter().map(|n| n.name.clone()).collect();
                        }
                        if super::small_button(ui, "None", p).clicked() {
                            w.cfg.namespaces.clear();
                        }
                    });
                    super::scroll_within(
                        ui,
                        0.0,
                        egui::ScrollArea::vertical()
                            .max_height(220.0)
                            .id_salt("istio-config-ns"),
                        |area, ui| {
                            area.show(ui, |ui| {
                                for n in &injected {
                                    let mut on = w.cfg.namespaces.contains(&n.name);
                                    let label = format!("{}   {}", n.name, n.binding.label());
                                    if super::checkbox(ui, &mut on, &label, p).changed() {
                                        if on {
                                            w.cfg.namespaces.push(n.name.clone());
                                        } else {
                                            w.cfg.namespaces.retain(|x| x != &n.name);
                                        }
                                    }
                                }
                                if injected.is_empty() {
                                    ui.label(RichText::new("No namespace is bound to a revision.").color(p.muted));
                                }
                            })
                        },
                    );
                });
        });
    });
}

/// What to do with the old control plane once the new one is running.
fn after_section(ui: &mut egui::Ui, w: &mut Wizard, p: &Palette) {
    super::section(ui, "When it works", p);
    super::card_rows(ui, p, |ui| {
        setting(ui, "Old control plane", "", p, |ui| {
            let label = format!("Remove {} at the end", w.cfg.from);
            super::checkbox(ui, &mut w.cfg.retire_old, &label, p);
        });
        // Moving the `default` tag already does this.
        if !w.cfg.move_tags.iter().any(|t| t == "default") {
            setting(ui, "Default revision", "", p, |ui| {
                super::checkbox(ui, &mut w.cfg.make_default, "Make the new revision the default", p);
            });
        }
    });
}

/// Whether the sidecars get their network rules from istio-cni. It has to be confirmed here, because
/// the plan is blocked while the proxies use it and this is off.
fn cni_section(ui: &mut egui::Ui, w: &mut Wizard, mesh: &Mesh, p: &Palette) {
    super::section(ui, "istio-cni", p);
    ui.add(
        egui::Label::new(
            RichText::new(
                "Pods on clusters such as GKE cannot have NET_ADMIN. With istio-cni the sidecar needs no init container that asks for it.",
            )
            .color(p.muted)
            .size(12.0),
        )
        .wrap(),
    );
    ui.add_space(space::S);
    super::card_rows(ui, p, |ui| {
        setting(
            ui,
            "Use istio-cni",
            "Written to the install configuration as components.cni.enabled, or set as pilot.cni.enabled for Helm",
            p,
            |ui| {
                super::checkbox(ui, &mut w.cfg.cni, "Yes, use istio-cni", p);
                ui.label(RichText::new(cni_evidence(mesh)).color(p.muted).size(12.0));
            },
        );
    });
}

fn cni_evidence(mesh: &Mesh) -> String {
    match (mesh.cni_proxies(), mesh.init_proxies()) {
        (0, 0) => "No proxies yet, so nothing shows which mode the mesh uses.".into(),
        (c, 0) => format!("All {c} proxies use istio-cni."),
        (0, i) => format!("All {i} proxies use an init container that needs NET_ADMIN (istio-init)."),
        (c, i) => format!("{c} proxies use istio-cni, {i} use istio-init, which needs NET_ADMIN."),
    }
}

/// The settings istioctl installs with. They come from the cluster, and can be edited before they are used.
fn install_config(ui: &mut egui::Ui, w: &mut Wizard, p: &Palette) {
    super::section(ui, "Install configuration", p);
    ui.add(
        egui::Label::new(
            RichText::new(
                "istioctl installs from a file, so the new version starts from the defaults unless it is given your settings again.",
            )
            .color(p.muted)
            .size(12.0),
        )
        .wrap(),
    );
    ui.add_space(space::S);
    super::card_rows(ui, p, |ui| {
        setting(ui, "Settings to keep", "", p, |ui| {
            if w.overlay.loading() {
                ui.horizontal(|ui| {
                    ui.add(egui::Spinner::new());
                    ui.label(RichText::new("Reading them from the cluster…").color(p.muted));
                });
            }
            if let Some(Err(e)) = &w.overlay.value {
                ui.add(egui::Label::new(RichText::new(first_line(e)).color(p.warning).size(12.0)).wrap());
            }
            let title = if w.cfg.overlay.trim().is_empty() {
                "None found".to_string()
            } else {
                format!("Read from the cluster ({} lines)", w.cfg.overlay.lines().count())
            };
            egui::CollapsingHeader::new(RichText::new(title).semibold())
                .id_salt("istio-config-overlay")
                .default_open(false)
                .show(ui, |ui| {
                    let edit = ui.add(
                        egui::TextEdit::multiline(&mut w.cfg.overlay)
                            .code_editor()
                            .desired_width(f32::INFINITY)
                            .desired_rows(12),
                    );
                    if edit.changed() {
                        w.overlay_edited = true;
                    }
                    if super::small_button(ui, "Read again from the cluster", p).clicked() {
                        w.overlay_for = None;
                        w.overlay_edited = false;
                    }
                });
        });
        setting(
            ui,
            "Extra flags",
            "Added to the command, for what the cluster doesn't keep, such as the profile",
            p,
            |ui| {
                super::text_field(ui, &mut w.cfg.istioctl_args, "e.g. --set profile=default", 320.0);
            },
        );
    });
}

/// Keeps the revision name in step with the version until the user writes their own.
fn auto_revision(w: &mut Wizard) {
    if w.cfg.mode == Mode::Canary && (w.revision_auto || w.cfg.revision.is_empty()) {
        w.cfg.revision = istio::revision_name(&w.cfg.version);
        w.revision_auto = true;
    }
}

/// Lists the released Istio versions from the Helm repository. The chart version is the Istio
/// version, so the list serves both drivers.
fn load_versions(w: &mut Wizard, helm: &Helm, ctx: &egui::Context) {
    let h = helm.clone();
    w.versions.start(ctx, async move {
        istio::ensure_repo(&h, true).await?;
        h.chart_versions(format!("{REPO_NAME}/istiod")).await
    });
}

/// The newest release in the list: the highest stable SemVer. Pre-releases such as `1.32.0-rc.1`
/// are left out.
fn latest_version(list: &[Chart]) -> Option<String> {
    list.iter()
        .filter_map(|c| {
            let v = semver::Version::parse(&c.version).ok()?;
            v.pre.is_empty().then(|| (v, c.version.clone()))
        })
        .max_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, text)| text)
}

/// The version to upgrade to, picked from the released versions. They load on their own when the
/// settings open. If they cannot be listed, the error, a retry and a text field stand in.
fn version_select(ui: &mut egui::Ui, w: &mut Wizard, helm: &Helm, ctx: &egui::Context, p: &Palette) {
    if w.versions.idle() {
        load_versions(w, helm, ctx);
    }
    if w.versions.loading() {
        ui.horizontal(|ui| {
            ui.add(egui::Spinner::new());
            ui.label(RichText::new("Loading versions…").color(p.muted));
        });
        return;
    }
    let mut picked = None;
    let mut error = None;
    match &w.versions.value {
        Some(Ok(list)) if !list.is_empty() => {
            let label = if w.cfg.version.is_empty() {
                "Choose a version"
            } else {
                w.cfg.version.as_str()
            };
            let newest = latest_version(list);
            super::select(ui, label, 160.0, p, |ui| {
                super::scroll_within(
                    ui,
                    f32::from(ui.spacing().menu_margin.right),
                    egui::ScrollArea::vertical().max_height(320.0),
                    |area, ui| {
                        area.show(ui, |ui| {
                            for chart in list.iter().take(60) {
                                let text = if newest.as_deref() == Some(chart.version.as_str()) {
                                    format!("{} (latest)", chart.version)
                                } else {
                                    chart.version.clone()
                                };
                                if ui.selectable_label(w.cfg.version == chart.version, text).clicked() {
                                    picked = Some(chart.version.clone());
                                    ui.close();
                                }
                            }
                        })
                    },
                );
            });
        }
        Some(Ok(_)) => error = Some("No Istio versions were listed".to_string()),
        Some(Err(e)) => error = Some(first_line(e).to_string()),
        None => {}
    }
    if let Some(v) = picked {
        w.cfg.version = v;
        auto_revision(w);
    }
    if let Some(e) = error {
        ui.horizontal(|ui| {
            ui.label(RichText::new(e).color(p.error).size(12.0));
            if super::small_button(ui, "Retry", p).clicked() {
                load_versions(w, helm, ctx);
            }
        });
        if super::text_field(ui, &mut w.cfg.version, "e.g. 1.31.3", 120.0).changed() {
            auto_revision(w);
        }
    }
}

fn current_run(runs: &[StepRun]) -> Option<usize> {
    runs.iter()
        .position(|r| r.load.loading() || r.check.loading())
        .or_else(|| runs.iter().position(|r| !r.done))
}

fn run_status(run: &StepRun, current: bool) -> &'static str {
    if run.check.loading() {
        "Re-checking"
    } else if run.load.loading() {
        "Running"
    } else if run.done {
        "Completed"
    } else if matches!(run.load.value, Some(Err(_))) {
        "Failed"
    } else if current {
        "Ready"
    } else {
        "Waiting"
    }
}

/// How a step reads in the list: its status word, and the colour that goes with it.
fn step_status(run: &StepRun, current: bool, cancelled: bool, p: &Palette) -> (&'static str, egui::Color32) {
    let status = if cancelled && !run.done {
        "Cancelled"
    } else {
        run_status(run, current)
    };
    match status {
        "Completed" => ("Done", p.ok),
        "Running" => ("Running…", p.pending),
        "Re-checking" => ("Re-checking…", p.pending),
        "Failed" => ("Failed", p.error),
        "Ready" => ("Ready", p.accent),
        "Cancelled" => ("Cancelled", p.muted),
        _ => ("Waiting", p.muted),
    }
}

/// Kept above the list: what is being run, how far it is, and one bar that shows every step at once.
fn run_summary(ui: &mut egui::Ui, w: &Wizard, steps: &[Step], current: Option<usize>, p: &Palette) {
    let total = steps.len();
    let done = w.runs.iter().filter(|r| r.done).count();
    ui.horizontal(|ui| {
        ui.label(RichText::new(format!("{} · {}", w.cfg.mode.label(), w.cfg.driver.label())).color(p.muted));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if w.cancelled {
                ui.label(RichText::new("Upgrade cancelled").semibold().color(p.warning));
            } else if current.is_none() {
                ui.label(RichText::new(format!("All {total} steps done")).semibold().color(p.ok));
            } else {
                ui.label(RichText::new(format!("{done} of {total} done")).semibold());
            }
        });
    });
    if total > 0 {
        const GAP: f32 = 3.0;
        let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 6.0), egui::Sense::hover());
        let width = (rect.width() - GAP * (total - 1) as f32) / total as f32;
        for (index, run) in w.runs.iter().enumerate() {
            let (_, color) = step_status(run, current == Some(index), w.cancelled, p);
            let color = if color == p.muted { p.border } else { color };
            let from = egui::pos2(rect.left() + index as f32 * (width + GAP), rect.top());
            ui.painter().rect_filled(
                egui::Rect::from_min_size(from, egui::vec2(width, rect.height())),
                3.0,
                color,
            );
        }
    }
    if w.cancelled {
        ui.add(egui::Label::new("Existing cluster changes were kept. This cancelled run is read-only.").wrap());
    }
}

/// The line that stands for a step: a marker for its state, its title, its status, and a chevron.
/// Returns true when it was clicked, to open or close the step.
fn step_header(
    ui: &mut egui::Ui,
    index: usize,
    step: &Step,
    status: (&'static str, egui::Color32),
    open: bool,
    p: &Palette,
) -> bool {
    const MARKER: f32 = 10.0;
    let (label, color) = status;
    let (rect, response) = ui.allocate_exact_size(egui::vec2(ui.available_width(), space::XL), egui::Sense::click());
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    response.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::WidgetType::Button,
            true,
            format!("Step {}: {} · {label}", index + 1, step.title),
        )
    });
    let painter = ui.painter();
    let center = egui::pos2(rect.left() + MARKER, rect.center().y);
    let live = matches!(label, "Ready" | "Running…" | "Re-checking…");
    match label {
        "Done" => {
            painter.circle_filled(center, MARKER, color);
            let tick = |x: f32, y: f32| center + egui::vec2(x, y);
            painter.add(egui::Shape::line(
                vec![tick(-4.0, 0.5), tick(-1.2, 3.5), tick(4.5, -3.0)],
                egui::Stroke::new(2.0, p.bg),
            ));
        }
        "Failed" => {
            painter.circle_filled(center, MARKER, color);
            painter.text(
                center,
                egui::Align2::CENTER_CENTER,
                "!",
                egui::FontId::new(13.0, crate::theme::semibold()),
                p.bg,
            );
        }
        _ => {
            let ring = if live { color } else { p.border };
            if live {
                painter.circle_filled(center, MARKER, p.tint(color, p.card, 0.15));
            }
            painter.circle_stroke(center, MARKER, egui::Stroke::new(if live { 2.0 } else { 1.5 }, ring));
            painter.text(
                center,
                egui::Align2::CENTER_CENTER,
                (index + 1).to_string(),
                egui::FontId::proportional(12.0),
                if live { color } else { p.muted },
            );
        }
    }

    let chevron = egui::pos2(rect.right() - space::XS - 3.0, rect.center().y);
    let icon = if open {
        super::Icon::ChevronDown
    } else {
        super::Icon::ChevronRight
    };
    icon.paint(painter, chevron, super::glyph::SIZE_S, p.muted);
    let status_galley = painter.layout_no_wrap(label.to_string(), egui::FontId::proportional(12.0), color);
    let status_x = chevron.x - space::M - status_galley.size().x;
    painter.galley(
        egui::pos2(status_x, rect.center().y - status_galley.size().y / 2.0),
        status_galley,
        color,
    );

    let (family, text) = if live || label == "Failed" {
        (crate::theme::semibold(), p.text)
    } else if label == "Done" {
        (egui::FontFamily::Proportional, p.text)
    } else {
        (egui::FontFamily::Proportional, p.muted)
    };
    let left = rect.left() + MARKER * 2.0 + space::S;
    let wrap = (status_x - space::S - left).max(24.0);
    let mut job = egui::text::LayoutJob::simple(step.title.clone(), egui::FontId::new(13.5, family), text, wrap);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('…');
    let title = painter.layout_job(job);
    let cut = title.size().x >= wrap - 2.0;
    painter.galley(egui::pos2(left, rect.center().y - title.size().y / 2.0), title, text);
    if cut {
        return response.on_hover_text(&step.title).clicked();
    }
    response.clicked()
}

#[allow(clippy::too_many_arguments)]
fn steps(
    ui: &mut egui::Ui,
    w: &mut Wizard,
    mesh: &Mesh,
    helm: &Helm,
    istioctl: &Istioctl,
    conn: &Arc<Connection>,
    p: &Palette,
    actions: &mut Vec<Action>,
    show_history: &mut bool,
) {
    let ctx = ui.ctx().clone();
    let Some(planned_steps) = w.planned.as_ref().map(|pl| pl.steps.clone()) else {
        return;
    };
    let started = w
        .runs
        .iter()
        .any(|r| r.load.loading() || r.done || r.load.value.is_some());
    let current = if w.cancelled { None } else { current_run(&w.runs) };

    run_summary(ui, w, &planned_steps, current, p);
    for issue in w.planned.as_ref().map(|pl| pl.issues.clone()).unwrap_or_default() {
        ui.add(egui::Label::new(RichText::new(format!("!  {}", issue.message)).color(p.warning)).wrap());
    }

    // The list follows the run, scrolling to a step once when it becomes the current one.
    let scroll_to = if w.focused == current { None } else { current };
    w.focused = current;

    let busy = w.busy() || w.cancel_requested || w.cancelled;
    let mut run_index = None;
    let mut recheck_index = None;
    body(ui, "istio-run", 0.0, |ui| {
        for (i, step) in planned_steps.iter().enumerate() {
            let waiting_on_earlier = w.runs[..i].iter().any(|r| !r.done);
            let blockers = step.retires.as_deref().map(|rev| mesh.in_use(rev)).unwrap_or_default();
            let run = &mut w.runs[i];
            let is_current = current == Some(i);
            let status = step_status(run, is_current, w.cancelled, p);
            // The step in progress, or one that needs attention, is open; the rest are one line each.
            let open = w
                .expanded
                .get(&i)
                .copied()
                .unwrap_or(matches!(status.0, "Ready" | "Running…" | "Re-checking…" | "Failed"));
            let card = egui::Frame::new()
                .fill(if is_current {
                    p.tint(p.accent, p.card, 0.06)
                } else {
                    p.card
                })
                .stroke(egui::Stroke::new(
                    1.0,
                    if is_current {
                        p.tint(p.accent, p.border, 0.5)
                    } else {
                        p.border
                    },
                ))
                .corner_radius(super::radius::M)
                .inner_margin(margin(space::M))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    if step_header(ui, i, step, status, open, p) {
                        w.expanded.insert(i, !open);
                    }
                    if open {
                        step_body(
                            ui,
                            i,
                            step,
                            run,
                            mesh,
                            &w.cfg,
                            waiting_on_earlier,
                            busy,
                            w.cancelled,
                            &blockers,
                            p,
                            &mut run_index,
                            &mut recheck_index,
                            actions,
                        );
                    }
                });
            if scroll_to == Some(i) {
                card.response.scroll_to_me(Some(Align::TOP));
            }
            ui.add_space(space::XS);
        }
    });

    let can_go_back = !started && !w.cancelled && !w.cancel_requested;
    let can_cancel = !w.terminal() && !w.cancel_requested;
    let show_cancel = !w.terminal();
    let (mut back, mut cancel) = (false, false);
    footer(
        ui,
        |ui| {
            back = ui
                .add_enabled(can_go_back, super::Button::new("Back", p))
                .on_disabled_hover_text("Steps have started; finish them before changing the plan")
                .clicked();
        },
        |ui| {
            if show_cancel {
                cancel = ui
                    .add_enabled(can_cancel, super::Button::new("Cancel upgrade", p))
                    .clicked();
            }
        },
    );
    if back {
        w.review_plan = w.planned.take();
        w.runs.clear();
        w.expanded.clear();
        w.focused = None;
        return;
    }
    if cancel {
        if w.cancellation_impact().is_empty() {
            w.request_cancel();
            *show_history = true;
        } else {
            w.confirm_cancel = true;
        }
        return;
    }

    if w.cancel_requested || w.cancelled {
        return;
    }
    if let Some(i) = recheck_index {
        w.runs[i].confirming = false;
        if let StepAction::Restart { namespaces } = &planned_steps[i].action {
            w.runs[i].check = Loadable::default();
            w.runs[i].check.start(
                &ctx,
                istio::recheck_restart(conn.clone(), namespaces.clone(), w.cfg.target_version(mesh)),
            );
        }
    }

    if let Some(i) = run_index {
        let step = planned_steps[i].clone();
        w.runs[i].confirming = false;
        let (h, ic, cn, version) = (helm.clone(), istioctl.clone(), conn.clone(), w.cfg.target_version(mesh));
        w.runs[i]
            .load
            .start(&ctx, istio::run_planned_step(step, version, h, ic, cn));
    }
}

/// What an open step shows: why it is run, the command, what came of it, and what can be done now.
#[allow(clippy::too_many_arguments)]
fn step_body(
    ui: &mut egui::Ui,
    index: usize,
    step: &Step,
    run: &mut StepRun,
    mesh: &Mesh,
    cfg: &Config,
    waiting_on_earlier: bool,
    busy: bool,
    cancelled: bool,
    blockers: &[String],
    p: &Palette,
    run_index: &mut Option<usize>,
    recheck_index: &mut Option<usize>,
    actions: &mut Vec<Action>,
) {
    let failed = matches!(run.load.value, Some(Err(_))) && !run.done && !run.load.loading();
    ui.add_space(space::XS);
    ui.add(egui::Label::new(RichText::new(&step.why).color(p.muted).size(12.0)).wrap());

    let command = step.action.command();
    egui::Frame::new()
        .fill(super::field_fill(p))
        .corner_radius(super::radius::S)
        .inner_margin(margin(space::S))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add(
                egui::Label::new(RichText::new(&command).monospace().size(12.0))
                    .wrap()
                    .selectable(true),
            );
        });

    if let StepAction::Verify { namespaces } = &step.action {
        verify_summary(ui, namespaces, mesh, cfg, p);
    }

    if let Some(Err(e)) = &run.load.value
        && !run.done
        && !run.load.loading()
    {
        ui.add(egui::Label::new(RichText::new(e).color(p.error).size(12.0)).wrap());
    }
    if !run.output.is_empty() {
        egui::CollapsingHeader::new(RichText::new("Output").size(12.0).color(p.muted))
            .id_salt(("istio-output", index))
            .show(ui, |ui| {
                ui.add(
                    egui::Label::new(RichText::new(&run.output).monospace().size(11.5))
                        .wrap()
                        .selectable(true),
                );
            });
    }
    let target_version = cfg.target_version(mesh);
    if !cancelled && matches!(step.action, StepAction::Restart { .. }) && run.done && !target_version.is_empty() {
        recheck_section(ui, index, run, &target_version, busy, recheck_index, p);
    }
    for reason in blockers {
        ui.label(
            RichText::new(format!("Still in use: {reason}"))
                .color(p.warning)
                .size(12.0),
        );
    }

    ui.add_space(space::XS);
    ui.horizontal(|ui| {
        'act: {
            if cancelled || run.done || run.load.loading() {
                break 'act;
            }
            let can_run = !waiting_on_earlier && !busy && blockers.is_empty();
            let verify = matches!(step.action, StepAction::Verify { .. });
            if run.confirming {
                ui.label(RichText::new("This changes the running mesh.").color(p.warning));
                if ui
                    .add_enabled(can_run, super::Button::new("Confirm", p).danger())
                    .clicked()
                {
                    *run_index = Some(index);
                }
                if ui.add(super::Button::new("Cancel", p)).clicked() {
                    run.confirming = false;
                }
                break 'act;
            }
            let label = if verify {
                "Check proxies"
            } else if failed {
                "Retry"
            } else {
                "Run"
            };
            let mut button = super::Button::new(label, p);
            if !step.destructive || verify {
                button = button.primary();
            }
            if ui.add_enabled(can_run, button).clicked() {
                if step.destructive && !verify {
                    run.confirming = true;
                } else {
                    *run_index = Some(index);
                }
            }
            // No istioctl, or one of another version: Preferences has the install.
            let needs_istioctl = match &run.load.value {
                Some(Err(e)) => {
                    e.contains("istioctl") && (e.contains("No istioctl was found") || e.contains("Preferences"))
                }
                _ => false,
            };
            if failed && needs_istioctl && ui.add(super::Button::new("Open Preferences", p).small()).clicked() {
                actions.push(Action::ShowPreferences);
            }
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if super::small_button(ui, "Copy", p)
                .on_hover_text("Copy the command")
                .clicked()
            {
                super::copy(ui.ctx(), step.action.full_command(), "command");
            }
        });
    });
}

/// Looks again after a restart: restarts the workloads whose pods still run another version, and
/// leaves alone the ones already rolling out, so it can be pressed again until every proxy is on
/// the target.
fn recheck_section(
    ui: &mut egui::Ui,
    index: usize,
    run: &mut StepRun,
    target: &str,
    busy: bool,
    recheck_index: &mut Option<usize>,
    p: &Palette,
) {
    ui.horizontal(|ui| {
        if run.check.loading() {
            ui.label(RichText::new("Re-checking…").color(p.muted).size(12.0));
        } else if run.confirming {
            ui.label(
                RichText::new(format!("Restarts the pods still on a version other than {target}."))
                    .color(p.warning)
                    .size(12.0),
            );
            if ui
                .add_enabled(!busy, super::Button::new("Confirm", p).danger())
                .clicked()
            {
                *recheck_index = Some(index);
            }
            if ui.add(super::Button::new("Cancel", p)).clicked() {
                run.confirming = false;
            }
        } else if ui
            .add_enabled(!busy, super::Button::new("Re-check", p))
            .on_hover_text(
                "Restarts the workloads still running an older proxy. Ones already rolling out are left alone.",
            )
            .clicked()
        {
            run.confirming = true;
        }
    });
    match &run.check.value {
        Some(Ok(text)) => {
            ui.add(
                egui::Label::new(RichText::new(text).monospace().size(11.5))
                    .wrap()
                    .selectable(true),
            );
        }
        Some(Err(e)) => {
            ui.add(egui::Label::new(RichText::new(e).color(p.error).size(12.0)).wrap());
        }
        None => {}
    }
}

/// Which proxies run which version now: the total, and the namespaces that still run something
/// other than the version being moved to.
fn verify_summary(ui: &mut egui::Ui, namespaces: &[String], mesh: &Mesh, cfg: &Config, p: &Palette) {
    let target = cfg.target_version(mesh);
    let mut total: std::collections::BTreeMap<String, usize> = Default::default();
    let mut stale = Vec::new();
    for ns in namespaces {
        let versions = mesh.proxy_versions(ns);
        for (version, n) in &versions {
            *total.entry(version.clone()).or_insert(0) += n;
        }
        if !target.is_empty() && versions.keys().any(|v| *v != target) {
            stale.push((ns, versions));
        }
    }
    if total.is_empty() {
        ui.label(RichText::new("No proxies in these namespaces").color(p.muted));
        return;
    }
    let text = total
        .iter()
        .map(|(v, n)| format!("{n}× {v}"))
        .collect::<Vec<_>>()
        .join(", ");
    ui.label(RichText::new(format!("Proxies now: {text}")).semibold());
    for (ns, versions) in stale.iter().take(10) {
        let text = versions
            .iter()
            .map(|(v, n)| format!("{n}× {v}"))
            .collect::<Vec<_>>()
            .join(", ");
        ui.label(RichText::new(format!("{ns}: {text}")).color(p.warning));
    }
    if stale.len() > 10 {
        ui.label(
            RichText::new(format!(
                "… and {} more namespaces on an older version",
                stale.len() - 10
            ))
            .color(p.muted),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::k8s::istio::{Tool, discover, removal_action, removal_blocker};
    use kube::api::DynamicObject;
    use serde_json::json;

    fn object(value: serde_json::Value) -> Arc<DynamicObject> {
        Arc::new(serde_json::from_value(value).unwrap())
    }

    fn istiod(revision: &str, version: &str) -> Arc<DynamicObject> {
        object(json!({
            "apiVersion": "apps/v1", "kind": "Deployment",
            "metadata": {"name": format!("istiod-{revision}"), "namespace": "istio-system",
                "labels": {"app": "istiod", "istio.io/rev": revision}},
            "spec": {"replicas": 1, "template": {"spec": {"containers": [
                {"name": "discovery", "image": format!("docker.io/istio/pilot:{version}")}
            ]}}},
            "status": {"readyReplicas": 1}
        }))
    }

    fn shop(revision: &str) -> Arc<DynamicObject> {
        object(json!({
            "apiVersion": "v1", "kind": "Namespace",
            "metadata": {"name": "shop", "labels": {"istio.io/rev": revision}}
        }))
    }

    /// The mesh before the canary: only 1-30-4, with `shop` on it.
    fn before_canary() -> Mesh {
        discover(&[istiod("1-30-4", "1.30.4")], &[], &[shop("1-30-4")], &[])
    }

    /// A canary run of 1.31.4 that moved `shop`, as the wizard saves it.
    fn canary_record(mesh: &Mesh) -> Record {
        let mut w = Wizard::new(mesh);
        w.cfg.mode = Mode::Canary;
        w.cfg.driver = Driver::Istioctl;
        w.cfg.version = "1.31.4".into();
        w.cfg.revision = "1-31-4".into();
        w.cfg.from = "1-30-4".into();
        w.cfg.namespaces = vec!["shop".into()];
        w.cfg.retire_old = false;
        let planned = w.cfg.plan(mesh);
        assert!(!planned.blocked(), "the canary plan is blocked: {:?}", planned.issues);
        w.runs = planned.steps.iter().map(|_| StepRun::default()).collect();
        w.planned = Some(planned);
        w.record("cluster-a").expect("a planned run is saved")
    }

    #[test]
    fn a_canary_run_is_saved_with_its_plan_and_can_be_picked_up_again() {
        let mesh = before_canary();
        let mut record = canary_record(&mesh);
        assert_eq!(record.cluster, "cluster-a");
        assert_eq!(record.steps.len(), record.planned.steps.len());

        // The first step was running when the app closed: it must not look finished.
        record.steps[0].running = true;
        let w = Wizard::restore(&record, &mesh);
        assert_eq!(w.id, record.id);
        assert!(!w.runs[0].done);
        assert!(matches!(&w.runs[0].load.value, Some(Err(e)) if e == INTERRUPTED));
        assert_eq!(w.record("cluster-a").map(|r| r.id), Some(record.id.clone()));
        assert!(!w.terminal());
    }

    #[test]
    fn a_canary_can_be_moved_back_while_the_old_control_plane_runs() {
        let before = before_canary();
        let record = canary_record(&before);

        // After the move: both control planes run, and `shop` is on the new one.
        let after = discover(
            &[istiod("1-30-4", "1.30.4"), istiod("1-31-4", "1.31.4")],
            &[],
            &[shop("1-31-4")],
            &[],
        );
        assert_eq!(downgrade_blocker(&record, &after), None);
        let back = downgrade_wizard(&record, &after);
        assert_eq!(back.cfg.mode, Mode::Abort);
        assert_eq!(back.cfg.namespaces, vec!["shop".to_string()]);
        assert_eq!(back.parent.as_deref(), Some(record.id.as_str()));
        assert!(
            back.planned.is_none(),
            "a new downgrade must be reviewed before running"
        );
        let planned = back.review_plan.as_ref().unwrap();
        assert!(
            planned
                .steps
                .iter()
                .any(|s| s.title == "Remove the canary control plane (1-31-4)")
        );

        // Once the old control plane is gone there is nothing to go back to.
        let gone = discover(&[istiod("1-31-4", "1.31.4")], &[], &[shop("1-31-4")], &[]);
        assert_eq!(
            downgrade_blocker(&record, &gone).as_deref(),
            Some("The old control plane 1-30-4 is gone")
        );
    }

    #[test]
    fn an_in_place_upgrade_offers_no_downgrade() {
        let mesh = before_canary();
        let mut record = canary_record(&mesh);
        record.config.mode = Mode::InPlace;
        assert!(downgrade_blocker(&record, &mesh).is_some());
    }

    #[test]
    fn a_control_plane_is_removed_only_when_nothing_uses_it() {
        let mesh = discover(
            &[istiod("1-30-4", "1.30.4"), istiod("1-31-4", "1.31.4")],
            &[],
            &[shop("1-31-4")],
            &[],
        );
        let old = mesh.plane("1-30-4").unwrap();
        let new = mesh.plane("1-31-4").unwrap();
        assert_eq!(removal_blocker(&mesh, old), None);
        assert!(removal_blocker(&mesh, new).unwrap().contains("namespace"));
        assert!(matches!(
            removal_action(old),
            StepAction::Cli(Tool::Istioctl, args) if args == ["uninstall", "--revision", "1-30-4", "-y"]
        ));

        let alone = discover(&[istiod("1-31-4", "1.31.4")], &[], &[], &[]);
        let only = alone.plane("1-31-4").unwrap();
        assert_eq!(
            removal_blocker(&alone, only).as_deref(),
            Some("It is the only control plane")
        );
    }

    #[test]
    fn changing_source_keeps_user_edits_until_an_explicit_reload() {
        let mut mesh = before_canary();
        mesh.planes.push(istio::ControlPlane {
            revision: "1-31-4".into(),
            version: "1.31.4".into(),
            ..mesh.planes[0].clone()
        });
        let mut w = Wizard::new(&mesh);
        w.cfg.driver = Driver::Istioctl;
        w.overlay_for = Some(w.cfg.from.clone());
        w.cfg.overlay = "# my settings\nspec: {}".into();
        w.overlay_edited = true;
        w.cfg.from = "1-31-4".into();
        assert!(install_config_source(&w, &mesh).is_none());
        assert_eq!(w.cfg.overlay, "# my settings\nspec: {}");
        w.overlay_edited = false;
        w.overlay_for = None;
        assert_eq!(install_config_source(&w, &mesh).unwrap().revision, "1-31-4");
    }

    #[tokio::test]
    async fn a_running_step_finishes_in_background_and_restores_without_repeating_done_steps() {
        let mesh = before_canary();
        let record = canary_record(&mesh);
        let mut state = IstioState::pinned(mesh.clone());
        state.wizard = Some(Wizard::restore(&record, &mesh));
        state.wizard_open = false;
        let (send, receive) = tokio::sync::oneshot::channel();
        state.wizard.as_mut().unwrap().runs[0]
            .load
            .start(&egui::Context::default(), async { receive.await.map_err(Into::into) });
        let mut actions = vec![];
        state.poll_background("cluster-a", &mut actions);
        assert!(!state.wizard.as_ref().unwrap().runs[0].done);
        assert!(state.wizard.as_ref().unwrap().record("cluster-a").unwrap().steps[0].running);
        send.send("precheck completed".to_string()).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            loop {
                state.poll_background("cluster-a", &mut actions);
                if state.wizard.as_ref().unwrap().runs[0].done {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let saved = state.wizard.as_ref().unwrap().record("cluster-a").unwrap();
        assert!(!saved.steps[0].running);
        assert_eq!(saved.steps[0].output, "precheck completed");
        let dir = std::env::temp_dir().join(format!("kaleido-resume-{}", saved.id));
        let path = dir.join("history.json");
        istio_history::save_to(&path, &saved).unwrap();
        let loaded = istio_history::load_from(&path);
        let resumed = Wizard::restore(&loaded[0], &mesh);
        assert_eq!(resumed.id, record.id);
        assert!(resumed.runs[0].done);
        assert!(!resumed.runs[1].done);
        assert_eq!(resumed.runs[0].output, "precheck completed");
        assert!(!resumed.all_settled());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn skipped_prerequisites_in_old_histories_must_be_run_on_resume() {
        let mesh = before_canary();
        let mut record = canary_record(&mesh);
        record.steps[0].skipped = true;
        let resumed = Wizard::restore(&record, &mesh);
        assert!(!resumed.runs[0].done);
        assert!(!resumed.record("cluster-a").unwrap().steps[0].skipped);
        assert!(!resumed.all_settled());
    }

    #[test]
    fn helm_values_review_is_frozen_in_the_saved_execution_plan() {
        let release = ReleaseRef {
            name: "istiod-old".into(),
            namespace: "mesh".into(),
        };
        let custom = "meshConfig:\n  holdApplicationUntilProxyStarts: true\n".to_string();
        let action = StepAction::HelmInstall {
            release: ReleaseRef {
                name: "istiod-new".into(),
                namespace: "mesh".into(),
            },
            chart: "istio-release/istiod".into(),
            version: "1.31.4".into(),
            set: vec!["revision=new".into()],
            values_from: Some(release.clone()),
            values: None,
        };
        let mut plan = Planned {
            steps: vec![Step {
                title: "Install".into(),
                why: String::new(),
                destructive: false,
                retires: None,
                action,
            }],
            issues: vec![],
        };
        assert!(freeze_review_values(&mut plan, &ReviewValues::default()).is_err());
        let review = ReviewValues {
            custom: vec![(release, custom.clone())],
            ..ReviewValues::default()
        };
        freeze_review_values(&mut plan, &review).unwrap();
        let restored: Planned = serde_json::from_str(&serde_json::to_string(&plan).unwrap()).unwrap();
        assert!(
            matches!(&restored.steps[0].action, StepAction::HelmInstall { values: Some(values), set, .. }
            if values == &custom && set == &["revision=new"])
        );
        assert!(restored.steps[0].action.command().contains("<reviewed values>"));
        // Histories from before Review was added still load.
        let mut legacy = serde_json::to_value(&restored.steps[0].action).unwrap();
        legacy["HelmInstall"].as_object_mut().unwrap().remove("values");
        let old: StepAction = serde_json::from_value(legacy).unwrap();
        assert!(matches!(old, StepAction::HelmInstall { values: None, .. }));
    }

    #[test]
    fn review_does_not_create_an_executable_run_or_overwrite_config() {
        let mut state = IstioState::pinned(before_canary());
        state.open_wizard_at_review("1.31.4", "spec: {}\n");
        let w = state.wizard.as_ref().unwrap();
        assert!(w.review_plan.is_some());
        assert!(w.planned.is_none());
        assert!(w.record("cluster-a").is_none());
        assert!(w.runs.is_empty());
        assert!(install_config_source(w, &state.mesh).is_none());
    }

    #[tokio::test]
    async fn substep_indicator_tracks_running_failure_completion_and_restored_runs() {
        let mut runs = vec![StepRun::default(), StepRun::default(), StepRun::default()];
        assert_eq!(current_run(&runs), Some(0));
        assert_eq!(run_status(&runs[0], true), "Ready");
        assert_eq!(run_status(&runs[1], false), "Waiting");
        runs[0].done = true;
        assert_eq!(current_run(&runs), Some(1));
        let (_send, receive) = tokio::sync::oneshot::channel::<String>();
        runs[1]
            .load
            .start(&egui::Context::default(), async { receive.await.map_err(Into::into) });
        assert_eq!(current_run(&runs), Some(1));
        assert_eq!(run_status(&runs[1], true), "Running");
        runs[1].load = Loadable::default();
        runs[1].load.value = Some(Err("timeout".into()));
        assert_eq!(run_status(&runs[1], true), "Failed");
        assert_eq!(run_status(&runs[0], false), "Completed");
        for run in &mut runs {
            run.done = true;
        }
        assert_eq!(current_run(&runs), None);
        let mesh = before_canary();
        let mut record = canary_record(&mesh);
        record.steps[0].done = true;
        record.steps[1].running = true;
        let resumed = Wizard::restore(&record, &mesh);
        assert_eq!(current_run(&resumed.runs), Some(1));
        assert_eq!(run_status(&resumed.runs[1], true), "Failed");
    }

    #[test]
    fn cancellation_requires_confirmation_for_attempted_changes_even_after_failure() {
        let mesh = before_canary();
        let record = canary_record(&mesh);
        let mut w = Wizard::restore(&record, &mesh);
        assert!(w.cancellation_impact().is_empty());
        w.runs[0].done = true; // precheck only
        assert!(w.cancellation_impact().is_empty());
        let install = w
            .planned
            .as_ref()
            .unwrap()
            .steps
            .iter()
            .position(|s| matches!(s.action, StepAction::IstioctlApply { .. }))
            .unwrap();
        w.runs[install].load.value = Some(Err("install partially applied".into()));
        assert_eq!(w.cancellation_impact().len(), 1);
        w.request_cancel();
        assert!(w.cancelled);
        let cancelled = w.record("cluster-a").unwrap();
        assert!(cancelled.terminal());
        assert!(!cancelled.finished());
        let loaded: Record = serde_json::from_str(&serde_json::to_string(&cancelled).unwrap()).unwrap();
        assert!(Wizard::restore(&loaded, &mesh).cancelled);
        let mut legacy = serde_json::to_value(&record).unwrap();
        legacy.as_object_mut().unwrap().remove("cancelled");
        legacy.as_object_mut().unwrap().remove("cancel_requested");
        assert!(!serde_json::from_value::<Record>(legacy).unwrap().cancelled);
    }

    #[tokio::test]
    async fn cancellation_waits_for_the_current_mutation_and_preserves_its_result() {
        let mesh = before_canary();
        let record = canary_record(&mesh);
        let mut w = Wizard::restore(&record, &mesh);
        w.runs[0].done = true;
        let (send, receive) = tokio::sync::oneshot::channel();
        w.runs[1]
            .load
            .start(&egui::Context::default(), async { receive.await.map_err(Into::into) });
        assert!(!w.cancellation_impact().is_empty());
        w.request_cancel();
        assert!(w.cancel_requested && !w.cancelled);
        let mut releases = Loadable::default();
        let mut actions = vec![];
        poll_runs(&mut w, &mut releases, &mut actions);
        assert!(!w.cancelled);
        send.send("installed; existing revision remains".to_string()).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            while !w.cancelled {
                tokio::task::yield_now().await;
                poll_runs(&mut w, &mut releases, &mut actions);
            }
        })
        .await
        .unwrap();
        assert!(!w.cancel_requested);
        assert!(w.runs[1].done);
        assert_eq!(w.runs[1].output, "installed; existing revision remains");
        assert!(w.runs[2..].iter().all(|r| !r.done && !r.load.loading()));
        assert!(w.record("cluster-a").unwrap().cancelled);
    }
}
