//! Helm Charts and Releases pages.

use super::{margin, space};
use std::sync::Arc;

use eframe::egui::{self, Align, Layout, RichText};

use crate::app::{Action, ClusterView, Op};
use crate::catalog::ClusterEntry;
use crate::k8s::conn::Connection;
use crate::k8s::helm::{self, Chart, Helm, Release, Repo, Revision};
use crate::k8s::util;
use crate::settings::Settings;
use crate::task::{self, Task};
use crate::theme::Palette;
use crate::theme::Weight as _;

pub fn helm_for(settings: &Settings, entry: &ClusterEntry) -> Helm {
    Helm {
        binary: settings.helm(),
        entry: Some(entry.clone()),
    }
}

/// A value loaded in the background, with its last result kept for display.
pub struct Loadable<T> {
    task: Option<Task<T>>,
    pub value: Option<Result<T, String>>,
}

impl<T> Default for Loadable<T> {
    fn default() -> Self {
        Self {
            task: None,
            value: None,
        }
    }
}

impl<T> Loadable<T> {
    pub(super) fn loading(&self) -> bool {
        self.task.is_some()
    }

    pub(super) fn idle(&self) -> bool {
        self.task.is_none() && self.value.is_none()
    }
}

impl<T: Send + 'static> Loadable<T> {
    pub(super) fn start(
        &mut self,
        ctx: &egui::Context,
        fut: impl std::future::Future<Output = anyhow::Result<T>> + Send + 'static,
    ) {
        self.task = Some(Task::spawn(ctx, fut));
    }

    pub(super) fn poll(&mut self) -> bool {
        match task::poll(&mut self.task) {
            Some(r) => {
                self.value = Some(r.map_err(|e| format!("{e:#}")));
                true
            }
            None => false,
        }
    }
}

#[derive(Default, PartialEq, Clone, Copy)]
enum ReleaseTab {
    #[default]
    Values,
    History,
    Notes,
    Manifest,
    Upgrade,
}

#[derive(Default)]
struct ReleaseDetail {
    namespace: String,
    name: String,
    chart: String,
    tab: ReleaseTab,
    values: Loadable<String>,
    values_text: String,
    history: Loadable<Vec<Revision>>,
    notes: Loadable<String>,
    manifest: Loadable<String>,
    upgrade: Loadable<String>,
    /// The `repo/chart` the release is upgraded from, and the versions that repository offers.
    versions: Loadable<(String, Vec<Chart>)>,
    /// The version picked on the Upgrade tab.
    target: String,
    /// The version a running upgrade moves the release to; `None` while Save applies values.
    upgrading_to: Option<String>,
    /// The values a running Save sent. Once helm has taken them they are what the release holds.
    saving_values: Option<String>,
    /// Set when the release's chart changed, so the list behind the panel is reloaded.
    chart_changed: bool,
    /// Something outside the panel changed the release (a rollback): what was read from it is
    /// read again.
    stale: bool,
}

impl ReleaseDetail {
    /// Reads the release again: its values now, and the rest when its tab is next opened.
    fn reload(&mut self, ctx: &egui::Context, h: &Helm) {
        self.history = Loadable::default();
        self.notes = Loadable::default();
        self.manifest = Loadable::default();
        self.values
            .start(ctx, h.clone().values(self.namespace.clone(), self.name.clone(), false));
    }
}

/// The values a release holds once helm has applied `sent`. Until this is the panel's "original",
/// Save stays lit and an upgrade to another chart version would put the old values back.
fn saved_values(sent: Option<String>, values: &mut Loadable<String>) {
    if let Some(sent) = sent {
        values.value = Some(Ok(sent));
    }
}

#[derive(Default)]
struct ChartDetail {
    chart: Chart,
    versions: Loadable<Vec<Chart>>,
    version: String,
    readme: Loadable<String>,
    markdown: egui_commonmark::CommonMarkCache,
    /// The README as the viewer is given it, prepared once when it arrives.
    readme_text: String,
    install: Option<InstallForm>,
    /// A release was installed from here, so the Releases page has to read its list again.
    installed: bool,
}

#[derive(Default)]
struct InstallForm {
    name: String,
    namespace: String,
    values: Loadable<String>,
    values_text: String,
    result: Loadable<String>,
}

#[derive(Default)]
pub struct HelmState {
    releases: Loadable<Vec<Release>>,
    release_namespaces: std::collections::BTreeSet<String>,
    /// The list is out of date: it is read again the next time the Releases page is drawn.
    refresh_after_op: bool,
    release: Option<ReleaseDetail>,
    pending_upgrades: Vec<(String, Task<String>)>,
    charts: Loadable<Vec<Chart>>,
    charts_query: String,
    repos: Loadable<Vec<Repo>>,
    repo_op: Loadable<String>,
    new_repo: (String, String),
    chart: Option<ChartDetail>,
}

impl HelmState {
    // A drawer owns read requests, but closing it must not lose the result of a write.
    fn close_release(&mut self) {
        if let Some(detail) = self.release.take()
            && let Some(task) = detail.upgrade.task
        {
            self.pending_upgrades
                .push((format!("{}/{}", detail.namespace, detail.name), task));
        }
    }

