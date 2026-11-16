//! Small charts for the overview pages: meters, an area chart over time and a status bar.
//!
//! One hue carries magnitude (the accent, in lighter and darker steps); colours that mean a state
//! (ok, warning, error) are used only for a state. Marks are thin, the grid is faint, and values are
//! written in text ink, never in the series colour.

use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, Sense, Shape, Stroke, pos2, vec2};

use super::{radius, space};
use crate::theme::Palette;

/// The faint bar a fill is drawn over.
fn track(p: &Palette) -> Color32 {
    p.tint(p.text, p.card, 0.08)
}

/// `color` at `alpha` (0..=255), for fills that fade out.
fn faded(color: Color32, alpha: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha)
}

/// The longest prefix of `text` followed by an ellipsis that `fits` accepts, or `text` itself when
/// it fits. Always ends: at worst one character and the ellipsis.
pub fn shorten(text: &str, mut fits: impl FnMut(&str) -> bool) -> String {
    if fits(text) || text.chars().count() <= 1 {
        return text.to_string();
    }
    let mut kept: Vec<char> = text.chars().collect();
    loop {
        kept.pop();
        let candidate: String = kept.iter().collect::<String>() + "…";
        if kept.len() <= 1 || fits(&candidate) {
            return candidate;
        }
    }
}

/// Text cut to `max` pixels wide with an ellipsis, laid out in `font`.
fn fit(ui: &egui::Ui, text: &str, font: &FontId, color: Color32, max: f32) -> std::sync::Arc<egui::Galley> {
    let shown = shorten(text, |s| {
        ui.painter().layout_no_wrap(s.to_string(), font.clone(), color).size().x <= max
    });
    ui.painter().layout_no_wrap(shown, font.clone(), color)
}

/// Draws a bar `fraction` full into `rect`, over a faint track.
pub fn paint_bar(ui: &egui::Ui, rect: Rect, fraction: f32, color: Color32, p: &Palette) {
    let r = rect.height() / 2.0;
    ui.painter().rect_filled(rect, r, track(p));
    let f = fraction.clamp(0.0, 1.0);
    if f > 0.0 {
        let width = (rect.width() * f).max(rect.height());
        ui.painter()
            .rect_filled(Rect::from_min_size(rect.min, vec2(width, rect.height())), r, color);
    }
}

/// One labelled measure on a row: name, bar, share, amount. A `None` fraction means no data.
pub struct Meter<'a> {
    pub label: &'a str,
    pub fraction: Option<f32>,
    pub color: Color32,
    /// The share, as text: "59%", or "15.3×" when it is past the whole.
    pub share: String,
    pub amount: String,
    pub tip: Option<String>,
}

const METER_LABEL: f32 = 76.0;
const METER_SHARE: f32 = 52.0;
const METER_AMOUNT: f32 = 88.0;

pub fn meter(ui: &mut egui::Ui, m: &Meter, p: &Palette) {
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::hover());
    let painter = ui.painter();
    let mid = rect.center().y;
    painter.text(
        pos2(rect.left(), mid),
        Align2::LEFT_CENTER,
        m.label,
        FontId::proportional(12.5),
        p.muted,
    );
    let bar = Rect::from_x_y_ranges(
        (rect.left() + METER_LABEL)..=(rect.right() - METER_SHARE - METER_AMOUNT - space::M),
        (mid - 3.0)..=(mid + 3.0),
    );
    match m.fraction {
        Some(f) => {
            paint_bar(ui, bar, f, m.color, p);
            let painter = ui.painter();
            painter.text(
                pos2(rect.right() - METER_AMOUNT - space::S, mid),
                Align2::RIGHT_CENTER,
                &m.share,
                FontId::proportional(13.5),
                p.text,
            );
            painter.text(
                pos2(rect.right(), mid),
                Align2::RIGHT_CENTER,
                &m.amount,
                FontId::proportional(12.0),
                p.muted,
            );
        }
        None => {
            paint_bar(ui, bar, 0.0, m.color, p);
            painter.text(
                pos2(rect.right(), mid),
                Align2::RIGHT_CENTER,
                &m.amount,
                FontId::proportional(12.0),
                p.muted,
            );
        }
    }
    if let Some(tip) = &m.tip {
        response.on_hover_text(tip);
    }
}

/// A thin bar made of segments, one per `(count, colour)`, with a gap of surface between them.
pub fn segments(ui: &mut egui::Ui, parts: &[(usize, Color32)], tip: String, p: &Palette) {
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 6.0), Sense::hover());
    let total: usize = parts.iter().map(|(n, _)| n).sum();
    if total == 0 {
        ui.painter().rect_filled(rect, 3.0, track(p));
        return;
    }
    let gaps = parts.iter().filter(|(n, _)| *n > 0).count().saturating_sub(1) as f32 * 2.0;
    let unit = (rect.width() - gaps) / total as f32;
    let mut x = rect.left();
    for &(n, color) in parts.iter().filter(|(n, _)| *n > 0) {
        let w = unit * n as f32;
        ui.painter().rect_filled(
            Rect::from_min_size(pos2(x, rect.top()), vec2(w, rect.height())),
            2.0,
            color,
        );
        x += w + 2.0;
    }
    response.on_hover_text(tip);
}

