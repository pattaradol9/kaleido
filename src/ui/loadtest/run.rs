//! Step 3: the load about to be sent, and the run while it happens.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, RichText};
use tokio::sync::watch;

use super::pipeline;
use super::report::{load_charts, millis, tiles};
use super::workspace::{Running, Step, Workspace};
use super::{Ask, Env, LoadTestState, bullets, code, dialog, muted, titled, toast_error};
use crate::app::Action;
use crate::k8s::util;
use crate::loadtest::k6::Inspect;
use crate::loadtest::preflight::{Finding, Group, Level};
use crate::loadtest::report::{self as reports, figure};
use crate::loadtest::run;
use crate::task::Task;
use crate::theme::Palette;
use crate::ui::{self as kit, Button, Icon, charts, flow, size, space};

/// The VUs over time of every scenario together, when all of them are set in VUs.
fn vus_plan(inspect: &Inspect) -> Option<Vec<(f64, f64)>> {
    if inspect.scenarios.iter().any(|s| s.vus_plan.is_empty()) {
        return None;
    }
    let mut times: Vec<f64> = inspect
        .scenarios
        .iter()
        .flat_map(|s| s.vus_plan.iter().map(|p| p.0))
        .chain([0.0])
        .collect();
    times.sort_by(f64::total_cmp);
    times.dedup();
    let at = |plan: &[(f64, f64)], t: f64, before: bool| {
        plan.windows(2)
            .find(|w| {
                if before {
                    w[0].0 < t && t <= w[1].0
                } else {
                    w[0].0 <= t && t < w[1].0
                }
            })
            .map_or(0.0, |w| {
                w[0].1 + (w[1].1 - w[0].1) * (t - w[0].0) / (w[1].0 - w[0].0).max(1e-9)
            })
    };
    let mut points = Vec::new();
    for &t in &times {
        // Both sides of the moment, so a scenario starting or ending shows as a step.
        for before in [true, false] {
            let total = inspect.scenarios.iter().map(|s| at(&s.vus_plan, t, before)).sum();
            points.push((t, total));
        }
    }
    if points.first().is_some_and(|p| p.1 == 0.0) && points.len() > 1 {
        points.remove(0);
    }
    Some(points)
}

fn level_style(level: Level, p: &Palette) -> (&'static str, egui::Color32) {
    match level {
        Level::Block => ("Must fix", p.error),
        Level::Warn => ("Should fix", p.warning),
        Level::Pending => ("Waiting", p.muted),
        Level::Info => ("Note", p.accent),
        Level::Ok => ("Passed", p.ok),
    }
}

/// Width of the level tag in front of each check.
const TAG_WIDTH: f32 = 84.0;

/// The checks besides the trial, a card per group.
pub(super) fn checks(ui: &mut egui::Ui, workspace: &mut Workspace, findings: &[Finding], p: &Palette) {
    for group in Group::ALL {
        let mut list: Vec<&Finding> = findings.iter().filter(|f| f.group == group).collect();
        if list.is_empty() {
            continue;
        }
        list.sort_by_key(|f| f.level);
        let open_count = list.iter().filter(|f| f.level != Level::Ok).count();
        let figure = match open_count {
            0 => "all passed".to_string(),
            n => format!("{n} to look at"),
        };
        titled(ui, group.title(), &figure, p, |ui| {
            kit::card_rows(ui, p, |ui| {
                for finding in &list {
                    kit::row_break(ui, p);
                    row(ui, workspace, finding, p);
                }
            });
        });
    }
}

fn row(ui: &mut egui::Ui, workspace: &mut Workspace, finding: &Finding, p: &Palette) {
    let shown = workspace.open.contains(&finding.title);
    ui.horizontal_top(|ui| {
        ui.allocate_ui_with_layout(
            egui::vec2(TAG_WIDTH, size::CONTROL_S),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.set_width(TAG_WIDTH);
                let (word, color) = level_style(finding.level, p);
                kit::tag(ui, word, color, p);
            },
        );
        let button = if finding.detail.is_empty() { 0.0 } else { 96.0 };
        let room = (ui.available_width() - button - space::S).max(120.0);
        ui.vertical(|ui| {
            ui.set_width(room);
            ui.spacing_mut().item_spacing.y = space::XXS;
            ui.add(egui::Label::new(RichText::new(&finding.title).color(p.text)).wrap());
            if !finding.why.is_empty() {
                muted(ui, &finding.why, p);
            }
        });
        if !finding.detail.is_empty() {
            let label = if shown { "Hide" } else { "Details" };
            if ui.add(Button::new(label, p).min_width(button - space::S)).clicked() {
                if shown {
                    workspace.open.remove(&finding.title);
                } else {
                    workspace.open.insert(finding.title.clone());
                }
            }
        }
    });
    if shown && !finding.detail.is_empty() {
        ui.add_space(space::S);
        code(ui, &finding.detail, p);
    }
}