    fn poll_pending_upgrades(&mut self, actions: &mut Vec<Action>) {
        self.pending_upgrades.retain(|(release, task)| {
            let Some(result) = task.take() else { return true };
            self.refresh_after_op = true;
            actions.push(match result {
                Ok(_) => Action::Toast(format!("Release {release} upgraded"), false),
                Err(e) => Action::Toast(format!("Upgrade of {release} failed: {e:#}"), true),
            });
            false
        });
    }

    fn select_release_namespaces(&mut self, namespaces: &std::collections::BTreeSet<String>) {
        if self.release_namespaces != *namespaces {
            self.release_namespaces.clone_from(namespaces);
            if !namespaces.is_empty()
                && self
                    .release
                    .as_ref()
                    .is_some_and(|detail| !namespaces.contains(&detail.namespace))
            {
                self.close_release();
            }
            // Drop the old task's result slot so a late reply can't overwrite the new selection.
            self.releases = Loadable::default();
        }
    }

    /// An uninstall or a rollback has ended: the list is read again, and so is the release whose
    /// panel is open, which a rollback gave other values and another revision.
    pub fn op_finished(&mut self) {
        self.refresh_after_op = true;
        if let Some(detail) = &mut self.release {
            detail.stale = true;
        }
    }
}

fn release_error_summary(error: &str) -> &'static str {
    if error.to_ascii_lowercase().contains("forbidden") {
        "Access to Helm releases was denied. Select a namespace you can access or ask your cluster administrator for permission."
    } else {
        "Helm could not load releases. Check the details below, then retry."
    }
}

pub(super) fn release_error(ui: &mut egui::Ui, error: &str, p: &Palette) {
    ui.add(egui::Label::new(RichText::new(release_error_summary(error)).color(p.error)).wrap());
    egui::CollapsingHeader::new("Error details").show(ui, |ui| {
        ui.add(egui::Label::new(error).wrap().selectable(true));
    });
}

fn release_failure_page(ui: &mut egui::Ui, error: &str, p: &Palette) {
    super::page_error(
        ui,
        "Couldn't load releases",
        release_error_summary(error),
        error,
        super::Icon::Helm,
        false,
        p,
    );
}

pub(super) fn error_or_spinner<T>(ui: &mut egui::Ui, l: &Loadable<T>, p: &Palette) -> bool {
    if l.loading() && l.value.is_none() {
        ui.horizontal(|ui| {
            ui.add(egui::Spinner::new());
            ui.label(RichText::new("Loading…").color(p.muted));
        });
    }
    if let Some(Err(e)) = &l.value {
        ui.add(egui::Label::new(RichText::new(e).color(p.error)).wrap());
        return true;
    }
    false
}

pub fn releases(
    ui: &mut egui::Ui,
    view: &mut ClusterView,
    conn: &Arc<Connection>,
    settings: &Settings,
    p: &Palette,
    actions: &mut Vec<Action>,
) {
    let ctx = ui.ctx().clone();
    let h = helm_for(settings, &conn.entry);
    let state = &mut view.helm;
    state.select_release_namespaces(&view.namespaces);
    state.poll_pending_upgrades(actions);
    state.releases.poll();
    if state.releases.idle() || (state.refresh_after_op && !state.releases.loading()) {
        state.refresh_after_op = false;
        state
            .releases
            .start(&ctx, h.clone().releases_in(view.namespaces.clone()));
    }

    if let Some(detail) = &mut state.release {
        if std::mem::take(&mut detail.stale) {
            detail.reload(&ctx, &h);
        }
        let mut close = false;
        let area = ctx
            .data(|d| d.get_temp::<egui::Rect>(super::details::page_area_id()))
            .unwrap_or(ui.max_rect());
        super::details::shell(&ctx, area, egui::Id::unique("helm-release"), p, |ui| {
            egui::Frame::new().inner_margin(margin(space::M)).show(ui, |ui| {
                release_detail(ui, detail, &h, p, actions, &mut close);
            });
        });
        if std::mem::take(&mut detail.chart_changed) {
            state.refresh_after_op = true;
        }
        if close {
            state.close_release();
        }
    }

    // One busy indicator: the button says "Refreshing" while a reload runs, and the "Loading…"
    // line below only shows before the first list has arrived.
    let busy = state.releases.loading();
    let label = if busy { "Refreshing" } else { "Refresh" };
    let refresh = super::toolbar(ui, |ui| {
        ui.add_enabled(!busy, super::Button::new(label, p).icon(super::Icon::Reload))
            .clicked()
    });
    if refresh {
        state
            .releases
            .start(&ctx, h.clone().releases_in(view.namespaces.clone()));
    }
    if let Some(Err(err)) = &state.releases.value {
        release_failure_page(ui, err, p);
        return;
    }
    let Some(Ok(list)) = &state.releases.value else {
        super::page_loading(ui, p);
        return;
    };
    let needle = view.search.to_lowercase();
    let rows: Vec<&Release> = list
        .iter()
        .filter(|r| view.namespaces.is_empty() || view.namespaces.contains(&r.namespace))
        .filter(|r| {
            needle.is_empty() || r.name.to_lowercase().contains(&needle) || r.chart.to_lowercase().contains(&needle)
        })
        .collect();
    if rows.is_empty() {
        if needle.is_empty() {
            super::empty(ui, "No releases", "", p);
        } else {
            super::empty_with_icon(ui, "No results", "Try a different search.", super::Icon::Search, p);
        }
        return;
    }
    let mut open = None;
    let headers = [
        ("Name", None),
        ("Namespace", Some(150.0)),
        ("Chart", Some(200.0)),
        ("Revision", Some(80.0)),
        ("App Version", Some(110.0)),
        ("Status", Some(120.0)),
        ("Updated", Some(160.0)),
    ];
    super::scroll_to_edge(ui, space::XL, |ui| {
        super::card(ui, p, |ui| {
            super::data_table(ui, "releases", &headers, rows.len(), p, |ui, row, column| {
                let r = &rows[row];
                match column {
                    0 => {
                        if super::link(ui, &r.name, p) {
                            let mut d = ReleaseDetail {
                                namespace: r.namespace.clone(),
                                name: r.name.clone(),
                                chart: r.chart.clone(),
                                ..Default::default()
                            };
                            d.values
                                .start(&ctx, h.clone().values(r.namespace.clone(), r.name.clone(), false));
                            open = Some(d);
                        }
                    }
                    1 => {
                        ui.label(RichText::new(&r.namespace).color(p.muted));
                    }
                    2 => {
                        ui.label(&r.chart);
                    }
                    3 => {
                        ui.label(&r.revision);
                    }
                    4 => {
                        ui.label(&r.app_version);
                    }
                    5 => {
                        super::pill(ui, &r.status, p.health(util::status_health(&r.status)), p);
                    }
                    _ => {
                        // helm prints `2024-01-02 03:04:05.678 +0700 +07`; keep date and time.
                        ui.label(RichText::new(r.updated.split('.').next().unwrap_or(&r.updated)).color(p.muted));
                    }
                }
            });
        });
    });
    if open.is_some() {
        state.close_release();
        state.release = open;
    }
}

