//! Step 2: trial runs, and the AI fixing what fails, until the script passes.

use eframe::egui::{self, RichText};

use super::workspace::{Step, Workspace};
use super::{
    Ask, Env, LoadTestState, Mark, banner, bullets, changes, code, dialog, diff, muted, run, titled, toast_error,
};
use crate::app::Action;
use crate::loadtest::report::figure;
use crate::loadtest::session::{self, Attempt, MAX_FIXES, Outcome, Proposal};
use crate::loadtest::verify::{Kind, Verification};
use crate::theme::Palette;
use crate::ui::{self as kit, Button, Icon, flow, space, text};

/// The dialog agreeing to send real requests, and to let AI fix the script.
pub(super) fn consent(ctx: &egui::Context, state: &mut LoadTestState, env: &Env, actions: &mut Vec<Action>) {
    let p = env.p;
    let ai = env.ai(state);
    let Some(workspace) = &state.workspace else {
        state.ask = None;
        return;
    };
    let writes = workspace.needs.writes;
    let name = workspace.script.name.clone();
    let (mut with_ai, mut without, mut cancel, mut set_up) = (false, false, false, false);
    let mut ask_every = state.ask_every;
    let dismissed = dialog(
        ctx,
        &format!("Try {name} now?"),
        "One virtual user runs one iteration of each scenario. The requests are real.",
        p,
        |ui| {
            let mut notes = Vec::new();
            if writes {
                notes.push(
                    "The script sends POST, PUT, PATCH or DELETE requests, which can change real data.".to_string(),
                );
            }
            bullets(ui, &notes, p.warning, p);
            ui.add_space(space::S);
            match &ai {
                Some(ai) => {
                    kit::caption(ui, "Fix with AI", p);
                    bullets(
                        ui,
                        &[
                            format!(
                                "On failure, the script files (secrets found in them hidden), variable names and \
                                 the errors are sent to {}.",
                                ai.label
                            ),
                            format!(
                                "Fixes go into Kaleido's copy and it runs again, up to {MAX_FIXES} times, sending \
                                 the requests again each time."
                            ),
                            "A change that adds an address, a file or a module, touches checks, thresholds or \
                             load, or could hide a failure waits for your approval."
                                .to_string(),
                        ],
                        p.accent,
                        p,
                    );
                    ui.add_space(space::XS);
                    kit::checkbox(ui, &mut ask_every, "Show me every change before it is applied", p);
                }
                None => {
                    muted(
                        ui,
                        "No AI connection is set up, so failures are shown for you to fix.",
                        p,
                    );
                    set_up = ui.add(Button::new("Set up AI…", p).icon(Icon::Sparkle)).clicked();
                }
            }
        },
        |ui| {
            if ai.is_some() {
                with_ai = ui
                    .add(Button::new("Run and fix with AI", p).icon(Icon::Sparkle).primary())
                    .clicked();
                without = ui.add(Button::new("Run only", p)).clicked();
            } else {
                without = ui.add(Button::new("Run trial", p).primary()).clicked();
            }
            cancel = ui.add(Button::new("Cancel", p)).clicked();
        },
    );
    state.ask_every = ask_every;
    if set_up {
        state.ask = None;
        actions.push(Action::ShowAiPreferences);
        return;
    }
    if with_ai || without {
        state.ask = None;
        let asker = ai.filter(|_| with_ai).map(|ai| ai.asker);
        if let Some(workspace) = &mut state.workspace {
            workspace.with_ai = with_ai;
            // A new session starts its own history.
            *workspace.progress.lock().unwrap() = Default::default();
            if let Err(err) = workspace.start_session(ctx, &env.library, asker, ask_every) {
                toast_error(actions, &err);
            }
        }
    } else if cancel || dismissed {
        state.ask = None;
    }
}

/// What waits for the person before the session can go on.
enum Pending {
    Change(Box<Proposal>),
    Values,
}

/// What the step's buttons asked for.
#[derive(Default)]
struct Wanted {
    stop: bool,
    accept_answers: bool,
    apply: Option<Box<Proposal>>,
    reject: bool,
    continue_with_values: bool,
    undo: Option<u32>,
    edit: bool,
}

