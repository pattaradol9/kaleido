//! The Istio Upgrade page: what runs in the cluster, and a wizard that walks an in-place or canary
//! upgrade one step at a time. The steps themselves come from [`crate::k8s::istio`]; this view
//! shows each one with its command, runs it, and keeps the next one waiting until it is done.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use eframe::egui::{self, Align, Layout, RichText};

use super::flow::{body, footer, step_row, stepper};
use super::helm::{Loadable, helm_for, release_error};
use super::{margin, space};
use crate::app::{Action, ClusterView};
use crate::k8s::conn::Connection;
use crate::k8s::helm::{Chart, Helm, Release};
use crate::k8s::istio::{
    self, Action as StepAction, Config, Driver, IngressService, Istioctl, Mesh, Mode, NamespaceInfo, Planned,
    REPO_NAME, ReleaseRef, Severity, Step,
};
use crate::k8s::istio_backup;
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
    /// 0 = Upgrade history, 1 = Backups.
    history_tab: usize,
    /// Rollouts started from the namespaces table, by namespace.
    rollouts: BTreeMap<String, Loadable<String>>,
    /// Control plane removals started, by revision.
    removals: BTreeMap<String, Loadable<String>>,
    /// The control plane whose removal waits for a second click.
    confirm_removal: Option<String>,
    /// A clean uninstall of all of Istio, once started.
    uninstall: Loadable<String>,
    /// The uninstall confirmation is open.
    confirm_uninstall: bool,
    /// The saved history run whose deletion waits for a second click.
    confirm_delete_history: Option<String>,
    /// Saved pre-upgrade and manual Istio mesh snapshots.
    backups: Vec<istio_backup::Snapshot>,
    backups_loaded: bool,
    backup_job: Loadable<istio_backup::Snapshot>,
    confirm_delete_backup: Option<String>,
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
        sync_history(&mut self.history, self.wizard.as_mut(), cluster, !self.pinned);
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
        if self.uninstall.poll() {
            match &self.uninstall.value {
                Some(Ok(_)) => {
                    actions.push(Action::Toast("Istio was uninstalled from this cluster".into(), false));
                    self.releases = Loadable::default();
                }
                Some(Err(e)) => actions.push(Action::Toast(
                    format!("Uninstalling Istio failed: {}", first_line(e)),
                    true,
                )),
                None => {}
            }
        }
        if self.backup_job.poll() {
            match &self.backup_job.value {
                Some(Ok(snapshot)) => {
                    match self.backups.iter_mut().find(|b| b.id == snapshot.id) {
                        Some(existing) => *existing = snapshot.clone(),
                        None => self.backups.push(snapshot.clone()),
                    }
                    actions.push(Action::Toast(
                        format!("Istio backup saved ({})", snapshot.versions_summary()),
                        false,
                    ));
                }
                Some(Err(e)) => actions.push(Action::Toast(format!("Istio backup failed: {}", first_line(e)), true)),
                None => {}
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

type CachedPlan = (Config, Option<(u64, u64)>, Planned);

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
    confirm_delete: bool,
    /// Cached `istioctl` version check result for `istioctl_check_for`.
    istioctl_check: Loadable<Option<String>>,
    istioctl_check_for: Option<String>,
    /// Cached preview plan for Settings, keyed by `(cfg, mesh_key)`.
    cached_plan: Option<CachedPlan>,
    /// Set when the run state changes so `sync_history` skips cloning on idle frames.
    history_dirty: bool,
    /// True once an automatic pre-upgrade snapshot has been requested for this run.
    backup_saved: bool,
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
            confirm_delete: false,
            istioctl_check: Loadable::default(),
            istioctl_check_for: None,
            cached_plan: None,
            history_dirty: true,
            backup_saved: false,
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
        self.history_dirty = true;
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
        w.history_dirty = false;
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
fn sync_history(history: &mut Vec<Record>, wizard: Option<&mut Wizard>, cluster: &str, persist: bool) {
    let Some(w) = wizard else { return };
    if !w.history_dirty {
        return;
    }
    match w.record(cluster) {
        Some(record) => {
            if history.iter().find(|r| r.id == record.id) == Some(&record) {
                w.history_dirty = false;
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
            w.history_dirty = false;
        }
        None => {
            if history.iter().any(|r| r.id == w.id) {
                if persist && let Err(err) = istio_history::remove(&w.id) {
                    tracing::warn!("forgetting an Istio upgrade: {err:#}");
                }
                history.retain(|r| r.id != w.id);
            }
            w.history_dirty = false;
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
            w.history_dirty = true;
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
            w.history_dirty = true;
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
        w.history_dirty = true;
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
    if !state.pinned && !state.backups_loaded {
        state.backups = istio_backup::load();
        state.backups_loaded = true;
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
    if !releases_available && state.wizard.is_none() {
        state.wizard_open = false;
    }
    // With nothing installed the page is only the first-install guide: no upgrade or its history.
    let setup = state.mesh.planes.is_empty() && !state.upgrade_unfinished();
    if setup {
        state.wizard_open = false;
        state.history_open = false;
    }

    let mesh_key = state.key;
    let IstioState {
        mesh,
        releases,
        wizard,
        wizard_open,
        history,
        history_open,
        history_tab,
        rollouts,
        removals,
        confirm_removal,
        uninstall,
        confirm_uninstall,
        confirm_delete_history,
        backups,
        backup_job,
        confirm_delete_backup,
        ..
    } = state;

    if *wizard_open && let Some(w) = wizard.as_mut() {
        let mut close = false;
        let mut open_history = false;
        let mut delete = false;
        let mut auto_backup: Option<(String, String, String)> = None;
        let area = ctx
            .data(|d| d.get_temp::<egui::Rect>(super::details::page_area_id()))
            .unwrap_or(ui.max_rect());
        super::details::shell(&ctx, area, egui::Id::unique("istio-wizard"), p, |ui| {
            egui::Frame::new().inner_margin(margin(space::L)).show(ui, |ui| {
                ui.spacing_mut().item_spacing = egui::vec2(space::S, space::S);
                wizard_ui(
                    ui,
                    w,
                    mesh,
                    mesh_key,
                    &helm,
                    &istioctl,
                    conn,
                    p,
                    actions,
                    &mut close,
                    &mut open_history,
                    &mut delete,
                    &mut auto_backup,
                );
            });
        });
        if let Some((reason, upgrade_id, overlay)) = auto_backup
            && !state.pinned
            && !backup_job.loading()
        {
            let rels = match &releases.value {
                Some(Ok(r)) => r.clone(),
                _ => Vec::new(),
            };
            backup_job.start(
                &ctx,
                istio_backup::capture(
                    cluster.clone(),
                    reason,
                    Some(upgrade_id),
                    mesh.clone(),
                    rels,
                    helm.clone(),
                    conn.clone(),
                    overlay,
                    true,
                ),
            );
        }
        if delete {
            let id = w.id.clone();
            if !state.pinned
                && history.iter().any(|r| r.id == id)
                && let Err(err) = istio_history::remove(&id)
            {
                tracing::warn!("deleting an Istio upgrade: {err:#}");
            }
            history.retain(|r| r.id != id);
            *wizard = None;
            *wizard_open = false;
            actions.push(Action::Toast("Upgrade deleted".into(), false));
        } else {
            if close || open_history {
                *wizard_open = false;
            }
            // Discard an unstarted draft on Close so the toolbar returns to Upgrade
            // instead of getting stuck on Resume upgrade.
            if close && w.planned.is_none() {
                *wizard = None;
            }
            if open_history {
                *history_open = true;
            }
        }
    }

    super::toolbar(ui, |ui| {
        let refreshing = releases.loading();
        if ui
            .add_enabled(
                !refreshing,
                super::Button::new(if refreshing { "Refreshing" } else { "Refresh" }, p).icon(super::Icon::Reload),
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
        let can_start = (releases_available || active_unfinished)
            && (!mesh.planes.is_empty() || active_unfinished || saved.is_some())
            && !*wizard_open;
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
        let backing_up = backup_job.loading();
        let can_backup = releases_available && !mesh.planes.is_empty() && !backing_up;
        if ui
            .add_enabled(
                can_backup,
                super::Button::new(if backing_up { "Backing up…" } else { "Backup" }, p),
            )
            .on_hover_text("Saves a snapshot of the current Istio version, tags, namespaces, and Helm values")
            .on_disabled_hover_text(if backing_up {
                "A backup is already running"
            } else if !releases_available {
                "Helm releases must be loaded first"
            } else {
                "No istiod was found in this cluster"
            })
            .clicked()
        {
            let rels = match &releases.value {
                Some(Ok(r)) => r.clone(),
                _ => Vec::new(),
            };
            let overlay = wizard.as_ref().map(|w| w.cfg.overlay.clone()).unwrap_or_default();
            backup_job.start(
                &ctx,
                istio_backup::capture(
                    cluster.clone(),
                    "Manual backup".into(),
                    None,
                    mesh.clone(),
                    rels,
                    helm.clone(),
                    conn.clone(),
                    overlay,
                    !state.pinned,
                ),
            );
        }
        // Rightmost group (left-to-right order): History & backups | Uninstall Istio.
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if uninstall.loading() {
                ui.label(RichText::new("Uninstalling Istio…").color(p.muted));
                return;
            }
            let busy = wizard.as_ref().is_some_and(|w| w.busy());
            let enabled = releases_available && !busy && !mesh.planes.is_empty();
            let button = ui
                .add_enabled(enabled, super::Button::new("Uninstall Istio", p).danger())
                .on_hover_text("Removes Istio from this cluster completely")
                .on_disabled_hover_text(if !releases_available {
                    "Helm releases must be loaded first"
                } else if busy {
                    "A step of the upgrade is still running"
                } else {
                    "No istiod was found in this cluster"
                });
            if button.clicked() {
                *confirm_uninstall = true;
            }
            if ui
                .add(super::Button::new(
                    if *history_open {
                        "Back to overview"
                    } else {
                        "History & backups"
                    },
                    p,
                ))
                .clicked()
            {
                *history_open = !*history_open;
                *wizard_open = false;
            }
        });
    });

    if *confirm_uninstall {
        let plan = istio::uninstall_plan(
            mesh,
            releases.value.as_ref().and_then(|r| r.as_ref().ok()).map_or(&[], |r| r),
        );
        let version = mesh.planes.first().map(|pl| pl.version.clone()).unwrap_or_default();
        let mut lines: Vec<String> = vec![
            format!("Injection labels are removed from {} namespace(s)", plan.unlabel.len()),
            format!(
                "Workloads in {} namespace(s) restart, so their pods lose the sidecar",
                plan.restart.len()
            ),
        ];
        for r in &plan.releases {
            lines.push(format!("Helm release {} ({}) is uninstalled", r.name, r.namespace));
        }
        if plan.purge {
            lines.push("istioctl uninstall --purge removes the control planes it installed".into());
        }
        lines.push("Istio webhooks and all *.istio.io CRDs are deleted, with every Istio resource (VirtualService, Gateway, \u{2026})".into());
        lines.push("The istio-system namespace is deleted, with everything else in it".into());
        match super::confirm_modal(
            &ctx,
            "istio-uninstall",
            "Uninstall Istio?",
            "This removes Istio from the whole cluster and can't be undone.",
            &lines,
            "Uninstall Istio",
            true,
            p,
        ) {
            super::ConfirmResult::Confirmed => {
                let run = istio::uninstall_all(plan, version, helm.clone(), istioctl.clone(), conn.clone());
                uninstall.start(&ctx, run);
                *confirm_uninstall = false;
                *history_open = false;
                *wizard_open = false;
            }
            super::ConfirmResult::Cancelled => *confirm_uninstall = false,
            super::ConfirmResult::Open => {}
        }
    }

    if let Some(Err(e)) = &releases.value {
        release_error(ui, e, p);
    } else if !releases_available && !setup {
        ui.label(RichText::new("Loading Helm releases before upgrades can start…").color(p.muted));
    }

    if mesh.planes.is_empty() && !*history_open {
        istio_install_guide(ui, conn, settings, p, actions);
        return;
    }

    let mut removal_requests: Vec<String> = Vec::new();
    let mut history_requests: Vec<HistoryRequest> = Vec::new();
    let mut delete_backup: Option<String> = None;
    let mut rollback_backup: Option<istio_backup::Snapshot> = None;
    super::scroll_to_edge(ui, space::XL, |ui| {
        if *history_open {
            if let Some(tab) = super::tab_bar(ui, &["Upgrade history", "Backups"], *history_tab, p) {
                *history_tab = tab;
            }
            if *history_tab == 0 {
                history_section(
                    ui,
                    history,
                    &cluster,
                    mesh,
                    confirm_delete_history,
                    &mut history_requests,
                    p,
                );
            } else {
                backups_section(
                    ui,
                    backups,
                    &cluster,
                    confirm_delete_backup,
                    &mut delete_backup,
                    &mut rollback_backup,
                    p,
                );
            }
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

    if let Some(revision) = confirm_removal.clone() {
        let subtitle = format!("Remove control plane {revision} from this cluster? This can't be undone.");
        match super::confirm_modal(
            &ctx,
            "istio-confirm-remove-plane",
            &format!("Delete control plane {revision}?"),
            &subtitle,
            &[],
            "Delete",
            true,
            p,
        ) {
            super::ConfirmResult::Confirmed => {
                removal_requests.push(revision);
                *confirm_removal = None;
            }
            super::ConfirmResult::Cancelled => *confirm_removal = None,
            super::ConfirmResult::Open => {}
        }
    }
    if let Some(id) = confirm_delete_history.clone() {
        match super::confirm_modal(
            &ctx,
            "istio-confirm-delete-history",
            "Delete this upgrade record?",
            "Removes this entry from Upgrade history. Existing cluster changes will remain.",
            &[],
            "Delete",
            true,
            p,
        ) {
            super::ConfirmResult::Confirmed => {
                history_requests.push(HistoryRequest::Delete(id));
                *confirm_delete_history = None;
            }
            super::ConfirmResult::Cancelled => *confirm_delete_history = None,
            super::ConfirmResult::Open => {}
        }
    }
    if let Some(id) = confirm_delete_backup.clone() {
        match super::confirm_modal(
            &ctx,
            "istio-confirm-delete-backup",
            "Delete this backup?",
            "Removes this snapshot from Backups. This does not change the cluster and can't be undone.",
            &[],
            "Delete",
            true,
            p,
        ) {
            super::ConfirmResult::Confirmed => {
                delete_backup = Some(id);
                *confirm_delete_backup = None;
            }
            super::ConfirmResult::Cancelled => *confirm_delete_backup = None,
            super::ConfirmResult::Open => {}
        }
    }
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
        if let HistoryRequest::Delete(id) = request {
            if !state.pinned
                && history.iter().any(|r| r.id == id)
                && let Err(err) = istio_history::remove(&id)
            {
                tracing::warn!("deleting an Istio upgrade: {err:#}");
            }
            history.retain(|r| r.id != id);
            if wizard.as_ref().is_some_and(|w| w.id == id) {
                *wizard = None;
                *wizard_open = false;
            }
            *confirm_delete_history = None;
            actions.push(Action::Toast("Upgrade deleted".into(), false));
            continue;
        }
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
            HistoryRequest::Delete(_) => unreachable!("handled above"),
        };
        if busy {
            actions.push(Action::Toast("A step is still running; wait for it first".into(), true));
            continue;
        }
        *wizard = Some(Wizard::restore(&record, mesh));
        *wizard_open = true;
    }
    if let Some(snapshot) = rollback_backup {
        let busy = wizard
            .as_ref()
            .is_some_and(|w| w.runs.iter().any(|r| r.load.loading() || r.check.loading()));
        if !releases_available {
            actions.push(Action::Toast(
                "Load Helm releases before rolling back from a backup".into(),
                true,
            ));
        } else if busy {
            actions.push(Action::Toast("A step is still running; wait for it first".into(), true));
        } else {
            *wizard = Some(rollback_wizard(&snapshot, mesh));
            *wizard_open = true;
        }
    }
    if let Some(id) = delete_backup {
        if !state.pinned
            && backups.iter().any(|b| b.id == id)
            && let Err(err) = istio_backup::remove(&id)
        {
            tracing::warn!("deleting an Istio backup: {err:#}");
        }
        backups.retain(|b| b.id != id);
        *confirm_delete_backup = None;
        actions.push(Action::Toast("Backup deleted".into(), false));
    }
    sync_history(&mut state.history, state.wizard.as_mut(), &cluster, !state.pinned);
}

const INSTALL_PROFILES: &[(&str, &str)] = &[
    ("default", "production, recommended"),
    ("demo", "all features, low resources"),
    ("minimal", "control plane only"),
    ("ambient", "ambient mesh"),
    ("empty", "nothing, for custom setups"),
    ("preview", "experimental features"),
    ("openshift", "OpenShift"),
    ("remote", "remote cluster"),
    ("stable", "stable features"),
];

fn profiles(helm: bool, upgrade: bool, keep: &str) -> Vec<(String, String)> {
    let mut items = Vec::new();
    if upgrade {
        items.push(("".into(), "Use install configuration".into()));
    }
    for &(name, detail) in INSTALL_PROFILES {
        if helm && matches!(name, "minimal" | "empty" | "openshift") {
            continue;
        }
        // Switching mesh architecture or removing the control plane is not a version upgrade.
        // The detected profile stays on the list, so an ambient mesh can keep upgrading as ambient.
        if upgrade && matches!(name, "empty" | "remote" | "ambient") && name != keep {
            continue;
        }
        items.push((name.into(), detail.into()));
    }
    items
}

fn profile_picker(
    ui: &mut egui::Ui,
    value: &mut String,
    helm: bool,
    upgrade: bool,
    keep: &str,
    width: f32,
    p: &Palette,
) {
    let mut items = profiles(helm, upgrade, keep);
    let chosen = items.iter().position(|(name, _)| name == value);
    if upgrade {
        items[0] = ("No override".into(), String::new());
    }
    let label = if value.is_empty() {
        "No override"
    } else {
        value.as_str()
    };
    if let Some(i) = super::select_menu(ui, label, width, &items, chosen, p) {
        *value = if upgrade && i == 0 {
            String::new()
        } else {
            items[i].0.clone()
        };
    }
}

fn ingress_picker(ui: &mut egui::Ui, value: &mut Option<IngressService>, fallback: &str, width: f32, p: &Palette) {
    let mut items = vec![(fallback.to_string(), String::new())];
    items.extend(IngressService::ALL.map(|service| {
        (
            service.name().to_owned(),
            match service {
                IngressService::LoadBalancer => "Cloud load balancer",
                IngressService::ClusterIP => "Internal only",
                IngressService::NodePort => "Port on each node",
            }
            .to_string(),
        )
    }));
    let selected = value
        .and_then(|t| IngressService::ALL.iter().position(|v| *v == t))
        .map_or(0, |i| i + 1);
    if let Some(i) = super::select_menu(ui, &items[selected].0, width, &items, Some(selected), p) {
        *value = i.checked_sub(1).map(|i| IngressService::ALL[i]);
    }
}

const OPERATOR_TEMPLATE: &str = "apiVersion: install.istio.io/v1alpha1
kind: IstioOperator
spec:
  profile: PROFILE
  meshConfig:
    accessLogFile: /dev/stdout
  components:
    ingressGateways:
      - name: istio-ingressgateway
        enabled: true
";

const VALUES_TEMPLATE: &str = "meshConfig:
  accessLogFile: /dev/stdout
pilot:
  autoscaleMin: 2
";

#[derive(Clone, Copy, PartialEq, Default)]
enum Method {
    #[default]
    Istioctl,
    Helm,
}

/// The choices of the form that also live in the manifest.
#[derive(Clone, PartialEq)]
struct Snap {
    method: Method,
    profile: String,
    ingress: Option<IngressService>,
    revision: String,
    cni: bool,
    platform: Option<&'static str>,
}

/// What the install form on the setup page has been set to, and what it has loaded.
struct InstallForm {
    method: Method,
    profile: String,
    ingress: Option<IngressService>,
    revision: String,
    /// Set once the revision was typed, so a version choice no longer rewrites it.
    revision_edited: bool,
    /// The version the revision was last filled from.
    filled_from: String,
    tag: String,
    /// The IstioOperator (istioctl) or the istiod values (Helm), as shown and edited in the dialog.
    /// The form and this text follow each other.
    doc: String,
    editor: super::yaml::Editor,
    /// `doc` as the form last saw it, to tell an edit of the text from a change of the form.
    last_doc: String,
    /// What the form said when `doc` was last made to match it; `None` until the first time.
    snap: Option<Snap>,
    /// The istioctl programs found on this machine, and the one chosen.
    tools: Loadable<Vec<crate::k8s::istioctl::Found>>,
    tool: usize,
    /// The program that was chosen, to find it again after a rescan.
    tool_path: std::path::PathBuf,
    /// Whether the install dialog is showing.
    open: bool,
    /// What the cluster says about istio-cni, and the choice made against it (`None`: follow it).
    check: crate::k8s::istio::CniCheck,
    cni: Option<bool>,
    /// The istiod chart versions of the Istio repository, and the one chosen.
    charts: Loadable<Vec<Chart>>,
    chart: String,
}

impl Default for InstallForm {
    fn default() -> Self {
        Self {
            method: Method::default(),
            profile: "default".into(),
            ingress: None,
            revision: String::new(),
            revision_edited: false,
            filled_from: String::new(),
            tag: String::new(),
            doc: String::new(),
            editor: Default::default(),
            last_doc: String::new(),
            snap: None,
            tools: Loadable::default(),
            tool: 0,
            tool_path: std::path::PathBuf::new(),
            open: false,
            check: Default::default(),
            cni: None,
            charts: Loadable::default(),
            chart: String::new(),
        }
    }
}

fn is_dns_label(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 63
        && text
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !text.starts_with('-')
        && !text.ends_with('-')
}

/// `1.31.3` as a revision name.
fn revision_for(version: &str) -> String {
    version.trim().replace('.', "-")
}

fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

impl InstallForm {
    fn tools(&self) -> &[crate::k8s::istioctl::Found] {
        match &self.tools.value {
            Some(Ok(found)) => found,
            _ => &[],
        }
    }

    fn charts(&self) -> &[Chart] {
        match &self.charts.value {
            Some(Ok(found)) => found,
            _ => &[],
        }
    }

    /// The Istio version this install is for.
    fn version(&self) -> String {
        match self.method {
            Method::Istioctl => self
                .tools()
                .get(self.tool)
                .map(|t| t.version.clone())
                .unwrap_or_default(),
            Method::Helm => self.chart.clone(),
        }
    }

    /// The profile installs istio-cni by itself.
    fn profile_has_cni(&self) -> bool {
        matches!(self.profile.as_str(), "ambient" | "openshift")
    }

    /// Whether istio-cni is installed beside the control plane: by choice, or because the cluster
    /// asks for it.
    fn cni_on(&self) -> bool {
        use crate::k8s::istio::CniNeed;
        !self.profile_has_cni() && self.cni.unwrap_or(self.check.need != CniNeed::Optional)
    }

    /// Fills the revision from the version, until the revision has been typed by hand.
    fn fill_revision(&mut self) {
        let version = self.version();
        if version != self.filled_from && !self.revision_edited && !version.is_empty() {
            self.revision = revision_for(&version);
            self.filled_from = version;
        }
    }

    fn problem(&self) -> Option<String> {
        let (revision, tag) = (self.revision.trim(), self.tag.trim());
        if self.method == Method::Helm && self.chart.is_empty() {
            return Some("Choose a chart version first.".into());
        }
        if !revision.is_empty() && !is_dns_label(revision) {
            return Some("The revision may only hold lowercase letters, digits and '-' (e.g. 1-31-3).".into());
        }
        if !tag.is_empty() && !is_dns_label(tag) {
            return Some("The tag may only hold lowercase letters, digits and '-'.".into());
        }
        self.manifest().err()
    }

    fn snapshot(&self) -> Snap {
        Snap {
            method: self.method,
            profile: self.profile.clone(),
            ingress: self.ingress,
            revision: self.revision.trim().to_string(),
            cni: self.cni_on(),
            platform: self
                .check
                .chart_platform
                .filter(|_| self.cni_on() || self.profile_has_cni()),
        }
    }

    /// Puts the form's choices into `doc`, leaving everything else the text says as it is.
    fn patch(&self, doc: &mut serde_json::Value) -> Result<(), String> {
        use serde_json::{Map, Value, json};
        fn child<'a>(map: &'a mut Map<String, Value>, key: &str) -> Result<&'a mut Map<String, Value>, String> {
            map.entry(key)
                .or_insert_with(|| json!({}))
                .as_object_mut()
                .ok_or_else(|| format!("{key} must be a mapping"))
        }
        let root = doc
            .as_object_mut()
            .ok_or_else(|| "The manifest must be a mapping.".to_string())?;
        let snap = self.snapshot();
        match self.method {
            Method::Istioctl => {
                root.entry("apiVersion")
                    .or_insert_with(|| json!("install.istio.io/v1alpha1"));
                root.entry("kind").or_insert_with(|| json!("IstioOperator"));
                let spec = child(root, "spec")?;
                spec.insert("profile".into(), json!(snap.profile));
                if let Some(service) = snap.ingress {
                    istio::set_ingress(spec, service).map_err(|e| e.to_string())?;
                } else if self.snap.as_ref().is_some_and(|old| old.ingress.is_some())
                    && let Some(gateways) = spec
                        .get_mut("components")
                        .and_then(|v| v["ingressGateways"].as_array_mut())
                {
                    gateways.retain_mut(|g| {
                        if g["name"] != istio::INGRESS_NAME {
                            return true;
                        }
                        if let Some(svc) = g.pointer_mut("/k8s/service").and_then(Value::as_object_mut) {
                            svc.remove("type");
                        }
                        *g != json!({"name":istio::INGRESS_NAME,"enabled":true,"k8s":{"service":{}}})
                    });
                    if gateways.is_empty() {
                        child(spec, "components")?.remove("ingressGateways");
                    }
                }
                if snap.revision.is_empty() {
                    spec.remove("revision");
                } else {
                    spec.insert("revision".into(), json!(snap.revision));
                }
                let cni = child(child(spec, "components")?, "cni")?;
                if snap.cni {
                    cni.insert("enabled".into(), json!(true));
                } else if cni.contains_key("enabled") {
                    cni.insert("enabled".into(), json!(false));
                } else if cni.is_empty() {
                    child(spec, "components")?.remove("cni");
                }
                if child(spec, "components")?.is_empty() {
                    spec.remove("components");
                }
                if let Some(platform) = snap.platform {
                    child(child(spec, "values")?, "global")?.insert("platform".into(), json!(platform));
                }
            }
            Method::Helm => {
                if snap.profile == "default" {
                    root.remove("profile");
                } else {
                    root.insert("profile".into(), json!(snap.profile));
                }
                if snap.revision.is_empty() {
                    root.remove("revision");
                } else {
                    root.insert("revision".into(), json!(snap.revision));
                }
                let cni = child(child(root, "pilot")?, "cni")?;
                if snap.cni {
                    cni.insert("enabled".into(), json!(true));
                } else if cni.contains_key("enabled") {
                    cni.insert("enabled".into(), json!(false));
                } else if cni.is_empty() {
                    child(root, "pilot")?.remove("cni");
                }
                if child(root, "pilot")?.is_empty() {
                    root.remove("pilot");
                }
            }
        }
        Ok(())
    }

    /// Rewrites `doc` so it says what the form says. A text that isn't YAML at the moment is left
    /// alone until it is.
    fn regenerate(&mut self) {
        let changed_method = self.snap.as_ref().is_some_and(|s| s.method != self.method);
        let text = if changed_method { "" } else { self.doc.as_str() };
        let mut doc: serde_json::Value = if text.trim().is_empty() {
            serde_json::json!({})
        } else {
            match serde_yaml_ng::from_str(text) {
                Ok(doc) => doc,
                Err(_) => return,
            }
        };
        if self.patch(&mut doc).is_err() {
            return;
        }
        if let Ok(yaml) = serde_yaml_ng::to_string(&doc) {
            self.doc = yaml;
            self.last_doc = self.doc.clone();
            self.snap = Some(self.snapshot());
        }
    }

    /// Reads the form's choices back out of `doc` after the text was edited or pasted.
    fn absorb(&mut self) {
        self.last_doc = self.doc.clone();
        let Ok(doc) = serde_yaml_ng::from_str::<serde_json::Value>(&self.doc) else {
            return;
        };
        let (spec, cni) = match self.method {
            Method::Istioctl => {
                let spec = &doc["spec"];
                (spec.clone(), spec["components"]["cni"]["enabled"].as_bool())
            }
            Method::Helm => (doc.clone(), doc["pilot"]["cni"]["enabled"].as_bool()),
        };
        if self.method == Method::Istioctl {
            self.ingress = spec["components"]["ingressGateways"]
                .as_array()
                .and_then(|gs| {
                    gs.iter()
                        .find(|g| g["name"] == istio::INGRESS_NAME && g["enabled"] != false)
                })
                .and_then(|g| {
                    IngressService::ALL
                        .into_iter()
                        .find(|t| g["k8s"]["service"]["type"] == t.name())
                });
        }
        self.profile = spec["profile"].as_str().unwrap_or("default").to_string();
        self.revision = spec["revision"].as_str().unwrap_or("").to_string();
        let auto = revision_for(&self.version());
        self.revision_edited = self.revision != auto;
        if self.revision_edited {
            self.filled_from = self.version();
        }
        self.cni = if self.profile_has_cni() {
            None
        } else {
            Some(cni.unwrap_or(false))
        };
        self.snap = Some(self.snapshot());
    }

    /// Keeps the text and the form in step; true when either changed.
    fn sync(&mut self) -> bool {
        if self.doc != self.last_doc {
            self.absorb();
            true
        } else if self.snap.as_ref() != Some(&self.snapshot()) {
            let before = self.doc.clone();
            self.regenerate();
            self.doc != before
        } else {
            false
        }
    }

    /// The manifest the install applies, once it checks out.
    fn manifest(&self) -> Result<String, String> {
        let doc: serde_json::Value =
            serde_yaml_ng::from_str(&self.doc).map_err(|e| format!("The manifest isn't valid YAML: {e}"))?;
        if !doc.is_object() {
            return Err("The manifest must be a mapping.".into());
        }
        if self.method == Method::Istioctl && doc["kind"] != "IstioOperator" {
            return Err("The manifest must be an IstioOperator (kind: IstioOperator).".into());
        }
        if self.method == Method::Istioctl && self.snap.as_ref() != Some(&self.snapshot()) {
            return Err("Check the IstioOperator components before installing.".into());
        }
        Ok(self.doc.clone())
    }

    /// Writes [`manifest`](Self::manifest) to a file for the command to read.
    fn write_manifest(&self) -> Option<std::path::PathBuf> {
        let yaml = self.manifest().ok()?;
        let name = if self.method == Method::Helm {
            "values"
        } else {
            "istiooperator"
        };
        let path = std::env::temp_dir().join(format!("kaleido-istio-{name}-{}.yaml", std::process::id()));
        std::fs::write(&path, yaml).ok().map(|()| path)
    }

    /// The shell command. `file` is where the manifest was written; the preview passes `None`.
    fn command(&self, istioctl: &str, helm: &str, file: Option<&std::path::Path>) -> String {
        let (revision, tag) = (self.revision.trim(), self.tag.trim());
        let file = |placeholder: &str| match file {
            Some(path) => quoted(&path.to_string_lossy()),
            None => placeholder.to_string(),
        };
        match self.method {
            Method::Istioctl => {
                let tool = self
                    .tools()
                    .get(self.tool)
                    .map_or_else(|| istioctl.to_string(), |t| quoted(&t.path.to_string_lossy()));
                let mut command = format!("{tool} install -f {} -y", file("istio-operator.yaml"));
                if !revision.is_empty() && !tag.is_empty() {
                    command.push_str(&format!(" && {tool} tag set {tag} --revision {revision} -y"));
                }
                command
            }
            Method::Helm => {
                let (repo, url, ns) = (istio::REPO_NAME, istio::REPO_URL, istio::SYSTEM_NAMESPACE);
                let version = &self.chart;
                let mut command = format!(
                    "{helm} repo add {repo} {url} --force-update && {helm} upgrade --install istio-base {repo}/base -n {ns} --create-namespace --version {version}"
                );
                let ambient = self.profile == "ambient";
                if self.cni_on() || self.profile_has_cni() {
                    let cni_ns = if ambient && self.check.chart_platform != Some("gke") {
                        ns
                    } else {
                        "kube-system"
                    };
                    command.push_str(&format!(
                        " && {helm} upgrade --install istio-cni {repo}/cni -n {cni_ns} --version {version} --wait"
                    ));
                    if self.profile_has_cni() {
                        command.push_str(&format!(" --set profile={}", self.profile));
                    }
                    if let Some(platform) = self.check.chart_platform {
                        command.push_str(&format!(" --set global.platform={platform}"));
                    }
                }
                let name = if revision.is_empty() {
                    "istiod".to_string()
                } else {
                    format!("istiod-{revision}")
                };
                command.push_str(&format!(
                    " && {helm} upgrade --install {name} {repo}/istiod -n {ns} --version {version} -f {} --wait",
                    file("values.yaml")
                ));
                if let Some(service) = self.ingress {
                    command.push_str(&format!(
                        " && {helm} install {} {repo}/gateway -n {ns} --version {version} --set service.type={}",
                        istio::INGRESS_NAME,
                        service.name()
                    ));
                    if !revision.is_empty() {
                        command.push_str(&format!(" --set revision={revision}"));
                    }
                    command.push_str(" --wait");
                }
                if ambient {
                    command.push_str(&format!(
                        " && {helm} upgrade --install ztunnel {repo}/ztunnel -n {ns} --version {version} --wait"
                    ));
                }
                if !revision.is_empty() && !tag.is_empty() {
                    command.push_str(&format!(
                        " && {helm} template istiod {repo}/istiod --version {version} -s templates/revision-tags-mwc.yaml --set 'revisionTags={{{tag}}}' --set revision={revision} -n {ns} | kubectl apply -f -"
                    ));
                }
                command
            }
        }
    }
}

fn d_insert(ctx: &egui::Context, id: egui::Id, state: Arc<Mutex<InstallForm>>) {
    ctx.data_mut(|d| d.insert_temp(id, state));
}

/// The left side of the install dialog: what to install.
fn install_fields(ui: &mut egui::Ui, form: &mut InstallForm, width: f32, p: &Palette) {
    let gap = space::M;
    let half = ((width - gap) / 2.0).floor();
    let field = |ui: &mut egui::Ui, title: &str, w: f32, add: &mut dyn FnMut(&mut egui::Ui)| {
        ui.vertical(|ui| {
            ui.set_width(w);
            ui.label(RichText::new(title).size(12.0).medium().color(p.muted));
            ui.add_space(space::XS);
            add(ui);
        });
    };
    super::section(ui, "Version", p);
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = gap;
        field(ui, "Install with", half, &mut |ui| {
            let selected = usize::from(form.method == Method::Helm);
            if let Some(i) = super::segmented(ui, &["istioctl", "Helm"], selected, p) {
                form.method = if i == 0 { Method::Istioctl } else { Method::Helm };
                if !profiles(form.method == Method::Helm, false, "")
                    .iter()
                    .any(|(name, _)| *name == form.profile)
                {
                    form.profile = "default".into();
                }
            }
        });
        field(ui, "Istio version", half, &mut |ui| match form.method {
            Method::Istioctl => {
                let loading = form.tools.loading();
                let items: Vec<(String, String)> = form
                    .tools()
                    .iter()
                    .map(|t| (t.version.clone(), t.path.to_string_lossy().into_owned()))
                    .collect();
                let shown = match items.get(form.tool) {
                    Some((v, _)) => v.clone(),
                    None if loading => "Looking for istioctl…".into(),
                    None => "No istioctl found".into(),
                };
                if let Some(i) = super::select_menu(ui, &shown, half, &items, Some(form.tool), p) {
                    form.tool = i;
                    form.tool_path = form.tools()[i].path.clone();
                }
            }
            Method::Helm => {
                let loading = form.charts.loading();
                let items: Vec<(String, String)> = form
                    .charts()
                    .iter()
                    .enumerate()
                    .map(|(i, c)| (c.version.clone(), if i == 0 { "latest".into() } else { String::new() }))
                    .collect();
                let shown = if !form.chart.is_empty() {
                    form.chart.clone()
                } else if loading {
                    "Loading versions…".into()
                } else {
                    "No versions".into()
                };
                let chosen = form.charts().iter().position(|c| c.version == form.chart);
                if let Some(i) = super::select_menu(ui, &shown, half, &items, chosen, p) {
                    form.chart = items[i].0.clone();
                }
            }
        });
    });
    ui.add_space(space::S);
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = gap;
        field(ui, "Profile", half, &mut |ui| {
            profile_picker(ui, &mut form.profile, form.method == Method::Helm, false, "", half, p);
        });
        field(ui, "Ingress service", half, &mut |ui| {
            let fallback = if form.method == Method::Helm {
                "No gateway"
            } else {
                "Profile / YAML default"
            };
            ingress_picker(ui, &mut form.ingress, fallback, half, p);
        });
    });
    if let Some(service) = form.ingress {
        let hint = if form.method == Method::Helm {
            format!(
                "Install a separate istio-ingressgateway release in istio-system with service.type={}.",
                service.name()
            )
        } else {
            format!("Enable istio-ingressgateway with a {} Service.", service.name())
        };
        ui.add(egui::Label::new(RichText::new(hint).size(super::text::S).color(p.muted)).wrap());
    }
    if form.method == Method::Istioctl && form.tools().is_empty() && !form.tools.loading() {
        ui.add_space(space::XS);
        ui.label(
            RichText::new("Install an istioctl in Preferences > Istio.")
                .size(12.0)
                .color(p.muted),
        );
    }

    super::section(ui, "Revision", p);
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = gap;
        field(ui, "Revision", half, &mut |ui| {
            if super::text_field(ui, &mut form.revision, "optional, e.g. 1-31-3", half).changed() {
                form.revision_edited = true;
            }
        });
        field(ui, "Revision tag", half, &mut |ui| {
            ui.add_enabled_ui(!form.revision.trim().is_empty(), |ui| {
                super::text_field(ui, &mut form.tag, "optional, e.g. stable", half);
            })
            .response
            .on_disabled_hover_text("Set a revision first");
        });
    });
    ui.add_space(space::XS);
    let rev = form.revision.trim().to_string();
    let hint = if rev.is_empty() {
        "No revision: the control plane is the default one and namespaces use istio-injection=enabled.".to_string()
    } else if form.tag.trim().is_empty() {
        format!("Namespaces opt in with istio.io/rev={rev}. Set a tag to point them at a stable name instead.")
    } else {
        format!(
            "Namespaces opt in with istio.io/rev={}, which follows revision {rev}.",
            form.tag.trim()
        )
    };
    ui.add(egui::Label::new(RichText::new(hint).size(12.0).color(p.muted)).wrap());
    if form.revision_edited
        && ui
            .add(super::Button::new("Fill from version", p))
            .on_hover_text("Name the revision after the chosen version again")
            .clicked()
    {
        form.revision_edited = false;
        form.filled_from.clear();
    }

    super::section(ui, "istio-cni", p);
    cni_panel(ui, form, p);
    ui.add_space(space::L);
}

