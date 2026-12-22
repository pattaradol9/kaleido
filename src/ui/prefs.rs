//! Preferences: a list of sections on the left, and the chosen section's settings on the right.

use super::{margin, radius, size, space};
use eframe::egui::{self, Align, Layout, RichText};

use crate::app::{Action, App};
use crate::catalog;
use crate::k8s::helminstall;
use crate::k8s::istioctl;
use crate::loadtest::k6install;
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
    Istio,
    LoadTesting,
    Traffic,
    AI,
    Mcp,
    Kubeconfig,
    Clusters,
    Resources,
    About,
}

impl Section {
    const ALL: [Section; 13] = [
        Section::Appearance,
        Section::Terminal,
        Section::Logs,
        Section::Kubeconfig,
        Section::Clusters,
        Section::Helm,
        Section::Istio,
        Section::LoadTesting,
        Section::Traffic,
        Section::AI,
        Section::Mcp,
        Section::Resources,
        Section::About,
    ];

    fn icon(self) -> super::Icon {
        use super::Icon;
        match self {
            Section::Appearance => Icon::Contrast,
            Section::Terminal => Icon::Terminal,
            Section::Logs => Icon::Lines,
            Section::Helm => Icon::Helm,
            Section::Istio => Icon::Istio,
            Section::LoadTesting => Icon::K6,
            Section::Traffic => Icon::Network,
            Section::AI => Icon::Sparkle,
            Section::Mcp => Icon::Shield,
            Section::Kubeconfig => Icon::Kubernetes,
            Section::Clusters => Icon::Cluster,
            Section::Resources => Icon::Pulse,
            Section::About => Icon::Info,
        }
    }

    fn title(self) -> &'static str {
        match self {
            Section::Appearance => "Appearance",
            Section::Terminal => "Terminal",
            Section::Logs => "Logs",
            Section::Helm => "Helm",
            Section::Istio => "Istio",
            Section::LoadTesting => "Load testing",
            Section::Traffic => "Traffic",
            Section::AI => "AI",
            Section::Mcp => "MCP",
            Section::Kubeconfig => "Kubeconfig sources",
            Section::Clusters => "Cluster names",
            Section::Resources => "Resource usage",
            Section::About => "About",
        }
    }

    fn about(self) -> &'static str {
        match self {
            Section::Appearance => {
                "Text size, the app icon and the colour theme. The command palette (Ctrl+K) also switches themes."
            }
            Section::Terminal => "The shell that opens in the dock, and how large its text is.",
            Section::Logs => "How much of a pod's log loads at first, and whether lines show their time.",
            Section::Helm => {
                "The Helm program Kaleido runs for chart and release actions. Kaleido finds one on this computer automatically and can install its own."
            }
            Section::Istio => {
                "The istioctl program Kaleido uses for Istio actions. Kaleido finds a compatible version automatically and can install it."
            }
            Section::LoadTesting => {
                "The k6 program Kaleido runs load tests with. Kaleido finds one on this computer automatically and can download a release for its own use."
            }
            Section::Traffic => "The agent Kaleido installs in a cluster to capture network traffic.",
            Section::AI => "Manage the provider connections used by AI Chat, Traffic queries, and the probes advisor.",
            Section::Mcp => "Control which clusters AI clients may access through Kaleido.",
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
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique("prefs-section"), Section::Resources));
}

/// Opens Preferences directly on the AI provider and model settings.
pub fn open_ai(ctx: &egui::Context) {
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique("prefs-section"), Section::AI));
}

pub fn show(root: &mut egui::Ui, app: &mut App, actions: &mut Vec<Action>) {
    let p = app.palette;
    let id = egui::Id::unique("prefs-section");
    let mut section = root
        .ctx()
        .data_mut(|d| d.get_temp::<Section>(id))
        .unwrap_or(Section::Appearance);
    let mut changed = false;

    super::navigation_panel(root, &p, false, |ui| {
        // Line the title up with the nav icons below it.
        ui.horizontal(|ui| {
            ui.add_space(space::L + 2.0 - super::glyph::SIZE / 2.0);
            ui.label(RichText::new("Preferences").semibold().size(super::text::L));
        });
        ui.add_space(space::M);
        ui.spacing_mut().item_spacing.y = space::XXS;
        for item in Section::ALL {
            if nav_item(ui, item.icon(), item.title(), item == section, &p).clicked() {
                section = item;
            }
        }
        ui.with_layout(Layout::bottom_up(Align::LEFT), |ui| {
            ui.add_space(space::XS);
            ui.label(
                RichText::new(format!("Saved to {}", Settings::dir().join("settings.json").display()))
                    .size(super::text::XS)
                    .color(p.muted),
            );
        });
    });
    root.ctx().data_mut(|d| d.insert_temp(id, section));

    egui::CentralPanel::default()
        .frame(super::page_frame(&p))
        .show(root, |ui| {
            super::scroll_to_edge(ui, super::pad::PAGE_X, |ui| {
                ui.label(
                    RichText::new(section.title())
                        .size(super::text::XXL)
                        .semibold()
                        .color(p.text),
                );
                ui.add_space(space::XXS);
                ui.label(RichText::new(section.about()).color(p.muted));
                ui.add_space(space::XL);
                match section {
                    Section::Appearance => changed |= appearance(ui, app, actions, &p),
                    Section::Terminal => changed |= terminal(ui, app, &p),
                    Section::Logs => changed |= logs(ui, app, &p),
                    Section::Helm => changed |= helm(ui, app, &p),
                    Section::Istio => changed |= istio(ui, app, &p),
                    Section::LoadTesting => changed |= load_testing(ui, app, &p),
                    Section::Traffic => changed |= traffic(ui, app, &p),
                    Section::AI => changed |= ai_settings(ui, app, &p),
                    Section::Mcp => mcp(ui, app, &p, actions),
                    Section::Kubeconfig => changed |= kubeconfig(ui, app, actions, &p),
                    Section::Clusters => changed |= clusters(ui, app, &p),
                    Section::Resources => resources(ui, app, &p),
                    Section::About => changed |= about(ui, app, actions, &p),
                }
                ui.add_space(space::XL);
            });
        });

    if changed {
        app.settings.save();
    }
}

/// Width reserved for the control group on the right of every setting row.
const CONTROL_WIDTH: f32 = 320.0;
/// Shared width of text fields and selectors; adjacent icons and buttons use the remaining space.
const FIELD_WIDTH: f32 = 264.0;

/// One entry in the list of sections: an icon and a label in a full-width row that fills with the
/// accent when chosen, like the cluster sidebar's pages.
fn nav_item(ui: &mut egui::Ui, icon: super::Icon, label: &str, selected: bool, p: &Palette) -> egui::Response {
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), size::NAV_ROW), egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, selected, label));
    // The same soft accent pill as the cluster sidebar's current page.
    let fill = if selected {
        p.tint(p.accent, p.sidebar, 0.15)
    } else if response.hovered() {
        p.tint(p.text, p.sidebar, 0.05)
    } else {
        egui::Color32::TRANSPARENT
    };
    let family = if selected {
        crate::theme::medium()
    } else {
        egui::FontFamily::Proportional
    };
    let painter = ui.painter();
    painter.rect_filled(rect, radius::M, fill);
    icon.paint(
        painter,
        rect.left_center() + egui::vec2(space::L + 2.0, 0.0),
        super::glyph::SIZE,
        if selected { p.accent } else { p.muted },
    );
    painter.text(
        egui::pos2(rect.left() + 36.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        egui::FontId::new(super::text::NAV, family),
        p.text,
    );
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// A titled group of settings: a small heading above one card whose rows are split by hairlines.
fn group(ui: &mut egui::Ui, p: &Palette, title: &str, add: impl FnOnce(&mut egui::Ui)) {
    if !title.is_empty() {
        super::caption(ui, title, p);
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

/// A font setting typed like VS Code's `fontFamily`: names separated by commas, the first installed
/// one used, blank for `fallback`. The fonts are applied once the field is left. When none of the
/// names is installed, the hint says so.
fn font_setting(
    ui: &mut egui::Ui,
    p: &Palette,
    label: &str,
    hint: &str,
    value: &mut String,
    fallback: &str,
) -> FontEdit {
    let editing_id = ui.make_persistent_id(("font-setting", label));
    let editing = ui.data(|d| d.get_temp::<bool>(editing_id)).unwrap_or(false);
    let names = theme::font_list(value);
    // Looked up only while the field rests, not on every keystroke.
    let missing = !editing && !names.is_empty() && !names.iter().any(|name| theme::font_installed(name));
    let mut committed = false;
    let changed = row(
        ui,
        p,
        |ui| {
            ui.label(RichText::new(label).semibold());
            if missing {
                ui.label(
                    RichText::new(format!("Not installed; {fallback} is used"))
                        .size(12.0)
                        .color(p.error),
                );
            } else {
                ui.label(RichText::new(hint).size(12.0).color(p.muted));
            }
        },
        |ui| {
            let response = super::text_field(ui, value, fallback, FIELD_WIDTH).accessible_name(label);
            // Read before taking the context's data: has_focus locks the context too.
            let focused = response.has_focus();
            ui.data_mut(|d| d.insert_temp(editing_id, focused));
            committed = response.lost_focus();
            response.changed()
        },
    );
    FontEdit { changed, committed }
}

/// What a [`font_setting`] did this frame: the text changed (to save), the field was left (to
/// apply the fonts).
struct FontEdit {
    changed: bool,
    committed: bool,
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
        changed |= setting(
            ui,
            p,
            "CJK font fallback",
            "Renders Chinese, Japanese and Korean text; holds 15-20 MB of memory the whole run",
            |ui| {
                let changed = super::checkbox(ui, &mut app.settings.cjk_fallback, "", p).changed();
                if changed {
                    theme::install_selected_fonts(ui.ctx(), &app.settings);
                }
                changed
            },
        );
    });
    app_icons(ui, app, actions, p);
    super::caption(ui, "Theme", p);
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

/// The app icon styles, side by side.
fn app_icons(ui: &mut egui::Ui, app: &App, actions: &mut Vec<Action>, p: &Palette) {
    group(ui, p, "App icons", |ui| {
        ui.add_space(space::S);
        ui.label(
            RichText::new(
                "Shown in Kaleido, the Dock or taskbar and the tray while it runs. A closed app keeps Classic.",
            )
            .size(super::text::S)
            .color(p.muted),
        );
        ui.add_space(space::S);
        let current = crate::app_icon::app_icon(&app.settings.app_icon).id;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = egui::vec2(space::M, space::M);
            for style in crate::app_icon::APP_ICONS {
                if super::app_icon_choice(ui, style, style.id == current, p).clicked() {
                    actions.push(Action::SetAppIcon(style.id.to_string()));
                }
            }
        });
    });
}

