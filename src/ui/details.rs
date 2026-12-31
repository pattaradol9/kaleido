//! The details drawer that slides over the page from the right when an object is selected.

use super::{margin, margin_xy};
use std::collections::BTreeSet;
use std::sync::Arc;

use base64::Engine;
use eframe::egui::{self, Align, Color32, Layout, Margin, RichText, Stroke};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::LabelSelector;
use kube::api::DynamicObject;
use kube::core::Selector;
use serde_json::Value;

use super::{chips, kv, space};
use crate::app::{Action, ClusterView, ObjRef, Op};
use crate::k8s::columns;
use crate::k8s::conn::Connection;
use crate::k8s::logs::LogTarget;
use crate::k8s::portforward::{Forward, Target};
use crate::k8s::refs::{self, Reference};
use crate::k8s::store::StoreVersion;
use crate::k8s::util::{self, Health, arr_at, str_at, varr, vi64, vstr};
use crate::settings::Settings;
use crate::theme::Palette;
use crate::theme::Weight as _;

#[derive(Default, PartialEq, Clone, Copy)]
pub enum Tab {
    #[default]
    Overview,
    /// The form for workloads; see [`super::configure`].
    Configure,
    /// The health probes of a workload's containers, with the AI advisor; see [`super::probes`].
    Probes,
    /// The config maps a workload's pods read; shown only when there are some.
    ConfigMaps,
    /// The secrets a workload's pods read; shown only when there are some.
    Secrets,
    Yaml,
}

#[derive(Default)]
pub struct DetailsView {
    pub tab: Tab,
    /// Secret keys whose decoded value is shown.
    pub revealed: BTreeSet<String>,
    /// Every annotation is listed, not only the first few.
    pub all_annotations: bool,
    pub configure: Option<super::configure::Editor>,
    pub probes: super::probes::State,
}

/// The drawer is never narrower than this.
const MIN_WIDTH: f32 = 440.0;
/// How much of the page stays visible beside the widest drawer.
const PAGE_PEEK: f32 = 160.0;
/// Annotations shown before "Show all".
const ANNOTATIONS_SHOWN: usize = 3;

/// Left and right padding shared by the header, the tabs and the body, so their edges line up. It is
/// the app's [`super::pad::PANEL`], the same padding a dialog and a side panel use.
const PAD: f32 = super::pad::PANEL;

/// A block's title: a small uppercase caption above the card that follows it.
fn section(ui: &mut egui::Ui, title: &str, p: &Palette) {
    ui.add_space(space::XL);
    super::caption(ui, title, p);
    ui.add_space(space::S);
}

/// A section whose cards fold away. It keeps the same caption and leading gap as [`section`], and
/// names what it holds beside the caption, so a folded section still says what is inside it. The
/// chevron and the caption are one click target; `open` is only the starting state.
fn fold_section(
    ui: &mut egui::Ui,
    id: impl std::hash::Hash + std::fmt::Debug,
    title: &str,
    beside: &str,
    open: bool,
    p: &Palette,
    add: impl FnOnce(&mut egui::Ui),
) {
    let id = ui.scope_id().with(("fold-section", id));
    let mut is_open = ui.data(|d| d.get_temp::<bool>(id)).unwrap_or(open);
    ui.add_space(space::XL);
    let toggled = ui
        .horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = space::XS;
            let chevron = if is_open {
                super::Icon::ChevronDown
            } else {
                super::Icon::ChevronRight
            };
            super::glyph::show(ui, chevron, super::glyph::SIZE_S, p.muted);
            let shown = title.to_uppercase();
            let caption = ui
                .add(
                    egui::Label::new(
                        RichText::new(&shown)
                            .size(super::text::XS)
                            .semibold()
                            .extra_letter_spacing(super::text::CAPTION_SPACING)
                            .color(p.muted),
                    )
                    .sense(egui::Sense::click()),
                )
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            // Announced as a button that is on or off, not as a plain label, so a reader can tell
            // the section folds.
            caption.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, is_open, &shown));
            let mut clicked = caption.clicked();
            if !beside.is_empty() {
                clicked |= ui
                    .add(
                        egui::Label::new(RichText::new(beside).size(super::text::S).color(p.muted))
                            .truncate()
                            .sense(egui::Sense::click()),
                    )
                    .on_hover_text(beside)
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .clicked();
            }
            clicked
        })
        .inner;
    if toggled {
        is_open = !is_open;
        ui.data_mut(|d| d.insert_temp(id, is_open));
    }
    if is_open {
        ui.add_space(space::S);
        add(ui);
    }
}

/// The drawer's area id. Its layer is rounded at the window corners with the rest of the page.
pub fn area_id() -> egui::Id {
    egui::Id::unique("details-drawer")
}

/// The drawer floats over `area` (the page, below the top bar, down to the dock's top edge or
/// beyond), so opening it never squeezes the list. Its left edge drags to resize; the width is
/// remembered. Opening the logs or the YAML editor from here closes the drawer, so the dock is not
/// left sharing the screen with it.
#[allow(clippy::too_many_arguments)]
pub fn drawer(
    ctx: &egui::Context,
    area: egui::Rect,
    view: &mut ClusterView,
    conn: &Arc<Connection>,
    settings: &Settings,
    p: &Palette,
    forwards: &[Forward],
    actions: &mut Vec<Action>,
) {
    let Some(target) = view.details.clone() else { return };
    let obj = conn
        .store(&target.key)
        .and_then(|s| s.get(&target.namespace, &target.name));

    let before = actions.len();
    shell(ctx, area, area_id(), p, |ui| {
        contents(ui, view, conn, &target, obj, settings, p, forwards, actions);
    });
    // The logs or YAML open in the dock, so the drawer gives way to it.
    let opens_dock = actions[before..].iter().any(|a| {
        matches!(
            a,
            Action::OpenLogs { .. } | Action::OpenWorkloadLogs { .. } | Action::Edit(_)
        )
    });
    if opens_dock {
        actions.push(Action::CloseDetails);
    }
}

/// Where a page leaves room for a drawer; set by the cluster page each frame.
pub fn page_area_id() -> egui::Id {
    egui::Id::unique("page-area")
}

/// The floating, resizable drawer frame shared by resource details and the Helm panels.
pub fn shell(ctx: &egui::Context, area: egui::Rect, id: egui::Id, p: &Palette, add: impl FnOnce(&mut egui::Ui)) {
    let width_id = id.with("width");
    let max = (area.width() - PAGE_PEEK).max(MIN_WIDTH);
    let width = ctx
        .data_mut(|d| d.get_persisted::<f32>(width_id))
        .unwrap_or((area.width() * 0.5).clamp(480.0, 720.0))
        .clamp(MIN_WIDTH, max);
    let slide = slide_in(ctx, id);
    // Slides in from the window's right edge: the panel and its shadow start entirely off screen.
    let offset = (1.0 - slide) * (width + SHADOW_REACH);
    let rect = egui::Rect::from_min_max(egui::pos2(area.right() - width, area.top()), area.max)
        .translate(egui::vec2(offset, 0.0));

    egui::Area::new(id)
        .order(egui::Order::Middle)
        .fixed_pos(rect.min)
        .constrain(false)
        .show(ctx, |ui| {
            let painter = ui.painter();
            let shadow = egui::Shadow {
                offset: [-4, 0],
                blur: 24,
                spread: 0,
                color: Color32::from_black_alpha(if ui.visuals().dark_mode { 110 } else { 40 }),
            };
            // The shadow falls only to the left, over the page. Cast by a taller rect and clipped to
            // the drawer's height, it stays even down the whole edge and doesn't darken the top bar
            // above the drawer or the status bar below it.
            let cast = rect.expand2(egui::vec2(0.0, SHADOW_REACH));
            let left_only = egui::Rect::from_x_y_ranges((rect.left() - SHADOW_REACH)..=rect.right(), rect.y_range());
            painter.with_clip_rect(left_only).add(shadow.as_shape(cast, 0));
            painter.rect_filled(rect, 0, p.panel);

            let handle = egui::Rect::from_x_y_ranges((rect.left() - 4.0)..=(rect.left() + 4.0), rect.y_range());
            let resize = ui.interact(handle, id.with("resize"), egui::Sense::drag());
            if resize.dragged() {
                let width = (width - resize.drag_delta().x).clamp(MIN_WIDTH, max);
                ctx.data_mut(|d| d.insert_persisted(width_id, width));
            }
            let active = resize.hovered() || resize.dragged();
            if active {
                ctx.set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
            }
            painter.vline(
                rect.left() + 0.5,
                rect.y_range(),
                if active {
                    Stroke::new(2.0, p.accent)
                } else {
                    Stroke::new(1.0, p.border)
                },
            );

            ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
                ui.set_clip_rect(rect);
                add(ui);
            });
        });
    remember_for_close(ctx, id, width, slide >= 1.0);
}

/// What the closing slide replays: the drawer's last painted shapes, since its contents can no
/// longer be built once the selection is gone.
#[derive(Clone)]
struct Snapshot {
    shapes: Vec<egui::epaint::ClippedShape>,
    width: f32,
    frame: u64,
}

fn drawers_id() -> egui::Id {
    egui::Id::unique("details-drawer-ids")
}

/// Called after a drawer was drawn this frame: reset its closing slide and, once it has slid in
/// fully, keep a copy of what it painted.
fn remember_for_close(ctx: &egui::Context, id: egui::Id, width: f32, settled: bool) {
    ctx.data_mut(|d| d.insert_temp(id.with("ghosting"), false));
    let out = id.with("out");
    ctx.animate_bool_with_time_and_easing(out, false, 0.0, egui::emath::easing::cubic_in_out);
    let mut ids: Vec<egui::Id> = ctx.data(|d| d.get_temp(drawers_id())).unwrap_or_default();
    if !ids.contains(&id) {
        ids.push(id);
        ctx.data_mut(|d| d.insert_temp(drawers_id(), ids));
    }
    let frame = ctx.cumulative_frame_nr();
    if !settled {
        // Mid-slide shapes are offset; keep the previous copy but mark it as current.
        ctx.data_mut(|d| {
            if let Some(mut snap) = d.get_temp::<Snapshot>(id.with("snap")) {
                snap.frame = frame;
                d.insert_temp(id.with("snap"), snap);
            }
        });
        return;
    }
    let layer = egui::LayerId::new(egui::Order::Middle, id);
    let shapes = ctx.graphics(|g| g.get(layer).map(|list| list.all_entries().cloned().collect::<Vec<_>>()));
    if let Some(shapes) = shapes {
        ctx.data_mut(|d| d.insert_temp(id.with("snap"), Snapshot { shapes, width, frame }));
    }
}

/// Slides out any drawer that was drawn last frame and is gone this one, by replaying its last
/// painted shapes. Call it every frame after the drawers.
pub fn closing_slides(ctx: &egui::Context) {
    let frame = ctx.cumulative_frame_nr();
    let ids: Vec<egui::Id> = ctx.data(|d| d.get_temp(drawers_id())).unwrap_or_default();
    for id in ids {
        let snap_id = id.with("snap");
        let Some(snap) = ctx.data(|d| d.get_temp::<Snapshot>(snap_id)) else {
            continue;
        };
        if snap.frame == frame {
            continue; // drawn this frame
        }
        let ghosting_id = id.with("ghosting");
        let ghosting = ctx.data(|d| d.get_temp::<bool>(ghosting_id)).unwrap_or(false);
        if !ghosting {
            if frame.saturating_sub(snap.frame) > 1 {
                // Gone for a while (another cluster or page): nothing to slide out.
                ctx.data_mut(|d| d.remove::<Snapshot>(snap_id));
                continue;
            }
            ctx.data_mut(|d| d.insert_temp(ghosting_id, true));
        }
        let t =
            ctx.animate_bool_with_time_and_easing(id.with("out"), true, SLIDE_SECS, egui::emath::easing::cubic_in_out);
        if t >= 1.0 {
            ctx.data_mut(|d| {
                d.remove::<Snapshot>(snap_id);
                d.insert_temp(ghosting_id, false);
            });
            continue;
        }
        let delta = egui::vec2(t * (snap.width + SHADOW_REACH), 0.0);
        let layer = egui::LayerId::new(egui::Order::Middle, id);
        ctx.graphics_mut(|g| {
            let list = g.entry(layer);
            for clipped in &snap.shapes {
                let mut shape = clipped.shape.clone();
                shape.translate(delta);
                list.add(clipped.clip_rect.translate(delta), shape);
            }
        });
    }
}

/// How far the drawer's shadow reaches to its left.
const SHADOW_REACH: f32 = 32.0;

/// How long a drawer takes to slide in.
const SLIDE_SECS: f32 = 0.24;

/// How far a drawer has slid in, from 0 (off screen) to 1 (in place). The slide starts the frame
/// after the drawer was not drawn, and does not replay while it stays open.
fn slide_in(ctx: &egui::Context, id: egui::Id) -> f32 {
    let seen = id.with("last-frame");
    let frame = ctx.cumulative_frame_nr();
    let was_open = ctx
        .data(|d| d.get_temp::<u64>(seen))
        .is_some_and(|last| frame.saturating_sub(last) <= 1);
    ctx.data_mut(|d| d.insert_temp(seen, frame));
    let anim = id.with("slide");
    if !was_open {
        // Start again from the closed position.
        ctx.animate_bool_with_time_and_easing(anim, false, 0.0, egui::emath::easing::cubic_in_out);
    }
    ctx.animate_bool_with_time_and_easing(anim, true, SLIDE_SECS, egui::emath::easing::cubic_in_out)
}