/// The right side: the manifest that gets applied, as an editor, and the command.
fn install_preview(ui: &mut egui::Ui, form: &mut InstallForm, conn: &Connection, p: &Palette) {
    let helm_mode = form.method == Method::Helm;
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(if helm_mode { "Helm values" } else { "IstioOperator" })
                .size(12.0)
                .medium()
                .color(p.muted),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui
                .add(super::Button::new("Copy", p).icon(super::Icon::Copy))
                .on_hover_text("Copy the YAML")
                .clicked()
            {
                super::copy(ui.ctx(), form.doc.clone(), "YAML");
            }
            if ui
                .add(super::Button::new("Insert template", p))
                .on_hover_text("Start from an example; the choices on the left are kept")
                .clicked()
            {
                form.doc = if helm_mode {
                    VALUES_TEMPLATE.to_string()
                } else {
                    OPERATOR_TEMPLATE.replace("PROFILE", &form.profile)
                };
                form.last_doc = form.doc.clone();
                form.snap = None;
            }
        });
    });
    ui.add_space(space::XS);
    let height = ui.available_height();
    egui::Frame::new()
        .fill(p.terminal_bg)
        .stroke(egui::Stroke::new(1.0, p.border))
        .corner_radius(super::radius::M)
        .inner_margin(super::margin_xy(space::S, space::S))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let inner = height - 2.0 * space::S - 2.0;
            ui.set_height(inner);
            let InstallForm { editor, doc, .. } = form;
            editor.set_min_height(inner);
            egui::ScrollArea::vertical()
                .id_salt("istio-install-yaml")
                .auto_shrink([false, false])
                .show(ui, |ui| editor.show(ui, doc, conn, true, p));
        });
}