fn terminal(ui: &mut egui::Ui, app: &mut App, p: &Palette) -> bool {
    let shell_hint = app.settings.shell();
    let mut changed = false;
    group(ui, p, "", |ui| {
        changed |= setting(ui, p, "Shell", "Program started in new terminals", |ui| {
            super::text_field(ui, &mut app.settings.shell, &shell_hint, FIELD_WIDTH).changed()
        });
        let edit = font_setting(
            ui,
            p,
            "Font family",
            "Font names separated by commas, as in VS Code; the first one installed is used",
            &mut app.settings.terminal_font_family,
            theme::DEFAULT_TERMINAL_FONT,
        );
        if edit.committed {
            theme::install_selected_fonts(ui.ctx(), &app.settings);
        }
        changed |= edit.changed;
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
            |ui| {
                super::number_field(ui, &mut app.settings.log_tail_lines, 10..=100_000, 50.0, FIELD_WIDTH, p).changed()
            },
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
    install: super::helm::Loadable<istioctl::Applied>,
    activate: super::helm::Loadable<istioctl::Applied>,
    /// The releases github.com/istio/istio lists.
    releases: super::helm::Loadable<Vec<String>>,
    /// The program whose removal is waiting for a second click.
    confirm: Option<std::path::PathBuf>,
    remove: super::helm::Loadable<String>,
}

/// What the Preferences page knows about helm on this machine, and an install in progress.
#[derive(Default)]
pub struct HelmSetup {
    /// The version to install; empty for the newest release.
    version: String,
    found: super::helm::Loadable<Vec<helminstall::Found>>,
    install: super::helm::Loadable<(String, std::path::PathBuf)>,
    /// The releases github.com/helm/helm lists.
    releases: super::helm::Loadable<Vec<String>>,
    /// The program whose removal is waiting for a second click.
    confirm: Option<std::path::PathBuf>,
    remove: super::helm::Loadable<String>,
}

/// What the Preferences page knows about k6 on this machine, and an install in progress.
#[derive(Default)]
pub struct K6Setup {
    /// The version to install; empty for the newest release.
    version: String,
    found: super::helm::Loadable<Vec<k6install::Found>>,
    install: super::helm::Loadable<(String, std::path::PathBuf)>,
    /// The releases github.com/grafana/k6 lists.
    releases: super::helm::Loadable<Vec<String>>,
    /// The program whose removal is waiting for a second click.
    confirm: Option<std::path::PathBuf>,
    remove: super::helm::Loadable<String>,
}

#[derive(Default)]
pub struct AiSetupState {
    editor: Option<crate::ai::Connection>,
    key: String,
    show_key: bool,
    form_error: Option<String>,
    test: Option<crate::task::Task<()>>,
    test_outcome: Option<Result<(), String>>,
    models_task: Option<crate::task::Task<Vec<String>>>,
    models_error: Option<String>,
    model_filter: String,
}

fn helm(ui: &mut egui::Ui, app: &mut App, p: &Palette) -> bool {
    let mut changed = false;
    group(ui, p, "", |ui| {
        changed |= setting(
            ui,
            p,
            "Helm binary",
            "Leave empty and Kaleido picks the helm that chart and release actions run, from its own installs, \
             PATH and the usual folders. Or give a full path.",
            |ui| super::text_field(ui, &mut app.settings.helm_path, "found automatically", FIELD_WIDTH).changed(),
        );
    });
    changed |= helm_install(ui, app, p);
    changed
}

/// The helm programs Kaleido can see, and a way to install one when none is there.
fn helm_install(ui: &mut egui::Ui, app: &mut App, p: &Palette) -> bool {
    let ctx = ui.ctx().clone();
    let configured = app.settings.helm_path.clone();
    let mut changed = false;
    let setup = &mut app.helm_setup;
    setup.found.poll();
    if setup.install.poll()
        && let Some(Ok((_, path))) = &setup.install.value
    {
        // The installed version is what Kaleido runs too.
        setup.found = super::helm::Loadable::default();
        app.settings.helm_path = path.to_string_lossy().into_owned();
        changed = true;
    }
    setup.releases.poll();
    if setup.releases.idle() {
        setup.releases.start(&ctx, async {
            tokio::task::spawn_blocking(helminstall::releases).await?
        });
    }
    if setup.remove.poll() {
        setup.found = super::helm::Loadable::default();
    }
    if setup.found.idle() {
        setup.found.start(&ctx, async { Ok(helminstall::scan().await) });
    }
    let installing = setup.install.loading();
    let found_versions: Vec<String> = match &setup.found.value {
        Some(Ok(found)) => found.iter().map(|f| f.version.clone()).collect(),
        _ => Vec::new(),
    };
    let chosen = if configured.trim().is_empty() {
        None
    } else {
        std::fs::canonicalize(configured.trim()).ok()
    };
    group(ui, p, "Helm on this computer", |ui| {
        match &setup.found.value {
            Some(Ok(found)) if !found.is_empty() => {
                for f in found {
                    let active = chosen.is_some() && chosen == std::fs::canonicalize(&f.path).ok();
                    let ours = helminstall::is_managed(&f.path);
                    let confirming = setup.confirm.as_ref() == Some(&f.path);
                    let busy = setup.remove.loading();
                    let mut ask = false;
                    let mut cancel = false;
                    let mut choose = false;
                    let mut delete = false;
                    row(
                        ui,
                        p,
                        |ui| {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(format!("helm {}", f.version)).semibold());
                                if active {
                                    super::tag(ui, "active", p.accent, p);
                                }
                                if ours {
                                    super::tag(ui, "installed by Kaleido", p.muted, p);
                                }
                            });
                            ui.label(RichText::new(f.path.display().to_string()).size(12.0).color(p.muted));
                        },
                        |ui| {
                            if confirming {
                                if ui.add(super::Button::new("Cancel", p)).clicked() {
                                    cancel = true;
                                }
                                if ui.add(super::Button::new("Remove", p).danger()).clicked() {
                                    delete = true;
                                }
                            } else {
                                if ui
                                    .add_enabled(!busy && !active, super::Button::new("Remove", p))
                                    .on_hover_text(if ours {
                                        "Deletes this version from Kaleido's folder"
                                    } else {
                                        "Deletes this program from your computer"
                                    })
                                    .on_disabled_hover_text(
                                        "It is the one chart and release actions run. Make another one active first.",
                                    )
                                    .clicked()
                                {
                                    ask = true;
                                }
                                if !active
                                    && ui
                                        .add_enabled(!busy, super::Button::new("Use", p).primary())
                                        .on_hover_text("Makes this the helm that chart and release actions run")
                                        .clicked()
                                {
                                    choose = true;
                                }
                            }
                            false
                        },
                    );
                    if ask {
                        setup.confirm = Some(f.path.clone());
                        setup.remove.value = None;
                    }
                    if cancel {
                        setup.confirm = None;
                    }
                    if choose {
                        app.settings.helm_path = f.path.to_string_lossy().into_owned();
                        changed = true;
                    }
                    if delete {
                        let (path, configured) = (f.path.clone(), configured.clone());
                        setup.confirm = None;
                        setup.remove.start(&ctx, async move {
                            tokio::task::spawn_blocking(move || helminstall::remove(&path, &configured)).await?
                        });
                    }
                }
            }
            Some(_) => {
                setting(
                    ui,
                    p,
                    "None found",
                    "Neither PATH nor the usual folders have a helm that runs. Install one below.",
                    |_| false,
                );
            }
            None => {
                row(
                    ui,
                    p,
                    |ui| {
                        lead(ui);
                        ui.label(RichText::new("Looking for helm…").color(p.muted));
                    },
                    |_| false,
                );
            }
        }
        setting(
            ui,
            p,
            "Install helm",
            "Pick a release from github.com/helm/helm. It is downloaded from get.helm.sh into Kaleido's own folder, \
             checked against its SHA-256 and becomes the helm that chart and release actions run.",
            |ui| {
                // Right to left: the button comes first, then the version beside it.
                let go = ui
                    .add_enabled(!installing, super::Button::new("Install", p).primary())
                    .clicked();
                if installing {
                    ui.add(egui::Spinner::new());
                }
                match &setup.releases.value {
                    Some(Ok(list)) if !list.is_empty() => {
                        if !list.contains(&setup.version) {
                            setup.version = list[0].clone();
                        }
                        let have: Vec<&str> = found_versions.iter().map(String::as_str).collect();
                        let items: Vec<(String, String)> = list
                            .iter()
                            .enumerate()
                            .map(|(i, v)| {
                                let mut notes = Vec::new();
                                if i == 0 {
                                    notes.push("latest");
                                }
                                if have.contains(&v.as_str()) {
                                    notes.push("installed");
                                }
                                (v.clone(), notes.join(", "))
                            })
                            .collect();
                        let chosen = list.iter().position(|v| *v == setup.version);
                        let shown = setup.version.clone();
                        if let Some(i) = super::select_menu(ui, &shown, FIELD_WIDTH, &items, chosen, p) {
                            setup.version = list[i].clone();
                        }
                    }
                    Some(_) => {
                        super::text_field(ui, &mut setup.version, "newest (couldn't load the list)", FIELD_WIDTH);
                    }
                    None => {
                        ui.add(egui::Spinner::new());
                        ui.label(RichText::new("Loading releases…").color(p.muted));
                    }
                }
                if go {
                    let version = setup.version.clone();
                    setup.install.start(&ctx, async move {
                        tokio::task::spawn_blocking(move || helminstall::install(&version)).await?
                    });
                }
                false
            },
        );
    });
    match &setup.install.value {
        Some(Ok((version, path))) => {
            ui.label(
                RichText::new(format!(
                    "Installed helm {version}. Chart and release actions run it from {}.",
                    path.display()
                ))
                .color(p.ok)
                .size(12.0),
            );
        }
        Some(Err(e)) => {
            ui.add(egui::Label::new(RichText::new(e).color(p.error).size(12.0)).wrap());
        }
        None => {}
    }
    match &setup.remove.value {
        Some(Ok(done)) => {
            ui.label(RichText::new(done).color(p.ok).size(12.0));
        }
        Some(Err(e)) => {
            ui.add(egui::Label::new(RichText::new(e).color(p.error).size(12.0)).wrap());
        }
        None => {}
    }
    changed
}

fn istio(ui: &mut egui::Ui, app: &mut App, p: &Palette) -> bool {
    let mut changed = false;
    group(ui, p, "", |ui| {
        changed |= setting(
            ui,
            p,
            "Istioctl binary",
            "Leave empty and Kaleido picks the istioctl that matches the Istio version an upgrade moves to, \
             from PATH and the usual folders. Or give a full path.",
            |ui| super::text_field(ui, &mut app.settings.istioctl_path, "found automatically", FIELD_WIDTH).changed(),
        );
    });
    changed |= istioctl_install(ui, app, p);
    changed
}

