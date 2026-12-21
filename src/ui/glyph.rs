//! The app's icons. Every one is drawn from lines on a 16-unit grid, so they share one stroke
//! weight and scale together, unlike font glyphs, which differ per font and sit off the baseline.

use std::f32::consts::{PI, TAU};

use eframe::egui::{self, Color32, Pos2, Shape, Stroke, vec2};

/// Stroke width of every icon, whatever its size.
pub const STROKE: f32 = 1.5;
/// The size icons in buttons are drawn at.
pub const SIZE: f32 = 16.0;
/// The size of small icons: sidebar chevrons, close buttons on tabs and toasts.
pub const SIZE_S: f32 = 11.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Icon {
    Menu,
    Close,
    Plus,
    Minus,
    ArrowUp,
    ArrowDownToLine,
    Save,
    Wrap,
    /// A small filled square, for stopping the assistant's turn.
    Stop,
    Maximize,
    Restore,
    ChevronUp,
    ChevronDown,
    ChevronLeft,
    ChevronRight,
    Search,
    Filter,
    MatchCase,
    WholeWord,
    Regex,
    Reload,
    Undo,
    Replace,
    ReplaceAll,
    Diff,
    Copy,
    Star,
    StarFilled,
    Gear,
    Command,
    Terminal,
    Lines,
    Edit,
    /// A check mark, for a passing connection test.
    Check,
    // Object actions.
    Trash,
    Scale,
    Play,
    Pause,
    Ban,
    Drain,
    // Sidebar sections.
    Cluster,
    Server,
    Grid,
    Sliders,
    Network,
    Database,
    Layers,
    Pulse,
    Shield,
    Diamond,
    /// A four-point star, for the AI assistant.
    Sparkle,
    /// A clock with a hand, for the AI assistant's chat history.
    History,
    /// A half-filled circle, for the colour theme.
    Contrast,
    /// An "i" in a circle, for About.
    Info,
    // Brand logos from Simple Icons (assets/brands), drawn as filled shapes rather than lines.
    Kubernetes,
    Helm,
    Istio,
    /// The k6 load tester, for the Load Test page and Preferences' Load testing section.
    K6,
    // Dashboard Icons logo, turned into a one-colour silhouette like the others.
    CertManager,
    /// The GitHub mark, for links to the project's page.
    GitHub,
    // Symbols a cluster avatar can carry instead of its initials.
    Cloud,
    Globe,
    Cube,
    Rocket,
    Lock,
    Key,
    Bug,
    Wrench,
    Gauge,
    Code,
    Branch,
    Flame,
    Bolt,
    Tag,
    Folder,
    Book,
    Pin,
    Anchor,
    Eye,
    Compass,
    Flag,
    Chart,
    Moon,
    Sun,
    Snowflake,
    Waves,
    Signal,
    Person,
    Bell,
}

