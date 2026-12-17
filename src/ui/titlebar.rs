//! The window's own titlebar. The native frame is off, so this bar carries the menus, the history
//! buttons, the drag area and the window controls, in the spirit of Lens' title bar.

use std::collections::{BTreeMap, HashMap};

use eframe::egui::{self, Align, Color32, Layout, Rect, Sense, Stroke, ViewportCommand};

use super::glyph::{self, Icon};
use super::space;
use crate::app::Action;
use crate::settings::ClusterIcon;
use crate::theme::{self, Palette};

/// Width in physical pixels of the strip along each window edge that resizes the window. In
/// pixels, not points, so the target stays the same size however the interface is scaled.
pub const RESIZE_EDGE_PX: f32 = 8.0;
/// Side in physical pixels of the square at each corner that resizes the window diagonally. Larger
/// than the edge strip: a corner is the hardest place to hit, and the window's rounded corner
/// leaves its outermost pixels empty.
pub const RESIZE_CORNER_PX: f32 = 20.0;
/// Every titlebar button, the window controls included, is this size: smaller than the bar, and
/// centred in it, so that a hover fill stays clear of the window's edges.
const BUTTON_SIZE: egui::Vec2 = egui::vec2(28.0, 22.0);
const BUTTON_RADIUS: u8 = 6;
/// How far the window controls sit from the window's right edge.
const CONTROLS_MARGIN: f32 = space::S;
/// Corner radius of the window. Zero when maximized, since a maximized window fills the screen.
pub const WINDOW_RADIUS: u8 = 10;
/// Room at each end of the bar taken by its buttons: the history buttons (and the menu where the
/// platform has no menu bar of its own) on the left, the window controls on the right.
const BUTTONS_RESERVE: f32 = 3.0 * (BUTTON_SIZE.x + space::XS);
/// Size of the active cluster's icon next to the title, and the gap between them.
const ICON_SIZE: f32 = 20.0;
const ICON_GAP: f32 = space::S;

/// The cluster whose icon is shown beside the window title while a cluster screen is open.
pub struct TitleCluster<'a> {
    pub id: &'a str,
    pub textures: &'a HashMap<String, egui::TextureHandle>,
    pub icons: &'a BTreeMap<String, ClusterIcon>,
}

/// How wide the window's name may be drawn: the bar less the buttons at either end, so a long
/// cluster name is cut short of them instead of running under them.
fn title_width(bar_width: f32) -> f32 {
    (bar_width - 2.0 * BUTTONS_RESERVE).max(0.0)
}

/// macOS keeps its own frame — the rounded corners, the shadow, the resize edges and the window
/// controls — and the app moves those controls onto this bar (see `crate::window_controls`). So the
/// bar takes its height from them and leaves room for them on the left.
const NATIVE_FRAME: bool = cfg!(target_os = "macos");
/// Room between the lights and the history buttons. The reference apps keep the two groups close: the
/// buttons read as the next thing after the lights, not as a separate cluster.
#[cfg(target_os = "macos")]
const LIGHTS_TO_HISTORY: f32 = space::S + space::XXS;

/// macOS measures its window in AppKit points, one of which is `1 / zoom_factor` egui points; the
/// bar is drawn in egui points, so the two are converted at this one place.
#[cfg(target_os = "macos")]
fn native_to_egui(points: f32, ctx: &egui::Context) -> f32 {
    let zoom = ctx.zoom_factor();
    if zoom > 0.0 { points / zoom } else { points }
}

/// Height of the bar. On macOS it is the height the window controls are centred in, so the lights sit
/// exactly in its middle; everywhere else it is the app's own.
pub fn bar_height(_ctx: &egui::Context) -> f32 {
    #[cfg(target_os = "macos")]
    return native_to_egui(crate::window_controls::bar_height(), _ctx);

    #[cfg(not(target_os = "macos"))]
    super::size::TITLE_BAR
}

/// How far the bar's content stays from the left end of the bar (and from the right end where the
/// window controls are on the left). The corner resize zones lie over the ends, and a drag zone
/// above a button takes its clicks, so the buttons start clear of them. A maximized window has no
/// such zones.
pub fn bar_inset(ctx: &egui::Context) -> f32 {
    #[cfg(target_os = "macos")]
    return native_to_egui(crate::window_controls::lights_right() + LIGHTS_TO_HISTORY, ctx);

    #[cfg(not(target_os = "macos"))]
    if ctx.input(|i| i.viewport().maximized).unwrap_or(false) {
        space::XS
    } else {
        (RESIZE_CORNER_PX / ctx.pixels_per_point()).max(space::XS)
    }
}