/// The istioctl programs Kaleido can see, and a way to install one when none fits.
fn istioctl_install(ui: &mut egui::Ui, app: &mut App, p: &Palette) -> bool {
    let ctx = ui.ctx().clone();
    let configured = app.settings.istioctl_path.clone();
    let mut changed = false;
    let setup = &mut app.istioctl_setup;
    setup.found.poll();
    let mut applied = None;
    if setup.install.poll()
        && let Some(Ok(a)) = &setup.install.value
    {
        applied = Some(a.shim.clone());
    }
    if setup.activate.poll()
        && let Some(Ok(a)) = &setup.activate.value
    {
        applied = Some(a.shim.clone());
    }
    if let Some(shim) = applied {
        // The active version is what Kaleido runs too: the stable link, not one version's folder.
        setup.found = super::helm::Loadable::default();
        app.settings.istioctl_path = shim.to_string_lossy().into_owned();
        changed = true;
    }
    setup.releases.poll();
    if setup.releases.idle() {
        setup
            .releases
            .start(&ctx, async { tokio::task::spawn_blocking(istioctl::releases).await? });
    }
    let active = istioctl::active();
    if setup.remove.poll() {
        setup.found = super::helm::Loadable::default();
    }
    if setup.found.idle() {
        setup.found.start(&ctx, async { Ok(istioctl::scan().await) });
    }
    let installing = setup.install.loading();
    let found_versions: Vec<String> = match &setup.found.value {
        Some(Ok(found)) => found.iter().map(|f| f.version.clone()).collect(),
        _ => Vec::new(),
    };
    group(ui, p, "Istioctl on this computer", |ui| {
        match &setup.found.value {
            Some(Ok(found)) if !found.is_empty() => {
                for f in found {
                    let default = active.is_some() && active == std::fs::canonicalize(&f.path).ok();
                    let ours = istioctl::is_managed(&f.path);
                    let confirming = setup.confirm.as_ref() == Some(&f.path);
                    let busy = setup.remove.loading();
                    let mut ask = false;
                    let mut cancel = false;
                    let mut activate = false;
                    let mut delete = false;
                    row(
                        ui,
                        p,
                        |ui| {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(format!("istioctl {}", f.version)).semibold());
                                if default {
                                    super::tag(ui, "active", p.accent, p);
                                }
                                if ours {
                                    super::tag(ui, "installed by Kaleido", p.muted, p);
                                }
                            });
                            ui.label(RichText::new(f.path.display().to_string()).size(12.0).color(p.muted));
                        },
                        |ui| {
                            if confirming {
                                if ui.add(super::Button::new("Cancel", p)).clicked() {
                                    cancel = true;
                                }
                                if ui.add(super::Button::new("Remove", p).danger()).clicked() {
                                    delete = true;
                                }
                            } else {
                                if ui
                                    .add_enabled(!busy && !default, super::Button::new("Remove", p))
                                    .on_hover_text(if ours {
                                        "Deletes this version from Kaleido's folder"
                                    } else {
                                        "Deletes this program from your computer"
                                    })
                                    .on_disabled_hover_text("It is the active version. Make another one active first.")
                                    .clicked()
                                {
                                    ask = true;
                                }
                                if !default
                                    && ui
                                        .add_enabled(!busy, super::Button::new("Use", p).primary())
                                        .on_hover_text("Makes this the istioctl for Kaleido and for new terminals")
                                        .clicked()
                                {
                                    activate = true;
                                }
                            }
                            false
                        },
                    );
                    if ask {
                        setup.confirm = Some(f.path.clone());
                        setup.remove.value = None;
                    }
                    if cancel {
                        setup.confirm = None;
                    }
                    if activate {
                        let path = f.path.clone();
                        setup.activate.start(&ctx, async move {
                            tokio::task::spawn_blocking(move || istioctl::activate(&path)).await?
                        });
                    }
                    if delete {
                        let (path, configured) = (f.path.clone(), configured.clone());
                        setup.confirm = None;
                        setup.remove.start(&ctx, async move {
                            tokio::task::spawn_blocking(move || istioctl::remove(&path, &configured)).await?
                        });
                    }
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
            "Pick a release from github.com/istio/istio. It is downloaded into Kaleido's own folder, checked \
             against its SHA-256 and made the active version.",
            |ui| {
                // Right to left: the button comes first, then the version beside it.
                let go = ui
                    .add_enabled(!installing, super::Button::new("Install", p).primary())
                    .clicked();
                if installing {
                    ui.add(egui::Spinner::new());
                }
                match &setup.releases.value {
                    Some(Ok(list)) if !list.is_empty() => {
                        if !list.contains(&setup.version) {
                            setup.version = list[0].clone();
                        }
                        let have: Vec<&str> = found_versions.iter().map(String::as_str).collect();
                        let items: Vec<(String, String)> = list
                            .iter()
                            .enumerate()
                            .map(|(i, v)| {
                                let mut notes = Vec::new();
                                if i == 0 {
                                    notes.push("latest");
                                }
                                if have.contains(&v.as_str()) {
                                    notes.push("installed");
                                }
                                (v.clone(), notes.join(", "))
                            })
                            .collect();
                        let chosen = list.iter().position(|v| *v == setup.version);
                        let shown = setup.version.clone();
                        if let Some(i) = super::select_menu(ui, &shown, FIELD_WIDTH, &items, chosen, p) {
                            setup.version = list[i].clone();
                        }
                    }
                    Some(_) => {
                        super::text_field(ui, &mut setup.version, "newest (couldn't load the list)", FIELD_WIDTH);
                    }
                    None => {
                        ui.add(egui::Spinner::new());
                        ui.label(RichText::new("Loading releases…").color(p.muted));
                    }
                }
                if go {
                    let version = setup.version.clone();
                    setup.install.start(&ctx, async move {
                        tokio::task::spawn_blocking(move || istioctl::install_and_activate(&version)).await?
                    });
                }
                false
            },
        );
    });
    for value in [&setup.install.value, &setup.activate.value] {
        match value {
            Some(Ok(done)) => {
                let verb = if done.downloaded { "Installed" } else { "Switched to" };
                ui.label(
                    RichText::new(format!("{verb} istioctl {}. It is the active version.", done.version))
                        .color(p.ok)
                        .size(12.0),
                );
                if !done.shells.is_empty() {
                    let files: Vec<String> = done.shells.iter().map(|f| f.display().to_string()).collect();
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!(
                                "{} now starts with {} on PATH, so new terminals use the active version. Open a new terminal to pick it up.",
                                files.join(", "),
                                istioctl::shim_dir().display()
                            ))
                            .color(p.muted)
                            .size(12.0),
                        )
                        .wrap(),
                    );
                }
            }
            Some(Err(e)) => {
                ui.add(egui::Label::new(RichText::new(e).color(p.error).size(12.0)).wrap());
            }
            None => {}
        }
    }
    match &setup.remove.value {
        Some(Ok(done)) => {
            ui.label(RichText::new(done).color(p.ok).size(12.0));
        }
        Some(Err(e)) => {
            ui.add(egui::Label::new(RichText::new(e).color(p.error).size(12.0)).wrap());
        }
        None => {}
    }
    changed
}

/// The k6 Preferences names, and a way to install one when none is on this machine.
fn load_testing(ui: &mut egui::Ui, app: &mut App, p: &Palette) -> bool {
    let mut changed = false;
    group(ui, p, "", |ui| {
        changed |= setting(
            ui,
            p,
            "K6 binary",
            "Leave empty and Kaleido picks the k6 that load tests run, from its own installs, PATH \
             and the usual folders. Or give a full path.",
            |ui| super::text_field(ui, &mut app.settings.k6_path, "found automatically", FIELD_WIDTH).changed(),
        );
    });
    changed |= k6_install(ui, app, p);
    changed
}

/// The k6 programs Kaleido can see, and a way to install one when none is there.
fn k6_install(ui: &mut egui::Ui, app: &mut App, p: &Palette) -> bool {
    let ctx = ui.ctx().clone();
    let configured = app.settings.k6_path.clone();
    let mut changed = false;
    let setup = &mut app.k6_setup;
    setup.found.poll();
    if setup.install.poll()
        && let Some(Ok((_, path))) = &setup.install.value
    {
        // The installed version is what Kaleido runs too.
        setup.found = super::helm::Loadable::default();
        app.settings.k6_path = path.to_string_lossy().into_owned();
        changed = true;
    }
    setup.releases.poll();
    if setup.releases.idle() {
        setup
            .releases
            .start(&ctx, async { tokio::task::spawn_blocking(k6install::releases).await? });
    }
    if setup.remove.poll() {
        setup.found = super::helm::Loadable::default();
    }
    if setup.found.idle() {
        setup.found.start(&ctx, async { Ok(k6install::scan().await) });
    }
    let installing = setup.install.loading();
    let found_versions: Vec<String> = match &setup.found.value {
        Some(Ok(found)) => found.iter().map(|f| f.version.clone()).collect(),
        _ => Vec::new(),
    };
    let chosen = if configured.trim().is_empty() {
        None
    } else {
        std::fs::canonicalize(configured.trim()).ok()
    };
    group(ui, p, "K6 on this computer", |ui| {
        match &setup.found.value {
            Some(Ok(found)) if !found.is_empty() => {
                for f in found {
                    let active = chosen.is_some() && chosen == std::fs::canonicalize(&f.path).ok();
                    let ours = k6install::is_managed(&f.path);
                    let confirming = setup.confirm.as_ref() == Some(&f.path);
                    let busy = setup.remove.loading();
                    let mut ask = false;
                    let mut cancel = false;
                    let mut choose = false;
                    let mut delete = false;
                    row(
                        ui,
                        p,
                        |ui| {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(format!("k6 {}", f.version)).semibold());
                                if active {
                                    super::tag(ui, "active", p.accent, p);
                                }
                                if ours {
                                    super::tag(ui, "installed by Kaleido", p.muted, p);
                                }
                            });
                            ui.label(RichText::new(f.path.display().to_string()).size(12.0).color(p.muted));
                        },
                        |ui| {
                            if confirming {
                                if ui.add(super::Button::new("Cancel", p)).clicked() {
                                    cancel = true;
                                }
                                if ui.add(super::Button::new("Remove", p).danger()).clicked() {
                                    delete = true;
                                }
                            } else {
                                if ui
                                    .add_enabled(!busy && !active, super::Button::new("Remove", p))
                                    .on_hover_text(if ours {
                                        "Deletes this version from Kaleido's folder"
                                    } else {
                                        "Deletes this program from your computer"
                                    })
                                    .on_disabled_hover_text(
                                        "It is the one load tests run. Make another one active first.",
                                    )
                                    .clicked()
                                {
                                    ask = true;
                                }
                                if !active
                                    && ui
                                        .add_enabled(!busy, super::Button::new("Use", p).primary())
                                        .on_hover_text("Makes this the k6 that load tests run")
                                        .clicked()
                                {
                                    choose = true;
                                }
                            }
                            false
                        },
                    );
                    if ask {
                        setup.confirm = Some(f.path.clone());
                        setup.remove.value = None;
                    }
                    if cancel {
                        setup.confirm = None;
                    }
                    if choose {
                        app.settings.k6_path = f.path.to_string_lossy().into_owned();
                        changed = true;
                    }
                    if delete {
                        let (path, configured) = (f.path.clone(), configured.clone());
                        setup.confirm = None;
                        setup.remove.start(&ctx, async move {
                            tokio::task::spawn_blocking(move || k6install::remove(&path, &configured)).await?
                        });
                    }
                }
            }
            Some(_) => {
                setting(
                    ui,
                    p,
                    "None found",
                    "Neither PATH nor the usual folders have a k6 that runs. Install one below.",
                    |_| false,
                );
            }
            None => {
                row(
                    ui,
                    p,
                    |ui| {
                        lead(ui);
                        ui.label(RichText::new("Looking for k6…").color(p.muted));
                    },
                    |_| false,
                );
            }
        }
        setting(
            ui,
            p,
            "Install k6",
            "Pick a release from github.com/grafana/k6. It is downloaded into Kaleido's own folder, \
             checked against its SHA-256 and becomes the k6 that load tests run.",
            |ui| {
                // Right to left: the button comes first, then the version beside it.
                let go = ui
                    .add_enabled(!installing, super::Button::new("Install", p).primary())
                    .clicked();
                if installing {
                    ui.add(egui::Spinner::new());
                }
                match &setup.releases.value {
                    Some(Ok(list)) if !list.is_empty() => {
                        if !list.contains(&setup.version) {
                            setup.version = list[0].clone();
                        }
                        let have: Vec<&str> = found_versions.iter().map(String::as_str).collect();
                        let items: Vec<(String, String)> = list
                            .iter()
                            .enumerate()
                            .map(|(i, v)| {
                                let mut notes = Vec::new();
                                if i == 0 {
                                    notes.push("latest");
                                }
                                if have.contains(&v.as_str()) {
                                    notes.push("installed");
                                }
                                (v.clone(), notes.join(", "))
                            })
                            .collect();
                        let chosen = list.iter().position(|v| *v == setup.version);
                        let shown = setup.version.clone();
                        if let Some(i) = super::select_menu(ui, &shown, FIELD_WIDTH, &items, chosen, p) {
                            setup.version = list[i].clone();
                        }
                    }
                    Some(_) => {
                        super::text_field(ui, &mut setup.version, "newest (couldn't load the list)", FIELD_WIDTH);
                    }
                    None => {
                        ui.add(egui::Spinner::new());
                        ui.label(RichText::new("Loading releases…").color(p.muted));
                    }
                }
                if go {
                    let version = setup.version.clone();
                    setup.install.start(&ctx, async move {
                        tokio::task::spawn_blocking(move || k6install::install(&version)).await?
                    });
                }
                false
            },
        );
    });
    match &setup.install.value {
        Some(Ok((version, path))) => {
            ui.label(
                RichText::new(format!(
                    "Installed k6 {version}. Load tests run it from {}.",
                    path.display()
                ))
                .color(p.ok)
                .size(12.0),
            );
        }
        Some(Err(e)) => {
            ui.add(egui::Label::new(RichText::new(e).color(p.error).size(12.0)).wrap());
        }
        None => {}
    }
    match &setup.remove.value {
        Some(Ok(done)) => {
            ui.label(RichText::new(done).color(p.ok).size(12.0));
        }
        Some(Err(e)) => {
            ui.add(egui::Label::new(RichText::new(e).color(p.error).size(12.0)).wrap());
        }
        None => {}
    }
    changed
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
                super::text_field(ui, &mut app.settings.observe_image, &hint, FIELD_WIDTH).changed()
            },
        );
    });
    changed
}

