//! Helm Charts and Releases pages.

use std::sync::Arc;

use eframe::egui::{self, Align, Layout, Margin, RichText};

use crate::app::{Action, ClusterView, Op};
use crate::catalog::ClusterEntry;
use crate::k8s::conn::Connection;
use crate::k8s::helm::{self, Chart, Helm, Release, Repo, Revision};
use crate::k8s::util;
use crate::settings::Settings;
use crate::task::{self, Task};
use crate::theme::Palette;

pub fn helm_for(settings: &Settings, entry: &ClusterEntry) -> Helm {
    Helm {
        binary: settings.helm().to_string(),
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
    fn loading(&self) -> bool {
        self.task.is_some()
    }

    fn idle(&self) -> bool {
        self.task.is_none() && self.value.is_none()
    }
}

impl<T: Send + 'static> Loadable<T> {
    fn start(
        &mut self,
        ctx: &egui::Context,
        fut: impl std::future::Future<Output = anyhow::Result<T>> + Send + 'static,
    ) {
        self.task = Some(Task::spawn(ctx, fut));
    }

    fn poll(&mut self) -> bool {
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
}

#[derive(Default)]
struct ChartDetail {
    chart: Chart,
    versions: Loadable<Vec<Chart>>,
    version: String,
    readme: Loadable<String>,
    install: Option<InstallForm>,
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
    pub refresh_after_op: bool,
    release: Option<ReleaseDetail>,
    charts: Loadable<Vec<Chart>>,
    charts_query: String,
    repos: Loadable<Vec<Repo>>,
    repo_op: Loadable<String>,
    new_repo: (String, String),
    chart: Option<ChartDetail>,
}

fn error_or_spinner<T>(ui: &mut egui::Ui, l: &Loadable<T>, p: &Palette) -> bool {
    if l.loading() {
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
    state.releases.poll();
    if state.releases.idle() || (state.refresh_after_op && !state.releases.loading()) {
        state.refresh_after_op = false;
        state.releases.start(&ctx, h.clone().releases());
    }

    if let Some(detail) = &mut state.release {
        let mut close = false;
        egui::Panel::right("helm-release")
            .resizable(true)
            .default_size(620.0)
            .frame(egui::Frame::new().fill(p.panel).inner_margin(Margin::same(12)))
            .show(ui, |ui| release_detail(ui, detail, &h, p, actions, &mut close));
        if close {
            state.release = None;
        }
    }

    ui.horizontal(|ui| {
        if super::tool_button(ui, "⟳  Refresh", p).clicked() && !state.releases.loading() {
            state.releases.start(&ctx, h.clone().releases());
        }
        if state.releases.loading() {
            ui.add(egui::Spinner::new());
        }
    });
    if error_or_spinner(ui, &state.releases, p) {
        return;
    }
    let Some(Ok(list)) = &state.releases.value else { return };
    let needle = view.search.to_lowercase();
    let rows: Vec<&Release> = list
        .iter()
        .filter(|r| view.namespaces.is_empty() || view.namespaces.contains(&r.namespace))
        .filter(|r| {
            needle.is_empty() || r.name.to_lowercase().contains(&needle) || r.chart.to_lowercase().contains(&needle)
        })
        .collect();
    if rows.is_empty() {
        super::empty(ui, "No releases", "", p);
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
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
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
        state.release = open;
    }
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
    if d.upgrade.poll() {
        match &d.upgrade.value {
            Some(Ok(_)) => {
                actions.push(Action::Toast(format!("Release {} upgraded", d.name), false));
                d.history = Loadable::default();
            }
            Some(Err(e)) => actions.push(Action::Toast(format!("Upgrade failed: {e}"), true)),
            None => {}
        }
    }

    ui.horizontal(|ui| {
        ui.label(RichText::new(&d.name).strong().size(16.0));
        ui.label(RichText::new(&d.chart).color(p.muted));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if super::icon_button(ui, "🗙", "Close", p).clicked() {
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
                        d.upgrade.start(&ctx, async move {
                            let found = h.clone().search(chart.clone()).await?;
                            let chart_ref = found
                                .into_iter()
                                .find(|c| c.name.rsplit('/').next() == Some(chart.as_str()))
                                .map(|c| c.name)
                                .ok_or_else(|| {
                                    anyhow::anyhow!("chart {chart} is not in any configured Helm repository")
                                })?;
                            h.upgrade_values(ns, name, chart_ref, version, values).await
                        });
                    }
                    if d.upgrade.loading() {
                        ui.add(egui::Spinner::new());
                    }
                });
            });
            egui::ScrollArea::both().auto_shrink([false, false]).show(ui, |ui| {
                ui.add(
                    egui::TextEdit::multiline(&mut d.values_text)
                        .code_editor()
                        .desired_width(f32::INFINITY)
                        .desired_rows(24),
                );
            });
        }
        ReleaseTab::History => {
            if d.history.idle() {
                d.history
                    .start(&ctx, h.clone().history(d.namespace.clone(), d.name.clone()));
            }
            if error_or_spinner(ui, &d.history, p) {
                return;
            }
            let Some(Ok(revisions)) = &d.history.value else { return };
            egui::ScrollArea::both().show(ui, |ui| {
                egui::Grid::new("history")
                    .num_columns(5)
                    .striped(true)
                    .spacing([14.0, 6.0])
                    .show(ui, |ui| {
                        for t in ["Rev", "Status", "Chart", "Updated", ""] {
                            ui.label(RichText::new(t).color(p.muted).strong());
                        }
                        ui.end_row();
                        for (i, r) in revisions.iter().enumerate() {
                            ui.label(r.revision.to_string());
                            ui.label(RichText::new(&r.status).color(p.health(util::status_health(&r.status))))
                                .on_hover_text(&r.description);
                            ui.label(&r.chart);
                            ui.label(r.updated.split('.').next().unwrap_or(&r.updated));
                            if i > 0 && super::small_button(ui, "Rollback", p).clicked() {
                                actions.push(Action::Confirm {
                                    title: format!("Rollback {} to revision {}?", d.name, r.revision),
                                    message: format!("helm rollback {} {} -n {}", d.name, r.revision, d.namespace),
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
            });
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
                egui::ScrollArea::both().auto_shrink([false, false]).show(ui, |ui| {
                    ui.add(
                        egui::TextEdit::multiline(&mut t)
                            .code_editor()
                            .desired_width(f32::INFINITY),
                    );
                });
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
        egui::Panel::right("helm-chart")
            .resizable(true)
            .default_size(620.0)
            .frame(egui::Frame::new().fill(p.panel).inner_margin(Margin::same(12)))
            .show(ui, |ui| {
                chart_detail(ui, detail, &h, &default_ns, p, actions, &mut close)
            });
        if close {
            state.chart = None;
        }
    }

    egui::CollapsingHeader::new("Repositories")
        .default_open(false)
        .show(ui, |ui| {
            error_or_spinner(ui, &state.repos, p);
            if let Some(Ok(repos)) = &state.repos.value {
                if repos.is_empty() {
                    ui.label(RichText::new("No repositories configured.").color(p.muted));
                }
                egui::Grid::new("repos")
                    .num_columns(3)
                    .spacing([14.0, 4.0])
                    .show(ui, |ui| {
                        for r in repos {
                            ui.label(RichText::new(&r.name).strong());
                            ui.label(&r.url);
                            if super::small_button(ui, "Remove", p).clicked() && !state.repo_op.loading() {
                                state.repo_op.start(&ctx, h.clone().remove_repo(r.name.clone()));
                            }
                            ui.end_row();
                        }
                    });
            }
            ui.horizontal(|ui| {
                super::text_field(ui, &mut state.new_repo.0, "name", 120.0);
                super::text_field(ui, &mut state.new_repo.1, "https://charts.example.com", 300.0);
                let ok = !state.new_repo.0.trim().is_empty() && !state.new_repo.1.trim().is_empty();
                if ui
                    .add_enabled(ok && !state.repo_op.loading(), super::Button::new("Add repository", p))
                    .clicked()
                {
                    let (name, url) = (state.new_repo.0.trim().to_string(), state.new_repo.1.trim().to_string());
                    state.repo_op.start(&ctx, h.clone().add_repo(name, url));
                    state.new_repo = Default::default();
                }
                if state.repo_op.loading() {
                    ui.add(egui::Spinner::new());
                }
            });
        });
    ui.add_space(6.0);

    if error_or_spinner(ui, &state.charts, p) {
        return;
    }
    let Some(Ok(list)) = &state.charts.value else { return };
    if list.is_empty() {
        super::empty(ui, "No charts", "Add a Helm repository above, or change the search.", p);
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
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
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
    d.readme.poll();
    ui.horizontal(|ui| {
        ui.label(RichText::new(&d.chart.name).strong().size(16.0));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if super::icon_button(ui, "🗙", "Close", p).clicked() {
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
            egui::ScrollArea::vertical().max_height(380.0).show(ui, |ui| {
                if let Some(Ok(versions)) = &d.versions.value {
                    for v in versions.iter().take(100) {
                        ui.selectable_value(
                            &mut d.version,
                            v.version.clone(),
                            format!("{} (app {})", v.version, v.app_version),
                        );
                    }
                }
            });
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
        egui::ScrollArea::both().auto_shrink([false, false]).show(ui, |ui| {
            ui.add(
                egui::TextEdit::multiline(&mut form.values_text)
                    .code_editor()
                    .desired_width(f32::INFINITY)
                    .desired_rows(24),
            );
        });
        if cancel {
            d.install = None;
        }
        return;
    }

    if error_or_spinner(ui, &d.readme, p) {
        return;
    }
    if let Some(Ok(readme)) = &d.readme.value {
        egui::ScrollArea::both().auto_shrink([false, false]).show(ui, |ui| {
            markdown(ui, readme, p);
        });
    }
}

/// A light Markdown renderer for chart READMEs: headings, code blocks, bullets and paragraphs.
fn markdown(ui: &mut egui::Ui, text: &str, p: &Palette) {
    let mut in_code = false;
    let mut code = String::new();
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            if in_code {
                egui::Frame::new()
                    .fill(p.terminal_bg)
                    .corner_radius(4)
                    .inner_margin(Margin::same(8))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.add(egui::Label::new(RichText::new(code.trim_end()).monospace().size(12.0)).wrap());
                    });
                code.clear();
            }
            in_code = !in_code;
            continue;
        }
        if in_code {
            code.push_str(line);
            code.push('\n');
            continue;
        }
        let trimmed = line.trim();
        if let Some(h) = trimmed.strip_prefix("### ") {
            ui.label(RichText::new(h).strong().size(14.0));
        } else if let Some(h) = trimmed.strip_prefix("## ") {
            ui.add_space(6.0);
            ui.label(RichText::new(h).strong().size(16.0));
        } else if let Some(h) = trimmed.strip_prefix("# ") {
            ui.add_space(8.0);
            ui.label(RichText::new(h).strong().size(19.0));
        } else if let Some(item) = trimmed.strip_prefix("- ").or(trimmed.strip_prefix("* ")) {
            ui.horizontal_wrapped(|ui| {
                ui.label("•");
                ui.add(egui::Label::new(item.replace('`', "")).wrap());
            });
        } else if trimmed.is_empty() {
            ui.add_space(4.0);
        } else {
            ui.add(egui::Label::new(trimmed.replace('`', "")).wrap());
        }
    }
}