/// A row of small squares, one for each `(colour, hover text)`: the state of each node at a glance.
pub fn squares(ui: &mut egui::Ui, items: &[(Color32, String)]) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(3.0, 3.0);
        for (color, tip) in items {
            let (rect, response) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
            ui.painter().rect_filled(rect, radius::S as f32 / 2.0, *color);
            response.on_hover_text(tip);
        }
    });
}

/// An area chart of `samples` (fractions of the whole, oldest first), `step_secs` apart, with an
/// optional dashed line for a level to compare with, such as the requested share. The scale is the
/// smallest of 20, 40, 60, 80 and 100 % that holds every sample.
pub fn area(
    ui: &mut egui::Ui,
    samples: &[f32],
    step_secs: u64,
    level: Option<(f32, &str)>,
    color: Color32,
    height: f32,
    p: &Palette,
) {
    let top = [0.2, 0.4, 0.6, 0.8, 1.0]
        .into_iter()
        .find(|t| samples.iter().all(|&s| s <= t * 0.96))
        .unwrap_or(1.0);
    let percent = |v: f32| format!("{:.0}%", v * 100.0);
    let hover = |v: f32| format!("{:.1}%", v * 100.0);
    let empty = format!("Collecting samples, one every {step_secs} s…");
    plot(
        ui, samples, step_secs, top, &percent, &hover, level, &empty, color, height, p,
    );
}

/// An area chart like [`area`] for amounts rather than shares, such as requests per second. The
/// scale is the next round number above the largest sample; `format` writes an amount.
#[allow(clippy::too_many_arguments)]
pub fn values(
    ui: &mut egui::Ui,
    samples: &[f32],
    step_secs: u64,
    format: &dyn Fn(f32) -> String,
    empty: &str,
    color: Color32,
    height: f32,
    p: &Palette,
) {
    let top = nice_top(samples.iter().copied().fold(0.0, f32::max));
    plot(
        ui, samples, step_secs, top, format, format, None, empty, color, height, p,
    );
}

/// The smallest of 1, 2, 2.5 and 5 times a power of ten that holds `max` with a little room.
fn nice_top(max: f32) -> f32 {
    if max <= 0.0 || !max.is_finite() {
        return 1.0;
    }
    let magnitude = 10f32.powf(max.log10().floor());
    [1.0, 2.0, 2.5, 5.0, 10.0]
        .into_iter()
        .map(|f| f * magnitude)
        .find(|t| max <= t * 0.96)
        .unwrap_or(10.0 * magnitude)
}

#[allow(clippy::too_many_arguments)]
fn plot(
    ui: &mut egui::Ui,
    samples: &[f32],
    step_secs: u64,
    top: f32,
    axis: &dyn Fn(f32) -> String,
    hover: &dyn Fn(f32) -> String,
    level: Option<(f32, &str)>,
    empty: &str,
    color: Color32,
    height: f32,
    p: &Palette,
) {
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    let plot = Rect::from_min_max(
        pos2(rect.left() + 38.0, rect.top() + 6.0),
        pos2(rect.right() - 4.0, rect.bottom() - 18.0),
    );
    let grid = Stroke::new(1.0, p.border.gamma_multiply(0.8));
    for g in [0.0, 0.5, 1.0] {
        let y = (plot.bottom() - plot.height() * g).round() + 0.5;
        let painter = ui.painter();
        painter.hline(plot.x_range(), y, grid);
        painter.text(
            pos2(rect.left(), y),
            Align2::LEFT_CENTER,
            axis(top * g),
            FontId::proportional(11.0),
            p.muted,
        );
    }
    if samples.len() < 2 {
        ui.painter().text(
            plot.center(),
            Align2::CENTER_CENTER,
            empty,
            FontId::proportional(12.5),
            p.muted,
        );
        return;
    }

    let n = samples.len();
    let point = |i: usize| -> Pos2 {
        let x = plot.left() + plot.width() * i as f32 / (n - 1) as f32;
        let y = plot.bottom() - plot.height() * (samples[i] / top).clamp(0.0, 1.0);
        pos2(x, y)
    };
    let points: Vec<Pos2> = (0..n).map(point).collect();

    // The fill fades from the line down to the baseline.
    let mut mesh = egui::Mesh::default();
    for (i, pt) in points.iter().enumerate() {
        mesh.colored_vertex(*pt, faded(color, 96));
        mesh.colored_vertex(pos2(pt.x, plot.bottom()), faded(color, 0));
        if i > 0 {
            let k = (i * 2) as u32;
            mesh.add_triangle(k - 2, k - 1, k);
            mesh.add_triangle(k - 1, k + 1, k);
        }
    }
    ui.painter().add(Shape::mesh(mesh));
    ui.painter().add(Shape::line(points.clone(), Stroke::new(2.0, color)));

    if let Some((fraction, label)) = level.filter(|(f, _)| *f <= top) {
        let y = plot.bottom() - plot.height() * fraction / top;
        let painter = ui.painter();
        painter.extend(Shape::dashed_line(
            &[pos2(plot.left(), y), pos2(plot.right(), y)],
            Stroke::new(1.0, p.muted),
            4.0,
            4.0,
        ));
        painter.text(
            pos2(plot.right(), y - 3.0),
            Align2::RIGHT_BOTTOM,
            label,
            FontId::proportional(11.0),
            p.muted,
        );
    }

    let span = (n as u64 - 1) * step_secs;
    let ago = if span >= 3600 {
        format!("{:.1} h ago", span as f32 / 3600.0)
    } else if span >= 90 {
        format!("{} min ago", span / 60)
    } else {
        format!("{span} s ago")
    };
    let painter = ui.painter();
    painter.text(
        pos2(plot.left(), rect.bottom()),
        Align2::LEFT_BOTTOM,
        ago,
        FontId::proportional(11.0),
        p.muted,
    );
    painter.text(
        pos2(plot.right(), rect.bottom()),
        Align2::RIGHT_BOTTOM,
        "now",
        FontId::proportional(11.0),
        p.muted,
    );

    if let Some(pos) = response
        .hover_pos()
        .filter(|pos| plot.expand2(vec2(0.0, 6.0)).contains(*pos))
    {
        let i = (((pos.x - plot.left()) / plot.width() * (n - 1) as f32).round() as usize).min(n - 1);
        let at = points[i];
        let painter = ui.painter();
        painter.vline(at.x, plot.y_range(), Stroke::new(1.0, p.muted.gamma_multiply(0.6)));
        painter.circle_filled(at, 5.0, p.card);
        painter.circle_filled(at, 3.5, color);
        let age = (n - 1 - i) as u64 * step_secs;
        let when = if age == 0 {
            "now".to_string()
        } else if age >= 90 {
            format!("{} min ago", age / 60)
        } else {
            format!("{age} s ago")
        };
        response.on_hover_text(format!("{}  ·  {when}", hover(samples[i])));
    }
}

