//! The Load Test page. Scripts are uploaded into Kaleido, then taken through three steps: what
//! the script needs, trial runs (with AI fixes) until it passes, and the load test itself. Reports
//! are read here; exporting one as HTML is optional.

mod home;
mod report;
mod run;
mod setup;
mod verify;
mod workspace;

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;

use eframe::egui::{self, Align, Color32, Layout, RichText, Stroke};

use super::{Button, margin_xy, radius, size, space, text, width};
use crate::app::{Action, ClusterView};
use crate::k8s::conn::Connection;
use crate::loadtest::fixer::{self, Line as DiffLine};
use crate::loadtest::library::{Library, Script};
use crate::loadtest::report::{self as reports, Report, Verdict};
use crate::loadtest::session::Asker;
use crate::settings::{LoadTestPrefs, Settings};
use crate::task::{Task, poll};
use crate::theme::{Palette, Weight as _};

use workspace::Workspace;

/// The choices for how long to record before and after the load, in seconds.
const QUIET: [(u64, &str); 4] = [(0, "None"), (30, "30 seconds"), (60, "1 minute"), (120, "2 minutes")];

#[derive(Default, Clone, Copy, PartialEq)]
enum HomeTab {
    #[default]
    Scripts,
    Reports,
}

/// A question waiting for an answer in a dialog.
#[derive(Clone, PartialEq)]
enum Ask {
    /// Start sending trial requests.
    Verify,
    Run,
    DeleteReport,
    DeleteScript(String),
}

/// The AI that fixes scripts, and what to call it where the person agrees to use it.
#[derive(Clone)]
struct Ai {
    label: String,
    asker: Asker,
}

#[derive(Default)]
pub struct LoadTestState {
    prefs_loaded: bool,
    namespaces: BTreeSet<String>,
    quiet_secs: u64,
    tester: String,
    home_tab: HomeTab,
    library: Option<Library>,
    /// The uploaded scripts, read when the list is first shown.
    scripts: Option<Vec<Script>>,
    /// The saved reports, read when the list is first shown.
    history: Option<Vec<Report>>,
    upload: Option<Task<Option<Script>>>,
    workspace: Option<Workspace>,
    report: Option<Box<Report>>,
    export: Option<Task<Option<PathBuf>>>,
    ask: Option<Ask>,
    /// Show every AI change before applying it.
    ask_every: bool,
    /// Stands in for the configured AI connection, in tests.
    ai_override: Option<Ai>,
}

impl LoadTestState {
    /// Keeps scripts under `folder` instead of in Kaleido's settings folder.
    pub fn use_library(&mut self, folder: PathBuf) {
        self.library = Some(Library::new(folder));
        self.scripts = None;
    }

    /// Answers requests for fixes with `asker`, in place of the configured AI.
    pub fn use_asker(&mut self, label: &str, asker: Asker) {
        self.ai_override = Some(Ai {
            label: label.to_string(),
            asker,
        });
    }

    /// Uploads the script at `path`, as choosing it in the file dialog does.
    pub fn upload_path(&mut self, ctx: &egui::Context, path: PathBuf) {
        let library = self.library.clone().unwrap_or_else(Library::standard);
        self.upload = Some(Task::spawn(ctx, async move { library.upload(&path).map(Some) }));
    }

    /// Types a value for the open script.
    pub fn set_value(&mut self, name: &str, value: &str) {
        if let Some(workspace) = &mut self.workspace {
            workspace.set_value(name, value);
        }
    }

    pub fn open_report(&mut self, report: Report) {
        self.report = Some(Box::new(report));
    }

    /// Whether an upload, a trial, a fix or a run is under way.
    pub fn busy(&self) -> bool {
        self.upload.is_some() || self.workspace.as_ref().is_some_and(Workspace::busy)
    }

    /// Whether the open script passed a trial run with its present values.
    pub fn is_verified(&self) -> bool {
        self.workspace.as_ref().is_some_and(|w| w.verified().is_some())
    }

    fn load_prefs(&mut self, prefs: Option<&LoadTestPrefs>, selected: &BTreeSet<String>) {
        if self.prefs_loaded {
            return;
        }
        self.prefs_loaded = true;
        match prefs {
            Some(prefs) => {
                self.namespaces = prefs.namespaces.iter().cloned().collect();
                self.quiet_secs = prefs.quiet_secs;
                self.tester = prefs.tester.clone();
            }
            None => {
                self.namespaces = selected.clone();
                self.quiet_secs = 30;
            }
        }
    }

    fn prefs(&self) -> LoadTestPrefs {
        LoadTestPrefs {
            namespaces: self.namespaces.iter().cloned().collect(),
            quiet_secs: self.quiet_secs,
            tester: self.tester.clone(),
        }
    }
}