fn ai_settings(ui: &mut egui::Ui, app: &mut App, p: &Palette) -> bool {
    let mut changed = false;
    let default = app.settings.default_ai_connection().map(|connection| connection.id);
    group(ui, p, "Connections", |ui| {
        for connection in app.settings.ai_connections() {
            let status = if default == Some(connection.id) {
                "Default"
            } else if connection.has_key {
                "Failover"
            } else {
                "API key required"
            };
            let open = row(
                ui,
                p,
                |ui| {
                    const ICON: f32 = 22.0;
                    let top = ui.cursor().left_top();
                    ui.horizontal(|ui| {
                        ui.add_space(ICON + space::M);
                        ui.vertical(|ui| {
                            ui.label(RichText::new(&connection.name).semibold());
                            ui.label(
                                RichText::new(format!("{} · {status}", connection.provider.name()))
                                    .size(12.0)
                                    .color(p.muted),
                            );
                        });
                    });
                    // The icon is centred on the finished text block, not on the first line.
                    let height = ui.min_rect().bottom() - top.y;
                    let slot = egui::Rect::from_min_size(
                        egui::pos2(top.x, top.y + (height - ICON) / 2.0),
                        egui::vec2(ICON, ICON),
                    );
                    ui.scope_builder(
                        egui::UiBuilder::new()
                            .max_rect(slot)
                            .layout(Layout::centered_and_justified(egui::Direction::LeftToRight)),
                        |ui| super::glyph::provider(ui, connection.provider, ICON, p.text),
                    );
                },
                |ui| ui.add(super::Button::new("Edit", p)).clicked(),
            );
            if open {
                app.ai_setup = AiSetupState {
                    editor: Some(connection.clone()),
                    ..Default::default()
                };
            }
        }
        setting(
            ui,
            p,
            "Add a connection",
            "Requests try the default connection first, then the other connections with saved keys in list order.",
            |ui| {
                if ui.add(super::Button::new("Add connection", p)).clicked() {
                    app.ai_setup = AiSetupState {
                        editor: Some(crate::ai::Connection::new(crate::ai::Provider::default())),
                        ..Default::default()
                    };
                    return true;
                }
                false
            },
        );
    });
    group(ui, p, "AI Chat", |ui| {
        let mut family = app.settings.ai_chat_font_family.clone().unwrap_or_default();
        let edit = font_setting(
            ui,
            p,
            "Font family",
            "For chat messages and the composer; blank uses the interface font",
            &mut family,
            theme::DEFAULT_UI_FONT,
        );
        if edit.changed {
            app.settings.ai_chat_font_family = (!family.trim().is_empty()).then_some(family);
        }
        if edit.committed {
            theme::install_selected_fonts(ui.ctx(), &app.settings);
        }
        changed |= edit.changed;
        changed |= setting(
            ui,
            p,
            "Let the AI assistant read Secret values",
            "Off: Secret data is redacted before it reaches the AI provider",
            |ui| {
                super::checkbox(ui, &mut app.settings.ai_reveal_secrets, "", p)
                    .accessible_name("Let the AI assistant read Secret values")
                    .changed()
            },
        );
        changed |= setting(
            ui,
            p,
            "Streaming",
            "Stream assistant responses as they are generated",
            |ui| {
                super::checkbox(ui, &mut app.settings.ai_streaming, "", p)
                    .accessible_name("Streaming")
                    .changed()
            },
        );
        changed |= setting(
            ui,
            p,
            "Context window",
            "Tokens the chat may use before auto-compaction summarizes the transcript",
            |ui| {
                super::number_field(
                    ui,
                    &mut app.settings.ai_context_window,
                    1_000..=u32::MAX,
                    100.0,
                    FIELD_WIDTH,
                    p,
                )
                .accessible_name("Context window")
                .changed()
            },
        );
        changed |= setting(ui, p, "Permission mode", app.settings.chat_mode.hint(), |ui| {
            let mut changed = false;
            let label = app.settings.chat_mode.label();
            ui.push_id("ai-chat-mode", |ui| {
                super::select(ui, label, FIELD_WIDTH, p, |ui| {
                    use crate::settings::ChatMode;
                    for mode in [ChatMode::Plan, ChatMode::Build, ChatMode::Yolo] {
                        if ui
                            .selectable_label(app.settings.chat_mode == mode, mode.label())
                            .clicked()
                        {
                            app.settings.chat_mode = mode;
                            changed = true;
                            ui.close();
                        }
                    }
                });
            });
            changed
        });
    });
    group(ui, p, "Always allowed tools", |ui| {
        let mut removed = None;
        for (index, name) in app.settings.ai_allow_always.iter().enumerate() {
            let clicked = row(
                ui,
                p,
                |ui| {
                    lead(ui);
                    ui.label(RichText::new(name).monospace());
                },
                |ui| ui.add(super::Button::new("Remove", p)).clicked(),
            );
            if clicked {
                removed = Some(index);
            }
        }
        if app.settings.ai_allow_always.is_empty() {
            row(
                ui,
                p,
                |ui| {
                    lead(ui);
                    ui.label(RichText::new("No tools are always allowed. Approve one on a chat card and choose \"Always allow\" to add it here.").color(p.muted));
                },
                |_| false,
            );
        }
        if let Some(index) = removed {
            let name = app.settings.ai_allow_always.remove(index);
            changed = true;
            app.toast(format!("\"{name}\" will ask for approval again"), false);
        }
    });
    if let Some(mut editor) = app.ai_setup.editor.take() {
        let ctx = ui.ctx().clone();
        let title = if app
            .settings
            .ai_connections()
            .iter()
            .any(|connection| connection.id == editor.id)
        {
            "Edit AI connection"
        } else {
            "Add AI connection"
        };
        let modal = egui::Modal::new(egui::Id::unique(("ai-connection-editor", editor.id)))
            .frame(super::dialog_frame(p))
            .backdrop_color(egui::Color32::from_black_alpha(150))
            .show(&ctx, |ui| {
                let screen = ctx.content_rect();
                ui.set_width((screen.width() - 80.0).min(super::width::DIALOG_WIDE));
                ui.label(RichText::new(title).size(17.0).semibold().color(p.text));
                ui.add_space(space::M);
                changed |= ai_connection_editor(ui, app, p, &mut editor);
            });
        if modal.should_close() {
            app.ai_setup = AiSetupState::default();
        }
    }
    changed
}

fn load_ai_models(
    ctx: &egui::Context,
    setup: &mut AiSetupState,
    connection: &crate::ai::Connection,
    key: Option<String>,
) {
    let connection = connection.clone();
    setup.models_error = None;
    setup.models_task = Some(crate::task::Task::spawn(ctx, async move {
        let key = match key {
            Some(key) => key,
            None => connection.read_key()?,
        };
        crate::ai::fetch_models(connection.provider, connection.endpoint, key).await
    }));
}

fn searchable_select(
    ui: &mut egui::Ui,
    selected: &mut String,
    options: &[String],
    filter: &mut String,
    search_hint: &str,
    p: &Palette,
) -> bool {
    let shown = if selected.is_empty() {
        "Select a model"
    } else {
        selected.as_str()
    };
    let response = ui
        .add_enabled_ui(!options.is_empty(), |ui| {
            super::select_field(ui, shown, FIELD_WIDTH, false, p)
        })
        .inner;
    let mut picked = false;
    let popup = egui::Popup::menu(&response)
        .width(FIELD_WIDTH)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show(|ui| {
            let margin = ui.spacing().menu_margin;
            let width = FIELD_WIDTH - f32::from(margin.left) - f32::from(margin.right);
            ui.set_width(width);
            let search = super::search_field(ui, filter, search_hint, width, p);
            if response.clicked() {
                search.request_focus();
            }
            let needle = filter.trim().to_lowercase();
            egui::ScrollArea::vertical().max_height(240.0).show(ui, |ui| {
                let mut matches = options
                    .iter()
                    .filter(|option| option.to_lowercase().contains(&needle))
                    .peekable();
                if matches.peek().is_none() {
                    ui.label(RichText::new("No matches").color(p.muted));
                }
                for option in matches {
                    if ui
                        .add(egui::Button::selectable(selected == option, option.as_str()).truncate())
                        .on_hover_text(option)
                        .clicked()
                    {
                        selected.clone_from(option);
                        picked = true;
                        ui.close();
                    }
                }
            });
        });
    if popup.is_none() {
        filter.clear();
    }
    picked
}