#[allow(clippy::too_many_arguments)]
fn contents(
    ui: &mut egui::Ui,
    view: &mut ClusterView,
    conn: &Arc<Connection>,
    target: &ObjRef,
    obj: Option<Arc<DynamicObject>>,
    settings: &Settings,
    p: &Palette,
    forwards: &[Forward],
    actions: &mut Vec<Action>,
) {
    let configurable = super::configure::supports(conn, &target.key);
    let probeable = configurable && super::probes::supports(&target.key);
    let refs = obj.as_deref().map(refs::references).unwrap_or_default();
    let tab = view.details_view.tab;
    if (!configurable && tab == Tab::Configure)
        || (!probeable && tab == Tab::Probes)
        || (refs.config_maps.is_empty() && tab == Tab::ConfigMaps)
        || (refs.secrets.is_empty() && tab == Tab::Secrets)
    {
        view.details_view.tab = Tab::Overview;
    }
    header(
        ui,
        conn,
        target,
        obj.as_deref(),
        configurable,
        &mut view.details_view.tab,
        p,
        forwards,
        actions,
    );
    let Some(obj) = obj else {
        ui.add_space(space::XXL);
        super::empty(
            ui,
            "Object not found",
            "It may have been deleted, or the list is still loading.",
            p,
        );
        return;
    };

    ui.horizontal_wrapped(|ui| {
        ui.add_space(PAD - space::S);
        ui.spacing_mut().item_spacing.x = 0.0;
        let mut tabs: Vec<(Tab, &str)> = vec![(Tab::Overview, "Overview")];
        if configurable {
            tabs.push((Tab::Configure, "Configure"));
        }
        if probeable {
            tabs.push((Tab::Probes, "Probes"));
        }
        let config_maps = format!("ConfigMaps ({})", refs.config_maps.len());
        let secrets = format!("Secrets ({})", refs.secrets.len());
        if !refs.config_maps.is_empty() {
            tabs.push((Tab::ConfigMaps, &config_maps));
        }
        if !refs.secrets.is_empty() {
            tabs.push((Tab::Secrets, &secrets));
        }
        tabs.push((Tab::Yaml, "YAML"));
        for (tab, label) in tabs {
            if super::tab(ui, label, view.details_view.tab == tab, p).clicked() {
                view.details_view.tab = tab;
            }
        }
    });
    let line = ui.available_rect_before_wrap();
    ui.painter()
        .hline(line.x_range(), line.top(), Stroke::new(1.0, p.border));

    if view.details_view.tab == Tab::Configure {
        let editor = view
            .details_view
            .configure
            .get_or_insert_with(|| super::configure::Editor::new(&target.key, &obj));
        super::configure::show(ui, editor, target, &obj, p, actions);
        return;
    }
    if view.details_view.tab == Tab::Probes {
        let selector = util::get(&obj, "/spec/selector/matchLabels");
        let pods = selector
            .map(|selector| matching_pods(ui, conn, &obj, selector))
            .unwrap_or_default();
        super::probes::show(
            ui,
            &mut view.details_view.probes,
            conn,
            target,
            &obj,
            &pods,
            settings,
            p,
            actions,
        );
        return;
    }

    // Content follows the drawer's width; only the YAML editor may scroll sideways. Each object gets
    // its own scroll state, so a drawer opens at the top rather than where the last object was left.
    let width = ui.available_width();
    let area = if view.details_view.tab == Tab::Yaml {
        egui::ScrollArea::both()
    } else {
        egui::ScrollArea::vertical()
    }
    .id_salt((&target.key, &target.namespace, &target.name));
    // The drawer's own edge is the window's, so its bar sits the standard gap in from there.
    let fill = ui.available_height();
    super::scroll_within(ui, 0.0, area, |area, ui| {
        area.show(ui, |ui| {
            ui.set_max_width(width);
            // Clip sideways only: the content's own height is the scrolled length, not the viewport's.
            let clip = ui.clip_rect();
            let max = ui.max_rect();
            ui.set_clip_rect(egui::Rect::from_min_max(
                egui::pos2(clip.left().max(max.left()), clip.top()),
                egui::pos2(clip.right().min(max.right()), clip.bottom()),
            ));
            egui::Frame::new()
                .inner_margin(Margin {
                    left: PAD as i8,
                    right: PAD as i8,
                    top: space::S as i8,
                    bottom: PAD as i8,
                })
                .show(ui, |ui| match view.details_view.tab {
                    Tab::Overview => {
                        // Pods, HPAs and workloads open on a summary of their state; metadata comes after.
                        let summary_first =
                            matches!(target.key.as_str(), "Pod" | "HorizontalPodAutoscaler.autoscaling")
                                || is_workload(&target.key);
                        if !summary_first {
                            metadata(ui, view, conn, &obj, p, actions);
                        }
                        specifics(ui, view, conn, target, &obj, p, forwards, actions);
                        if summary_first {
                            metadata(ui, view, conn, &obj, p, actions);
                        }
                        events(ui, conn, &target.key, &obj, p);
                    }
                    Tab::Configure | Tab::Probes => {}
                    Tab::ConfigMaps => used_config_maps(ui, conn, &obj, &refs.config_maps, p, actions),
                    Tab::Secrets => used_secrets(ui, view, conn, &obj, &refs.secrets, p, actions),
                    Tab::Yaml => {
                        let yaml = yaml_text(ui, conn, &target.key, &obj);
                        super::yaml::view_with_height(ui, &yaml, (fill - space::S - PAD).max(0.0), p);
                    }
                });
        })
    });
}

fn is_workload(key: &str) -> bool {
    matches!(
        key,
        "Deployment.apps"
            | "StatefulSet.apps"
            | "DaemonSet.apps"
            | "ReplicaSet.apps"
            | "ReplicationController"
            | "Job.batch"
    )
}

/// The combined logs a workload's drawer offers, for the kinds that have them.
fn workload_logs(key: &str, obj: &DynamicObject) -> Option<LogTarget> {
    let (name, uid) = (obj.metadata.name.clone()?, obj.metadata.uid.clone()?);
    // One that cannot be written as a query is left out: the logs then list the whole namespace.
    let selector = util::get(obj, "/spec/selector")
        .and_then(|value| serde_json::from_value::<LabelSelector>(value.clone()).ok())
        .and_then(|selector| Selector::try_from(selector).ok())
        .map(|selector| selector.to_string())
        .unwrap_or_default();
    match key {
        "Deployment.apps" => Some(LogTarget::Deployment { name, uid, selector }),
        "StatefulSet.apps" => Some(LogTarget::StatefulSet { name, uid, selector }),
        _ => None,
    }
}

/// Drawer header with object identity, status, and actions.
#[allow(clippy::too_many_arguments)]
fn header(
    ui: &mut egui::Ui,
    conn: &Arc<Connection>,
    target: &ObjRef,
    obj: Option<&DynamicObject>,
    configurable: bool,
    tab: &mut Tab,
    p: &Palette,
    forwards: &[Forward],
    actions: &mut Vec<Action>,
) {
    egui::Frame::new()
        .inner_margin(Margin {
            left: PAD as i8,
            right: (PAD - space::XS) as i8,
            top: PAD as i8,
            bottom: space::M as i8,
        })
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                let kind = target.key.split('.').next().unwrap_or("");
                super::pill(ui, kind, p.accent, p);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if super::icon_button(ui, super::Icon::Close, "Close (Esc)", p).clicked() {
                        actions.push(Action::CloseDetails);
                    }
                    if obj.is_some() && super::icon_button(ui, super::Icon::Sparkle, "Ask AI", p).clicked() {
                        actions.push(Action::AskAiAbout(target.clone()));
                    }
                });
            });
            // The kind badge is a caption above the name, so it keeps the same small gap a section
            // caption has to its content, and the name keeps air below it before the meta line.
            ui.add_space(space::S);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = space::XXS;
                let room = (ui.available_width() - 34.0).max(60.0);
                ui.scope(|ui| {
                    ui.set_max_width(room);
                    ui.add(egui::Label::new(RichText::new(&target.name).size(super::text::XXL).semibold()).truncate())
                        .on_hover_text(&target.name);
                });
                if super::icon_button(ui, super::Icon::Copy, "Copy name", p).clicked() {
                    super::copy(ui.ctx(), target.name.clone(), &target.name);
                }
            });
            let Some(obj) = obj else { return };
            ui.add_space(space::XS);
            ui.horizontal_wrapped(|ui| {
                let mut meta = Vec::new();
                if !target.namespace.is_empty() {
                    meta.push(target.namespace.clone());
                }
                meta.push(format!("created {} ago", util::age(obj)));
                ui.label(RichText::new(meta.join("   ·   ")).color(p.muted).size(super::text::S));
                let status = match target.key.as_str() {
                    "Pod" => Some(util::pod_status(obj)),
                    "Node" => Some(columns::node_status(obj)),
                    _ => None,
                };
                if let Some(status) = status {
                    ui.add_space(space::S);
                    super::pill(ui, &status, p.health(util::status_health(&status)), p);
                }
            });
            ui.add_space(space::M);
            // Object operations from the row menu. Those that need a choice open a drop-down.
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = space::XS;
                if let Some(logs) = workload_logs(&target.key, obj)
                    && super::icon_button(ui, super::Icon::Lines, "Logs", p).clicked()
                {
                    actions.push(Action::OpenWorkloadLogs {
                        namespace: target.namespace.clone(),
                        target: logs,
                    });
                }
                if target.key == "Pod"
                    && let Some(deploy) = pod_deployment(conn, obj)
                    && super::icon_button(ui, super::Icon::Layers, &format!("Open Deployment {deploy}"), p).clicked()
                {
                    actions.push(Action::Select(ObjRef::new(
                        "Deployment.apps",
                        &target.namespace,
                        &deploy,
                    )));
                }
                if target.key == "Service" {
                    service_forward(ui, conn, target, obj, forwards, p, actions);
                }
                for action in super::list::object_actions(conn, &target.key, obj) {
                    // Ask AI lives beside Close, and Services have dedicated forwarding controls.
                    if action.id == "ask-ai" || (target.key == "Service" && action.id == "forward") {
                        continue;
                    }
                    if action.danger {
                        ui.add_space(space::S);
                    }
                    // Workloads and config objects edit in the Configure form, next to the YAML editor.
                    if action.id == "edit-yaml"
                        && configurable
                        && super::icon_button(
                            ui,
                            super::Icon::Sliders,
                            &format!("Edit: {}", super::configure::edit_hint(&target.key)),
                            p,
                        )
                        .clicked()
                    {
                        *tab = Tab::Configure;
                    }
                    action.show_as_icon(ui, p, actions);
                }
            });
        });
}

/// The Service's forwarding in the header's buttons: one button for one port, a menu for several,
/// and the local address with a Pause button while a forward runs.
fn service_forward(
    ui: &mut egui::Ui,
    conn: &Connection,
    target: &ObjRef,
    obj: &DynamicObject,
    forwards: &[Forward],
    p: &Palette,
    actions: &mut Vec<Action>,
) {
    let ports: Vec<(u16, String)> = arr_at(obj, "/spec/ports")
        .iter()
        .filter_map(|port| {
            let n = vi64(port, "/port")? as u16;
            let name = vstr(port, "/name");
            Some((
                n,
                if name.is_empty() {
                    n.to_string()
                } else {
                    format!("{n}  ·  {name}")
                },
            ))
        })
        .collect();
    let running: Vec<(usize, &Forward)> = forwards
        .iter()
        .enumerate()
        .filter(|(_, f)| {
            f.cluster_id == conn.entry.id
                && f.target == Target::Service
                && f.namespace == target.namespace
                && f.name == target.name
        })
        .collect();
    for (_, f) in &running {
        let url = f.url();
        if ui
            .add(
                super::Button::new(format!("Open :{}", f.local_port), p)
                    .icon(super::Icon::Network)
                    .primary(),
            )
            .on_hover_text(format!("{url}  →  port {}", f.remote_port))
            .clicked()
        {
            actions.push(Action::OpenUrl(url));
        }
        if super::tool_button(ui, "Pause", p)
            .on_hover_text("Pause forwarding; resume it from Port Forwarding")
            .clicked()
        {
            actions.push(Action::PauseForward(f.cluster_id.clone(), f.local_port));
        }
    }
    let free: Vec<&(u16, String)> = ports
        .iter()
        .filter(|(n, _)| !running.iter().any(|(_, f)| f.remote_port == *n))
        .collect();
    let dialog = |n: u16| Action::ForwardDialog {
        target: Target::Service,
        namespace: target.namespace.clone(),
        name: target.name.clone(),
        port: n,
    };
    match free.as_slice() {
        [] => {}
        [(n, _)] => {
            if ui
                .add(super::Button::new("Forward", p).icon(super::Icon::Network))
                .on_hover_text(format!("Forward port {n} to this computer"))
                .clicked()
            {
                actions.push(dialog(*n));
            }
        }
        many => {
            super::menu_button(ui, "Forward", p, |ui| {
                for (n, label) in many {
                    if ui.button(label).clicked() {
                        actions.push(dialog(*n));
                        ui.close();
                    }
                }
            });
        }
    }
}

/// Maps an owner reference kind to its kind key, for clickable "Controlled By" links.
fn owner_key(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "ReplicaSet" => "ReplicaSet.apps",
        "Deployment" => "Deployment.apps",
        "StatefulSet" => "StatefulSet.apps",
        "DaemonSet" => "DaemonSet.apps",
        "Job" => "Job.batch",
        "CronJob" => "CronJob.batch",
        "ReplicationController" => "ReplicationController",
        "Node" => "Node",
        _ => return None,
    })
}

/// The Deployment that owns a pod, either directly or through its ReplicaSet.
fn pod_deployment(conn: &Connection, obj: &DynamicObject) -> Option<String> {
    conn.resource("Deployment.apps")?;
    let ns = util::namespace(obj);
    let rs_store = conn.store("ReplicaSet.apps");
    let deploy_store = conn.store("Deployment.apps");
    resolve_pod_deployment(
        obj,
        |name| rs_store.as_ref().and_then(|s| s.get(ns, name)),
        |name| deploy_store.as_ref().and_then(|s| s.get(ns, name)).is_some(),
    )
}

fn resolve_pod_deployment(
    obj: &DynamicObject,
    rs_lookup: impl FnOnce(&str) -> Option<Arc<DynamicObject>>,
    deploy_exists: impl FnOnce(&str) -> bool,
) -> Option<String> {
    let (kind, owner) = util::controlled_by(obj)?;
    if kind == "Deployment" {
        return Some(owner);
    }
    if kind != "ReplicaSet" {
        return None;
    }
    if let Some(rs) = rs_lookup(&owner) {
        return util::controlled_by(&rs).and_then(|(k, name)| (k == "Deployment").then_some(name));
    }
    // Without the ReplicaSet loaded yet, match `<deployment>-<hash>` only if that Deployment exists.
    let (base, _) = owner.rsplit_once('-')?;
    deploy_exists(base).then(|| base.to_string())
}

fn link(ui: &mut egui::Ui, text: &str, p: &Palette) -> bool {
    ui.add(egui::Label::new(RichText::new(text).color(p.accent)).sense(egui::Sense::click()))
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
}

/// One figure in a [`stats`] strip: a small caption over a value, optionally a link.
struct Stat {
    label: &'static str,
    value: String,
    color: Option<Color32>,
    link: Option<Action>,
}

impl Stat {
    fn new(label: &'static str, value: impl Into<String>) -> Self {
        Self {
            label,
            value: value.into(),
            color: None,
            link: None,
        }
    }

    /// The value as drawn: an en dash where the object does not set one.
    fn value_or_dash(&self) -> &str {
        if self.value.is_empty() { "–" } else { &self.value }
    }

    fn color(mut self, color: Color32) -> Self {
        self.color = Some(color);
        self
    }

    fn link(mut self, action: Action) -> Self {
        self.link = Some(action);
        self
    }
}

/// A drawer's summary: the figures the eye should land on in one row, then the quieter facts
/// beneath a hairline. Only the few numbers worth reading at a glance take the large size; the rest
/// line up in two columns, where a long node name or account shortens instead of crowding a grid.
fn summary_card(ui: &mut egui::Ui, figures: Vec<Stat>, facts: Vec<Stat>, p: &Palette, actions: &mut Vec<Action>) {
    ui.add_space(space::M);
    egui::Frame::new()
        .fill(p.tint(p.text, p.panel, 0.03))
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(super::radius::L)
        .inner_margin(super::margin(space::L))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            figures_row(ui, &figures, p, actions);
            if !facts.is_empty() {
                ui.add_space(space::M);
                let r = ui.available_rect_before_wrap();
                ui.painter()
                    .hline(r.x_range(), r.top(), Stroke::new(1.0, p.border.gamma_multiply(0.7)));
                ui.add_space(space::M);
                facts_grid(ui, &facts, p, actions);
            }
        });
}