/// Remembered when the window system takes the pointer for a move or a resize.
fn grab_id() -> egui::Id {
    egui::Id::unique("window-grab")
}

/// The window system takes the pointer for a move or a resize, and the app is not told when the
/// button is released.
fn pointer_grabbed(ctx: &egui::Context) {
    ctx.stop_dragging();
    ctx.data_mut(|d| d.insert_temp(grab_id(), true));
}

/// For [`eframe::App::raw_input_hook`]: reports the button released after a move or a resize that
/// the window system carried out. Without it egui keeps the button down, hovers nothing and shows
/// no hover colour on the window controls, until the next click.
pub fn release_after_grab(ctx: &egui::Context, raw_input: &mut egui::RawInput) {
    if !ctx.data_mut(|d| d.remove_temp::<bool>(grab_id())).unwrap_or(false) {
        return;
    }
    let (pos, down) = ctx.input(|i| (i.pointer.latest_pos(), i.pointer.any_down()));
    if let (Some(pos), true) = (pos, down) {
        // Ahead of the pointer moves of the same frame, which come after the release.
        raw_input.events.insert(
            0,
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: ctx.input(|i| i.modifiers),
            },
        );
    }
}

/// Draws the bar. `title` is what the window calls itself: the cluster on screen, or the app's own
/// name while none is open (see [`crate::app::App::title_name`]). When a cluster is open,
/// `cluster` provides its avatar so the titlebar shows the cluster's icon next to its name.
#[allow(clippy::too_many_arguments)]
pub fn show(
    root: &mut egui::Ui,
    title: &str,
    cluster: Option<TitleCluster<'_>>,
    can_back: bool,
    can_forward: bool,
    update: &crate::update::State,
    p: &Palette,
    actions: &mut Vec<Action>,
) {
    let ctx = root.ctx().clone();
    let maximized = ctx.input(|i| i.viewport().maximized).unwrap_or(false);
    // The system's window controls sit over this bar, so they are centred in it each frame before
    // anything is laid out: the system puts them back when the window changes screen. Where they
    // land is what the bar insets itself by.
    #[cfg(target_os = "macos")]
    crate::window_controls::place();
    let inset = bar_inset(&ctx);

    egui::Panel::top("titlebar")
        .exact_size(bar_height(&ctx))
        .resizable(false)
        .frame(egui::Frame::new().fill(p.hotbar).inner_margin(egui::Margin {
            left: inset as i8,
            // The window controls are small enough to sit close to the right edge; on the platforms
            // that draw them here, the corner's resize zone goes around them (see `resize_edges`).
            right: CONTROLS_MARGIN as i8,
            top: 0,
            bottom: 0,
        }))
        .show(root, |ui| {
            let bar = ui.max_rect();
            // Registered before the buttons, so each button takes its own clicks and the rest of
            // the bar drags the window.
            let drag = ui.interact(bar, ui.scope_id().with("drag"), Sense::click_and_drag());
            if drag.double_clicked() {
                ctx.send_viewport_cmd(ViewportCommand::Maximized(!maximized));
            } else if drag.drag_started() {
                ctx.send_viewport_cmd(ViewportCommand::StartDrag);
                pointer_grabbed(&ctx);
            }

            // The name (with the cluster's icon when a cluster is on screen) is centred in the
            // bar, on the same line as the buttons and the lights. It is semibold, and cut short
            // of the buttons at either end rather than run under them.
            let max_width = title_width(bar.width());
            let show_icon = cluster.is_some() && max_width >= ICON_SIZE;
            let text_max = if show_icon {
                (max_width - ICON_SIZE - ICON_GAP).max(0.0)
            } else {
                max_width
            };
            let title_color = if cluster.is_some() && ui.visuals().dark_mode {
                Color32::WHITE
            } else {
                p.muted
            };
            let mut job = egui::text::LayoutJob::simple_singleline(
                title.to_owned(),
                egui::FontId::new(super::text::M, theme::semibold()),
                title_color,
            );
            job.wrap = egui::text::TextWrapping::truncate_at_width(text_max);
            let galley = ui.painter().layout_job(job);
            if let Some(c) = cluster
                && show_icon
            {
                let has_text = text_max > 0.0 && galley.size().x > 0.0;
                let total_w = if has_text {
                    ICON_SIZE + ICON_GAP + galley.size().x
                } else {
                    ICON_SIZE
                };
                let start_x = bar.center().x - total_w / 2.0;
                let icon_rect = Rect::from_min_size(
                    egui::pos2(start_x, bar.center().y - ICON_SIZE / 2.0),
                    egui::vec2(ICON_SIZE, ICON_SIZE),
                );
                super::catalog::paint_avatar_at(ui, c.textures, c.icons, c.id, title, icon_rect);
                if has_text {
                    ui.painter().galley(
                        egui::pos2(start_x + ICON_SIZE + ICON_GAP, bar.center().y - galley.size().y / 2.0),
                        galley,
                        title_color,
                    );
                }
            } else {
                ui.painter().galley(
                    egui::pos2(
                        bar.center().x - galley.size().x / 2.0,
                        bar.center().y - galley.size().y / 2.0,
                    ),
                    galley,
                    title_color,
                );
            }
            // Announced, so the window's name can be read and picked out by tests.
            drag.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, ui.is_enabled(), title));

            ui.horizontal_centered(|ui| {
                ui.spacing_mut().item_spacing.x = space::XS;
                if !NATIVE_FRAME {
                    app_menu(ui, p, actions);
                }
                if title_button(ui, Icon::ChevronLeft, "Back (Alt+Left)", can_back, p).clicked() {
                    actions.push(Action::Back);
                }
                if title_button(ui, Icon::ChevronRight, "Forward (Alt+Right)", can_forward, p).clicked() {
                    actions.push(Action::Forward);
                }

                if NATIVE_FRAME {
                    // The window controls belong to the system and sit on the left here, so the
                    // change log takes the far right edge.
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        changelog_button(ui, p, actions);
                        update_button(ui, p, update, actions);
                    });
                    return;
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    // Window controls sit at the far right; the change log goes just before them.
                    if title_button(ui, Icon::Close, "Close (keeps running in the tray)", true, p).clicked() {
                        actions.push(Action::CloseWindow);
                    }
                    let (glyph, tip) = if maximized {
                        (Icon::Restore, "Restore")
                    } else {
                        (Icon::Maximize, "Maximize")
                    };
                    if title_button(ui, glyph, tip, true, p).clicked() {
                        ctx.send_viewport_cmd(ViewportCommand::Maximized(!maximized));
                    }
                    if title_button(ui, Icon::Minus, "Minimize", true, p).clicked() {
                        ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
                    }
                    changelog_button(ui, p, actions);
                    update_button(ui, p, update, actions);
                });
            });
        });
}

