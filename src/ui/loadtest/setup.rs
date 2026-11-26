//! Step 1: analyze the script statically to find what it needs and which cluster workloads to
//! focus on for resource usage.

use std::collections::BTreeSet;

use eframe::egui::{self, RichText};

use super::pipeline;
use super::workspace::{Step, Workspace};
use super::{Env, LoadTestState, QUIET, muted, setting, titled, toast_error};
use crate::app::Action;
use crate::loadtest::is_secret_name;
use crate::loadtest::record::WorkloadRef;
use crate::task::Task;
use crate::theme::{Palette, Weight as _};
use crate::ui::{self as kit, Button, Icon, flow, space, text};

pub(super) fn show(ui: &mut egui::Ui, state: &mut LoadTestState, env: &Env, actions: &mut Vec<Action>) {
    let p = env.p;
    let Some(workspace) = &mut state.workspace else {
        return;
    };
    workspace.check_cluster(ui.ctx(), env.conn, &env.context);
    if !workspace.selection_initialized && !workspace.cluster.loading {
        if let Some(saved) = state.workloads_by_script.get(&workspace.script.id) {
            workspace.watched.extend(saved.iter().cloned());
        } else {
            let mut legacy = workspace
                .cluster
                .focus
                .iter()
                .filter(|w| state.legacy_namespaces.contains(&w.namespace))
                .map(|w| WorkloadRef::new(&w.namespace, &w.name))
                .collect::<Vec<_>>();
            if legacy.len() == 1 {
                workspace.watched.insert(legacy.remove(0));
            } else {
                workspace.watched.extend(
                    workspace
                        .cluster
                        .routes
                        .iter()
                        .filter(|r| !r.ambiguous)
                        .flat_map(|r| r.workloads.iter().map(|name| WorkloadRef::new(&r.namespace, name))),
                );
            }
        }
        workspace.selection_initialized = true;
    }
    flow::body(ui, "loadtest-setup", 0.0, |ui| {
        focus_workloads_card(ui, workspace, p);
        values_card(ui, workspace, p);
        if !workspace.needs.secrets.is_empty() {
            secrets_card(ui, workspace, p);
        }
        files_card(ui, workspace, p);
        needs_card(ui, workspace, p);
        record_card(ui, workspace, &mut state.quiet_secs, &mut state.tester, p);
    });
    let blocker = workspace.blocker();
    let focus_count = workspace.cluster.focus.len();
    let ambiguous = workspace.cluster.chains.iter().any(|r| r.ambiguous);
    let mut next = false;
    flow::footer(
        ui,
        |ui| {
            if let Some(blocker) = &blocker {
                kit::dot(ui, p.warning);
                ui.label(RichText::new(blocker).color(p.muted));
            } else if workspace.cluster.loading {
                kit::dot(ui, p.muted);
                ui.label(RichText::new("Reading cluster routes").color(p.muted));
            } else if ambiguous {
                kit::dot(ui, p.warning);
                ui.label(RichText::new("Multiple routes are possible").color(p.muted));
            } else if focus_count > 0 {
                kit::dot(ui, p.ok);
                ui.label(
                    RichText::new(format!("{focus_count} workload(s) in focus · ready to run or watch")).color(p.muted),
                );
            } else {
                kit::dot(ui, p.ok);
                ui.label(RichText::new("Analysis complete").color(p.muted));
            }
        },
        |ui| {
            next = ui
                .add_enabled(
                    blocker.is_none(),
                    Button::new("Continue to run", p).icon(Icon::Play).primary(),
                )
                .on_hover_text("Inspect the load plan and run k6 with cluster resource recording")
                .clicked();
        },
    );
    if next {
        if let Some(workspace) = &state.workspace {
            state
                .workloads_by_script
                .insert(workspace.script.id.clone(), workspace.watched.iter().cloned().collect());
        }
        let prefs = state.prefs();
        if let Some(workspace) = &mut state.workspace {
            if let Err(err) = workspace.keep_values(&env.library) {
                toast_error(actions, &err);
            }
            actions.push(Action::SaveLoadTest(env.cluster_id.clone(), prefs));
            workspace.step = Step::Run;
        }
    }
}