fn ai_connection_editor(ui: &mut egui::Ui, app: &mut App, p: &Palette, editor: &mut crate::ai::Connection) -> bool {
    use crate::ai::Provider;

    let saved = app
        .settings
        .ai_connections()
        .iter()
        .find(|connection| connection.id == editor.id)
        .cloned();
    let is_new = saved.is_none();
    let mut changed = false;
    if let Some(result) = crate::task::poll(&mut app.ai_setup.models_task) {
        match result {
            Ok(models) => {
                editor.models = models.clone();
                if let Some(connection) = app
                    .settings
                    .ai_connections
                    .iter_mut()
                    .flatten()
                    .find(|connection| connection.id == editor.id)
                {
                    connection.models = models;
                    changed = true;
                }
            }
            Err(error) => app.ai_setup.models_error = Some(format!("Couldn't load models: {error:#}")),
        }
    }
    if let Some(result) = crate::task::poll(&mut app.ai_setup.test) {
        app.ai_setup.test_outcome = Some(result.map_err(|error| format!("{error:#}")));
    }
    let loading_models = app.ai_setup.models_task.is_some();
    let busy = loading_models || app.ai_setup.test.is_some();
    let mut remove = false;
    let body_height = (ui.ctx().content_rect().height() - 215.0).min(540.0);
    egui::ScrollArea::vertical().max_height(body_height).show(ui, |ui| {
        ui.add_enabled_ui(!busy, |ui| {
            group(
                ui,
                p,
                if is_new {
                    "1. Connection details"
                } else {
                    "Connection details"
                },
                |ui| {
                    setting(ui, p, "Name", "A label for this connection", |ui| {
                        super::text_field(ui, &mut editor.name, "Connection name", FIELD_WIDTH)
                            .accessible_name("Connection name")
                            .changed()
                    });
                    setting(ui, p, "Provider", "Who hosts your AI API", |ui| {
                        let mut provider = editor.provider;
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.push_id("ai-provider", |ui| {
                                super::select(ui, provider.name(), FIELD_WIDTH, p, |ui| {
                                    // Rows drawn by hand like the other select menus (`menu_row`):
                                    // a full-width hover/selection fill behind a brand mark and the
                                    // name, with the check alone marking the current choice — egui's
                                    // `selectable_label` would leave a small pill around the text only.
                                    let mut provider_row = |ui: &mut egui::Ui, option: Provider| {
                                        let (rect, response) = ui.allocate_exact_size(
                                            egui::vec2(ui.available_width(), size::MENU_ROW),
                                            egui::Sense::click(),
                                        );
                                        if provider == option {
                                            ui.painter().rect_filled(rect, radius::M, p.tint(p.text, p.card, 0.09));
                                        } else if response.hovered() {
                                            ui.painter().rect_filled(rect, radius::M, p.tint(p.text, p.card, 0.05));
                                        }
                                        let mid = rect.center().y;
                                        let icon = 16.0;
                                        let icon_rect = egui::Rect::from_center_size(
                                            egui::pos2(rect.left() + space::M + icon / 2.0, mid),
                                            egui::Vec2::splat(icon),
                                        );
                                        // The brand mark is a texture, so it needs a Ui of its own at the
                                        // row's left edge; the rest of the row is laid out from the painter.
                                        ui.scope_builder(egui::UiBuilder::new().max_rect(icon_rect), |ui| {
                                            super::glyph::provider(ui, option, icon, p.text);
                                        });
                                        // The icon's nested Ui occupies the same row; restore the outer
                                        // cursor to the end of it so rows stack one after another.
                                        ui.advance_cursor_after_rect(rect);
                                        let painter = ui.painter();
                                        let mut right = rect.right() - space::S;
                                        if provider == option {
                                            super::Icon::Check.paint(
                                                painter,
                                                egui::pos2(right - 6.5, mid),
                                                13.0,
                                                p.muted,
                                            );
                                            right -= 13.0 + space::S;
                                        }
                                        let left = icon_rect.right() + space::S;
                                        let mut job = egui::text::LayoutJob::simple_singleline(
                                            option.name().to_owned(),
                                            egui::FontId::proportional(13.0),
                                            p.text,
                                        );
                                        job.wrap = egui::text::TextWrapping::truncate_at_width((right - left).max(0.0));
                                        let galley = painter.layout_job(job);
                                        painter.galley(egui::pos2(left, mid - galley.size().y / 2.0), galley, p.text);
                                        response.widget_info(|| {
                                            egui::WidgetInfo::selected(
                                                egui::Role::Button,
                                                true,
                                                provider == option,
                                                option.name(),
                                            )
                                        });
                                        let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
                                        if response.clicked() {
                                            provider = option;
                                            ui.close();
                                        }
                                    };
                                    ui.spacing_mut().item_spacing.y = 2.0;
                                    // The full list is some 20 rows tall; cap the menu and scroll it,
                                    // like `select_menu`, so it opens beside the field instead of being
                                    // clamped over the whole dialog when it can't fit on screen.
                                    egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                                        ui.label(RichText::new("Custom endpoints").small().semibold().color(p.muted));
                                        for option in Provider::CUSTOM_ENDPOINTS {
                                            provider_row(ui, option);
                                        }
                                        ui.separator();
                                        ui.label(RichText::new("Hosted providers").small().semibold().color(p.muted));
                                        for option in Provider::ALL {
                                            if !Provider::CUSTOM_ENDPOINTS.contains(&option) {
                                                provider_row(ui, option);
                                            }
                                        }
                                    });
                                });
                            });
                            super::glyph::provider(ui, provider, 18.0, p.text);
                        });
                        if provider != editor.provider {
                            if editor.name == editor.provider.name() {
                                editor.name = provider.name().into();
                            }
                            editor.provider = provider;
                            editor.endpoint = provider.endpoint().into();
                            editor.model.clear();
                            editor.models.clear();
                            if is_new {
                                app.ai_setup.key.clear();
                                app.ai_setup.show_key = false;
                            }
                            app.ai_setup.models_error = None;
                            app.ai_setup.test_outcome = None;
                            return true;
                        }
                        false
                    });
                    setting(ui, p, "API base URL", editor.provider.endpoint_hint(), |ui| {
                        if super::text_field(ui, &mut editor.endpoint, editor.provider.endpoint(), FIELD_WIDTH)
                            .accessible_name("API base URL")
                            .changed()
                        {
                            editor.models.clear();
                            if is_new {
                                editor.model.clear();
                            }
                            app.ai_setup.models_error = None;
                            app.ai_setup.test_outcome = None;
                            return true;
                        }
                        false
                    });
                },
            );
        });
        let saved_endpoint = saved
            .as_ref()
            .is_some_and(|connection| connection.endpoint == editor.endpoint);
        ui.add_enabled_ui(!app.settings.read_only, |ui| {
            group(ui, p, "API key", |ui| {
                setting(
                    ui,
                    p,
                    "API key",
                    if editor.has_key {
                        "Saved in the OS credential store"
                    } else if is_new {
                        "Used to test the connection before saving"
                    } else {
                        "Save a key to configure models and test this connection"
                    },
                    |ui| {
                        let key_changed = ui
                            .add_enabled(
                                !busy,
                                super::text_edit(&mut app.ai_setup.key, "Enter an API key", FIELD_WIDTH)
                                    .password(!app.ai_setup.show_key),
                            )
                            .accessible_name("API key")
                            .changed();
                        if is_new && key_changed {
                            editor.models.clear();
                            editor.model.clear();
                            app.ai_setup.models_error = None;
                        }
                        if ui
                            .add(super::Button::new(
                                if app.ai_setup.show_key { "Hide" } else { "Show" },
                                p,
                            ))
                            .clicked()
                        {
                            app.ai_setup.show_key = !app.ai_setup.show_key;
                        }
                        false
                    },
                );
                if is_new {
                    setting(
                        ui,
                        p,
                        "Test connection",
                        if loading_models {
                            "Checking the endpoint and loading models…"
                        } else if !editor.models.is_empty() {
                            "Connection verified"
                        } else {
                            "Verify the endpoint and API key to load models"
                        },
                        |ui| {
                            if loading_models {
                                ui.spinner();
                                return false;
                            }
                            let can_test = !editor.endpoint.trim().is_empty() && !app.ai_setup.key.trim().is_empty();
                            if ui.add_enabled(can_test, super::Button::new("Test", p)).clicked() {
                                editor.models.clear();
                                editor.model.clear();
                                let key = app.ai_setup.key.trim().to_owned();
                                load_ai_models(ui.ctx(), &mut app.ai_setup, editor, Some(key));
                                return true;
                            }
                            false
                        },
                    );
                } else {
                    setting(ui, p, "Key actions", "Each connection has its own API key", |ui| {
                        let mut key_changed = false;
                        if !busy
                            && saved_endpoint
                            && !app.ai_setup.key.trim().is_empty()
                            && ui.add(super::Button::new("Save key", p)).clicked()
                        {
                            match editor.save_key(&app.ai_setup.key) {
                                Ok(()) => {
                                    editor.has_key = true;
                                    let key = app.ai_setup.key.trim().to_owned();
                                    load_ai_models(ui.ctx(), &mut app.ai_setup, editor, Some(key));
                                    key_changed = true;
                                }
                                Err(error) => app.toast(format!("Couldn't save API key: {error:#}"), true),
                            }
                        }
                        if !busy && editor.has_key && ui.add(super::Button::new("Remove key", p)).clicked() {
                            match editor.delete_key() {
                                Ok(()) => {
                                    editor.has_key = false;
                                    app.ai_setup.models_error = None;
                                    key_changed = true;
                                }
                                Err(error) => app.toast(format!("Couldn't remove API key: {error:#}"), true),
                            }
                        }
                        if key_changed {
                            if let Some(connection) = app
                                .settings
                                .ai_connections
                                .iter_mut()
                                .flatten()
                                .find(|connection| connection.id == editor.id)
                            {
                                connection.has_key = editor.has_key;
                            }
                            app.ai_setup.key.clear();
                            app.ai_setup.show_key = false;
                            app.ai_setup.test_outcome = None;
                            changed = true;
                        }
                        if !saved_endpoint && !app.ai_setup.key.trim().is_empty() {
                            ui.label("Save the API base URL first");
                        }
                        key_changed
                    });
                }
            });
        });
        if let Some(error) = &app.ai_setup.models_error {
            ui.label(RichText::new(error).color(p.error).size(12.0));
            ui.add_space(space::S);
        }
        if (is_new && !editor.models.is_empty()) || editor.has_key {
            group(ui, p, if is_new { "2. Models" } else { "Models" }, |ui| {
                setting(
                    ui,
                    p,
                    "Default model",
                    if loading_models {
                        "Loading models…"
                    } else if editor.models.is_empty() {
                        "Reload models to see the provider catalog"
                    } else {
                        "Choose from the provider catalog"
                    },
                    |ui| {
                        let picked = ui
                            .add_enabled_ui(!busy, |ui| {
                                searchable_select(
                                    ui,
                                    &mut editor.model,
                                    &editor.models,
                                    &mut app.ai_setup.model_filter,
                                    "Search models…",
                                    p,
                                )
                            })
                            .inner;
                        if picked {
                            app.ai_setup.test_outcome = None;
                        }
                        picked
                    },
                );
                if !is_new {
                    setting(ui, p, "Chat model", "Optional override for AI Chat", |ui| {
                        let model = editor.chat_model.get_or_insert_with(String::new);
                        let changed = super::text_field(ui, model, "Use the model above", FIELD_WIDTH)
                            .accessible_name("Chat model")
                            .changed();
                        if model.trim().is_empty() {
                            editor.chat_model = None;
                        }
                        changed
                    });
                }
            });
        }
        if !is_new {
            group(ui, p, "Connection actions", |ui| {
                if editor.has_key {
                    setting(
                        ui,
                        p,
                        "Test connection",
                        "Check the selected model or reload the provider catalog",
                        |ui| {
                            let mut acted = false;
                            if busy {
                                ui.spinner();
                            } else if saved_endpoint {
                                ui.horizontal(|ui| {
                                    let ctx = ui.ctx().clone();
                                    if ui.add(super::Button::new("Test connection", p)).clicked() {
                                        let connection = editor.clone();
                                        app.ai_setup.test_outcome = None;
                                        app.ai_setup.test = Some(crate::task::Task::spawn(&ctx, async move {
                                            let key = connection.read_key()?;
                                            crate::ai::check_model(
                                                connection.provider,
                                                connection.endpoint,
                                                connection.model,
                                                key,
                                            )
                                            .await
                                        }));
                                        acted = true;
                                    }
                                    if ui.add(super::Button::new("Reload models", p)).clicked() {
                                        load_ai_models(&ctx, &mut app.ai_setup, editor, None);
                                        acted = true;
                                    }
                                });
                            } else {
                                ui.label("Save the API base URL to continue");
                            }
                            if let Some(outcome) = &app.ai_setup.test_outcome {
                                match outcome {
                                    Ok(()) => {
                                        ui.label(RichText::new("Connected").color(p.ok));
                                    }
                                    Err(error) => {
                                        ui.add(egui::Label::new(RichText::new(error).color(p.error)).truncate())
                                            .on_hover_text(error);
                                    }
                                }
                            }
                            acted
                        },
                    );
                }
                row(
                    ui,
                    p,
                    |_| {},
                    |ui| {
                        if editor.has_key
                            && app.settings.ai_default_connection != Some(editor.id)
                            && ui.add(super::Button::new("Make default", p)).clicked()
                        {
                            app.settings.ai_default_connection = Some(editor.id);
                            changed = true;
                        }
                        if !busy
                            && !app.settings.read_only
                            && ui.add(super::Button::new("Remove connection", p)).clicked()
                        {
                            if editor.has_key
                                && let Err(error) = editor.delete_key()
                            {
                                tracing::warn!("removing the API key for a deleted connection: {error:#}");
                                app.toast(
                                    "Connection removed. The OS credential store could not delete its API key.",
                                    true,
                                );
                            }
                            remove = true;
                        }
                        remove
                    },
                );
            });
        }
    });
    ui.add_space(space::S);
    if let Some(error) = &app.ai_setup.form_error {
        ui.label(RichText::new(error).color(p.error));
        ui.add_space(space::S);
    }
    let mut close = false;
    let mut save = false;
    let can_create = !app.settings.read_only
        && !editor.name.trim().is_empty()
        && !app.ai_setup.key.trim().is_empty()
        && editor.models.contains(&editor.model);
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        save = ui
            .add_enabled(
                !busy && (!is_new || can_create),
                super::Button::new(if is_new { "Create connection" } else { "Save changes" }, p).primary(),
            )
            .clicked();
        close = ui
            .add(super::Button::new(if is_new { "Cancel" } else { "Close" }, p))
            .clicked();
    });
    if save {
        let result = (|| {
            anyhow::ensure!(!editor.name.trim().is_empty(), "Enter a connection name.");
            anyhow::ensure!(!editor.endpoint.trim().is_empty(), "Enter an API base URL.");
            anyhow::ensure!(!editor.model.trim().is_empty(), "Enter a model ID.");
            if is_new {
                editor.save_key(&app.ai_setup.key)?;
                editor.has_key = true;
            }
            Ok::<_, anyhow::Error>(())
        })();
        match result {
            Ok(()) => {
                editor.name = editor.name.trim().into();
                editor.endpoint = editor.endpoint.trim().into();
                editor.model = editor.model.trim().into();
                editor.chat_model = editor.chat_model.take().map(|model| model.trim().to_owned());
                let connections = app.settings.ai_connections.get_or_insert_with(Vec::new);
                if let Some(connection) = connections.iter_mut().find(|connection| connection.id == editor.id) {
                    *connection = editor.clone();
                } else {
                    if connections.is_empty() {
                        app.settings.ai_default_connection = Some(editor.id);
                    }
                    connections.push(editor.clone());
                }
                app.toast("AI connection saved", false);
                changed = true;
                close = true;
            }
            Err(error) => app.ai_setup.form_error = Some(format!("{error:#}")),
        }
    }
    if remove {
        app.settings
            .ai_connections
            .iter_mut()
            .for_each(|connections| connections.retain(|connection| connection.id != editor.id));
        if app.settings.ai_default_connection == Some(editor.id) {
            app.settings.ai_default_connection = app.settings.default_ai_connection().map(|connection| connection.id);
        }
        changed = true;
    }
    if close || remove {
        app.ai_setup = AiSetupState::default();
    } else {
        app.ai_setup.editor = Some(editor.clone());
    }
    if changed || close {
        ui.ctx().request_repaint();
    }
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
                |ui| ui.add(super::Button::new("Remove", p)).clicked(),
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
                if super::tool_button(ui, "Add kubeconfig", p).clicked() {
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum McpTab {
    Access,
    Permissions,
    Capabilities,
    Activity,
}

fn mcp(ui: &mut egui::Ui, app: &mut App, p: &Palette, actions: &mut Vec<Action>) {
    if let Some(result) = crate::task::poll(&mut app.mcp_install) {
        match result {
            Ok(message) => actions.push(Action::Toast(message, false)),
            Err(error) => actions.push(Action::Toast(format!("Installation failed: {error:#}"), true)),
        }
    }
    let mut policy = if app.settings.read_only {
        crate::mcp::policy::Policy::default()
    } else {
        match crate::mcp::policy::Policy::load() {
            Ok(policy) => policy,
            Err(err) => {
                ui.colored_label(p.error, format!("Cannot read MCP policy: {err:#}"));
                return;
            }
        }
    };
    let id = egui::Id::unique("prefs-mcp-tab");
    let mut tab = ui.ctx().data_mut(|data| data.get_temp(id)).unwrap_or(McpTab::Access);
    ui.horizontal_wrapped(|ui| {
        for (item, label) in [
            (McpTab::Access, "Access methods"),
            (McpTab::Permissions, "Permissions"),
            (McpTab::Capabilities, "Capabilities"),
            (McpTab::Activity, "Activity"),
        ] {
            if super::tab(ui, label, tab == item, p).clicked() {
                tab = item;
            }
        }
    });
    ui.ctx().data_mut(|data| data.insert_temp(id, tab));
    ui.add_space(space::XL);

    let changed = match tab {
        McpTab::Access => {
            mcp_access(ui, app, p, actions);
            false
        }
        McpTab::Permissions => mcp_permissions(ui, app, p, &mut policy, actions),
        McpTab::Capabilities => mcp_capabilities(ui, p, &mut policy),
        McpTab::Activity => {
            mcp_activity(ui, p);
            false
        }
    };
    if changed
        && !app.settings.read_only
        && let Err(err) = policy.save()
    {
        ui.colored_label(p.error, format!("Could not save MCP policy: {err:#}"));
    }
}

fn mcp_access(ui: &mut egui::Ui, app: &mut App, p: &Palette, actions: &mut Vec<Action>) {
    let binary = crate::update::appimage()
        .or_else(crate::update::own_exe)
        .map(|path| path.to_string_lossy().into_owned());
    group(ui, p, "Local server", |ui| {
        fact(
            ui,
            p,
            "Version",
            "The server is included with Kaleido",
            env!("CARGO_PKG_VERSION"),
        );
        if let Some(binary) = &binary {
            setting(ui, p, "Executable", binary, |ui| {
                if super::tool_button(ui, "Copy path", p).clicked() {
                    super::copy(ui.ctx(), binary.clone(), "path");
                }
                false
            });
        }
        setting(
            ui,
            p,
            "Transport",
            "Clients start the server automatically using stdio.",
            |ui| {
                ui.label(RichText::new("Standard input / output").color(p.muted));
                false
            },
        );
    });
    if let Some(binary) = binary {
        group(ui, p, "Client configuration", |ui| {
            use crate::mcp::install::Client;
            let id = ui.scope_id().with("mcp-client-config-tab");
            let mut search = ui.data_mut(|data| data.get_temp::<String>(id)).unwrap_or_default();
            super::search_field(ui, &mut search, "Search clients", ui.available_width(), p);
            let needle = search.trim().to_lowercase();
            ui.data_mut(|data| data.insert_temp(id, search));
            let clients: Vec<_> = Client::ALL
                .iter()
                .copied()
                .filter(|c| c.name().to_lowercase().contains(&needle))
                .collect();
            let Some(&first) = clients.first() else {
                ui.label(RichText::new("No matching clients").color(p.muted));
                return;
            };
            let mut selected = ui
                .data_mut(|data| data.get_temp::<Client>(id))
                .or_else(|| {
                    app.settings
                        .default_ai_connection()
                        .and_then(|connection| provider_client(connection.provider))
                })
                .filter(|c| clients.contains(c))
                .unwrap_or(first);
            let tabs_width = ui.available_width();
            ui.add_space(-space::XS);
            ui.allocate_ui_with_layout(
                egui::vec2(tabs_width, CLIENT_TAB_BAR_HEIGHT),
                Layout::left_to_right(Align::Min),
                |ui| {
                    ui.spacing_mut().scroll.floating = false;
                    egui::ScrollArea::horizontal()
                        .id_salt("mcp-client-tabs-scroll")
                        .max_height(CLIENT_TAB_BAR_HEIGHT)
                        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 0.0;
                                ui.horizontal(|ui| {
                                    for client in clients {
                                        if client_config_tab(ui, client, selected == client, p).clicked() {
                                            selected = client;
                                        }
                                    }
                                });
                                ui.add_space(CLIENT_TAB_SCROLLBAR_GAP);
                            });
                        });
                },
            );
            ui.ctx().data_mut(|data| data.insert_temp(id, selected));
            ui.add_space(space::XS * 2.0);
            let code_width = ui.available_width();
            let config = selected.configuration(&binary);
            egui::Frame::new()
                .fill(p.panel)
                .stroke(egui::Stroke::new(1.0, p.border))
                .corner_radius(radius::M)
                .inner_margin(margin(space::M))
                .show(ui, |ui| {
                    ui.set_width((code_width - space::M * 2.0).max(0.0));
                    let top = ui.cursor().top();
                    ui.add(egui::Label::new(RichText::new(&config).monospace().color(p.text)).wrap());
                    // The actions share the configuration's first line, pinned to the top right.
                    let actions_rect = egui::Rect::from_min_max(
                        egui::pos2(ui.max_rect().right() - 180.0, top),
                        egui::pos2(ui.max_rect().right(), top + 22.0),
                    );
                    let mut row = ui.new_child(
                        egui::UiBuilder::new()
                            .max_rect(actions_rect)
                            .layout(Layout::right_to_left(Align::Center)),
                    );
                    let copy = super::icon_button(&mut row, super::Icon::Copy, "Copy configuration", p);
                    copy.widget_info(|| {
                        egui::WidgetInfo::labeled(
                            egui::Role::Button,
                            true,
                            format!("Copy {} configuration", selected.name()),
                        )
                    });
                    if copy.clicked() {
                        row.ctx().copy_text(config.clone());
                        actions.push(Action::Toast(
                            format!("Copied {} configuration", selected.name()),
                            false,
                        ));
                    }
                    if selected.can_install() {
                        let client = selected;
                        let busy = app.mcp_install.is_some();
                        let install = row.add_enabled(
                            !busy && !app.settings.read_only,
                            super::Button::new(if busy { "Installing" } else { "Install" }, p),
                        );
                        install.widget_info(|| {
                            egui::WidgetInfo::labeled(egui::Role::Button, true, format!("Install {}", client.name()))
                        });
                        if install.clicked() {
                            let ctx = row.ctx().clone();
                            app.mcp_install = Some(crate::task::Task::spawn(
                                &ctx,
                                crate::mcp::install::install(client, binary.clone()),
                            ));
                        }
                    }
                });
        });
    }
    group(ui, p, "HTTP access", |ui| {
        setting(
            ui,
            p,
            "Local HTTP server",
            "Start with kaleido mcp --http. It listens only on this computer.",
            |_| false,
        );
        let details = std::fs::read(Settings::dir().join("mcp-http.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok());
        if let Some(details) = details
            && let (Some(url), Some(token)) = (details["url"].as_str(), details["token"].as_str())
        {
            setting(ui, p, "Last reported URL", url, |ui| {
                if super::tool_button(ui, "Copy URL", p).clicked() {
                    super::copy(ui.ctx(), url, "URL");
                }
                false
            });
            setting(ui, p, "Bearer token", "Keep this token private.", |ui| {
                if super::tool_button(ui, "Copy token", p).clicked() {
                    super::copy(ui.ctx(), token, "token");
                }
                false
            });
        }
    });
}

/// Height of each client tab in the configuration picker.
const CLIENT_TAB_HEIGHT: f32 = 40.0;
/// Gap between the bottom of a client tab and the horizontal scrollbar under the row.
const CLIENT_TAB_SCROLLBAR_GAP: f32 = 6.0;
/// Tab row height: the tabs, the gap, and room for the scrollbar itself.
const CLIENT_TAB_BAR_HEIGHT: f32 = CLIENT_TAB_HEIGHT + CLIENT_TAB_SCROLLBAR_GAP + 12.0;

fn client_config_tab(
    ui: &mut egui::Ui,
    client: crate::mcp::install::Client,
    selected: bool,
    p: &Palette,
) -> egui::Response {
    let label = client.name();
    let color = if selected { p.text } else { p.muted };
    let font = egui::FontId::new(
        super::text::M,
        if selected {
            crate::theme::medium()
        } else {
            egui::FontFamily::Proportional
        },
    );
    let galley = ui.painter().layout_no_wrap(label.to_owned(), font, color);
    let size = egui::vec2(galley.size().x + 49.0, CLIENT_TAB_HEIGHT);
    // The whole item is one click target; the glyph and label are only painted into it.
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    if selected || response.hovered() {
        ui.painter()
            .rect_filled(rect, radius::S, if response.hovered() { p.hover() } else { p.panel });
    }
    let glyph_rect = egui::Rect::from_min_size(
        egui::pos2(rect.left() + 10.0, rect.center().y - 11.0),
        egui::vec2(16.0, 22.0),
    );
    // `new_child` paints into the item without moving the row's cursor, so tabs stay in line.
    // `glyph::provider` nudges the Anthropic mark down for other compact rows; undo that here
    // so it sits level with the label.
    let glyph_offset = if matches!(
        client,
        crate::mcp::install::Client::Claude | crate::mcp::install::Client::ClaudeDesktop
    ) {
        -4.0
    } else {
        0.0
    };
    let mut glyph = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(glyph_rect.translate(egui::vec2(0.0, glyph_offset)))
            .layout(Layout::left_to_right(Align::Center)),
    );
    super::glyph::client(&mut glyph, client, 16.0, color);
    let text_pos = egui::pos2(glyph_rect.right() + space::XS, rect.center().y - galley.size().y / 2.0);
    ui.painter().galley(text_pos, galley, color);
    if selected {
        ui.painter().hline(
            rect.x_range().shrink(7.0),
            rect.top() + 1.0,
            egui::Stroke::new(2.0, p.accent),
        );
    }
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, selected, label));
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Choose an initial client for a configured AI connection.
fn provider_client(provider: crate::ai::Provider) -> Option<crate::mcp::install::Client> {
    use crate::ai::Provider;
    use crate::mcp::install::Client;
    match provider {
        Provider::OpenAi => Some(Client::Codex),
        Provider::Anthropic => Some(Client::Claude),
        Provider::Gemini => Some(Client::Gemini),
        Provider::GitHub => Some(Client::Copilot),
        _ => None,
    }
}

