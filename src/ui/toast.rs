//! A toast: a short notice that stacks in the bottom corner and clears itself after a few seconds.

use eframe::egui::{self, Color32, Margin, RichText, Sense, Stroke};

use super::{radius, space};
use crate::theme::Palette;

/// Width of the message column. The card is this wide plus its icon and close button.
const TEXT_WIDTH: f32 = 300.0;
const ICON: f32 = 20.0;

/// Draws one toast. Returns true when it was dismissed, by its close button or a click on the card.
pub fn show(ui: &mut egui::Ui, text: &str, error: bool, p: &Palette) -> bool {
    let tone = if error { p.error } else { p.ok };
    let mut dismiss = false;
    let card = egui::Frame::new()
        .fill(p.panel)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(radius::L)
        .inner_margin(Margin::symmetric(14, 12))
        .shadow(egui::Shadow {
            offset: [0, 6],
            blur: 20,
            spread: 0,
            color: Color32::from_black_alpha(80),
        })
        .show(ui, |ui| {
            ui.horizontal_top(|ui| {
                icon(ui, error, tone, p);
                ui.add_space(space::S);
                ui.vertical(|ui| {
                    ui.set_max_width(TEXT_WIDTH);
                    ui.add(egui::Label::new(RichText::new(text).color(p.text)).wrap());
                });
                ui.add_space(space::S);
                if close_button(ui, p) {
                    dismiss = true;
                }
            });
        });
    dismiss || card.response.interact(Sense::click()).clicked()
}

/// A tinted disc with a check mark, or an exclamation mark for errors. Drawn as shapes, since the
/// bundled fonts lack several symbols.
fn icon(ui: &mut egui::Ui, error: bool, tone: Color32, p: &Palette) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ICON, ICON), Sense::hover());
    let painter = ui.painter();
    let c = rect.center();
    painter.circle_filled(c, ICON / 2.0, p.tint(tone, p.panel, 0.18));
    let stroke = Stroke::new(1.6, tone);
    if error {
        painter.line_segment([c + egui::vec2(0.0, -4.0), c + egui::vec2(0.0, 1.0)], stroke);
        painter.circle_filled(c + egui::vec2(0.0, 4.0), 1.2, tone);
    } else {
        painter.line(
            vec![c + egui::vec2(-4.0, 0.0), c + egui::vec2(-1.2, 2.8), c + egui::vec2(4.0, -3.0)],
            stroke,
        );
    }
}

/// A small × that brightens on hover. True when clicked.
fn close_button(ui: &mut egui::Ui, p: &Palette) -> bool {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(16.0, 16.0), Sense::click());
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    let ink = if response.hovered() { p.text } else { p.muted };
    let stroke = Stroke::new(1.3, ink);
    let (c, s) = (rect.center(), 4.0);
    ui.painter().line_segment([c + egui::vec2(-s, -s), c + egui::vec2(s, s)], stroke);
    ui.painter().line_segment([c + egui::vec2(-s, s), c + egui::vec2(s, -s)], stroke);
    response.clicked()
}
