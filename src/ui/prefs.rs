//! Preferences: a list of sections on the left, and the chosen section's settings on the right.

use super::{margin, margin_xy, radius, size, space};
use eframe::egui::{self, Align, Layout, RichText};

use crate::app::{Action, App};
use crate::catalog;
use crate::k8s::istioctl;
use crate::settings::Settings;
use crate::theme;
use crate::theme::Palette;
use crate::theme::Weight as _;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Appearance,
    Terminal,
    Logs,
    Helm,
    Traffic,
    Kubeconfig,
    Clusters,
    Resources,
    About,
}

impl Section {
    const ALL: [Section; 9] = [
        Section::Appearance,
        Section::Terminal,
        Section::Logs,
        Section::Helm,
        Section::Traffic,
        Section::Kubeconfig,
        Section::Clusters,
        Section::Resources,
        Section::About,
    ];

    fn title(self) -> &'static str {
        match self {
            Section::Appearance => "Appearance",
            Section::Terminal => "Terminal",
            Section::Logs => "Logs",
            Section::Helm => "Helm",
            Section::Traffic => "Traffic",
            Section::Kubeconfig => "Kubeconfig sources",
            Section::Clusters => "Cluster names",
            Section::Resources => "Resource usage",
            Section::About => "About",
        }
    }

    fn about(self) -> &'static str {
        match self {
            Section::Appearance => {
                "The colour theme for the whole window. The command palette (Ctrl+K) also switches themes."
            }
            Section::Terminal => "The shell that opens in the dock, and how large its text is.",
            Section::Logs => "How much of a pod's log loads at first, and whether lines show their time.",
            Section::Helm => {
                "The helm and istioctl programs Kaleido runs for chart, release and Istio upgrade actions. Kaleido finds istioctl by itself, and can install it."
            }
            Section::Traffic => "The agent Kaleido installs in a cluster to capture network traffic.",
            Section::Kubeconfig => "Clusters are read from $KUBECONFIG, ~/.kube/config and the sources below.",
            Section::Clusters => "Names shown in place of the context name. Clear a name to go back to the context.",
            Section::Resources => {
                "What Kaleido itself uses of this computer. The figures update every second while this page is open."
            }
            Section::About => "The version you are running, and whether a newer one has been released.",
        }
    }
}