/// The install dialog: a form beside the manifest it produces, like the one for new resources.
fn install_dialog(
    ctx: &egui::Context,
    conn: &Connection,
    form: &mut InstallForm,
    settings: &Settings,
    p: &Palette,
    actions: &mut Vec<Action>,
) {
    let mut close = false;
    let mut install = false;
    let mut moved = form.sync();
    let modal = egui::Modal::new(egui::Id::unique("istio-install-dialog"))
        .frame(super::dialog_frame(p))
        .backdrop_color(egui::Color32::from_black_alpha(150))
        .show(ctx, |ui| {
            let screen = ui.ctx().content_rect();
            let width = (screen.width() - 96.0).clamp(560.0, 1080.0) - 2.0 * space::XL;
            let body = (screen.height() - 270.0).clamp(300.0, 620.0);
            ui.set_width(width);
            ui.horizontal(|ui| {
                ui.label(RichText::new("Install Istio").size(17.0).semibold().color(p.text));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    close = super::icon_button(ui, super::Icon::Close, "Close", p).clicked();
                });
            });
            ui.add_space(space::XS);
            ui.label(
                RichText::new("Choose what to install. The manifest follows as you change things, and the command runs in a terminal tab.")
                    .color(p.muted),
            );
            let form_width = ((width - space::XL) * 0.54).floor();
            let side_width = width - space::XL - form_width;
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = space::XL;
                ui.allocate_ui_with_layout(egui::vec2(form_width, body), Layout::top_down(Align::Min), |ui| {
                    ui.set_width(form_width);
                    ui.set_height(body);
                    super::scroll_within(
                        ui,
                        space::XL,
                        egui::ScrollArea::vertical().id_salt("istio-install-fields"),
                        |area, ui| {
                            area.show(ui, |ui| {
                                ui.set_width(ui.available_width() - space::M);
                                install_fields(ui, form, form_width - space::M, p);
                            })
                        },
                    );
                });
                ui.allocate_ui_with_layout(egui::vec2(side_width, body), Layout::top_down(Align::Min), |ui| {
                    ui.set_width(side_width);
                    ui.set_height(body);
                    ui.add_space(space::L);
                    install_preview(ui, form, conn, p);
                });
            });
            ui.add_space(space::M);
            let problem = form.problem();
            ui.horizontal(|ui| {
                if let Some(problem) = &problem {
                    ui.label(RichText::new(problem).color(p.pending));
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add_enabled(
                            problem.is_none(),
                            super::Button::new("Install", p).primary().icon(super::Icon::Terminal),
                        )
                        .on_hover_text("Runs the command in a terminal tab for this cluster")
                        .clicked()
                    {
                        install = true;
                    }
                    if ui.add(super::Button::new("Cancel", p)).clicked() {
                        close = true;
                    }
                });
            });
        });
    moved |= form.sync();
    if moved {
        ctx.request_repaint();
    }
    if install {
        let path = form.write_manifest();
        actions.push(Action::RunInTerminal(form.command(
            settings.istioctl(),
            &settings.helm(),
            path.as_deref(),
        )));
        close = true;
    }
    if close || modal.should_close() {
        form.open = false;
    }
}

