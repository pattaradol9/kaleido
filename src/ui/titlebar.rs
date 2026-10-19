//! The window's own titlebar. The native frame is off, so this bar carries the menus, the history
//! buttons, the drag area and the window controls, in the spirit of Lens' title bar.

use eframe::egui::{self, Align, Color32, Layout, Rect, Sense, Stroke, ViewportCommand};

use super::glyph::{self, Icon};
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

/// macOS puts the window controls on the left, as round "traffic light" buttons.
const MAC_CONTROLS: bool = cfg!(target_os = "macos");
const LIGHT_DIAMETER: f32 = 12.0;
const LIGHT_GAP: f32 = 8.0;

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
                if MAC_CONTROLS {
                    // Clear of the rounded window corner.
                    ui.add_space(space::M);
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
            response.on_hover_text(*tip)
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
    let (rect, response) = ui.allocate_exact_size(BUTTON_SIZE, Sense::click());
    let response = response.on_hover_text(tip);
    let enabled = enabled && ui.is_enabled();
    let closing = icon == Icon::Close;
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
