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
    Istio,
    Traffic,
    AI,
    Mcp,
    Kubeconfig,
    Clusters,
    Resources,
    About,
}

impl Section {
    const ALL: [Section; 12] = [
        Section::Appearance,
        Section::Terminal,
        Section::Logs,
        Section::Kubeconfig,
        Section::Clusters,
        Section::Helm,
        Section::Istio,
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
                "The colour theme for the whole window. The command palette (Ctrl+K) also switches themes."
            }
            Section::Terminal => "The shell that opens in the dock, and how large its text is.",
            Section::Logs => "How much of a pod's log loads at first, and whether lines show their time.",
            Section::Helm => "The Helm program Kaleido runs for chart and release actions.",
            Section::Istio => {
                "The istioctl program Kaleido uses for Istio actions. Kaleido finds a compatible version automatically and can install it."
            }
            Section::Traffic => "The agent Kaleido installs in a cluster to capture network traffic.",
            Section::AI => {
                "Connect an AI provider: pick one, add its API key, then Test connection. The same setup powers natural language Traffic queries and the AI assistant chat. The key is stored in your OS credential store."
            }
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
    ctx.data_mut(|d| d.insert_temp(egui::Id::new("prefs-section"), Section::Resources));
}

/// Opens Preferences directly on the AI provider and model settings.
pub fn open_ai(ctx: &egui::Context) {
    ctx.data_mut(|d| d.insert_temp(egui::Id::new("prefs-section"), Section::AI));
}