/// The istio-cni part of the install dialog: what the cluster says, and the choice.
fn cni_panel(ui: &mut egui::Ui, form: &mut InstallForm, p: &Palette) {
    use crate::k8s::istio::CniNeed;
    super::card_frame(p).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(RichText::new("istio-cni").semibold());
            if !form.check.ready {
                ui.label(RichText::new("Checking the cluster…").size(12.0).color(p.muted));
                return;
            }
            if !form.check.platform.is_empty() {
                super::tag(ui, &form.check.platform, p.muted, p);
            }
            let (text, color) = match form.check.need {
                CniNeed::Required => ("Required here", p.error),
                CniNeed::Recommended => ("Recommended", p.pending),
                CniNeed::Optional => ("Optional", p.muted),
            };
            super::tag(ui, text, color, p);
            if form.check.installed {
                super::tag(ui, "already installed", p.ok, p);
            }
        });
        if !form.check.ready {
            return;
        }
        ui.add_space(space::S);
        if form.profile_has_cni() {
            ui.label(
                RichText::new(format!("The {} profile installs istio-cni itself.", form.profile))
                    .size(12.0)
                    .color(p.muted),
            );
        } else {
            let mut on = form.cni_on();
            let label = "Install istio-cni, so sidecars don't need NET_ADMIN";
            if super::checkbox(ui, &mut on, label, p).changed() {
                form.cni = Some(on);
            }
        }
        for why in &form.check.reasons {
            ui.add_space(space::XS);
            ui.add(egui::Label::new(RichText::new(why).size(12.0).color(p.text)).wrap());
        }
        for note in &form.check.notes {
            ui.add_space(space::XS);
            ui.add(egui::Label::new(RichText::new(note).size(12.0).color(p.muted)).wrap());
        }
        if form.check.need == CniNeed::Required && !form.cni_on() && !form.profile_has_cni() {
            ui.add_space(space::S);
            ui.add(
                egui::Label::new(
                    RichText::new("Without istio-cni, sidecar pods will be rejected on this cluster.")
                        .size(12.0)
                        .color(p.error),
                )
                .wrap(),
            );
        }
        if form.check.openshift && form.profile != "openshift" {
            ui.add_space(space::S);
            if ui.add(super::Button::new("Use the openshift profile", p)).clicked() {
                form.profile = "openshift".into();
            }
        }
    });
}