/// The figures across the top of a [`summary_card`]: equal cells, up to four to a row.
fn figures_row(ui: &mut egui::Ui, items: &[Stat], p: &Palette, actions: &mut Vec<Action>) {
    let columns = items.len().clamp(1, 4);
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(space::L, space::M);
        for row in items.chunks(columns) {
            let cell = (ui.available_width() - space::L * (row.len() - 1) as f32) / row.len() as f32;
            ui.horizontal_top(|ui| {
                for stat in row {
                    ui.allocate_ui_with_layout(egui::vec2(cell, 0.0), Layout::top_down(Align::Min), |ui| {
                        ui.set_width(cell);
                        ui.spacing_mut().item_spacing.y = space::XS;
                        super::caption(ui, stat.label, p);
                        stat_value(
                            ui,
                            stat,
                            RichText::new(stat.value_or_dash()).size(super::text::DISPLAY).medium(),
                            false,
                            p,
                            actions,
                        );
                    });
                }
            });
        }
    });
}

/// The quiet half of a [`summary_card`]: captions over values in one or two columns.
fn facts_grid(ui: &mut egui::Ui, items: &[Stat], p: &Palette, actions: &mut Vec<Action>) {
    let columns = if items.len() > 2 { 2 } else { 1 };
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(space::M, space::M);
        for row in items.chunks(columns) {
            let cell = (ui.available_width() - space::M * (row.len() - 1) as f32) / row.len() as f32;
            ui.horizontal_top(|ui| {
                for stat in row {
                    ui.allocate_ui_with_layout(egui::vec2(cell, 0.0), Layout::top_down(Align::Min), |ui| {
                        ui.set_width(cell);
                        ui.spacing_mut().item_spacing.y = space::XS;
                        super::caption(ui, stat.label, p);
                        stat_value(
                            ui,
                            stat,
                            RichText::new(stat.value_or_dash()).size(super::text::M),
                            true,
                            p,
                            actions,
                        );
                    });
                }
            });
        }
    });
}

/// Draws one figure's value in its own colour, as a link when it opens another object, and shortens
/// a long one rather than letting it widen the card. Hovering always shows the whole value.
fn stat_value(ui: &mut egui::Ui, stat: &Stat, text: RichText, truncate: bool, p: &Palette, actions: &mut Vec<Action>) {
    let color = match (&stat.link, stat.color) {
        (Some(_), _) => p.accent,
        (None, Some(c)) => c,
        (None, None) => p.text,
    };
    let mut label = egui::Label::new(text.color(color));
    if truncate {
        label = label.truncate();
    }
    let linked = stat.link.is_some();
    if linked {
        label = label.sense(egui::Sense::click());
    }
    let response = ui.add(label).on_hover_text(&stat.value);
    let response = if linked {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    };
    if response.clicked()
        && let Some(action) = &stat.link
    {
        actions.push(action.clone());
    }
}

fn metadata(
    ui: &mut egui::Ui,
    view: &mut ClusterView,
    conn: &Connection,
    obj: &DynamicObject,
    p: &Palette,
    actions: &mut Vec<Action>,
) {
    let meta = &obj.metadata;
    section(ui, "Metadata", p);
    super::card_rows(ui, p, |ui| {
        if let Some(created) = &meta.creation_timestamp {
            kv(ui, "Created", format!("{} ago ({})", util::age(obj), created.0), p);
        }
        if !util::namespace(obj).is_empty() {
            super::kv_row(ui, "Namespace", p, |ui| {
                if link(ui, util::namespace(obj), p) {
                    actions.push(Action::Select(ObjRef::new("Namespace", "", util::namespace(obj))));
                }
            });
        }
        if let Some(owners) = &meta.owner_references
            && !owners.is_empty()
        {
            super::kv_row(ui, "Controlled By", p, |ui| {
                ui.vertical(|ui| {
                    for owner in owners {
                        let text = format!("{} {}", owner.kind, owner.name);
                        match owner_key(&owner.kind).filter(|k| conn.resource(k).is_some()) {
                            Some(k) => {
                                if link(ui, &text, p) {
                                    actions.push(Action::Select(ObjRef::new(k, util::namespace(obj), &owner.name)));
                                }
                            }
                            None => {
                                ui.label(text);
                            }
                        }
                    }
                });
            });
        }
        if let Some(labels) = &meta.labels
            && !labels.is_empty()
        {
            super::kv_row(ui, "Labels", p, |ui| {
                let items: Vec<String> = labels.iter().map(|(k, v)| format!("{k}={v}")).collect();
                chips(ui, items.iter().map(String::as_str), p.muted);
            });
        }
        if let Some(annotations) = &meta.annotations {
            let items: Vec<String> = annotations
                .iter()
                .filter(|(k, _)| *k != "kubectl.kubernetes.io/last-applied-configuration")
                .map(|(k, v)| format!("{k}={v}"))
                .collect();
            if !items.is_empty() {
                super::kv_row(ui, "Annotations", p, |ui| {
                    let all = view.details_view.all_annotations || items.len() <= ANNOTATIONS_SHOWN + 1;
                    let shown = if all { items.len() } else { ANNOTATIONS_SHOWN };
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = space::XS;
                        for item in &items[..shown] {
                            annotation(ui, item, p);
                        }
                        if items.len() > ANNOTATIONS_SHOWN + 1 {
                            let label = if all {
                                "Show fewer".to_string()
                            } else {
                                format!("Show all {}", items.len())
                            };
                            if link(ui, &label, p) {
                                view.details_view.all_annotations = !view.details_view.all_annotations;
                            }
                        }
                    });
                });
            }
        }
        if let Some(finalizers) = &meta.finalizers
            && !finalizers.is_empty()
        {
            super::kv_row(ui, "Finalizers", p, |ui| {
                chips(ui, finalizers.iter().map(String::as_str), p.muted);
            });
        }
    });
}

/// One annotation on its own line: the key muted, the value after it, cut to one line. Hovering
/// shows the whole value and clicking copies it.
fn annotation(ui: &mut egui::Ui, item: &str, p: &Palette) {
    let (key, value) = item.split_once('=').unwrap_or((item, ""));
    let mut job = egui::text::LayoutJob::default();
    let font = egui::FontId::monospace(12.0);
    job.append(&format!("{key}="), 0.0, egui::TextFormat::simple(font.clone(), p.muted));
    job.append(value, 0.0, egui::TextFormat::simple(font, p.text));
    let response = ui
        .add(egui::Label::new(job).truncate().sense(egui::Sense::click()))
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(format!("{item}\n\nClick to copy"));
    if response.clicked() {
        super::copy(ui.ctx(), item, key);
    }
}

/// Status conditions as rows: a dot for how it reads, the type, and how long it has held.
fn conditions(ui: &mut egui::Ui, obj: &DynamicObject, p: &Palette) {
    let conds = arr_at(obj, "/status/conditions");
    if conds.is_empty() {
        return;
    }
    section(ui, "Conditions", p);
    super::card_rows(ui, p, |ui| {
        for c in conds {
            super::row_break(ui, p);
            let ty = vstr(c, "/type");
            let ok = vstr(c, "/status") == "True";
            let negative = matches!(
                ty,
                "MemoryPressure" | "DiskPressure" | "PIDPressure" | "NetworkUnavailable" | "Failed" | "ReplicaFailure"
            );
            let color = if ok != negative {
                p.ok
            } else if ok {
                p.error
            } else {
                p.muted
            };
            let response = ui
                .horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = space::S;
                    super::dot(ui, color);
                    ui.label(RichText::new(ty).color(p.text));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let since = vstr(c, "/lastTransitionTime");
                        let status = vstr(c, "/status");
                        let text = if since.is_empty() {
                            status.to_string()
                        } else {
                            format!("{status} · {} ago", util::ago(since))
                        };
                        ui.label(RichText::new(text).size(12.0).color(p.muted));
                    });
                })
                .response;
            let why = [vstr(c, "/reason"), vstr(c, "/message")]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("\n");
            if !why.is_empty() {
                response.on_hover_text(why);
            }
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn specifics(
    ui: &mut egui::Ui,
    view: &mut ClusterView,
    conn: &Arc<Connection>,
    target: &ObjRef,
    obj: &DynamicObject,
    p: &Palette,
    forwards: &[Forward],
    actions: &mut Vec<Action>,
) {
    let key = target.key.as_str();
    match key {
        "Pod" => pod(ui, conn, obj, p, forwards, actions),
        "CronJob.batch" => cronjob(ui, conn, obj, p, actions),
        "Service" => service(ui, conn, obj, p, forwards, actions),
        "Node" => node(ui, conn, obj, p, actions),
        "ConfigMap" => config_map(ui, obj, p),
        "Secret" => secret(ui, view, obj, p),
        "HorizontalPodAutoscaler.autoscaling" => hpa(ui, conn, obj, p, actions),
        "Ingress.networking.k8s.io" => ingress(ui, obj, p, actions),
        "VirtualService.networking.istio.io" => virtual_service(ui, obj, p),
        "Event" => event(ui, obj, p),
        "PersistentVolumeClaim" | "PersistentVolume" => volume(ui, obj, p),
        _ if is_workload(key) => workload(ui, conn, key, obj, p, actions),
        _ => {
            if key == "Namespace" {
                istio_labels(ui, conn, obj, p, actions);
            }
            if let Some(Value::Object(_)) = obj.data.get("status") {
                conditions(ui, obj, p);
            }
        }
    }
}

/// On a cluster with Istio, which control plane a namespace's sidecars come from, and a way to send
/// it to another. Only new pods get the change; the rest keep their sidecar until they restart.
fn istio_labels(ui: &mut egui::Ui, conn: &Connection, obj: &DynamicObject, p: &Palette, actions: &mut Vec<Action>) {
    let Some(targets) = crate::k8s::istio::targets_in(conn) else {
        return;
    };
    use crate::k8s::istio::{Target, binding, label_patch, resolve_revision, target_of};
    let name = obj.metadata.name.clone().unwrap_or_default();
    let labels: std::collections::BTreeMap<String, String> =
        obj.metadata.labels.clone().unwrap_or_default().into_iter().collect();
    let current = target_of(&labels);

    let mut options: Vec<(String, Target)> = Vec::new();
    for (tag, revision) in &targets.tags {
        options.push((format!("Tag {tag} → {revision}"), Target::Revision(tag.clone())));
    }
    for (revision, version) in &targets.revisions {
        let text = if version.is_empty() {
            format!("Revision {revision}")
        } else {
            format!("Revision {revision} ({version})")
        };
        options.push((text, Target::Revision(revision.clone())));
    }
    options.push(("Default (istio-injection=enabled)".into(), Target::Default));
    options.push(("No sidecars (istio-injection=disabled)".into(), Target::Disabled));

    let current_label = options
        .iter()
        .find(|(_, t)| Some(t) == current.as_ref())
        .map(|(l, _)| l.clone());
    let id = egui::Id::unique(("istio-namespace-target", name.as_str()));
    let mut chosen: String = ui
        .data(|d| d.get_temp::<String>(id))
        .filter(|c| options.iter().any(|(l, _)| l == c))
        .or(current_label.clone())
        .unwrap_or_else(|| options[0].0.clone());

    // What the label resolves to, when a tag leads somewhere else.
    let now = {
        let b = binding(&labels);
        let label = b.label();
        match resolve_revision(&b, &targets.tags) {
            Some(revision) if label != "—" && !label.ends_with(&revision) => {
                format!("{label} → revision {revision}")
            }
            _ => label,
        }
    };

    section(ui, "Istio", p);
    super::card_rows(ui, p, |ui| {
        super::kv_row(ui, "Currently", p, |ui| {
            ui.label(RichText::new(now).color(p.muted));
        });
        super::kv_row(ui, "Send to", p, |ui| {
            ui.horizontal(|ui| {
                super::select(ui, &chosen.clone(), 320.0, p, |ui| {
                    for (label, _) in &options {
                        if ui.selectable_label(*label == chosen, label).clicked() {
                            chosen = label.clone();
                            ui.close();
                        }
                    }
                });
                ui.data_mut(|d| d.insert_temp(id, chosen.clone()));
                let target = options.iter().find(|(l, _)| *l == chosen).map(|(_, t)| t.clone());
                let changed = target.is_some() && target != current;
                if ui
                    .add_enabled(changed, super::Button::new("Apply", p))
                    .on_disabled_hover_text("Already labelled this way")
                    .clicked()
                    && let Some(target) = target
                {
                    actions.push(Action::Confirm {
                        title: format!("Send {name} to {chosen}?"),
                        message: "New pods get the sidecars of that control plane. Pods already running keep theirs until they restart; the Rollout button on the Istio page restarts them.".into(),
                        op: Op::Patch(ObjRef::new("Namespace", "", &name), label_patch(&target)),
                    });
                }
            });
        });
    });
}

fn hpa(ui: &mut egui::Ui, conn: &Connection, obj: &DynamicObject, p: &Palette, actions: &mut Vec<Action>) {
    let min_replicas = util::i64_at(obj, "/spec/minReplicas").unwrap_or(1);
    let max_replicas = util::i64_at(obj, "/spec/maxReplicas");
    let current = util::i64_at(obj, "/status/currentReplicas");
    let desired = util::i64_at(obj, "/status/desiredReplicas");
    let replicas = match (current, desired) {
        (Some(c), Some(d)) => format!("{c}/{d}"),
        (Some(c), None) => c.to_string(),
        _ => "–".to_string(),
    };
    let target_kind = str_at(obj, "/spec/scaleTargetRef/kind");
    let target_name = str_at(obj, "/spec/scaleTargetRef/name");
    let mut target_fact = Stat::new("Target", format!("{target_kind}/{target_name}"));
    if !target_name.is_empty()
        && let Some(key) = owner_key(target_kind).filter(|k| conn.resource(k).is_some())
    {
        target_fact = target_fact.link(Action::Select(ObjRef::new(key, util::namespace(obj), target_name)));
    }
    summary_card(
        ui,
        vec![
            Stat::new("Replicas", replicas),
            Stat::new("Min Pods", min_replicas.to_string()),
            Stat::new(
                "Max Pods",
                max_replicas.map_or_else(|| "–".to_string(), |v| v.to_string()),
            ),
        ],
        vec![target_fact],
        p,
        actions,
    );

    let metrics = columns::hpa_metric_entries(obj);
    section(ui, "Metrics", p);
    super::card_rows(ui, p, |ui| {
        if metrics.is_empty() {
            kv(ui, "Configured", "–", p);
        } else {
            for (name, reading) in metrics {
                kv(ui, &name, reading, p);
            }
        }
    });

    let target_workload = (!target_name.is_empty())
        .then(|| {
            owner_key(target_kind)
                .and_then(|key| conn.store(key))
                .and_then(|store| store.get(util::namespace(obj), target_name))
        })
        .flatten();
    let advice = build_hpa_advice(obj, target_workload.as_deref());
    section(ui, "Advisor", p);
    let badge_color = p.health(advice.health);
    super::card_rows(ui, p, |ui| {
        super::kv_row(ui, "Goal", p, |ui| {
            ui.horizontal_wrapped(|ui| {
                super::pill(ui, advice.status, badge_color, p);
                ui.label(
                    RichText::new(format!("Standby at {min_replicas} pods"))
                        .size(super::text::S)
                        .color(p.muted),
                );
            });
        });
        super::kv_row(ui, "Summary", p, |ui| {
            ui.add(egui::Label::new(RichText::new(&advice.summary).color(p.text)).wrap());
        });
        for (label, value) in &advice.items {
            kv(ui, label, value, p);
        }
        if !advice.notes.is_empty() {
            super::kv_row(ui, "Notes", p, |ui| {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = space::XS;
                    for note in &advice.notes {
                        ui.add(
                            egui::Label::new(RichText::new(format!("• {note}")).size(super::text::S).color(p.muted))
                                .wrap(),
                        );
                    }
                });
            });
        }
    });

    conditions(ui, obj, p);
}

