//! The window's own titlebar. The native frame is off, so this bar carries the menus, the history
//! buttons, the drag area and the window controls, in the spirit of Lens' title bar.

use eframe::egui::{self, Align, Color32, Layout, Pos2, Rect, Sense, Stroke, ViewportCommand};

use super::{margin_xy, size, space};
use crate::app::Action;
use crate::theme::Palette;

/// Width of the strip along each window edge that resizes the window.
const EDGE: f32 = 4.0;
/// Every titlebar button is this size, smaller than the bar, and sits centred in it.
const BUTTON_SIZE: egui::Vec2 = egui::vec2(36.0, 28.0);
const BUTTON_RADIUS: u8 = 6;
/// Corner radius of the window. Zero when maximized, since a maximized window fills the screen.
pub const WINDOW_RADIUS: u8 = 10;

pub fn show(root: &mut egui::Ui, can_back: bool, can_forward: bool, p: &Palette, actions: &mut Vec<Action>) {
    let ctx = root.ctx().clone();
    let maximized = ctx.input(|i| i.viewport().maximized).unwrap_or(false);

    egui::Panel::top("titlebar")
        .exact_size(size::TITLE_BAR)
        .resizable(false)
        .frame(
            egui::Frame::new()
                .fill(p.hotbar)
                .inner_margin(margin_xy(space::XS, 0.0)),
        )
        .show(root, |ui| {
            let bar = ui.max_rect();
            // Registered before the buttons, so each button takes its own clicks and the rest of
            // the bar drags the window.
            let drag = ui.interact(bar, ui.id().with("drag"), Sense::click_and_drag());
            if drag.double_clicked() {
                ctx.send_viewport_cmd(ViewportCommand::Maximized(!maximized));
            } else if drag.drag_started() {
                ctx.send_viewport_cmd(ViewportCommand::StartDrag);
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
                let menu = title_button(ui, Glyph::Menu, "Menu", true, p);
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
                if title_button(ui, Glyph::Back, "Back (Alt+Left)", can_back, p).clicked() {
                    actions.push(Action::Back);
                }
                if title_button(ui, Glyph::Forward, "Forward (Alt+Right)", can_forward, p).clicked() {
                    actions.push(Action::Forward);
                }

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if title_button(ui, Glyph::Close, "Close (keeps running in the tray)", true, p).clicked() {
                        actions.push(Action::CloseWindow);
                    }
                    let (glyph, tip) = if maximized {
                        (Glyph::Restore, "Restore")
                    } else {
                        (Glyph::Maximize, "Maximize")
                    };
                    if title_button(ui, glyph, tip, true, p).clicked() {
                        ctx.send_viewport_cmd(ViewportCommand::Maximized(!maximized));
                    }
                    if title_button(ui, Glyph::Minimize, "Minimize", true, p).clicked() {
                        ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
                    }
                });
            });
        });
}

#[derive(Clone, Copy)]
enum Glyph {
    Menu,
    Back,
    Forward,
    Minimize,
    Maximize,
    Restore,
    Close,
}

