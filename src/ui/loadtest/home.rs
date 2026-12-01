//! Where the page starts: the uploaded scripts and the saved reports.

use eframe::egui::{self, Align, Layout, RichText};

use super::workspace::Workspace;
use super::{Ask, Env, HomeTab, LoadTestState, titled, toast_error, verdict_color, when};
use crate::app::Action;
use crate::loadtest::report::{self as reports, figure};
use crate::task::Task;
use crate::theme::{Palette, Weight as _};
use crate::ui::{self as kit, Button, Icon, pad, space, text};

pub(super) fn show(ui: &mut egui::Ui, state: &mut LoadTestState, env: &Env, actions: &mut Vec<Action>) {
    let p = env.p;
    let scripts = state
        .scripts
        .get_or_insert_with(|| env.library.list_in(&env.cluster_id));
    let history = state.history.get_or_insert_with(|| {
        if env.save {
            reports::list_in(&reports::dir(), &env.cluster_id)
        } else {
            Vec::new()
        }
    });
    if scripts.is_empty() && history.is_empty() {
        welcome(ui, state, env);
        return;
    }
    let mut upload = false;
    kit::toolbar(ui, |ui| {
        for (tab, label) in [(HomeTab::Scripts, "Scripts"), (HomeTab::Reports, "Reports")] {
            if kit::tab(ui, label, state.home_tab == tab, p).clicked() {
                state.home_tab = tab;
            }
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            upload = upload_button(ui, state.upload.is_some(), p);
        });
    });
    kit::scroll_to_edge(ui, pad::PAGE_X, |ui| match state.home_tab {
        HomeTab::Scripts => script_list(ui, state, env, actions),
        HomeTab::Reports => report_list(ui, state, p),
    });
    if upload {
        pick(ui.ctx(), state, env);
    }
}

fn upload_button(ui: &mut egui::Ui, busy: bool, p: &Palette) -> bool {
    let label = if busy { "Uploading" } else { "Upload script" };
    ui.add_enabled(!busy, Button::new(label, p).icon(Icon::Plus).primary())
        .on_hover_text("Copy a k6 script and the files it asks for into Kaleido")
        .clicked()
}

/// Asks for a script and takes Kaleido's own copy of it.
fn pick(ctx: &egui::Context, state: &mut LoadTestState, env: &Env) {
    let library = env.library.clone();
    let cluster_id = env.cluster_id.clone();
    state.upload = Some(Task::spawn(ctx, async move {
        let picked = rfd::AsyncFileDialog::new()
            .set_title("Upload a k6 script")
            .add_filter("k6 script", &["js", "ts", "mjs", "cjs"])
            .pick_file()
            .await;
        match picked {
            Some(file) => library.upload(file.path(), &cluster_id).map(Some),
            None => Ok(None),
        }
    }));
}

/// The first visit: what the page does, and the one thing to do.
fn welcome(ui: &mut egui::Ui, state: &mut LoadTestState, env: &Env) {
    let p = env.p;
    let mut upload = false;
    ui.vertical_centered(|ui| {
        ui.add_space((ui.available_height() * 0.22).clamp(space::XXL, 160.0));
        let (rect, _) = ui.allocate_exact_size(egui::vec2(56.0, 56.0), egui::Sense::hover());
        ui.painter().rect_filled(rect, 16.0, p.tint(p.accent, p.bg, 0.12));
        Icon::K6.paint(ui.painter(), rect.center(), 25.0, p.accent);
        ui.add_space(space::M);
        ui.label(
            RichText::new("Load test with k6")
                .size(text::XXL)
                .semibold()
                .color(p.text),
        );
        ui.add_space(space::XS);
        ui.label(
            RichText::new(
                "Upload a script. Kaleido analyzes its target routes to show which cluster workloads \
                 to watch, then records their CPU and memory while k6 runs.",
            )
            .color(p.muted),
        );
        ui.add_space(space::L);
        upload = upload_button(ui, state.upload.is_some(), p);
        ui.add_space(space::S);
        ui.label(
            RichText::new("Your original file is never changed.")
                .size(text::S)
                .color(p.muted),
        );
    });
    if upload {
        pick(ui.ctx(), state, env);
    }
}