/// A useful landing page for clusters where the always-visible Istio section has no control plane.
pub(super) fn istio_install_guide(
    ui: &mut egui::Ui,
    conn: &Connection,
    settings: &Settings,
    p: &Palette,
    actions: &mut Vec<Action>,
) {
    let ctx = ui.ctx().clone();
    let id = egui::Id::unique("istio-install-form");
    let state: Arc<Mutex<InstallForm>> = ui.data_mut(|d| d.get_temp(id)).unwrap_or_else(|| {
        let fresh = Arc::new(Mutex::new(InstallForm::default()));
        d_insert(&ctx, id, fresh.clone());
        fresh
    });
    let mut form = state.lock().unwrap_or_else(|e| e.into_inner());
    let form = &mut *form;

    // What the dialog offers loads while it is open.
    if form.open && form.tools.idle() {
        let explicit = settings.istioctl().to_string();
        let has_path = explicit != "istioctl";
        form.tools.start(&ctx, async move {
            let mut found = Vec::new();
            if has_path && let Some(version) = crate::k8s::istioctl::probe(std::path::Path::new(&explicit)).await {
                found.push(crate::k8s::istioctl::Found {
                    path: explicit.into(),
                    version,
                });
            }
            for tool in crate::k8s::istioctl::scan().await {
                if !found.iter().any(|f: &crate::k8s::istioctl::Found| {
                    std::fs::canonicalize(&f.path).unwrap_or_else(|_| f.path.clone())
                        == std::fs::canonicalize(&tool.path).unwrap_or_else(|_| tool.path.clone())
                }) {
                    found.push(tool);
                }
            }
            Ok(found)
        });
    }
    if form.open && form.charts.idle() && form.method == Method::Helm {
        let helm = Helm {
            binary: settings.helm(),
            entry: None,
        };
        form.charts.start(&ctx, async move {
            istio::ensure_repo(&helm, false).await?;
            let mut charts = helm.chart_versions(format!("{}/istiod", istio::REPO_NAME)).await?;
            charts.retain(|c| !c.version.contains('-'));
            charts.truncate(60);
            Ok(charts)
        });
    }
    if form.tools.poll() {
        let at = form.tools().iter().position(|t| t.path == form.tool_path);
        form.tool = at.unwrap_or(0);
    }
    if form.charts.poll() && !form.charts().iter().any(|c| c.version == form.chart) {
        form.chart = form.charts().first().map(|c| c.version.clone()).unwrap_or_default();
    }
    if form.open {
        form.check = crate::k8s::istio::check_cni(conn);
    }
    form.fill_revision();

    super::scroll_to_edge(ui, space::XL, |ui| {
        ui.vertical_centered(|ui| {
            ui.add_space((ui.available_height() * 0.18).clamp(space::XXL, 120.0));
            let (rect, _) = ui.allocate_exact_size(egui::vec2(56.0, 56.0), egui::Sense::hover());
            ui.painter().rect_filled(rect, 16.0, p.tint(p.accent, p.bg, 0.12));
            super::Icon::Istio.paint(ui.painter(), rect.center(), 25.0, p.accent);
            ui.add_space(space::M);
            ui.label(RichText::new("Istio is not installed").size(super::text::XXL).semibold());
            ui.add_space(space::XS);
            ui.label(
                RichText::new("Install an Istio control plane to get started. Upgrades and Istio resources are managed here once it runs.")
                    .color(p.muted),
            );
            ui.add_space(space::L);
            ui.label(RichText::new("Quick start").semibold());
            ui.add_space(space::XS);
            let command = format!("{} install --set profile=default -y", settings.istioctl());
            ui.allocate_ui(egui::vec2(ui.available_width().min(560.0), 0.0), |ui| {
                super::command_block(ui, &command, p);
            });
            ui.add_space(space::M);
            if ui
                .add(super::Button::new("Install", p).primary().icon(super::Icon::Terminal))
                .on_hover_text("Choose the version, profile, revision and configuration")
                .clicked()
            {
                form.open = true;
                form.doc.clear();
                form.last_doc.clear();
                form.snap = None;
                // istioctl may have been installed in Preferences since the last time.
                form.tools = Loadable::default();
            }
            ui.add_space(space::M);
            ui.hyperlink_to(
                "Read the Istio installation guide",
                "https://istio.io/latest/docs/setup/getting-started/",
            );
        })
    });

    if form.open {
        install_dialog(&ctx, conn, form, settings, p, actions);
    }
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
                        let _ = requests;
                    }
                    let blocker = istio::removal_blocker(mesh, plane);
                    let button = ui.add_enabled(blocker.is_none(), super::Button::new("Delete", p));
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
                        let button = ui.add_enabled(enabled, super::Button::new("Rollout", p));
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
    /// Remove a saved run from Upgrade history.
    Delete(String),
}