/// The Upgrade tab: pick a chart version from the repository and apply it, reapplying the values
/// the release was installed with.
fn upgrade_tab(ui: &mut egui::Ui, d: &mut ReleaseDetail, h: &Helm, p: &Palette) {
    let ctx = ui.ctx().clone();
    let (chart, current) = helm::split_chart(&d.chart);
    if d.versions.idle() {
        let (h, chart, current) = (h.clone(), chart.clone(), current.clone());
        d.versions.start(&ctx, async move {
            let chart_ref = h.clone().resolve_chart(chart, current).await?;
            let versions = h.chart_versions(chart_ref.clone()).await?;
            Ok((chart_ref, versions))
        });
    }
    if error_or_spinner(ui, &d.versions, p) {
        return;
    }
    let Some(Ok((chart_ref, versions))) = &d.versions.value else {
        return;
    };
    if versions.is_empty() {
        ui.label(RichText::new(format!("{chart_ref} has no versions in the repository index.")).color(p.muted));
        return;
    }
    if !versions.iter().any(|v| v.version == d.target) {
        d.target = versions[0].version.clone();
    }
    // The values the release holds now. Unsaved edits on the Values tab are not applied.
    let values = match &d.values.value {
        Some(Ok(v)) if v.trim() != "null" => Some(v.clone()),
        Some(Ok(_)) => Some(String::new()),
        _ => None,
    };
    let busy = d.upgrade.loading();
    egui::Grid::new("upgrade")
        .num_columns(2)
        .spacing([12.0, 8.0])
        .show(ui, |ui| {
            ui.label("Chart");
            ui.label(RichText::new(chart_ref).color(p.muted));
            ui.end_row();
            ui.label("Current version");
            ui.label(&current);
            ui.end_row();
            ui.label("Upgrade to");
            let shown = versions
                .iter()
                .find(|v| v.version == d.target)
                .map(|v| format!("{} (app {})", v.version, v.app_version))
                .unwrap_or_default();
            ui.add_enabled_ui(!busy, |ui| {
                super::select(ui, &shown, 260.0, p, |ui| {
                    super::scroll_within(
                        ui,
                        f32::from(ui.spacing().menu_margin.right),
                        egui::ScrollArea::vertical().max_height(380.0),
                        |area, ui| {
                            area.show(ui, |ui| {
                                for v in versions.iter().take(100) {
                                    let mut label = format!("{} (app {})", v.version, v.app_version);
                                    if v.version == current {
                                        label.push_str(" - current");
                                    }
                                    ui.selectable_value(&mut d.target, v.version.clone(), label);
                                }
                            })
                        },
                    );
                });
            });
            ui.end_row();
        });
    ui.add_space(space::M);
    ui.label(
        RichText::new(
            "The release's own values are applied again with the new chart version, so its configuration \
             stays as it is. Values the new chart adds take that chart's defaults.",
        )
        .color(p.muted)
        .size(12.0),
    );
    ui.add_space(space::M);
    ui.horizontal(|ui| {
        let same = d.target == current;
        let ready = values.is_some() && !same && !busy;
        let label = if same {
            "Already on this version".to_string()
        } else {
            format!("Upgrade to {}", d.target)
        };
        if ui.add_enabled(ready, super::Button::new(&label, p).primary()).clicked()
            && let Some(values) = values
        {
            let (h, ns, name, version, chart_ref) = (
                h.clone(),
                d.namespace.clone(),
                d.name.clone(),
                d.target.clone(),
                chart_ref.clone(),
            );
            d.upgrading_to = Some(version.clone());
            d.upgrade.start(&ctx, async move {
                h.upgrade_values(ns, name, chart_ref, version, values).await
            });
        }
        if busy {
            ui.add(egui::Spinner::new());
            ui.label(RichText::new("Upgrading…").color(p.muted));
        }
    });
}

