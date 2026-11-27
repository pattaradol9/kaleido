//! One open script: static analysis of what it needs and which cluster workloads to focus on,
//! plus running the load test and recording the cluster.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, Align, Layout, RichText};
use tokio::sync::watch;

use super::{Env, LoadTestState, code_frame, run, setup, titled, toast_error};
use crate::app::Action;
use crate::k8s::conn::Connection;
use crate::k8s::store::StoreState;
use crate::loadtest::analyze::{self, Requirements, TargetAnalysis};
use crate::loadtest::envoy;
use crate::loadtest::k6::{self, Inspect, Smoke, Vars};
use crate::loadtest::library::{Library, Script};
use crate::loadtest::preflight::{self, Finding, FocusWorkload, Route, TrafficChain};
use crate::loadtest::record::{WorkloadRef, workload_of};
use crate::loadtest::report::Report;
use crate::task::{Task, poll};
use crate::theme::Weight as _;
use crate::ui::{self as kit, Button, Icon, flow, size, space, text};

/// How often the cluster is read again for the checks.
const RECHECK: Duration = Duration::from_secs(2);
const GATEWAY_REFRESH: Duration = Duration::from_secs(20);

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(super) enum Step {
    #[default]
    Analyze,
    Run,
}

/// What this computer offers, learned when inspecting k6.
#[derive(Clone)]
pub(super) struct Machine {
    pub k6: PathBuf,
    pub k6_version: String,
    pub cpus: usize,
    pub free_memory: u64,
}

/// Read-only `k6 inspect` result for the current script and variables.
pub(super) struct Inspected {
    pub version: u32,
    pub vars: Vars,
    pub machine: Machine,
    pub inspect: Inspect,
}

pub(super) struct Running {
    pub task: Task<Report>,
    pub stop: watch::Sender<u32>,
    pub live: Arc<Mutex<crate::loadtest::run::Live>>,
    pub expected: f64,
    pub quiet: f64,
}

/// The script file being looked at (read-only).
pub(super) struct CodeView {
    pub file: String,
}

#[derive(Default)]
pub(super) struct ClusterChecks {
    at: Option<Instant>,
    pub loading: bool,
    pub unreadable: Vec<String>,
    pub findings: Vec<Finding>,
    pub focus: Vec<FocusWorkload>,
    pub suggested: Vec<FocusWorkload>,
    pub chains: Vec<TrafficChain>,
    pub routes: Vec<Route>,
    pub targets: TargetAnalysis,
    target_env: Option<BTreeMap<String, String>>,
    pub missing_routes: Vec<String>,
    pub available_workloads: BTreeSet<WorkloadRef>,
    gateway_sources: envoy::Sources,
}

