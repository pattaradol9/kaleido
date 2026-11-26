//! Step 1: what the script was found to need, and the values and files given to it.

use std::collections::BTreeSet;

use eframe::egui::{self, RichText};

use super::workspace::{Step, Workspace};
use super::{Ask, Env, LoadTestState, QUIET, muted, setting, titled};
use crate::app::Action;
use crate::k8s::conn::Connection;
use crate::loadtest::is_secret_name;
use crate::task::Task;
use crate::theme::Palette;
use crate::ui::{self as kit, Button, Icon, flow, space, text};

pub(super) fn show(ui: &mut egui::Ui, state: &mut LoadTestState, env: &Env, actions: &mut Vec<Action>) {
    let p = env.p;
    let Some(workspace) = &mut state.workspace else {
        return;
    };
    flow::body(ui, "loadtest-setup", 0.0, |ui| {
        values_card(ui, workspace, p);
        if !workspace.needs.secrets.is_empty() {
            secrets_card(ui, workspace, p);
        }
        files_card(ui, workspace, p);
        needs_card(ui, workspace, p);
        record_card(
            ui,
            &mut state.namespaces,
            &mut state.quiet_secs,
            &mut state.tester,
            env.conn,
            p,
        );
    });
    let blocker = workspace.blocker();
    let verified = workspace.verified().is_some();
    let ran = !workspace.progress.lock().unwrap().attempts.is_empty();
    let (mut verify, mut next) = (false, false);
    flow::footer(
        ui,
        |ui| {
            if let Some(blocker) = &blocker {
                kit::dot(ui, p.warning);
                ui.label(RichText::new(blocker).color(p.muted));
            } else {
                kit::dot(ui, p.ok);
                ui.label(RichText::new("Everything the script reads is provided").color(p.muted));
            }
        },
        |ui| {
            let mut button = Button::new(if ran { "Verify again" } else { "Verify" }, p).icon(Icon::Play);
            if !verified {
                button = button.primary();
            }
            verify = ui
                .add_enabled(blocker.is_none(), button)
                .on_hover_text("Run one iteration, and fix what fails")
                .clicked();
            if verified {
                next = ui.add(Button::new("Continue to run", p).primary()).clicked();
            } else if ran {
                next = ui.add(Button::new("Show last result", p)).clicked();
            }
        },
    );
    if verify {
        actions.push(Action::SaveLoadTest(env.cluster_id.clone(), state.prefs()));
        state.ask = Some(Ask::Verify);
    }
    if next && let Some(workspace) = &mut state.workspace {
        workspace.step = if verified { Step::Run } else { Step::Verify };
    }
}

fn value_field(ui: &mut egui::Ui, value: &mut String, secret: bool, hint: &str) {
    let width = ui.available_width().min(560.0);
    ui.add(kit::text_edit(value, hint, width).password(secret));
}

fn values_card(ui: &mut egui::Ui, workspace: &mut Workspace, p: &Palette) {
    let needs = workspace.needs.env.clone();
    let given = needs
        .iter()
        .filter(|n| workspace.values.get(&n.name).is_some_and(|v| !v.is_empty()))
        .count();
    let figure = if needs.is_empty() {
        String::new()
    } else {
        format!("{given} of {} given", needs.len())
    };
    titled(ui, "Variables", &figure, p, |ui| {
        if needs.is_empty() {
            muted(ui, "The script reads no variable from __ENV.", p);
        }
        kit::card_rows(ui, p, |ui| {
            for need in &needs {
                let mut hint = match (&need.default, need.optional) {
                    (Some(default), _) if need.secret => {
                        let _ = default;
                        "Optional · the script has a default".to_string()
                    }
                    (Some(default), _) => format!("Optional · default: {default}"),
                    (None, true) => "Optional".to_string(),
                    (None, false) => "Required".to_string(),
                };
                if !need.uses.is_empty() {
                    hint.push_str(&format!(" · read at {}", need.uses.join(", ")));
                }
                if need.secret {
                    hint.push_str(" · secret, not saved");
                }
                setting(ui, &need.name, &hint, p, |ui| {
                    let value = workspace.values.entry(need.name.clone()).or_default();
                    let placeholder = if need.optional {
                        "leave empty for the default"
                    } else {
                        "value"
                    };
                    value_field(ui, value, need.secret, placeholder);
                });
            }
            let mut removed = None;
            for (index, (name, value)) in workspace.extra.iter_mut().enumerate() {
                kit::row_break(ui, p);
                ui.horizontal(|ui| {
                    kit::text_field(ui, name, "NAME", super::LABEL_WIDTH);
                    let width = (ui.available_width() - kit::MINI_CLOSE - space::M).clamp(120.0, 560.0);
                    ui.add(kit::text_edit(value, "value", width).password(is_secret_name(name)));
                    if kit::mini_close(ui, "Remove this variable", p) {
                        removed = Some(index);
                    }
                });
            }
            if let Some(index) = removed {
                workspace.extra.remove(index);
            }
            kit::row_break(ui, p);
            if ui.add(Button::new("Add variable", p).icon(Icon::Plus)).clicked() {
                workspace.extra.push(Default::default());
            }
        });
    });
}