fn focus_workloads_card(ui: &mut egui::Ui, workspace: &mut Workspace, p: &Palette) {
    let targets = &workspace.cluster.targets;
    let focus = &workspace.cluster.focus;
    let suggested = &workspace.cluster.suggested;
    let shown = if !focus.is_empty() { focus } else { suggested };
    let is_suggested = focus.is_empty() && !suggested.is_empty();
    let figure = if workspace.cluster.loading {
        "reading cluster…".to_string()
    } else if !shown.is_empty() {
        format!("{} workload(s)", shown.len())
    } else {
        format!("{} target URL(s)", targets.requests.len())
    };
    titled(ui, "Workloads to focus on", &figure, p, |ui| {
        if workspace.cluster.loading {
            muted(
                ui,
                "Reading Ingresses, Services, Pods and autoscalers from the cluster…",
                p,
            );
            return;
        }
        if !workspace.cluster.unreadable.is_empty() {
            muted(
                ui,
                format!(
                    "Couldn't read from cluster: {}",
                    workspace.cluster.unreadable.join(", ")
                ),
                p,
            );
            ui.add_space(space::XS);
        }
        if workspace.cluster.chains.iter().any(|r| r.ambiguous) {
            kit::tag(ui, "Route uncertain", p.warning, p);
            muted(
                ui,
                "The cluster has overlapping or conditional matches. The pipeline shows candidate paths.",
                p,
            );
            ui.add_space(space::S);
        }
        if !workspace.cluster.chains.is_empty() {
            kit::caption(ui, "Traffic pipeline", p);
            ui.add_space(space::XS);
            pipeline::show(
                ui,
                &workspace.cluster.chains,
                pipeline::Mode::Analyze(&mut workspace.watched),
                p,
            );
            ui.add_space(space::M);
        }
        if shown.is_empty() {
            if !workspace.cluster.chains.is_empty() {
                muted(
                    ui,
                    "A cluster route matched, but no backing workload could be identified.",
                    p,
                );
            } else if targets.requests.is_empty() {
                muted(
                    ui,
                    "No request URLs were resolved from the script. Fill in any URL variables below.",
                    p,
                );
            } else {
                muted(ui, "No matching cluster route was found for the resolved requests.", p);
            }
        } else {
            if is_suggested {
                muted(
                    ui,
                    "Possible workloads based on script and endpoint names. Select the workloads to include in the report.",
                    p,
                );
                ui.add_space(space::XS);
            }
            kit::card_rows(ui, p, |ui| {
                for w in shown {
                    kit::row_break(ui, p);
                    ui.horizontal_top(|ui| {
                        let key = WorkloadRef::new(&w.namespace, &w.name);
                        let mut watched = workspace.watched.contains(&key);
                        if kit::checkbox(ui, &mut watched, "", p)
                            .on_hover_text("Include this workload in the report")
                            .changed()
                        {
                            if watched {
                                workspace.watched.insert(key);
                            } else {
                                workspace.watched.remove(&key);
                            }
                        }
                        ui.vertical(|ui| {
                            ui.set_max_width(ui.available_width());
                            ui.spacing_mut().item_spacing.y = space::XXS;
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    RichText::new(format!("{}/{}", w.namespace, w.name))
                                        .size(text::M)
                                        .semibold()
                                        .color(p.text),
                                );
                                let pod_color = if w.ready == 0 {
                                    p.error
                                } else if w.pods <= 1 {
                                    p.warning
                                } else {
                                    p.ok
                                };
                                kit::tag(ui, &format!("{}/{} ready", w.ready, w.pods), pod_color, p);
                                if is_suggested {
                                    kit::tag(ui, "Suggested", p.accent, p);
                                }
                                for note in w.notes.iter().filter(|note| **note != "No ready pods") {
                                    let color = if *note == "No autoscaler" { p.accent } else { p.warning };
                                    kit::tag(ui, note, color, p);
                                }
                            });
                            let hpa = w.autoscaler.as_deref().unwrap_or("none");
                            muted(
                                ui,
                                format!(
                                    "CPU {} / {} · Mem {} / {} (req/lim per pod) · HPA: {hpa}",
                                    w.cpu_request, w.cpu_limit, w.memory_request, w.memory_limit
                                ),
                                p,
                            );
                            if !is_suggested {
                                let label = if w.routes.len() == 1 {
                                    "1 route match".to_string()
                                } else {
                                    format!("{} route matches", w.routes.len())
                                };
                                ui.label(RichText::new(label).size(text::S).color(p.muted))
                                    .on_hover_text(w.routes.join("\n"));
                            }
                        });
                    });
                }
            });
        }
        if !workspace.cluster.missing_routes.is_empty() {
            ui.add_space(space::S);
            muted(
                ui,
                format!(
                    "Unmatched target paths: {}",
                    workspace.cluster.missing_routes.join(", ")
                ),
                p,
            );
        }
        if !targets.unresolved.is_empty() {
            ui.add_space(space::XS);
            muted(
                ui,
                format!(
                    "Request URLs the analyzer could not resolve: {}",
                    targets.unresolved.join(", ")
                ),
                p,
            );
        }
    });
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
            "Data files the script opens are copied into Kaleido alongside the script.",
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
            let origins: BTreeSet<_> = workspace
                .cluster
                .targets
                .requests
                .iter()
                .map(|r| r.origin.as_str())
                .collect();
            if !origins.is_empty() {
                kit::kv(
                    ui,
                    "Request origins",
                    origins.into_iter().collect::<Vec<_>>().join(", "),
                    p,
                );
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

fn record_card(ui: &mut egui::Ui, workspace: &mut Workspace, quiet: &mut u64, tester: &mut String, p: &Palette) {
    titled(ui, "Report", "what is recorded beside the load", p, |ui| {
        kit::card_rows(ui, p, |ui| {
            setting(
                ui,
                "Workloads to record",
                "CPU, memory, replicas, restarts and related events",
                p,
                |ui| {
                    let selected: Vec<_> = workspace.watched.iter().cloned().collect();
                    for workload in selected {
                        watch_checkbox(ui, &workload, &mut workspace.watched, p);
                    }
                    workload_picker(ui, workspace, p);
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

fn watch_checkbox(ui: &mut egui::Ui, workload: &WorkloadRef, chosen: &mut BTreeSet<WorkloadRef>, p: &Palette) {
    let mut on = chosen.contains(workload);
    if kit::checkbox(ui, &mut on, &workload.to_string(), p).changed() {
        if on {
            chosen.insert(workload.clone());
        } else {
            chosen.remove(workload);
        }
    }
}

fn workload_picker(ui: &mut egui::Ui, workspace: &mut Workspace, p: &Palette) {
    let response = kit::select_field(ui, "Choose workloads", 260.0, false, p);
    let opening = response.clicked();
    let shown = egui::Popup::menu(&response)
        .width(360.0)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            ui.set_min_width(344.0);
            let search = kit::search_field(
                ui,
                &mut workspace.workload_filter,
                "Filter workloads…",
                ui.available_width(),
                p,
            );
            if opening {
                search.request_focus();
            }
            let needle = workspace.workload_filter.trim().to_ascii_lowercase();
            kit::scroll_within(ui, 0.0, egui::ScrollArea::vertical().max_height(320.0), |area, ui| {
                area.auto_shrink([false, true]).show(ui, |ui| {
                    let mut found = false;
                    for workload in &workspace.cluster.available_workloads {
                        if !needle.is_empty() && !workload.to_string().to_ascii_lowercase().contains(&needle) {
                            continue;
                        }
                        found = true;
                        watch_checkbox(ui, workload, &mut workspace.watched, p);
                    }
                    if !found {
                        muted(ui, "No matching workloads", p);
                    }
                })
            });
        });
    if shown.is_none() {
        workspace.workload_filter.clear();
    }
}