/// What a view needs besides the state.
struct Env<'a> {
    conn: &'a Arc<Connection>,
    settings: &'a Settings,
    cluster_id: String,
    context: String,
    library: Library,
    /// Whether anything may be written to the person's settings folder.
    save: bool,
    p: &'a Palette,
}

impl Env<'_> {
    /// The AI to ask: the default connection, falling back to the others.
    fn ai(&self, state: &LoadTestState) -> Option<Ai> {
        if let Some(ai) = &state.ai_override {
            return Some(ai.clone());
        }
        let connections = self.settings.ai_attempts();
        let first = connections.first()?;
        let label = format!("{} · {}", first.name, first.chat_model());
        let asker: Asker = Arc::new(move |system, question| {
            let connections = connections.clone();
            Box::pin(async move {
                crate::ai::with_failover(connections, |connection, key| {
                    let model = connection.chat_model().to_owned();
                    crate::ai::complete(
                        connection.provider,
                        connection.endpoint,
                        model,
                        key,
                        system.clone(),
                        question.clone(),
                        crate::ai::AGENT_MAX_TOKENS,
                    )
                })
                .await
            })
        });
        Some(Ai { label, asker })
    }
}

pub fn show(
    ui: &mut egui::Ui,
    view: &mut ClusterView,
    conn: &Arc<Connection>,
    settings: &Settings,
    p: &Palette,
    actions: &mut Vec<Action>,
) {
    let cluster_id = view.entry.id.clone();
    let context = view.entry.context.clone();
    let state = &mut view.load_test;
    state.load_prefs(settings.load_tests.get(&cluster_id), &view.namespaces);
    let save = !settings.read_only;
    // The demo and tests keep their copies out of the person's settings.
    let library = state.library.get_or_insert_with(|| {
        if save {
            Library::standard()
        } else {
            Library::new(std::env::temp_dir().join(format!("kaleido-demo-scripts-{}", std::process::id())))
        }
    });
    let env = Env {
        conn,
        settings,
        cluster_id,
        context,
        library: library.clone(),
        save,
        p,
    };
    receive(state, ui.ctx(), &env, actions);
    if state.report.is_some() {
        report::show(ui, state, &env, actions);
    } else if state.workspace.is_some() {
        workspace::show(ui, state, &env, actions);
    } else {
        home::show(ui, state, &env, actions);
    }
    confirmations(ui.ctx(), state, &env, actions);
}

fn toast_error(actions: &mut Vec<Action>, error: &anyhow::Error) {
    actions.push(Action::Toast(format!("{error:#}"), true));
}

/// Takes in whatever background work has finished.
fn receive(state: &mut LoadTestState, ctx: &egui::Context, env: &Env, actions: &mut Vec<Action>) {
    if let Some(result) = poll(&mut state.upload) {
        match result {
            Ok(Some(script)) => {
                state.scripts = None;
                match Workspace::open(&env.library, script) {
                    Ok(workspace) => {
                        // With nothing left to fill in, the trial run is the next thing to do.
                        if workspace.blocker().is_none() {
                            state.ask = Some(Ask::Verify);
                        }
                        state.workspace = Some(workspace);
                    }
                    Err(err) => toast_error(actions, &err),
                }
            }
            Ok(None) => {}
            Err(err) => toast_error(actions, &err),
        }
    }
    if let Some(workspace) = &mut state.workspace
        && let Some(report) = workspace.receive(ctx, env, actions)
    {
        state.history = None;
        state.report = Some(Box::new(report));
    }
    if let Some(result) = poll(&mut state.export) {
        match result {
            Ok(Some(path)) => actions.push(Action::Toast(format!("Saved to {}", path.display()), false)),
            Ok(None) => {}
            Err(err) => toast_error(actions, &err),
        }
    }
}

/// A dialog with a title, whatever `body` draws, and the buttons `footer` adds, the first of them
/// rightmost. Returns true when it was dismissed.
fn dialog(
    ctx: &egui::Context,
    title: &str,
    subtitle: &str,
    p: &Palette,
    body: impl FnOnce(&mut egui::Ui),
    footer: impl FnOnce(&mut egui::Ui),
) -> bool {
    egui::Modal::new(egui::Id::new("loadtest-dialog"))
        .frame(super::dialog_frame(p))
        .backdrop_color(Color32::from_black_alpha(150))
        .show(ctx, |ui| {
            ui.set_width(width::DIALOG);
            super::dialog_title(ui, title, subtitle, p);
            body(ui);
            super::dialog_footer(ui, footer);
        })
        .should_close()
}