fn secrets_card(ui: &mut egui::Ui, workspace: &mut Workspace, p: &Palette) {
    let names = workspace.needs.secrets.clone();
    titled(ui, "Secrets", "read with k6/secrets", p, |ui| {
        kit::card_rows(ui, p, |ui| {
            for name in &names {
                setting(
                    ui,
                    name,
                    "Required · given to k6 in a private file, not saved",
                    p,
                    |ui| {
                        let value = workspace.secrets.entry(name.clone()).or_default();
                        value_field(ui, value, true, "value");
                    },
                );
            }
        });
    });
}

fn files_card(ui: &mut egui::Ui, workspace: &mut Workspace, p: &Palette) {
    let mut rows: Vec<(String, bool)> = workspace.script.missing.iter().map(|f| (f.clone(), false)).collect();
    rows.extend(workspace.sources.keys().map(|f| (f.clone(), true)));
    let missing = workspace.script.missing.len();
    let figure = if missing > 0 {
        format!("{missing} missing")
    } else {
        "copied into Kaleido".into()
    };
    let mut add = None;
    titled(ui, "Script files", &figure, p, |ui| {
        let headers = [("File", None), ("State", Some(160.0)), ("", Some(120.0))];
        kit::data_table(ui, "loadtest-files", &headers, rows.len(), p, |ui, row, column| {
            let (file, present) = &rows[row];
            match column {
                0 => {
                    ui.add(egui::Label::new(RichText::new(file).monospace().size(text::S)).truncate());
                }
                1 => {
                    let (word, color) = if !present {
                        ("Not found", p.error)
                    } else if *file == workspace.script.entry {
                        ("Main script", p.accent)
                    } else {
                        ("Included", p.ok)
                    };
                    kit::pill(ui, word, color, p);
                }
                _ => {
                    if !present
                        && ui
                            .add_enabled(workspace.add_file.is_none(), Button::new("Add file…", p))
                            .clicked()
                    {
                        add = Some(file.clone());
                    }
                }
            }
        });
        muted(
            ui,
            "Data files the script opens are copied too; they are never sent to AI.",
            p,
        );
    });
    if let Some(relative) = add {
        workspace.add_file = Some(Task::spawn(ui.ctx(), async move {
            let picked = rfd::AsyncFileDialog::new()
                .set_title(format!("Choose the file for {relative}"))
                .pick_file()
                .await;
            Ok(picked.map(|file| (relative, file.path().to_path_buf())))
        }));
    }
}