pub(super) fn show(ui: &mut egui::Ui, state: &mut LoadTestState, env: &Env, actions: &mut Vec<Action>) {
    let p = env.p;
    let Some(workspace) = &mut state.workspace else {
        return;
    };
    workspace.check_cluster(ui.ctx(), env.conn, &env.context);
    workspace.check_gateways(ui.ctx(), env.conn);
    if workspace.running.is_some() {
        flow::body(ui, "loadtest-live", -flow::FOOTER_HEIGHT, |ui| live(ui, workspace, p));
        return;
    }
    workspace.ensure_inspect(ui.ctx(), &env.library, &env.k6_configured);
    let Some(inspected) = workspace.inspected() else {
        let inspect_error = workspace.inspect_error.clone();
        flow::body(ui, "loadtest-run", 0.0, |ui| {
            if let Some(err) = &inspect_error {
                titled(ui, "Couldn't inspect the script with k6", "", p, |ui| {
                    code(ui, err, p);
                });
            } else {
                titled(ui, "Inspecting script with k6…", "", p, |ui| {
                    ui.horizontal(|ui| {
                        ui.add(egui::Spinner::new());
                        ui.add_space(space::S);
                        muted(ui, "Reading scenarios and thresholds without sending requests…", p);
                    });
                });
            }
        });
        let mut back = false;
        let mut retry = false;
        flow::footer(
            ui,
            |ui| {
                back = ui.add(Button::new("Analyze", p).icon(Icon::ChevronLeft)).clicked();
            },
            |ui| {
                if inspect_error.is_some() {
                    retry = ui.add(Button::new("Try again", p)).clicked();
                }
            },
        );
        if back {
            workspace.step = Step::Analyze;
        } else if retry {
            workspace.inspect_error = None;
        }
        return;
    };
    let inspect = inspected.inspect.clone();
    let findings = workspace.findings(env.conn);
    let count = |level: Level| findings.iter().filter(|f| f.level == level).count();
    flow::body(ui, "loadtest-run", 0.0, |ui| {
        if let Some(error) = &workspace.run_error {
            titled(ui, "The last run did not finish", "", p, |ui| code(ui, error, p));
        }
        if !workspace.cluster.chains.is_empty() {
            let label = if workspace.cluster.chains.iter().any(|chain| chain.ambiguous) {
                "Multiple routes possible"
            } else {
                "Configured routes"
            };
            titled(ui, "Traffic pipeline", label, p, |ui| {
                pipeline::show(ui, &workspace.cluster.chains, pipeline::Mode::Preview, p);
            });
        }
        let blocks = count(Level::Block);
        let warnings = count(Level::Warn);
        tiles(
            ui,
            &[
                (
                    "Virtual users",
                    inspect.max_vus.to_string(),
                    "at the peak".into(),
                    p.accent,
                ),
                (
                    "Length",
                    util::human_duration(inspect.planned_secs() as i64),
                    format!("plus {} s before and after", state.quiet_secs),
                    p.accent,
                ),
                (
                    "Scenarios",
                    inspect.scenarios.len().to_string(),
                    "in the script".into(),
                    p.accent,
                ),
                (
                    "Checks",
                    if blocks > 0 {
                        blocks.to_string()
                    } else {
                        warnings.to_string()
                    },
                    if blocks > 0 {
                        "must be fixed".into()
                    } else {
                        "worth fixing".into()
                    },
                    if blocks > 0 {
                        p.error
                    } else if warnings > 0 {
                        p.warning
                    } else {
                        p.ok
                    },
                ),
            ],
            p,
        );
        if let Some(plan) = vus_plan(&inspect) {
            let end = plan.last().map_or(1.0, |p| p.0);
            titled(ui, "Load plan", "virtual users over time", p, |ui| {
                charts::timeline(
                    ui,
                    &[charts::Line {
                        name: "VUs",
                        points: plan,
                        color: p.accent,
                    }],
                    &charts::Timeline {
                        span: (0.0, end),
                        shade: None,
                        limit: None,
                        format: &|v| figure(v.round()),
                        height: 140.0,
                    },
                    p,
                );
            });
        }
        checks(ui, workspace, &findings, p);
    });
    let (mut back, mut start) = (false, false);
    let blocked = count(Level::Block);
    flow::footer(
        ui,
        |ui| {
            back = ui.add(Button::new("Analyze", p).icon(Icon::ChevronLeft)).clicked();
            if blocked > 0 {
                kit::dot(ui, p.error);
                ui.label(RichText::new(format!("{blocked} check(s) must be fixed")).color(p.muted));
            }
        },
        |ui| {
            start = ui
                .add(Button::new("Run load test", p).icon(Icon::Play).primary())
                .clicked();
        },
    );
    if back {
        workspace.step = Step::Analyze;
    }
    if start {
        actions.push(Action::SaveLoadTest(env.cluster_id.clone(), state.prefs()));
        state.ask = Some(Ask::Run);
    }
}