fn mcp_checkbox(ui: &mut egui::Ui, value: &mut bool, visible: &str, label: &str, p: &Palette) -> bool {
    let response = super::checkbox(ui, value, visible, p);
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, ui.is_enabled(), *value, label));
    response.changed()
}

/// Chips of the allowed namespaces, each one removable. True when one was removed.
fn namespace_chips(ui: &mut egui::Ui, namespaces: &mut std::collections::BTreeSet<String>, p: &Palette) -> bool {
    let mut removed = None;
    super::wrap_row(ui, |ui| {
        for ns in namespaces.iter() {
            if super::remove_chip(ui, ns, p.accent) {
                removed = Some(ns.clone());
            }
        }
    });
    removed.is_some_and(|ns| namespaces.remove(&ns))
}

/// True when the app knows the user cannot reach the cluster right now: its connection has
/// failed, so its policy controls are disabled instead of offering edits that cannot work.
fn unreachable_now(app: &App, id: &str) -> bool {
    app.clusters
        .get(id)
        .is_some_and(|view| matches!(view.state, crate::app::ConnState::Failed(_)))
}

/// One namespace in the add menu: a full-width row with a drawn check box, like the cluster
/// page's namespace filter. True when the row was clicked and the namespace should flip.
fn namespace_menu_row(ui: &mut egui::Ui, name: &str, checked: bool, p: &Palette) -> bool {
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), size::NAV_ROW), egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, true, checked, name));
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        if response.hovered() {
            painter.rect_filled(rect, radius::M, p.hover());
        }
        let check = super::paint_check_box(
            painter,
            rect.left() + space::S,
            rect.center().y,
            checked,
            response.hovered(),
            p,
        );
        let left = check.right() + space::S + space::XXS;
        let right = rect.right() - space::S;
        let font = if checked {
            egui::FontId::new(13.0, theme::medium())
        } else {
            egui::FontId::proportional(13.0)
        };
        let mut job = egui::text::LayoutJob::simple_singleline(name.to_string(), font, p.text);
        job.wrap.max_width = (right - left).max(20.0);
        job.wrap.max_rows = 1;
        job.wrap.break_anywhere = true;
        let galley = painter.layout_job(job);
        painter.galley(
            egui::pos2(left, rect.center().y - galley.size().y / 2.0),
            galley,
            p.text,
        );
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