fn needs_card(ui: &mut egui::Ui, workspace: &Workspace, p: &Palette) {
    let needs = &workspace.needs;
    titled(ui, "What it needs to run", "found by reading the script", p, |ui| {
        kit::card_rows(ui, p, |ui| {
            kit::kv_row(ui, "Protocols", p, |ui| {
                if needs.protocols.is_empty() {
                    ui.label(RichText::new("none detected").color(p.muted));
                } else {
                    ui.horizontal(|ui| {
                        for protocol in &needs.protocols {
                            kit::tag(ui, protocol, p.accent, p);
                        }
                    });
                }
                if needs.protocols.contains(&"Browser") {
                    muted(ui, "Browser tests start a Chrome on this computer.", p);
                }
            });
            if !needs.hosts.is_empty() {
                kit::kv(ui, "Hosts in the script", needs.hosts.join(", "), p);
            }
            if needs.writes {
                kit::kv_row(ui, "Changes data", p, |ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new("Sends POST, PUT, PATCH or DELETE requests. Use test data.").color(p.warning),
                        )
                        .wrap(),
                    );
                });
            }
            if !needs.extensions.is_empty() {
                kit::kv_row(ui, "k6 extensions", p, |ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!(
                                "{} — the standard k6 can't run these",
                                needs.extensions.join(", ")
                            ))
                            .color(p.error),
                        )
                        .wrap(),
                    );
                });
            }
            if !needs.remote_imports.is_empty() {
                kit::kv_row(ui, "Downloaded modules", p, |ui| {
                    muted(ui, needs.remote_imports.join("\n"), p);
                });
            }
            if !needs.computed.is_empty() {
                kit::kv_row(ui, "Can't be listed", p, |ui| {
                    muted(ui, needs.computed.join("\n"), p);
                });
            }
            if !needs.written_secrets.is_empty() {
                kit::kv_row(ui, "Secrets in the file", p, |ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new(needs.written_secrets.join("\n"))
                                .monospace()
                                .size(text::S)
                                .color(p.warning),
                        )
                        .wrap(),
                    );
                    muted(
                        ui,
                        "Hidden before anything is sent to AI. Better read them from __ENV.",
                        p,
                    );
                });
            }
        });
    });
}

fn record_card(
    ui: &mut egui::Ui,
    namespaces: &mut BTreeSet<String>,
    quiet: &mut u64,
    tester: &mut String,
    conn: &Connection,
    p: &Palette,
) {
    titled(ui, "Report", "what is recorded beside the load", p, |ui| {
        kit::card_rows(ui, p, |ui| {
            setting(
                ui,
                "Watch namespaces",
                "Their pods' CPU, memory, restarts and events go into the report",
                p,
                |ui| {
                    namespace_picker(ui, namespaces, conn, p);
                    if !namespaces.is_empty() {
                        kit::chips(ui, namespaces.iter().map(String::as_str), p.accent);
                    }
                },
            );
            setting(ui, "Before and after", "Recorded without load, to compare", p, |ui| {
                let shown = QUIET
                    .iter()
                    .find(|(secs, _)| secs == quiet)
                    .map_or("30 seconds", |(_, label)| label);
                let items: Vec<(String, String)> = QUIET
                    .iter()
                    .map(|(_, label)| (label.to_string(), String::new()))
                    .collect();
                let chosen = QUIET.iter().position(|(secs, _)| secs == quiet);
                if let Some(index) = kit::select_menu(ui, shown, 200.0, &items, chosen, p) {
                    *quiet = QUIET[index].0;
                }
            });
            setting(ui, "Tester", "", p, |ui| {
                kit::text_field(ui, tester, "name on the report", 260.0);
            });
        });
    });
}

fn namespace_picker(ui: &mut egui::Ui, chosen: &mut BTreeSet<String>, conn: &Connection, p: &Palette) {
    let label = match chosen.len() {
        0 => "Choose namespaces".to_string(),
        1 => "1 namespace".to_string(),
        n => format!("{n} namespaces"),
    };
    let response = kit::select_field(ui, &label, 260.0, false, p);
    egui::Popup::menu(&response)
        .width(260.0)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            ui.set_min_width(244.0);
            let mut names: BTreeSet<String> = conn.namespaces().into_iter().collect();
            names.extend(chosen.iter().cloned());
            if names.is_empty() {
                muted(ui, "No namespaces have been read yet", p);
                // Starts the watch the next look reads from.
                conn.store("Namespace");
            }
            egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                for name in names {
                    let mut on = chosen.contains(&name);
                    if kit::checkbox(ui, &mut on, &name, p).changed() {
                        if on {
                            chosen.insert(name);
                        } else {
                            chosen.remove(&name);
                        }
                    }
                }
            });
        });
}