/// Opens Preferences on the Resource usage page, as the tray menu's item does.
pub fn open_resources(ctx: &egui::Context) {
    ctx.data_mut(|d| d.insert_temp(egui::Id::new("prefs-section"), Section::Resources));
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
        .exact_size(NAV_WIDTH)
        .resizable(false)
        .frame(
            egui::Frame::new()
                .fill(p.sidebar)
                .inner_margin(margin_xy(space::M, space::XL)),
        )
        .show(root, |ui| {
            ui.label(RichText::new("Preferences").semibold().size(16.0));
            ui.add_space(space::M);
            ui.spacing_mut().item_spacing.y = space::XXS;
            for item in Section::ALL {
                if nav_item(ui, item.title(), item == section, &p).clicked() {
                    section = item;
                }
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
        .frame(
            egui::Frame::new()
                .fill(p.bg)
                .inner_margin(margin_xy(space::XXL, space::XL)),
        )
        .show(root, |ui| {
            super::scroll_to_edge(ui, space::XXL, |ui| {
                ui.heading(RichText::new(section.title()).semibold());
                ui.add_space(space::XXS);
                ui.label(RichText::new(section.about()).color(p.muted));
                ui.add_space(space::XL);
                match section {
                    Section::Appearance => changed |= appearance(ui, app, actions, &p),
                    Section::Terminal => changed |= terminal(ui, app, &p),
                    Section::Logs => changed |= logs(ui, app, &p),
                    Section::Helm => changed |= helm(ui, app, &p),
                    Section::Traffic => changed |= traffic(ui, app, &p),
                    Section::Kubeconfig => changed |= kubeconfig(ui, app, actions, &p),
                    Section::Clusters => changed |= clusters(ui, app, &p),
                    Section::Resources => resources(ui, app, &p),
                    Section::About => about(ui, app, actions, &p),
                }
                ui.add_space(space::XL);
            });
        });

    if changed {
        app.settings.save();
    }
}

/// Width of the list of sections.
const NAV_WIDTH: f32 = 208.0;

/// Width given to the control on the right of a setting.
const CONTROL_WIDTH: f32 = 280.0;

/// One entry in the list of sections: a full-width row that fills with the accent when chosen.
fn nav_item(ui: &mut egui::Ui, label: &str, selected: bool, p: &Palette) -> egui::Response {
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), size::NAV_ROW), egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, true, selected, label));
    // The same soft accent pill as the cluster sidebar's current page.
    let fill = if selected {
        p.tint(p.accent, p.sidebar, 0.15)
    } else if response.hovered() {
        p.tint(p.text, p.sidebar, 0.05)
    } else {
        egui::Color32::TRANSPARENT
    };
    let color = if selected { p.text } else { p.muted };
    let color = if response.hovered() { p.text } else { color };
    let family = if selected {
        crate::theme::medium()
    } else {
        egui::FontFamily::Proportional
    };
    let painter = ui.painter();
    painter.rect_filled(rect, radius::M, fill);
    painter.text(
        egui::pos2(rect.left() + space::M, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::new(13.5, family),
        color,
    );
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// A titled group of settings: a small heading above one card whose rows are split by hairlines.
fn group(ui: &mut egui::Ui, p: &Palette, title: &str, add: impl FnOnce(&mut egui::Ui)) {
    if !title.is_empty() {
        ui.label(RichText::new(title.to_uppercase()).size(11.0).semibold().color(p.muted));
        ui.add_space(space::S);
    }
    super::card_rows(ui, p, add);
    ui.add_space(space::XL);
}

/// One setting: its name and a short hint on the left, its control flush right on the same row.
fn setting(
    ui: &mut egui::Ui,
    p: &Palette,
    label: &str,
    hint: &str,
    control: impl FnOnce(&mut egui::Ui) -> bool,
) -> bool {
    row(
        ui,
        p,
        |ui| {
            if hint.is_empty() {
                lead(ui);
            }
            ui.label(RichText::new(label).semibold());
            if !hint.is_empty() {
                ui.label(RichText::new(hint).size(12.0).color(p.muted));
            }
        },
        control,
    )
}

/// A row with anything on the left and a control flush right, centred on the left side's height.
fn row(
    ui: &mut egui::Ui,
    p: &Palette,
    left: impl FnOnce(&mut egui::Ui),
    control: impl FnOnce(&mut egui::Ui) -> bool,
) -> bool {
    super::row_break(ui, p);
    let width = ui.available_width();
    let left_width = (width - CONTROL_WIDTH - space::L).max(120.0);
    let mut changed = false;
    ui.horizontal_top(|ui| {
        let origin = ui.cursor().left_top();
        let text = ui.allocate_ui_with_layout(egui::vec2(left_width, 0.0), Layout::top_down(Align::Min), |ui| {
            ui.set_width(left_width);
            ui.set_min_height(size::CONTROL);
            ui.spacing_mut().item_spacing.y = space::XXS;
            // Centre one- and two-line texts on the control.
            left(ui);
        });
        let height = text.response.rect.height();
        let slot = egui::Rect::from_min_size(
            egui::pos2(origin.x + width - CONTROL_WIDTH, origin.y),
            egui::vec2(CONTROL_WIDTH, height),
        );
        ui.scope_builder(
            egui::UiBuilder::new()
                .max_rect(slot)
                .layout(Layout::right_to_left(Align::Center)),
            |ui| changed = control(ui),
        );
    });
    changed
}

/// Space above a single line of text so that it sits level with a control as tall as a row.
fn lead(ui: &mut egui::Ui) {
    let line = ui.text_style_height(&egui::TextStyle::Body);
    ui.add_space(((size::CONTROL - line) / 2.0).max(0.0));
}

/// A row whose right side is plain text rather than a control.
fn fact(ui: &mut egui::Ui, p: &Palette, label: &str, hint: &str, value: impl Into<String>) {
    let value = value.into();
    setting(ui, p, label, hint, |ui| {
        ui.label(RichText::new(value).monospace());
        false
    });
}

fn appearance(ui: &mut egui::Ui, app: &mut App, actions: &mut Vec<Action>, p: &Palette) -> bool {
    let mut changed = false;
    group(ui, p, "Interface", |ui| {
        changed |= setting(
            ui,
            p,
            "Font size",
            "Text and controls scale together. Ctrl/Cmd + and - also change it.",
            |ui| {
                let changed = font_size(
                    ui,
                    &mut app.settings.font_size,
                    "prefs-ui-size",
                    &crate::settings::FONT_SIZES,
                    p,
                );
                if changed {
                    theme::apply_scale(ui.ctx(), app.scale());
                }
                changed
            },
        );
        changed |= setting(
            ui,
            p,
            "Display scale",
            "Zooms everything on top of Font size. Auto follows the monitor: larger on a 4K screen the system leaves at 100%.",
            |ui| {
                let auto = app.auto_display_scale();
                // Right to left: the list at the edge, the box for any other value beside it.
                let mut changed = display_scale(ui, &mut app.settings.display_scale, auto, p);
                changed |= display_scale_percent(ui, &mut app.settings.display_scale, auto, p);
                if changed {
                    theme::apply_scale(ui.ctx(), app.scale());
                }
                changed
            },
        );
    });
    ui.label(RichText::new("THEME").size(11.0).semibold().color(p.muted));
    ui.add_space(space::S);
    let current = theme::theme(&app.settings.theme).id;
    // As many columns as fit, widened to fill the row.
    let gap = space::L;
    let columns = (((ui.available_width() + gap) / (super::THEME_PREVIEW_WIDTH + gap)) as usize).max(1);
    let width = (ui.available_width() - gap * (columns - 1) as f32) / columns as f32;
    ui.spacing_mut().item_spacing = egui::vec2(gap, gap);
    for row in theme::THEMES.chunks(columns) {
        ui.horizontal(|ui| {
            for t in row {
                if super::theme_preview(ui, t, width, t.id == current, p).clicked() {
                    actions.push(Action::SetTheme(t.id.to_string()));
                }
            }
        });
    }
    changed
}

fn terminal(ui: &mut egui::Ui, app: &mut App, p: &Palette) -> bool {
    let shell_hint = app.settings.shell();
    let mut changed = false;
    group(ui, p, "", |ui| {
        changed |= setting(ui, p, "Shell", "Program started in new terminals", |ui| {
            super::text_field(ui, &mut app.settings.shell, &shell_hint, CONTROL_WIDTH).changed()
        });
        changed |= setting(ui, p, "Font size", "In points", |ui| {
            font_size(
                ui,
                &mut app.settings.terminal_font_size,
                "prefs-terminal-size",
                &TERMINAL_SIZES,
                p,
            )
        });
    });
    changed
}

fn logs(ui: &mut egui::Ui, app: &mut App, p: &Palette) -> bool {
    let mut changed = false;
    group(ui, p, "", |ui| {
        changed |= setting(
            ui,
            p,
            "Lines to load first",
            "Raise Tail in a log tab to load more",
            |ui| super::number_field(ui, &mut app.settings.log_tail_lines, 10..=100_000, 50.0, 120.0, p).changed(),
        );
        changed |= setting(ui, p, "Font size", "In points", |ui| {
            font_size(
                ui,
                &mut app.settings.log_font_size,
                "prefs-log-size",
                &TERMINAL_SIZES,
                p,
            )
        });
        changed |= setting(ui, p, "Show timestamps", "Prefix each line with its time", |ui| {
            super::checkbox(ui, &mut app.settings.log_timestamps, "", p).changed()
        });
    });
    changed
}

/// What the Preferences page knows about `istioctl` on this machine, and an install in progress.
#[derive(Default)]
pub struct IstioctlSetup {
    /// The version to install; empty for the newest release.
    version: String,
    found: super::helm::Loadable<Vec<istioctl::Found>>,
    install: super::helm::Loadable<(String, std::path::PathBuf)>,
}

fn helm(ui: &mut egui::Ui, app: &mut App, p: &Palette) -> bool {
    let mut changed = false;
    group(ui, p, "", |ui| {
        changed |= setting(ui, p, "Helm binary", "A name on PATH, or a full path", |ui| {
            super::text_field(ui, &mut app.settings.helm_path, "helm (from PATH)", CONTROL_WIDTH).changed()
        });
        changed |= setting(
            ui,
            p,
            "Istioctl binary",
            "Leave empty and Kaleido picks the istioctl that matches the Istio version an upgrade moves to, \
             from PATH and the usual folders. Or give a full path.",
            |ui| {
                super::text_field(
                    ui,
                    &mut app.settings.istioctl_path,
                    "found automatically",
                    CONTROL_WIDTH,
                )
                .changed()
            },
        );
    });
    istioctl_install(ui, app, p);
    changed
}

/// The istioctl programs Kaleido can see, and a way to install one when none fits.
fn istioctl_install(ui: &mut egui::Ui, app: &mut App, p: &Palette) {
    let ctx = ui.ctx().clone();
    let setup = &mut app.istioctl_setup;
    setup.found.poll();
    if setup.install.poll() && matches!(setup.install.value, Some(Ok(_))) {
        // The new program shows in the list.
        setup.found = super::helm::Loadable::default();
    }
    if setup.found.idle() {
        setup.found.start(&ctx, async { Ok(istioctl::scan().await) });
    }
    let installing = setup.install.loading();
    group(ui, p, "Istioctl on this computer", |ui| {
        match &setup.found.value {
            Some(Ok(found)) if !found.is_empty() => {
                for f in found {
                    row(
                        ui,
                        p,
                        |ui| {
                            ui.label(RichText::new(format!("istioctl {}", f.version)).semibold());
                            ui.label(RichText::new(f.path.display().to_string()).size(12.0).color(p.muted));
                        },
                        |_| false,
                    );
                }
            }
            Some(_) => {
                setting(
                    ui,
                    p,
                    "None found",
                    "Neither PATH nor the usual folders have an istioctl that runs. Install one below.",
                    |_| false,
                );
            }
            None => {
                row(
                    ui,
                    p,
                    |ui| {
                        lead(ui);
                        ui.label(RichText::new("Looking for istioctl…").color(p.muted));
                    },
                    |_| false,
                );
            }
        }
        setting(
            ui,
            p,
            "Install istioctl",
            "Downloads the release from github.com/istio/istio into Kaleido's own folder and checks its \
             SHA-256. An upgrade needs the version it moves to; leave the version empty for the newest.",
            |ui| {
                // Right to left: the button comes first, then the version beside it.
                let go = ui
                    .add_enabled(!installing, super::Button::new("Install", p).primary())
                    .clicked();
                if installing {
                    ui.add(egui::Spinner::new());
                }
                super::text_field(ui, &mut setup.version, "newest", 130.0);
                if go {
                    let version = setup.version.clone();
                    setup.install.start(&ctx, async move {
                        tokio::task::spawn_blocking(move || istioctl::install(&version)).await?
                    });
                }
                false
            },
        );
    });
    match &setup.install.value {
        Some(Ok((version, path))) => {
            ui.label(
                RichText::new(format!("Installed istioctl {version} at {}", path.display()))
                    .color(p.ok)
                    .size(12.0),
            );
        }
        Some(Err(e)) => {
            ui.add(egui::Label::new(RichText::new(e).color(p.error).size(12.0)).wrap());
        }
        None => {}
    }
}

fn traffic(ui: &mut egui::Ui, app: &mut App, p: &Palette) -> bool {
    let mut changed = false;
    group(ui, p, "", |ui| {
        changed |= setting(
            ui,
            p,
            "Agent image",
            "Where clusters pull the agent from. Leave empty for the image that matches this version of Kaleido, or point it at your own registry for clusters without internet access.",
            |ui| {
                let hint = kaleido_observe_proto::default_image();
                super::text_field(ui, &mut app.settings.observe_image, &hint, CONTROL_WIDTH).changed()
            },
        );
    });
    changed
}

fn kubeconfig(ui: &mut egui::Ui, app: &mut App, actions: &mut Vec<Action>, p: &Palette) -> bool {
    let mut changed = false;
    let mut remove = None;
    group(ui, p, "Extra sources", |ui| {
        for (i, path) in app.settings.kubeconfigs.iter().enumerate() {
            let removed = row(
                ui,
                p,
                |ui| {
                    lead(ui);
                    ui.label(RichText::new(path.display().to_string()).monospace());
                },
                |ui| super::small_button(ui, "Remove", p).clicked(),
            );
            if removed {
                remove = Some(i);
            }
        }
        if app.settings.kubeconfigs.is_empty() {
            row(
                ui,
                p,
                |ui| {
                    lead(ui);
                    ui.label(RichText::new("No extra sources yet.").color(p.muted));
                },
                |_| false,
            );
        }
        row(
            ui,
            p,
            |ui| {
                lead(ui);
                ui.label(RichText::new("Add another kubeconfig file to read clusters from.").color(p.muted));
            },
            |ui| {
                if super::tool_button(ui, "Add kubeconfig…", p).clicked() {
                    actions.push(Action::AddKubeconfig);
                }
                false
            },
        );
    });
    if let Some(i) = remove {
        let path = app.settings.kubeconfigs.remove(i);
        // A kubeconfig pasted into Kaleido lives only in Kaleido's own folder, credentials and
        // all: removing the source removes that copy too, rather than leaving it on disk.
        if !app.settings.read_only
            && catalog::is_pasted(&Settings::dir(), &path)
            && let Err(err) = std::fs::remove_file(&path)
        {
            tracing::warn!("removing {}: {err}", path.display());
        }
        changed = true;
        actions.push(Action::ReloadCatalog);
    }

    group(ui, p, "Files read now", |ui| {
        for path in catalog::sources(&app.settings.kubeconfigs) {
            super::row_break(ui, p);
            ui.label(
                RichText::new(path.display().to_string())
                    .monospace()
                    .size(12.0)
                    .color(p.muted),
            );
        }
    });
    changed
}

fn clusters(ui: &mut egui::Ui, app: &mut App, p: &Palette) -> bool {
    let mut changed = false;
    if app.catalog.clusters.is_empty() {
        ui.label(RichText::new("No clusters found yet.").color(p.muted));
        return false;
    }
    group(ui, p, "", |ui| {
        for c in &app.catalog.clusters {
            let mut name = app.settings.cluster_names.get(&c.id).cloned().unwrap_or_default();
            changed |= setting(ui, p, &c.context, &c.server, |ui| {
                let edited = super::text_field(ui, &mut name, &c.context, CONTROL_WIDTH).changed();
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

/// The logo, the version and the update check.
fn about(ui: &mut egui::Ui, app: &mut App, actions: &mut Vec<Action>, p: &Palette) {
    use crate::update::State;

    app.update.poll();
    super::card(ui, p, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = space::L;
            ui.add(egui::Image::new(&super::logo(ui.ctx())).fit_to_exact_size(egui::vec2(56.0, 56.0)));
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = space::XXS;
                ui.label(RichText::new("Kaleido").size(20.0).semibold());
                ui.label(RichText::new(env!("CARGO_PKG_DESCRIPTION")).color(p.muted));
                if super::link(ui, "Source on GitHub", p) {
                    actions.push(Action::OpenUrl(format!("https://github.com/{}", crate::update::REPO)));
                }
            });
        });
    });
    ui.add_space(space::XL);

    let mut next = None;
    group(ui, p, "Updates", |ui| {
        fact(ui, p, "Installed version", "", env!("CARGO_PKG_VERSION"));
        let state = &app.update;
        let (title, color, hint) = match state {
            State::Idle => (
                "Check for updates",
                p.text,
                "Kaleido asks GitHub whether a newer release is out.".to_string(),
            ),
            State::Checking(_) => ("Checking for updates…", p.text, String::new()),
            State::UpToDate => ("You're up to date", p.ok, "This is the newest release.".to_string()),
            State::Available(r) => (
                "A new version is available",
                p.accent,
                match &r.archive {
                    Some(asset) if crate::update::can_install(asset) => {
                        format!("Version {} can be installed here.", r.version)
                    }
                    Some(asset) => format!("Version {} can be downloaded: {}", r.version, asset.name),
                    None => format!("Version {} has no build for this platform yet.", r.version),
                },
            ),
            State::Downloading(r, _) => (
                "Downloading…",
                p.text,
                r.archive.as_ref().map_or(String::new(), |a| a.name.clone()),
            ),
            State::Downloaded(path) => (
                "Downloaded",
                p.ok,
                format!(
                    "Saved to {}. Install it the way you installed Kaleido, then restart.",
                    path.display()
                ),
            ),
            State::Installing(r, _) => (
                "Installing…",
                p.text,
                format!("Kaleido {}. Keep this window open.", r.version),
            ),
            State::Installed(r, path) => (
                "Installed",
                p.ok,
                format!(
                    "Kaleido {} is in place at {}. Restart to run it.",
                    r.version,
                    path.display()
                ),
            ),
            State::Failed(message) => ("The check failed", p.error, message.clone()),
        };
        let busy = matches!(
            state,
            State::Checking(_) | State::Downloading(..) | State::Installing(..)
        );
        row(
            ui,
            p,
            |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = space::S;
                    if busy {
                        ui.spinner();
                    }
                    ui.label(RichText::new(title).semibold().color(color));
                });
                if !hint.is_empty() {
                    ui.add(egui::Label::new(RichText::new(&hint).size(12.0).color(p.muted)).wrap());
                }
            },
            |ui| {
                // Buttons are added from the right, so the main one goes first.
                match state {
                    State::Idle => {
                        if super::primary_button(ui, "Check for updates", p).clicked() {
                            next = Some(State::check(ui.ctx()));
                        }
                    }
                    State::UpToDate => {
                        if super::tool_button(ui, "Check again", p).clicked() {
                            next = Some(State::check(ui.ctx()));
                        }
                    }
                    State::Failed(_) => {
                        if super::tool_button(ui, "Try again", p).clicked() {
                            next = Some(State::check(ui.ctx()));
                        }
                    }
                    State::Available(release) => {
                        if let Some(asset) = &release.archive {
                            if crate::update::can_install(asset) {
                                if super::primary_button(ui, "Download and install", p).clicked() {
                                    next = Some(State::install(ui.ctx(), release.clone(), asset.clone()));
                                }
                            } else if super::primary_button(ui, "Download", p).clicked() {
                                next = Some(State::download(ui.ctx(), release.clone(), asset.clone()));
                            }
                        }
                        if super::tool_button(ui, "Release page", p).clicked() {
                            actions.push(Action::OpenUrl(release.page.clone()));
                        }
                    }
                    State::Downloaded(path) => {
                        if path.extension().is_some_and(|ext| ext == "dmg")
                            && super::primary_button(ui, "Open installer", p).clicked()
                        {
                            actions.push(Action::OpenUrl(path.display().to_string()));
                        }
                        if super::primary_button(ui, "Show in folder", p).clicked() {
                            let dir = path.parent().map(|d| d.display().to_string()).unwrap_or_default();
                            actions.push(Action::OpenUrl(dir));
                        }
                    }
                    State::Installed(_, path) => {
                        if super::primary_button(ui, "Restart now", p).clicked() {
                            actions.push(Action::Restart(path.clone()));
                        }
                    }
                    State::Checking(_) | State::Downloading(..) | State::Installing(..) => {}
                }
                false
            },
        );
    });
    if let Some(next) = next {
        app.update = next;
    }
    if let State::Available(release) = &app.update {
        group(ui, p, "Release notes", |ui| {
            super::row_break(ui, p);
            if release.notes.trim().is_empty() {
                ui.label(RichText::new("This release has no notes.").color(p.muted));
            } else {
                super::scroll_within(ui, 0.0, egui::ScrollArea::vertical().max_height(220.0), |area, ui| {
                    area.show(ui, |ui| {
                        ui.add(egui::Label::new(RichText::new(release.notes.trim()).color(p.muted)).wrap());
                    })
                });
            }
        });
    }
}

