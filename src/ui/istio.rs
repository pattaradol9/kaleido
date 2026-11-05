//! The Istio Upgrade page: what runs in the cluster, and a wizard that walks an in-place or canary
//! upgrade one step at a time. The steps themselves come from [`crate::k8s::istio`]; this view
//! shows each one with its command, runs it, and keeps the next one waiting until it is done.

use std::sync::Arc;

use anyhow::Result;
use eframe::egui::{self, Align, Layout, RichText};

use super::helm::{Loadable, helm_for};
use super::{margin, space};
use crate::app::{Action, ClusterView};
use crate::k8s::conn::Connection;
use crate::k8s::helm::{Chart, Helm, Release};
use crate::k8s::istio::{
    self, Action as StepAction, Config, Driver, Istioctl, Mesh, Mode, Planned, REPO_NAME, REPO_URL, SYSTEM_NAMESPACE,
    Severity, Step, Tool,
};
use crate::k8s::ops;
use crate::settings::Settings;
use crate::theme::Palette;

#[derive(Default)]
pub struct IstioState {
    mesh: Mesh,
    /// What the mesh was built from, so it is rebuilt only when the cluster or the releases change.
    key: Option<(u64, u64)>,
    releases: Loadable<Vec<Release>>,
    release_generation: u64,
    wizard: Option<Wizard>,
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

    /// Opens the upgrade wizard on the current mesh.
    pub fn open_wizard(&mut self) {
        self.wizard = Some(Wizard::new(&self.mesh));
    }

    /// Opens the wizard already filled in and on its steps, as if the user had typed `version` and
    /// asked for them, for tests.
    pub fn open_wizard_at_steps(&mut self, version: &str, overlay: &str) {
        let mut w = Wizard::new(&self.mesh);
        w.cfg.version = version.into();
        w.cfg.revision = istio::revision_name(version);
        w.cfg.overlay = overlay.into();
        w.overlay_edited = true;
        let planned = w.cfg.plan(&self.mesh);
        w.runs = planned.steps.iter().map(|_| StepRun::default()).collect();
        w.planned = Some(planned);
        self.wizard = Some(w);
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
    /// Set once the steps are shown.
    planned: Option<Planned>,
    runs: Vec<StepRun>,
}

#[derive(Default)]
struct StepRun {
    load: Loadable<String>,
    done: bool,
    skipped: bool,
    /// A destructive step waits for a second click.
    confirming: bool,
    output: String,
}

impl Wizard {
    fn new(mesh: &Mesh) -> Self {
        Self {
            cfg: Config::new(mesh),
            versions: Loadable::default(),
            revision_auto: true,
            overlay: Loadable::default(),
            overlay_for: None,
            overlay_edited: false,
            on_settings: false,
            planned: None,
            runs: Vec::new(),
        }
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
        entry: Some(conn.entry.clone()),
    };
    let state = &mut view.istio;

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

    let IstioState {
        mesh, releases, wizard, ..
    } = state;

    if let Some(w) = wizard {
        let mut close = false;
        let area = ctx
            .data(|d| d.get_temp::<egui::Rect>(super::details::page_area_id()))
            .unwrap_or(ui.max_rect());
        super::details::shell(&ctx, area, egui::Id::new("istio-wizard"), p, |ui| {
            egui::Frame::new().inner_margin(margin(space::M)).show(ui, |ui| {
                wizard_ui(ui, w, mesh, releases, &helm, &istioctl, conn, p, actions, &mut close);
            });
        });
        if close {
            *wizard = None;
        }
    }

    ui.horizontal(|ui| {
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
        let can_start = !mesh.planes.is_empty() && wizard.is_none();
        if ui
            .add_enabled(can_start, super::Button::new("Upgrade…", p).primary())
            .on_disabled_hover_text(if mesh.planes.is_empty() {
                "No istiod was found in this cluster"
            } else {
                "The upgrade wizard is open"
            })
            .clicked()
        {
            *wizard = Some(Wizard::new(mesh));
        }
        if let Some(Err(e)) = &releases.value {
            ui.label(
                RichText::new(format!("Helm releases are unavailable ({})", first_line(e)))
                    .color(p.muted)
                    .size(12.0),
            );
        }
    });

    if mesh.planes.is_empty() {
        super::empty(
            ui,
            "No Istio control plane",
            "No istiod Deployment was found in this cluster.",
            p,
        );
        return;
    }

    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        control_planes(ui, mesh, p);
        namespaces(ui, mesh, p);
    });
}

fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or(text)
}

fn control_planes(ui: &mut egui::Ui, mesh: &Mesh, p: &Palette) {
    super::section(ui, "Control planes", p);
    let headers = [
        ("Revision", None),
        ("Version", Some(110.0)),
        ("Ready", Some(80.0)),
        ("Tags", Some(200.0)),
        ("Installed with", Some(160.0)),
        ("Namespaces", Some(110.0)),
    ];
    super::card(ui, p, |ui| {
        super::data_table(ui, "istio-planes", &headers, mesh.planes.len(), p, |ui, row, column| {
            let plane = &mesh.planes[row];
            match column {
                0 => {
                    ui.label(RichText::new(&plane.revision).strong());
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
                    ui.label(match &plane.release {
                        Some(r) => format!("Helm ({})", r.name),
                        None => "istioctl".to_string(),
                    });
                }
                _ => {
                    let n = mesh
                        .namespaces
                        .iter()
                        .filter(|n| n.revision.as_deref() == Some(plane.revision.as_str()))
                        .count();
                    ui.label(n.to_string());
                }
            }
        });
    });
}

fn namespaces(ui: &mut egui::Ui, mesh: &Mesh, p: &Palette) {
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
    ];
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
                    _ => {
                        let current = ns
                            .revision
                            .as_deref()
                            .and_then(|r| mesh.plane(r))
                            .map(|plane| plane.version.as_str())
                            .filter(|v| !v.is_empty());
                        match current {
                            Some(current) if !versions.is_empty() => {
                                let behind: usize = versions
                                    .iter()
                                    .filter(|(v, _)| v.as_str() != current)
                                    .map(|(_, n)| n)
                                    .sum();
                                if behind == 0 {
                                    super::pill(ui, "Up to date", p.ok, p);
                                } else {
                                    super::pill(ui, &format!("{behind} behind"), p.warning, p);
                                }
                            }
                            _ => {
                                ui.label(RichText::new("—").color(p.muted));
                            }
                        }
                    }
                }
            },
        );
    });
}

#[allow(clippy::too_many_arguments)]
fn wizard_ui(
    ui: &mut egui::Ui,
    w: &mut Wizard,
    mesh: &Mesh,
    releases: &mut Loadable<Vec<Release>>,
    helm: &Helm,
    istioctl: &Istioctl,
    conn: &Arc<Connection>,
    p: &Palette,
    actions: &mut Vec<Action>,
    close: &mut bool,
) {
    w.versions.poll();
    load_install_config(w, mesh, conn, &ui.ctx().clone());
    ui.horizontal(|ui| {
        ui.label(RichText::new("Upgrade Istio").strong().size(16.0));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if super::icon_button(ui, super::Icon::Close, "Close", p).clicked() {
                *close = true;
            }
        });
    });
    let page = if w.planned.is_some() {
        2
    } else if w.on_settings {
        1
    } else {
        0
    };
    stepper(ui, page, p);
    ui.separator();
    if page == 0 {
        method_page(ui, w, mesh, p);
    } else if page == 1 {
        if settings_page(ui, w, mesh, helm, p) {
            let planned = w.cfg.plan(mesh);
            w.runs = planned.steps.iter().map(|_| StepRun::default()).collect();
            w.planned = Some(planned);
        }
    } else {
        steps(ui, w, mesh, releases, helm, istioctl, conn, p, actions);
    }
}

