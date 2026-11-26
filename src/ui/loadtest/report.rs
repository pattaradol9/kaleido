//! A finished run, read in the app; and the tiles and charts the live view shares with it.

use eframe::egui::{self, Align, Layout, RichText};

use super::{Ask, Env, LoadTestState, code, muted, titled, verdict_color, when};
use crate::app::Action;
use crate::k8s::util;
use crate::loadtest::report::{self as reports, Report, figure};
use crate::loadtest::stats::Point;
use crate::task::Task;
use crate::theme::{Palette, Weight as _};
use crate::ui::{self as kit, Button, Icon, charts, overview, pad, space, text};

pub(super) fn millis(value: Option<f64>) -> String {
    value.map_or("—".into(), |v| format!("{} ms", figure(v)))
}

/// A row of stat tiles like the overview's: `(label, value, caption, colour of its dot)`.
pub(super) fn tiles(ui: &mut egui::Ui, items: &[(&str, String, String, egui::Color32)], p: &Palette) {
    let columns = if ui.available_width() >= 760.0 { items.len() } else { 2 };
    for row in items.chunks(columns.max(1)) {
        kit::card_columns(ui, columns.max(1), |cols| {
            for (ui, (label, value, caption, color)) in cols.iter_mut().zip(row) {
                overview::stat(ui, label, value, caption, *color, p, |_| {});
            }
        });
        kit::card_gap(ui);
    }
}

#[allow(clippy::too_many_arguments)]
fn chart(
    ui: &mut egui::Ui,
    lines: &[charts::Line],
    span: (f64, f64),
    length: f64,
    limit: Option<f64>,
    format: &dyn Fn(f64) -> String,
    height: f32,
    p: &Palette,
) {
    charts::timeline(
        ui,
        lines,
        &charts::Timeline {
            span,
            shade: Some((0.0, length)),
            limit,
            format,
            height,
        },
        p,
    );
}

/// A card's title, series name, note, `(seconds, value)` points and unit.
type SmallChart = (&'static str, &'static str, String, Vec<(f64, f64)>, &'static str);

/// A chart's title, series name and `(seconds, value)` points.
type Series = (&'static str, &'static str, Vec<(f64, f64)>);

/// The charts of k6's own figures, live or in a report.
pub(super) fn load_charts(
    ui: &mut egui::Ui,
    points: &[Point],
    span: (f64, f64),
    length: f64,
    limit: Option<f64>,
    p: &Palette,
) {
    let series = |pick: &dyn Fn(&Point) -> Option<f64>| -> Vec<(f64, f64)> {
        points.iter().filter_map(|pt| Some((pt.t, pick(pt)?))).collect()
    };
    titled(ui, "Response time", "shaded while k6 ran", p, |ui| {
        chart(
            ui,
            &[
                charts::Line {
                    name: "p50",
                    points: series(&|pt| pt.p50),
                    color: p.tint(p.accent, p.card, 0.5),
                },
                charts::Line {
                    name: "p95",
                    points: series(&|pt| pt.p95),
                    color: p.accent,
                },
                charts::Line {
                    name: "p99",
                    points: series(&|pt| pt.p99),
                    color: p.tint(p.text, p.accent, 0.55),
                },
            ],
            span,
            length,
            limit,
            &|v| format!("{} ms", figure(v)),
            200.0,
            p,
        );
    });
    let latest = |pick: &dyn Fn(&Point) -> f64| points.iter().map(pick).fold(0.0, f64::max);
    kit::card_columns(ui, 3, |cols| {
        let cards: [SmallChart; 3] = [
            (
                "Requests per second",
                "req/s",
                format!("peak {}", figure(latest(&|pt| pt.rps).round())),
                series(&|pt| Some(pt.rps)),
                "",
            ),
            (
                "Virtual users",
                "VUs",
                format!("peak {}", figure(latest(&|pt| pt.vus))),
                series(&|pt| Some(pt.vus)),
                "",
            ),
            (
                "Failed requests",
                "failed",
                format!("peak {} %", figure(latest(&|pt| pt.errors))),
                series(&|pt| Some(pt.errors)),
                " %",
            ),
        ];
        for (ui, (title, name, note, data, unit)) in cols.iter_mut().zip(cards) {
            titled(ui, title, &note, p, |ui| {
                chart(
                    ui,
                    &[charts::Line {
                        name,
                        points: data,
                        color: p.accent,
                    }],
                    span,
                    length,
                    None,
                    &|v| format!("{}{unit}", figure(v)),
                    130.0,
                    p,
                );
            });
        }
    });
}

pub(super) fn show(ui: &mut egui::Ui, state: &mut LoadTestState, env: &Env, actions: &mut Vec<Action>) {
    let p = env.p;
    let ctx = ui.ctx().clone();
    let (mut back, mut export, mut delete) = (false, false, false);
    let exporting = state.export.is_some();
    let Some(report) = state.report.as_mut() else {
        return;
    };
    kit::toolbar(ui, |ui| {
        back = ui.add(Button::new("Back", p).icon(Icon::ChevronLeft)).clicked();
        ui.add_space(space::S);
        ui.label(RichText::new(&report.script).size(text::L).semibold().color(p.text));
        kit::pill(ui, report.verdict.label(), verdict_color(report.verdict, p), p);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            export = ui
                .add_enabled(!exporting, Button::new("Export HTML…", p))
                .on_hover_text("Save this report as one file to keep or share")
                .clicked();
            if env.save {
                delete = ui.add(Button::new("Delete", p).icon(Icon::Trash)).clicked();
            }
        });
    });
    let mut edited = false;
    kit::scroll_to_edge(ui, pad::PAGE_X, |ui| {
        edited = body(ui, report, p);
    });
    if edited
        && env.save
        && let Err(err) = reports::save_in(&reports::dir(), report)
    {
        super::toast_error(actions, &err);
    }
    if export {
        let name = reports::file_name(report);
        let html = reports::html(report);
        state.export = Some(Task::spawn(&ctx, async move {
            let html = html?;
            let Some(file) = rfd::AsyncFileDialog::new()
                .set_title("Export the report")
                .set_file_name(name)
                .add_filter("HTML", &["html"])
                .save_file()
                .await
            else {
                return Ok(None);
            };
            let path = file.path().to_path_buf();
            tokio::fs::write(&path, html)
                .await
                .map_err(|err| anyhow::anyhow!("couldn't write {}: {err}", path.display()))?;
            Ok(Some(path))
        }));
    }
    if delete {
        state.ask = Some(Ask::DeleteReport);
    }
    if back {
        state.report = None;
        state.history = None;
    }
}

