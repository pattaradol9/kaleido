//! Preferences: a list of sections on the left, and the chosen section's settings on the right.

use eframe::egui::{self, Align, Layout, Margin, RichText};

use crate::app::{Action, App};
use crate::catalog;
use crate::settings::Settings;
use crate::theme;
use crate::theme::Palette;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Appearance,
    Terminal,
    Logs,
    Helm,
    Kubeconfig,
    Clusters,
}

impl Section {
    const ALL: [Section; 6] = [
        Section::Appearance,
        Section::Terminal,
        Section::Logs,
        Section::Helm,
        Section::Kubeconfig,
        Section::Clusters,
    ];

    fn title(self) -> &'static str {
        match self {
            Section::Appearance => "Appearance",
            Section::Terminal => "Terminal",
            Section::Logs => "Logs",
            Section::Helm => "Helm",
            Section::Kubeconfig => "Kubeconfig sources",
            Section::Clusters => "Cluster names",
        }
    }

    fn about(self) -> &'static str {
        match self {
            Section::Appearance => {
                "The colour theme for the whole window. The command palette (Ctrl+K) also switches themes."
            }
            Section::Terminal => "The shell that opens in the dock, and how large its text is.",
            Section::Logs => "How much of a pod's log loads at first, and whether lines show their time.",
            Section::Helm => "The helm program Kaleido runs for chart and release actions.",
            Section::Kubeconfig => "Clusters are read from $KUBECONFIG, ~/.kube/config and the sources below.",
            Section::Clusters => "Names shown in place of the context name. Clear a name to go back to the context.",
        }
    }
}

pub fn show(root: &mut egui::Ui, app: &mut App, actions: &mut Vec<Action>) {
    let p = app.palette;
    let id = egui::Id::new("prefs-section");
    let mut section = root
        .ctx()
        .data_mut(|d| d.get_temp::<Section>(id))
        .unwrap_or(Section::Appearance);
    let mut changed = false;

    egui::Panel::left("prefs-nav")
        .exact_size(224.0)
        .resizable(false)
        .frame(
            egui::Frame::new()
                .fill(p.sidebar)
                .inner_margin(Margin::symmetric(12, 20)),
        )
        .show(root, |ui| {
            ui.label(RichText::new("Preferences").strong().size(16.0));
            ui.add_space(12.0);
            for item in Section::ALL {
                if super::tab(ui, item.title(), item == section, &p).clicked() {
                    section = item;
                }
                ui.add_space(2.0);
            }
            ui.with_layout(Layout::bottom_up(Align::LEFT), |ui| {
                ui.label(
                    RichText::new(format!("Saved to {}", Settings::dir().join("settings.json").display()))
                        .size(11.0)
                        .color(p.muted),
                );
            });
        });
    root.ctx().data_mut(|d| d.insert_temp(id, section));

    egui::CentralPanel::default()
        .frame(egui::Frame::new().fill(p.bg).inner_margin(Margin::symmetric(32, 24)))
        .show(root, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.set_max_width(ui.available_width().min(1280.0));
                ui.heading(RichText::new(section.title()).strong());
                ui.label(RichText::new(section.about()).color(p.muted));
                ui.add_space(16.0);
                super::card(ui, &p, |ui| match section {
                    Section::Appearance => appearance(ui, app, actions, &p),
                    Section::Terminal => changed |= terminal(ui, app, &p),
                    Section::Logs => changed |= logs(ui, app, &p),
                    Section::Helm => changed |= helm(ui, app, &p),
                    Section::Kubeconfig => changed |= kubeconfig(ui, app, actions, &p),
                    Section::Clusters => changed |= clusters(ui, app, &p),
                });
            });
        });

    if changed {
        app.settings.save();
    }
}

fn appearance(ui: &mut egui::Ui, app: &App, actions: &mut Vec<Action>, p: &Palette) {
    let current = theme::theme(&app.settings.theme).id;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(16.0, 16.0);
        for t in theme::THEMES {
            if super::theme_preview(ui, t, t.id == current, p).clicked() {
                actions.push(Action::SetTheme(t.id.to_string()));
            }
        }
    });
}

fn terminal(ui: &mut egui::Ui, app: &mut App, p: &Palette) -> bool {
    let shell_hint = app.settings.shell();
    let mut changed = false;
    egui::Grid::new("prefs-terminal")
        .num_columns(2)
        .min_col_width(200.0)
        .spacing([32.0, 16.0])
        .show(ui, |ui| {
            changed |= setting(ui, p, "Shell", "Program started in new terminals", |ui| {
                super::text_field(ui, &mut app.settings.shell, &shell_hint, 300.0).changed()
            });
            changed |= setting(ui, p, "Font size", "In points", |ui| {
                font_size(ui, &mut app.settings.terminal_font_size, "prefs-terminal-size", p)
            });
        });
    changed
}

