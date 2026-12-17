//! The parts of a guided page, shared by every one: the line saying which step the user is at, a
//! scrolling body, the bar at the bottom with the way back and forward, and the row of one step in
//! a list that is carried out.

use eframe::egui::{self, Align, Layout, RichText};

use super::space;
use crate::theme::{Palette, Weight as _};

/// Which of `labels` the user is at. One quiet line, so the page under it keeps the room and the
/// eye.
pub fn stepper(ui: &mut egui::Ui, labels: &[&str], current: usize, p: &Palette) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = space::S;
        for (index, label) in labels.iter().enumerate() {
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
                    egui::Role::Label,
                    true,
                    format!("Step {}: {label} · {status}", index + 1),
                )
            });
        }
    });
}

/// Room kept under a page's content for its [`footer`].
pub const FOOTER_HEIGHT: f32 = 52.0;

/// A page's scrolling body, which leaves the bottom of the panel for [`footer`].
pub fn body(ui: &mut egui::Ui, id: &str, extra: f32, add: impl FnOnce(&mut egui::Ui)) {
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
pub fn footer(ui: &mut egui::Ui, left: impl FnOnce(&mut egui::Ui), right: impl FnOnce(&mut egui::Ui)) {
    let line = ui.separator().rect.center().y;
    // The items are centred between the line and the bottom edge of the panel: the panel's own
    // margin below the content counts as part of the bar, not as extra room under it. A drawer body
    // and a page body both pad their bottom by `pad::PANEL`.
    let content = ui.max_rect();
    let bottom = content.bottom() + super::pad::PANEL;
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

/// The line that stands for a step: a marker for its state, its title, its status, and a chevron.
/// Returns true when it was clicked, to open or close the step.
pub fn step_row(
    ui: &mut egui::Ui,
    index: usize,
    name: &str,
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
            egui::Role::Button,
            true,
            format!("Step {}: {name} · {label}", index + 1),
        )
    });
    let painter = ui.painter();
    let center = egui::pos2(rect.left() + MARKER, rect.center().y);
    let live = matches!(label, "Ready" | "Running…" | "Re-checking…" | "Needs you");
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
    let mut job =
        egui::text::LayoutJob::simple(name.to_string(), egui::FontId::new(super::text::M, family), text, wrap);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('…');
    let title = painter.layout_job(job);
    let cut = title.size().x >= wrap - 2.0;
    painter.galley(egui::pos2(left, rect.center().y - title.size().y / 2.0), title, text);
    if cut {
        return response.on_hover_text(name).clicked();
    }
    response.clicked()
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable as _;

    #[test]
    fn footer_sits_midway_between_its_line_and_the_panel_edge() {
        let bottom = std::rc::Rc::new(std::cell::Cell::new(0.0));
        let seen = bottom.clone();
        let mut harness = Harness::builder()
            .with_size(egui::vec2(480.0, 360.0))
            .build_ui(move |ui| {
                seen.set(ui.max_rect().bottom());
                // The padding of a drawer body and of a page body.
                egui::Frame::new()
                    .inner_margin(crate::ui::margin(crate::ui::pad::PANEL))
                    .show(ui, |ui| {
                        body(ui, "body", 0.0, |_| {});
                        footer(
                            ui,
                            |_| {},
                            |ui| {
                                let _ = ui.add_sized([80.0, crate::ui::size::CONTROL], egui::Button::new("Continue"));
                            },
                        );
                    });
            });
        harness.run();
        let line = harness
            .output()
            .shapes
            .iter()
            .find_map(|clipped| match &clipped.shape {
                egui::Shape::LineSegment { points, .. } if points[0].y == points[1].y => Some(points[0].y),
                _ => None,
            })
            .expect("the footer's line");
        let button = harness.get_by_label("Continue").rect();
        let (above, below) = (button.top() - line, bottom.get() - button.bottom());
        assert!((above - below).abs() <= 1.0, "{above} above the button, {below} below");
    }
}