/// A row for a ranked list `list`: a name that is a link, a hint after it, a thin bar and an amount.
/// Returns true when the name was clicked.
pub fn ranked(ui: &mut egui::Ui, list: &str, name: &str, hint: &str, fraction: f32, amount: &str, p: &Palette) -> bool {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::hover());
    let amount_width = 72.0;
    let name_rect = Rect::from_min_max(
        rect.min,
        pos2(rect.right() - amount_width - space::S, rect.top() + 18.0),
    );
    let response = ui
        .interact(name_rect, ui.id().with(("ranked", list, name, hint)), Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    let galley = fit(
        ui,
        name,
        &FontId::proportional(13.0),
        if response.hovered() { p.text } else { p.accent },
        name_rect.width(),
    );
    let used = galley.size().x;
    ui.painter()
        .galley(pos2(name_rect.left(), name_rect.top()), galley, p.accent);
    if !hint.is_empty() && used + 60.0 < name_rect.width() {
        ui.painter().text(
            pos2(name_rect.left() + used + space::S, name_rect.top() + 1.0),
            Align2::LEFT_TOP,
            hint,
            FontId::proportional(11.5),
            p.muted,
        );
    }
    ui.painter().text(
        pos2(rect.right(), rect.top() + 9.0),
        Align2::RIGHT_CENTER,
        amount,
        FontId::proportional(12.5),
        p.text,
    );
    let bar = Rect::from_min_size(pos2(rect.left(), rect.top() + 24.0), vec2(rect.width(), 4.0));
    paint_bar(ui, bar, fraction, p.accent, p);
    response.clicked()
}

#[cfg(test)]
mod shorten_tests {
    use super::shorten;

    #[test]
    fn text_that_fits_is_kept_whole() {
        assert_eq!(shorten("Overview", |_| true), "Overview");
    }

    #[test]
    fn long_text_is_cut_until_it_fits() {
        // Pretend every character is one pixel wide and the room is six pixels.
        let got = shorten("Overview", |s| s.chars().count() <= 6);
        assert_eq!(got, "Overv…");
    }

    #[test]
    fn text_that_never_fits_still_ends() {
        // The regression: a label wider than its slot used to spin forever on resize.
        assert_eq!(shorten("Overview", |_| false), "O…");
        assert_eq!(shorten("ab", |_| false), "a…");
    }

    #[test]
    fn scales_round_up_to_a_tidy_number() {
        use super::nice_top;
        assert_eq!(nice_top(0.0), 1.0);
        assert_eq!(nice_top(0.9), 1.0);
        assert_eq!(nice_top(1.5), 2.0);
        assert_eq!(nice_top(2.3), 2.5);
        assert_eq!(nice_top(37.0), 50.0);
        assert_eq!(nice_top(480.0), 500.0);
        assert_eq!(nice_top(990.0), 1000.0);
    }

    #[test]
    fn a_single_character_is_left_alone() {
        assert_eq!(shorten("x", |_| false), "x");
    }
}