/// With istioctl, the mesh's own settings are read from the cluster once per revision, so the
/// upgrade keeps them. Whatever the user has typed in the editor is never overwritten.
fn load_install_config(w: &mut Wizard, mesh: &Mesh, conn: &Arc<Connection>, ctx: &egui::Context) {
    if w.overlay.poll() && !w.overlay_edited {
        w.cfg.overlay = match &w.overlay.value {
            Some(Ok(text)) => text.clone(),
            _ => String::new(),
        };
    }
    let wanted = w.cfg.driver == Driver::Istioctl && matches!(w.cfg.mode, Mode::InPlace | Mode::Canary);
    if !wanted || conn.is_offline() || w.overlay.loading() || w.overlay_for.as_deref() == Some(w.cfg.from.as_str()) {
        return;
    }
    let Some(plane) = mesh.plane(&w.cfg.from) else { return };
    w.overlay_for = Some(w.cfg.from.clone());
    w.overlay_edited = false;
    w.overlay.start(
        ctx,
        istio::installed_overlay(conn.clone(), plane.namespace.clone(), plane.revision.clone()),
    );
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
                let title = RichText::new(mode.label()).strong();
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

/// Where the user is: choose a method, set it up, run the steps.
fn stepper(ui: &mut egui::Ui, current: usize, p: &Palette) {
    ui.horizontal(|ui| {
        for (i, label) in ["Method", "Settings", "Run"].into_iter().enumerate() {
            if i > 0 {
                ui.label(RichText::new("—").color(p.muted));
            }
            let text = RichText::new(format!("{}  {label}", i + 1));
            ui.label(if i == current {
                text.strong().color(p.accent)
            } else {
                text.color(p.muted)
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
    egui::ScrollArea::vertical()
        .id_salt(id)
        .max_height((ui.available_height() - FOOTER_HEIGHT - extra).max(120.0))
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.add_space(space::XS);
            add(ui);
            ui.add_space(space::M);
        });
}

/// The bar at the bottom of a page: a way back on the left, the way forward on the right.
fn footer(ui: &mut egui::Ui, left: impl FnOnce(&mut egui::Ui), right: impl FnOnce(&mut egui::Ui)) {
    ui.separator();
    ui.horizontal(|ui| {
        left(ui);
        ui.with_layout(Layout::right_to_left(Align::Center), right);
    });
}

/// What the wizard found, so the choices that follow make sense.
fn mesh_summary(ui: &mut egui::Ui, w: &mut Wizard, mesh: &Mesh, p: &Palette) {
    super::card_rows(ui, p, |ui| {
        super::kv_row(ui, "Control planes", p, |ui| {
            for plane in &mesh.planes {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&plane.revision).strong());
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
                        ui.label(RichText::new(revision).strong());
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
            ui.horizontal(|ui| {
                let detected = mesh.driver();
                let other = if w.cfg.driver == Driver::Helm {
                    Driver::Istioctl
                } else {
                    Driver::Helm
                };
                ui.label(RichText::new(w.cfg.driver.label()).strong());
                let note = if w.cfg.driver == detected {
                    "detected".to_string()
                } else {
                    format!("detected: {}", detected.label())
                };
                ui.label(RichText::new(note).color(p.muted).size(12.0));
                if super::small_button(ui, &format!("Use {} instead", other.label()), p).clicked() {
                    w.cfg.driver = other;
                }
            });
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
        ui.label(RichText::new(w.cfg.mode.label()).strong().size(15.0));
        ui.add(egui::Label::new(RichText::new(w.cfg.mode.summary()).color(p.muted).size(12.0)).wrap());

        basics(ui, w, mesh, helm, &ctx, p);
        if matches!(w.cfg.mode, Mode::Canary | Mode::Abort) {
            tags_section(ui, w, mesh, p);
        }
        namespaces_section(ui, w, mesh, p);
        if w.cfg.mode == Mode::Canary {
            after_section(ui, w, p);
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
                .add_enabled(!planned.blocked(), super::Button::new("Show steps", p).primary())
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
                ui.horizontal(|ui| {
                    if super::text_field(ui, &mut w.cfg.version, "e.g. 1.31.3", 120.0).changed() {
                        auto_revision(w);
                    }
                    if w.cfg.driver == Driver::Helm {
                        versions_picker(ui, w, helm, ctx, p);
                    }
                });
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
                    ui.label(RichText::new(&w.cfg.from).strong());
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
            egui::CollapsingHeader::new(RichText::new(title).strong())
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
                    egui::ScrollArea::vertical()
                        .max_height(220.0)
                        .id_salt("istio-config-ns")
                        .show(ui, |ui| {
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
                        });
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
            egui::CollapsingHeader::new(RichText::new(title).strong())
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

fn versions_picker(ui: &mut egui::Ui, w: &mut Wizard, helm: &Helm, ctx: &egui::Context, p: &Palette) {
    if w.versions.loading() {
        ui.add(egui::Spinner::new());
        return;
    }
    match &w.versions.value {
        Some(Ok(list)) if !list.is_empty() => {
            let mut picked = None;
            super::select(ui, "Versions", 120.0, p, |ui| {
                egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                    for chart in list.iter().take(60) {
                        if ui
                            .selectable_label(w.cfg.version == chart.version, &chart.version)
                            .clicked()
                        {
                            picked = Some(chart.version.clone());
                            ui.close();
                        }
                    }
                });
            });
            if let Some(v) = picked {
                w.cfg.version = v;
                auto_revision(w);
            }
        }
        other => {
            let error = match other {
                Some(Err(e)) => Some(first_line(e).to_string()),
                _ => None,
            };
            if super::small_button(ui, "Load versions", p)
                .on_hover_text("Adds the Istio Helm repository if needed and lists the released chart versions")
                .clicked()
            {
                let h = helm.clone();
                w.versions.start(ctx, async move {
                    ensure_repo(&h, true).await?;
                    h.chart_versions(format!("{REPO_NAME}/istiod")).await
                });
            }
            if let Some(e) = error {
                ui.label(RichText::new(e).color(p.error).size(12.0));
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn steps(
    ui: &mut egui::Ui,
    w: &mut Wizard,
    mesh: &Mesh,
    releases: &mut Loadable<Vec<Release>>,
    helm: &Helm,
    istioctl: &Istioctl,
    conn: &Arc<Connection>,
    p: &Palette,
    actions: &mut Vec<Action>,
) {
    let ctx = ui.ctx().clone();
    let started = w.runs.iter().any(|r| r.load.loading() || r.done);

    ui.horizontal(|ui| {
        if ui
            .add_enabled(!started, super::Button::new("Back", p))
            .on_disabled_hover_text("Steps have started; finish or skip them")
            .clicked()
        {
            w.planned = None;
            w.runs.clear();
            return;
        }
        ui.label(RichText::new(format!("{} · {}", w.cfg.mode.label(), w.cfg.driver.label())).color(p.muted));
    });
    let Some(planned_steps) = w.planned.as_ref().map(|pl| pl.steps.clone()) else {
        return;
    };
    for issue in w.planned.as_ref().map(|pl| pl.issues.clone()).unwrap_or_default() {
        ui.add(egui::Label::new(RichText::new(format!("!  {}", issue.message)).color(p.warning)).wrap());
    }
    ui.add_space(space::S);

    let busy = w.runs.iter().any(|r| r.load.loading());
    let mut run_index = None;
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        for (i, step) in planned_steps.iter().enumerate() {
            // Results of a finished run.
            if w.runs[i].load.poll() {
                let run = &mut w.runs[i];
                match &run.load.value {
                    Some(Ok(out)) => {
                        run.done = true;
                        run.output = out.clone();
                        actions.push(Action::Toast(format!("{}: done", step.title), false));
                        *releases = Loadable::default();
                    }
                    Some(Err(e)) => {
                        actions.push(Action::Toast(format!("{} failed: {}", step.title, first_line(e)), true))
                    }
                    None => {}
                }
            }
            let waiting_on_earlier = w.runs[..i].iter().any(|r| !r.done && !r.skipped);
            let blockers = step.retires.as_deref().map(|rev| mesh.in_use(rev)).unwrap_or_default();
            let run = &mut w.runs[i];
            super::card(ui, p, |ui| {
                step_card(
                    ui,
                    i,
                    step,
                    run,
                    mesh,
                    &w.cfg,
                    waiting_on_earlier,
                    busy,
                    &blockers,
                    p,
                    &mut run_index,
                );
            });
            ui.add_space(space::S);
        }
        if w.runs.iter().all(|r| r.done || r.skipped) {
            ui.label(RichText::new("All steps are finished.").color(p.ok).strong());
        }
    });

    if let Some(i) = run_index {
        let step = planned_steps[i].clone();
        w.runs[i].confirming = false;
        let (h, ic, cn, version) = (helm.clone(), istioctl.clone(), conn.clone(), w.cfg.version.clone());
        // A move of a tag or a restart is checked against what the cluster says afterwards.
        if matches!(step.action, StepAction::Verify { .. }) {
            w.runs[i].done = true;
        } else {
            w.runs[i].load.start(&ctx, execute(step.action, version, h, ic, cn));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn step_card(
    ui: &mut egui::Ui,
    index: usize,
    step: &Step,
    run: &mut StepRun,
    mesh: &Mesh,
    cfg: &Config,
    waiting_on_earlier: bool,
    busy: bool,
    blockers: &[String],
    p: &Palette,
    run_index: &mut Option<usize>,
) {
    let failed = matches!(run.load.value, Some(Err(_))) && !run.done && !run.load.loading();
    ui.horizontal(|ui| {
        ui.label(RichText::new(format!("{}.", index + 1)).color(p.muted));
        ui.label(RichText::new(&step.title).strong());
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if super::small_button(ui, "Copy", p)
                .on_hover_text("Copy the command")
                .clicked()
            {
                ui.ctx().copy_text(step.action.full_command());
            }
            if run.done {
                super::pill(ui, "Done", p.ok, p);
            } else if run.skipped {
                super::pill(ui, "Skipped", p.muted, p);
            } else if run.load.loading() {
                super::pill(ui, "Running…", p.pending, p);
            } else if failed {
                super::pill(ui, "Failed", p.error, p);
            } else if waiting_on_earlier {
                super::pill(ui, "Waiting", p.muted, p);
            }
        });
    });
    ui.add(egui::Label::new(RichText::new(&step.why).color(p.muted).size(12.0)).wrap());
    ui.add_space(space::XS);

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
    for reason in blockers {
        ui.label(
            RichText::new(format!("Still in use: {reason}"))
                .color(p.warning)
                .size(12.0),
        );
    }

    if run.done || run.skipped || run.load.loading() {
        return;
    }
    ui.add_space(space::XS);
    ui.horizontal(|ui| {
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
            return;
        }
        let label = if verify {
            "Mark as checked"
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
        if !waiting_on_earlier && !busy && super::small_button(ui, "Skip", p).clicked() {
            run.skipped = true;
        }
    });
}

/// The Istio chart repository, added when the cluster's machine doesn't have it yet.
async fn ensure_repo(helm: &Helm, refresh: bool) -> Result<()> {
    let repos = helm.clone().repos().await?;
    if !repos.iter().any(|r| r.name == REPO_NAME) {
        helm.clone().add_repo(REPO_NAME.into(), REPO_URL.into()).await?;
    } else if refresh {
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
async fn execute(
    action: StepAction,
    target_version: String,
    helm: Helm,
    istioctl: Istioctl,
    conn: Arc<Connection>,
) -> Result<String> {
    match action {
        StepAction::Cli(Tool::Helm, args) => helm.exec(args).await,
        StepAction::Cli(Tool::Istioctl, args) => istioctl.run_for(&target_version, &args).await,
        StepAction::IstioctlApply { verb, args, overlay } => {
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
        StepAction::HelmUpgrade {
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
        StepAction::HelmInstall {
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
        StepAction::HelmTag { tag, revision, version } => {
            ensure_repo(&helm, false).await?;
            let yaml = helm
                .template(
                    SYSTEM_NAMESPACE.into(),
                    "istiod".into(),
                    format!("{REPO_NAME}/istiod"),
                    version,
                    "templates/revision-tags-mwc.yaml".into(),
                    vec![format!("revisionTags={{{tag}}}"), format!("revision={revision}")],
                )
                .await?;
            Ok(ops::apply_yaml(conn, yaml, SYSTEM_NAMESPACE.into()).await?.join("\n"))
        }
        StepAction::Relabel { namespaces, target } => {
            let mut lines = Vec::new();
            for ns in namespaces {
                ops::relabel_namespace(conn.clone(), ns.clone(), target.clone()).await?;
                lines.push(format!("namespace/{ns} labeled {}={target}", istio::REVISION_LABEL));
            }
            Ok(lines.join("\n"))
        }
        StepAction::Restart { namespaces } => {
            let mut lines = Vec::new();
            for ns in namespaces {
                let n = ops::restart_namespace(conn.clone(), ns.clone()).await?;
                lines.push(format!("{ns}: restarted {n} workload{}", if n == 1 { "" } else { "s" }));
            }
            Ok(lines.join("\n"))
        }
        StepAction::Verify { .. } => Ok(String::new()),
    }
}

/// Which proxies run which version now: the total, and the namespaces that still run something
/// other than the version being moved to.
fn verify_summary(ui: &mut egui::Ui, namespaces: &[String], mesh: &Mesh, cfg: &Config, p: &Palette) {
    let upgrading = matches!(cfg.mode, Mode::InPlace | Mode::Canary) && !cfg.version.is_empty();
    let mut total: std::collections::BTreeMap<String, usize> = Default::default();
    let mut stale = Vec::new();
    for ns in namespaces {
        let versions = mesh.proxy_versions(ns);
        for (version, n) in &versions {
            *total.entry(version.clone()).or_insert(0) += n;
        }
        if upgrading && versions.keys().any(|v| *v != cfg.version) {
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
    ui.label(RichText::new(format!("Proxies now: {text}")).strong());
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
