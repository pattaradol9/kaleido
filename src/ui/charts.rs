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
        FontId::proportional(super::text::M),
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
                FontId::proportional(super::text::M),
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
            FontId::proportional(super::text::M),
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

/// One line of a [`timeline`]: a name and `(seconds, value)` points, in time order.
pub struct Line {
    pub name: &'static str,
    pub points: Vec<(f64, f64)>,
    pub color: Color32,
}

/// A time in seconds as `m:ss`, negative before the start.
pub fn clock(secs: f64) -> String {
    let whole = secs.abs().floor() as u64;
    let sign = if secs < 0.0 && whole > 0 { "-" } else { "" };
    format!("{sign}{}:{:02}", whole / 60, whole % 60)
}

/// What a [`timeline`] shows besides its lines. Charts given the same `span` line up, so a spike
/// can be followed from one to the next.
pub struct Timeline<'a> {
    /// The first and last second on the axis.
    pub span: (f64, f64),
    /// A stretch to shade, such as the time the load ran.
    pub shade: Option<(f64, f64)>,
    /// A level not to be crossed, drawn dashed.
    pub limit: Option<f64>,
    pub format: &'a dyn Fn(f64) -> String,
    pub height: f32,
}

/// The seconds to label on an axis from `from` to `to` that has room for about `room` labels: the
/// multiples of the smallest round step that fits, counted from the start of the load.
fn time_ticks(from: f64, to: f64, room: usize) -> Vec<f64> {
    const STEPS: [f64; 15] = [
        1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0, 900.0, 1800.0, 3600.0, 7200.0, 21600.0,
    ];
    let span = (to - from).max(1.0);
    let step = STEPS
        .into_iter()
        .find(|step| span / step <= room.max(1) as f64)
        .unwrap_or(span / room.max(1) as f64);
    let first = (from / step).ceil() as i64;
    let last = (to / step).floor() as i64;
    (first..=last).map(|i| i as f64 * step).collect()
}