/// What the app uses of the machine, and what it is holding on to for the clusters.
fn resources(ui: &mut egui::Ui, app: &mut App, p: &Palette) {
    if app.usage.tick() || app.usage.is_live() {
        ui.ctx().request_repaint_after(crate::usage::INTERVAL);
    }
    let u = &app.usage;

    let memory_hint = if u.total_memory > 0 {
        format!("of {} on this computer", crate::usage::bytes(u.total_memory))
    } else {
        String::new()
    };
    let cpu_hint = format!("of one core · {} cores", u.cores);
    let memory: Vec<f32> = u.memory.iter().map(|&b| b as f32).collect();
    let cpu: Vec<f32> = u.cpu.iter().copied().collect();
    let (memory_now, cpu_now) = (crate::usage::bytes(u.memory_now()), format!("{:.1} %", u.cpu_now()));
    ui.columns(2, |cols| {
        tile(
            &mut cols[0],
            p,
            "Memory",
            &memory_now,
            &memory_hint,
            &memory,
            0.0,
            memory_label,
        );
        tile(&mut cols[1], p, "CPU", &cpu_now, &cpu_hint, &cpu, 10.0, cpu_label);
    });
    ui.add_space(space::XL);

    let (mut ready, mut watches, mut objects, mut terminals, mut logs, mut editors) = (0, 0, 0, 0, 0, 0);
    for view in app.clusters.values() {
        if let crate::app::ConnState::Ready(conn) = &view.state {
            ready += 1;
            let (w, o) = conn.watch_stats();
            watches += w;
            objects += o;
        }
        for tab in &view.dock.tabs {
            match tab.kind {
                super::dock::DockKind::Terminal(_) => terminals += 1,
                super::dock::DockKind::Logs(_) => logs += 1,
                _ => editors += 1,
            }
        }
    }
    let open = app.forwards.len();

    group(ui, p, "Process", |ui| {
        fact(
            ui,
            p,
            "Running for",
            "Since Kaleido was started",
            crate::usage::span(u.uptime),
        );
        fact(
            ui,
            p,
            "Share of memory",
            "Of everything installed in this computer",
            if u.total_memory > 0 {
                format!("{:.1} %", 100.0 * u.memory_now() as f64 / u.total_memory as f64)
            } else {
                "–".into()
            },
        );
    });
    group(ui, p, "Held for your clusters", |ui| {
        fact(ui, p, "Connected clusters", "", ready.to_string());
        fact(
            ui,
            p,
            "Live watches",
            "One for each kind of resource you have opened",
            watches.to_string(),
        );
        fact(
            ui,
            p,
            "Objects in memory",
            "Kept up to date by the watches",
            objects.to_string(),
        );
    });
    group(ui, p, "Open in the dock", |ui| {
        fact(ui, p, "Terminals", "Each one is a shell process", terminals.to_string());
        fact(ui, p, "Log streams", "", logs.to_string());
        fact(ui, p, "Editors", "YAML being edited or created", editors.to_string());
        fact(ui, p, "Port forwards", "", open.to_string());
    });
}