struct HpaAdvice {
    status: &'static str,
    health: util::Health,
    summary: String,
    items: Vec<(&'static str, String)>,
    notes: Vec<String>,
}

fn round_up_cpu(millis: f64) -> f64 {
    if millis <= 0.0 {
        return 0.0;
    }
    let step = if millis < 100.0 {
        10.0
    } else if millis < 300.0 {
        25.0
    } else if millis < 1000.0 {
        50.0
    } else {
        100.0
    };
    (millis / step).ceil() * step
}

fn round_up_bytes(bytes: f64) -> f64 {
    if bytes <= 0.0 {
        return 0.0;
    }
    let mib = 1024.0 * 1024.0;
    let mb = bytes / mib;
    let step = if mb < 128.0 {
        16.0
    } else if mb < 512.0 {
        32.0
    } else if mb < 1024.0 {
        64.0
    } else {
        128.0
    };
    ((mb / step).ceil() * step) * mib
}

fn condition<'a>(obj: &'a DynamicObject, ty: &str) -> Option<&'a Value> {
    arr_at(obj, "/status/conditions")
        .iter()
        .find(|c| vstr(c, "/type") == ty)
}

fn build_hpa_advice(obj: &DynamicObject, target_workload: Option<&DynamicObject>) -> HpaAdvice {
    let min_pods = util::i64_at(obj, "/spec/minReplicas").unwrap_or(1).max(1);
    let max_pods = util::i64_at(obj, "/spec/maxReplicas").unwrap_or(min_pods);
    let current_pods = util::i64_at(obj, "/status/currentReplicas").unwrap_or(min_pods).max(1);

    let scaling_limited = condition(obj, "ScalingLimited")
        .is_some_and(|c| vstr(c, "/status") == "True" && vstr(c, "/reason") == "TooManyReplicas");
    let stabilizing = condition(obj, "AbleToScale")
        .is_some_and(|c| vstr(c, "/status") == "True" && vstr(c, "/reason") == "ScaleDownStabilized");

    let mut workload_cpu_req = 0.0;
    let mut workload_mem_req = 0.0;
    let mut container_count = 0usize;
    let mut has_proxy_container = false;
    if let Some(wl) = target_workload {
        for c in arr_at(wl, "/spec/template/spec/containers") {
            container_count += 1;
            let cname = vstr(c, "/name");
            if cname.contains("proxy") {
                has_proxy_container = true;
            }
            workload_cpu_req += util::cpu_millis(vstr(c, "/resources/requests/cpu"));
            workload_mem_req += util::bytes(vstr(c, "/resources/requests/memory"));
        }
    }

    let specs = arr_at(obj, "/spec/metrics");
    let currents = arr_at(obj, "/status/currentMetrics");
    let mut items = Vec::new();
    let mut notes = Vec::new();
    let mut needs_higher_request = false;
    let mut uses_pod_resource_metric = false;
    let mut low_cpu_request = false;

    for (idx, spec) in specs.iter().enumerate() {
        let ty = vstr(spec, "/type");
        if ty != "Resource" {
            continue;
        }
        uses_pod_resource_metric = true;
        let name = vstr(spec, "/resource/name");
        let Some(target_pct) = vi64(spec, "/resource/target/averageUtilization") else {
            continue;
        };
        if target_pct <= 0 {
            continue;
        }
        let current = currents
            .iter()
            .find(|c| vstr(c, "/type") == "Resource" && vstr(c, "/resource/name") == name)
            .or_else(|| currents.get(idx).filter(|c| vstr(c, "/type") == "Resource"));
        let Some(current) = current else {
            continue;
        };
        let cur_pct = vi64(current, "/resource/current/averageUtilization").unwrap_or(0);

        if name == "cpu" {
            let cur_avg_m = util::cpu_millis(vstr(current, "/resource/current/averageValue"));
            let mut total_m = util::cpu_millis(vstr(current, "/resource/current/value"));
            if total_m <= 0.0 && cur_avg_m > 0.0 {
                total_m = cur_avg_m * current_pods as f64;
            }
            if total_m <= 0.0 {
                continue;
            }
            // Prefer the denominator Kubernetes HPA actually used (includes sidecars like istio-proxy).
            let req_per_pod_m = if cur_avg_m > 0.0 && cur_pct > 0 {
                cur_avg_m / (cur_pct as f64 / 100.0)
            } else {
                workload_cpu_req
            };
            if req_per_pod_m > 0.0 && req_per_pod_m <= 50.0 {
                low_cpu_request = true;
            }
            let at_min_m = total_m / min_pods as f64;
            let min_req_m = at_min_m / (target_pct as f64 / 100.0);
            let rec_req_m = round_up_cpu(min_req_m * 1.25);
            let projected_pct = if req_per_pod_m > 0.0 {
                (at_min_m / req_per_pod_m * 100.0).round() as i64
            } else {
                0
            };

            if req_per_pod_m > 0.0 {
                items.push((
                    "Current CPU",
                    format!(
                        "{} total · ~{}/pod (req {}/pod)",
                        util::fmt_cpu(total_m),
                        util::fmt_cpu(at_min_m),
                        util::fmt_cpu(req_per_pod_m)
                    ),
                ));
                items.push((
                    "At min pods (CPU)",
                    format!("~{projected_pct}% of request (target {target_pct}%)"),
                ));
            } else {
                items.push((
                    "Current CPU",
                    format!(
                        "{} total · ~{}/pod at {min_pods} pods",
                        util::fmt_cpu(total_m),
                        util::fmt_cpu(at_min_m)
                    ),
                ));
            }

            if projected_pct >= target_pct || req_per_pod_m <= 0.0 {
                needs_higher_request = true;
                items.push((
                    "CPU request target",
                    format!(
                        "≥ {}/pod · suggest {}/pod (25% headroom)",
                        util::fmt_cpu(min_req_m),
                        util::fmt_cpu(rec_req_m)
                    ),
                ));
            } else {
                items.push((
                    "CPU request target",
                    format!(
                        "OK · stays below {target_pct}% (safe min {}/pod)",
                        util::fmt_cpu(min_req_m)
                    ),
                ));
            }
        } else if name == "memory" {
            let cur_avg_b = util::bytes(vstr(current, "/resource/current/averageValue"));
            let mut total_b = util::bytes(vstr(current, "/resource/current/value"));
            if total_b <= 0.0 && cur_avg_b > 0.0 {
                total_b = cur_avg_b * current_pods as f64;
            }
            if total_b <= 0.0 {
                continue;
            }
            let req_per_pod_b = if cur_avg_b > 0.0 && cur_pct > 0 {
                cur_avg_b / (cur_pct as f64 / 100.0)
            } else {
                workload_mem_req
            };
            let at_min_b = total_b / min_pods as f64;
            let min_req_b = at_min_b / (target_pct as f64 / 100.0);
            let rec_req_b = round_up_bytes(min_req_b * 1.25);
            let projected_pct = if req_per_pod_b > 0.0 {
                (at_min_b / req_per_pod_b * 100.0).round() as i64
            } else {
                0
            };

            if req_per_pod_b > 0.0 {
                items.push((
                    "At min pods (Mem)",
                    format!(
                        "~{projected_pct}% of {} (target {target_pct}%)",
                        util::fmt_bytes(req_per_pod_b)
                    ),
                ));
            }
            if projected_pct >= target_pct || req_per_pod_b <= 0.0 {
                needs_higher_request = true;
                items.push((
                    "Mem request target",
                    format!(
                        "≥ {}/pod · suggest {}/pod (25% headroom)",
                        util::fmt_bytes(min_req_b),
                        util::fmt_bytes(rec_req_b)
                    ),
                ));
            }
        }
    }

    // Legacy autoscaling/v1 fallback when spec.metrics is empty.
    if specs.is_empty()
        && let (Some(target_pct), Some(cur_pct)) = (
            util::i64_at(obj, "/spec/targetCPUUtilizationPercentage"),
            util::i64_at(obj, "/status/currentCPUUtilizationPercentage"),
        )
        && target_pct > 0
    {
        let projected_pct = ((cur_pct as f64 * current_pods as f64) / min_pods as f64).round() as i64;
        items.push((
            "At min pods (CPU)",
            format!("~{projected_pct}% of request (target {target_pct}%)"),
        ));
        if projected_pct >= target_pct {
            needs_higher_request = true;
        }
    }

    if scaling_limited {
        notes.push(format!(
            "Reached maxReplicas ({max_pods}) — TooManyReplicas condition is active."
        ));
    }
    if stabilizing {
        notes.push(
            "ScaleDownStabilized is active; HPA is waiting for the stabilization window before reducing replicas."
                .to_string(),
        );
    }
    if low_cpu_request {
        notes.push(
            "CPU request per pod is very low (≤ 50m); small spikes cause large HPA utilization jumps.".to_string(),
        );
    }
    if uses_pod_resource_metric && (container_count > 1 || has_proxy_container) {
        notes.push("Uses pod-level Resource metrics (includes sidecars such as istio-proxy/cloud-sql-proxy). Consider ContainerResource for the app container.".to_string());
    }

    let (status, health, summary) = if current_pods <= min_pods && !needs_higher_request {
        (
            "Healthy at min",
            util::Health::Ok,
            format!("Already standing by at {min_pods} pods with headroom below target."),
        )
    } else if needs_higher_request {
        (
            "Increase request",
            util::Health::Warning,
            format!(
                "At {min_pods} pods current load would exceed target. Raise resource requests to keep standby at {min_pods} pods."
            ),
        )
    } else if stabilizing {
        (
            "Scaling down",
            util::Health::Pending,
            format!("Current load fits within {min_pods} pods; waiting for scale-down stabilization window."),
        )
    } else if current_pods > min_pods {
        (
            "Above min pods",
            util::Health::Pending,
            format!("Running {current_pods} pods, though current load fits within {min_pods} pods."),
        )
    } else {
        (
            "No metric data",
            util::Health::Neutral,
            "Waiting for HPA currentMetrics to compute min-pod standby recommendations.".to_string(),
        )
    };

    HpaAdvice {
        status,
        health,
        summary,
        items,
        notes,
    }
}

fn pod(
    ui: &mut egui::Ui,
    conn: &Arc<Connection>,
    obj: &DynamicObject,
    p: &Palette,
    forwards: &[Forward],
    actions: &mut Vec<Action>,
) {
    let summary = util::pod_summary(obj);
    let node = str_at(obj, "/spec/nodeName");
    let ips: Vec<&str> = arr_at(obj, "/status/podIPs").iter().map(|i| vstr(i, "/ip")).collect();
    let mut node_fact = Stat::new("Node", node);
    if !node.is_empty() {
        node_fact = node_fact.link(Action::Select(ObjRef::new("Node", "", node)));
    }
    let ready_color = if summary.ready == summary.total {
        p.ok
    } else {
        p.warning
    };
    let restarts_color = if summary.restarts > 0 { p.warning } else { p.text };
    // The status itself is in the header's pill, which stays in view as the drawer scrolls, so the
    // figures here are the numbers worth comparing: readiness, restarts and age.
    summary_card(
        ui,
        vec![
            Stat::new("Ready", format!("{}/{}", summary.ready, summary.total)).color(ready_color),
            Stat::new("Restarts", summary.restarts.to_string()).color(restarts_color),
            Stat::new("Age", util::age(obj)),
        ],
        vec![
            node_fact,
            Stat::new("Pod IP", ips.join(", ")),
            Stat::new("QoS", str_at(obj, "/status/qosClass")),
            Stat::new("Service Account", str_at(obj, "/spec/serviceAccountName")),
        ],
        p,
        actions,
    );

    let usage = conn
        .metrics
        .read()
        .unwrap()
        .pods
        .get(&(util::namespace(obj).into(), util::name(obj).into()))
        .cloned();
    if let Some(u) = usage {
        let cpu = (
            util::pod_resource(obj, "requests", "cpu"),
            util::pod_resource(obj, "limits", "cpu"),
        );
        let mem = (
            util::pod_resource(obj, "requests", "memory"),
            util::pod_resource(obj, "limits", "memory"),
        );
        resources(
            ui,
            vec![
                Resource {
                    label: "CPU",
                    used: u.cpu,
                    scale: if cpu.1 > 0.0 { cpu.1 } else { cpu.0 },
                    detail: request_detail(cpu, util::fmt_cpu),
                    fmt: util::fmt_cpu,
                    color: p.accent,
                },
                Resource {
                    label: "Memory",
                    used: u.memory,
                    scale: if mem.1 > 0.0 { mem.1 } else { mem.0 },
                    detail: request_detail(mem, util::fmt_bytes),
                    fmt: util::fmt_bytes,
                    color: p.ok,
                },
            ],
            p,
        );
    }

    let ns = util::namespace(obj).to_string();
    let pod_name = util::name(obj).to_string();
    // Init containers are usually finished before the pod starts: a run of them would push the
    // containers and the events off the first screen, so they fold away unless one did not complete.
    let init = arr_at(obj, "/spec/initContainers");
    if !init.is_empty() {
        let statuses = arr_at(obj, "/status/initContainerStatuses");
        let status_of = |c: &Value| statuses.iter().find(|s| vstr(s, "/name") == vstr(c, "/name"));
        let completed = init
            .iter()
            .all(|c| status_of(c).is_some_and(|s| vi64(s, "/state/terminated/exitCode") == Some(0)));
        let names: Vec<&str> = init.iter().map(|c| vstr(c, "/name")).collect();
        fold_section(
            ui,
            ("init-containers", pod_name.as_str()),
            &format!("Init Containers ({})", init.len()),
            &names.join(", "),
            !completed,
            p,
            |ui| {
                for (index, c) in init.iter().enumerate() {
                    container(ui, conn, c, status_of(c), false, &ns, &pod_name, p, forwards, actions);
                    if index + 1 < init.len() {
                        ui.add_space(space::S);
                    }
                }
            },
        );
    }

    let specs = arr_at(obj, "/spec/containers");
    if !specs.is_empty() {
        section(ui, &format!("Containers ({})", specs.len()), p);
        let statuses = arr_at(obj, "/status/containerStatuses");
        for c in specs {
            let st = statuses.iter().find(|s| vstr(s, "/name") == vstr(c, "/name"));
            container(ui, conn, c, st, true, &ns, &pod_name, p, forwards, actions);
            ui.add_space(space::S);
        }
    }

    conditions(ui, obj, p);

    let tolerations: Vec<String> = arr_at(obj, "/spec/tolerations")
        .iter()
        .map(|t| {
            let key = vstr(t, "/key");
            let key = if key.is_empty() { "*" } else { key };
            let rule = match vstr(t, "/operator") {
                "Exists" => key.to_string(),
                _ => format!("{key}={}", vstr(t, "/value")),
            };
            match vstr(t, "/effect") {
                "" => rule,
                effect => format!("{rule}:{effect}"),
            }
        })
        .collect();
    let selector = util::selector_text(util::get(obj, "/spec/nodeSelector"));
    section(ui, "Scheduling", p);
    super::card_rows(ui, p, |ui| {
        let pc = str_at(obj, "/spec/priorityClassName");
        if !pc.is_empty() {
            kv(ui, "Priority Class", pc, p);
        }
        kv(ui, "Restart Policy", str_at(obj, "/spec/restartPolicy"), p);
        let host = str_at(obj, "/status/hostIP");
        if !host.is_empty() {
            kv(ui, "Host IP", host, p);
        }
        if !selector.is_empty() {
            super::kv_row(ui, "Node Selector", p, |ui| {
                chips(ui, selector.split(", "), p.muted);
            });
        }
        if !tolerations.is_empty() {
            super::kv_row(ui, "Tolerations", p, |ui| {
                chips(ui, tolerations.iter().map(String::as_str), p.muted);
            });
        }
    });

    let volumes = arr_at(obj, "/spec/volumes");
    if !volumes.is_empty() {
        section(ui, &format!("Volumes ({})", volumes.len()), p);
        super::card_rows(ui, p, |ui| {
            for v in volumes {
                let kind = v
                    .as_object()
                    .and_then(|m| m.keys().find(|k| *k != "name").cloned())
                    .unwrap_or_default();
                let detail = match kind.as_str() {
                    "configMap" => vstr(v, "/configMap/name").to_string(),
                    "secret" => vstr(v, "/secret/secretName").to_string(),
                    "persistentVolumeClaim" => vstr(v, "/persistentVolumeClaim/claimName").to_string(),
                    "hostPath" => vstr(v, "/hostPath/path").to_string(),
                    _ => String::new(),
                };
                super::kv_row(ui, vstr(v, "/name"), p, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        super::tag(ui, &kind, p.muted, p);
                        ui.label(detail);
                    });
                });
            }
        });
    }
}