/// Opens the change log. Drawn last in a right-to-left row, so it sits beside the window controls.
fn changelog_button(ui: &mut egui::Ui, p: &Palette, actions: &mut Vec<Action>) {
    if title_button(ui, Icon::History, "Change log", true, p).clicked() {
        actions.push(Action::ShowChangelog);
    }
}

/// Offers the update when there is one, as a green arrow icon just left of the change log. It has
/// the same size as the other titlebar buttons and opens About, where the update is installed.
fn update_button(ui: &mut egui::Ui, p: &Palette, update: &crate::update::State, actions: &mut Vec<Action>) {
    let Some(tip) = update_label(update) else {
        return;
    };
    let (rect, response) = ui.allocate_exact_size(BUTTON_SIZE, Sense::click());
    let response = response
        .on_hover_text(tip)
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    if response.hovered() {
        ui.painter()
            .rect_filled(rect, BUTTON_RADIUS, p.tint(p.ok, p.hotbar, 0.24));
    }
    Icon::ArrowDownToLine.paint(ui.painter(), rect.center(), glyph::SIZE, p.ok);
    if response.clicked() {
        actions.push(Action::ShowAbout);
    }
}

/// The label of the update button, when there is an update to show.
fn update_label(update: &crate::update::State) -> Option<String> {
    use crate::update::State;
    match update {
        State::Available(r) => Some(format!("Update to {}", r.version)),
        State::Installing(r, _) => Some(format!("Installing {}…", r.version)),
        State::Installed(r, _) => Some(format!("Restart to {}", r.version)),
        _ => None,
    }
}