pub(super) fn confirm(ctx: &egui::Context, state: &mut LoadTestState, env: &Env, actions: &mut Vec<Action>) {
    let p = env.p;
    let Some(workspace) = &state.workspace else {
        state.ask = None;
        return;
    };
    let Some(inspected) = workspace.inspected() else {
        state.ask = None;
        return;
    };
    let inspect = inspected.inspect.clone();
    let mut notes = Vec::new();
    if workspace.needs.writes {
        notes.push("The script sends POST, PUT, PATCH or DELETE requests, which can change real data.".to_string());
    }
    let targets: BTreeSet<_> = workspace
        .cluster
        .targets
        .requests
        .iter()
        .map(|r| r.origin.as_str())
        .collect();
    if !targets.is_empty() {
        notes.push(format!(
            "Target: {}",
            targets.into_iter().collect::<Vec<_>>().join(", ")
        ));
    }
    let blocked: Vec<String> = workspace
        .findings(env.conn)
        .into_iter()
        .filter(|f| f.level == Level::Block)
        .map(|f| format!("Not fixed: {}", f.title))
        .collect();
    let danger = !blocked.is_empty();
    let subtitle = format!(
        "Up to {} virtual users for {}, with {} recorded beside them.",
        inspect.max_vus,
        util::human_duration(inspect.planned_secs() as i64),
        env.context
    );
    let (mut yes, mut no) = (false, false);
    let dismissed = dialog(
        ctx,
        "Start the load test?",
        &subtitle,
        p,
        |ui| {
            bullets(ui, &notes, p.warning, p);
            bullets(ui, &blocked, p.error, p);
        },
        |ui| {
            let button = if danger {
                Button::new("Run anyway", p).danger()
            } else {
                Button::new("Start", p).primary()
            };
            yes = ui.add(button).clicked();
            no = ui.add(Button::new("Cancel", p)).clicked();
        },
    );
    if yes {
        state.ask = None;
        start(ctx, state, env, actions);
    } else if no || dismissed {
        state.ask = None;
    }
}

fn start(ctx: &egui::Context, state: &mut LoadTestState, env: &Env, actions: &mut Vec<Action>) {
    let (quiet, tester) = (state.quiet_secs, state.tester.trim().to_string());
    let Some(workspace) = &mut state.workspace else {
        return;
    };
    let Some(inspected) = workspace.inspected() else { return };
    let inspect = inspected.inspect.clone();
    let entry = match env.library.entry(&workspace.script) {
        Ok(entry) => entry,
        Err(err) => return toast_error(actions, &err),
    };
    let plan = run::Plan {
        k6: inspected.machine.k6.clone(),
        k6_version: inspected.machine.k6_version.clone(),
        script: entry,
        script_version: inspected.version,
        vars: inspected.vars.clone(),
        thresholds: inspect.thresholds.clone(),
        workloads: workspace.watched.iter().cloned().collect(),
        quiet: Duration::from_secs(quiet),
        cluster_id: env.cluster_id.clone(),
        context: env.context.clone(),
        tester,
        save_to: env.save.then(reports::dir),
    };
    let live = Arc::new(Mutex::new(run::Live::default()));
    let (stop, stopped) = watch::channel(0);
    workspace.run_error = None;
    workspace.running = Some(Running {
        expected: inspect.planned_secs(),
        quiet: quiet as f64,
        task: Task::spawn(
            ctx,
            run::run(plan, env.conn.clone(), live.clone(), stopped, ctx.clone()),
        ),
        stop,
        live,
    });
}