/// The runs this cluster has made, newest first, with how far each got and what can be done with it.
fn history_section(
    ui: &mut egui::Ui,
    history: &[Record],
    cluster: &str,
    mesh: &Mesh,
    confirm_delete: &mut Option<String>,
    requests: &mut Vec<HistoryRequest>,
    p: &Palette,
) {
    let mut runs: Vec<&Record> = history
        .iter()
        .filter(|r| r.cluster == cluster && !r.planned.steps.is_empty())
        .collect();
    runs.sort_by(|a, b| b.started.cmp(&a.started));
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
        ("", Some(310.0)),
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
                        .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, status));
                }
                _ => {
                    ui.horizontal(|ui| {
                        let label = if record.terminal() { "Open" } else { "Resume" };
                        if ui.add(super::Button::new(label, p)).clicked() {
                            requests.push(HistoryRequest::Open(record.clone()));
                        }
                        if matches!(record.config.mode, Mode::Canary | Mode::InPlace) {
                            let reason = downgrade_blocker(record, mesh);
                            let button = ui.add_enabled(reason.is_none(), super::Button::new("Downgrade", p));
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
                        if ui
                            .add_enabled(!record.running(), super::Button::new("Delete", p).danger())
                            .on_disabled_hover_text("A step is still running; wait for it first")
                            .clicked()
                        {
                            *confirm_delete = Some(record.id.clone());
                        }
                    });
                }
            }
        });
    });
}

fn rollback_wizard(snapshot: &istio_backup::Snapshot, mesh: &Mesh) -> Wizard {
    let mut w = Wizard::new(mesh);
    w.cfg.mode = Mode::Abort;
    w.cfg.driver = snapshot.driver();
    if let Some(plane) = snapshot.primary_plane() {
        w.cfg.version = plane.version.clone();
        w.cfg.from = plane.revision.clone();
    }
    w.cfg.overlay = snapshot.overlay.clone();
    w.cfg.namespaces = snapshot.namespaces.iter().map(|n| n.name.clone()).collect();
    w.backup_saved = true;
    w.overlay_edited = true;
    w.on_settings = true;
    w.review_plan = Some(snapshot.rollback_plan(mesh));
    w
}

