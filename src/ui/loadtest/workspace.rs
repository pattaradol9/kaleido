//! One open script: what it needs, the values typed for it, the trial and fix session, the run,
//! and the frame around the three steps.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, Align, Layout, RichText};
use tokio::sync::watch;

use super::{Ask, Env, LoadTestState, code_frame, run, setup, titled, toast_error, verify};
use crate::app::Action;
use crate::k8s::conn::Connection;
use crate::k8s::store::StoreState;
use crate::loadtest::analyze::{self, Requirements};
use crate::loadtest::k6::{self, Vars};
use crate::loadtest::library::{Author, Library, Script};
use crate::loadtest::preflight::{self, Finding};
use crate::loadtest::report::Report;
use crate::loadtest::session::{Outcome, Progress, Session};
use crate::loadtest::verify::Verification;
use crate::task::{Task, poll};
use crate::theme::Weight as _;
use crate::ui::{self as kit, Button, Icon, flow, size, space, text};

/// How often the cluster is read again for the checks.
const RECHECK: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(super) enum Step {
    #[default]
    Setup,
    Verify,
    Run,
}

/// What this computer offers, learned when a session starts.
#[derive(Clone)]
pub(super) struct Machine {
    pub k6: PathBuf,
    pub k6_version: String,
    pub cpus: usize,
    pub free_memory: u64,
}

struct Done {
    machine: Machine,
    outcome: Outcome,
}

pub(super) struct Trying {
    task: Task<Done>,
    cancel: watch::Sender<()>,
}

/// A script that passed, and what it passed with.
pub(super) struct Verified {
    pub version: u32,
    pub vars: Vars,
    pub machine: Machine,
    pub verification: Verification,
}

pub(super) struct Running {
    pub task: Task<Report>,
    pub stop: watch::Sender<u32>,
    pub live: Arc<Mutex<crate::loadtest::run::Live>>,
    pub expected: f64,
    pub quiet: f64,
}

/// The script file being looked at, and its text while it is edited.
pub(super) struct CodeView {
    pub file: String,
    pub editing: Option<String>,
}

#[derive(Default)]
pub(super) struct ClusterChecks {
    at: Option<Instant>,
    pub findings: Vec<Finding>,
}

pub(super) struct Workspace {
    pub script: Script,
    pub sources: BTreeMap<String, String>,
    pub needs: Requirements,
    /// Values of the variables the script reads, by name.
    pub values: BTreeMap<String, String>,
    /// Variables added by hand.
    pub extra: Vec<(String, String)>,
    /// Values for `k6/secrets`.
    pub secrets: BTreeMap<String, String>,
    pub step: Step,
    pub trying: Option<Trying>,
    pub progress: Arc<Mutex<Progress>>,
    pub outcome: Option<Outcome>,
    pub error: Option<String>,
    /// The AI was agreed to for this script, so a continued session may use it again.
    pub with_ai: bool,
    pub machine: Option<Machine>,
    /// The values of the last session.
    tried: Option<Vars>,
    passed: Option<Verified>,
    /// Details opened on the page, by key.
    pub open: BTreeSet<String>,
    pub cluster: ClusterChecks,
    pub running: Option<Running>,
    pub run_error: Option<String>,
    pub code: Option<CodeView>,
    pub add_file: Option<Task<Option<(String, PathBuf)>>>,
}

impl Workspace {
    pub fn open(library: &Library, script: Script) -> anyhow::Result<Self> {
        let sources = library.sources(&script)?;
        let needs = analyze::analyze(&sources);
        let mut values = BTreeMap::new();
        let mut extra = Vec::new();
        for (name, value) in &script.env {
            if needs.env.iter().any(|n| &n.name == name) {
                values.insert(name.clone(), value.clone());
            } else {
                extra.push((name.clone(), value.clone()));
            }
        }
        Ok(Self {
            script,
            sources,
            needs,
            values,
            extra,
            secrets: BTreeMap::new(),
            step: Step::Setup,
            trying: None,
            progress: Default::default(),
            outcome: None,
            error: None,
            with_ai: false,
            machine: None,
            tried: None,
            passed: None,
            open: BTreeSet::new(),
            cluster: Default::default(),
            running: None,
            run_error: None,
            code: None,
            add_file: None,
        })
    }