pub(super) fn show(ui: &mut egui::Ui, state: &mut LoadTestState, env: &Env, actions: &mut Vec<Action>) {
    let p = env.p;
    let ai = env.ai(state);
    let ask_every = state.ask_every;
    let namespaces = state.namespaces.clone();
    let Some(workspace) = &mut state.workspace else {
        return;
    };
    if workspace.trying.is_none() && workspace.last_verification().is_some() {
        workspace.check_cluster(ui.ctx(), env.conn, &env.context);
    }
    let mut wanted = Wanted::default();
    flow::body(ui, "loadtest-verify", 0.0, |ui| {
        status(ui, workspace, &mut wanted, p);
        attempts(ui, workspace, env, &mut wanted);
        if let Some(verification) = workspace.last_verification() {
            requests(ui, &verification, p);
        }
        if workspace.trying.is_none() && workspace.last_verification().is_some_and(|v| v.inspect.is_some()) {
            run::checks(ui, workspace, &workspace.findings(env.conn, &namespaces), p);
        }
    });

    let busy = workspace.trying.is_some();
    let verified = workspace.verified().is_some();
    let blocker = workspace.blocker();
    // A change to approve or values to give are what comes next, ahead of another try.
    let pending = match &workspace.outcome {
        _ if busy || verified => None,
        Some(Outcome::Approval(proposal)) => Some(Pending::Change(proposal.clone())),
        Some(Outcome::NeedsInput { .. }) => Some(Pending::Values),
        _ => None,
    };
    let (mut back, mut next, mut fix) = (false, false, false);
    flow::footer(
        ui,
        |ui| {
            back = ui
                .add_enabled(!busy, Button::new("Setup", p).icon(Icon::ChevronLeft))
                .clicked();
        },
        |ui| {
            if let Some(pending) = &pending {
                match pending {
                    Pending::Change(proposal) => {
                        if ui
                            .add(Button::new("Apply and run again", p).icon(Icon::Check).primary())
                            .clicked()
                        {
                            wanted.apply = Some(proposal.clone());
                        }
                        wanted.reject = ui.add(Button::new("Reject", p)).clicked();
                    }
                    Pending::Values => {
                        wanted.continue_with_values = ui
                            .add_enabled(blocker.is_none(), Button::new("Continue", p).icon(Icon::Play).primary())
                            .on_disabled_hover_text(blocker.clone().unwrap_or_default())
                            .clicked();
                    }
                }
            } else if verified {
                next = ui.add(Button::new("Continue to run", p).primary()).clicked();
                fix = ui.add(Button::new("Verify again", p)).clicked();
            } else if !busy {
                let label = if ai.is_some() { "Verify and fix" } else { "Verify again" };
                fix = ui
                    .add_enabled(blocker.is_none(), Button::new(label, p).icon(Icon::Play).primary())
                    .on_disabled_hover_text(blocker.clone().unwrap_or_default())
                    .clicked();
            }
        },
    );

    if back {
        workspace.step = Step::Setup;
    }
    if next {
        workspace.step = Step::Run;
    }
    if wanted.stop {
        workspace.stop_session();
    }
    if wanted.edit {
        workspace.code = Some(super::workspace::CodeView {
            file: workspace.script.entry.clone(),
            editing: None,
        });
    }
    if wanted.accept_answers
        && let Err(err) = workspace.accept_answers(&env.library)
    {
        toast_error(actions, &err);
    }
    if wanted.reject {
        workspace.outcome = Some(Outcome::Stuck(
            "You rejected the change. Edit the script, or verify again for another suggestion.".into(),
        ));
    }
    let asker = ai.filter(|_| workspace.with_ai).map(|ai| ai.asker);
    let mut resume = wanted.continue_with_values;
    if let Some(proposal) = wanted.apply {
        let accepted = session::accept(&env.library, &workspace.script.id, &proposal, &workspace.progress)
            .and_then(|_| workspace.reload(&env.library));
        match accepted {
            Ok(()) => resume = true,
            Err(err) => toast_error(actions, &err),
        }
    }
    if let Some(version) = wanted.undo {
        let undone = env
            .library
            .restore(&mut workspace.script, version)
            .and_then(|()| workspace.reload(&env.library));
        match undone {
            Ok(()) => {
                workspace.outcome = None;
                actions.push(Action::Toast(format!("Back to version {version}"), false));
            }
            Err(err) => toast_error(actions, &err),
        }
    }
    if resume && let Err(err) = workspace.start_session(ui.ctx(), &env.library, asker, ask_every) {
        toast_error(actions, &err);
    }
    if fix {
        state.ask = Some(Ask::Verify);
    }
}