/// The report's cards; returns true when the notes were edited and left.
fn body(ui: &mut egui::Ui, report: &mut Report, p: &Palette) -> bool {
    let t = report.totals.clone();
    let last = match &report.knee {
        Some(knee) => (
            "Within p95 limit",
            format!("≈ {}/s", figure(knee.rps_within)),
            format!(
                "over {} ms from ~{} VUs, at {}",
                figure(knee.limit_ms),
                figure(knee.vus),
                charts::clock(knee.t)
            ),
            p.warning,
        ),
        None => (
            "Dropped",
            figure(t.dropped as f64),
            if t.dropped > 0 {
                "k6 could not keep up".into()
            } else {
                "iterations".into()
            },
            if t.dropped > 0 { p.warning } else { p.ok },
        ),
    };
    let checks = if t.checks_passed + t.checks_failed > 0 {
        format!("{} failed checks", figure(t.checks_failed as f64))
    } else {
        "of all requests".into()
    };
    tiles(
        ui,
        &[
            (
                "p95",
                millis(t.p95),
                format!("p50 {}", millis(t.p50)),
                verdict_color(report.verdict, p),
            ),
            ("p99", millis(t.p99), "response time".into(), p.accent),
            (
                "Failed",
                format!("{} %", figure(t.errors)),
                checks,
                if t.errors > 0.0 { p.error } else { p.ok },
            ),
            (
                "Requests/s",
                figure(t.rps),
                format!("{} requests", figure(t.requests as f64)),
                p.accent,
            ),
            (
                "Iterations",
                t.iterations.map_or("—".into(), |count| figure(count as f64)),
                t.iterations_per_second.map_or("rate unavailable".into(), |rate| {
                    format!("{} TPS · iterations/s", figure(rate))
                }),
                p.accent,
            ),
            last,
        ],
        p,
    );
    titled(ui, "Run", &when(report.started_ms), p, |ui| {
        if !report.message.is_empty() {
            code(ui, &report.message, p);
        }
        kit::card_rows(ui, p, |ui| {
            if !report.targets.is_empty() {
                kit::kv(ui, "Target", report.targets.join(", "), p);
            }
            kit::kv(ui, "Cluster", report.context.clone(), p);
            if let Some(workloads) = &report.selected_workloads {
                let names = workloads.iter().map(ToString::to_string).collect::<Vec<_>>().join(", ");
                kit::kv(
                    ui,
                    "Recorded workloads",
                    if names.is_empty() { "None".into() } else { names },
                    p,
                );
            } else if !report.namespaces.is_empty() {
                kit::kv(ui, "Recorded namespaces", report.namespaces.join(", "), p);
            }
            let script = match report.script_version {
                0 => report.script.clone(),
                n => format!("{} (version {n})", report.script),
            };
            kit::kv(ui, "Script", script, p);
            kit::kv(
                ui,
                "Load",
                format!(
                    "{} · up to {} VUs · k6 {}",
                    charts::clock(report.duration_secs),
                    t.max_vus,
                    report.k6_version
                ),
                p,
            );
            if !report.tester.is_empty() {
                kit::kv(ui, "Tester", report.tester.clone(), p);
            }
        });
    });
    if !report.thresholds.is_empty() {
        let failed = report.thresholds.iter().filter(|t| !t.passed).count();
        let figure = match failed {
            0 => "all passed".to_string(),
            n => format!("{n} failed"),
        };
        titled(ui, "Thresholds", &figure, p, |ui| {
            let headers = [
                ("Metric", None),
                ("Threshold", Some(160.0)),
                ("Measured", Some(120.0)),
                ("Result", Some(100.0)),
            ];
            let list = &report.thresholds;
            kit::data_table(ui, "loadtest-thresholds", &headers, list.len(), p, |ui, row, column| {
                let t = &list[row];
                match column {
                    0 => {
                        ui.label(RichText::new(&t.metric).monospace().size(text::S));
                    }
                    1 => {
                        ui.label(RichText::new(&t.expression).monospace().size(text::S));
                    }
                    2 => {
                        ui.label(&t.actual);
                    }
                    _ => {
                        let (word, color) = if t.passed {
                            ("Passed", p.ok)
                        } else {
                            ("Failed", p.error)
                        };
                        kit::pill(ui, word, color, p);
                    }
                }
            });
        });
    }
    let mut edited = false;
    titled(ui, "Notes", "saved with the report", p, |ui| {
        let response = ui.add(
            egui::TextEdit::multiline(&mut report.notes)
                .hint_text("What you conclude, what to change, when to run again")
                .desired_width(f32::INFINITY)
                .desired_rows(3),
        );
        edited = response.lost_focus();
    });

    let times = report
        .generator
        .iter()
        .map(|g| g.t)
        .chain(report.workloads.iter().flat_map(|w| w.samples.iter().map(|s| s.t)))
        .chain(report.points.iter().map(|pt| pt.t));
    let (from, to) = times.fold((0.0_f64, report.duration_secs.max(1.0)), |(a, b), t| {
        (a.min(t), b.max(t))
    });
    let span = (from, to);
    let length = report.duration_secs;
    if !report.points.is_empty() {
        let limit = report.knee.as_ref().map(|k| k.limit_ms);
        load_charts(ui, &report.points, span, length, limit, p);
    }
    if !report.phases.is_empty() {
        titled(ui, "Where a request spends its time", "averages", p, |ui| {
            let widest = report.phases.iter().map(|ph| ph.avg).fold(1e-9, f64::max);
            let headers = [
                ("Phase", Some(180.0)),
                ("Share of the slowest", None),
                ("Average", Some(90.0)),
            ];
            let list = &report.phases;
            kit::data_table(ui, "loadtest-phases", &headers, list.len(), p, |ui, row, column| {
                let phase = &list[row];
                match column {
                    0 => {
                        ui.label(&phase.name);
                    }
                    1 => kit::bar(ui, (phase.avg / widest) as f32, p.accent, p),
                    _ => {
                        ui.label(format!("{} ms", figure(phase.avg)));
                    }
                }
            });
        });
    }
    if !report.endpoints.is_empty() {
        let note = format!("{}", report.endpoints.len());
        titled(ui, "Endpoints", &note, p, |ui| {
            let headers = [
                ("Endpoint", None),
                ("Requests", Some(90.0)),
                ("p50", Some(80.0)),
                ("p95", Some(80.0)),
                ("p99", Some(80.0)),
                ("Failed", Some(70.0)),
            ];
            let list = &report.endpoints;
            kit::data_table(ui, "loadtest-endpoints", &headers, list.len(), p, |ui, row, column| {
                let e = &list[row];
                let value = match column {
                    0 => {
                        let name = format!("{} {}", e.method, e.path);
                        ui.add(egui::Label::new(RichText::new(&name).monospace().size(text::S)).truncate())
                            .on_hover_text(name.clone());
                        return;
                    }
                    1 => figure(e.requests as f64),
                    2 => millis(Some(e.p50)),
                    3 => millis(Some(e.p95)),
                    4 => millis(Some(e.p99)),
                    _ => format!("{} %", figure(e.errors)),
                };
                ui.label(value);
            });
        });
    }
    workloads(ui, report, span, length, p);
    if !report.events.is_empty() {
        titled(ui, "Events during the run", &report.events.len().to_string(), p, |ui| {
            let headers = [("Time", Some(70.0)), ("Event", None)];
            let list = &report.events;
            kit::data_table(ui, "loadtest-events", &headers, list.len(), p, |ui, row, column| {
                let e = &list[row];
                if column == 0 {
                    ui.label(charts::clock(e.t));
                } else {
                    ui.add(egui::Label::new(&e.text).truncate()).on_hover_text(&e.text);
                }
            });
        });
    }
    machines(ui, report, span, length, p);
    if !report.warnings.is_empty() {
        titled(ui, "Missing from this report", "", p, |ui| {
            for warning in &report.warnings {
                muted(ui, warning, p);
            }
        });
    }
    edited
}