pub fn show(root: &mut egui::Ui, app: &mut App, actions: &mut Vec<Action>) {
    let p = app.palette;
    let id = egui::Id::new("prefs-section");
    let mut section = root
        .ctx()
        .data_mut(|d| d.get_temp::<Section>(id))
        .unwrap_or(Section::Appearance);
    let mut changed = false;

    // The same width as the cluster sidebar, whatever the user dragged it to, under the same cap;
    // here it is fixed. Before any cluster page has shown, the sidebar's default applies.
    let max = (root.available_width() * 0.3).clamp(208.0, 360.0);
    let nav_width = egui::containers::panel::PanelState::load(root.ctx(), egui::Id::new("cluster-sidebar"))
        .map_or(NAV_WIDTH, |state| state.size().x)
        .clamp(208.0, max);
    egui::Panel::left("prefs-nav")
        .exact_size(nav_width)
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
                if nav_item(ui, item.icon(), item.title(), item == section, &p).clicked() {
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
                    Section::Istio => changed |= istio(ui, app, &p),
                    Section::Traffic => changed |= traffic(ui, app, &p),
                    Section::AI => changed |= ai_settings(ui, app, &p),
                    Section::Mcp => mcp(ui, app, &p, actions),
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
/// The sidebar width before the cluster sidebar has ever been shown: its default.
const NAV_WIDTH: f32 = 248.0;

/// Width reserved for the control group on the right of every setting row.
const CONTROL_WIDTH: f32 = 320.0;
/// Shared width of text fields and selectors; adjacent icons and buttons use the remaining space.
const FIELD_WIDTH: f32 = 264.0;

/// One entry in the list of sections: an icon and a label in a full-width row that fills with the
/// accent when chosen, like the cluster sidebar's pages.
fn nav_item(ui: &mut egui::Ui, icon: super::Icon, label: &str, selected: bool, p: &Palette) -> egui::Response {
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
            super::text_field(ui, &mut app.settings.shell, &shell_hint, FIELD_WIDTH).changed()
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
    install: super::helm::Loadable<istioctl::Applied>,
    activate: super::helm::Loadable<istioctl::Applied>,
    /// The releases github.com/istio/istio lists.
    releases: super::helm::Loadable<Vec<String>>,
    /// The program whose removal is waiting for a second click.
    confirm: Option<std::path::PathBuf>,
    remove: super::helm::Loadable<String>,
}

#[derive(Default)]
pub struct AiSetupState {
    test: Option<crate::task::Task<()>>,
    /// Model the running connection test checks, carried to its result.
    test_model: String,
    /// Whether the running test should save the typed key once it succeeds.
    test_persist: bool,
    /// Outcome of the last test: the model checked and, when it failed, its error.
    test_outcome: Option<(String, Option<String>)>,
    /// Model catalog fetch in progress, and the provider endpoint it was started for.
    models_task: Option<crate::task::Task<Vec<String>>>,
    models_source: Option<(crate::ai::Provider, String)>,
    /// Whether the running fetch was requested with the reload button, which reports its outcome.
    models_forced: bool,
    pub models: Vec<String>,
}

impl AiSetupState {
    fn reset(&mut self) {
        self.test = None;
        self.test_model.clear();
        self.test_persist = false;
        self.test_outcome = None;
    }
}

/// Current time as unix seconds, for the model list cache timestamps.
fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn helm(ui: &mut egui::Ui, app: &mut App, p: &Palette) -> bool {
    let mut changed = false;
    group(ui, p, "", |ui| {
        changed |= setting(ui, p, "Helm binary", "A name on PATH, or a full path", |ui| {
            super::text_field(ui, &mut app.settings.helm_path, "helm (from PATH)", FIELD_WIDTH).changed()
        });
    });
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
                                if ui.add(super::Button::new("Cancel", p).small()).clicked() {
                                    cancel = true;
                                }
                                if ui.add(super::Button::new("Remove", p).small().danger()).clicked() {
                                    delete = true;
                                }
                            } else {
                                if ui
                                    .add_enabled(!busy && !default, super::Button::new("Remove", p).small())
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
                                        .add_enabled(!busy, super::Button::new("Use", p).small().primary())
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

/// Draft of the editable AI settings. Changes stay here until Save changes applies them.
#[derive(Clone, PartialEq)]
struct AiDraft {
    provider: crate::ai::Provider,
    endpoint: String,
    model: String,
    chat_model: Option<String>,
    reveal_secrets: bool,
    /// The permission mode the chat composer starts in; the composer switches it live.
    chat_mode: crate::settings::ChatMode,
    streaming: bool,
    /// The context window in tokens, kept as text so a half-typed number does not fight the
    /// cursor; parsed when the draft is applied.
    context_window: String,
}

impl AiDraft {
    fn from_settings(settings: &Settings) -> Self {
        Self {
            provider: settings.ai_provider,
            endpoint: settings.ai_endpoint.clone(),
            model: settings.ai_model.clone(),
            chat_model: settings.ai_chat_model.clone(),
            reveal_secrets: settings.ai_reveal_secrets,
            chat_mode: settings.chat_mode,
            streaming: settings.ai_streaming,
            context_window: settings.ai_context_window.to_string(),
        }
    }

    fn apply(&self, app: &mut App) {
        app.settings.ai_provider = self.provider;
        app.settings.ai_endpoint = self.endpoint.clone();
        app.settings.ai_model = self.model.clone();
        app.settings.ai_chat_model = self.chat_model.clone();
        app.settings.ai_reveal_secrets = self.reveal_secrets;
        app.settings.chat_mode = self.chat_mode;
        app.settings.ai_streaming = self.streaming;
        // A half-typed or empty field keeps the default rather than disabling compaction; below
        // about 1k tokens a transcript would compact on every turn, so that is the floor.
        app.settings.ai_context_window = self
            .context_window
            .trim()
            .parse()
            .unwrap_or(crate::settings::DEFAULT_CONTEXT_WINDOW)
            .max(1_000);
        app.ai_setup.reset();
    }
}

fn ai_settings(ui: &mut egui::Ui, app: &mut App, p: &Palette) -> bool {
    let ctx = ui.ctx().clone();
    let mut changed = false;
    let draft_id = egui::Id::new("ai-settings-draft");
    let mut draft = ctx
        .data(|d| d.get_temp::<AiDraft>(draft_id))
        .unwrap_or_else(|| AiDraft::from_settings(&app.settings));
    let dirty = draft != AiDraft::from_settings(&app.settings);
    if let Some(result) = crate::task::poll(&mut app.ai_setup.models_task) {
        let forced = app.ai_setup.models_forced;
        let source = app.ai_setup.models_source.take();
        match result {
            Ok(models) => {
                let count = models.len();
                let had_models = !app.settings.ai_models.is_empty();
                app.settings.ai_models = models;
                app.settings.ai_models_at = Some(now_secs());
                app.settings.ai_models_for = source;
                app.ai_setup.models = app.settings.ai_models.clone();
                changed = true;
                if forced || !had_models {
                    app.toast(format!("Loaded {count} models"), false);
                }
            }
            Err(error) => {
                if forced || app.settings.ai_models.is_empty() {
                    app.toast(format!("Couldn't load models: {error:#}"), true);
                }
            }
        }
    }
    if let Some(result) = crate::task::poll(&mut app.ai_setup.test) {
        let model = std::mem::take(&mut app.ai_setup.test_model);
        match result {
            Ok(()) => {
                if app.ai_setup.test_persist {
                    app.ai_setup.test_persist = false;
                    let key_id = egui::Id::new("ai-key-entry").with(draft.provider.icon());
                    ctx.data_mut(|d| d.insert_temp(key_id, String::new()));
                }
                app.ai_setup.test_outcome = Some((model, None));
            }
            Err(error) => app.ai_setup.test_outcome = Some((model, Some(format!("{error:#}")))),
        }
    }
    // Edits stay in the draft until Save changes applies them; the bar shows only when edited.
    if dirty {
        egui::Frame::new()
            .fill(p.tint(p.accent, p.bg, 0.08))
            .stroke(egui::Stroke::new(1.0, p.accent.gamma_multiply(0.4)))
            .corner_radius(radius::L)
            .inner_margin(margin_xy(space::M, space::S))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("You have unsaved changes").semibold());
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if super::small_button(ui, "Discard", p).clicked() {
                            draft = AiDraft::from_settings(&app.settings);
                            app.ai_setup.reset();
                        }
                        if ui.add(super::Button::new("Save changes", p).primary()).clicked() {
                            draft.apply(app);
                            app.toast("AI settings saved", false);
                            changed = true;
                        }
                    });
                });
            });
        ui.add_space(space::S);
    }
    // The provider. Choosing one pre-fills its endpoint and default model in the draft.
    let mut selected_provider = draft.provider;
    group(ui, p, "Provider", |ui| {
        setting(ui, p, "Provider", "Who hosts your AI API", |ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                egui::ComboBox::from_id_salt("ai-provider")
                    .selected_text(selected_provider.name())
                    .width(FIELD_WIDTH)
                    .show_ui(ui, |ui| {
                        egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
                            for provider in crate::ai::Provider::ALL {
                                ui.horizontal(|ui| {
                                    super::glyph::provider(ui, provider, 16.0, p.text);
                                    ui.selectable_value(&mut selected_provider, provider, provider.name());
                                });
                            }
                        });
                    });
                ui.add_space(space::S);
                super::glyph::provider(ui, selected_provider, 18.0, p.text);
            });
            false
        });
        setting(ui, p, "API base URL", selected_provider.endpoint_hint(), |ui| {
            super::text_field(ui, &mut draft.endpoint, selected_provider.endpoint(), FIELD_WIDTH).changed()
        });
    });
    if selected_provider != draft.provider {
        draft.provider = selected_provider;
        draft.endpoint = selected_provider.endpoint().into();
        draft.model = selected_provider.model().into();
        app.ai_setup.reset();
    }
    let provider = draft.provider;
    let key_id = egui::Id::new("ai-key-entry").with(provider.icon());
    let mut key = ctx.data(|d| d.get_temp::<String>(key_id)).unwrap_or_default();
    let show_id = egui::Id::new("ai-key-show").with(provider.icon());
    let mut show_key = ctx.data(|d| d.get_temp::<bool>(show_id)).unwrap_or(false);
    let mut start_test = false;
    let mut start_fetch = false;

    // Don't inspect the OS credential store just to render Preferences. Reading the key is deferred
    // to explicit actions such as Test connection or Reload models.
    group(ui, p, "API key", |ui| {
        row(
            ui,
            p,
            |ui| {
                ui.label(RichText::new("API key").semibold());
                ui.label(
                    RichText::new("Opening this page does not access the Keychain. A saved key is read only when you test a connection or reload models.")
                    .size(12.0)
                    .color(p.muted),
                );
            },
            |ui| {
                let edit = super::text_edit(&mut key, "Enter an API key to add or replace it", FIELD_WIDTH)
                    .password(!show_key)
                    .font(egui::TextStyle::Monospace);
                ui.add(edit);
                if super::small_button(ui, if show_key { "Hide" } else { "Show" }, p).clicked() {
                    show_key = !show_key;
                }
                false
            },
        );
        setting(
            ui,
            p,
            "Key actions",
            "Save the key typed above, or remove the saved one",
            |ui| {
                let mut action = false;
                if !key.trim().is_empty() && super::small_button(ui, "Save key", p).clicked() {
                    match crate::ai::save_key(provider, &key) {
                        Ok(()) => {
                            key.clear();
                            ctx.data_mut(|d| d.insert_temp(key_id, String::new()));
                            app.ai_setup.reset();
                            app.toast("API key saved in OS credential store", false);
                        }
                        Err(error) => app.toast(format!("Couldn't save API key: {error:#}"), true),
                    }
                    action = true;
                }
                if super::small_button(ui, "Remove key", p).clicked() {
                    match crate::ai::delete_key(provider) {
                        Ok(()) => {
                            key.clear();
                            ctx.data_mut(|d| d.insert_temp(key_id, String::new()));
                            app.ai_setup.reset();
                            app.toast("API key removed", false);
                        }
                        Err(error) => app.toast(format!("Couldn't remove API key: {error:#}"), true),
                    }
                    action = true;
                }
                action
            },
        );
    });

    // The last test's result only shows while the selected model is the one that was tested, and
    // while the setup on screen is the setup that was tested.
    let test_outcome = if app.ai_setup.test.is_none() && !dirty {
        app.ai_setup
            .test_outcome
            .iter()
            .filter(|(model, _)| model.as_str() == draft.model.trim())
            .map(|(_, error)| error.clone())
            .next()
    } else {
        None
    };

    // Models and the connection test that proves the key works.
    group(ui, p, "Model & connection", |ui| {
        setting(
            ui,
            p,
            "Model",
            if app.ai_setup.models_task.is_some() {
                "Loading the provider's model list…"
            } else if app.settings.ai_models.is_empty() {
                "Type a model id, or reload the provider's list"
            } else {
                "Choose from the provider's available models"
            },
            |ui| {
                let mut picked = false;
                ui.horizontal(|ui| {
                    if app.settings.ai_models.is_empty() && app.ai_setup.models_task.is_none() {
                        picked = super::text_field(ui, &mut draft.model, provider.model(), FIELD_WIDTH).changed();
                    } else {
                        egui::ComboBox::from_id_salt(("ai-model-list", provider.icon()))
                            .selected_text(&draft.model)
                            .width(FIELD_WIDTH)
                            .show_ui(ui, |ui| {
                                egui::ScrollArea::vertical().max_height(300.0).show(ui, |ui| {
                                    for model in &app.settings.ai_models {
                                        picked |= ui.selectable_value(&mut draft.model, model.clone(), model).changed();
                                    }
                                });
                            });
                    }
                    // Reload the catalog without waiting for its cache to age out.
                    if app.ai_setup.models_task.is_some() {
                        ui.add(egui::Spinner::new().size(13.0).color(p.accent));
                    } else {
                        start_fetch |=
                            super::icon_button(ui, super::glyph::Icon::Reload, "Reload the model list", p).clicked();
                    }
                });
                picked
            },
        );
        setting(
            ui,
            p,
            "Chat model",
            "Optional: a different model for the AI chat assistant, which can run cluster tools",
            |ui| {
                let mut chat_model = draft.chat_model.clone().unwrap_or_default();
                let response =
                    super::text_field(ui, &mut chat_model, "Leave empty to use the model above", FIELD_WIDTH);
                if response.changed() {
                    draft.chat_model = if chat_model.trim().is_empty() {
                        None
                    } else {
                        Some(chat_model)
                    };
                }
                response.changed()
            },
        );
        setting(
            ui,
            p,
            "Let the AI assistant read Secret values",
            "Off: Secret data is redacted before it reaches the AI provider",
            |ui| super::checkbox(ui, &mut draft.reveal_secrets, "", p).changed(),
        );
        setting(
            ui,
            p,
            "Streaming",
            "Stream assistant responses as they are generated",
            |ui| super::checkbox(ui, &mut draft.streaming, "", p).changed(),
        );
        setting(
            ui,
            p,
            "Context window",
            "Tokens the chat may use before auto-compaction summarizes the transcript",
            |ui| super::text_field(ui, &mut draft.context_window, "128000", FIELD_WIDTH).changed(),
        );
        setting(ui, p, "Permission mode", draft.chat_mode.hint(), |ui| {
            // The default mode only; the chat composer switches the live mode per session.
            egui::ComboBox::from_id_salt("ai-chat-mode")
                .selected_text(draft.chat_mode.label())
                .width(FIELD_WIDTH)
                .show_ui(ui, |ui| {
                    for mode in [
                        crate::settings::ChatMode::Plan,
                        crate::settings::ChatMode::Build,
                        crate::settings::ChatMode::Yolo,
                    ] {
                        ui.selectable_value(&mut draft.chat_mode, mode, mode.label());
                    }
                });
            false
        });
        setting(
            ui,
            p,
            "Test connection",
            "Sends a tiny request to the selected model to check it works",
            |ui| {
                ui.horizontal(|ui| {
                    if app.ai_setup.test.is_some() {
                        ui.add(egui::Spinner::new());
                    } else {
                        start_test = super::small_button(ui, "Test connection", p).clicked();
                    }
                    // The check sticks beside the button while the tested setup is the one on screen.
                    if matches!(&test_outcome, Some(None)) {
                        super::glyph::show(ui, super::glyph::Icon::Check, super::glyph::SIZE, p.ok)
                            .on_hover_text("The selected model answered a test request");
                    }
                });
                // A failed test shows its error just under the button.
                if let Some(Some(error)) = &test_outcome {
                    ui.add(egui::Label::new(RichText::new(error.clone()).size(11.0).color(p.error)).truncate());
                }
                false
            },
        );
    });
    // Tools the user permanently allowed from a chat approval card. The chat adds entries, so
    // the list is only managed here; a removal applies at once through the section's save,
    // instead of waiting in the draft while the chat might add another entry.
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
                |ui| super::small_button(ui, "Remove", p).clicked(),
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
    ctx.data_mut(|d| {
        d.insert_temp(key_id, key.clone());
        d.insert_temp(show_id, show_key);
    });
    if start_fetch {
        let fetch_key = if key.trim().is_empty() {
            crate::ai::read_key(provider)
        } else {
            Ok(Some(key.trim().to_string()))
        };
        match fetch_key {
            Ok(Some(fetch_key)) => {
                app.ai_setup.models_forced = true;
                app.ai_setup.models_source = Some((provider, draft.endpoint.clone()));
                app.toast("Loading the model list…", false);
                let endpoint = draft.endpoint.clone();
                app.ai_setup.models_task = Some(crate::task::Task::spawn(&ctx, async move {
                    crate::ai::fetch_models(provider, endpoint, fetch_key).await
                }));
            }
            Ok(None) => app.toast("Add an API key first, then reload the model list.", true),
            Err(error) => app.toast(format!("Couldn't read API key: {error:#}"), true),
        }
    }
    if start_test {
        let model = draft.model.trim().to_string();
        if model.is_empty() {
            app.toast("Choose a model, then test the connection.", true);
        } else {
            let test_key = if key.trim().is_empty() {
                crate::ai::read_key(provider)
            } else {
                Ok(Some(key.trim().to_string()))
            };
            match test_key {
                Ok(Some(test_key)) => {
                    let endpoint = draft.endpoint.clone();
                    let persist_key = !key.trim().is_empty();
                    let saved_key = test_key.clone();
                    app.ai_setup.test_model = model.clone();
                    app.ai_setup.test_persist = persist_key;
                    app.ai_setup.test = Some(crate::task::Task::spawn(&ctx, async move {
                        crate::ai::check_model(provider, endpoint, model, test_key).await?;
                        if persist_key {
                            crate::ai::save_key(provider, &saved_key)?;
                        }
                        Ok(())
                    }));
                }
                Ok(None) => app.toast("Enter an API key, then test the connection.", true),
                Err(error) => app.toast(format!("Couldn't read API key: {error:#}"), true),
            }
        }
    }
    if app.ai_setup.test.is_some() || app.ai_setup.models_task.is_some() {
        ctx.request_repaint_after(std::time::Duration::from_millis(150));
    }
    ui.add_space(space::M);
    ui.label(RichText::new("Only the question, the query instructions, and the service and namespace names the capture holds are sent. Captured requests stay on this computer and are filtered locally.").size(12.0).color(p.muted));
    ctx.data_mut(|d| d.insert_temp(draft_id, draft));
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
    let id = egui::Id::new("prefs-mcp-tab");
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
        McpTab::Permissions => mcp_permissions(ui, app, p, &mut policy),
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
    let binary = std::env::var("APPIMAGE")
        .ok()
        .filter(|path| !path.is_empty())
        .or_else(|| {
            std::env::current_exe()
                .ok()
                .map(|path| path.to_string_lossy().into_owned())
        });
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
            let id = egui::Id::new("mcp-client-config-tab");
            let mut selected = ui
                .ctx()
                .data_mut(|data| data.get_temp(id))
                .unwrap_or(app.settings.ai_provider);
            let tabs_width = ui.available_width();
            ui.add_space(-space::XS);
            ui.allocate_ui_with_layout(
                egui::vec2(tabs_width, PROVIDER_TAB_BAR_HEIGHT),
                Layout::left_to_right(Align::Min),
                |ui| {
                    ui.spacing_mut().scroll.floating = false;
                    egui::ScrollArea::horizontal()
                        .id_salt("mcp-provider-tabs-scroll")
                        .max_height(PROVIDER_TAB_BAR_HEIGHT)
                        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 0.0;
                                ui.horizontal(|ui| {
                                    for provider in crate::ai::Provider::ALL {
                                        if provider_config_tab(ui, provider, selected == provider, p).clicked() {
                                            selected = provider;
                                        }
                                    }
                                });
                                ui.add_space(PROVIDER_TAB_SCROLLBAR_GAP);
                            });
                        });
                },
            );
            ui.ctx().data_mut(|data| data.insert_temp(id, selected));
            ui.add_space(space::XS * 2.0);
            let code_width = ui.available_width();
            let config = provider_mcp_configuration(selected, &binary);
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
                            egui::WidgetType::Button,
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
                    if let Some(client) = provider_client(selected) {
                        let busy = app.mcp_install.is_some();
                        let install = row.add_enabled(
                            !busy && !app.settings.read_only,
                            super::Button::new(if busy { "Installing…" } else { "Install" }, p),
                        );
                        install.widget_info(|| {
                            egui::WidgetInfo::labeled(
                                egui::WidgetType::Button,
                                true,
                                format!("Install into {}", client.name()),
                            )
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

/// Height of each provider tab in the client configuration picker.
const PROVIDER_TAB_HEIGHT: f32 = 40.0;
/// Gap between the bottom of a provider tab and the horizontal scrollbar under the row.
const PROVIDER_TAB_SCROLLBAR_GAP: f32 = 6.0;
/// Tab row height: the tabs, the gap, and room for the scrollbar itself.
const PROVIDER_TAB_BAR_HEIGHT: f32 = PROVIDER_TAB_HEIGHT + PROVIDER_TAB_SCROLLBAR_GAP + 12.0;

fn provider_config_tab(
    ui: &mut egui::Ui,
    provider: crate::ai::Provider,
    selected: bool,
    p: &Palette,
) -> egui::Response {
    let label = provider.name();
    let color = if selected { p.text } else { p.muted };
    let font = egui::FontId::new(
        13.5,
        if selected {
            crate::theme::medium()
        } else {
            egui::FontFamily::Proportional
        },
    );
    let galley = ui.painter().layout_no_wrap(label.to_owned(), font, color);
    let size = egui::vec2(galley.size().x + 49.0, PROVIDER_TAB_HEIGHT);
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
    let glyph_offset = if provider == crate::ai::Provider::Anthropic {
        -4.0
    } else {
        0.0
    };
    let mut glyph = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(glyph_rect.translate(egui::vec2(0.0, glyph_offset)))
            .layout(Layout::left_to_right(Align::Center)),
    );
    super::glyph::provider(&mut glyph, provider, 16.0, color);
    let text_pos = egui::pos2(glyph_rect.right() + space::XS, rect.center().y - galley.size().y / 2.0);
    ui.painter().galley(text_pos, galley, color);
    if selected {
        ui.painter().hline(
            rect.x_range().shrink(7.0),
            rect.top() + 1.0,
            egui::Stroke::new(2.0, p.accent),
        );
    }
    response.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, true, selected, label));
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// The agent whose settings file a provider tab configures, if the tab names one.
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

fn provider_mcp_configuration(provider: crate::ai::Provider, binary: &str) -> String {
    provider_client(provider)
        .unwrap_or(crate::mcp::install::Client::Claude)
        .configuration(binary)
}

fn mcp_checkbox(ui: &mut egui::Ui, value: &mut bool, visible: &str, label: &str, p: &Palette) -> bool {
    let response = super::checkbox(ui, value, visible, p);
    response.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Checkbox, ui.is_enabled(), *value, label));
    response.changed()
}