impl Icon {
    /// Paints the icon centred on `center`, `size` points across.
    pub fn paint(self, painter: &egui::Painter, center: Pos2, size: f32, color: Color32) {
        let k = size / 16.0;
        let stroke = Stroke::new(STROKE, color);
        let p = |x: f32, y: f32| center + vec2(x, y) * k;
        let line = |points: &[(f32, f32)]| {
            painter.add(Shape::line(points.iter().map(|&(x, y)| p(x, y)).collect(), stroke));
        };
        let closed = |points: &[(f32, f32)]| {
            painter.add(Shape::closed_line(
                points.iter().map(|&(x, y)| p(x, y)).collect(),
                stroke,
            ));
        };
        let square = |cx: f32, cy: f32, half: f32, radius: f32| {
            painter.rect_stroke(
                egui::Rect::from_center_size(p(cx, cy), vec2(2.0 * half, 2.0 * half) * k),
                radius * k,
                stroke,
                egui::StrokeKind::Inside,
            );
        };
        let circle = |cx: f32, cy: f32, r: f32| {
            painter.circle_stroke(p(cx, cy), r * k, stroke);
        };
        let dot = |cx: f32, cy: f32| {
            painter.circle_filled(p(cx, cy), 1.0 * k.max(0.8), color);
        };
        // Points along an arc of `r` about (cx, cy), from `from` to `to` radians. Angles run the way
        // egui draws: 0 is right, PI / 2 is down, so the upper half of a circle is PI to TAU.
        let arc = |cx: f32, cy: f32, r: f32, from: f32, to: f32| -> Vec<(f32, f32)> {
            (0..=24)
                .map(|i| {
                    let a = from + (to - from) * i as f32 / 24.0;
                    (cx + r * a.cos(), cy + r * a.sin())
                })
                .collect()
        };
        // An ellipse's outline, for globes and bugs, whose bodies are not circles.
        let oval = |cx: f32, cy: f32, rx: f32, ry: f32| -> Vec<(f32, f32)> {
            (0..=24)
                .map(|i| {
                    let a = TAU * i as f32 / 24.0;
                    (cx + rx * a.cos(), cy + ry * a.sin())
                })
                .collect()
        };
        match self {
            Icon::Menu => {
                for y in [-4.5, 0.0, 4.5] {
                    line(&[(-6.0, y), (6.0, y)]);
                }
            }
            Icon::Close => {
                line(&[(-4.5, -4.5), (4.5, 4.5)]);
                line(&[(-4.5, 4.5), (4.5, -4.5)]);
            }
            Icon::Plus => {
                line(&[(-5.0, 0.0), (5.0, 0.0)]);
                line(&[(0.0, -5.0), (0.0, 5.0)]);
            }
            Icon::Minus => line(&[(-5.0, 0.0), (5.0, 0.0)]),
            Icon::ArrowUp => {
                line(&[(0.0, 6.0), (0.0, -5.0)]);
                line(&[(-3.5, -1.5), (0.0, -5.0), (3.5, -1.5)]);
            }
            Icon::ArrowDownToLine => {
                line(&[(0.0, -6.0), (0.0, 2.0)]);
                line(&[(-3.5, -1.5), (0.0, 2.0), (3.5, -1.5)]);
                line(&[(-5.0, 6.0), (5.0, 6.0)]);
            }
            Icon::Save => {
                closed(&[(-6.0, -6.0), (3.0, -6.0), (6.0, -3.0), (6.0, 6.0), (-6.0, 6.0)]);
                line(&[(-3.0, -6.0), (-3.0, -1.5), (2.5, -1.5), (2.5, -6.0)]);
                line(&[(-3.5, 6.0), (-3.5, 2.0), (3.5, 2.0), (3.5, 6.0)]);
            }
            Icon::Wrap => {
                line(&[(-6.0, -5.0), (6.0, -5.0)]);
                line(&[(-6.0, 0.0), (4.0, 0.0), (6.0, 1.5), (6.0, 3.5), (4.0, 5.0), (-1.0, 5.0)]);
                line(&[(1.0, 3.0), (-1.0, 5.0), (1.0, 7.0)]);
                line(&[(-6.0, 5.0), (-4.0, 5.0)]);
            }
            Icon::Stop => {
                painter.rect_filled(
                    egui::Rect::from_center_size(p(0.0, 0.0), vec2(8.0, 8.0) * k),
                    1.2 * k,
                    color,
                );
            }
            Icon::Maximize => square(0.0, 0.0, 5.0, 1.5),
            Icon::Restore => {
                line(&[(-2.0, -5.0), (5.0, -5.0), (5.0, 2.0)]);
                square(-1.0, 1.0, 4.5, 1.5);
            }
            Icon::ChevronUp => line(&[(-4.5, 2.5), (0.0, -2.0), (4.5, 2.5)]),
            Icon::ChevronDown => line(&[(-4.5, -2.5), (0.0, 2.0), (4.5, -2.5)]),
            Icon::ChevronLeft => line(&[(2.5, -4.5), (-2.0, 0.0), (2.5, 4.5)]),
            Icon::ChevronRight => line(&[(-2.5, -4.5), (2.0, 0.0), (-2.5, 4.5)]),
            Icon::Search => {
                circle(-1.5, -1.5, 5.0);
                line(&[(2.2, 2.2), (6.0, 6.0)]);
            }
            Icon::Filter => closed(&[
                (-6.0, -5.0),
                (6.0, -5.0),
                (1.5, 0.0),
                (1.5, 4.0),
                (-1.5, 6.0),
                (-1.5, 0.0),
            ]),
            Icon::MatchCase => {
                line(&[(-7.0, 4.0), (-4.0, -5.0), (-1.0, 4.0)]);
                line(&[(-6.0, 1.0), (-2.0, 1.0)]);
                line(&oval(3.5, 1.0, 2.5, 3.0));
                line(&[(6.0, -2.0), (6.0, 4.0)]);
            }
            Icon::WholeWord => {
                line(&oval(-4.0, 0.5, 2.5, 2.5));
                line(&[(-1.5, -2.0), (-1.5, 3.0)]);
                line(&[(1.5, -5.0), (1.5, 3.0)]);
                line(&oval(4.0, 0.5, 2.5, 2.5));
                line(&[(-7.0, 6.0), (7.0, 6.0)]);
            }
            Icon::Regex => {
                dot(-5.0, 4.0);
                line(&[(2.5, -5.5), (2.5, 3.5)]);
                line(&[(-1.5, -3.3), (6.5, 1.3)]);
                line(&[(-1.5, 1.3), (6.5, -3.3)]);
            }
            Icon::Copy => {
                // A sheet in front of another.
                line(&[(-3.0, -2.5), (5.5, -2.5), (5.5, 6.0), (-3.0, 6.0), (-3.0, -2.5)]);
                line(&[(-5.5, 2.5), (-5.5, -6.0), (3.0, -6.0)]);
            }
            Icon::Reload => {
                // Two arcs chasing each other, each ending in an arrowhead: the usual refresh sign.
                let r = 5.5;
                let arc = |from: f32, to: f32| -> Vec<(f32, f32)> {
                    (0..=14)
                        .map(|i| {
                            let a = from + (to - from) * i as f32 / 14.0;
                            (r * a.cos(), r * a.sin())
                        })
                        .collect()
                };
                for (from, to) in [
                    (0.95 * std::f32::consts::PI, 1.72 * std::f32::consts::PI),
                    (-0.05 * std::f32::consts::PI, 0.72 * std::f32::consts::PI),
                ] {
                    line(&arc(from, to));
                    // Arrowhead: two short strokes sweeping back from the tip.
                    let (x, y) = (r * to.cos(), r * to.sin());
                    let back = to - std::f32::consts::FRAC_PI_2;
                    for spread in [-0.75f32, 0.75] {
                        let d = back + spread;
                        line(&[(x + 3.4 * d.cos(), y + 3.4 * d.sin()), (x, y)]);
                    }
                }
            }
            Icon::Undo => {
                // Counter-clockwise arc ending in an arrowhead pointing left, for Revert.
                let r = 5.5;
                let from = -0.75 * std::f32::consts::PI;
                let to = 0.65 * std::f32::consts::PI;
                let pts: Vec<(f32, f32)> = (0..=14)
                    .map(|i| {
                        let a = from + (to - from) * i as f32 / 14.0;
                        (r * a.cos(), r * a.sin())
                    })
                    .collect();
                line(&pts);
                let (x, y) = (r * from.cos(), r * from.sin());
                line(&[(x, y), (x + 0.5, y - 3.6)]);
                line(&[(x, y), (x + 3.6, y + 0.5)]);
            }
            Icon::Replace => {
                // Top bar transitioning down with a curved arrow into a replacement bar.
                line(&[(-5.0, -4.0), (5.0, -4.0)]);
                line(&[(0.0, -4.0), (0.0, 4.0)]);
                line(&[(-2.5, 1.5), (0.0, 4.0), (2.5, 1.5)]);
                line(&[(-5.0, 5.5), (5.0, 5.5)]);
            }
            Icon::ReplaceAll => {
                // Two replacement bars representing replacing every match.
                line(&[(-6.0, -4.5), (2.0, -4.5)]);
                line(&[(-6.0, 0.0), (2.0, 0.0)]);
                line(&[(4.5, -4.5), (4.5, 4.5)]);
                line(&[(2.2, 2.2), (4.5, 4.5), (6.8, 2.2)]);
                line(&[(-6.0, 4.5), (0.5, 4.5)]);
            }
            Icon::Diff => {
                // Plus above minus: the standard compact diff mark.
                line(&[(-4.0, -2.5), (4.0, -2.5)]);
                line(&[(0.0, -6.0), (0.0, 1.0)]);
                line(&[(-4.0, 4.5), (4.0, 4.5)]);
            }
            Icon::Star | Icon::StarFilled => {
                let points: Vec<Pos2> = (0..10)
                    .map(|i| {
                        let a = TAU * i as f32 / 10.0 - TAU / 4.0;
                        let r = if i % 2 == 0 { 7.0 } else { 3.0 };
                        p(r * a.cos(), r * a.sin() + 0.5)
                    })
                    .collect();
                if self == Icon::StarFilled {
                    // A star is star-shaped around its centre, so a fan of triangles fills it.
                    let mut mesh = egui::Mesh::default();
                    mesh.colored_vertex(p(0.0, 0.5), color);
                    for &point in &points {
                        mesh.colored_vertex(point, color);
                    }
                    for i in 0..10u32 {
                        mesh.add_triangle(0, 1 + i, 1 + (i + 1) % 10);
                    }
                    painter.add(Shape::mesh(mesh));
                }
                painter.add(Shape::closed_line(points, stroke));
            }
            Icon::Gear => {
                circle(0.0, 0.0, 2.2);
                circle(0.0, 0.0, 5.0);
                for i in 0..8 {
                    let a = TAU * i as f32 / 8.0;
                    line(&[(5.0 * a.cos(), 5.0 * a.sin()), (7.0 * a.cos(), 7.0 * a.sin())]);
                }
            }
            Icon::Command => {
                square(0.0, 0.0, 2.8, 0.0);
                for (sx, sy) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
                    circle(sx * 4.2, sy * 4.2, 1.9);
                }
            }
            Icon::Terminal => {
                line(&[(-6.0, -3.5), (-2.0, 0.0), (-6.0, 3.5)]);
                line(&[(0.5, 4.0), (6.0, 4.0)]);
            }
            Icon::Lines => {
                line(&[(-6.0, -4.5), (6.0, -4.5)]);
                line(&[(-6.0, 0.0), (6.0, 0.0)]);
                line(&[(-6.0, 4.5), (1.0, 4.5)]);
            }
            Icon::Edit => {
                closed(&[(-6.0, 6.0), (-5.2, 2.2), (2.5, -5.5), (5.5, -2.5), (-2.2, 5.2)]);
                line(&[(0.5, -3.0), (3.0, -0.5)]);
            }
            Icon::Check => {
                line(&[(-5.5, 0.5), (-1.5, 4.5), (5.5, -4.0)]);
            }
            Icon::Trash => {
                line(&[(-6.0, -3.5), (6.0, -3.5)]);
                line(&[(-2.0, -3.5), (-2.0, -6.0), (2.0, -6.0), (2.0, -3.5)]);
                line(&[(-4.5, -3.5), (-3.8, 6.0), (3.8, 6.0), (4.5, -3.5)]);
                line(&[(-1.5, -0.5), (-1.5, 3.5)]);
                line(&[(1.5, -0.5), (1.5, 3.5)]);
            }
            Icon::Scale => {
                // Two arrows pointing apart, corner to corner.
                line(&[(0.5, -0.5), (6.0, -6.0)]);
                line(&[(2.5, -6.0), (6.0, -6.0), (6.0, -2.5)]);
                line(&[(-0.5, 0.5), (-6.0, 6.0)]);
                line(&[(-2.5, 6.0), (-6.0, 6.0), (-6.0, 2.5)]);
            }
            Icon::Play => closed(&[(-3.5, -5.5), (5.5, 0.0), (-3.5, 5.5)]),
            Icon::Pause => {
                line(&[(-2.8, -5.0), (-2.8, 5.0)]);
                line(&[(2.8, -5.0), (2.8, 5.0)]);
            }
            Icon::Ban => {
                circle(0.0, 0.0, 6.0);
                line(&[(-4.2, -4.2), (4.2, 4.2)]);
            }
            Icon::Drain => {
                // An arrow dropping into a tray.
                line(&[(0.0, -6.0), (0.0, 2.0)]);
                line(&[(-3.5, -1.5), (0.0, 2.0), (3.5, -1.5)]);
                line(&[(-6.0, 2.5), (-6.0, 6.0), (6.0, 6.0), (6.0, 2.5)]);
            }
            Icon::Cluster => {
                let hexagon: Vec<(f32, f32)> = (0..6)
                    .map(|i| {
                        let a = TAU * i as f32 / 6.0 - TAU / 4.0;
                        (6.5 * a.cos(), 6.5 * a.sin())
                    })
                    .collect();
                closed(&hexagon);
                dot(0.0, 0.0);
            }
            Icon::Server => {
                painter.rect_stroke(
                    egui::Rect::from_center_size(p(0.0, -4.0), vec2(13.0, 6.0) * k),
                    1.5 * k,
                    stroke,
                    egui::StrokeKind::Inside,
                );
                painter.rect_stroke(
                    egui::Rect::from_center_size(p(0.0, 4.0), vec2(13.0, 6.0) * k),
                    1.5 * k,
                    stroke,
                    egui::StrokeKind::Inside,
                );
                dot(-3.5, -4.0);
                dot(-3.5, 4.0);
            }
            Icon::Grid => {
                for (x, y) in [(-3.5, -3.5), (3.5, -3.5), (-3.5, 3.5), (3.5, 3.5)] {
                    square(x, y, 2.5, 1.0);
                }
            }
            Icon::Sliders => {
                // The lines stop short of each knob.
                line(&[(-6.5, -4.0), (-4.9, -4.0)]);
                line(&[(-0.1, -4.0), (6.5, -4.0)]);
                line(&[(-6.5, 4.0), (0.1, 4.0)]);
                line(&[(4.9, 4.0), (6.5, 4.0)]);
                circle(-2.5, -4.0, 2.4);
                circle(2.5, 4.0, 2.4);
            }
            Icon::Network => {
                line(&[(-6.5, -3.0), (6.0, -3.0)]);
                line(&[(3.0, -6.0), (6.5, -3.0), (3.0, 0.0)]);
                line(&[(6.5, 3.0), (-6.0, 3.0)]);
                line(&[(-3.0, 0.0), (-6.5, 3.0), (-3.0, 6.0)]);
            }
            Icon::Database => {
                let top: Vec<(f32, f32)> = (0..=24)
                    .map(|i| {
                        let a = TAU * i as f32 / 24.0;
                        (6.0 * a.cos(), -4.5 + 2.5 * a.sin())
                    })
                    .collect();
                line(&top);
                line(&[(-6.0, -4.5), (-6.0, 4.5)]);
                line(&[(6.0, -4.5), (6.0, 4.5)]);
                let bottom: Vec<(f32, f32)> = (0..=12)
                    .map(|i| {
                        let a = TAU * i as f32 / 24.0;
                        (6.0 * a.cos(), 4.5 + 2.5 * a.sin())
                    })
                    .collect();
                line(&bottom);
            }
            Icon::Layers => {
                square(1.5, -1.5, 4.5, 1.0);
                line(&[(-6.5, -3.0), (-6.5, 6.5), (3.0, 6.5)]);
            }
            Icon::Pulse => line(&[
                (-7.0, 0.0),
                (-3.5, 0.0),
                (-1.5, -5.5),
                (1.5, 5.5),
                (3.5, 0.0),
                (7.0, 0.0),
            ]),
            Icon::Kubernetes | Icon::Helm | Icon::Istio | Icon::CertManager | Icon::K6 | Icon::GitHub => {
                brand(painter, self, center, size, color)
            }
            Icon::Shield => closed(&[
                (0.0, -7.0),
                (6.0, -4.5),
                (6.0, 0.5),
                (0.0, 7.0),
                (-6.0, 0.5),
                (-6.0, -4.5),
            ]),
            Icon::Diamond => closed(&[(0.0, -6.5), (6.5, 0.0), (0.0, 6.5), (-6.5, 0.0)]),
            Icon::Sparkle => closed(&[
                (0.0, -6.5),
                (1.7, -1.7),
                (6.5, 0.0),
                (1.7, 1.7),
                (0.0, 6.5),
                (-1.7, 1.7),
                (-6.5, 0.0),
                (-1.7, -1.7),
            ]),
            Icon::History => {
                // A clock stopped just past twelve: the hand runs from the centre up, then out.
                circle(0.0, 0.0, 5.5);
                dot(0.0, 0.0);
                line(&[(3.0, 1.8), (0.0, 0.0), (0.0, -3.6)]);
            }
            Icon::Contrast => {
                // A circle with its right half filled: light and dark side by side.
                circle(0.0, 0.0, 6.0);
                let half: Vec<Pos2> = (0..=16)
                    .map(|i| {
                        let a = -TAU / 4.0 + TAU / 2.0 * i as f32 / 16.0;
                        p(6.0 * a.cos(), 6.0 * a.sin())
                    })
                    .collect();
                painter.add(Shape::convex_polygon(half, color, Stroke::NONE));
            }
            Icon::Info => {
                circle(0.0, 0.0, 6.0);
                dot(0.0, -3.0);
                line(&[(0.0, -0.5), (0.0, 3.5)]);
            }
            Icon::Cloud => {
                // Three humps on one base: the shape every weather icon agrees on.
                line(&[(-6.0, 3.5), (6.0, 3.5)]);
                line(&arc(-3.4, 3.5, 2.6, PI, TAU));
                line(&arc(0.6, 3.5, 3.6, PI, TAU));
                line(&arc(4.6, 3.5, 2.5, PI, TAU));
            }
            Icon::Globe => {
                circle(0.0, 0.0, 6.5);
                line(&[(-6.5, 0.0), (6.5, 0.0)]);
                closed(&oval(0.0, 0.0, 2.9, 6.5));
            }
            Icon::Cube => {
                // An isometric box: the top face, then the two sides hanging off it.
                closed(&[(0.0, -6.5), (5.5, -3.2), (0.0, 0.0), (-5.5, -3.2)]);
                line(&[(-5.5, -3.2), (-5.5, 3.2), (0.0, 6.5), (0.0, 0.0)]);
                line(&[(5.5, -3.2), (5.5, 3.2), (0.0, 6.5)]);
            }
            Icon::Rocket => {
                closed(&[
                    (0.0, -7.0),
                    (2.6, -1.5),
                    (2.6, 2.5),
                    (0.0, 5.0),
                    (-2.6, 2.5),
                    (-2.6, -1.5),
                ]);
                circle(0.0, -1.5, 1.6);
                line(&[(2.6, 0.5), (5.2, 3.0), (2.6, 3.0)]);
                line(&[(-2.6, 0.5), (-5.2, 3.0), (-2.6, 3.0)]);
            }
            Icon::Lock => {
                // A shackle over a body, with a keyhole in it.
                line(&arc(0.0, 0.0, 3.2, PI, TAU));
                line(&[(-3.2, 0.0), (-3.2, 1.5)]);
                line(&[(3.2, 0.0), (3.2, 1.5)]);
                painter.rect_stroke(
                    egui::Rect::from_center_size(p(0.0, 4.0), vec2(10.0, 6.5) * k),
                    1.4 * k,
                    stroke,
                    egui::StrokeKind::Inside,
                );
                dot(0.0, 3.0);
                line(&[(0.0, 3.0), (0.0, 5.2)]);
            }
            Icon::Key => {
                circle(-4.0, -1.0, 2.6);
                line(&[(-1.4, -1.0), (5.6, -1.0)]);
                line(&[(1.6, -1.0), (1.6, 2.0)]);
                line(&[(4.6, -1.0), (4.6, 3.0)]);
            }
            Icon::Bug => {
                closed(&oval(0.0, 1.2, 3.4, 4.2));
                circle(0.0, -4.6, 1.7);
                line(&[(-1.1, -5.8), (-2.8, -7.0)]);
                line(&[(1.1, -5.8), (2.8, -7.0)]);
                for (y, dy) in [(-1.5, -1.2), (1.2, 0.0), (3.9, 1.2)] {
                    line(&[(-3.2, y), (-6.0, y + dy)]);
                    line(&[(3.2, y), (6.0, y + dy)]);
                }
            }
            Icon::Wrench => {
                // An open jaw on a handle running down to the right.
                line(&arc(-3.9, -3.9, 3.0, 0.35 * PI, 1.65 * PI));
                line(&[(-2.0, -2.0), (5.6, 5.6)]);
            }
            Icon::Gauge => {
                // A dial with its needle, for usage and limits.
                line(&arc(0.0, 1.5, 5.5, PI, TAU));
                line(&[(-5.5, 1.5), (-4.3, 1.5)]);
                line(&[(4.3, 1.5), (5.5, 1.5)]);
                line(&[(0.0, 1.5), (3.6, -3.0)]);
                dot(0.0, 1.5);
            }
            Icon::Code => {
                line(&[(-3.6, -4.4), (-7.0, 0.0), (-3.6, 4.4)]);
                line(&[(3.6, -4.4), (7.0, 0.0), (3.6, 4.4)]);
                line(&[(1.4, -5.6), (-1.4, 5.6)]);
            }
            Icon::Branch => {
                circle(-3.6, -4.8, 1.6);
                circle(-3.6, 4.8, 1.6);
                circle(3.6, 3.4, 1.6);
                line(&[(-3.6, -3.2), (-3.6, 3.2)]);
                line(&[(-3.6, 0.4), (-1.4, 1.2), (1.8, 2.2), (3.6, 2.6)]);
            }
            Icon::Flame => {
                closed(&[
                    (0.0, -7.0),
                    (3.2, -2.0),
                    (3.8, 1.5),
                    (2.2, 4.8),
                    (0.0, 6.0),
                    (-2.2, 4.8),
                    (-3.8, 1.5),
                    (-3.2, -2.0),
                ]);
                line(&[(0.0, 0.5), (1.6, 3.0), (0.0, 5.0), (-1.6, 3.0), (0.0, 0.5)]);
            }
            Icon::Bolt => closed(&[
                (1.6, -7.0),
                (-4.2, 0.6),
                (-0.6, 0.6),
                (-1.6, 7.0),
                (4.2, -0.6),
                (0.6, -0.6),
            ]),
            Icon::Tag => {
                closed(&[(-7.0, 0.0), (-3.2, -4.4), (6.0, -4.4), (6.0, 4.4), (-3.2, 4.4)]);
                circle(-2.0, 0.0, 1.2);
            }
            Icon::Folder => {
                line(&[(-6.5, -4.4), (-1.6, -4.4), (-0.6, -2.0), (6.5, -2.0)]);
                line(&[(-6.5, -4.4), (-6.5, 5.5), (6.5, 5.5), (6.5, -2.0)]);
            }
            Icon::Book => {
                closed(&[(-6.2, -4.2), (-0.5, -5.2), (-0.5, 4.8), (-6.2, 4.0)]);
                closed(&[(0.5, -5.2), (6.2, -4.2), (6.2, 4.0), (0.5, 4.8)]);
            }
            Icon::Pin => {
                circle(0.0, -3.0, 3.4);
                line(&[(-2.4, 0.4), (0.0, 7.0)]);
                line(&[(2.4, 0.4), (0.0, 7.0)]);
                dot(0.0, -3.0);
            }
            Icon::Anchor => {
                circle(0.0, -5.6, 1.5);
                line(&[(0.0, -4.1), (0.0, 6.2)]);
                line(&[(-3.6, -2.6), (3.6, -2.6)]);
                line(&arc(0.0, 1.0, 5.2, 0.15 * PI, 0.85 * PI));
            }
            Icon::Eye => {
                // Two arcs meeting at the corners: a lens, with a pupil inside it.
                let top: Vec<(f32, f32)> = (0..=16)
                    .map(|i| {
                        let x = -6.4 + 12.8 * i as f32 / 16.0;
                        (x, -4.4 * (1.0 - (x / 6.4).powi(2)))
                    })
                    .collect();
                let mut outline = top.clone();
                outline.extend(top.iter().rev().map(|&(x, y)| (x, -y)));
                closed(&outline);
                circle(0.0, 0.0, 2.0);
            }
            Icon::Compass => {
                circle(0.0, 0.0, 6.5);
                closed(&[(0.0, -4.6), (1.9, 0.0), (0.0, 4.6), (-1.9, 0.0)]);
            }
            Icon::Flag => {
                line(&[(-4.6, -6.8), (-4.6, 6.8)]);
                closed(&[(-4.6, -6.4), (5.8, -6.4), (5.8, -0.6), (-4.6, -0.6)]);
            }
            Icon::Chart => {
                // Three bars, filled so they read at avatar size.
                for (x, top) in [(-5.4, 1.4), (0.0, -3.0), (5.4, 3.2)] {
                    painter.rect_filled(
                        egui::Rect::from_min_max(p(x - 1.2, top), p(x + 1.2, 6.0)),
                        0.5 * k,
                        color,
                    );
                }
            }
            Icon::Moon => {
                // A crescent: the left of one circle, closed by the left of another beside it.
                line(&arc(0.0, 0.0, 6.4, 0.425 * PI, 1.575 * PI));
                line(&arc(3.0, 0.0, 6.4, 1.425 * PI, 0.575 * PI));
            }
            Icon::Sun => {
                circle(0.0, 0.0, 3.2);
                for i in 0..8 {
                    let a = TAU * i as f32 / 8.0;
                    line(&[(4.6 * a.cos(), 4.6 * a.sin()), (6.8 * a.cos(), 6.8 * a.sin())]);
                }
            }
            Icon::Snowflake => {
                for i in 0..3 {
                    let a = TAU * i as f32 / 3.0 - TAU / 4.0;
                    let (dx, dy) = (6.6 * a.cos(), 6.6 * a.sin());
                    line(&[(-dx, -dy), (dx, dy)]);
                    for side in [-1.0f32, 1.0] {
                        let b = a + side * 0.6;
                        let (x, y) = (dx * 0.62, dy * 0.62);
                        line(&[(x, y), (x + 2.6 * b.cos(), y + 2.6 * b.sin())]);
                    }
                }
            }
            Icon::Waves => {
                for y in [-4.0, 0.0, 4.0] {
                    let wave: Vec<(f32, f32)> = (0..=16)
                        .map(|i| {
                            let x = -6.5 + 13.0 * i as f32 / 16.0;
                            (x, y + 1.5 * (x * 1.1).sin())
                        })
                        .collect();
                    line(&wave);
                }
            }
            Icon::Signal => {
                dot(0.0, 5.2);
                for r in [3.2, 5.8, 8.2] {
                    line(&arc(0.0, 5.2, r, 1.25 * PI, 1.75 * PI));
                }
            }
            Icon::Person => {
                circle(0.0, -3.4, 2.8);
                line(&arc(0.0, 6.0, 5.2, 1.15 * PI, 1.85 * PI));
            }
            Icon::Bell => {
                line(&arc(0.0, 1.0, 4.6, PI, TAU));
                line(&[(-4.6, 1.0), (-4.6, 4.4)]);
                line(&[(4.6, 1.0), (4.6, 4.4)]);
                line(&[(-6.2, 4.4), (6.2, 4.4)]);
                dot(0.0, 6.2);
            }
        }
    }
}