fn release_detail(
    ui: &mut egui::Ui,
    d: &mut ReleaseDetail,
    h: &Helm,
    p: &Palette,
    actions: &mut Vec<Action>,
    close: &mut bool,
) {
    let ctx = ui.ctx().clone();
    if d.values.poll()
        && let Some(Ok(v)) = &d.values.value
    {
        d.values_text = v.clone();
    }
    d.history.poll();
    d.notes.poll();
    d.manifest.poll();
    d.versions.poll();
    if d.upgrade.poll() {
        let target = d.upgrading_to.take();
        let sent = d.saving_values.take();
        match &d.upgrade.value {
            Some(Ok(_)) => {
                d.history = Loadable::default();
                d.notes = Loadable::default();
                d.manifest = Loadable::default();
                saved_values(sent, &mut d.values);
                match target {
                    Some(version) => {
                        actions.push(Action::Toast(
                            format!("Release {} upgraded to {version}", d.name),
                            false,
                        ));
                        d.chart = format!("{}-{version}", helm::split_chart(&d.chart).0);
                        d.chart_changed = true;
                    }
                    None => actions.push(Action::Toast(format!("Release {} upgraded", d.name), false)),
                }
            }
            Some(Err(e)) => actions.push(Action::Toast(format!("Upgrade failed: {e}"), true)),
            None => {}
        }
    }

    ui.horizontal(|ui| {
        ui.label(RichText::new(&d.name).semibold().size(super::text::L));
        ui.label(RichText::new(&d.chart).color(p.muted));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if super::icon_button(ui, super::Icon::Close, "Close", p).clicked() {
                *close = true;
            }
            if super::danger_button(ui, "Uninstall", p).clicked() {
                actions.push(Action::Confirm {
                    title: format!("Uninstall {}?", d.name),
                    message: format!(
                        "helm uninstall {} -n {} removes every resource of the release.",
                        d.name, d.namespace
                    ),
                    op: Op::HelmUninstall {
                        namespace: d.namespace.clone(),
                        name: d.name.clone(),
                    },
                });
                *close = true;
            }
        });
    });
    ui.horizontal(|ui| {
        for (tab, label) in [
            (ReleaseTab::Values, "Values"),
            (ReleaseTab::Upgrade, "Upgrade"),
            (ReleaseTab::History, "History"),
            (ReleaseTab::Notes, "Notes"),
            (ReleaseTab::Manifest, "Manifest"),
        ] {
            if super::tab(ui, label, d.tab == tab, p).clicked() {
                d.tab = tab;
            }
        }
    });
    ui.separator();
    match d.tab {
        ReleaseTab::Values => {
            if error_or_spinner(ui, &d.values, p) {
                return;
            }
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("User-supplied values. Saving runs helm upgrade with the same chart version.")
                        .color(p.muted)
                        .size(12.0),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let original = d
                        .values
                        .value
                        .as_ref()
                        .and_then(|v| v.as_ref().ok())
                        .cloned()
                        .unwrap_or_default();
                    let dirty = original != d.values_text;
                    if ui
                        .add_enabled(dirty && !d.upgrade.loading(), super::Button::new("Save", p).primary())
                        .clicked()
                    {
                        let (chart, version) = helm::split_chart(&d.chart);
                        let (h, ns, name, values) =
                            (h.clone(), d.namespace.clone(), d.name.clone(), d.values_text.clone());
                        d.saving_values = Some(values.clone());
                        d.upgrade.start(&ctx, async move {
                            let chart_ref = h.clone().resolve_chart(chart, version.clone()).await?;
                            h.upgrade_values(ns, name, chart_ref, version, values).await
                        });
                    }
                    if d.upgrade.loading() {
                        ui.add(egui::Spinner::new());
                    }
                });
            });
            let fill = ui.available_height();
            super::scroll_within(
                ui,
                space::M,
                egui::ScrollArea::both().auto_shrink([false, false]),
                |area, ui| {
                    area.show(ui, |ui| {
                        ui.add(
                            egui::TextEdit::multiline(&mut d.values_text)
                                .min_size(egui::vec2(0.0, fill))
                                // Per release: egui keeps undo history by id, and Ctrl+Z must not bring back
                                // the values of the release that was open before (which Save would apply).
                                .id(egui::Id::unique(("helm-release-values", &d.namespace, &d.name)))
                                .code_editor()
                                .desired_width(f32::INFINITY)
                                .desired_rows(24),
                        );
                    })
                },
            );
        }
        ReleaseTab::Upgrade => upgrade_tab(ui, d, h, p),
        ReleaseTab::History => {
            if d.history.idle() {
                d.history
                    .start(&ctx, h.clone().history(d.namespace.clone(), d.name.clone()));
            }
            if error_or_spinner(ui, &d.history, p) {
                return;
            }
            let Some(Ok(revisions)) = &d.history.value else { return };
            super::scroll_within(
                ui,
                space::M,
                egui::ScrollArea::vertical().auto_shrink([false, false]),
                |area, ui| {
                    area.show(ui, |ui| {
                        egui::Grid::new("history")
                            .num_columns(5)
                            .striped(true)
                            .spacing([14.0, 6.0])
                            .show(ui, |ui| {
                                for t in ["Rev", "Status", "Chart", "Updated", ""] {
                                    ui.label(RichText::new(t).color(p.muted).semibold());
                                }
                                ui.end_row();
                                for (i, r) in revisions.iter().enumerate() {
                                    ui.label(r.revision.to_string());
                                    ui.label(RichText::new(&r.status).color(p.health(util::status_health(&r.status))))
                                        .on_hover_text(&r.description);
                                    ui.label(&r.chart);
                                    ui.label(r.updated.split('.').next().unwrap_or(&r.updated));
                                    if i > 0 && ui.add(super::Button::new("Rollback", p)).clicked() {
                                        actions.push(Action::Confirm {
                                            title: format!("Rollback {} to revision {}?", d.name, r.revision),
                                            message: format!(
                                                "helm rollback {} {} -n {}",
                                                d.name, r.revision, d.namespace
                                            ),
                                            op: Op::HelmRollback {
                                                namespace: d.namespace.clone(),
                                                name: d.name.clone(),
                                                revision: r.revision,
                                            },
                                        });
                                    } else if i == 0 {
                                        ui.label(RichText::new("current").color(p.muted));
                                    }
                                    ui.end_row();
                                }
                            });
                    })
                },
            );
        }
        ReleaseTab::Notes | ReleaseTab::Manifest => {
            let (loadable, notes) = if d.tab == ReleaseTab::Notes {
                (&mut d.notes, true)
            } else {
                (&mut d.manifest, false)
            };
            if loadable.idle() {
                let (h, ns, name) = (h.clone(), d.namespace.clone(), d.name.clone());
                if notes {
                    loadable.start(&ctx, h.notes(ns, name));
                } else {
                    loadable.start(&ctx, h.manifest(ns, name));
                }
            }
            if error_or_spinner(ui, loadable, p) {
                return;
            }
            if let Some(Ok(text)) = &loadable.value {
                let mut t = text.clone();
                let fill = ui.available_height();
                super::scroll_within(
                    ui,
                    space::M,
                    egui::ScrollArea::both().auto_shrink([false, false]),
                    |area, ui| {
                        area.show(ui, |ui| {
                            ui.add(
                                egui::TextEdit::multiline(&mut t)
                                    .min_size(egui::vec2(0.0, fill))
                                    .code_editor()
                                    .desired_width(f32::INFINITY),
                            );
                        })
                    },
                );
            }
        }
    }
}

