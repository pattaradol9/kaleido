//! The window's own titlebar. The native frame is off, so this bar carries the menus, the history
//! buttons, the drag area and the window controls, in the spirit of Lens' title bar.

use eframe::egui::{self, Align, Color32, Layout, Rect, Sense, Stroke, ViewportCommand};

use super::glyph::{self, Icon};
use super::{size, space};
use crate::app::Action;
use crate::theme::Palette;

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

/// macOS puts the window controls on the left, as round "traffic light" buttons.
const MAC_CONTROLS: bool = cfg!(target_os = "macos");
const LIGHT_DIAMETER: f32 = 12.0;
const LIGHT_GAP: f32 = 8.0;

/// How far the bar's content stays from the left end of the bar (and from the right end where the
/// window controls are on the left). The corner resize zones lie over the ends, and a drag zone
/// above a button takes its clicks, so the buttons start clear of them. A maximized window has no
/// such zones.
pub fn bar_inset(ctx: &egui::Context) -> f32 {
    if ctx.input(|i| i.viewport().maximized).unwrap_or(false) {
        space::XS
    } else {
        (RESIZE_CORNER_PX / ctx.pixels_per_point()).max(space::XS)
    }
}

/// Remembered when the window system takes the pointer for a move or a resize.
fn grab_id() -> egui::Id {
    egui::Id::new("window-grab")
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

pub fn show(root: &mut egui::Ui, can_back: bool, can_forward: bool, p: &Palette, actions: &mut Vec<Action>) {
    let ctx = root.ctx().clone();
    let maximized = ctx.input(|i| i.viewport().maximized).unwrap_or(false);
    let inset = bar_inset(&ctx);

    egui::Panel::top("titlebar")
        .exact_size(size::TITLE_BAR)
        .resizable(false)
        .frame(egui::Frame::new().fill(p.hotbar).inner_margin(egui::Margin {
            left: inset as i8,
            // The window controls on the right are small enough to sit close to the edge; the
            // corner's resize zone goes around them (see `resize_edges`).
            right: if MAC_CONTROLS { inset } else { CONTROLS_MARGIN } as i8,
            top: 0,
            bottom: 0,
        }))
        .show(root, |ui| {
            let bar = ui.max_rect();
            // Registered before the buttons, so each button takes its own clicks and the rest of
            // the bar drags the window.
            let drag = ui.interact(bar, ui.id().with("drag"), Sense::click_and_drag());
            if drag.double_clicked() {
                ctx.send_viewport_cmd(ViewportCommand::Maximized(!maximized));
            } else if drag.drag_started() {
                ctx.send_viewport_cmd(ViewportCommand::StartDrag);
                pointer_grabbed(&ctx);
            }

            ui.painter().text(
                bar.center(),
                egui::Align2::CENTER_CENTER,
                "Kaleido",
                egui::FontId::proportional(13.0),
                p.muted,
            );

            ui.horizontal_centered(|ui| {
                ui.spacing_mut().item_spacing.x = space::XS;
                if MAC_CONTROLS {
                    // Clear of the rounded window corner, if the inset has not done that already.
                    ui.add_space((space::M - inset).max(0.0));
                    traffic_lights(ui, maximized, actions);
                    ui.add_space(space::XS);
                } else {
                    app_menu(ui, p, actions);
                }
                if title_button(ui, Icon::ChevronLeft, "Back (Alt+Left)", can_back, p).clicked() {
                    actions.push(Action::Back);
                }
                if title_button(ui, Icon::ChevronRight, "Forward (Alt+Right)", can_forward, p).clicked() {
                    actions.push(Action::Forward);
                }

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if MAC_CONTROLS {
                        return;
                    }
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
                });
            });
        });
}