fn logs(ui: &mut egui::Ui, app: &mut App, p: &Palette) -> bool {
    let mut changed = false;
    egui::Grid::new("prefs-logs")
        .num_columns(2)
        .min_col_width(200.0)
        .spacing([32.0, 16.0])
        .show(ui, |ui| {
            changed |= setting(ui, p, "Lines to load first", "The rest loads as you scroll up", |ui| {
                super::number_field(ui, &mut app.settings.log_tail_lines, 10..=100_000, 50.0, 96.0, p).changed()
            });
            changed |= setting(ui, p, "Font size", "In points", |ui| {
                font_size(ui, &mut app.settings.log_font_size, "prefs-log-size", p)
            });
            changed |= setting(ui, p, "Show timestamps", "Prefix each line with its time", |ui| {
                super::checkbox(ui, &mut app.settings.log_timestamps, "", p).changed()
            });
        });
    changed
}

fn helm(ui: &mut egui::Ui, app: &mut App, p: &Palette) -> bool {
    let mut changed = false;
    egui::Grid::new("prefs-helm")
        .num_columns(2)
        .min_col_width(200.0)
        .spacing([32.0, 16.0])
        .show(ui, |ui| {
            changed |= setting(ui, p, "Helm binary", "A name on PATH, or a full path", |ui| {
                super::text_field(ui, &mut app.settings.helm_path, "helm (from PATH)", 300.0).changed()
            });
        });
    changed
}

fn kubeconfig(ui: &mut egui::Ui, app: &mut App, actions: &mut Vec<Action>, p: &Palette) -> bool {
    let mut changed = false;
    let mut remove = None;
    for (i, path) in app.settings.kubeconfigs.iter().enumerate() {
        ui.horizontal(|ui| {
            ui.label(RichText::new(path.display().to_string()).monospace());
            if super::small_button(ui, "Remove", p).clicked() {
                remove = Some(i);
            }
        });
        ui.add_space(4.0);
    }
    if let Some(i) = remove {
        app.settings.kubeconfigs.remove(i);
        changed = true;
        actions.push(Action::ReloadCatalog);
    }
    if app.settings.kubeconfigs.is_empty() {
        ui.label(RichText::new("No extra sources yet.").color(p.muted));
    }
    ui.add_space(8.0);
    if super::tool_button(ui, "Add kubeconfig…", p).clicked() {
        actions.push(Action::AddKubeconfig);
    }

    ui.add_space(20.0);
    ui.label(RichText::new("FILES READ NOW").size(11.0).strong().color(p.muted));
    ui.add_space(4.0);
    for path in catalog::sources(&app.settings.kubeconfigs) {
        ui.label(
            RichText::new(path.display().to_string())
                .monospace()
                .size(12.0)
                .color(p.muted),
        );
    }
    changed
}

fn clusters(ui: &mut egui::Ui, app: &mut App, p: &Palette) -> bool {
    let mut changed = false;
    if app.catalog.clusters.is_empty() {
        ui.label(RichText::new("No clusters found yet.").color(p.muted));
        return false;
    }
    egui::Grid::new("prefs-clusters")
        .num_columns(2)
        .min_col_width(200.0)
        .spacing([32.0, 16.0])
        .show(ui, |ui| {
            for c in &app.catalog.clusters {
                let mut name = app.settings.cluster_names.get(&c.id).cloned().unwrap_or_default();
                changed |= setting(ui, p, &c.context, &c.server, |ui| {
                    let edited = super::text_field(ui, &mut name, &c.context, 300.0).changed();
                    if edited {
                        if name.trim().is_empty() {
                            app.settings.cluster_names.remove(&c.id);
                        } else {
                            app.settings.cluster_names.insert(c.id.clone(), name.clone());
                        }
                    }
                    edited
                });
            }
        });
    changed
}

/// A drop-down of whole font sizes; a stored size between two steps is shown as it is.
fn font_size(ui: &mut egui::Ui, value: &mut f32, id: &str, p: &Palette) -> bool {
    let mut changed = false;
    ui.push_id(id, |ui| {
        super::select(ui, &format!("{value} pt"), 120.0, p, |ui| {
            for size in (9..=24).map(|s| s as f32) {
                if ui.selectable_label(*value == size, format!("{size} pt")).clicked() {
                    *value = size;
                    changed = true;
                    ui.close();
                }
            }
        });
    });
    changed
}

/// One setting: its name and a short hint on the left, its control on the right.
fn setting(
    ui: &mut egui::Ui,
    p: &Palette,
    label: &str,
    hint: &str,
    control: impl FnOnce(&mut egui::Ui) -> bool,
) -> bool {
    ui.vertical(|ui| {
        ui.label(RichText::new(label).strong());
        if !hint.is_empty() {
            ui.label(RichText::new(hint).size(12.0).color(p.muted));
        }
    });
    let changed = control(ui);
    ui.end_row();
    changed
}