fn mcp_permissions(
    ui: &mut egui::Ui,
    app: &App,
    p: &Palette,
    policy: &mut crate::mcp::policy::Policy,
    actions: &mut Vec<Action>,
) -> bool {
    use crate::mcp::policy::Mode;
    let mut changed = false;
    ui.label(RichText::new("Only the clusters you allow are available to MCP clients.").color(p.muted));
    ui.add_space(space::L);
    group(ui, p, "Access mode", |ui| {
        let (label, hint) = match policy.mode {
            Mode::ReadOnly => ("Read only", "Clients can inspect the clusters you allow."),
            Mode::ReadWrite => ("Read and change", "Resource changes require your approval in Kaleido."),
            Mode::Full => (
                "Full",
                "Changes, node maintenance and debugging require your approval in Kaleido.",
            ),
        };
        changed |= setting(ui, p, "Allowed actions", hint, |ui| {
            let mut selected = false;
            super::select(ui, label, FIELD_WIDTH, p, |ui| {
                for (mode, title) in [
                    (Mode::ReadOnly, "Read only"),
                    (Mode::ReadWrite, "Read and change"),
                    (Mode::Full, "Full (including deletion)"),
                ] {
                    if ui.selectable_label(policy.mode == mode, title).clicked() {
                        policy.mode = mode;
                        selected = true;
                        ui.close();
                    }
                }
            });
            selected
        });
    });
    group(ui, p, "Allowed clusters", |ui| {
        if app.catalog.clusters.is_empty() {
            setting(
                ui,
                p,
                "No clusters found",
                "Add a kubeconfig source to choose clusters.",
                |_| false,
            );
        }
        for cluster in &app.catalog.clusters {
            let name = app.settings.cluster_names.get(&cluster.id).unwrap_or(&cluster.context);
            let down = unreachable_now(app, &cluster.id);
            let hint = if down {
                "Cannot reach the cluster with the current credentials."
            } else if name == &cluster.context {
                "Kubernetes context"
            } else {
                &cluster.context
            };
            let mut allowed = policy.allowed_clusters.contains(&cluster.id);
            if setting(ui, p, name, hint, |ui| {
                ui.add_enabled_ui(!down, |ui| {
                    mcp_checkbox(ui, &mut allowed, "", &format!("Allow {name}"), p)
                })
                .inner
            }) {
                if allowed {
                    policy.allowed_clusters.insert(cluster.id.clone());
                } else {
                    policy.allowed_clusters.remove(&cluster.id);
                }
                changed = true;
            }
        }
    });
    // One card per context: a cluster's Restrict switch, its namespace picker and its chips own
    // one box, instead of one card mixing every cluster's namespaces together.
    super::caption(ui, "Namespace restrictions", p);
    ui.add_space(space::S);
    let restricted_clusters: Vec<_> = app
        .catalog
        .clusters
        .iter()
        .filter(|cluster| policy.allowed_clusters.contains(&cluster.id))
        .collect();
    if restricted_clusters.is_empty() {
        super::card_rows(ui, p, |ui| {
            setting(
                ui,
                p,
                "No clusters allowed",
                "Allow a cluster above to set its namespace scope.",
                |_| false,
            );
        });
        ui.add_space(space::XL);
    }
    for cluster in &restricted_clusters {
        let name = app.settings.cluster_names.get(&cluster.id).unwrap_or(&cluster.context);
        let down = unreachable_now(app, &cluster.id);
        super::card_rows(ui, p, |ui| {
            let mut restricted = policy.namespaces.contains_key(&cluster.id);
            if setting(
                ui,
                p,
                name,
                if down {
                    "Cannot reach the cluster with the current credentials."
                } else if restricted {
                    "Only the namespaces below are allowed."
                } else {
                    "All namespaces are allowed."
                },
                |ui| {
                    ui.add_enabled_ui(!down, |ui| {
                        mcp_checkbox(
                            ui,
                            &mut restricted,
                            "Restrict",
                            &format!("Restrict {name} to selected namespaces"),
                            p,
                        )
                    })
                    .inner
                },
            ) {
                if restricted {
                    policy.namespaces.insert(cluster.id.clone(), Default::default());
                } else {
                    policy.namespaces.remove(&cluster.id);
                }
                changed = true;
            }
            if let Some(namespaces) = policy.namespaces.get_mut(&cluster.id) {
                if down {
                    // Read-only while the cluster is out of reach: what was configured stays
                    // visible, but nothing can be listed or changed.
                    if !namespaces.is_empty() {
                        ui.add_space(space::M);
                        ui.add_enabled_ui(false, |ui| {
                            super::chips(ui, namespaces.iter().map(String::as_str), p.muted);
                        });
                    }
                    return;
                }
                // A connected cluster's live namespace store first, then the one-shot fetch the
                // action below starts; the comma field stays for clusters whose namespaces
                // cannot be listed.
                let mut available = app
                    .clusters
                    .get(&cluster.id)
                    .and_then(|view| view.conn().cloned())
                    .map(|conn| conn.namespaces())
                    .filter(|all| !all.is_empty());
                if available.is_none()
                    && let Some(crate::app::McpNamespaces::Ready(names)) = app.mcp_namespaces.get(&cluster.id)
                {
                    available = Some(names.iter().cloned().collect());
                }
                let fetching = matches!(
                    app.mcp_namespaces.get(&cluster.id),
                    Some(crate::app::McpNamespaces::Loading)
                );
                let error = match app.mcp_namespaces.get(&cluster.id) {
                    Some(crate::app::McpNamespaces::Failed(error)) => Some(error.clone()),
                    _ => None,
                };
                if available.is_none() && !fetching && error.is_none() {
                    actions.push(Action::ListNamespaces(cluster.id.clone()));
                }
                let hint: String = if available.is_some() {
                    "Tick namespaces in the menu; click a chip to remove it. An empty list denies all namespaces."
                        .to_owned()
                } else if fetching {
                    "Loading the cluster's namespaces…".to_owned()
                } else if let Some(error) = &error {
                    format!(
                        "Separate names with commas. An empty list denies all namespaces. Listing namespaces failed: {error}"
                    )
                } else {
                    "Separate names with commas. An empty list denies all namespaces.".to_owned()
                };
                // The row holds the label, hint and add control; the chips of the chosen
                // namespaces wrap across their own full-width block below, one per cluster.
                changed |= setting(ui, p, "Allowed namespaces", &hint, |ui| {
                    let mut changed = false;
                    match (&available, &error, fetching) {
                        (Some(all), _, _) => {
                            // A multi-select menu with a filter, like the cluster page's
                            // namespace menu: rows toggle in place and the menu stays open.
                            let id = ui.scope_id().with(("namespace-filter", &cluster.id));
                            let mut filter = ui.data_mut(|data| data.get_temp::<String>(id)).unwrap_or_default();
                            let response =
                                super::select_field(ui, "Add namespace", FIELD_WIDTH, !namespaces.is_empty(), p);
                            let opening = response.clicked();
                            let menu_width = response.rect.width();
                            let mut picked = false;
                            let shown = egui::Popup::menu(&response)
                                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                                .width(menu_width)
                                .show(|ui| {
                                    // egui sizes a popup to its content after the first frame; pin
                                    // the width, or the menu narrows as the filter bites.
                                    let margin = ui.spacing().menu_margin;
                                    ui.set_width(menu_width - f32::from(margin.left) - f32::from(margin.right));
                                    ui.spacing_mut().item_spacing.y = space::XXS;
                                    let field = super::search_field(
                                        ui,
                                        &mut filter,
                                        "Filter namespaces…",
                                        ui.available_width(),
                                        p,
                                    );
                                    if opening {
                                        field.request_focus();
                                    }
                                    let needle = filter.trim().to_lowercase();
                                    let matches: Vec<_> = all
                                        .iter()
                                        .filter(|ns| needle.is_empty() || ns.to_lowercase().contains(&needle))
                                        .collect();
                                    egui::ScrollArea::vertical().max_height(280.0).show(ui, |ui| {
                                        for ns in &matches {
                                            if namespace_menu_row(ui, ns, namespaces.contains(*ns), p) {
                                                if namespaces.contains(*ns) {
                                                    namespaces.remove(*ns);
                                                } else {
                                                    namespaces.insert((*ns).clone());
                                                }
                                                picked = true;
                                            }
                                        }
                                        if matches.is_empty() {
                                            ui.label(RichText::new("No namespaces match.").color(p.muted));
                                        }
                                    });
                                });
                            // Each opening starts with an empty filter.
                            if shown.is_none() {
                                filter.clear();
                            }
                            ui.data_mut(|data| data.insert_temp(id, filter));
                            changed |= picked;
                        }
                        // Loading: the hint says so, and there is nothing to interact with yet.
                        (None, _, true) => {}
                        (None, Some(_), _) => {
                            let id = ui.scope_id().with(("namespaces-draft", &cluster.id));
                            let mut draft = ui
                                .data_mut(|data| data.get_temp::<String>(id))
                                .unwrap_or_else(|| namespaces.iter().cloned().collect::<Vec<_>>().join(", "));
                            let retry = super::tool_button(ui, "Retry", p).clicked();
                            let apply = super::tool_button(ui, "Apply", p).clicked();
                            super::text_field(ui, &mut draft, "shop, payments", FIELD_WIDTH);
                            if retry {
                                // A listing that failed this time may pass on another try.
                                actions.push(Action::ListNamespaces(cluster.id.clone()));
                            }
                            if apply {
                                *namespaces = draft
                                    .split(',')
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_owned)
                                    .collect();
                                changed = true;
                            }
                            ui.data_mut(|data| data.insert_temp(id, draft));
                        }
                        (None, None, _) => {
                            let id = ui.scope_id().with(("namespaces-draft", &cluster.id));
                            let mut draft = ui
                                .data_mut(|data| data.get_temp::<String>(id))
                                .unwrap_or_else(|| namespaces.iter().cloned().collect::<Vec<_>>().join(", "));
                            let apply = super::tool_button(ui, "Apply", p).clicked();
                            super::text_field(ui, &mut draft, "shop, payments", FIELD_WIDTH);
                            if apply {
                                *namespaces = draft
                                    .split(',')
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_owned)
                                    .collect();
                                changed = true;
                            }
                            ui.data_mut(|data| data.insert_temp(id, draft));
                        }
                    }
                    changed
                });
                if available.is_some() {
                    ui.add_space(space::M);
                    changed |= namespace_chips(ui, namespaces, p);
                }
            }
        });
        ui.add_space(super::CARD_GAP);
    }
    ui.add_space(space::XL);
    group(ui, p, "Shell allowlist", |ui| {
        let id = ui.scope_id().with("shell-allowlist-draft");
        let mut draft = ui
            .data_mut(|data| data.get_temp::<String>(id))
            .unwrap_or_else(|| policy.shell_allowlist.iter().cloned().collect::<Vec<_>>().join(", "));
        changed |= setting(
            ui,
            p,
            "Allowed commands",
            "Comma-separated word prefixes, for example \"kubectl get, helm list\". Every pipe segment of a command \
             must match one. An empty list denies all local commands.",
            |ui| {
                let apply = super::tool_button(ui, "Apply", p).clicked();
                super::text_field(ui, &mut draft, "kubectl get, helm list", FIELD_WIDTH);
                if apply {
                    policy.shell_allowlist = draft
                        .split(',')
                        .filter_map(|entry| {
                            let words = crate::ai::tools::shell_split(entry);
                            (!words.is_empty()).then(|| words.join(" "))
                        })
                        .collect();
                }
                apply
            },
        );
        ui.data_mut(|data| data.insert_temp(id, draft));
    });
    group(ui, p, "Sensitive data", |ui| {
        changed |= setting(
            ui,
            p,
            "Reveal secrets",
            "Show Secret values and authorization or cookie headers to clients.",
            |ui| mcp_checkbox(ui, &mut policy.reveal_secrets, "", "Reveal secrets", p),
        );
        setting(
            ui,
            p,
            "Other sensitive data",
            "Helm values, manifests, logs and traffic bodies may contain secrets.",
            |_| false,
        );
    });
    changed
}