/// The in-window menu, for platforms without a menu bar of their own to put it in.
fn app_menu(ui: &mut egui::Ui, p: &Palette, actions: &mut Vec<Action>) {
    let menu = title_button(ui, Icon::Menu, "Menu", true, p);
    egui::Popup::menu(&menu).show(|ui| {
        ui.menu_button("File", |ui| {
            if ui.button("Add kubeconfig…").clicked() {
                actions.push(Action::AddKubeconfig);
                ui.close();
            }
            if ui.button("Preferences…").clicked() {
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

/// Close, minimize and zoom, in that order. Their symbols appear while the pointer is over the group.
fn traffic_lights(ui: &mut egui::Ui, maximized: bool, actions: &mut Vec<Action>) {
    let ctx = ui.ctx().clone();
    let lights = [
        (Color32::from_rgb(0xFF, 0x5F, 0x57), "Close (keeps running in the tray)"),
        (Color32::from_rgb(0xFE, 0xBC, 0x2E), "Minimize"),
        (
            Color32::from_rgb(0x28, 0xC8, 0x40),
            if maximized { "Restore" } else { "Zoom" },
        ),
    ];
    let size = egui::Vec2::splat(LIGHT_DIAMETER);
    let responses: Vec<egui::Response> = lights
        .iter()
        .map(|(_, tip)| {
            let (_, response) = ui.allocate_exact_size(size, Sense::click());
            ui.add_space(LIGHT_GAP - ui.spacing().item_spacing.x);
            response
                .on_hover_text(*tip)
                .on_hover_cursor(egui::CursorIcon::PointingHand)
        })
        .collect();
    let group_hovered = responses.iter().any(|r| r.hovered());
    let painter = ui.painter();
    for (index, ((color, _), response)) in lights.iter().zip(&responses).enumerate() {
        let c = response.rect.center();
        let fill = if response.is_pointer_button_down_on() {
            color.gamma_multiply(0.7)
        } else {
            *color
        };
        painter.circle_filled(c, LIGHT_DIAMETER / 2.0, fill);
        painter.circle_stroke(c, LIGHT_DIAMETER / 2.0, Stroke::new(0.5, Color32::from_black_alpha(60)));
        if group_hovered {
            let stroke = Stroke::new(1.2, Color32::from_black_alpha(160));
            let k = 2.6;
            match index {
                0 => {
                    painter.line_segment([c + egui::vec2(-k, -k), c + egui::vec2(k, k)], stroke);
                    painter.line_segment([c + egui::vec2(-k, k), c + egui::vec2(k, -k)], stroke);
                }
                1 => {
                    painter.hline(c.x - k - 0.5..=c.x + k + 0.5, c.y, stroke);
                }
                _ => {
                    painter.hline(c.x - k - 0.5..=c.x + k + 0.5, c.y, stroke);
                    painter.vline(c.x, c.y - k - 0.5..=c.y + k + 0.5, stroke);
                }
            }
        }
    }
    if responses[0].clicked() {
        actions.push(Action::CloseWindow);
    }
    if responses[1].clicked() {
        ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
    }
    if responses[2].clicked() {
        ctx.send_viewport_cmd(ViewportCommand::Maximized(!maximized));
    }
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
    if ctx.input(|i| i.viewport().maximized).unwrap_or(false) {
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
        egui::Id::new("window-outline"),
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
pub fn resize_edges(ctx: &egui::Context) {
    if ctx.input(|i| i.viewport().maximized).unwrap_or(false) {
        return;
    }
    use egui::{CursorIcon, ResizeDirection as Dir, pos2};
    let ppp = ctx.pixels_per_point();
    let (edge, corner) = (RESIZE_EDGE_PX / ppp, RESIZE_CORNER_PX / ppp);
    // Titlebar buttons start just below the top edge, and the strip above them takes their clicks:
    // along the top it is only as thick as the gap over the buttons plus a point.
    let top = edge.min((size::TITLE_BAR - BUTTON_SIZE.y) / 2.0 + 1.0);
    let r = ctx.content_rect();
    let (l, t, rt, b) = (r.left(), r.top(), r.right(), r.bottom());
    // The Close button is in the top-right corner: the corner resizes by its right side and by the
    // strip above it, and stops short of the button so that the button keeps its clicks.
    let side = edge.min(CONTROLS_MARGIN - 2.0);
    let above_controls = Rect::from_min_max(
        pos2(rt - corner, t),
        pos2(rt - side, t + ((size::TITLE_BAR - BUTTON_SIZE.y) / 2.0).min(edge)),
    );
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
            if MAC_CONTROLS {
                Rect::from_min_max(pos2(rt - corner, t), pos2(rt, t + corner))
            } else {
                // Down the right side of the Close button, which is in the corner.
                Rect::from_min_max(pos2(rt - side, t), pos2(rt, t + corner))
            },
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
    if !MAC_CONTROLS {
        edges.push((Dir::NorthEast, above_controls, CursorIcon::ResizeNeSw));
    }
    for (index, (dir, rect, cursor)) in edges.into_iter().enumerate() {
        if !rect.is_positive() {
            continue;
        }
        egui::Area::new(egui::Id::new(("window-resize", index)))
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