/// Every titlebar button: the same size, hover fill and drawn glyph. The glyphs are shapes rather
/// than text because the bundled fonts lack several of the usual symbols.
fn title_button(ui: &mut egui::Ui, glyph: Glyph, tip: &str, enabled: bool, p: &Palette) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(BUTTON_SIZE, Sense::click());
    let response = response.on_hover_text(tip);
    let enabled = enabled && ui.is_enabled();
    let closing = matches!(glyph, Glyph::Close);
    let hovered = enabled && response.hovered();
    if hovered {
        let fill = if closing { p.error } else { p.hover() };
        ui.painter().rect_filled(rect, BUTTON_RADIUS, fill);
    }
    let ink = match (enabled, hovered && closing) {
        (false, _) => p.muted.gamma_multiply(0.5),
        (true, true) => Color32::WHITE,
        (true, false) if hovered => p.text,
        (true, false) => p.muted,
    };
    let stroke = Stroke::new(1.3, ink);
    let painter = ui.painter();
    let c = rect.center();
    let s = 5.0;
    let square = |center: Pos2| Rect::from_center_size(center, egui::vec2(2.0 * s, 2.0 * s));
    match glyph {
        Glyph::Menu => {
            for dy in [-5.0, 0.0, 5.0] {
                painter.hline(c.x - s..=c.x + s, c.y + dy, stroke);
            }
        }
        Glyph::Back => {
            painter.line(
                vec![
                    c + egui::vec2(2.0, -s),
                    c + egui::vec2(-3.0, 0.0),
                    c + egui::vec2(2.0, s),
                ],
                stroke,
            );
        }
        Glyph::Forward => {
            painter.line(
                vec![
                    c + egui::vec2(-2.0, -s),
                    c + egui::vec2(3.0, 0.0),
                    c + egui::vec2(-2.0, s),
                ],
                stroke,
            );
        }
        Glyph::Minimize => {
            painter.hline(c.x - s..=c.x + s, c.y, stroke);
        }
        Glyph::Maximize => {
            painter.rect_stroke(square(c), 0.0, stroke, egui::StrokeKind::Inside);
        }
        Glyph::Restore => {
            // The back window shows at the top right, the front one at the bottom left.
            painter.rect_stroke(square(c + egui::vec2(2.0, -2.0)), 0.0, stroke, egui::StrokeKind::Inside);
            painter.rect_filled(square(c + egui::vec2(-1.0, 1.0)), 0.0, p.hotbar);
            painter.rect_stroke(square(c + egui::vec2(-1.0, 1.0)), 0.0, stroke, egui::StrokeKind::Inside);
        }
        Glyph::Close => {
            painter.line_segment([c + egui::vec2(-s, -s), c + egui::vec2(s, s)], stroke);
            painter.line_segment([c + egui::vec2(-s, s), c + egui::vec2(s, -s)], stroke);
        }
    }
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
    let r = ctx.content_rect();
    let (l, t, rt, b) = (r.left(), r.top(), r.right(), r.bottom());
    let edges = [
        (
            Dir::North,
            Rect::from_min_max(pos2(l + EDGE, t), pos2(rt - EDGE, t + EDGE)),
            CursorIcon::ResizeVertical,
        ),
        (
            Dir::South,
            Rect::from_min_max(pos2(l + EDGE, b - EDGE), pos2(rt - EDGE, b)),
            CursorIcon::ResizeVertical,
        ),
        (
            Dir::West,
            Rect::from_min_max(pos2(l, t + EDGE), pos2(l + EDGE, b - EDGE)),
            CursorIcon::ResizeHorizontal,
        ),
        (
            Dir::East,
            Rect::from_min_max(pos2(rt - EDGE, t + EDGE), pos2(rt, b - EDGE)),
            CursorIcon::ResizeHorizontal,
        ),
        (
            Dir::NorthWest,
            Rect::from_min_max(pos2(l, t), pos2(l + EDGE, t + EDGE)),
            CursorIcon::ResizeNwSe,
        ),
        (
            Dir::NorthEast,
            Rect::from_min_max(pos2(rt - EDGE, t), pos2(rt, t + EDGE)),
            CursorIcon::ResizeNeSw,
        ),
        (
            Dir::SouthWest,
            Rect::from_min_max(pos2(l, b - EDGE), pos2(l + EDGE, b)),
            CursorIcon::ResizeNeSw,
        ),
        (
            Dir::SouthEast,
            Rect::from_min_max(pos2(rt - EDGE, b - EDGE), pos2(rt, b)),
            CursorIcon::ResizeNwSe,
        ),
    ];
    for (index, (dir, rect, cursor)) in edges.into_iter().enumerate() {
        egui::Area::new(egui::Id::new(("window-resize", index)))
            .order(egui::Order::Foreground)
            .fixed_pos(rect.min)
            .constrain(false)
            .show(ctx, |ui| {
                let (_, response) = ui.allocate_exact_size(rect.size(), Sense::drag());
                if response.hovered() || response.dragged() {
                    ctx.set_cursor_icon(cursor);
                }
                if response.drag_started() {
                    ctx.send_viewport_cmd(ViewportCommand::BeginResize(dir));
                }
            });
    }
}