    pub fn busy(&self) -> bool {
        self.trying.is_some() || self.running.is_some()
    }

    pub fn set_value(&mut self, name: &str, value: &str) {
        if self.needs.secrets.iter().any(|s| s == name) {
            self.secrets.insert(name.to_string(), value.to_string());
        } else if self.needs.env.iter().any(|n| n.name == name) {
            self.values.insert(name.to_string(), value.to_string());
        } else {
            self.extra.retain(|(n, _)| n != name);
            self.extra.push((name.to_string(), value.to_string()));
        }
    }

    /// The values typed, as k6 takes them.
    pub fn vars(&self) -> Vars {
        let mut env: BTreeMap<String, String> = self.values.clone();
        env.extend(self.extra.iter().map(|(n, v)| (n.trim().to_string(), v.clone())));
        let kept = |map: BTreeMap<String, String>| {
            map.into_iter()
                .filter(|(n, v)| !n.is_empty() && !v.is_empty())
                .collect()
        };
        Vars {
            env: kept(env),
            secrets: kept(self.secrets.clone()),
        }
    }

    /// What stands between this script and a trial run, in words.
    pub fn blocker(&self) -> Option<String> {
        if let Some(extension) = self.needs.extensions.first() {
            return Some(format!(
                "{extension} needs a k6 built with that extension, which is not supported yet"
            ));
        }
        if !self.script.missing.is_empty() {
            return Some("Add the missing files first".into());
        }
        let vars = self.vars();
        let missing = self.needs.missing(&vars.env, &vars.secrets);
        (!missing.is_empty()).then(|| format!("Give a value for {}", missing.join(", ")))
    }

    /// The pass that still holds: the same version, with the same values.
    pub fn verified(&self) -> Option<&Verified> {
        self.passed
            .as_ref()
            .filter(|v| v.version == self.script.current && v.vars == self.vars())
    }

    /// Reads the script again after its files changed.
    pub fn reload(&mut self, library: &Library) -> anyhow::Result<()> {
        self.script = library.load(&self.script.id)?;
        self.sources = library.sources(&self.script)?;
        self.needs = analyze::analyze(&self.sources);
        self.cluster = Default::default();
        Ok(())
    }

    /// Remembers the values worth keeping; the library leaves secret ones out.
    fn keep_values(&mut self, library: &Library) -> anyhow::Result<()> {
        self.script.env = self.vars().env;
        library.save(&self.script)
    }

    /// Runs the trial, and with `asker` fixes and runs again until it passes.
    pub fn start_session(
        &mut self,
        ctx: &egui::Context,
        library: &Library,
        asker: Option<crate::loadtest::session::Asker>,
        ask_every: bool,
    ) -> anyhow::Result<()> {
        self.keep_values(library)?;
        let vars = self.vars();
        self.outcome = None;
        self.error = None;
        self.passed = None;
        self.step = Step::Verify;
        self.tried = Some(vars.clone());
        let (cancel, mut cancelled) = watch::channel(());
        let library = library.clone();
        let id = self.script.id.clone();
        let progress = self.progress.clone();
        let session_vars = vars.clone();
        let repaint = ctx.clone();
        let task = Task::spawn(ctx, async move {
            let (k6, k6_version) = k6::locate().await?;
            let mut system = sysinfo::System::new().ok();
            let machine = Machine {
                k6: k6.clone(),
                k6_version,
                cpus: std::thread::available_parallelism().map_or(1, usize::from),
                free_memory: system.as_mut().map_or(0, |s| {
                    s.refresh_memory();
                    s.available_memory()
                }),
            };
            let session = Session {
                library,
                script: id,
                k6,
                vars: session_vars,
                asker,
                ask_every,
                progress,
                ctx: repaint,
            };
            // Stopping drops the session, which kills k6.
            let outcome = tokio::select! {
                outcome = session.run() => outcome?,
                _ = cancelled.changed() => Outcome::Stuck("Stopped.".into()),
            };
            Ok(Done { machine, outcome })
        });
        self.trying = Some(Trying { task, cancel });
        Ok(())
    }