/// One metric in a [`resources`] card: what is used, what the bar and the percentage are measured
/// against, and the quiet line that says what the figure is allowed.
struct Resource {
    label: &'static str,
    used: f64,
    /// The figure a full bar means: the limit, else the request, else the node's allocatable.
    scale: f64,
    /// The muted line under the bar: the request and limit, or what the node may allocate.
    detail: String,
    fmt: fn(f64) -> String,
    color: Color32,
}

/// Use against what is allowed, one row per metric in one card, so the figures and the bars line up
/// with each other instead of floating between sections.
fn resources(ui: &mut egui::Ui, rows: Vec<Resource>, p: &Palette) {
    section(ui, "Resources", p);
    super::card_rows(ui, p, |ui| {
        for (index, row) in rows.iter().enumerate() {
            if index > 0 {
                super::row_break(ui, p);
            }
            resource_row(ui, row, p);
        }
    });
}

fn resource_row(ui: &mut egui::Ui, row: &Resource, p: &Palette) {
    let fraction = if row.scale > 0.0 {
        (row.used / row.scale) as f32
    } else {
        0.0
    };
    // A figure close to its limit is the one thing that explains a throttled or evicted pod.
    let tight = row.scale > 0.0 && fraction > 0.9;
    let color = if tight { p.warning } else { row.color };
    ui.horizontal(|ui| {
        ui.label(RichText::new(row.label).medium().color(p.text));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if row.scale > 0.0 {
                ui.label(
                    RichText::new(format!("{:.0}%", fraction * 100.0))
                        .size(super::text::XS)
                        .color(if tight { p.warning } else { p.muted }),
                );
                ui.add_space(space::XS);
            }
            ui.label(RichText::new((row.fmt)(row.used)).medium().color(color));
        });
    });
    ui.add_space(space::XS);
    super::bar(ui, fraction, color, p);
    if !row.detail.is_empty() {
        ui.add_space(space::XS);
        ui.label(RichText::new(&row.detail).size(super::text::S).color(p.muted));
    }
}

/// What a pod's container is allowed, as words: `request 100m · limit 500m`, or only the one set.
fn request_detail((request, limit): (f64, f64), fmt: fn(f64) -> String) -> String {
    match (request > 0.0, limit > 0.0) {
        (true, true) => format!("request {}  ·  limit {}", fmt(request), fmt(limit)),
        (true, false) => format!("request {}  ·  no limit", fmt(request)),
        (false, true) => format!("limit {}", fmt(limit)),
        (false, false) => String::new(),
    }
}

/// One container as a card: name and state, image, then ports, resources, probes, environment
/// and mounts, each only when set.
#[allow(clippy::too_many_arguments)]
fn container(
    ui: &mut egui::Ui,
    conn: &Arc<Connection>,
    c: &Value,
    st: Option<&Value>,
    main: bool,
    ns: &str,
    pod_name: &str,
    p: &Palette,
    forwards: &[Forward],
    actions: &mut Vec<Action>,
) {
    let name = vstr(c, "/name");
    let (state, health) = util::container_state(st);
    egui::Frame::new()
        .fill(p.card)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(super::radius::L)
        .inner_margin(margin(space::L))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = space::S;
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.add(super::Button::new("Logs", p)).clicked() {
                        actions.push(Action::OpenLogs {
                            namespace: ns.into(),
                            pod: pod_name.into(),
                            container: Some(name.into()),
                        });
                    }
                    if main && ui.add(super::Button::new("Shell", p)).clicked() {
                        actions.push(Action::OpenShell {
                            namespace: ns.into(),
                            pod: pod_name.into(),
                            container: Some(name.into()),
                        });
                    }
                    // What is left of the row goes to the name, which shortens rather than widen the card.
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        let room = (ui.available_width() - 140.0).max(60.0);
                        ui.scope(|ui| {
                            ui.set_max_width(room);
                            ui.add(egui::Label::new(RichText::new(name).size(super::text::L).semibold()).truncate());
                        });
                        super::pill(ui, &state, p.health(health), p);
                    });
                });
            });
            ui.add_space(space::S);
            // The image on its own line in a code well, since it is the longest and most copied value.
            let image = vstr(c, "/image");
            egui::Frame::new()
                .fill(p.tint(p.text, p.card, 0.04))
                .corner_radius(super::radius::S)
                .inner_margin(super::margin_xy(space::S, space::S))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let r = ui
                        .add(
                            egui::Label::new(mono_job(image, p.text))
                                .wrap()
                                .sense(egui::Sense::click()),
                        )
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .on_hover_text("Click to copy");
                    if r.clicked() {
                        super::copy(ui.ctx(), image, "image");
                    }
                });
            ui.add_space(space::S);

            super::rows(ui, |ui| {
                if let Some(st) = st {
                    let restarts = vi64(st, "/restartCount").unwrap_or(0);
                    if restarts > 0 {
                        let last = vstr(st, "/lastState/terminated/reason");
                        let text = if last.is_empty() {
                            restarts.to_string()
                        } else {
                            format!("{restarts} (last: {last})")
                        };
                        kv(ui, "Restarts", RichText::new(text).color(p.warning), p);
                    }
                }
                let ports = varr(c, "/ports");
                if !ports.is_empty() {
                    super::kv_row(ui, "Ports", p, |ui| {
                        ui.vertical(|ui| {
                            for port in ports {
                                let n = vi64(port, "/containerPort").unwrap_or(0) as u16;
                                ui.horizontal_wrapped(|ui| {
                                    let pname = vstr(port, "/name");
                                    let proto = vstr(port, "/protocol");
                                    let proto = if proto.is_empty() { "TCP" } else { proto };
                                    let text = if pname.is_empty() {
                                        format!("{n}/{proto}")
                                    } else {
                                        format!("{pname}  {n}/{proto}")
                                    };
                                    ui.label(text);
                                    forward_button(
                                        ui,
                                        Target::Pod,
                                        ns,
                                        pod_name,
                                        n,
                                        forwards,
                                        &conn.entry.id,
                                        p,
                                        actions,
                                    );
                                });
                            }
                        });
                    });
                }
                let res = |field: &str| {
                    let cpu = vstr(c, &format!("/resources/{field}/cpu"));
                    let mem = vstr(c, &format!("/resources/{field}/memory"));
                    match (cpu.is_empty(), mem.is_empty()) {
                        (true, true) => String::new(),
                        _ => format!(
                            "CPU {}  ·  Memory {}",
                            if cpu.is_empty() { "–" } else { cpu },
                            if mem.is_empty() { "–" } else { mem }
                        ),
                    }
                };
                let (req, lim) = (res("requests"), res("limits"));
                if !req.is_empty() {
                    kv(ui, "Requests", req, p);
                }
                if !lim.is_empty() {
                    kv(ui, "Limits", lim, p);
                }
                for (label, ptr) in [
                    ("Liveness", "/livenessProbe"),
                    ("Readiness", "/readinessProbe"),
                    ("Startup", "/startupProbe"),
                ] {
                    if let Some(probe) = c.pointer(ptr) {
                        let (how, timing) = probe_text(probe);
                        super::kv_row(ui, label, p, |ui| {
                            ui.add(egui::Label::new(RichText::new(how).monospace().size(12.0)).wrap());
                            ui.label(RichText::new(timing).size(12.0).color(p.muted));
                        });
                    }
                }
            });

            let env = varr(c, "/env");
            if !env.is_empty() {
                ui.add_space(space::S);
                fold(
                    ui,
                    (name, "env"),
                    &format!("Environment ({})", env.len()),
                    env.len() <= 8,
                    p,
                    |ui| {
                        pairs(ui, p, env.iter().map(|e| (vstr(e, "/name").to_string(), env_value(e))));
                    },
                );
            }
            let mounts = varr(c, "/volumeMounts");
            if !mounts.is_empty() {
                ui.add_space(space::XS);
                fold(
                    ui,
                    (name, "mounts"),
                    &format!("Mounts ({})", mounts.len()),
                    mounts.len() <= 4,
                    p,
                    |ui| {
                        pairs(
                            ui,
                            p,
                            mounts.iter().map(|m| {
                                let ro = m.get("readOnly").and_then(Value::as_bool) == Some(true);
                                let sub = vstr(m, "/subPath");
                                let mut from = vstr(m, "/name").to_string();
                                if !sub.is_empty() {
                                    from = format!("{from}/{sub}");
                                }
                                if ro {
                                    from.push_str("  (read-only)");
                                }
                                (vstr(m, "/mountPath").to_string(), EnvValue::Plain(from))
                            }),
                        );
                    },
                );
            }
        });
}

/// A value in a [`pairs`] list: literal text, or a reference shown in the accent colour.
enum EnvValue {
    Plain(String),
    Reference(String),
}

fn env_value(e: &Value) -> EnvValue {
    if let Some(v) = e.get("value").and_then(Value::as_str) {
        return EnvValue::Plain(v.to_string());
    }
    let reference = if let Some(r) = e.pointer("/valueFrom/secretKeyRef") {
        format!("secret {} › {}", vstr(r, "/name"), vstr(r, "/key"))
    } else if let Some(r) = e.pointer("/valueFrom/configMapKeyRef") {
        format!("config map {} › {}", vstr(r, "/name"), vstr(r, "/key"))
    } else if let Some(r) = e.pointer("/valueFrom/fieldRef") {
        format!("field {}", vstr(r, "/fieldPath"))
    } else if let Some(r) = e.pointer("/valueFrom/resourceFieldRef") {
        format!("resource {}", vstr(r, "/resource"))
    } else {
        String::new()
    };
    if reference.is_empty() {
        EnvValue::Plain(String::new())
    } else {
        EnvValue::Reference(reference)
    }
}

/// A collapsible block inside a card, with a quiet header.
fn fold(
    ui: &mut egui::Ui,
    id: impl std::hash::Hash + std::fmt::Debug,
    title: &str,
    open: bool,
    p: &Palette,
    add: impl FnOnce(&mut egui::Ui),
) {
    egui::CollapsingHeader::new(RichText::new(title).color(p.muted).size(super::text::S).semibold())
        .id_salt(id)
        .default_open(open)
        .show_unindented(ui, |ui| {
            ui.add_space(space::XS);
            add(ui);
        });
}

/// Monospace text that may break anywhere, so a long digest wraps instead of widening the drawer.
fn mono_job(text: &str, color: egui::Color32) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::simple(text.to_string(), egui::FontId::monospace(12.0), color, f32::INFINITY);
    job.wrap.break_anywhere = true;
    job.wrap.max_rows = usize::MAX;
    job
}

/// Name/value lines in monospace: names in a column sized to the longest (within reason), values
/// wrapping beside them.
fn pairs(ui: &mut egui::Ui, p: &Palette, items: impl Iterator<Item = (String, EnvValue)>) {
    let items: Vec<(String, EnvValue)> = items.collect();
    let font = egui::FontId::monospace(12.0);
    let widest = items
        .iter()
        .map(|(k, _)| ui.painter().layout_no_wrap(k.clone(), font.clone(), p.muted).size().x)
        .fold(0.0, f32::max);
    let key_width = widest.clamp(80.0, ui.available_width() * 0.45) + space::M;
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = space::XS;
        for (key, value) in &items {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                ui.allocate_ui_with_layout(egui::vec2(key_width, 16.0), Layout::left_to_right(Align::Min), |ui| {
                    ui.set_width(key_width);
                    ui.add(egui::Label::new(RichText::new(key).font(font.clone()).color(p.muted)).truncate())
                        .on_hover_text(key);
                });
                let text = match value {
                    EnvValue::Plain(v) => mono_job(v, p.text),
                    EnvValue::Reference(r) => mono_job(r, p.accent),
                };
                ui.add(egui::Label::new(text).wrap());
            });
        }
    });
}

/// How a probe checks the container, and its timing, as two short lines.
fn probe_text(probe: &Value) -> (String, String) {
    let port = |v: &Value| {
        v.get("port")
            .map(|p| p.to_string().trim_matches('"').to_string())
            .unwrap_or_default()
    };
    let how = if let Some(h) = probe.get("httpGet") {
        let scheme = vstr(h, "/scheme");
        let scheme = if scheme.is_empty() { "HTTP" } else { scheme };
        format!("{scheme} GET :{}{}", port(h), vstr(h, "/path"))
    } else if let Some(t) = probe.get("tcpSocket") {
        format!("TCP :{}", port(t))
    } else if let Some(e) = probe.get("exec") {
        let cmd: Vec<&str> = varr(e, "/command").iter().filter_map(Value::as_str).collect();
        format!("exec {}", cmd.join(" "))
    } else if let Some(g) = probe.get("grpc") {
        format!("gRPC :{}", port(g))
    } else {
        "custom".into()
    };
    let timing = format!(
        "every {}s · timeout {}s · delay {}s · fails after {}",
        vi64(probe, "/periodSeconds").unwrap_or(10),
        vi64(probe, "/timeoutSeconds").unwrap_or(1),
        vi64(probe, "/initialDelaySeconds").unwrap_or(0),
        vi64(probe, "/failureThreshold").unwrap_or(3),
    );
    (how, timing)
}

#[allow(clippy::too_many_arguments)]
fn forward_button(
    ui: &mut egui::Ui,
    target: Target,
    ns: &str,
    name: &str,
    port: u16,
    forwards: &[Forward],
    cluster: &str,
    p: &Palette,
    actions: &mut Vec<Action>,
) {
    let active = forwards.iter().position(|f| {
        f.cluster_id == cluster && f.target == target && f.namespace == ns && f.name == name && f.remote_port == port
    });
    match active {
        Some(i) => {
            let url = forwards[i].url();
            if link(ui, &url, p) {
                actions.push(Action::OpenUrl(url));
            }
            if ui.add(super::Button::new("Pause", p)).clicked() {
                actions.push(Action::PauseForward(
                    forwards[i].cluster_id.clone(),
                    forwards[i].local_port,
                ));
            }
        }
        None => {
            if ui.add(super::Button::new("Forward", p)).clicked() {
                actions.push(Action::ForwardDialog {
                    target,
                    namespace: ns.into(),
                    name: name.into(),
                    port,
                });
            }
        }
    }
}