/// Turns the two-tone cert-manager logo into a white shape tinted like the other icons: its blue
/// body stays, and the white details become holes.
fn silhouette(image: &mut egui::ColorImage) {
    const BLUE_RED: f32 = 50.0;
    for px in image.pixels_mut() {
        let [r, _, _, a] = px.to_array();
        if a == 0 {
            continue;
        }
        // Premultiplied: undo it to compare the red channel with the logo's blue (r = 50) and white.
        let red = r as f32 * 255.0 / a as f32;
        let body = 1.0 - ((red - BLUE_RED) / (255.0 - BLUE_RED)).clamp(0.0, 1.0);
        let alpha = (a as f32 * body).round() as u8;
        *px = Color32::from_rgba_premultiplied(alpha, alpha, alpha, alpha);
    }
}

/// The logo for `icon`, rasterized once per context and tinted to `color`.
fn brand(painter: &egui::Painter, icon: Icon, center: Pos2, size: f32, color: Color32) {
    let (name, svg) = match icon {
        Icon::Kubernetes => ("kubernetes", include_str!("../../assets/brands/kubernetes.svg")),
        Icon::Helm => ("helm", include_str!("../../assets/brands/helm.svg")),
        Icon::CertManager => ("cert-manager", include_str!("../../assets/brands/cert-manager.svg")),
        Icon::K6 => ("k6", include_str!("../../assets/brands/k6.svg")),
        Icon::GitHub => ("github", include_str!("../../assets/brands/ai/github.svg")),
        _ => ("istio", include_str!("../../assets/brands/istio.svg")),
    };
    let ctx = painter.ctx();
    let id = egui::Id::unique(("brand-icon", name));
    let texture = match ctx.data(|d| d.get_temp::<egui::TextureHandle>(id)) {
        Some(texture) => texture,
        None => {
            // Simple Icons logos are one path: fill it white, so the tint colours it.
            let svg = if icon == Icon::CertManager {
                svg.to_string()
            } else {
                // A logo that already sets its fill (the GitHub mark uses currentColor) is recoloured
                // in place: a second `fill` attribute would make the SVG unreadable.
                if svg.contains(" fill=") {
                    svg.replace("currentColor", "#fff")
                } else {
                    svg.replacen("<svg ", "<svg fill=\"#fff\" ", 1)
                }
            };
            let Ok(mut image) = egui_extras::image::load_svg_bytes_with_size(
                svg.as_bytes(),
                egui::SizeHint::Width(96),
                &Default::default(),
            ) else {
                return;
            };
            if icon == Icon::CertManager {
                silhouette(&mut image);
            }
            let texture = ctx.load_texture(format!("brand-{name}"), image, egui::TextureOptions::LINEAR);
            ctx.data_mut(|d| d.insert_temp(id, texture.clone()));
            texture
        }
    };
    let uv = egui::Rect::from_min_max(Pos2::ZERO, egui::pos2(1.0, 1.0));
    painter.image(
        texture.id(),
        egui::Rect::from_center_size(center, vec2(size, size)),
        uv,
        color,
    );
}