/// Where the verification stands, and what can be done about it.
fn status(ui: &mut egui::Ui, workspace: &mut Workspace, wanted: &mut Wanted, p: &Palette) {
    if workspace.trying.is_some() {
        let doing = workspace.progress.lock().unwrap().doing.clone();
        let doing = if doing.is_empty() { "Starting…".into() } else { doing };
        banner(ui, Mark::Working, "Verifying", &doing, p, |ui| {
            ui.add_space(space::M);
            wanted.stop = ui.add(Button::new("Stop", p).icon(Icon::Stop)).clicked();
        });
        return;
    }
    if let Some(error) = &workspace.error {
        banner(ui, Mark::Bad, "The trial could not run", "", p, |ui| {
            ui.add_space(space::M);
            code(ui, error, p);
        });
        return;
    }
    if let Some(verified) = workspace.verified() {
        let smoke = verified.verification.smoke.as_ref();
        let requests = smoke.map_or(0, |s| s.requests.len());
        let accepted = !verified.verification.passed();
        let detail = if accepted {
            format!(
                "Version {} ran, and you accepted its failing answers or checks as expected.",
                verified.version
            )
        } else {
            format!(
                "Version {} passed a trial run: {requests} request(s), no error and no failed check.",
                verified.version
            )
        };
        banner(ui, Mark::Good, "Ready to run", &detail, p, |_| {});
        return;
    }
    let outcome = workspace.outcome.clone();
    let acceptable = workspace
        .last_verification()
        .is_some_and(|v| v.acceptable() && v.version == workspace.script.current);
    let accept = |ui: &mut egui::Ui, wanted: &mut Wanted| {
        if acceptable
            && ui
                .add(Button::new("These answers are expected", p))
                .on_hover_text("For a script that tests error handling: treat this run as passing")
                .clicked()
        {
            wanted.accept_answers = true;
        }
    };
    match outcome {
        Some(Outcome::NeedsInput { why, names }) => {
            banner(ui, Mark::Attention, "Your input is needed", &why, p, |ui| {
                ui.add_space(space::M);
                if !names.is_empty() {
                    kit::card_rows(ui, p, |ui| {
                        for (name, why) in &names {
                            super::setting(ui, name, why, p, |ui| {
                                let secret =
                                    workspace.needs.secrets.contains(name) || crate::loadtest::is_secret_name(name);
                                let mut value = current_value(workspace, name);
                                let width = ui.available_width().min(520.0);
                                if ui
                                    .add(kit::text_edit(&mut value, "value", width).password(secret))
                                    .changed()
                                {
                                    workspace.set_value(name, &value);
                                }
                            });
                        }
                    });
                    ui.add_space(space::M);
                }
                accept(ui, wanted);
            });
        }
        Some(Outcome::Approval(proposal)) => {
            banner(
                ui,
                Mark::Attention,
                "A change needs your approval",
                &proposal.diagnosis,
                p,
                |ui| {
                    ui.add_space(space::M);
                    if !proposal.risks.is_empty() {
                        kit::caption(ui, "Why it was held", p);
                        bullets(ui, &proposal.risks, p.warning, p);
                        ui.add_space(space::S);
                    }
                    for (file, lines) in changes(&workspace.sources, &proposal.files) {
                        diff(ui, &file, &lines, p);
                    }
                },
            );
        }
        Some(Outcome::Stuck(why)) => {
            banner(ui, Mark::Bad, "Not passing yet", &why, p, |ui| {
                ui.add_space(space::M);
                ui.horizontal(|ui| {
                    wanted.edit = ui.add(Button::new("Edit the script", p).icon(Icon::Edit)).clicked();
                    accept(ui, wanted);
                });
            });
        }
        Some(Outcome::Failed) => {
            banner(
                ui,
                Mark::Bad,
                "The trial run failed",
                "The problems are listed below.",
                p,
                |ui| {
                    ui.add_space(space::M);
                    ui.horizontal(|ui| {
                        wanted.edit = ui.add(Button::new("Edit the script", p).icon(Icon::Edit)).clicked();
                        accept(ui, wanted);
                    });
                },
            );
        }
        Some(Outcome::Passed) | None => {
            let detail = "This version has not passed a trial run with these values.";
            banner(ui, Mark::Idle, "Not verified", detail, p, |_| {});
        }
    }
}

fn current_value(workspace: &Workspace, name: &str) -> String {
    workspace
        .secrets
        .get(name)
        .or_else(|| workspace.values.get(name))
        .cloned()
        .or_else(|| workspace.extra.iter().find(|(n, _)| n == name).map(|(_, v)| v.clone()))
        .unwrap_or_default()
}