fn script_list(ui: &mut egui::Ui, state: &mut LoadTestState, env: &Env, actions: &mut Vec<Action>) {
    let p = env.p;
    let Some(scripts) = &state.scripts else { return };
    if scripts.is_empty() {
        kit::empty(ui, "No scripts yet", "Upload one to analyze or run it from here.", p);
        return;
    }
    enum Do {
        Open,
        Refresh,
        Delete,
    }
    let mut chosen = None;
    kit::card(ui, p, |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        let headers = [
            ("Script", Some(240.0)),
            ("Changed", Some(160.0)),
            ("Uploaded from", None),
            ("", Some(44.0)),
        ];
        kit::data_table(ui, "loadtest-scripts", &headers, scripts.len(), p, |ui, row, column| {
            let script = &scripts[row];
            match column {
                0 => {
                    if kit::link(ui, &script.name, p) {
                        chosen = Some((row, Do::Open));
                    }
                }
                1 => {
                    ui.label(when(script.updated_ms));
                }
                2 => {
                    let path = script.source.display().to_string();
                    ui.add(egui::Label::new(RichText::new(&path).color(p.muted)).truncate())
                        .on_hover_text(path.clone());
                }
                _ => {
                    let more = kit::more_button_centered(ui, p);
                    egui::Popup::menu(&more).width(240.0).show(|ui| {
                        ui.set_min_width(224.0);
                        let mut item = |ui: &mut egui::Ui, label: &str, action: Do| {
                            if kit::menu_row(ui, label, "", false, p).clicked() {
                                chosen = Some((row, action));
                                ui.close();
                            }
                        };
                        item(ui, "Open", Do::Open);
                        item(ui, "Read the original again", Do::Refresh);
                        item(ui, "Delete", Do::Delete);
                    });
                }
            }
        });
    });
    let Some((row, action)) = chosen else { return };
    let mut script = scripts[row].clone();
    match action {
        Do::Open => match Workspace::open(&env.library, script) {
            Ok(workspace) => state.workspace = Some(workspace),
            Err(err) => toast_error(actions, &err),
        },
        Do::Refresh => {
            match env.library.refresh(&mut script) {
                Ok(()) => actions.push(Action::Toast(format!("Reloaded {} from disk", script.name), false)),
                Err(err) => toast_error(actions, &err),
            }
            state.scripts = None;
        }
        Do::Delete => state.ask = Some(Ask::DeleteScript(script.id)),
    }
}

fn report_list(ui: &mut egui::Ui, state: &mut LoadTestState, p: &Palette) {
    let Some(history) = &state.history else { return };
    if history.is_empty() {
        kit::empty(
            ui,
            "No reports yet",
            "Each finished load test of this cluster is kept here.",
            p,
        );
        return;
    }
    let mut open = None;
    titled(ui, "", "", p, |ui| {
        let headers = [
            ("Script", None),
            ("Result", Some(140.0)),
            ("Started", Some(150.0)),
            ("p95", Some(90.0)),
            ("Requests/s", Some(90.0)),
            ("Failed", Some(80.0)),
        ];
        kit::data_table(ui, "loadtest-history", &headers, history.len(), p, |ui, row, column| {
            let r = &history[row];
            match column {
                0 => {
                    if kit::link(ui, &r.script, p) {
                        open = Some(row);
                    }
                }
                1 => {
                    kit::pill(ui, r.verdict.label(), verdict_color(r.verdict, p), p);
                }
                2 => {
                    ui.label(when(r.started_ms));
                }
                3 => {
                    ui.label(r.totals.p95.map_or("—".into(), |v| format!("{} ms", figure(v))));
                }
                4 => {
                    ui.label(figure(r.totals.rps));
                }
                _ => {
                    ui.label(format!("{} %", figure(r.totals.errors)));
                }
            }
        });
    });
    if let Some(row) = open {
        state.report = Some(Box::new(history[row].clone()));
    }
}