/// The objects of one kind that belong under the object in the drawer.
type Related = Arc<Vec<Arc<DynamicObject>>>;
/// The store and the subject a [`Related`] list was gathered from.
type RelatedKey = (StoreVersion, [Option<String>; 4]);

/// The `kind` objects `keep` picks for `subject`, in the order `sort` leaves them. A drawer is
/// drawn every frame, so the store is gone through only when it or the subject has changed.
fn related(
    ui: &egui::Ui,
    conn: &Connection,
    kind: &'static str,
    subject: &DynamicObject,
    keep: impl Fn(&DynamicObject) -> bool,
    sort: impl FnOnce(&mut Vec<Arc<DynamicObject>>),
) -> Related {
    let Some(store) = conn.store(kind) else {
        return Related::default();
    };
    // Which object, and which edit of it: both change what belongs under it.
    let meta = &subject.metadata;
    let of = [&meta.uid, &meta.namespace, &meta.name, &meta.resource_version].map(Clone::clone);
    let now = (store.version(), of);
    let id = egui::Id::unique(("drawer-related", kind));
    if let Some((was, objects)) = ui.data(|d| d.get_temp::<(RelatedKey, Related)>(id))
        && was == now
    {
        return objects;
    }
    let mut objects: Vec<_> = store.read().items.values().filter(|obj| keep(obj)).cloned().collect();
    sort(&mut objects);
    let objects = Arc::new(objects);
    ui.data_mut(|d| d.insert_temp(id, (now, objects.clone())));
    objects
}

fn by_name(objects: &mut [Arc<DynamicObject>]) {
    objects.sort_by(|a, b| util::name(a).cmp(util::name(b)));
}

/// Pods beside a workload whose labels match its selector, by name.
fn matching_pods(ui: &egui::Ui, conn: &Connection, workload: &DynamicObject, selector: &Value) -> Related {
    let ns = util::namespace(workload);
    related(
        ui,
        conn,
        "Pod",
        workload,
        |pod| util::namespace(pod) == ns && util::selector_matches(selector, pod),
        |pods| by_name(pods),
    )
}

/// The object's YAML, written out again only when the object has changed.
fn yaml_text(ui: &egui::Ui, conn: &Connection, key: &str, obj: &Arc<DynamicObject>) -> Arc<str> {
    let id = egui::Id::unique("drawer-yaml");
    if let Some((of, text)) = ui.data(|d| d.get_temp::<(Arc<DynamicObject>, Arc<str>)>(id))
        && Arc::ptr_eq(&of, obj)
    {
        return text;
    }
    let text: Arc<str> = util::to_yaml(obj, conn.resource(key).map(|i| i.resource).as_ref()).into();
    ui.data_mut(|d| d.insert_temp(id, (obj.clone(), text.clone())));
    text
}

fn pod_table(ui: &mut egui::Ui, pods: &[Arc<DynamicObject>], p: &Palette, actions: &mut Vec<Action>) {
    section(ui, &format!("Pods ({})", pods.len()), p);
    if pods.is_empty() {
        ui.label(RichText::new("No pods").color(p.muted));
        return;
    }
    let headers = [
        ("Name", None),
        ("Node", Some(110.0)),
        ("Age", Some(60.0)),
        ("Status", Some(150.0)),
    ];
    egui::Frame::new()
        .fill(p.tint(p.text, p.panel, 0.03))
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(super::radius::L)
        .inner_margin(super::margin_xy(space::L, space::XS))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            super::data_table(ui, "pods", &headers, pods.len(), p, |ui, row, column| {
                let pod = &pods[row];
                match column {
                    0 => {
                        if super::link(ui, util::name(pod), p) {
                            actions.push(Action::Select(ObjRef::new(
                                "Pod",
                                util::namespace(pod),
                                util::name(pod),
                            )));
                        }
                    }
                    1 => {
                        ui.label(RichText::new(str_at(pod, "/spec/nodeName")).color(p.muted));
                    }
                    2 => {
                        ui.label(RichText::new(util::age(pod)).color(p.muted));
                    }
                    _ => {
                        let s = util::pod_status(pod);
                        super::pill(ui, &s, p.health(util::status_health(&s)), p);
                    }
                }
            });
        });
}

fn workload(
    ui: &mut egui::Ui,
    conn: &Connection,
    key: &str,
    obj: &DynamicObject,
    p: &Palette,
    actions: &mut Vec<Action>,
) {
    let n = |ptr: &str| util::i64_at(obj, ptr).unwrap_or(0);
    let ratio = |ready: i64, want: i64| {
        let color = if ready >= want { p.ok } else { p.warning };
        Stat::new("Ready", format!("{ready}/{want}")).color(color)
    };
    let figures = match key {
        "DaemonSet.apps" => vec![
            ratio(n("/status/numberReady"), n("/status/desiredNumberScheduled")),
            Stat::new("Up to date", n("/status/updatedNumberScheduled").to_string()),
            Stat::new("Available", n("/status/numberAvailable").to_string()),
            Stat::new("Age", util::age(obj)),
        ],
        "Job.batch" => {
            let failed = n("/status/failed");
            vec![
                Stat::new(
                    "Completions",
                    format!(
                        "{}/{}",
                        n("/status/succeeded"),
                        util::i64_at(obj, "/spec/completions").unwrap_or(1)
                    ),
                ),
                Stat::new("Active", n("/status/active").to_string()),
                Stat::new("Failed", failed.to_string()).color(if failed > 0 { p.error } else { p.text }),
                Stat::new("Age", util::age(obj)),
            ]
        }
        _ => {
            let want = util::i64_at(obj, "/spec/replicas").unwrap_or(1);
            vec![
                ratio(n("/status/readyReplicas"), want),
                Stat::new("Up to date", n("/status/updatedReplicas").to_string()),
                Stat::new("Available", n("/status/availableReplicas").to_string()),
                Stat::new("Age", util::age(obj)),
            ]
        }
    };
    summary_card(ui, figures, Vec::new(), p, actions);

    section(ui, "Spec", p);
    super::card_rows(ui, p, |ui| {
        let selector = util::get(obj, "/spec/selector/matchLabels").or(util::get(obj, "/spec/selector"));
        let sel = util::selector_text(selector);
        if !sel.is_empty() {
            super::kv_row(ui, "Selector", p, |ui| {
                chips(ui, sel.split(", "), p.muted);
            });
        }
        if key == "Job.batch" {
            kv(
                ui,
                "Parallelism",
                util::i64_at(obj, "/spec/parallelism").unwrap_or(1).to_string(),
                p,
            );
        }
        let strategy = str_at(obj, "/spec/strategy/type");
        let strategy = if strategy.is_empty() {
            str_at(obj, "/spec/updateStrategy/type")
        } else {
            strategy
        };
        if !strategy.is_empty() {
            kv(ui, "Strategy", strategy, p);
        }
        let containers = arr_at(obj, "/spec/template/spec/containers");
        if !containers.is_empty() {
            super::kv_row(ui, "Images", p, |ui| {
                for c in containers {
                    ui.add(egui::Label::new(mono_job(vstr(c, "/image"), ui.visuals().text_color())).wrap());
                }
            });
        }
    });
    conditions(ui, obj, p);
    let selector = util::get(obj, "/spec/selector/matchLabels").or(util::get(obj, "/spec/selector"));
    if let Some(selector) = selector {
        // Job selectors use controller-uid; matching on the template labels finds the same pods.
        let selector = if key == "Job.batch" {
            util::get(obj, "/spec/template/metadata/labels").unwrap_or(selector)
        } else {
            selector
        };
        let pods = matching_pods(ui, conn, obj, selector);
        pod_table(ui, &pods, p, actions);
    }
}

fn cronjob(ui: &mut egui::Ui, conn: &Connection, obj: &DynamicObject, p: &Palette, actions: &mut Vec<Action>) {
    super::card_rows(ui, p, |ui| {
        kv(ui, "Schedule", str_at(obj, "/spec/schedule"), p);
        let tz = str_at(obj, "/spec/timeZone");
        if !tz.is_empty() {
            kv(ui, "Time Zone", tz, p);
        }
        let suspended = util::get(obj, "/spec/suspend")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        kv(ui, "Suspend", if suspended { "True" } else { "False" }, p);
        kv(ui, "Concurrency", str_at(obj, "/spec/concurrencyPolicy"), p);
        let last = str_at(obj, "/status/lastScheduleTime");
        kv(
            ui,
            "Last Schedule",
            if last.is_empty() {
                "never".into()
            } else {
                format!("{} ago", util::ago(last))
            },
            p,
        );
    });
    let uid = util::uid(obj);
    let jobs = related(
        ui,
        conn,
        "Job.batch",
        obj,
        |j| j.metadata.owner_references.iter().flatten().any(|o| o.uid == uid),
        |jobs| jobs.sort_by_key(|j| std::cmp::Reverse(j.metadata.creation_timestamp.as_ref().map(|t| t.0))),
    );
    section(ui, &format!("Jobs ({})", jobs.len()), p);
    egui::Grid::new("jobs")
        .num_columns(3)
        .striped(true)
        .spacing([16.0, 4.0])
        .show(ui, |ui| {
            for job in jobs.iter() {
                if link(ui, util::name(job), p) {
                    actions.push(Action::Select(ObjRef::new(
                        "Job.batch",
                        util::namespace(job),
                        util::name(job),
                    )));
                }
                ui.label(util::age(job));
                let done = util::i64_at(job, "/status/succeeded").unwrap_or(0);
                let failed = util::i64_at(job, "/status/failed").unwrap_or(0);
                let (text, h) = if failed > 0 {
                    ("Failed", Health::Error)
                } else if done > 0 {
                    ("Complete", Health::Ok)
                } else {
                    ("Running", Health::Pending)
                };
                ui.label(RichText::new(text).color(p.health(h)));
                ui.end_row();
            }
        });
}

fn service(
    ui: &mut egui::Ui,
    conn: &Arc<Connection>,
    obj: &DynamicObject,
    p: &Palette,
    forwards: &[Forward],
    actions: &mut Vec<Action>,
) {
    let ns = util::namespace(obj).to_string();
    let name = util::name(obj).to_string();
    super::card_rows(ui, p, |ui| {
        let sel = util::selector_text(util::get(obj, "/spec/selector"));
        if !sel.is_empty() {
            super::kv_row(ui, "Selector", p, |ui| {
                chips(ui, sel.split(", "), p.muted);
            });
        }
        kv(ui, "Type", str_at(obj, "/spec/type"), p);
        kv(ui, "Session Affinity", str_at(obj, "/spec/sessionAffinity"), p);
        let ips: Vec<&str> = arr_at(obj, "/spec/clusterIPs")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        kv(ui, "Cluster IPs", ips.join(", "), p);
        let lb: Vec<String> = arr_at(obj, "/status/loadBalancer/ingress")
            .iter()
            .map(|i| format!("{}{}", vstr(i, "/ip"), vstr(i, "/hostname")))
            .collect();
        if !lb.is_empty() {
            kv(ui, "Load Balancer", lb.join(", "), p);
        }
        super::kv_row(ui, "Ports", p, |ui| {
            ui.vertical(|ui| {
                for port in arr_at(obj, "/spec/ports") {
                    let n = vi64(port, "/port").unwrap_or(0) as u16;
                    ui.horizontal_wrapped(|ui| {
                        let target = port
                            .get("targetPort")
                            .map(|t| t.to_string().trim_matches('"').to_string())
                            .unwrap_or_default();
                        let pname = vstr(port, "/name");
                        ui.label(format!(
                            "{}{n}->{target}/{}",
                            if pname.is_empty() {
                                String::new()
                            } else {
                                format!("{pname}: ")
                            },
                            vstr(port, "/protocol")
                        ));
                        forward_button(ui, Target::Service, &ns, &name, n, forwards, &conn.entry.id, p, actions);
                    });
                }
            });
        });
    });
    if let Some(ep) = conn.store("Endpoints").and_then(|s| s.get(&ns, &name)) {
        section(ui, "Endpoints", p);
        for subset in arr_at(&ep, "/subsets") {
            for (label, ptr) in [("Ready", "/addresses"), ("Not ready", "/notReadyAddresses")] {
                let addrs = varr(subset, ptr);
                if addrs.is_empty() {
                    continue;
                }
                ui.label(RichText::new(label).color(p.muted));
                for a in addrs {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(vstr(a, "/ip")).monospace());
                        let target = vstr(a, "/targetRef/name");
                        if !target.is_empty() && link(ui, target, p) {
                            actions.push(Action::Select(ObjRef::new("Pod", &ns, target)));
                        }
                    });
                }
            }
        }
    }
}

fn node(ui: &mut egui::Ui, conn: &Connection, obj: &DynamicObject, p: &Palette, actions: &mut Vec<Action>) {
    let name = util::name(obj);
    super::card_rows(ui, p, |ui| {
        let status = columns::node_status(obj);
        super::kv_row(ui, "Status", p, |ui| {
            ui.label(RichText::new(&status).color(p.health(util::status_health(&status))));
        });
        let addrs: Vec<String> = arr_at(obj, "/status/addresses")
            .iter()
            .map(|a| format!("{}: {}", vstr(a, "/type"), vstr(a, "/address")))
            .collect();
        kv(ui, "Addresses", addrs.join("\n"), p);
        kv(ui, "Roles", columns::node_roles(obj), p);
        for (label, ptr) in [
            ("OS", "/status/nodeInfo/osImage"),
            ("Kernel", "/status/nodeInfo/kernelVersion"),
            ("Container Runtime", "/status/nodeInfo/containerRuntimeVersion"),
            ("Kubelet", "/status/nodeInfo/kubeletVersion"),
            ("Architecture", "/status/nodeInfo/architecture"),
        ] {
            kv(ui, label, str_at(obj, ptr), p);
        }
        kv(
            ui,
            "Capacity",
            format!(
                "CPU {} · Memory {} · Pods {}",
                str_at(obj, "/status/capacity/cpu"),
                util::fmt_bytes(util::bytes(str_at(obj, "/status/capacity/memory"))),
                str_at(obj, "/status/capacity/pods")
            ),
            p,
        );
        kv(
            ui,
            "Allocatable",
            format!(
                "CPU {} · Memory {} · Pods {}",
                str_at(obj, "/status/allocatable/cpu"),
                util::fmt_bytes(util::bytes(str_at(obj, "/status/allocatable/memory"))),
                str_at(obj, "/status/allocatable/pods")
            ),
            p,
        );
        let taints: Vec<String> = arr_at(obj, "/spec/taints")
            .iter()
            .map(|t| format!("{}={}:{}", vstr(t, "/key"), vstr(t, "/value"), vstr(t, "/effect")))
            .collect();
        if !taints.is_empty() {
            super::kv_row(ui, "Taints", p, |ui| {
                chips(ui, taints.iter().map(String::as_str), p.warning);
            });
        }
    });
    conditions(ui, obj, p);
    if let Some(u) = conn.metrics.read().unwrap().nodes.get(name) {
        let cap_cpu = util::cpu_millis(str_at(obj, "/status/allocatable/cpu"));
        let cap_mem = util::bytes(str_at(obj, "/status/allocatable/memory"));
        resources(
            ui,
            vec![
                Resource {
                    label: "CPU",
                    used: u.cpu,
                    scale: cap_cpu,
                    detail: format!("allocatable {}", util::fmt_cpu(cap_cpu)),
                    fmt: util::fmt_cpu,
                    color: p.accent,
                },
                Resource {
                    label: "Memory",
                    used: u.memory,
                    scale: cap_mem,
                    detail: format!("allocatable {}", util::fmt_bytes(cap_mem)),
                    fmt: util::fmt_bytes,
                    color: p.ok,
                },
            ],
            p,
        );
    }
    let pods = related(
        ui,
        conn,
        "Pod",
        obj,
        |pod| str_at(pod, "/spec/nodeName") == name,
        |pods| by_name(pods),
    );
    pod_table(ui, &pods, p, actions);
}