/// Lines over a shared time axis, with a legend when there is more than one and the figures of the
/// hovered moment in a tooltip.
pub fn timeline(ui: &mut egui::Ui, lines: &[Line], t: &Timeline, p: &Palette) {
    if lines.len() > 1 {
        ui.horizontal(|ui| {
            for line in lines {
                let (swatch, _) = ui.allocate_exact_size(vec2(14.0, 12.0), Sense::hover());
                ui.painter()
                    .hline(swatch.x_range(), swatch.center().y, Stroke::new(3.0, line.color));
                ui.label(egui::RichText::new(line.name).size(super::text::XS).color(p.muted));
                ui.add_space(space::S);
            }
        });
    }
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), t.height), Sense::hover());
    let plot = Rect::from_min_max(
        pos2(rect.left() + 52.0, rect.top() + 6.0),
        pos2(rect.right() - 6.0, rect.bottom() - 18.0),
    );
    let (from, to) = (t.span.0, t.span.1.max(t.span.0 + 1.0));
    let highest = lines
        .iter()
        .flat_map(|l| l.points.iter().map(|p| p.1))
        .chain(t.limit)
        .fold(0.0, f64::max);
    let top = f64::from(nice_top(highest as f32));
    let x = |at: f64| plot.left() + plot.width() * ((at - from) / (to - from)) as f32;
    let y = |v: f64| plot.bottom() - plot.height() * (v / top).clamp(0.0, 1.0) as f32;
    let painter = ui.painter();
    if let Some((a, b)) = t.shade {
        let shaded = Rect::from_x_y_ranges(x(a.max(from))..=x(b.min(to)), plot.y_range());
        painter.rect_filled(shaded, 0.0, faded(p.accent, 12));
    }
    let font = FontId::proportional(11.0);
    for g in [0.0, 0.5, 1.0] {
        let at = y(top * g).round() + 0.5;
        painter.hline(plot.x_range(), at, Stroke::new(1.0, p.border.gamma_multiply(0.8)));
        painter.text(
            pos2(rect.left(), at),
            Align2::LEFT_CENTER,
            (t.format)(top * g),
            font.clone(),
            p.muted,
        );
    }
    // A label such as "10:00" and the gap beside it take about 56 points.
    for at in time_ticks(from, to, (plot.width() / 56.0) as usize) {
        // Kept inside the chart, so the first and last labels are not cut off.
        let middle = x(at).clamp(plot.left() + 14.0, plot.right() - 14.0);
        painter.text(
            pos2(middle, rect.bottom()),
            Align2::CENTER_BOTTOM,
            clock(at),
            font.clone(),
            p.muted,
        );
    }
    if let Some(limit) = t.limit {
        painter.extend(Shape::dashed_line(
            &[pos2(plot.left(), y(limit)), pos2(plot.right(), y(limit))],
            Stroke::new(1.5, p.error),
            5.0,
            4.0,
        ));
        painter.text(
            pos2(plot.left() + space::XS, y(limit) - 2.0),
            Align2::LEFT_BOTTOM,
            format!("limit {}", (t.format)(limit)),
            font.clone(),
            p.muted,
        );
    }
    for line in lines {
        let points: Vec<Pos2> = line.points.iter().map(|&(at, v)| pos2(x(at), y(v))).collect();
        // A chart of one line is filled below it, like the other charts of the app.
        if lines.len() == 1 && points.len() > 1 {
            let mut mesh = egui::Mesh::default();
            for (i, point) in points.iter().enumerate() {
                mesh.colored_vertex(*point, faded(line.color, 80));
                mesh.colored_vertex(pos2(point.x, plot.bottom()), faded(line.color, 0));
                if i > 0 {
                    let k = (i * 2) as u32;
                    mesh.add_triangle(k - 2, k - 1, k);
                    mesh.add_triangle(k - 1, k + 1, k);
                }
            }
            painter.add(Shape::mesh(mesh));
        }
        match points.as_slice() {
            [] => {}
            [only] => {
                painter.circle_filled(*only, 3.5, line.color);
            }
            _ => {
                painter.add(Shape::line(points, Stroke::new(2.0, line.color)));
            }
        }
    }
    if lines.iter().all(|l| l.points.is_empty()) {
        painter.text(
            plot.center(),
            Align2::CENTER_CENTER,
            "No figures",
            FontId::proportional(super::text::M),
            p.muted,
        );
        return;
    }
    let Some(pos) = response
        .hover_pos()
        .filter(|pos| plot.expand2(vec2(0.0, 6.0)).contains(*pos))
    else {
        return;
    };
    let at = from + (to - from) * f64::from((pos.x - plot.left()) / plot.width());
    let nearest = |line: &Line| {
        line.points
            .iter()
            .copied()
            .min_by(|a, b| (a.0 - at).abs().total_cmp(&(b.0 - at).abs()))
    };
    let Some((moment, _)) = lines
        .iter()
        .filter_map(nearest)
        .min_by(|a, b| (a.0 - at).abs().total_cmp(&(b.0 - at).abs()))
    else {
        return;
    };
    painter.vline(x(moment), plot.y_range(), Stroke::new(1.0, p.muted.gamma_multiply(0.6)));
    let mut tip = clock(moment);
    for line in lines {
        if let Some((_, value)) = nearest(line) {
            painter.circle_filled(pos2(x(moment), y(value)), 3.5, line.color);
            tip.push_str(&format!("\n{}  {}", line.name, (t.format)(value)));
        }
    }
    response.on_hover_text(tip);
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
        .interact(
            name_rect,
            ui.scope_id().with(("ranked", list, name, hint)),
            Sense::click(),
        )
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
            FontId::proportional(super::text::S),
            p.muted,
        );
    }
    ui.painter().text(
        pos2(rect.right(), rect.top() + 9.0),
        Align2::RIGHT_CENTER,
        amount,
        FontId::proportional(super::text::M),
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
    fn time_labels_are_round_and_never_crowd() {
        use super::time_ticks;
        assert_eq!(time_ticks(0.0, 20.0, 6), [0.0, 5.0, 10.0, 15.0, 20.0]);
        assert_eq!(time_ticks(-32.0, 52.0, 3), [-30.0, 0.0, 30.0]);
        assert_eq!(time_ticks(0.0, 900.0, 4), [0.0, 300.0, 600.0, 900.0]);
        assert!(time_ticks(-30.0, 100_000.0, 5).len() <= 6);
        assert!(time_ticks(0.0, 1.0, 0).len() <= 2);
    }

    #[test]
    fn a_single_character_is_left_alone() {
        assert_eq!(shorten("x", |_| false), "x");
    }
}