fn workloads(ui: &mut egui::Ui, report: &Report, span: (f64, f64), length: f64, p: &Palette) {
    for w in &report.workloads {
        let pods = w.samples.iter().map(|s| s.replicas);
        let (low, high) = (pods.clone().min().unwrap_or(0), pods.max().unwrap_or(0));
        let pods = if low == high {
            format!("{low} pod(s)")
        } else {
            format!("{low}–{high} pods")
        };
        let note = format!("{pods} · {} restart(s)", w.restarts);
        titled(ui, &format!("{}/{}", w.namespace, w.name), &note, p, |ui| {
            let set = |v: f64, f: fn(f64) -> String| if v > 0.0 { f(v) } else { "none".into() };
            muted(
                ui,
                format!(
                    "Average per pod · CPU {} / {} · memory {} / {} (request / limit) · {}",
                    set(w.cpu_request, util::fmt_cpu),
                    set(w.cpu_limit, util::fmt_cpu),
                    set(w.memory_request, util::fmt_bytes),
                    set(w.memory_limit, util::fmt_bytes),
                    w.images.join(", "),
                ),
                p,
            );
            ui.add_space(space::S);
            let mib = 1024.0 * 1024.0;
            kit::card_columns(ui, 2, |cols| {
                let series: [LimitedChart; 2] = [
                    (
                        "CPU",
                        "CPU",
                        w.samples.iter().filter_map(|s| Some((s.t, s.cpu?))).collect(),
                        w.cpu_limit,
                        "m",
                    ),
                    (
                        "Memory",
                        "memory",
                        w.samples.iter().filter_map(|s| Some((s.t, s.memory? / mib))).collect(),
                        w.memory_limit / mib,
                        " MiB",
                    ),
                ];
                for (ui, (title, name, points, limit, unit)) in cols.iter_mut().zip(series) {
                    kit::caption(ui, title, p);
                    chart(
                        ui,
                        &[charts::Line {
                            name,
                            points,
                            color: p.accent,
                        }],
                        span,
                        length,
                        (limit > 0.0).then_some(limit),
                        &|v| format!("{}{unit}", figure(v.round())),
                        120.0,
                        p,
                    );
                }
            });
        });
    }
}