/// A figure with its caption and a bar graph of how it moved over the last two minutes.
#[allow(clippy::too_many_arguments)]
fn tile(
    ui: &mut egui::Ui,
    p: &Palette,
    title: &str,
    value: &str,
    hint: &str,
    history: &[f32],
    floor: f32,
    label: fn(f32) -> String,
) {
    egui::Frame::new()
        .fill(p.card)
        .stroke(egui::Stroke::new(1.0, p.border))
        .corner_radius(super::CARD_RADIUS)
        .inner_margin(margin(space::L))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(title.to_uppercase()).size(11.0).semibold().color(p.muted));
            ui.add_space(space::XS);
            ui.label(RichText::new(value).size(24.0).semibold());
            ui.label(RichText::new(hint).size(12.0).color(p.muted));
            ui.add_space(space::M);
            graph(ui, p, history, floor, label);
        });
}

/// Bars for the samples, newest at the right. The scale starts at zero and reaches at least `floor`.
fn graph(ui: &mut egui::Ui, p: &Palette, history: &[f32], floor: f32, label: fn(f32) -> String) {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 64.0), egui::Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, radius::S, p.field());
    let top = history.iter().copied().fold(floor, f32::max) * 1.1;
    if top <= 0.0 {
        return;
    }
    let slot = rect.width() / crate::usage::HISTORY as f32;
    let first = crate::usage::HISTORY.saturating_sub(history.len());
    let px = 1.0 / ui.pixels_per_point();
    let snap = |x: f32| (x / px).round() * px;
    for (i, &v) in history.iter().enumerate() {
        let x0 = snap(rect.left() + (first + i) as f32 * slot);
        let x1 = snap(rect.left() + (first + i + 1) as f32 * slot);
        let h = (v / top).clamp(0.0, 1.0) * (rect.height() - 2.0);
        // A pixel of air between bars, unless they are too thin to spare it.
        let bar = egui::Rect::from_min_max(
            egui::pos2(x0, rect.bottom() - 1.0 - h),
            egui::pos2(if x1 - x0 > 2.0 * px { x1 - px } else { x1 }, rect.bottom() - 1.0),
        );
        let newest = i + 1 == history.len();
        painter.rect_filled(
            bar,
            0.0,
            if newest {
                p.accent
            } else {
                p.accent.gamma_multiply(0.55)
            },
        );
    }
    response.on_hover_text(format!(
        "Highest in the last two minutes: {}",
        label(history.iter().copied().fold(0.0, f32::max))
    ));
}