pub fn charts(
    ui: &mut egui::Ui,
    view: &mut ClusterView,
    conn: &Arc<Connection>,
    settings: &Settings,
    p: &Palette,
    actions: &mut Vec<Action>,
) {
    let ctx = ui.ctx().clone();
    let h = helm_for(settings, &conn.entry);
    let default_ns = view.target_namespace();
    let state = &mut view.helm;
    state.charts.poll();
    state.repos.poll();
    if state.repo_op.poll() {
        match &state.repo_op.value {
            Some(Ok(_)) => actions.push(Action::Toast("Repositories updated".into(), false)),
            Some(Err(e)) => actions.push(Action::Toast(e.clone(), true)),
            None => {}
        }
        state.repos = Loadable::default();
        state.charts = Loadable::default();
    }
    if state.repos.idle() {
        state.repos.start(&ctx, h.clone().repos());
    }
    if state.charts.idle() || (state.charts_query != view.search && !state.charts.loading()) {
        state.charts_query = view.search.clone();
        state.charts.start(&ctx, h.clone().search(view.search.clone()));
    }

    if let Some(detail) = &mut state.chart {
        let mut close = false;
        let area = ctx
            .data(|d| d.get_temp::<egui::Rect>(super::details::page_area_id()))
            .unwrap_or(ui.max_rect());
        super::details::shell(&ctx, area, egui::Id::unique("helm-chart"), p, |ui| {
            egui::Frame::new().inner_margin(margin(space::M)).show(ui, |ui| {
                chart_detail(ui, detail, &h, &default_ns, p, actions, &mut close);
            });
        });
        if std::mem::take(&mut detail.installed) {
            state.refresh_after_op = true;
        }
        if close {
            state.chart = None;
        }
    }

    let repo_count = match &state.repos.value {
        Some(Ok(repos)) => repos.len(),
        _ => 0,
    };
    let title = if repo_count > 0 {
        format!("Repositories ({repo_count})")
    } else {
        "Repositories".to_string()
    };
    egui::CollapsingHeader::new(title)
        .default_open(false)
        .show_unindented(ui, |ui| {
            ui.add_space(super::space::XS);
            error_or_spinner(ui, &state.repos, p);
            super::card_rows(ui, p, |ui| {
                if let Some(Ok(repos)) = &state.repos.value {
                    if repos.is_empty() {
                        ui.label(RichText::new("No repositories configured.").color(p.muted));
                    }
                    for r in repos {
                        super::row_break(ui, p);
                        ui.horizontal(|ui| {
                            // The name gets a third of the row, the address the rest, and Remove stays
                            // at the right edge: nothing here is wider than the window.
                            let name_width = (ui.available_width() * 0.3).clamp(90.0, 220.0);
                            ui.allocate_ui_with_layout(
                                egui::vec2(name_width, super::size::CONTROL),
                                Layout::left_to_right(Align::Center),
                                |ui| {
                                    ui.set_width(name_width);
                                    ui.add(egui::Label::new(RichText::new(&r.name).semibold()).truncate());
                                },
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui.add(super::Button::new("Remove", p)).clicked() && !state.repo_op.loading() {
                                    state.repo_op.start(&ctx, h.clone().remove_repo(r.name.clone()));
                                }
                                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                    ui.add(egui::Label::new(RichText::new(&r.url).color(p.muted)).truncate())
                                        .on_hover_text(&r.url);
                                });
                            });
                        });
                    }
                }
                super::row_break(ui, p);
                ui.horizontal(|ui| {
                    let button = 132.0;
                    let gap = ui.spacing().item_spacing.x;
                    let name_width = (ui.available_width() * 0.25).clamp(100.0, 200.0);
                    super::text_field(ui, &mut state.new_repo.0, "name", name_width);
                    let url_width = (ui.available_width() - button - gap).max(120.0);
                    super::text_field(ui, &mut state.new_repo.1, "https://charts.example.com", url_width);
                    let ok = !state.new_repo.0.trim().is_empty() && !state.new_repo.1.trim().is_empty();
                    let label = if state.repo_op.loading() {
                        "Adding"
                    } else {
                        "Add repository"
                    };
                    if ui
                        .add_enabled(
                            ok && !state.repo_op.loading(),
                            super::Button::new(label, p).min_width(button),
                        )
                        .clicked()
                    {
                        let (name, url) = (state.new_repo.0.trim().to_string(), state.new_repo.1.trim().to_string());
                        state.repo_op.start(&ctx, h.clone().add_repo(name, url));
                        state.new_repo = Default::default();
                    }
                });
            });
        });
    ui.add_space(space::S);

    if state.charts.loading() {
        super::page_loading(ui, p);
        return;
    }
    if let Some(Err(err)) = &state.charts.value {
        if super::page_error(
            ui,
            "Couldn't load charts",
            "Check your Helm repositories and try again.",
            err,
            super::Icon::Helm,
            true,
            p,
        ) {
            state.charts.start(&ctx, h.clone().search(view.search.clone()));
        }
        return;
    }
    let Some(Ok(list)) = &state.charts.value else {
        super::page_loading(ui, p);
        return;
    };
    if list.is_empty() {
        if state.charts_query.trim().is_empty() {
            super::empty(ui, "No charts", "Add a Helm repository above.", p);
        } else {
            super::empty_with_icon(ui, "No results", "Try a different search.", super::Icon::Search, p);
        }
        return;
    }
    let mut open = None;
    let charts = &list[..list.len().min(500)];
    let headers = [
        ("Name", Some(260.0)),
        ("Version", Some(100.0)),
        ("App Version", Some(110.0)),
        ("Description", None),
    ];
    super::scroll_to_edge(ui, space::XL, |ui| {
        super::card(ui, p, |ui| {
            super::data_table(ui, "charts", &headers, charts.len(), p, |ui, row, column| {
                let c = &charts[row];
                match column {
                    0 => {
                        if super::link(ui, &c.name, p) {
                            open = Some(c.clone());
                        }
                    }
                    1 => {
                        ui.label(&c.version);
                    }
                    2 => {
                        ui.label(RichText::new(&c.app_version).color(p.muted));
                    }
                    _ => {
                        ui.add(egui::Label::new(&c.description).truncate());
                    }
                }
            });
        });
    });
    if let Some(chart) = open {
        let mut d = ChartDetail {
            version: chart.version.clone(),
            chart: chart.clone(),
            ..Default::default()
        };
        d.versions.start(&ctx, h.clone().chart_versions(chart.name.clone()));
        d.readme
            .start(&ctx, h.clone().chart_readme(chart.name.clone(), chart.version.clone()));
        state.chart = Some(d);
    }
}