/// Each trial run as a step: what failed, what the AI made of it, and what it changed.
fn attempts(ui: &mut egui::Ui, workspace: &mut Workspace, env: &Env, wanted: &mut Wanted) {
    let p = env.p;
    let list: Vec<Attempt> = workspace.progress.lock().unwrap().attempts.clone();
    if list.is_empty() {
        return;
    }
    let busy = workspace.trying.is_some();
    let last = list.len() - 1;
    titled(ui, "Attempts", &format!("{} trial run(s)", list.len()), p, |ui| {
        for (index, attempt) in list.iter().enumerate() {
            let v = &attempt.verification;
            let fixed = attempt.fixed_as.map(|n| format!(", fixed as version {n}"));
            let title = if v.passed() {
                format!("Version {}", v.version)
            } else {
                format!(
                    "Version {} — {} problem(s){}",
                    v.version,
                    v.problems.len(),
                    fixed.clone().unwrap_or_default()
                )
            };
            let status = if v.passed() {
                ("Done", p.ok)
            } else if attempt.fixed_as.is_some() {
                ("Fixed", p.accent)
            } else if busy && index == last {
                ("Running…", p.accent)
            } else {
                ("Failed", p.error)
            };
            let key = format!("attempt-{index}");
            // The latest is open unless closed; the others are closed unless opened.
            let open = workspace.open.contains(&key) != (index == last);
            if flow::step_row(ui, index, &title, status, open, p) && !workspace.open.remove(&key) {
                workspace.open.insert(key);
            }
            if !open {
                continue;
            }
            ui.indent(("loadtest-attempt", index), |ui| {
                for problem in &v.problems {
                    ui.horizontal_top(|ui| {
                        let color = match problem.kind {
                            Kind::Script => p.error,
                            _ => p.warning,
                        };
                        kit::tag(ui, problem.kind.label(), color, p);
                        ui.add(
                            egui::Label::new(RichText::new(&problem.text).monospace().size(text::S))
                                .wrap()
                                .selectable(true),
                        );
                    });
                }
                if v.passed() {
                    muted(ui, "No error, no failed request and no failed check.", p);
                }
                if !attempt.diagnosis.is_empty() {
                    ui.add_space(space::S);
                    ui.horizontal_top(|ui| {
                        let (rect, _) = ui.allocate_exact_size(egui::vec2(16.0, 18.0), egui::Sense::hover());
                        Icon::Sparkle.paint(ui.painter(), rect.center(), 13.0, p.accent);
                        ui.add(egui::Label::new(RichText::new(&attempt.diagnosis).color(p.text)).wrap());
                    });
                }
                if !attempt.note.is_empty() {
                    muted(ui, format!("Not applied: {}", attempt.note), p);
                }
                if let Some(after) = attempt.fixed_as {
                    let versions = (
                        env.library.version_sources(&workspace.script, v.version),
                        env.library.version_sources(&workspace.script, after),
                    );
                    if let (Ok(was), Ok(now)) = versions {
                        for (file, lines) in changes(&was, &now) {
                            diff(ui, &file, &lines, p);
                        }
                    }
                    if !busy
                        && workspace.script.current >= after
                        && ui
                            .add(Button::new(format!("Undo (back to version {})", v.version), p).icon(Icon::Reload))
                            .clicked()
                    {
                        wanted.undo = Some(v.version);
                    }
                }
                ui.add_space(space::S);
            });
        }
    });
}

fn requests(ui: &mut egui::Ui, verification: &Verification, p: &Palette) {
    let Some(smoke) = &verification.smoke else { return };
    if smoke.requests.is_empty() {
        return;
    }
    titled(
        ui,
        "Requests of the last trial",
        &format!("version {}", verification.version),
        p,
        |ui| {
            let headers = [("Request", None), ("Status", Some(80.0)), ("Time", Some(90.0))];
            kit::data_table(
                ui,
                "loadtest-trial",
                &headers,
                smoke.requests.len(),
                p,
                |ui, row, column| {
                    let r = &smoke.requests[row];
                    match column {
                        0 => {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(format!("{} {}", r.method, r.path))
                                        .monospace()
                                        .size(text::S),
                                )
                                .truncate(),
                            )
                            .on_hover_text(format!("{} {}{}", r.method, r.origin, r.path));
                        }
                        1 => {
                            let color = if r.failed { p.error } else { p.ok };
                            kit::pill(ui, &r.status.to_string(), color, p).on_hover_text(&r.error);
                        }
                        _ => {
                            ui.label(format!("{} ms", figure(r.ms)));
                        }
                    }
                },
            );
        },
    );
}