fn memory_label(bytes: f32) -> String {
    crate::usage::bytes(bytes as u64)
}

fn cpu_label(percent: f32) -> String {
    format!("{percent:.1} %")
}

/// Whole font sizes offered for the terminal and log views.
const TERMINAL_SIZES: [f32; 16] = [
    9.0, 10.0, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0, 17.0, 18.0, 19.0, 20.0, 21.0, 22.0, 23.0, 24.0,
];

/// Lowest and highest scale the box accepts, in percent.
const SCALE_PERCENT: std::ops::RangeInclusive<f64> = 50.0..=400.0;

/// A box to type (or drag) any display scale in percent. A new value is taken when the typing
/// ends or the drag is let go: applying it on the way would resize the box under the pointer.
fn display_scale_percent(ui: &mut egui::Ui, value: &mut Option<f32>, auto: f32, p: &Palette) -> bool {
    let id = ui.id().with("display-scale-percent");
    let draft: Option<f64> = ui.data(|d| d.get_temp(id));
    let current = f64::from(value.unwrap_or(auto) * 100.0).round();
    let mut percent = draft.unwrap_or(current);
    let response = super::number_field_with(ui, &mut percent, SCALE_PERCENT, 1.0, 84.0, p, |drag| {
        drag.suffix("%").fixed_decimals(0).update_while_editing(false)
    })
    .on_hover_text("Type a percentage, or drag");
    if response.dragged() {
        ui.data_mut(|d| d.insert_temp(id, percent));
    } else {
        ui.data_mut(|d| d.remove_temp::<f64>(id));
    }
    // A drag brought back to where it began, or one stopped at the range's end, changes nothing:
    // it must not turn Auto into a fixed scale.
    let done = (response.drag_stopped() || (response.changed() && !response.dragged())) && percent != current;
    if done {
        *value = Some((percent / 100.0) as f32);
    }
    done
}