    pub fn stop_session(&self) {
        if let Some(trying) = &self.trying {
            let _ = trying.cancel.send(());
        }
    }

    /// The last trial run of this session.
    pub fn last_verification(&self) -> Option<Verification> {
        self.progress
            .lock()
            .unwrap()
            .attempts
            .last()
            .map(|a| a.verification.clone())
    }

    /// Records the present version as passing with the values of the last session.
    fn mark_passed(&mut self, library: &Library) -> anyhow::Result<()> {
        let (Some(machine), Some(vars), Some(verification)) =
            (self.machine.clone(), self.tried.clone(), self.last_verification())
        else {
            return Ok(());
        };
        if verification.version != self.script.current {
            return Ok(());
        }
        self.script.verified = Some(self.script.current);
        library.save(&self.script)?;
        self.passed = Some(Verified {
            version: self.script.current,
            vars,
            machine,
            verification,
        });
        Ok(())
    }

    /// The person says the failing answers and checks are what the script expects.
    pub fn accept_answers(&mut self, library: &Library) -> anyhow::Result<()> {
        if self.last_verification().is_some_and(|v| v.acceptable()) {
            self.mark_passed(library)?;
            self.outcome = Some(Outcome::Passed);
        }
        Ok(())
    }

    /// Takes in finished work; returns the report of a run that just ended.
    pub fn receive(&mut self, ctx: &egui::Context, env: &Env, actions: &mut Vec<Action>) -> Option<Report> {
        let done = self.trying.as_ref().and_then(|t| t.task.take());
        if let Some(result) = done {
            self.trying = None;
            self.progress.lock().unwrap().doing.clear();
            if let Err(err) = self.reload(&env.library) {
                toast_error(actions, &err);
            }
            match result {
                Ok(done) => {
                    self.machine = Some(done.machine);
                    if matches!(done.outcome, Outcome::Passed)
                        && let Err(err) = self.mark_passed(&env.library)
                    {
                        toast_error(actions, &err);
                    }
                    self.outcome = Some(done.outcome);
                }
                Err(err) => self.error = Some(format!("{err:#}")),
            }
            ctx.request_repaint();
        }
        if let Some(result) = poll(&mut self.add_file)
            && let Ok(Some((relative, source))) = result
        {
            let added = env
                .library
                .add_file(&mut self.script, &relative, &source)
                .and_then(|()| self.reload(&env.library));
            if let Err(err) = added {
                toast_error(actions, &err);
            }
        }
        let finished = self.running.as_ref().and_then(|r| r.task.take())?;
        self.running = None;
        match finished {
            Ok(report) => {
                use crate::loadtest::report::Verdict;
                actions.push(Action::Toast(
                    format!("Load test finished: {}", report.verdict.label()),
                    matches!(report.verdict, Verdict::Failed | Verdict::Error),
                ));
                Some(report)
            }
            Err(err) => {
                self.run_error = Some(format!("{err:#}"));
                None
            }
        }
    }

    /// Reads the cluster again from time to time, and checks it against the last trial.
    pub fn check_cluster(&mut self, ctx: &egui::Context, conn: &Connection, context: &str) {
        if self.cluster.at.is_some_and(|at| at.elapsed() < RECHECK) {
            return;
        }
        conn.ensure_metrics();
        let objects = cluster_objects(conn, context);
        let verification = self.last_verification();
        let (findings, _) = match &verification {
            Some(v) => preflight::cluster(&objects, v.inspect.as_ref(), v.smoke.as_ref()),
            None => preflight::cluster(&objects, None, None),
        };
        self.cluster = ClusterChecks {
            at: Some(Instant::now()),
            findings,
        };
        ctx.request_repaint_after(RECHECK);
    }