fn live(ui: &mut egui::Ui, workspace: &mut Workspace, p: &Palette) {
    let Some(running) = &workspace.running else { return };
    ui.ctx().request_repaint_after(Duration::from_secs(1));
    let live = running.live.lock().unwrap();
    let (stage, since) = live.stage.unwrap_or((run::Stage::Before, Instant::now()));
    let elapsed = since.elapsed().as_secs_f64();
    let (title, total) = match stage {
        run::Stage::Before => ("Recording the cluster before the load", running.quiet),
        run::Stage::Load => ("k6 is sending load", running.expected),
        run::Stage::After => ("Recording the cluster after the load", running.quiet),
    };
    let stopping = *running.stop.borrow();
    let mut stop = false;
    let clock = format!("{} of about {}", charts::clock(elapsed), charts::clock(total));
    titled(ui, title, &clock, p, |ui| {
        kit::bar(ui, (elapsed / total.max(1.0)) as f32, p.accent, p);
        ui.add_space(space::M);
        ui.horizontal(|ui| {
            let label = match (stage, stopping) {
                (run::Stage::Load, 0) => "Stop the load",
                (run::Stage::Load, _) => "Stop now",
                (run::Stage::Before, _) => "Cancel",
                (run::Stage::After, _) => "Finish now",
            };
            stop = ui.add(Button::new(label, p).icon(Icon::Stop)).clicked();
            if stage == run::Stage::Load && stopping > 0 {
                ui.label(RichText::new("Waiting for requests in flight…").color(p.warning));
            }
        });
        ui.add_space(space::XS);
        muted(
            ui,
            "You can open other pages; the run goes on. Closing Kaleido or disconnecting ends it.",
            p,
        );
    });
    let samples = live.traffic.clone();
    drop(live);
    let label = match stage {
        run::Stage::Load
            if samples
                .back()
                .is_none_or(|sample| sample.at.elapsed() > run::TRAFFIC_WINDOW) =>
        {
            "Waiting for HTTP activity"
        }
        run::Stage::Load => "Live k6 samples · configured hops",
        _ => "Recording cluster",
    };
    titled(ui, "Traffic pipeline", label, p, |ui| {
        pipeline::show(
            ui,
            &workspace.cluster.chains,
            pipeline::Mode::Live {
                samples: &samples,
                sending: stage == run::Stage::Load,
                envoy: workspace.gateway_routes(),
            },
            p,
        );
    });
    let live = running.live.lock().unwrap();
    if stage != run::Stage::Before {
        // The newest step is still filling up, so the one before it is the latest whole figure.
        let latest = live.points.iter().rev().nth(1).or(live.points.last());
        let failed = if live.errors > 0.0 { p.error } else { p.ok };
        tiles(
            ui,
            &[
                (
                    "Requests/s",
                    latest.map_or("—".into(), |p| figure(p.rps)),
                    format!("{} requests", figure(live.requests as f64)),
                    p.accent,
                ),
                (
                    "p95",
                    millis(latest.and_then(|p| p.p95)),
                    "last 5 seconds".into(),
                    p.accent,
                ),
                (
                    "Failed",
                    format!("{} %", figure(live.errors)),
                    "of all requests".into(),
                    failed,
                ),
                (
                    "Iterations",
                    figure(live.iterations as f64),
                    latest
                        .and_then(|p| p.iterations_per_second)
                        .map_or_else(|| "completed".into(), |rate| format!("{} iter/s", figure(rate))),
                    p.accent,
                ),
                (
                    "Virtual users",
                    latest.map_or("—".into(), |p| figure(p.vus)),
                    if live.dropped > 0 {
                        format!("{} iterations dropped", live.dropped)
                    } else {
                        "active".into()
                    },
                    p.accent,
                ),
            ],
            p,
        );
        let end = live.points.last().map_or(0.0, |p| p.t).max(running.expected);
        load_charts(ui, &live.points, (0.0, end), end, None, p);
    }
    if !live.log.is_empty() {
        titled(ui, "k6 output", "", p, |ui| {
            let from = live.log.len().saturating_sub(8);
            let tail: Vec<&str> = live.log.range(from..).map(String::as_str).collect();
            code(ui, &tail.join("\n"), p);
        });
    }
    drop(live);
    if stop {
        running.stop.send_modify(|n| *n += 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::loadtest::k6::Scenario;

    #[test]
    fn the_plan_adds_the_scenarios_together() {
        let scenario = |plan: &[(f64, f64)]| Scenario {
            vus_plan: plan.to_vec(),
            ..Default::default()
        };
        let inspect = Inspect {
            scenarios: vec![
                scenario(&[(0.0, 0.0), (10.0, 10.0), (20.0, 10.0)]),
                scenario(&[(10.0, 5.0), (20.0, 5.0)]),
            ],
            ..Default::default()
        };
        let plan = vus_plan(&inspect).unwrap();
        let at: Vec<_> = plan.iter().copied().filter(|p| p.0 == 10.0).collect();
        assert_eq!(at, [(10.0, 10.0), (10.0, 15.0)]);
        assert_eq!(plan.last(), Some(&(20.0, 0.0)));
        let rate = Inspect {
            scenarios: vec![scenario(&[])],
            ..Default::default()
        };
        assert_eq!(vus_plan(&rate), None);
    }
}