/// The in-window menu, for platforms without a menu bar of their own to put it in.
fn app_menu(ui: &mut egui::Ui, p: &Palette, actions: &mut Vec<Action>) {
    let menu = title_button(ui, Icon::Menu, "Menu", true, p);
    egui::Popup::menu(&menu).show(|ui| {
        ui.menu_button("File", |ui| {
            if ui.button("Add kubeconfig").clicked() {
                actions.push(Action::AddKubeconfig);
                ui.close();
            }
            if ui.button("Preferences").clicked() {
                actions.push(Action::ShowPreferences);
                ui.close();
            }
            ui.separator();
            if ui.button("Hide to tray").clicked() {
                actions.push(Action::HideWindow);
                ui.close();
            }
            if ui.button("Quit Kaleido").clicked() {
                actions.push(Action::Quit);
                ui.close();
            }
        });
        ui.menu_button("View", |ui| {
            if ui.button("Catalog").clicked() {
                actions.push(Action::ShowCatalog);
                ui.close();
            }
            if ui.button("Command palette").clicked() {
                actions.push(Action::CommandPalette);
                ui.close();
            }
        });
        ui.menu_button("Help", |ui| {
            if ui.button("About Kaleido").clicked() {
                actions.push(Action::ShowAbout);
                ui.close();
            }
        });
    });
}

/// Every titlebar button: the same size, hover fill and drawn glyph. The glyphs are shapes rather
/// than text because the bundled fonts lack several of the usual symbols.
fn title_button(ui: &mut egui::Ui, icon: Icon, tip: &str, enabled: bool, p: &Palette) -> egui::Response {
    bar_button(ui, BUTTON_SIZE, BUTTON_RADIUS, icon, tip, enabled, p)
}

