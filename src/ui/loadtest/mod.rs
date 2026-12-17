//! The Load Test page. Scripts are analyzed statically to find what they need and which cluster
//! workloads to focus on, then run with cluster resource recording. Reports are read here;
//! exporting one as HTML is optional.

mod home;
mod pipeline;
mod report;
mod run;
mod setup;
mod workspace;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

use eframe::egui::{self, Align, Color32, Layout, RichText, Stroke};

use super::{Button, margin_xy, radius, size, space, text, width};
use crate::app::{Action, ClusterView};
use crate::k8s::conn::Connection;
use crate::loadtest::library::{Library, Script};
use crate::loadtest::record::WorkloadRef;
use crate::loadtest::report::{self as reports, Report, Verdict};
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
    Run,
    DeleteReport,
    DeleteScript(String),
}

#[derive(Default)]
pub struct LoadTestState {
    prefs_loaded: bool,
    legacy_namespaces: BTreeSet<String>,
    workloads_by_script: BTreeMap<String, Vec<WorkloadRef>>,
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
}

impl LoadTestState {
    /// Keeps scripts under `folder` instead of in Kaleido's settings folder.
    pub fn use_library(&mut self, folder: PathBuf) {
        self.library = Some(Library::new(folder));
        self.scripts = None;
    }

    /// Uploads the script at `path` for `cluster_id`, as choosing it in the file dialog does.
    pub fn upload_path(&mut self, ctx: &egui::Context, path: PathBuf, cluster_id: &str) {
        let library = self.library.clone().unwrap_or_else(Library::standard);
        let cluster_id = cluster_id.to_string();
        self.upload = Some(Task::spawn(
            ctx,
            async move { library.upload(&path, &cluster_id).map(Some) },
        ));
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

    /// Whether an upload or a run is under way.
    pub fn busy(&self) -> bool {
        self.upload.is_some() || self.workspace.as_ref().is_some_and(Workspace::busy)
    }

    fn load_prefs(&mut self, prefs: Option<&LoadTestPrefs>) {
        if self.prefs_loaded {
            return;
        }
        self.prefs_loaded = true;
        match prefs {
            Some(prefs) => {
                self.legacy_namespaces = prefs.namespaces.iter().cloned().collect();
                self.workloads_by_script.clone_from(&prefs.workloads_by_script);
                self.quiet_secs = prefs.quiet_secs;
                self.tester = prefs.tester.clone();
            }
            None => {
                self.quiet_secs = 30;
            }
        }
    }

    fn prefs(&self) -> LoadTestPrefs {
        let mut workloads_by_script = self.workloads_by_script.clone();
        if let Some(workspace) = &self.workspace {
            workloads_by_script.insert(workspace.script.id.clone(), workspace.watched.iter().cloned().collect());
        }
        LoadTestPrefs {
            namespaces: self.legacy_namespaces.iter().cloned().collect(),
            workloads_by_script,
            quiet_secs: self.quiet_secs,
            tester: self.tester.clone(),
        }
    }
}

/// What a view needs besides the state.
struct Env<'a> {
    conn: &'a Arc<Connection>,
    cluster_id: String,
    context: String,
    library: Library,
    /// Whether anything may be written to the person's settings folder.
    save: bool,
    /// The k6 binary Preferences names, empty when Kaleido picks one itself.
    k6_configured: String,
    p: &'a Palette,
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
    state.load_prefs(settings.load_tests.get(&cluster_id));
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
        cluster_id,
        context,
        library: library.clone(),
        save,
        k6_configured: settings.k6_path.clone(),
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
    egui::Modal::new(egui::Id::unique("loadtest-dialog"))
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
        Ask::Run => run::confirm(ctx, state, env, actions),
        Ask::DeleteReport | Ask::DeleteScript(_) => {
            let (title, subtitle) = match ask {
                Ask::DeleteReport => (
                    "Delete this report?",
                    "The saved report is removed from this computer. Exported files are kept.",
                ),
                _ => (
                    "Delete this script?",
                    "Kaleido's copy is removed. The original file and saved reports are kept.",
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
            Ask::Run => {}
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
            t.to_zoned_datetime(jiff::tz::TimeZone::system())
                .strftime("%-d %b %Y %H:%M")
                .to_string()
        })
        .unwrap_or_default()
}