/// Reserves `size` square and paints `icon` in it.
pub fn show(ui: &mut egui::Ui, icon: Icon, size: f32, color: Color32) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::Vec2::splat(size), egui::Sense::hover());
    icon.paint(ui.painter(), rect.center(), size, color);
    response
}

/// LobeHub AI provider logo, rendered from its bundled static SVG asset.
pub fn provider(ui: &mut egui::Ui, provider: crate::ai::Provider, size: f32, color: Color32) -> egui::Response {
    use crate::ai::Provider;

    if provider == Provider::Custom {
        return show(ui, Icon::Network, size, color);
    }
    let (name, svg, multicolor) = match provider {
        Provider::OpenAi => ("openai", include_str!("../../assets/brands/ai/openai.svg"), false),
        Provider::Anthropic | Provider::CustomClaude => {
            ("anthropic", include_str!("../../assets/brands/ai/anthropic.svg"), false)
        }
        Provider::Gemini => ("gemini", include_str!("../../assets/brands/ai/gemini-color.svg"), true),
        Provider::Xai => ("xai", include_str!("../../assets/brands/ai/xai.svg"), false),
        Provider::DeepSeek => (
            "deepseek",
            include_str!("../../assets/brands/ai/deepseek-color.svg"),
            true,
        ),
        Provider::Mistral => (
            "mistral",
            include_str!("../../assets/brands/ai/mistral-color.svg"),
            true,
        ),
        Provider::Groq => ("groq", include_str!("../../assets/brands/ai/groq.svg"), false),
        Provider::Cerebras => ("cerebras", include_str!("../../assets/brands/ai/cerebras.svg"), false),
        Provider::OpenRouter => (
            "openrouter",
            include_str!("../../assets/brands/ai/openrouter-color.svg"),
            true,
        ),
        Provider::Together => (
            "together",
            include_str!("../../assets/brands/ai/together-color.svg"),
            true,
        ),
        Provider::Fireworks => (
            "fireworks",
            include_str!("../../assets/brands/ai/fireworks-color.svg"),
            true,
        ),
        Provider::Perplexity => (
            "perplexity",
            include_str!("../../assets/brands/ai/perplexity-color.svg"),
            true,
        ),
        Provider::Cohere => ("cohere", include_str!("../../assets/brands/ai/cohere-color.svg"), true),
        Provider::Nvidia => ("nvidia", include_str!("../../assets/brands/ai/nvidia-color.svg"), true),
        Provider::HuggingFace => (
            "huggingface",
            include_str!("../../assets/brands/ai/huggingface-color.svg"),
            true,
        ),
        Provider::Cloudflare => (
            "cloudflare",
            include_str!("../../assets/brands/ai/cloudflare-color.svg"),
            true,
        ),
        Provider::Novita => ("novita", include_str!("../../assets/brands/ai/novita-color.svg"), true),
        Provider::GitHub => ("github", include_str!("../../assets/brands/ai/github.svg"), false),
        Provider::Custom => unreachable!(),
    };
    let ctx = ui.ctx().clone();
    let id = egui::Id::unique(("lobe-provider-icon", name));
    let texture = match ctx.data(|d| d.get_temp::<egui::TextureHandle>(id)) {
        Some(texture) => texture,
        None => {
            let owned;
            let svg = if multicolor {
                svg
            } else {
                owned = svg.replace("currentColor", "#ffffff");
                &owned
            };
            let Ok(image) = egui_extras::image::load_svg_bytes_with_size(
                svg.as_bytes(),
                egui::SizeHint::Width(96),
                &Default::default(),
            ) else {
                return ui.allocate_response(egui::Vec2::splat(size), egui::Sense::hover());
            };
            let texture = ctx.load_texture(format!("lobe-provider-{name}"), image, egui::TextureOptions::LINEAR);
            ctx.data_mut(|d| d.insert_temp(id, texture.clone()));
            texture
        }
    };
    let (rect, response) = ui.allocate_exact_size(egui::Vec2::splat(size), egui::Sense::hover());
    let uv = egui::Rect::from_min_max(Pos2::ZERO, egui::pos2(1.0, 1.0));
    // This wordmark has more visual weight at the top of its SVG viewBox than the other
    // bundled provider marks, so lower it slightly to align optically in compact tab rows.
    let image_rect = if provider == Provider::Anthropic {
        rect.translate(egui::vec2(0.0, 4.0))
    } else {
        rect
    };
    ui.painter().image(
        texture.id(),
        image_rect,
        uv,
        if multicolor { Color32::WHITE } else { color },
    );
    response
}

/// Paint the AI provider mark associated with an MCP client, falling back to a terminal glyph
/// for clients whose branding is not part of the bundled provider icon set.
pub fn client(ui: &mut egui::Ui, client: crate::mcp::install::Client, size: f32, color: Color32) -> egui::Response {
    use crate::ai::Provider;
    use crate::mcp::install::Client;
    let provider = match client {
        Client::Claude | Client::ClaudeDesktop => Some(Provider::Anthropic),
        Client::Codex => Some(Provider::OpenAi),
        Client::Gemini | Client::Antigravity => Some(Provider::Gemini),
        Client::Copilot => Some(Provider::GitHub),
        _ => None,
    };
    match provider {
        Some(provider) => self::provider(ui, provider, size, color),
        None => show(ui, Icon::Terminal, size, color),
    }
}