fn percent(scale: f32) -> String {
    format!("{}%", (scale * 100.0).round())
}

/// A drop-down of display scales, led by Auto, which stands for `auto` on this monitor.
fn display_scale(ui: &mut egui::Ui, value: &mut Option<f32>, auto: f32, p: &Palette) -> bool {
    let mut changed = false;
    let shown = match *value {
        None => format!("Auto ({})", percent(auto)),
        Some(scale) => percent(scale),
    };
    ui.push_id("prefs-display-scale", |ui| {
        super::select(ui, &shown, 120.0, p, |ui| {
            if ui
                .selectable_label(value.is_none(), format!("Auto ({})", percent(auto)))
                .clicked()
            {
                *value = None;
                changed = true;
                ui.close();
            }
            for scale in crate::settings::DISPLAY_SCALES {
                if ui.selectable_label(*value == Some(scale), percent(scale)).clicked() {
                    *value = Some(scale);
                    changed = true;
                    ui.close();
                }
            }
        });
    });
    changed
}

/// A drop-down of whole font sizes; a stored size between two steps is shown as it is.
fn font_size(ui: &mut egui::Ui, value: &mut f32, id: &str, sizes: &[f32], p: &Palette) -> bool {
    let mut changed = false;
    ui.push_id(id, |ui| {
        super::select(ui, &format!("{value} pt"), 120.0, p, |ui| {
            for &size in sizes {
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