/// A short list of things to know before agreeing.
fn bullets(ui: &mut egui::Ui, items: &[String], color: Color32, p: &Palette) {
    for item in items {
        ui.horizontal_top(|ui| {
            let (dot, _) = ui.allocate_exact_size(egui::vec2(8.0, size::CONTROL_S), egui::Sense::hover());
            ui.painter()
                .circle_filled(egui::pos2(dot.center().x, dot.top() + 8.0), 3.5, color);
            ui.add(egui::Label::new(RichText::new(item).color(p.text)).wrap());
        });
    }
}

fn confirmations(ctx: &egui::Context, state: &mut LoadTestState, env: &Env, actions: &mut Vec<Action>) {
    let Some(ask) = state.ask.clone() else { return };
    let p = env.p;
    let (mut close, mut yes) = (false, false);
    match &ask {
        Ask::Verify => verify::consent(ctx, state, env, actions),
        Ask::Run => run::confirm(ctx, state, env, actions),
        Ask::DeleteReport | Ask::DeleteScript(_) => {
            let (title, subtitle) = match ask {
                Ask::DeleteReport => (
                    "Delete this report?",
                    "The saved report is removed from this computer. Exported files are kept.",
                ),
                _ => (
                    "Delete this script?",
                    "Kaleido's copy and its versions are removed. The original file and saved reports are kept.",
                ),
            };
            close |= dialog(
                ctx,
                title,
                subtitle,
                p,
                |_| {},
                |ui| {
                    yes = ui.add(Button::new("Delete", p).danger()).clicked();
                    close |= ui.add(Button::new("Cancel", p)).clicked();
                },
            );
        }
    }
    if yes {
        state.ask = None;
        match ask {
            Ask::DeleteReport => {
                if let Some(report) = state.report.take()
                    && env.save
                    && let Err(err) = reports::remove_from(&reports::dir(), &report.id)
                {
                    toast_error(actions, &err);
                }
                state.history = None;
            }
            Ask::DeleteScript(id) => {
                if let Err(err) = env.library.remove(&id) {
                    toast_error(actions, &err);
                }
                state.scripts = None;
                if state.workspace.as_ref().is_some_and(|w| w.script.id == id) {
                    state.workspace = None;
                }
            }
            Ask::Verify | Ask::Run => {}
        }
    } else if close {
        state.ask = None;
    }
}

// Shared pieces of the page's views.

/// A card as wide as the page, with a title and an optional figure or note at its right end.
fn titled<R>(ui: &mut egui::Ui, title: &str, figure: &str, p: &Palette, body: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let result = super::card(ui, p, |ui| {
        ui.set_width(ui.available_width());
        if !title.is_empty() {
            ui.horizontal(|ui| {
                ui.label(RichText::new(title).size(text::L).semibold().color(p.text));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(RichText::new(figure).size(text::S).color(p.muted));
                });
            });
            ui.add_space(space::M);
        }
        body(ui)
    });
    super::card_gap(ui);
    result
}

fn muted(ui: &mut egui::Ui, content: impl Into<String>, p: &Palette) {
    ui.add(egui::Label::new(RichText::new(content.into()).size(text::S).color(p.muted)).wrap());
}

/// Width of the label column of a setting.
const LABEL_WIDTH: f32 = 180.0;

/// One setting in a [`super::card_rows`] card: the label beside the control, a hint under it.
fn setting(ui: &mut egui::Ui, label: &str, hint: &str, p: &Palette, add: impl FnOnce(&mut egui::Ui)) {
    super::row_break(ui, p);
    ui.horizontal_top(|ui| {
        ui.allocate_ui_with_layout(
            egui::vec2(LABEL_WIDTH, size::CONTROL),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.set_width(LABEL_WIDTH);
                ui.add(egui::Label::new(RichText::new(label).color(p.muted)).truncate())
                    .on_hover_text(label);
            },
        );
        ui.vertical(|ui| {
            ui.set_max_width(ui.available_width());
            add(ui);
            if !hint.is_empty() {
                muted(ui, hint, p);
            }
        });
    });
}

/// Machine text in the app's terminal colours.
fn code(ui: &mut egui::Ui, content: &str, p: &Palette) {
    code_frame(p).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.add(
            egui::Label::new(RichText::new(content).monospace().size(text::S).color(p.terminal_fg))
                .wrap()
                .selectable(true),
        );
    });
}

fn code_frame(p: &Palette) -> egui::Frame {
    egui::Frame::new()
        .fill(p.terminal_bg)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(radius::M)
        .inner_margin(margin_xy(space::M, space::S))
}