fn mcp_capabilities(ui: &mut egui::Ui, p: &Palette, policy: &mut crate::mcp::policy::Policy) -> bool {
    let mut changed = false;
    let groups: &[(&str, &[(&str, &str)])] = &[
        (
            "Clusters and resources",
            &[
                ("kaleido_list_clusters", "List clusters"),
                ("kaleido_list_kinds", "List resource kinds"),
                ("kaleido_list_resources", "List resources"),
                ("kaleido_get_resource", "Read a resource"),
                ("kaleido_get_events", "Read events"),
                ("kaleido_get_logs", "Read pod logs"),
                ("kaleido_get_pod_logs", "Read logs by label and time"),
                ("kaleido_can_i", "Check Kubernetes permissions"),
                ("kaleido_watch_resources", "Watch resource changes"),
                ("kaleido_get_node_usage", "Read disk, network and volume usage"),
                ("kaleido_get_metrics", "Read metrics"),
                ("kaleido_find_references", "Find references"),
            ],
        ),
        (
            "Traffic and app",
            &[
                ("kaleido_traffic_status", "Traffic status"),
                ("kaleido_query_traffic", "Search traffic"),
                ("kaleido_get_traffic_exchange", "Read an exchange"),
                ("kaleido_service_map", "Service map"),
                ("kaleido_open_in_app", "Open in Kaleido"),
            ],
        ),
        (
            "Helm and Istio",
            &[
                ("kaleido_list_helm_releases", "List Helm releases"),
                ("kaleido_get_helm_release", "Read a Helm release"),
                ("kaleido_istio_status", "Istio status"),
                ("kaleido_plan_istio_upgrade", "Plan an Istio upgrade"),
            ],
        ),
        (
            "Changes",
            &[
                ("kaleido_scale_resource", "Scale workloads"),
                ("kaleido_apply_resource", "Apply resources"),
                ("kaleido_patch_resource", "Patch resources"),
                ("kaleido_restart_resource", "Restart workloads"),
                ("kaleido_cordon_node", "Cordon nodes"),
                ("kaleido_uncordon_node", "Uncordon nodes"),
                ("kaleido_drain_node", "Drain nodes"),
                ("kaleido_exec_pod", "Execute pod commands and shell scripts"),
                ("kaleido_port_forward", "Forward pod ports"),
                ("kaleido_delete_resource", "Delete resources"),
            ],
        ),
        ("Local machine", &[("kaleido_run_shell", "Run local shell commands")]),
    ];
    ui.label(RichText::new("Disabled capabilities are hidden from clients. Changes also require the appropriate access mode and your approval.").color(p.muted));
    ui.add_space(space::L);
    for (title, tools) in groups {
        group(ui, p, title, |ui| {
            for &(tool, label) in *tools {
                let mut enabled = !policy.disabled_tools.contains(tool);
                if setting(ui, p, label, tool, |ui| {
                    mcp_checkbox(ui, &mut enabled, "", &format!("Enable {label}"), p)
                }) {
                    if enabled {
                        policy.disabled_tools.remove(tool);
                    } else {
                        policy.disabled_tools.insert(tool.into());
                    }
                    changed = true;
                }
            }
        });
    }
    changed
}

fn mcp_activity(ui: &mut egui::Ui, p: &Palette) {
    ui.label(
        RichText::new("The most recent calls made through MCP. Request contents are not recorded.").color(p.muted),
    );
    ui.add_space(space::L);
    let id = ui.scope_id().with("mcp-history-cache");
    let cached: Option<(std::time::Instant, Result<Vec<serde_json::Value>, String>)> =
        ui.data_mut(|data| data.get_temp(id));
    let records = match cached {
        Some((at, records)) if at.elapsed() < std::time::Duration::from_secs(2) => records,
        _ => {
            let records = crate::mcp::history::recent(100).map_err(|err| format!("{err:#}"));
            ui.data_mut(|data| data.insert_temp(id, (std::time::Instant::now(), records.clone())));
            records
        }
    };
    ui.ctx().request_repaint_after(std::time::Duration::from_secs(2));
    group(ui, p, "Recent calls", |ui| match records {
        Ok(records) if records.is_empty() => {
            setting(
                ui,
                p,
                "No calls yet",
                "Calls appear here after a client uses Kaleido.",
                |_| false,
            );
        }
        Ok(records) => {
            for record in records {
                let tool = record["tool"].as_str().unwrap_or("Unknown tool");
                let time = record["time"].as_str().unwrap_or("Unknown time");
                let cluster = record["cluster"].as_str().unwrap_or("No cluster");
                let success = record["success"].as_bool().unwrap_or(false);
                let duration = record["duration_ms"].as_u64().unwrap_or(0);
                setting(ui, p, tool, &format!("{time} · {cluster}"), |ui| {
                    ui.label(
                        RichText::new(format!(
                            "{} · {duration} ms",
                            if success { "Succeeded" } else { "Failed" }
                        ))
                        .color(if success { p.ok } else { p.error }),
                    );
                    false
                });
            }
        }
        Err(err) => {
            ui.colored_label(p.error, format!("Cannot read MCP history: {err}"));
        }
    });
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
                let edited = super::text_field(ui, &mut name, &c.context, FIELD_WIDTH).changed();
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
fn about(ui: &mut egui::Ui, app: &mut App, actions: &mut Vec<Action>, p: &Palette) -> bool {
    use crate::update::State;

    app.update.poll();
    super::card(ui, p, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = space::L;
            ui.add(egui::Image::new(&super::logo(ui.ctx())).fit_to_exact_size(egui::vec2(48.0, 48.0)));
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = space::XXS;
                ui.label(RichText::new("Kaleido").size(super::text::XXL).semibold());
                ui.label(RichText::new(env!("CARGO_PKG_DESCRIPTION")).color(p.muted));
                if super::link(ui, "Source on GitHub", p) {
                    actions.push(Action::OpenUrl(format!("https://github.com/{}", crate::update::REPO)));
                }
            });
        });
    });
    ui.add_space(space::XL);

    let mut next = None;
    let mut changed = false;
    group(ui, p, "Updates", |ui| {
        fact(ui, p, "Installed version", "", env!("CARGO_PKG_VERSION"));
        changed |= setting(
            ui,
            p,
            "Install updates automatically",
            "When off, Kaleido only says that a new version is out",
            |ui| {
                let on = &mut app.settings.auto_update;
                let response = super::checkbox(ui, on, "", p);
                // The row's title is the box's name.
                response.widget_info(|| {
                    egui::WidgetInfo::selected(egui::Role::CheckBox, true, *on, "Install updates automatically")
                });
                response.changed()
            },
        );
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
                    _ if crate::update::failed_to_start(&r.version) => format!(
                        "Version {} didn't start on this computer, so it isn't installed on its own.",
                        r.version
                    ),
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
            State::Failed(message) => ("The update failed", p.error, message.clone()),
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
    changed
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
            super::caption(ui, title, p);
            ui.add_space(space::XS);
            ui.label(RichText::new(value).size(super::text::DISPLAY).semibold());
            ui.label(RichText::new(hint).size(super::text::S).color(p.muted));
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
    let id = ui.scope_id().with("display-scale-percent");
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
        super::select(ui, &shown, FIELD_WIDTH, p, |ui| {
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
        super::select(ui, &format!("{value} pt"), FIELD_WIDTH, p, |ui| {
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

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::Harness;
    use egui_kittest::kittest::{NodeT as _, Queryable as _};
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::time::Duration;

    #[test]
    fn new_ai_connection_requires_a_model_from_the_tested_catalog() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let _runtime = runtime.enter();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let request: Vec<_> = BufReader::new(&mut socket)
                .lines()
                .map(Result::unwrap)
                .take_while(|line| !line.is_empty())
                .collect();
            assert_eq!(request[0], "GET /v1/models HTTP/1.1");
            assert!(
                request
                    .iter()
                    .any(|line| line.eq_ignore_ascii_case("Authorization: Bearer test-key"))
            );
            let body = r#"{"data":[{"id":"alpha-model"},{"id":"beta-model"}]}"#;
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        });

        let mut app = App::demo(&egui::Context::default()).unwrap();
        app.settings.read_only = false;
        let mut editor = crate::ai::Connection::new(crate::ai::Provider::Custom);
        editor.endpoint = endpoint;
        app.ai_setup.editor = Some(editor);
        app.ai_setup.key = "test-key".into();
        // Render the settings form directly so pressing Test can't write the user's settings file.
        let mut load_fonts = true;
        let mut h = Harness::builder().with_size(egui::vec2(1280.0, 900.0)).build_ui_state(
            |ui, app: &mut App| {
                if std::mem::take(&mut load_fonts) {
                    theme::install_fonts(ui.ctx());
                    return;
                }
                let palette = app.palette;
                ai_settings(ui, app, &palette);
            },
            app,
        );
        h.run();
        assert!(h.get_by_label("Create connection").accesskit_node().is_disabled());
        h.get_by_label("Test").click();
        let deadline = std::time::Instant::now() + Duration::from_secs(4);
        while h.query_by_label("Select a model").is_none() && std::time::Instant::now() < deadline {
            h.step();
            std::thread::sleep(Duration::from_millis(10));
        }
        h.run();
        assert!(h.state().settings.ai_connections().is_empty());
        assert!(h.get_by_label("Create connection").accesskit_node().is_disabled());

        h.get_by_label("Select a model").hover();
        h.step();
        h.get_by_label("Select a model").click();
        h.run();
        h.get_by(|node| node.placeholder() == Some("Search models…"))
            .type_text("beta");
        h.run();
        assert!(h.query_by_label("alpha-model").is_none());
        h.get_by_label("beta-model").click();
        h.run();
        assert!(!h.get_by_label("Create connection").accesskit_node().is_disabled());
        assert_eq!(h.state().ai_setup.editor.as_ref().unwrap().model, "beta-model");
        assert!(h.state().settings.ai_connections().is_empty());
        server.join().unwrap();
    }
}