/// A chart's title, series name, `(seconds, value)` points, limit and unit.
type LimitedChart = (&'static str, &'static str, Vec<(f64, f64)>, f64, &'static str);

fn machines(ui: &mut egui::Ui, report: &Report, span: (f64, f64), length: f64, p: &Palette) {
    if !report.generator.is_empty() {
        titled(ui, "This computer", "a busy load generator measures itself", p, |ui| {
            let percent = |v: f64| format!("{} %", figure(v.round()));
            kit::card_columns(ui, 2, |cols| {
                let series: [Series; 2] = [
                    ("CPU", "CPU", report.generator.iter().map(|g| (g.t, g.cpu)).collect()),
                    (
                        "Memory",
                        "memory",
                        report.generator.iter().map(|g| (g.t, g.memory)).collect(),
                    ),
                ];
                for (ui, (title, name, points)) in cols.iter_mut().zip(series) {
                    kit::caption(ui, title, p);
                    chart(
                        ui,
                        &[charts::Line {
                            name,
                            points,
                            color: p.accent,
                        }],
                        span,
                        length,
                        None,
                        &percent,
                        120.0,
                        p,
                    );
                }
            });
        });
    }
    if !report.nodes.is_empty() {
        titled(ui, "Nodes", "peaks during the run", p, |ui| {
            let headers = [
                ("Node", None),
                ("Peak CPU", Some(100.0)),
                ("Peak memory", Some(110.0)),
                ("Ready", Some(130.0)),
            ];
            let list = &report.nodes;
            kit::data_table(ui, "loadtest-nodes", &headers, list.len(), p, |ui, row, column| {
                let n = &list[row];
                let share = |v: Option<f64>| v.map_or("—".into(), |v| format!("{} %", figure(v)));
                match column {
                    0 => {
                        ui.add(egui::Label::new(&n.name).truncate());
                    }
                    1 => {
                        ui.label(share(n.cpu_peak));
                    }
                    2 => {
                        ui.label(share(n.memory_peak));
                    }
                    _ => {
                        let (word, color) = if n.became_unready {
                            ("Was not ready", p.error)
                        } else {
                            ("Throughout", p.ok)
                        };
                        kit::pill(ui, word, color, p);
                    }
                }
            });
        });
    }
}