/// The changed lines of one file, removed ones tinted red and added ones green.
fn diff(ui: &mut egui::Ui, file: &str, lines: &[DiffLine], p: &Palette) {
    ui.label(RichText::new(file).monospace().size(text::S).color(p.muted));
    code_frame(p).show(ui, |ui| {
        ui.set_width(ui.available_width());
        // A gap keeps the tint of one line off the underscores of the line above.
        ui.spacing_mut().item_spacing.y = space::XXS;
        for line in lines {
            let (mark, content, fill) = match line {
                DiffLine::Same(l) => (" ", l.clone(), None),
                DiffLine::Removed(l) => ("-", l.clone(), Some(p.tint(p.error, p.terminal_bg, 0.22))),
                DiffLine::Added(l) => ("+", l.clone(), Some(p.tint(p.ok, p.terminal_bg, 0.18))),
                DiffLine::Skipped(n) => {
                    ui.label(
                        RichText::new(format!("  … {n} unchanged line(s)"))
                            .size(text::S)
                            .color(p.muted),
                    );
                    continue;
                }
            };
            let mut text = RichText::new(format!("{mark} {content}"))
                .monospace()
                .size(text::S)
                .color(p.terminal_fg);
            if let Some(fill) = fill {
                text = text.background_color(fill);
            }
            ui.add(egui::Label::new(text).wrap().selectable(true));
        }
    });
}

/// The difference between two sets of script files, file by file.
fn changes(
    before: &std::collections::BTreeMap<String, String>,
    after: &std::collections::BTreeMap<String, String>,
) -> Vec<(String, Vec<DiffLine>)> {
    after
        .iter()
        .filter(|(name, text)| before.get(*name) != Some(text))
        .map(|(name, text)| {
            let was = before.get(name).map_or("", String::as_str);
            (name.clone(), fixer::diff(was, text))
        })
        .collect()
}

/// The round mark beside a banner's title.
#[derive(Clone, Copy, PartialEq)]
enum Mark {
    Good,
    Bad,
    Attention,
    Idle,
    Working,
}

/// A card that says where things stand: a mark, a title, a line under it, and whatever `body`
/// adds below.
fn banner(ui: &mut egui::Ui, mark: Mark, title: &str, detail: &str, p: &Palette, body: impl FnOnce(&mut egui::Ui)) {
    super::card(ui, p, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = space::M;
            let side = 36.0;
            let (rect, _) = ui.allocate_exact_size(egui::vec2(side, side), egui::Sense::hover());
            let color = match mark {
                Mark::Good => p.ok,
                Mark::Bad => p.error,
                Mark::Attention => p.warning,
                Mark::Idle => p.muted,
                Mark::Working => p.accent,
            };
            let painter = ui.painter();
            painter.circle_filled(rect.center(), side / 2.0, p.tint(color, p.card, 0.16));
            match mark {
                Mark::Good => super::Icon::Check.paint(painter, rect.center(), 18.0, color),
                Mark::Working => {
                    ui.put(rect.shrink(8.0), egui::Spinner::new().color(color));
                }
                Mark::Idle => super::Icon::Play.paint(painter, rect.center(), 14.0, color),
                Mark::Bad | Mark::Attention => {
                    painter.text(
                        rect.center(),
                        egui::Align2::CENTER_CENTER,
                        "!",
                        egui::FontId::new(text::XL, crate::theme::semibold()),
                        color,
                    );
                }
            }
            ui.vertical(|ui| {
                ui.set_max_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = space::XXS;
                ui.label(RichText::new(title).size(text::L).semibold().color(p.text));
                if !detail.is_empty() {
                    ui.add(egui::Label::new(RichText::new(detail).color(p.muted)).wrap());
                }
            });
        });
        body(ui);
    });
    super::card_gap(ui);
}

fn verdict_color(verdict: Verdict, p: &Palette) -> Color32 {
    match verdict {
        Verdict::Passed => p.ok,
        Verdict::Failed | Verdict::Error => p.error,
        Verdict::Stopped => p.warning,
        Verdict::NoThresholds => p.muted,
    }
}

/// A moment as the page writes it.
fn when(ms: i64) -> String {
    jiff::Timestamp::from_millisecond(ms)
        .map(|t| {
            t.to_zoned(jiff::tz::TimeZone::system())
                .strftime("%-d %b %Y %H:%M")
                .to_string()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_changed_files_are_compared() {
        let files = |a: &str, b: &str| {
            std::collections::BTreeMap::from([("a.js".to_string(), a.to_string()), ("b.js".to_string(), b.to_string())])
        };
        let found = changes(&files("1", "2"), &files("1", "3"));
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].0, "b.js");
    }
}