fn bar_button(
    ui: &mut egui::Ui,
    size: egui::Vec2,
    radius: u8,
    icon: Icon,
    tip: &str,
    enabled: bool,
    p: &Palette,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let mut response = response.on_hover_text(tip);
    let enabled = enabled && ui.is_enabled();
    if enabled {
        response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    let closing = icon == Icon::Close;
    let hovered = enabled && response.hovered();
    if hovered {
        let fill = if closing { p.error } else { p.hover() };
        // Where the fill reaches the window's corner, `finish` rounds it with the window.
        ui.painter().rect_filled(rect, radius, fill);
    }
    let ink = match (enabled, hovered && closing) {
        (false, _) => p.muted.gamma_multiply(0.5),
        (true, true) => Color32::WHITE,
        (true, false) if hovered => p.text,
        (true, false) => p.muted,
    };
    icon.paint(ui.painter(), rect.center(), glyph::SIZE, ink);
    response
}

/// Rounds the window. Everything is painted square, so this runs once the frame is drawn: it
/// rewrites the shapes that reach a corner of the window, then outlines the rounded edge.
pub fn finish(ctx: &egui::Context, p: &Palette) {
    // The system rounds and outlines the window where it draws the frame, and shadows it too.
    if NATIVE_FRAME || ctx.input(|i| i.viewport().maximized).unwrap_or(false) {
        return;
    }
    let window = ctx.content_rect();
    let layers = [
        egui::LayerId::background(),
        egui::LayerId::new(egui::Order::Middle, super::details::area_id()),
    ];
    ctx.graphics_mut(|graphics| {
        for layer in layers {
            let Some(list) = graphics.get_mut(layer) else { continue };
            let count = list.all_entries().len();
            for index in 0..count {
                list.mutate_shape(egui::layers::ShapeIdx(index), |clipped| {
                    if let egui::Shape::Rect(rect) = &mut clipped.shape {
                        round_corners(rect, window, WINDOW_RADIUS);
                    }
                });
            }
        }
    });
    ctx.layer_painter(egui::LayerId::new(
        egui::Order::Foreground,
        egui::Id::unique("window-outline"),
    ))
    .rect_stroke(
        window.shrink(0.5),
        WINDOW_RADIUS,
        Stroke::new(1.0, p.border),
        egui::StrokeKind::Inside,
    );
}

/// Gives the corners of `shape` that sit on a corner of `window` the window's radius.
fn round_corners(shape: &mut egui::epaint::RectShape, window: Rect, radius: u8) {
    let r = shape.rect;
    let touches = |a: f32, b: f32| (a - b).abs() < 1.0;
    let (left, right) = (touches(r.left(), window.left()), touches(r.right(), window.right()));
    let (top, bottom) = (touches(r.top(), window.top()), touches(r.bottom(), window.bottom()));
    let c = &mut shape.corner_radius;
    if left && top {
        c.nw = radius;
    }
    if right && top {
        c.ne = radius;
    }
    if left && bottom {
        c.sw = radius;
    }
    if right && bottom {
        c.se = radius;
    }
}

/// Lets the user resize the window by its edges and corners, which the native frame used to do.
/// Where the system draws the frame it does this itself, so the zones are only set up without it.
pub fn resize_edges(ctx: &egui::Context) {
    if NATIVE_FRAME || ctx.input(|i| i.viewport().maximized).unwrap_or(false) {
        return;
    }
    use egui::{CursorIcon, ResizeDirection as Dir, pos2};
    let ppp = ctx.pixels_per_point();
    let (edge, corner) = (RESIZE_EDGE_PX / ppp, RESIZE_CORNER_PX / ppp);
    // Titlebar buttons start just below the top edge, and the strip above them takes their clicks:
    // along the top it is only as thick as the gap over the buttons, leaving room for the hit-test margin.
    let top = edge.min((bar_height(ctx) - BUTTON_SIZE.y) / 2.0 - 1.0);
    let r = ctx.content_rect();
    let (l, t, rt, b) = (r.left(), r.top(), r.right(), r.bottom());
    // The Close button is in the top-right corner: the corner resizes by its right side and by the
    // strip above it, and stops short of the button so that the button keeps its clicks.
    let side = edge.min(CONTROLS_MARGIN - 2.0);
    let above_controls = Rect::from_min_max(pos2(rt - corner, t), pos2(rt - side, t + top));
    let mut edges = vec![
        (
            Dir::North,
            Rect::from_min_max(pos2(l + corner, t), pos2(rt - corner, t + top)),
            CursorIcon::ResizeVertical,
        ),
        (
            Dir::South,
            Rect::from_min_max(pos2(l + corner, b - edge), pos2(rt - corner, b)),
            CursorIcon::ResizeVertical,
        ),
        (
            Dir::West,
            Rect::from_min_max(pos2(l, t + corner), pos2(l + edge, b - corner)),
            CursorIcon::ResizeHorizontal,
        ),
        (
            Dir::East,
            Rect::from_min_max(pos2(rt - edge, t + corner), pos2(rt, b - corner)),
            CursorIcon::ResizeHorizontal,
        ),
        (
            Dir::NorthWest,
            Rect::from_min_max(pos2(l, t), pos2(l + corner, t + corner)),
            CursorIcon::ResizeNwSe,
        ),
        (
            Dir::NorthEast,
            // Down the right side of the Close button, which is in the corner.
            Rect::from_min_max(pos2(rt - side, t), pos2(rt, t + corner)),
            CursorIcon::ResizeNeSw,
        ),
        (
            Dir::SouthWest,
            Rect::from_min_max(pos2(l, b - corner), pos2(l + corner, b)),
            CursorIcon::ResizeNeSw,
        ),
        (
            Dir::SouthEast,
            Rect::from_min_max(pos2(rt - corner, b - corner), pos2(rt, b)),
            CursorIcon::ResizeNwSe,
        ),
    ];
    edges.push((Dir::NorthEast, above_controls, CursorIcon::ResizeNeSw));
    for (index, (dir, rect, cursor)) in edges.into_iter().enumerate() {
        if !rect.is_positive() {
            continue;
        }
        egui::Area::new(egui::Id::unique(("window-resize", index)))
            .order(egui::Order::Foreground)
            .fixed_pos(rect.min)
            .constrain(false)
            .show(ctx, |ui| {
                let (_, response) = ui.allocate_exact_size(rect.size(), Sense::drag());
                // Judged by where the pointer is, not by `hovered` or `dragged`: once the window
                // system takes over the resize, egui never sees the button released, and would
                // keep this zone dragged, and the cursor a resize arrow, until the next click.
                let inside = ctx
                    .input(|i| i.pointer.hover_pos())
                    .is_some_and(|pos| rect.contains(pos));
                if inside {
                    ctx.set_cursor_icon(cursor);
                }
                if response.drag_started() {
                    ctx.send_viewport_cmd(ViewportCommand::BeginResize(dir));
                    pointer_grabbed(ctx);
                }
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cluster_name_is_white_on_dark_titlebar() {
        let ctx = egui::Context::default();
        ctx.set_visuals(egui::Visuals::dark());
        crate::theme::install_fonts(&ctx);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let cluster = TitleCluster {
                id: "dev",
                textures: &HashMap::new(),
                icons: &BTreeMap::new(),
            };
            show(
                ui,
                "test-cluster",
                Some(cluster),
                false,
                false,
                &Default::default(),
                &theme::THEMES[0].palette,
                &mut vec![],
            );
        });
        out.textures_delta.clear();
        assert!(out.shapes.iter().any(|s| matches!(&s.shape,egui::Shape::Text(t)
            if t.galley.text()=="test-cluster" && t.galley.job.sections[0].format.color==Color32::WHITE)));
    }
}