    /// Every check besides the trial itself: advice on the script, the cluster, this computer and
    /// the data the report will have.
    pub fn findings(&self, conn: &Connection, namespaces: &BTreeSet<String>) -> Vec<Finding> {
        let mut all = Vec::new();
        let verification = self.last_verification();
        let inspect = verification.as_ref().and_then(|v| v.inspect.as_ref());
        if let (Some(inspect), Some(source)) = (inspect, self.sources.get(&self.script.entry)) {
            all.extend(preflight::script(source, inspect, None));
            all.extend(self.cluster.findings.iter().cloned());
            if let Some(machine) = &self.machine {
                all.extend(preflight::generator(
                    inspect,
                    k6::open_file_limit(),
                    machine.cpus,
                    machine.free_memory,
                ));
            }
        }
        let metrics = if conn.is_offline() {
            Some(false)
        } else {
            conn.metrics.read().unwrap().available
        };
        all.extend(preflight::data(namespaces, metrics));
        all
    }
}

/// The cluster objects the checks read, watched from the first check on.
fn cluster_objects(conn: &Connection, context: &str) -> preflight::Cluster {
    let mut cluster = preflight::Cluster {
        context: context.to_string(),
        ..Default::default()
    };
    let mut read = |kind: &str, name: &str| {
        // A kind the cluster does not serve, such as Istio's, has no objects.
        let Some(store) = conn.store(kind) else {
            return Vec::new();
        };
        let snapshot = store.read();
        match &snapshot.state {
            StoreState::Loading => cluster.loading = true,
            StoreState::AccessDenied { .. } | StoreState::Error(_) if snapshot.items.is_empty() => {
                cluster.unreadable.push(name.to_string());
            }
            _ => {}
        }
        snapshot.items.values().cloned().collect()
    };
    let ingresses = read("Ingress.networking.k8s.io", "Ingresses");
    let virtual_services = read("VirtualService.networking.istio.io", "Virtual Services");
    let http_routes = read("HTTPRoute.gateway.networking.k8s.io", "HTTP Routes");
    let services = read("Service", "Services");
    let pods = read("Pod", "Pods");
    let autoscalers = read("HorizontalPodAutoscaler.autoscaling", "autoscalers");
    let quotas = read("ResourceQuota", "resource quotas");
    preflight::Cluster {
        ingresses,
        virtual_services,
        http_routes,
        services,
        pods,
        autoscalers,
        quotas,
        ..cluster
    }
}

/// The page while a script is open: its name, the step it is at, that step, and the way on.
pub(super) fn show(ui: &mut egui::Ui, state: &mut LoadTestState, env: &Env, actions: &mut Vec<Action>) {
    let p = env.p;
    let Some(workspace) = &mut state.workspace else {
        return;
    };
    let busy = workspace.busy();
    let mut leave = false;
    let mut restore = None;
    kit::toolbar(ui, |ui| {
        leave = ui
            .add_enabled(!busy, Button::new("Scripts", p).icon(Icon::ChevronLeft))
            .on_disabled_hover_text("Stop the trial or the run first. Other pages stay available.")
            .clicked();
        ui.add_space(space::S);
        ui.label(
            RichText::new(&workspace.script.name)
                .size(text::L)
                .semibold()
                .color(p.text),
        );
        if workspace.verified().is_some() {
            kit::pill(ui, "Verified", p.ok, p);
        } else {
            kit::pill(ui, "Not verified", p.muted, p);
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let shown = format!("Version {}", workspace.script.current);
            // Newest first.
            let versions: Vec<_> = workspace.script.versions.iter().rev().collect();
            let items: Vec<(String, String)> = versions
                .iter()
                .map(|v| (format!("v{} · {}", v.number, v.author.label()), String::new()))
                .collect();
            let current = versions.iter().position(|v| v.number == workspace.script.current);
            ui.add_enabled_ui(!busy, |ui| {
                if let Some(index) = kit::select_menu(ui, &shown, 220.0, &items, current, p) {
                    let number = versions[index].number;
                    if number != workspace.script.current {
                        restore = Some(number);
                    }
                }
            });
            let label = if workspace.code.is_some() {
                "Hide script"
            } else {
                "View script"
            };
            if ui.add(Button::new(label, p).icon(Icon::Code)).clicked() {
                workspace.code = match workspace.code {
                    Some(_) => None,
                    None => Some(CodeView {
                        file: workspace.script.entry.clone(),
                        editing: None,
                    }),
                };
            }
        });
    });
    if let Some(number) = restore {
        let restored = env
            .library
            .restore(&mut workspace.script, number)
            .and_then(|()| workspace.reload(&env.library));
        if let Err(err) = restored {
            toast_error(actions, &err);
        }
    }
    if leave {
        state.workspace = None;
        state.scripts = None;
        return;
    }
    if workspace.code.is_some() {
        flow::body(ui, "loadtest-code", -flow::FOOTER_HEIGHT, |ui| {
            code_view(ui, workspace, env, actions)
        });
        return;
    }
    flow::stepper(ui, &["Setup", "Verify", "Run"], workspace.step as usize, p);
    ui.add_space(space::M);
    match workspace.step {
        Step::Setup => setup::show(ui, state, env, actions),
        Step::Verify => verify::show(ui, state, env, actions),
        Step::Run => run::show(ui, state, env, actions),
    }
    if matches!(state.ask, Some(Ask::Run)) && state.workspace.as_ref().is_none_or(|w| w.verified().is_none()) {
        state.ask = None;
    }
}