#[derive(Default)]
struct GatewayLookup {
    pending: Option<(envoy::Sources, Task<envoy::Routes>)>,
    cached: Option<(envoy::Sources, Instant, envoy::Routes)>,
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
    pub machine: Option<Machine>,
    pub inspect_task: Option<Task<(Machine, Inspect)>>,
    pub inspect_error: Option<String>,
    pub inspected_data: Option<Inspected>,
    pub watched: BTreeSet<WorkloadRef>,
    pub selection_initialized: bool,
    pub workload_filter: String,
    /// Details opened on the page, by key.
    pub open: BTreeSet<String>,
    pub cluster: ClusterChecks,
    gateway_lookup: GatewayLookup,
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
            step: Step::Analyze,
            machine: None,
            inspect_task: None,
            inspect_error: None,
            inspected_data: None,
            watched: BTreeSet::new(),
            selection_initialized: false,
            workload_filter: String::new(),
            open: BTreeSet::new(),
            cluster: Default::default(),
            gateway_lookup: GatewayLookup::default(),
            running: None,
            run_error: None,
            code: None,
            add_file: None,
        })
    }

    pub fn busy(&self) -> bool {
        self.inspect_task.is_some() || self.running.is_some()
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
        // Re-check cluster routes when env values change.
        self.cluster.at = None;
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

    /// What stands between this script and running k6, in words.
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

    /// The `k6 inspect` result that still matches the current script version and values.
    pub fn inspected(&self) -> Option<&Inspected> {
        self.inspected_data
            .as_ref()
            .filter(|i| i.version == self.script.current && i.vars == self.vars())
    }

    /// Runs read-only `k6 inspect` in the background if not yet run for the current values.
    pub fn ensure_inspect(&mut self, ctx: &egui::Context, library: &Library, k6_configured: &str) {
        if self.inspected().is_some() || self.inspect_task.is_some() || self.inspect_error.is_some() {
            return;
        }
        let Ok(entry) = library.entry(&self.script) else {
            return;
        };
        let vars = self.vars();
        let configured = k6_configured.to_string();
        self.inspect_task = Some(Task::spawn(ctx, async move {
            let (k6, k6_version) = k6::locate(&configured).await?;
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
            let inspect = k6::inspect(&k6, &entry, &vars).await?;
            Ok((machine, inspect))
        }));
    }

    /// Reads the script again after its files changed.
    pub fn reload(&mut self, library: &Library) -> anyhow::Result<()> {
        self.script = library.load(&self.script.id)?;
        self.sources = library.sources(&self.script)?;
        self.needs = analyze::analyze(&self.sources);
        self.cluster = Default::default();
        self.inspected_data = None;
        self.inspect_error = None;
        Ok(())
    }

    /// Remembers the values worth keeping; the library leaves secret ones out.
    pub fn keep_values(&mut self, library: &Library) -> anyhow::Result<()> {
        self.script.env = self.vars().env;
        library.save(&self.script)
    }

    /// Takes in finished work; returns the report of a run that just ended.
    pub fn receive(&mut self, ctx: &egui::Context, env: &Env, actions: &mut Vec<Action>) -> Option<Report> {
        if let Some(result) = poll(&mut self.inspect_task) {
            match result {
                Ok((machine, inspect)) => {
                    self.machine = Some(machine.clone());
                    self.inspect_error = None;
                    self.inspected_data = Some(Inspected {
                        version: self.script.current,
                        vars: self.vars(),
                        machine,
                        inspect,
                    });
                }
                Err(err) => {
                    self.inspect_error = Some(format!("{err:#}"));
                }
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

    /// Reads the cluster again from time to time, and matches static script targets to workloads.
    pub fn check_cluster(&mut self, ctx: &egui::Context, conn: &Connection, context: &str) {
        let env: BTreeMap<_, _> = self.vars().env.into_iter().collect();
        let targets_changed = self.cluster.target_env.as_ref() != Some(&env);
        if !targets_changed && self.cluster.at.is_some_and(|at| at.elapsed() < RECHECK) {
            return;
        }
        let targets = if targets_changed {
            analyze::targets_for(&self.sources, Some(&self.script.entry), &env)
        } else {
            std::mem::take(&mut self.cluster.targets)
        };
        conn.ensure_metrics();
        let objects = cluster_objects(conn, context);
        let available_workloads = objects
            .workload_specs
            .iter()
            .map(|w| WorkloadRef::new(crate::k8s::util::namespace(w), crate::k8s::util::name(w)))
            .chain(
                objects
                    .pods
                    .iter()
                    .map(|pod| WorkloadRef::new(crate::k8s::util::namespace(pod), &workload_of(pod))),
            )
            .collect();
        let loading = objects.loading;
        let unreadable = objects.unreadable.clone();
        let (focus, chains, routes, missing_routes) = preflight::focus_workloads(&objects, &targets.requests);
        let gateway_sources = envoy::sources(&objects, &chains);
        let suggested = if chains.is_empty() && !loading {
            preflight::suggest_workloads(&objects, &self.script.name, &targets.requests)
        } else {
            Vec::new()
        };
        let smoke = (!targets.requests.is_empty()).then(|| Smoke {
            requests: targets.requests.clone(),
            ..Default::default()
        });
        let inspect = self.inspected().map(|i| &i.inspect);
        let (findings, _) = preflight::cluster(&objects, inspect, smoke.as_ref());
        self.cluster = ClusterChecks {
            at: Some(Instant::now()),
            loading,
            unreadable,
            findings,
            focus,
            suggested,
            chains,
            routes,
            missing_routes,
            available_workloads,
            gateway_sources,
            targets,
            target_env: Some(env),
        };
        ctx.request_repaint_after(RECHECK);
    }

    pub fn check_gateways(&mut self, ctx: &egui::Context, conn: &Connection) {
        let lookup = &mut self.gateway_lookup;
        if let Some((sources, task)) = &lookup.pending
            && let Some(result) = task.take()
        {
            lookup.cached = result.ok().map(|routes| (sources.clone(), Instant::now(), routes));
            lookup.pending = None;
        }
        let sources = &self.cluster.gateway_sources;
        if conn.is_offline()
            || sources.is_empty()
            || lookup.pending.is_some()
            || lookup
                .cached
                .as_ref()
                .is_some_and(|(old, at, _)| old == sources && at.elapsed() < GATEWAY_REFRESH)
        {
            return;
        }
        let client = conn.client.clone();
        let requested = sources.clone();
        lookup.pending = Some((
            sources.clone(),
            Task::spawn(ctx, async move { Ok(envoy::read(client, requested).await) }),
        ));
    }

    pub fn gateway_routes(&self) -> Option<&envoy::Routes> {
        self.gateway_lookup
            .cached
            .as_ref()
            .filter(|(sources, at, _)| *sources == self.cluster.gateway_sources && at.elapsed() < GATEWAY_REFRESH * 2)
            .map(|(_, _, routes)| routes)
    }

    /// Advice on the script, the cluster, this computer and the data the report will have.
    pub fn findings(&self, conn: &Connection) -> Vec<Finding> {
        let mut all = Vec::new();
        let inspect = self.inspected().map(|i| &i.inspect);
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
        all.extend(preflight::data(&self.watched, metrics));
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
    let istio_gateways = read("Gateway.networking.istio.io", "Istio Gateways");
    let mut workload_specs = read("Deployment.apps", "Deployments");
    workload_specs.extend(read("StatefulSet.apps", "StatefulSets"));
    workload_specs.extend(read("DaemonSet.apps", "DaemonSets"));
    let http_routes = read("HTTPRoute.gateway.networking.k8s.io", "HTTP Routes");
    let services = read("Service", "Services");
    let pods = read("Pod", "Pods");
    let autoscalers = read("HorizontalPodAutoscaler.autoscaling", "autoscalers");
    let quotas = read("ResourceQuota", "resource quotas");
    preflight::Cluster {
        ingresses,
        virtual_services,
        istio_gateways,
        workload_specs,
        http_routes,
        services,
        pods,
        autoscalers,
        quotas,
        ..cluster
    }
}

/// The page while a script is open: its name, the step it is at, and the way on.
pub(super) fn show(ui: &mut egui::Ui, state: &mut LoadTestState, env: &Env, actions: &mut Vec<Action>) {
    let p = env.p;
    let Some(workspace) = &mut state.workspace else {
        return;
    };
    let busy = workspace.busy();
    let mut leave = false;
    kit::toolbar(ui, |ui| {
        leave = ui
            .add_enabled(!busy, Button::new("Scripts", p).icon(Icon::ChevronLeft))
            .on_disabled_hover_text("Stop the run first. Other pages stay available.")
            .clicked();
        ui.add_space(space::S);
        ui.label(
            RichText::new(&workspace.script.name)
                .size(text::L)
                .semibold()
                .color(p.text),
        );
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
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
                    }),
                };
            }
        });
    });
    if leave {
        state.workspace = None;
        state.scripts = None;
        return;
    }
    if workspace.code.is_some() {
        flow::body(ui, "loadtest-code", -flow::FOOTER_HEIGHT, |ui| {
            code_view(ui, workspace, env)
        });
        return;
    }
    flow::stepper(ui, &["Analyze", "Run"], workspace.step as usize, p);
    ui.add_space(space::M);
    match workspace.step {
        Step::Analyze => setup::show(ui, state, env, actions),
        Step::Run => run::show(ui, state, env, actions),
    }
}

/// The script's text, read-only.
fn code_view(ui: &mut egui::Ui, workspace: &mut Workspace, env: &Env) {
    let p = env.p;
    let Some(view) = &mut workspace.code else { return };
    let files: Vec<(String, String)> = workspace
        .sources
        .keys()
        .map(|name| (name.clone(), String::new()))
        .collect();
    titled(ui, "Script", "", p, |ui| {
        if files.len() > 1 {
            let chosen = files.iter().position(|(name, _)| *name == view.file);
            if let Some(index) = kit::select_menu(ui, &view.file, 320.0, &files, chosen, p) {
                view.file = files[index].0.clone();
            }
            ui.add_space(space::S);
        }
        let theme = egui_extras::syntax_highlighting::CodeTheme::from_style(ui.style());
        let language = if view.file.ends_with(".ts") { "ts" } else { "js" };
        code_frame(p).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.set_min_height(size::CONTROL * 4.0);
            let source = workspace.sources.get(&view.file).map_or("", String::as_str);
            let mut job = egui_extras::syntax_highlighting::highlight(ui.ctx(), ui.style(), &theme, source, language);
            job.wrap.max_width = ui.available_width();
            ui.add(egui::Label::new(job).selectable(true));
        });
    });
}