/// Key/value pairs as one card: each key over its value, set apart by a hairline.
fn data_card(
    ui: &mut egui::Ui,
    p: &Palette,
    items: impl Iterator<Item = (String, Option<String>)>,
    copy_scope: Option<(&str, &str, &str)>,
    mut action: impl FnMut(&mut egui::Ui, &str),
) {
    super::config_form::card_frame(p).show(ui, |ui| {
        ui.set_width(ui.available_width());
        for (n, (key, value)) in items.enumerate() {
            if n > 0 {
                let y = ui.cursor().top() + space::XS;
                ui.painter()
                    .hline(ui.max_rect().x_range(), y, Stroke::new(1.0, p.border));
                ui.add_space(space::M + space::XS);
            }
            ui.horizontal(|ui| {
                ui.add(egui::Label::new(RichText::new(&key).monospace().strong()).truncate());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| action(ui, &key));
            });
            ui.add_space(space::XS);
            egui::Frame::new()
                .fill(p.bg)
                .corner_radius(super::radius::M)
                .inner_margin(margin_xy(space::M, space::S))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    if let Some(scope) = copy_scope {
                        ui.horizontal_top(|ui| {
                            let width =
                                (ui.available_width() - 2.0 * super::size::CONTROL - ui.spacing().item_spacing.x)
                                    .max(0.0);
                            ui.allocate_ui_with_layout(
                                egui::vec2(width, super::size::CONTROL_S),
                                Layout::top_down(Align::Min),
                                |ui| {
                                    ui.set_width(width);
                                    match value.as_deref() {
                                        Some("") => {
                                            ui.label(RichText::new("empty").italics().color(p.muted));
                                        }
                                        Some(text) => {
                                            ui.add(
                                                egui::Label::new(RichText::new(text).monospace().size(super::text::S))
                                                    .wrap()
                                                    .selectable(true),
                                            );
                                        }
                                        None => {}
                                    }
                                },
                            );
                            let id = egui::Id::unique(("configmap-copied", scope, &key));
                            let now = ui.input(|input| input.time);
                            let copied = ui
                                .data(|data| data.get_temp::<f64>(id))
                                .is_some_and(|until| now < until);
                            let clicked = if copied {
                                ui.add_sized(
                                    [2.0 * super::size::CONTROL, super::size::CONTROL_S],
                                    egui::Button::new(RichText::new("Copied").size(11.0).color(p.ok)).frame(false),
                                )
                                .clicked()
                            } else {
                                ui.allocate_ui_with_layout(
                                    egui::vec2(2.0 * super::size::CONTROL, super::size::CONTROL_S),
                                    Layout::right_to_left(Align::Center),
                                    |ui| super::icon_button(ui, super::Icon::Copy, "Copy value", p).clicked(),
                                )
                                .inner
                            };
                            if clicked {
                                ui.ctx().copy_text(value.as_deref().unwrap_or_default().to_owned());
                                ui.data_mut(|data| data.insert_temp(id, now + 2.0));
                                ui.ctx().request_repaint();
                                ui.ctx().request_repaint_after(std::time::Duration::from_secs(2));
                            }
                        });
                    } else {
                        match value.as_deref() {
                            Some("") => {
                                ui.label(RichText::new("empty").italics().color(p.muted));
                            }
                            Some(text) => {
                                ui.add(
                                    egui::Label::new(RichText::new(text).monospace().size(super::text::S))
                                        .selectable(true),
                                );
                            }
                            None => {
                                ui.label(RichText::new("••••••••").color(p.muted));
                            }
                        }
                    }
                });
        }
    });
}

fn config_map(ui: &mut egui::Ui, obj: &DynamicObject, p: &Palette) {
    let Some(data) = util::get(obj, "/data").and_then(Value::as_object) else {
        return;
    };
    section(ui, &format!("Data  ·  {}", data.len()), p);
    data_card(
        ui,
        p,
        data.iter()
            .map(|(k, v)| (k.clone(), Some(v.as_str().unwrap_or_default().to_string()))),
        Some((
            obj.metadata.namespace.as_deref().unwrap_or_default(),
            obj.metadata.name.as_deref().unwrap_or_default(),
            obj.metadata.uid.as_deref().unwrap_or_default(),
        )),
        |_, _| {},
    );
    ui.add_space(space::S);
    ui.label(
        RichText::new("Use Edit to change these values.")
            .color(p.muted)
            .size(12.0),
    );
}

fn secret(ui: &mut egui::Ui, view: &mut ClusterView, obj: &DynamicObject, p: &Palette) {
    super::card_rows(ui, p, |ui| {
        kv(ui, "Type", str_at(obj, "/type"), p);
    });
    let Some(data) = util::get(obj, "/data").and_then(Value::as_object) else {
        return;
    };
    section(ui, &format!("Data  ·  {}", data.len()), p);
    secret_data(ui, &mut view.details_view.revealed, "", data, p);
}

/// A secret's keys, each hidden until its Show button is pressed. `scope` keeps the keys of one
/// secret apart from another's in the set of shown values.
fn secret_data(
    ui: &mut egui::Ui,
    revealed: &mut BTreeSet<String>,
    scope: &str,
    data: &serde_json::Map<String, Value>,
    p: &Palette,
) {
    let items: Vec<(String, Option<String>)> = data
        .iter()
        .map(|(k, v)| {
            let shown = revealed.contains(&format!("{scope}{k}")).then(|| {
                base64::engine::general_purpose::STANDARD
                    .decode(v.as_str().unwrap_or_default())
                    .map(|b| String::from_utf8_lossy(&b).into_owned())
                    .unwrap_or_else(|_| "(not valid base64)".into())
            });
            (k.clone(), shown)
        })
        .collect();
    data_card(ui, p, items.into_iter(), None, |ui, key| {
        let id = format!("{scope}{key}");
        let shown = revealed.contains(&id);
        if ui
            .add(super::Button::new(if shown { "Hide" } else { "Show" }, p))
            .clicked()
        {
            if shown {
                revealed.remove(&id);
            } else {
                revealed.insert(id);
            }
        }
    });
}

/// The config maps a workload reads, each with how it is used and what it holds.
fn used_config_maps(
    ui: &mut egui::Ui,
    conn: &Connection,
    obj: &DynamicObject,
    refs: &[Reference],
    p: &Palette,
    actions: &mut Vec<Action>,
) {
    for r in refs {
        used_object(ui, conn, "ConfigMap", obj, r, p, actions, |ui, found| {
            let data = util::get(found, "/data").and_then(Value::as_object);
            let binary = util::get(found, "/binaryData")
                .and_then(Value::as_object)
                .map_or(0, |m| m.len());
            match data {
                Some(data) if !data.is_empty() => data_card(
                    ui,
                    p,
                    data.iter()
                        .map(|(k, v)| (k.clone(), Some(v.as_str().unwrap_or_default().to_string()))),
                    None,
                    |_, _| {},
                ),
                _ => {
                    ui.label(RichText::new("No text data").color(p.muted));
                }
            }
            if binary > 0 {
                ui.add_space(space::XS);
                ui.label(
                    RichText::new(format!("and {binary} binary value(s)"))
                        .color(p.muted)
                        .size(12.0),
                );
            }
        });
    }
}

/// The secrets a workload reads. Values stay hidden until shown, one by one.
fn used_secrets(
    ui: &mut egui::Ui,
    view: &mut ClusterView,
    conn: &Connection,
    obj: &DynamicObject,
    refs: &[Reference],
    p: &Palette,
    actions: &mut Vec<Action>,
) {
    let revealed = &mut view.details_view.revealed;
    for r in refs {
        let scope = format!("{}/", r.name);
        used_object(ui, conn, "Secret", obj, r, p, actions, |ui, found| {
            match util::get(found, "/data").and_then(Value::as_object) {
                Some(data) if !data.is_empty() => secret_data(ui, revealed, &scope, data, p),
                _ => {
                    ui.label(RichText::new("No data").color(p.muted));
                }
            }
        });
    }
}

/// One referenced object: its name (a link to open it), how the workload uses it, then `body`
/// with the object itself, or a note when it is missing.
#[allow(clippy::too_many_arguments)]
fn used_object(
    ui: &mut egui::Ui,
    conn: &Connection,
    key: &str,
    owner: &DynamicObject,
    r: &Reference,
    p: &Palette,
    actions: &mut Vec<Action>,
    body: impl FnOnce(&mut egui::Ui, &DynamicObject),
) {
    let namespace = util::namespace(owner);
    ui.add_space(space::L);
    let heading = RichText::new(&r.name).monospace().strong().color(p.accent);
    if ui
        .add(egui::Label::new(heading).sense(egui::Sense::click()).truncate())
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
    {
        actions.push(Action::Select(ObjRef::new(key, namespace, &r.name)));
    }
    chips(ui, r.uses.iter().map(String::as_str), p.muted);
    ui.add_space(space::S);
    let store = conn.store(key);
    match store.as_ref().and_then(|s| s.get(namespace, &r.name)) {
        Some(found) => body(ui, &found),
        None => {
            let loading = store
                .as_ref()
                .is_some_and(|s| s.read().state == crate::k8s::store::StoreState::Loading);
            let note = if loading {
                "Loading…".to_string()
            } else {
                format!("Not found in {namespace}")
            };
            ui.label(RichText::new(note).color(if loading { p.muted } else { p.warning }));
        }
    }
}

/// An Ingress's backend as `service:port`, or the resource it points at.
fn ingress_backend(backend: &Value) -> String {
    if let Some(service) = backend.get("service") {
        let port = service
            .pointer("/port/number")
            .map(|n| n.to_string())
            .unwrap_or_else(|| vstr(service, "/port/name").to_string());
        format!("{}:{port}", vstr(service, "/name"))
    } else if backend.get("resource").is_some() {
        format!(
            "{} {}",
            vstr(backend, "/resource/kind"),
            vstr(backend, "/resource/name")
        )
    } else {
        String::new()
    }
}

fn ingress(ui: &mut egui::Ui, obj: &DynamicObject, p: &Palette, actions: &mut Vec<Action>) {
    let class = match str_at(obj, "/spec/ingressClassName") {
        "" => obj
            .metadata
            .annotations
            .as_ref()
            .and_then(|a| a.get("kubernetes.io/ingress.class").map(String::as_str))
            .unwrap_or(""),
        class => class,
    };
    let addresses: Vec<&str> = arr_at(obj, "/status/loadBalancer/ingress")
        .iter()
        .map(|a| {
            if vstr(a, "/ip").is_empty() {
                vstr(a, "/hostname")
            } else {
                vstr(a, "/ip")
            }
        })
        .filter(|a| !a.is_empty())
        .collect();
    let default_backend = obj
        .data
        .pointer("/spec/defaultBackend")
        .map(ingress_backend)
        .unwrap_or_default();
    let tls = arr_at(obj, "/spec/tls");
    let tls_hosts: BTreeSet<&str> = tls
        .iter()
        .flat_map(|t| varr(t, "/hosts").iter().filter_map(Value::as_str))
        .collect();
    super::card_rows(ui, p, |ui| {
        kv(ui, "Class", if class.is_empty() { "–" } else { class }, p);
        if !addresses.is_empty() {
            super::kv_row(ui, "Load Balancer", p, |ui| {
                for address in &addresses {
                    ui.add(egui::Label::new(*address).wrap().selectable(true));
                }
            });
        }
        if !default_backend.is_empty() {
            kv(ui, "Default Backend", default_backend, p);
        }
        for t in tls {
            let hosts: Vec<&str> = varr(t, "/hosts").iter().filter_map(Value::as_str).collect();
            let secret = vstr(t, "/secretName");
            super::kv_row(ui, "TLS", p, |ui| {
                if !hosts.is_empty() {
                    chips(ui, hosts.iter().copied(), p.ok);
                }
                if !secret.is_empty() {
                    ui.label(RichText::new(format!("secret {secret}")).size(12.0).color(p.muted));
                }
            });
        }
    });

    let rules = arr_at(obj, "/spec/rules");
    let paths: usize = rules.iter().map(|r| varr(r, "/http/paths").len().max(1)).sum();
    if paths == 0 {
        return;
    }
    section(ui, &format!("Rules ({paths})"), p);
    super::card_rows(ui, p, |ui| {
        for rule in rules {
            let host = vstr(rule, "/host");
            let rule_paths = varr(rule, "/http/paths");
            let scheme = if tls_hosts.contains(host) { "https" } else { "http" };
            let shown_host = if host.is_empty() { "*" } else { host };
            if rule_paths.is_empty() {
                super::row_break(ui, p);
                ui.label(shown_host);
            }
            for path in rule_paths {
                super::row_break(ui, p);
                let route = vstr(path, "/path");
                let url = format!("{scheme}://{shown_host}{}", if route.is_empty() { "/" } else { route });
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = space::XXS;
                    if host.is_empty() {
                        ui.add(egui::Label::new(&url).truncate());
                    } else if link(ui, &url, p) {
                        actions.push(Action::OpenUrl(url.clone()));
                    }
                    let kind = vstr(path, "/pathType");
                    let backend = path.get("backend").map(ingress_backend).unwrap_or_default();
                    let detail = match (backend.is_empty(), kind.is_empty()) {
                        (false, false) => format!("› {backend}  ·  {kind}"),
                        (false, true) => format!("› {backend}"),
                        (true, false) => kind.to_string(),
                        (true, true) => String::new(),
                    };
                    if !detail.is_empty() {
                        ui.add(egui::Label::new(RichText::new(detail).size(12.0).color(p.muted)).truncate());
                    }
                });
            }
        }
    });
}