/// The script's text, to read or edit.
fn code_view(ui: &mut egui::Ui, workspace: &mut Workspace, env: &Env, actions: &mut Vec<Action>) {
    let p = env.p;
    let busy = workspace.busy();
    let Some(view) = &mut workspace.code else { return };
    let files: Vec<(String, String)> = workspace
        .sources
        .keys()
        .map(|name| (name.clone(), String::new()))
        .collect();
    let mut save = None;
    titled(
        ui,
        "Script",
        &format!("version {}", workspace.script.current),
        p,
        |ui| {
            ui.horizontal(|ui| {
                let chosen = files.iter().position(|(name, _)| *name == view.file);
                ui.add_enabled_ui(view.editing.is_none(), |ui| {
                    if let Some(index) = kit::select_menu(ui, &view.file, 320.0, &files, chosen, p) {
                        view.file = files[index].0.clone();
                    }
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| match &view.editing {
                    Some(text) => {
                        if ui.add(Button::new("Save as new version", p).primary()).clicked() {
                            save = Some(text.clone());
                        }
                        if ui.add(Button::new("Discard", p)).clicked() {
                            view.editing = None;
                        }
                    }
                    None => {
                        if ui.add_enabled(!busy, Button::new("Edit", p).icon(Icon::Edit)).clicked() {
                            view.editing = workspace.sources.get(&view.file).cloned();
                        }
                    }
                });
            });
            ui.add_space(space::S);
            let theme = egui_extras::syntax_highlighting::CodeTheme::from_style(ui.style());
            let language = if view.file.ends_with(".ts") { "ts" } else { "js" };
            code_frame(p).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.set_min_height(size::CONTROL * 4.0);
                match &mut view.editing {
                    Some(text) => {
                        let mut layouter = |ui: &egui::Ui, buffer: &dyn egui::TextBuffer, wrap: f32| {
                            let mut job = egui_extras::syntax_highlighting::highlight(
                                ui.ctx(),
                                ui.style(),
                                &theme,
                                buffer.as_str(),
                                language,
                            );
                            job.wrap.max_width = wrap;
                            ui.fonts_mut(|fonts| fonts.layout_job(job))
                        };
                        ui.add(
                            egui::TextEdit::multiline(text)
                                .code_editor()
                                .frame(egui::Frame::NONE)
                                .desired_width(f32::INFINITY)
                                .layouter(&mut layouter),
                        );
                    }
                    None => {
                        let source = workspace.sources.get(&view.file).map_or("", String::as_str);
                        let mut job =
                            egui_extras::syntax_highlighting::highlight(ui.ctx(), ui.style(), &theme, source, language);
                        job.wrap.max_width = ui.available_width();
                        ui.add(egui::Label::new(job).selectable(true));
                    }
                }
            });
        },
    );
    if let Some(text) = save {
        let file = view.file.clone();
        view.editing = None;
        let changed = BTreeMap::from([(file.clone(), text)]);
        let saved = env
            .library
            .change(&mut workspace.script, &changed, Author::You, format!("Edited {file}"))
            .and_then(|()| workspace.reload(&env.library));
        if let Err(err) = saved {
            toast_error(actions, &err);
        }
    }
}