fn backups_section(
    ui: &mut egui::Ui,
    backups: &[istio_backup::Snapshot],
    cluster: &str,
    confirm_delete: &mut Option<String>,
    delete_request: &mut Option<String>,
    rollback_request: &mut Option<istio_backup::Snapshot>,
    p: &Palette,
) {
    let mut items: Vec<&istio_backup::Snapshot> = backups.iter().filter(|b| b.cluster == cluster).collect();
    items.sort_by(|a, b| b.created.cmp(&a.created));
    if items.is_empty() {
        super::empty(
            ui,
            "No backups yet",
            "Snapshots are saved automatically before upgrades, or when you press Backup.",
            p,
        );
        return;
    }
    let headers = [
        ("Created", Some(170.0)),
        ("Reason", None),
        ("Versions", Some(180.0)),
        ("Releases", Some(80.0)),
        ("", Some(290.0)),
    ];
    super::card(ui, p, |ui| {
        super::data_table(ui, "istio-backups", &headers, items.len(), p, |ui, row, column| {
            let snap = items[row];
            match column {
                0 => {
                    ui.label(RichText::new(started_label(&snap.created)).color(p.muted));
                }
                1 => {
                    ui.label(&snap.reason);
                }
                2 => {
                    ui.label(RichText::new(snap.versions_summary()).color(p.muted));
                }
                3 => {
                    ui.label(format!("{}", snap.releases.len()));
                }
                _ => {
                    ui.horizontal(|ui| {
                        if ui
                            .add(super::Button::new("Rollback", p))
                            .on_hover_text("Opens Review with the steps to restore this backup")
                            .clicked()
                        {
                            *rollback_request = Some(snap.clone());
                        }
                        if ui.add(super::Button::new("Copy JSON", p)).clicked()
                            && let Ok(json) = serde_json::to_string_pretty(snap)
                        {
                            super::copy(ui.ctx(), json, "backup JSON");
                        }
                        if ui.add(super::Button::new("Delete", p).danger()).clicked() {
                            *confirm_delete = Some(snap.id.clone());
                        }
                        let _ = delete_request;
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
            t.to_zoned_datetime(jiff::tz::TimeZone::system())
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
        .filter(|tag| {
            c.move_tags.contains(tag)
                || (!c.tag.is_empty() && tag == &c.tag)
                || (c.make_default && tag == istio::DEFAULT_REVISION)
        })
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
    mesh_key: Option<(u64, u64)>,
    helm: &Helm,
    istioctl: &Istioctl,
    conn: &Arc<Connection>,
    p: &Palette,
    actions: &mut Vec<Action>,
    close: &mut bool,
    show_history: &mut bool,
    delete: &mut bool,
    auto_backup: &mut Option<(String, String, String)>,
) {
    w.versions.poll();
    load_install_config(w, mesh, conn, &ui.ctx().clone());
    check_istioctl_version(w, mesh, istioctl, conn.is_offline(), &ui.ctx().clone());
    ui.horizontal(|ui| {
        ui.label(RichText::new("Upgrade Istio").semibold().size(super::text::L));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if super::icon_button(ui, super::Icon::Close, "Close", p).clicked() {
                *close = true;
            }
            if ui.add(super::Button::new("History", p)).clicked() {
                *show_history = true;
            }
            if ui
                .add_enabled(!w.busy(), super::Button::new("Delete", p).danger())
                .on_disabled_hover_text("A step is still running; wait for it first")
                .clicked()
            {
                w.confirm_cancel = false;
                w.confirm_delete = true;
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
    stepper(ui, &["Method", "Settings", "Review", "Run"], page, p);
    ui.separator();
    if w.confirm_delete {
        let impact = w.cancellation_impact();
        let subtitle = if impact.is_empty() {
            "This discards this upgrade and removes it from Upgrade history. No cluster changes are made."
        } else {
            "Existing cluster changes will remain; deleting only removes this upgrade record from Kaleido. These steps have completed or may have partially applied:"
        };
        match super::confirm_modal(
            ui.ctx(),
            "istio-wizard-confirm-delete",
            "Delete this upgrade?",
            subtitle,
            &impact,
            "Delete",
            true,
            p,
        ) {
            super::ConfirmResult::Confirmed => {
                w.confirm_delete = false;
                *delete = true;
            }
            super::ConfirmResult::Cancelled => w.confirm_delete = false,
            super::ConfirmResult::Open => {}
        }
    }
    if w.confirm_cancel {
        let impact = w.cancellation_impact();
        let subtitle = if w.busy() {
            "Existing cluster changes will remain; cancellation does not roll them back. The current step will finish first and no later steps will run."
        } else {
            "Existing cluster changes will remain; cancellation does not roll them back. These steps have completed or may have partially applied:"
        };
        match super::confirm_modal(
            ui.ctx(),
            "istio-wizard-confirm-cancel",
            "Cancel this upgrade?",
            subtitle,
            &impact,
            "Cancel upgrade",
            true,
            p,
        ) {
            super::ConfirmResult::Confirmed => {
                w.request_cancel();
                if w.cancelled {
                    *show_history = true;
                }
            }
            super::ConfirmResult::Cancelled => w.confirm_cancel = false,
            super::ConfirmResult::Open => {}
        }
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
        if settings_page(ui, w, mesh, mesh_key, helm, p) {
            w.review_plan = Some(
                w.cached_plan
                    .as_ref()
                    .filter(|(cfg, key, _)| *key == mesh_key && *cfg == w.cfg)
                    .map(|(_, _, planned)| planned.clone())
                    .unwrap_or_else(|| w.cfg.plan(mesh)),
            );
            w.review_values = Loadable::default();
        }
    } else if page == 2 {
        if review_page(ui, w, mesh, helm, conn.is_offline(), p) && !w.backup_saved {
            w.backup_saved = true;
            let reason = match w.cfg.mode {
                Mode::InPlace => format!("Before in-place upgrade to {}", w.cfg.version),
                Mode::Canary => format!("Before canary upgrade to {}", w.cfg.version),
                Mode::Promote => format!("Before promoting tag {} to {}", w.cfg.tag, w.cfg.revision),
                Mode::Abort => format!("Before aborting canary {} to {}", w.cfg.revision, w.cfg.from),
            };
            *auto_backup = Some((reason, w.id.clone(), w.cfg.overlay.clone()));
        }
    } else {
        steps(ui, w, mesh, helm, istioctl, conn, p, actions, show_history);
    }
}

/// Probes the local `istioctl` binary against the selected target version when using the
/// `istioctl` driver, so version mismatches warn on Settings and Review before running.
fn check_istioctl_version(w: &mut Wizard, mesh: &Mesh, istioctl: &Istioctl, offline: bool, ctx: &egui::Context) {
    w.istioctl_check.poll();
    if offline || w.planned.is_some() || w.cfg.driver != Driver::Istioctl {
        return;
    }
    let target = w.cfg.target_version(mesh);
    if target.trim().is_empty() || istio::parse_version(&target).is_none() {
        return;
    }
    let key = format!("{}:{}:{}", istioctl.auto, istioctl.binary, target);
    if w.istioctl_check_for.as_deref() == Some(key.as_str()) {
        return;
    }
    w.istioctl_check_for = Some(key);
    let ic = istioctl.clone();
    w.istioctl_check
        .start(ctx, async move { Ok(ic.check_version(&target).await) });
}

fn istioctl_warning(w: &Wizard, mesh: &Mesh) -> Option<String> {
    if w.cfg.driver != Driver::Istioctl {
        return None;
    }
    let target = w.cfg.target_version(mesh);
    let key_suffix = format!(":{target}");
    if !w
        .istioctl_check_for
        .as_deref()
        .is_some_and(|k| k.ends_with(&key_suffix))
    {
        return None;
    }
    match &w.istioctl_check.value {
        Some(Ok(Some(msg))) => Some(msg.clone()),
        _ => None,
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
    if cfg.driver == Driver::Helm {
        cfg.ingress = None;
        cfg.ingress_release = None;
    }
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
    let label = if value.is_empty() { "Choose" } else { value.as_str() }.to_string();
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
    let id = ui.scope_id().with(("istio-mode", mode.label()));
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

/// Width of the label column of a setting.
const LABEL_WIDTH: f32 = 150.0;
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
            if let Some(index) = super::segmented(ui, &labels, selected, p)
                && w.cfg.driver != drivers[index]
            {
                w.cfg.driver = drivers[index];
                w.cfg.profile = mesh.upgrade_profile(w.cfg.driver).to_string();
                w.cfg.ingress = None;
                w.cfg.ingress_release = None;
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
fn settings_page(
    ui: &mut egui::Ui,
    w: &mut Wizard,
    mesh: &Mesh,
    mesh_key: Option<(u64, u64)>,
    helm: &Helm,
    p: &Palette,
) -> bool {
    let ctx = ui.ctx().clone();
    let needs_plan = w
        .cached_plan
        .as_ref()
        .is_none_or(|(cfg, key, _)| *key != mesh_key || *cfg != w.cfg);
    if needs_plan {
        w.cached_plan = Some((w.cfg.clone(), mesh_key, w.cfg.plan(mesh)));
    }
    let planned = w.cached_plan.as_ref().map(|(_, _, p)| p.clone()).unwrap_or_default();
    let extra = 18.0 * planned.issues.len() as f32;
    body(ui, "istio-config-scroll", extra, |ui| {
        ui.add_space(space::S);
        ui.label(RichText::new(w.cfg.mode.label()).semibold().size(15.0));
        ui.add(egui::Label::new(RichText::new(w.cfg.mode.summary()).color(p.muted).size(12.0)).wrap());

        basics(ui, w, mesh, helm, &ctx, p);
        if matches!(w.cfg.mode, Mode::InPlace | Mode::Canary) {
            upgrade_components(ui, &mut w.cfg, mesh, p);
        }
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
    if let Some(warning) = istioctl_warning(w, mesh) {
        ui.add(egui::Label::new(RichText::new(format!("!  {warning}")).color(p.warning).size(12.0)).wrap());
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
            if ui.add(super::Button::new("Copy YAML", p)).clicked() {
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

fn review_page(ui: &mut egui::Ui, w: &mut Wizard, mesh: &Mesh, helm: &Helm, offline: bool, p: &Palette) -> bool {
    w.review_values.poll();
    let Some(plan) = w.review_plan.as_ref() else {
        return false;
    };
    let needs_values = plan.steps.iter().any(|s| {
        helm_values_source(&s.action).is_some()
            && !matches!(
                &s.action,
                StepAction::HelmUpgrade { values: Some(_), .. } | StepAction::HelmInstall { values: Some(_), .. }
            )
    });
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
            retry_values = ui.add(super::Button::new("Retry reading values", p)).clicked();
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
        if let Some(warning) = istioctl_warning(w, mesh) {
            ui.add(egui::Label::new(RichText::new(format!("!  {warning}")).color(p.warning)).wrap());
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
    let mut started_run = false;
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
            w.history_dirty = true;
            started_run = true;
        }
    }
    started_run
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
                        if w.cfg.driver == Driver::Helm {
                            w.cfg.ingress = None;
                            w.cfg.ingress_release = None;
                        }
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

/// What the running components say about the profile, shown beside the picker.
fn profile_detected(mesh: &Mesh, driver: Driver) -> String {
    let c = mesh.components;
    if c.is_empty() && mesh.planes.is_empty() {
        return "No component could be read from the cluster, so no profile is detected.".into();
    }
    let found = if c.is_empty() {
        "istiod only".to_string()
    } else {
        c.describe()
    };
    match mesh.detected_profile() {
        Some(profile) if mesh.upgrade_profile(driver).is_empty() => format!(
            "Detected from the cluster ({found}): the {profile} profile. The Helm chart has no {profile} profile, so no override keeps its values."
        ),
        Some(profile) => format!("Detected from the cluster ({found}): the {profile} profile."),
        None => format!("Detected in the cluster: {found}. They match no named profile; pick one to keep it."),
    }
}

fn upgrade_components(ui: &mut egui::Ui, cfg: &mut Config, mesh: &Mesh, p: &Palette) {
    let helm = cfg.driver == Driver::Helm;
    let gateways = cfg.gateway_choices(mesh);
    super::section(ui, "Profile and ingress", p);
    super::card_rows(ui, p, |ui| {
        let hint = if helm {
            "No override uses the saved istiod values."
        } else {
            "No override uses the install YAML or istioctl defaults. Change it if the detected profile doesn't match what you have."
        };
        setting(ui, "Profile", hint, p, |ui| {
            profile_picker(
                ui,
                &mut cfg.profile,
                helm,
                true,
                mesh.upgrade_profile(cfg.driver),
                ui.available_width(),
                p,
            );
            ui.label(
                RichText::new(profile_detected(mesh, cfg.driver))
                    .color(p.muted)
                    .size(super::text::S),
            );
        });
        if helm && gateways.is_empty() {
            setting(ui, "Ingress service", "", p, |ui| {
                ui.label("No Helm gateway on this revision.");
            });
            return;
        }
        let hint = if helm {
            "Only the selected gateway release changes Service type."
        } else {
            "Choosing a type enables istio-ingressgateway. No override follows the profile and YAML."
        };
        setting(ui, "Ingress service", hint, p, |ui| {
            ingress_picker(ui, &mut cfg.ingress, "No service override", ui.available_width(), p);
        });
        if helm && cfg.ingress.is_some() {
            setting(ui, "Gateway release", "", p, |ui| {
                let items: Vec<_> = gateways.iter().map(|g| (g.name.clone(), g.namespace.clone())).collect();
                let selected = gateways.iter().position(|g| Some(g) == cfg.ingress_release.as_ref());
                let shown = selected
                    .map(|i| format!("{}/{}", gateways[i].namespace, gateways[i].name))
                    .unwrap_or_else(|| "Choose gateway".into());
                if let Some(i) = super::select_menu(ui, &shown, ui.available_width(), &items, selected, p) {
                    cfg.ingress_release = Some(gateways[i].clone());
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
                        if ui.add(super::Button::new("All", p)).clicked() {
                            w.cfg.namespaces = injected.iter().map(|n| n.name.clone()).collect();
                        }
                        if ui.add(super::Button::new("None", p)).clicked() {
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
                    if ui.add(super::Button::new("Read again from the cluster", p)).clicked() {
                        w.overlay_for = None;
                        w.overlay_edited = false;
                    }
                });
        });
        setting(
            ui,
            "Extra flags",
            "Extra flags take precedence over the install YAML",
            p,
            |ui| {
                super::text_field(
                    ui,
                    &mut w.cfg.istioctl_args,
                    "e.g. --set meshConfig.accessLogFile=/dev/stdout",
                    320.0,
                );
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
            if ui.add(super::Button::new("Retry", p)).clicked() {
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
                    if step_row(ui, i, &step.title, status, open, p) {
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
        w.history_dirty = true;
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
            w.history_dirty = true;
        }
    }

    if let Some(i) = run_index {
        let step = planned_steps[i].clone();
        w.runs[i].confirming = false;
        let (h, ic, cn, version) = (helm.clone(), istioctl.clone(), conn.clone(), w.cfg.target_version(mesh));
        w.runs[i]
            .load
            .start(&ctx, istio::run_planned_step(step, version, h, ic, cn));
        w.history_dirty = true;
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
                    egui::Label::new(RichText::new(&run.output).monospace().size(super::text::XS))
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
            if failed && needs_istioctl && ui.add(super::Button::new("Open Preferences", p)).clicked() {
                actions.push(Action::ShowPreferences);
            }
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui
                .add(super::Button::new("Copy", p))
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
                egui::Label::new(RichText::new(text).monospace().size(super::text::XS))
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

    #[test]
    fn an_ambient_mesh_can_keep_its_profile_in_the_upgrade_picker() {
        let names = |helm, keep| {
            profiles(helm, true, keep)
                .into_iter()
                .map(|(name, _)| name)
                .collect::<Vec<_>>()
        };
        assert!(!names(false, "").contains(&"ambient".to_string()));
        assert!(names(false, "ambient").contains(&"ambient".to_string()));
        assert!(names(true, "ambient").contains(&"ambient".to_string()));
        assert!(!names(true, "minimal").contains(&"minimal".to_string()));
    }

    #[test]
    fn ingress_selection_tracks_yaml_and_helm_install() {
        let mut form = InstallForm {
            profile: "minimal".into(),
            ingress: Some(IngressService::ClusterIP),
            ..Default::default()
        };
        form.sync();
        let yaml: serde_json::Value = serde_yaml_ng::from_str(&form.manifest().unwrap()).unwrap();
        assert_eq!(
            yaml["spec"]["components"]["ingressGateways"][0]["k8s"]["service"]["type"],
            "ClusterIP"
        );
        form.doc = form.doc.replace("ClusterIP", "NodePort");
        form.sync();
        assert_eq!(form.ingress, Some(IngressService::NodePort));
        form.ingress = None;
        form.sync();
        assert!(!form.manifest().unwrap().contains("ingressGateways"));
        form.method = Method::Helm;
        form.profile = "demo".into();
        form.chart = "1.31.4".into();
        form.revision = "canary".into();
        form.sync();
        assert!(!form.command("istioctl", "helm", None).contains("/gateway "));
        form.ingress = Some(IngressService::LoadBalancer);
        form.sync();
        let command = form.command("istioctl", "helm", None);
        assert!(command.contains("istio-release/gateway -n istio-system --version 1.31.4 --set service.type=LoadBalancer --set revision=canary"));
        assert!(!form.doc.contains("service.type"));
    }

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
        record.config.profile = "minimal".into();
        record.config.ingress = Some(IngressService::NodePort);
        record.planned = record.config.plan(&mesh);
        let saved = serde_json::to_string(&record).unwrap();
        let restored = Wizard::restore(&serde_json::from_str(&saved).unwrap(), &mesh);
        assert_eq!(restored.cfg.ingress, Some(IngressService::NodePort));
        assert_eq!(restored.cfg.profile, "minimal");
        let mut old = serde_json::to_value(&record.config).unwrap();
        for key in ["profile", "ingress", "ingress_release"] {
            old.as_object_mut().unwrap().remove(key);
        }
        let legacy: Config = serde_json::from_value(old).unwrap();
        assert!(legacy.profile.is_empty() && legacy.ingress.is_none());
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

    #[test]
    fn downgrade_wizard_includes_new_tag_and_default_tag_from_make_default() {
        let mesh = istio::discover(
            &[istiod("1-30-4", "1.30.4"), istiod("1-31-4", "1.31.4")],
            &[
                Arc::new(
                    serde_json::from_value(serde_json::json!({
                        "apiVersion": "admissionregistration.k8s.io/v1",
                        "kind": "MutatingWebhookConfiguration",
                        "metadata": {
                            "name": "istio-revision-tag-stable",
                            "labels": {
                                "istio.io/tag": "stable",
                                "istio.io/rev": "1-31-4"
                            }
                        }
                    }))
                    .unwrap(),
                ),
                Arc::new(
                    serde_json::from_value(serde_json::json!({
                        "apiVersion": "admissionregistration.k8s.io/v1",
                        "kind": "MutatingWebhookConfiguration",
                        "metadata": {
                            "name": "istio-revision-tag-default",
                            "labels": {
                                "istio.io/tag": "default",
                                "istio.io/rev": "1-31-4"
                            }
                        }
                    }))
                    .unwrap(),
                ),
            ],
            &[shop("1-31-4")],
            &[],
        );
        let mut record = canary_record(&before_canary());
        record.config.tag = "stable".into();
        record.config.make_default = true;
        record.config.move_tags.clear();
        let w = downgrade_wizard(&record, &mesh);
        assert!(w.cfg.move_tags.contains(&"stable".to_string()));
        assert!(w.cfg.move_tags.contains(&"default".to_string()));
        assert!(
            !w.review_plan.as_ref().unwrap().blocked(),
            "downgrade plan should not be blocked by missing tags: {:?}",
            w.review_plan
        );
    }

    #[test]
    fn sync_history_skips_clean_wizard_and_removes_when_unplanned() {
        let mesh = before_canary();
        let mut w = Wizard::restore(&canary_record(&mesh), &mesh);
        let mut history = Vec::new();
        // Restored wizard starts clean, so sync_history is a no-op until dirtied.
        sync_history(&mut history, Some(&mut w), "cluster-a", false);
        assert!(history.is_empty());

        w.history_dirty = true;
        sync_history(&mut history, Some(&mut w), "cluster-a", false);
        assert_eq!(history.len(), 1);
        assert!(!w.history_dirty);

        // Going back to review drops `planned` and marks dirty -> removes from history.
        w.review_plan = w.planned.take();
        w.history_dirty = true;
        sync_history(&mut history, Some(&mut w), "cluster-a", false);
        assert!(history.is_empty());
        assert!(!w.history_dirty);
    }

    #[test]
    fn upgrade_label_and_downgrade_blocker_cover_all_modes() {
        let mesh = before_canary();
        let mut rec = canary_record(&mesh);
        assert!(upgrade_label(&rec).contains("Canary upgrade to 1.31.4"));
        rec.config.mode = Mode::InPlace;
        assert!(upgrade_label(&rec).contains("In-place upgrade to 1.31.4"));
        assert!(downgrade_blocker(&rec, &mesh).is_some());
        rec.config.mode = Mode::Promote;
        rec.config.tag = "stable".into();
        assert!(upgrade_label(&rec).contains("Move tag stable to 1-31-4"));
        rec.config.mode = Mode::Abort;
        assert!(upgrade_label(&rec).contains("Move back to 1-30-4 from 1-31-4"));
        rec.config.mode = Mode::Canary;
        assert!(downgrade_blocker(&rec, &mesh).unwrap().contains("1-31-4"));
        rec.config.from = "missing".into();
        assert!(downgrade_blocker(&rec, &mesh).unwrap().contains("missing"));
    }

    #[test]
    fn freeze_review_values_errors_when_release_values_are_missing() {
        let mut plan = Planned {
            steps: vec![Step {
                title: "Upgrade".into(),
                why: String::new(),
                destructive: true,
                retires: None,
                action: StepAction::HelmUpgrade {
                    release: ReleaseRef {
                        name: "istiod".into(),
                        namespace: "istio-system".into(),
                    },
                    chart: "istio-release/istiod".into(),
                    version: "1.31.4".into(),
                    set: vec![],
                    values: None,
                },
            }],
            issues: vec![],
        };
        let err = freeze_review_values(&mut plan, &ReviewValues::default()).unwrap_err();
        assert!(err.to_string().contains("istio-system/istiod"));
    }
}