/// An Istio VirtualService: who it answers for, then each route as what it matches and where the
/// traffic goes.
fn virtual_service(ui: &mut egui::Ui, obj: &DynamicObject, p: &Palette) {
    let strings = |ptr: &str| -> Vec<&str> { arr_at(obj, ptr).iter().filter_map(Value::as_str).collect() };
    let (hosts, gateways) = (strings("/spec/hosts"), strings("/spec/gateways"));
    if !hosts.is_empty() || !gateways.is_empty() {
        super::card_rows(ui, p, |ui| {
            if !hosts.is_empty() {
                super::kv_row(ui, "Hosts", p, |ui| chips(ui, hosts.iter().copied(), p.accent));
            }
            if !gateways.is_empty() {
                super::kv_row(ui, "Gateways", p, |ui| chips(ui, gateways.iter().copied(), p.muted));
            }
        });
    }
    for (title, ptr) in [
        ("HTTP routes", "/spec/http"),
        ("TLS routes", "/spec/tls"),
        ("TCP routes", "/spec/tcp"),
    ] {
        let routes = arr_at(obj, ptr);
        if routes.is_empty() {
            continue;
        }
        section(ui, &format!("{title} ({})", routes.len()), p);
        for (i, route) in routes.iter().enumerate() {
            if i > 0 {
                ui.add_space(space::S);
            }
            super::card_rows(ui, p, |ui| {
                let name = vstr(route, "/name");
                if !name.is_empty() {
                    kv(ui, "Name", name, p);
                }
                let matches: Vec<String> = varr(route, "/match").iter().map(match_text).collect();
                let matches = if matches.is_empty() {
                    "any request".to_string()
                } else {
                    matches.join("\n")
                };
                super::kv_row(ui, "Match", p, |ui| {
                    ui.add(egui::Label::new(mono_job(&matches, p.text)).wrap());
                });
                if let Some(redirect) = route.get("redirect") {
                    let to = format!("{}{}", vstr(redirect, "/authority"), vstr(redirect, "/uri"));
                    kv(ui, "Redirect", to, p);
                }
                let destinations = varr(route, "/route");
                if !destinations.is_empty() {
                    super::kv_row(ui, "Route to", p, |ui| {
                        for d in destinations {
                            ui.add(egui::Label::new(mono_job(&destination_text(d), p.accent)).wrap());
                        }
                    });
                }
            });
        }
    }
    if let Some(Value::Object(_)) = obj.data.get("status") {
        conditions(ui, obj, p);
    }
}

/// One `match` entry of a route, e.g. `prefix /api · GET · header x-env=dev`.
fn match_text(m: &Value) -> String {
    let mut parts = Vec::new();
    for kind in ["exact", "prefix", "regex"] {
        let v = vstr(m, &format!("/uri/{kind}"));
        if !v.is_empty() {
            parts.push(format!("{kind} {v}"));
        }
    }
    for field in ["method", "authority", "scheme"] {
        for kind in ["exact", "prefix", "regex"] {
            let v = vstr(m, &format!("/{field}/{kind}"));
            if !v.is_empty() {
                parts.push(format!("{field} {kind} {v}"));
            }
        }
    }
    if let Some(Value::Object(headers)) = m.get("headers") {
        for (name, rule) in headers {
            let value = ["exact", "prefix", "regex"]
                .iter()
                .find_map(|k| rule.get(k).and_then(Value::as_str))
                .unwrap_or("");
            parts.push(format!("header {name}={value}"));
        }
    }
    let port = vi64(m, "/port");
    if let Some(port) = port {
        parts.push(format!("port {port}"));
    }
    if parts.is_empty() {
        "any request".to_string()
    } else {
        parts.join(" · ")
    }
}

/// One `route` destination: `host:port subset (weight%)`.
fn destination_text(d: &Value) -> String {
    let mut text = vstr(d, "/destination/host").to_string();
    if let Some(port) = vi64(d, "/destination/port/number") {
        text.push_str(&format!(":{port}"));
    }
    let subset = vstr(d, "/destination/subset");
    if !subset.is_empty() {
        text.push_str(&format!(" {subset}"));
    }
    if let Some(weight) = vi64(d, "/weight") {
        text.push_str(&format!(" ({weight}%)"));
    }
    text
}

fn event(ui: &mut egui::Ui, obj: &DynamicObject, p: &Palette) {
    super::card_rows(ui, p, |ui| {
        kv(ui, "Message", str_at(obj, "/message"), p);
        kv(ui, "Reason", str_at(obj, "/reason"), p);
        kv(ui, "Type", str_at(obj, "/type"), p);
        kv(
            ui,
            "Involved Object",
            format!(
                "{} {}/{}",
                str_at(obj, "/involvedObject/kind"),
                str_at(obj, "/involvedObject/namespace"),
                str_at(obj, "/involvedObject/name")
            ),
            p,
        );
        kv(
            ui,
            "Source",
            format!("{} {}", str_at(obj, "/source/component"), str_at(obj, "/source/host")),
            p,
        );
        kv(ui, "First Seen", util::ago(str_at(obj, "/firstTimestamp")), p);
        kv(ui, "Last Seen", util::ago(columns::event_time(obj)), p);
        kv(ui, "Count", util::i64_at(obj, "/count").unwrap_or(1).to_string(), p);
    });
}

fn volume(ui: &mut egui::Ui, obj: &DynamicObject, p: &Palette) {
    super::card_rows(ui, p, |ui| {
        let status = str_at(obj, "/status/phase");
        super::kv_row(ui, "Status", p, |ui| {
            ui.label(RichText::new(status).color(p.health(util::status_health(status))));
        });
        kv(ui, "Storage Class", str_at(obj, "/spec/storageClassName"), p);
        let modes: Vec<&str> = arr_at(obj, "/spec/accessModes")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        kv(ui, "Access Modes", modes.join(", "), p);
        let cap = str_at(obj, "/status/capacity/storage");
        let cap = if cap.is_empty() {
            str_at(obj, "/spec/capacity/storage")
        } else {
            cap
        };
        kv(ui, "Capacity", cap, p);
        let vol = str_at(obj, "/spec/volumeName");
        if !vol.is_empty() {
            kv(ui, "Volume", vol, p);
        }
        let claim = str_at(obj, "/spec/claimRef/name");
        if !claim.is_empty() {
            kv(
                ui,
                "Claim",
                format!("{}/{claim}", str_at(obj, "/spec/claimRef/namespace")),
                p,
            );
        }
        kv(
            ui,
            "Reclaim Policy",
            str_at(obj, "/spec/persistentVolumeReclaimPolicy"),
            p,
        );
    });
}

fn events(ui: &mut egui::Ui, conn: &Connection, key: &str, obj: &DynamicObject, p: &Palette) {
    let uid = util::uid(obj);
    // By the kind's key, not the object's own type: objects of a watch's first list carry none.
    if uid.is_empty() || key == "Event" {
        return;
    }
    let evs = related(
        ui,
        conn,
        "Event",
        obj,
        |e| str_at(e, "/involvedObject/uid") == uid,
        |evs| evs.sort_by_cached_key(|e| util::newest_first(columns::event_time(e))),
    );
    section(ui, "Events", p);
    if evs.is_empty() {
        ui.label(RichText::new("No events").color(p.muted));
        return;
    }
    for e in evs.iter().take(30) {
        let warning = str_at(e, "/type") == "Warning";
        egui::Frame::new()
            .fill(p.tint(p.text, p.panel, 0.03))
            .stroke(Stroke::new(
                1.0,
                if warning {
                    p.warning.gamma_multiply(0.6)
                } else {
                    p.border
                },
            ))
            .corner_radius(super::radius::L)
            .inner_margin(margin_xy(space::M, space::S))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(str_at(e, "/reason")).semibold().color(if warning {
                        p.warning
                    } else {
                        p.text
                    }));
                    ui.label(
                        RichText::new(format!(
                            "{} ago · ×{}",
                            util::ago(columns::event_time(e)),
                            util::i64_at(e, "/count").unwrap_or(1)
                        ))
                        .color(p.muted)
                        .size(12.0),
                    );
                });
                ui.add(egui::Label::new(str_at(e, "/message")).wrap());
            });
        ui.add_space(space::XS);
    }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn related_objects_are_gathered_again_only_when_the_subject_changes() {
        let conn = crate::demo::connection(egui::Context::default()).unwrap();
        let pod = kube::api::ApiResource::erase::<k8s_openapi::api::core::v1::Pod>(&());
        let mut subject = DynamicObject::new("web", &pod);
        let ctx = egui::Context::default();
        let mut gathered = 0;
        for version in ["1", "1", "2"] {
            subject.metadata.resource_version = Some(version.into());
            let mut output = ctx.run_ui(Default::default(), |ui| {
                let pods = related(ui, &conn, "Pod", &subject, |_| true, |_| gathered += 1);
                assert!(!pods.is_empty());
            });
            output.textures_delta.clear();
        }
        assert_eq!(gathered, 2);
    }

    use super::*;

    /// Runs one frame `dt` seconds after the previous one, and reads the slide if the drawer is open.
    struct Frames {
        ctx: egui::Context,
        time: f64,
    }

    impl Frames {
        fn new() -> Self {
            Self {
                ctx: egui::Context::default(),
                time: 0.0,
            }
        }

        fn frame(&mut self, open: bool) -> Option<f32> {
            self.time += 0.05;
            let input = egui::RawInput {
                time: Some(self.time),
                ..Default::default()
            };
            let mut slide = None;
            let mut output = self.ctx.run_ui(input, |ui| {
                if open {
                    slide = Some(slide_in(ui.ctx(), egui::Id::unique("drawer")));
                }
            });
            output.textures_delta.clear();
            slide
        }
    }

    #[test]
    fn the_drawer_slides_in_from_off_screen_and_then_stays() {
        let mut f = Frames::new();
        let first = f.frame(true).unwrap();
        assert!(first < 0.05, "starts off screen, was {first}");
        let mut last = first;
        for _ in 0..10 {
            let now = f.frame(true).unwrap();
            assert!(now >= last, "never moves back");
            last = now;
        }
        assert_eq!(last, 1.0, "ends in place");
        assert_eq!(f.frame(true), Some(1.0), "does not replay while open");
    }

    #[test]
    fn it_slides_in_again_after_being_closed() {
        let mut f = Frames::new();
        for _ in 0..10 {
            f.frame(true);
        }
        assert_eq!(f.frame(true), Some(1.0));
        f.frame(false);
        f.frame(false);
        assert!(f.frame(true).unwrap() < 0.05);
        let mid = f.frame(true).unwrap();
        assert!(mid > 0.0 && mid < 1.0, "part way after one frame, was {mid}");
    }

    fn obj_with_owner(kind: &str, name: &str) -> DynamicObject {
        serde_json::from_value(serde_json::json!({
            "apiVersion": "v1",
            "kind": "Pod",
            "metadata": {
                "name": "sample",
                "namespace": "default",
                "ownerReferences": [{
                    "apiVersion": "apps/v1",
                    "kind": kind,
                    "name": name,
                    "uid": "uid-1",
                    "controller": true
                }]
            }
        }))
        .unwrap()
    }

    #[test]
    fn pod_deployment_resolves_through_replicaset() {
        let pod = obj_with_owner("ReplicaSet", "web-7d9f8c");
        let rs = Arc::new(obj_with_owner("Deployment", "web"));
        assert_eq!(
            resolve_pod_deployment(&pod, |n| (n == "web-7d9f8c").then(|| rs.clone()), |_| false),
            Some("web".to_string())
        );
    }

    #[test]
    fn pod_deployment_ignores_standalone_replicaset() {
        let pod = obj_with_owner("ReplicaSet", "web-7d9f8c");
        let rs: Arc<DynamicObject> = Arc::new(
            serde_json::from_value(serde_json::json!({
                "apiVersion": "apps/v1",
                "kind": "ReplicaSet",
                "metadata": { "name": "web-7d9f8c", "namespace": "default" }
            }))
            .unwrap(),
        );
        assert_eq!(resolve_pod_deployment(&pod, |_| Some(rs.clone()), |_| true), None);
    }

    #[test]
    fn pod_deployment_falls_back_when_replicaset_missing_only_if_deployment_exists() {
        let pod = obj_with_owner("ReplicaSet", "web-7d9f8c");
        assert_eq!(
            resolve_pod_deployment(&pod, |_| None, |name| name == "web"),
            Some("web".to_string())
        );
        assert_eq!(resolve_pod_deployment(&pod, |_| None, |_| false), None);
    }

    #[test]
    fn pod_deployment_handles_direct_owner_and_other_kinds() {
        let direct = obj_with_owner("Deployment", "api");
        assert_eq!(
            resolve_pod_deployment(&direct, |_| None, |_| false),
            Some("api".to_string())
        );
        let ds = obj_with_owner("DaemonSet", "node-exporter");
        assert_eq!(resolve_pod_deployment(&ds, |_| None, |_| true), None);
    }

    #[test]
    fn hpa_advisor_recommends_higher_cpu_request_for_min_pods() {
        let hpa: DynamicObject = serde_json::from_value(serde_json::json!({
            "apiVersion": "autoscaling/v2",
            "kind": "HorizontalPodAutoscaler",
            "metadata": {"name": "user-profile-service", "namespace": "tagthai-prd-v2"},
            "spec": {
                "minReplicas": 2,
                "maxReplicas": 5,
                "metrics": [{
                    "type": "Resource",
                    "resource": {
                        "name": "cpu",
                        "target": {"type": "Utilization", "averageUtilization": 80}
                    }
                }]
            },
            "status": {
                "currentReplicas": 5,
                "desiredReplicas": 5,
                "currentMetrics": [{
                    "type": "Resource",
                    "resource": {
                        "name": "cpu",
                        "current": {"averageUtilization": 41, "averageValue": "25m", "value": "123m"}
                    }
                }],
                "conditions": [
                    {"type": "AbleToScale", "status": "True", "reason": "ScaleDownStabilized"},
                    {"type": "ScalingLimited", "status": "True", "reason": "TooManyReplicas"}
                ]
            }
        }))
        .unwrap();
        let wl: DynamicObject = serde_json::from_value(serde_json::json!({
            "apiVersion": "apps/v1",
            "kind": "Deployment",
            "metadata": {"name": "user-profile-service"},
            "spec": {
                "template": {
                    "spec": {
                        "containers": [
                            {"name": "service", "resources": {"requests": {"cpu": "50m"}}},
                            {"name": "cloud-sql-proxy", "resources": {"requests": {"cpu": "10m"}}}
                        ]
                    }
                }
            }
        }))
        .unwrap();

        let advice = build_hpa_advice(&hpa, Some(&wl));
        assert_eq!(advice.status, "Increase request");
        assert!(
            advice
                .items
                .iter()
                .any(|(k, v)| *k == "CPU request target" && v.contains("suggest 100m/pod")),
            "items were {:?}",
            advice.items
        );
        assert!(advice.notes.iter().any(|n| n.contains("TooManyReplicas")));
        assert!(advice.notes.iter().any(|n| n.contains("ScaleDownStabilized")));
        assert!(advice.notes.iter().any(|n| n.contains("ContainerResource")));
    }

    #[test]
    fn hpa_advisor_reports_healthy_when_standing_by_at_min_pods() {
        let hpa: DynamicObject = serde_json::from_value(serde_json::json!({
            "apiVersion": "autoscaling/v2",
            "kind": "HorizontalPodAutoscaler",
            "metadata": {"name": "auth-service"},
            "spec": {
                "minReplicas": 2,
                "maxReplicas": 5,
                "metrics": [{
                    "type": "Resource",
                    "resource": {
                        "name": "cpu",
                        "target": {"type": "Utilization", "averageUtilization": 80}
                    }
                }]
            },
            "status": {
                "currentReplicas": 2,
                "desiredReplicas": 2,
                "currentMetrics": [{
                    "type": "Resource",
                    "resource": {
                        "name": "cpu",
                        "current": {"averageUtilization": 10, "averageValue": "10m", "value": "20m"}
                    }
                }]
            }
        }))
        .unwrap();

        let advice = build_hpa_advice(&hpa, None);
        assert_eq!(advice.status, "Healthy at min");
        assert_eq!(advice.health, util::Health::Ok);
    }
}