fn mcp_permissions(ui: &mut egui::Ui, app: &App, p: &Palette, policy: &mut crate::mcp::policy::Policy) -> bool {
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
            let hint = if name == &cluster.context {
                "Kubernetes context"
            } else {
                &cluster.context
            };
            let mut allowed = policy.allowed_clusters.contains(&cluster.id);
            if setting(ui, p, name, hint, |ui| {
                mcp_checkbox(ui, &mut allowed, "", &format!("Allow {name}"), p)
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
    group(ui, p, "Namespace restrictions", |ui| {
        if !app
            .catalog
            .clusters
            .iter()
            .any(|cluster| policy.allowed_clusters.contains(&cluster.id))
        {
            setting(
                ui,
                p,
                "No clusters allowed",
                "Allow a cluster above to set its namespace scope.",
                |_| false,
            );
        }
        for cluster in app
            .catalog
            .clusters
            .iter()
            .filter(|cluster| policy.allowed_clusters.contains(&cluster.id))
        {
            let name = app.settings.cluster_names.get(&cluster.id).unwrap_or(&cluster.context);
            let mut restricted = policy.namespaces.contains_key(&cluster.id);
            if setting(
                ui,
                p,
                name,
                if restricted {
                    "Only the namespaces below are allowed."
                } else {
                    "All namespaces are allowed."
                },
                |ui| {
                    mcp_checkbox(
                        ui,
                        &mut restricted,
                        "Restrict",
                        &format!("Restrict {name} to selected namespaces"),
                        p,
                    )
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
                let id = ui.id().with(("namespaces-draft", &cluster.id));
                let mut draft = ui
                    .data_mut(|data| data.get_temp::<String>(id))
                    .unwrap_or_else(|| namespaces.iter().cloned().collect::<Vec<_>>().join(", "));
                changed |= setting(
                    ui,
                    p,
                    "Allowed namespaces",
                    "Separate names with commas. An empty list denies all namespaces.",
                    |ui| {
                        let apply = super::tool_button(ui, "Apply", p).clicked();
                        super::text_field(ui, &mut draft, "shop, payments", FIELD_WIDTH);
                        if apply {
                            *namespaces = draft
                                .split(',')
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_owned)
                                .collect();
                        }
                        apply
                    },
                );
                ui.data_mut(|data| data.insert_temp(id, draft));
            }
        }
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
                ("kaleido_exec_pod", "Execute pod commands"),
                ("kaleido_port_forward", "Forward pod ports"),
                ("kaleido_delete_resource", "Delete resources"),
            ],
        ),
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
    let id = ui.id().with("mcp-history-cache");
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