fn chart_detail(
    ui: &mut egui::Ui,
    d: &mut ChartDetail,
    h: &Helm,
    default_ns: &str,
    p: &Palette,
    actions: &mut Vec<Action>,
    close: &mut bool,
) {
    let ctx = ui.ctx().clone();
    d.versions.poll();
    if d.readme.poll()
        && let Some(Ok(text)) = &d.readme.value
    {
        d.readme_text = readable(text);
    }
    ui.horizontal(|ui| {
        ui.label(RichText::new(&d.chart.name).semibold().size(super::text::L));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if super::icon_button(ui, super::Icon::Close, "Close", p).clicked() {
                *close = true;
            }
            if d.install.is_none() && super::primary_button(ui, "Install", p).clicked() {
                let short = d.chart.name.rsplit('/').next().unwrap_or(&d.chart.name).to_string();
                let mut form = InstallForm {
                    name: short,
                    namespace: default_ns.to_string(),
                    ..Default::default()
                };
                form.values
                    .start(&ctx, h.clone().chart_values(d.chart.name.clone(), d.version.clone()));
                d.install = Some(form);
            }
        });
    });
    ui.label(RichText::new(&d.chart.description).color(p.muted));
    ui.horizontal(|ui| {
        ui.label("Version");
        let before = d.version.clone();
        super::select(ui, &before, 220.0, p, |ui| {
            super::scroll_within(
                ui,
                f32::from(ui.spacing().menu_margin.right),
                egui::ScrollArea::vertical().max_height(380.0),
                |area, ui| {
                    area.show(ui, |ui| {
                        if let Some(Ok(versions)) = &d.versions.value {
                            for v in versions.iter().take(100) {
                                ui.selectable_value(
                                    &mut d.version,
                                    v.version.clone(),
                                    format!("{} (app {})", v.version, v.app_version),
                                );
                            }
                        }
                    })
                },
            );
        });
        if before != d.version {
            d.readme
                .start(&ctx, h.clone().chart_readme(d.chart.name.clone(), d.version.clone()));
        }
    });
    ui.separator();

    if let Some(form) = &mut d.install {
        if form.values.poll()
            && let Some(Ok(v)) = &form.values.value
        {
            form.values_text = v.clone();
        }
        if form.result.poll() {
            match &form.result.value {
                Some(Ok(_)) => {
                    actions.push(Action::Toast(format!("Installed release {}", form.name), false));
                    d.installed = true;
                }
                Some(Err(e)) => actions.push(Action::Toast(format!("Install failed: {e}"), true)),
                None => {}
            }
        }
        let mut cancel = false;
        egui::Grid::new("install")
            .num_columns(2)
            .spacing([12.0, 6.0])
            .show(ui, |ui| {
                ui.label("Release name");
                super::text_field(ui, &mut form.name, "", 260.0);
                ui.end_row();
                ui.label("Namespace");
                super::text_field(ui, &mut form.namespace, "", 260.0);
                ui.end_row();
            });
        ui.horizontal(|ui| {
            let busy = form.result.loading();
            let ok = !form.name.trim().is_empty() && !form.namespace.trim().is_empty();
            if ui
                .add_enabled(ok && !busy, super::Button::new("Install", p).primary())
                .clicked()
            {
                let (h, chart, version, name, ns, values) = (
                    h.clone(),
                    d.chart.name.clone(),
                    d.version.clone(),
                    form.name.trim().to_string(),
                    form.namespace.trim().to_string(),
                    form.values_text.clone(),
                );
                form.result.start(&ctx, h.install(chart, version, name, ns, values));
            }
            if super::tool_button(ui, "Cancel", p).clicked() {
                cancel = true;
            }
            if busy {
                ui.add(egui::Spinner::new());
                ui.label("Installing…");
            }
            if let Some(Ok(out)) = &form.result.value {
                ui.label(RichText::new("Installed").color(p.ok)).on_hover_text(out);
            }
        });
        error_or_spinner(ui, &form.values, p);
        let fill = ui.available_height();
        super::scroll_within(
            ui,
            space::M,
            egui::ScrollArea::both().auto_shrink([false, false]),
            |area, ui| {
                area.show(ui, |ui| {
                    ui.add(
                        egui::TextEdit::multiline(&mut form.values_text)
                            .min_size(egui::vec2(0.0, fill))
                            // Per chart, so undo never brings back another chart's values.
                            .id(egui::Id::unique(("helm-install-values", &d.chart.name)))
                            .code_editor()
                            .desired_width(f32::INFINITY)
                            .desired_rows(24),
                    );
                })
            },
        );
        if cancel {
            d.install = None;
        }
        return;
    }

    if error_or_spinner(ui, &d.readme, p) {
        return;
    }
    if let Some(Ok(_)) = &d.readme.value {
        super::scroll_within(
            ui,
            space::M,
            egui::ScrollArea::vertical().auto_shrink([false, false]),
            |area, ui| {
                area.show(ui, |ui| {
                    egui_commonmark::CommonMarkViewer::new().show(ui, &mut d.markdown, &d.readme_text);
                })
            },
        );
    }
}

/// READMEs open with `<!-- … -->` markers that the viewer would print as text.
fn strip_html_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("<!--") {
        out.push_str(&rest[..start]);
        match rest[start..].find("-->") {
            Some(end) => rest = &rest[start + end + 3..],
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

/// What the viewer is given: no comments, and tables turned into lists. A chart's parameter tables
/// are several columns wide and the drawer is narrow, so each row becomes a short block instead:
/// the first cell on its own line, then the others each under their column's name.
fn readable(text: &str) -> String {
    let text = strip_html_comments(text);
    let lines: Vec<&str> = text.lines().collect();
    let mut out = String::with_capacity(text.len());
    let mut in_code = false;
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        if line.trim_start().starts_with("```") || line.trim_start().starts_with("~~~") {
            in_code = !in_code;
        }
        let is_table = !in_code && line.contains('|') && lines.get(i + 1).is_some_and(|next| is_table_rule(next));
        if !is_table {
            out.push_str(line);
            out.push('\n');
            i += 1;
            continue;
        }
        let header = table_cells(line);
        i += 2;
        while i < lines.len() && lines[i].contains('|') && !lines[i].trim().is_empty() {
            let cells = table_cells(lines[i]);
            let mut cells = cells.iter().enumerate().filter(|(_, c)| !c.is_empty());
            if let Some((_, first)) = cells.next() {
                out.push_str(&format!("**{}**  \n", first.replace('`', "")));
            }
            for (n, cell) in cells {
                match header.get(n).filter(|h| !h.is_empty()) {
                    Some(h) => out.push_str(&format!("*{h}:* {cell}  \n")),
                    None => out.push_str(&format!("{cell}  \n")),
                }
            }
            out.push('\n');
            i += 1;
        }
    }
    out
}

fn is_table_rule(line: &str) -> bool {
    let t = line.trim();
    t.contains('-') && t.contains('|') && t.chars().all(|c| matches!(c, '|' | '-' | ':' | ' '))
}

fn table_cells(line: &str) -> Vec<String> {
    let t = line.trim().trim_start_matches('|').trim_end_matches('|');
    let mut cells = Vec::new();
    let mut cell = String::new();
    let mut chars = t.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek() == Some(&'|') => {
                cell.push('|');
                chars.next();
            }
            '|' => cells.push(std::mem::take(&mut cell).trim().to_string()),
            _ => cell.push(c),
        }
    }
    cells.push(cell.trim().to_string());
    cells
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_drawer_only_closes_when_its_namespace_leaves_the_selection() {
        let mut state = HelmState {
            release: Some(ReleaseDetail {
                namespace: "app".into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        state.select_release_namespaces(&["app".into(), "other".into()].into());
        assert!(state.release.is_some());
        state.select_release_namespaces(&Default::default());
        assert!(state.release.is_some());
        state.op_finished();
        state.select_release_namespaces(&["other".into()].into());
        assert!(state.release.is_none());
        assert!(state.refresh_after_op);
    }

    #[tokio::test]
    async fn hidden_upgrade_reports_once_and_refreshes_the_selected_scope() {
        let mut detail = ReleaseDetail {
            namespace: "app".into(),
            name: "web".into(),
            ..Default::default()
        };
        detail
            .upgrade
            .start(&egui::Context::default(), async { Ok(String::new()) });
        let mut state = HelmState {
            release: Some(detail),
            ..Default::default()
        };
        state.select_release_namespaces(&["other".into()].into());
        let mut actions = Vec::new();
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !state.pending_upgrades.is_empty() {
                tokio::task::yield_now().await;
                state.poll_pending_upgrades(&mut actions);
            }
        })
        .await
        .unwrap();
        state.poll_pending_upgrades(&mut actions);
        assert!(matches!(actions.as_slice(), [Action::Toast(text, false)] if text.contains("app/web")));
        assert!(state.refresh_after_op && state.release.is_none());
        assert!(state.release_namespaces.len() == 1 && state.release_namespaces.contains("other"));
    }

    #[tokio::test]
    async fn switching_namespaces_drops_previous_results_and_inflight_refresh() {
        let mut state = HelmState::default();
        state.releases.value = Some(Err("cluster-wide list denied".into()));
        state.releases.start(&egui::Context::default(), async { Ok(vec![]) });
        state.select_release_namespaces(&["app".to_string()].into());
        assert!(state.releases.idle());
        state.releases.value = Some(Ok(vec![]));
        state.select_release_namespaces(&["app".to_string()].into());
        assert!(!state.releases.idle());
        state.select_release_namespaces(&Default::default());
        assert!(state.releases.idle());
    }

    #[test]
    fn release_failure_is_centered_and_details_are_optional() {
        use egui_kittest::{Harness, kittest::Queryable as _};

        let mut init = true;
        let error = "secrets is forbidden";
        let mut h = Harness::builder().with_size(egui::vec2(960.0, 480.0)).build_ui(|ui| {
            if std::mem::take(&mut init) {
                crate::theme::install_fonts(ui.ctx());
                return;
            }
            release_failure_page(ui, error, &crate::theme::THEMES[0].palette);
        });
        h.run();
        let title = h.get_by_label("Couldn't load releases").rect();
        assert!((title.center().x - 480.0).abs() < 2.0);
        assert!(h.query_by_label(error).is_none());
        h.get_by_label("Error details").click();
        h.run();
        assert!(h.query_by_label(error).is_some());
        assert!(h.query_by_label("Copy error").is_some());
        h.get_by_label("Hide details").click();
        h.run();
        assert!(h.query_by_label(error).is_none());
    }

    #[test]
    fn release_errors_distinguish_denial_from_other_failures() {
        assert!(release_error_summary("Error: secrets is forbidden").contains("denied"));
        assert!(!release_error_summary("connection refused").contains("denied"));
    }

    #[test]
    fn tables_become_blocks() {
        let md = "Intro\n\n| Name | Description | Default |\n|------|-------------|---------|\n| `a.b` | Does a thing | `true` |\n| c | | 1 |\n\nAfter\n";
        let out = readable(md);
        assert!(out.contains("**a.b**  \n*Description:* Does a thing  \n*Default:* `true`  \n"));
        assert!(out.contains("**c**  \n*Default:* 1  \n"));
        assert!(out.contains("Intro") && out.contains("After"));
        assert!(!out.contains("|---"));
    }

    #[test]
    fn code_blocks_keep_their_pipes() {
        let md = "```\n| a | b |\n|---|---|\n```\n";
        assert_eq!(readable(md), md);
    }

    #[test]
    fn comments_are_dropped() {
        assert_eq!(strip_html_comments("a<!-- x -->b"), "ab");
    }

    #[test]
    fn saved_values_become_what_the_release_holds() {
        let mut values = Loadable::<String> {
            value: Some(Ok("replicas: 1\n".into())),
            ..Default::default()
        };
        // An upgrade to another chart version sends nothing new: the values stay.
        saved_values(None, &mut values);
        assert_eq!(values.value, Some(Ok("replicas: 1\n".into())));
        // After Save, the Upgrade tab and the "modified" check go by what was saved.
        saved_values(Some("replicas: 3\n".into()), &mut values);
        assert_eq!(values.value, Some(Ok("replicas: 3\n".into())));
    }

    #[test]
    fn a_finished_operation_reloads_the_list_and_the_open_release() {
        let mut state = HelmState::default();
        state.op_finished();
        assert!(state.refresh_after_op);
        state.release = Some(ReleaseDetail::default());
        state.op_finished();
        assert!(state.release.as_ref().unwrap().stale);
    }
}
