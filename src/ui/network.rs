//! The Traffic page: installs Kaleido's agent in the cluster and shows the HTTP and DNS traffic
//! it captures, live.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{self, Align, Layout, RichText};
use kaleido_observe_proto::{Body, Endpoint, Headers, HttpExchange, NAMESPACE, grpc_status_name};

use super::service_map::{self, Graph, MapLayout};
use super::{margin, space};
use crate::app::{Action, ClusterView};
use crate::k8s::conn::Connection;
use crate::k8s::observe::{
    self, AgentPod, Capture, InstallOptions, NodeState, Recording, Resolver, Scope, Status, Traffic,
};
use crate::k8s::util;
use crate::settings::Settings;
use crate::task::{self, Task};
use crate::theme::Palette;
use crate::theme::Weight as _;

/// How often the agent's rollout is checked while it isn't fully ready.
const STATUS_POLL: Duration = Duration::from_secs(2);

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum ProtoFilter {
    #[default]
    All,
    Http,
    Dns,
    Db,
}

impl ProtoFilter {
    fn label(self) -> &'static str {
        match self {
            ProtoFilter::All => "All protocols",
            ProtoFilter::Http => "HTTP and gRPC",
            ProtoFilter::Dns => "DNS",
            ProtoFilter::Db => "Databases",
        }
    }

    fn of(t: &Traffic) -> Self {
        match t {
            Traffic::Http(_) => ProtoFilter::Http,
            Traffic::Dns(_) => ProtoFilter::Dns,
            Traffic::Query(_) => ProtoFilter::Db,
        }
    }
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum Side {
    #[default]
    Request,
    Response,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub enum View {
    #[default]
    List,
    Map,
}

/// What the rows were filtered by, so the list is rebuilt only when it could have changed.
#[derive(PartialEq)]
struct FilterKey {
    feed: u64,
    resolver: u64,
    search: String,
    namespaces: BTreeSet<String>,
    proto: ProtoFilter,
    errors_only: bool,
    /// Leave out the caller's view of a call between meshed workloads (the callee's shows it).
    hide_duplicates: bool,
    /// Only the requests of one line of the map: the keys of the caller and the callee.
    pair: Option<(String, String)>,
}

#[derive(Default)]
pub struct NetworkState {
    status: Option<Result<Status, String>>,
    status_task: Option<Task<Status>>,
    status_at: Option<Instant>,
    /// Install or uninstall in progress, with its label.
    busy: Option<(&'static str, Task<()>)>,
    starting: Option<Task<(Vec<AgentPod>, Vec<String>)>>,
    /// What the capture is limited to, if anything.
    scope: Option<Scope>,
    /// Start a capture as soon as the agent is known to be ready (set by "Capture traffic").
    want_start: bool,
    recording: Option<Recording>,
    rec_pick: Option<Task<Option<PathBuf>>>,
    rec_start: Option<Task<Recording>>,
    capture: Option<Capture>,
    /// Edits in the install form; `None` until the user changes them.
    image: Option<String>,
    keep_credentials: bool,
    /// Install the agent with TLS decryption.
    decrypt_tls: bool,
    /// Install the agent so it reads inside pods with a mesh sidecar.
    read_pods: bool,
    confirm_uninstall: bool,
    selected: Option<Arc<Traffic>>,
    side: Side,
    proto: ProtoFilter,
    errors_only: bool,
    /// Show both sidecar views of a call between meshed workloads.
    both_legs: bool,
    resolver: Option<(u64, Resolver)>,
    shown: Option<(FilterKey, Vec<Arc<Traffic>>)>,
    view: View,
    /// The map counts DNS lookups too, which are left out by default.
    include_dns: bool,
    /// The workload the map is focused on.
    focus: Option<String>,
    pair: Option<(String, String)>,
    /// The map drawn from `shown`, and whether it was built with DNS in.
    graph: Option<(Graph, MapLayout, bool)>,
    /// Demo mode: nothing is fetched, and the capture is already filled in.
    fixed: bool,
}

impl NetworkState {
    /// A page that knows the agent's status and has fetched nothing, for demo mode and tests.
    pub fn fixed(status: Status, capture: Option<Capture>) -> Self {
        Self {
            status: Some(Ok(status)),
            capture,
            fixed: true,
            ..Default::default()
        }
    }

    /// An installed agent with traffic already captured.
    pub fn demo(capture: Capture, status: Status) -> Self {
        Self::fixed(status, Some(capture))
    }

    /// Limits the capture to a pod or workload and starts it once the agent is ready: what the
    /// "Capture traffic" action of a pod or workload does.
    pub fn capture_scope(&mut self, scope: Scope) {
        self.scope = Some(scope);
        self.capture = None;
        self.starting = None;
        self.shown = None;
        self.selected = None;
        self.pair = None;
        self.view = View::List;
        self.want_start = true;
    }

    /// Shows the service map instead of the list.
    pub fn show_map(&mut self) {
        self.view = View::Map;
    }

    /// How many boxes and lines the map drew last frame.
    pub fn map_size(&self) -> Option<(usize, usize)> {
        self.graph.as_ref().map(|(g, _, _)| (g.nodes.len(), g.edges.len()))
    }

    /// How many rows the last frame listed, after filtering.
    pub fn rows_shown(&self) -> usize {
        self.shown.as_ref().map_or(0, |(_, rows)| rows.len())
    }

    pub fn select_first(&mut self) {
        self.selected = self
            .capture
            .as_ref()
            .and_then(|c| c.feed.lock().unwrap().rows.back().cloned());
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
    let ctx = ui.ctx().clone();
    let ClusterView {
        network: state,
        search,
        namespaces,
        ..
    } = view;

    poll(state, &ctx, conn, actions);
    if !state.fixed && state.busy.is_none() {
        let due = state.status_at.is_none_or(|at| {
            let installing = matches!(&state.status, Some(Ok(s)) if s.installed && s.ready < s.desired);
            installing && at.elapsed() >= STATUS_POLL
        });
        if state.status_task.is_none() && (state.status.is_none() || due) {
            refresh_status(state, &ctx, conn);
        }
        if matches!(&state.status, Some(Ok(s)) if s.installed && s.ready < s.desired) {
            ctx.request_repaint_after(STATUS_POLL);
        }
    }

    if let Some((label, _)) = &state.busy {
        centered(ui, |ui| {
            ui.add(egui::Spinner::new());
            ui.add_space(space::S);
            ui.label(RichText::new(*label).color(p.muted));
        });
        return;
    }
    let status = match &state.status {
        None => {
            centered(ui, |ui| {
                ui.add(egui::Spinner::new());
            });
            return;
        }
        Some(Err(err)) => {
            let err = err.clone();
            centered(ui, |ui| {
                ui.label(
                    RichText::new("Couldn't check for the traffic agent")
                        .size(16.0)
                        .color(p.error),
                );
                ui.add_space(space::S);
                ui.add(egui::Label::new(RichText::new(err).color(p.muted)).wrap());
                ui.add_space(space::M);
                if super::tool_button(ui, "Try again", p).clicked() {
                    state.status = None;
                }
            });
            return;
        }
        Some(Ok(status)) => status.clone(),
    };

    if !status.installed {
        state.want_start = false;
        install_card(ui, state, conn, settings, &status, p);
        return;
    }
    if state.want_start && status.ready > 0 && state.capture.is_none() && state.starting.is_none() {
        state.want_start = false;
        start_capture(state, &ctx, conn);
    }
    toolbar(ui, state, conn, &status, p);
    session_line(ui, state, &ctx, p);

    let Some(capture) = &state.capture else {
        super::empty(
            ui,
            "Capture is off",
            "Start a capture to see requests and DNS lookups between pods as they happen. The agents only listen while a capture is running.",
            p,
        );
        return;
    };

    // Names for the addresses, rebuilt when pods, services or nodes change.
    let revision: u64 = ["Pod", "Service", "Node", "ReplicaSet.apps"]
        .iter()
        .filter_map(|k| conn.store(k))
        .map(|s| s.read().revision)
        .sum();
    if state.resolver.as_ref().is_none_or(|(r, _)| *r != revision) {
        state.resolver = Some((revision, Resolver::build(conn)));
    }
    let resolver = state.resolver.as_ref().map(|(_, r)| r);

    let (key, nodes, notes, total, lagged) = {
        let feed = capture.feed.lock().unwrap();
        (
            FilterKey {
                feed: feed.revision,
                resolver: revision,
                search: search.trim().to_lowercase(),
                namespaces: namespaces.clone(),
                proto: state.proto,
                errors_only: state.errors_only,
                hide_duplicates: !state.both_legs,
                pair: if state.view == View::List {
                    state.pair.clone()
                } else {
                    None
                },
            },
            feed.nodes.clone(),
            feed.notes.clone(),
            feed.total,
            feed.lagged,
        )
    };
    let rebuilt = state.shown.as_ref().is_none_or(|(k, _)| *k != key);
    if rebuilt {
        let feed = capture.feed.lock().unwrap();
        let rows: Vec<Arc<Traffic>> = feed
            .rows
            .iter()
            .rev()
            .filter(|t| matches(t, &key, resolver))
            .cloned()
            .collect();
        drop(feed);
        state.shown = Some((key, rows));
    }
    let rows = state.shown.as_ref().map(|(_, r)| r.as_slice()).unwrap_or(&[]);

    node_notes(ui, &nodes, &notes, total, lagged, rows.len(), p);

    ui.horizontal(|ui| {
        for (view, label) in [(View::List, "List"), (View::Map, "Map")] {
            if super::tab(ui, label, state.view == view, p).clicked() {
                state.view = view;
            }
        }
        if notes.keys().any(|(_, topic)| topic == "Sidecars") {
            ui.add_space(space::M);
            super::checkbox(ui, &mut state.both_legs, "Both sidecar views", p).on_hover_text(
                "A call between two meshed workloads is read in the caller's pod and in the callee's. Showing one is enough; tick this to see both.",
            );
        }
        if state.view == View::Map {
            ui.add_space(space::M);
            let before = state.include_dns;
            super::checkbox(ui, &mut state.include_dns, "Include DNS lookups", p);
            if before != state.include_dns {
                state.graph = None;
            }
        } else if let Some((from, to)) = state.pair.clone() {
            ui.add_space(space::M);
            super::pill(ui, &format!("{from} → {to}"), p.accent, p);
            if super::mini_close(ui, "Show all traffic again", p) {
                state.pair = None;
            }
        }
    });
    ui.add_space(space::S);

    if let Some(selected) = state.selected.clone() {
        let mut close = false;
        let area = ctx
            .data(|d| d.get_temp::<egui::Rect>(super::details::page_area_id()))
            .unwrap_or(ui.max_rect());
        super::details::shell(&ctx, area, egui::Id::new("traffic-detail"), p, |ui| {
            egui::Frame::new().inner_margin(margin(space::M)).show(ui, |ui| {
                detail(ui, &selected, resolver, &mut state.side, p, &mut close);
            });
        });
        if close {
            state.selected = None;
        }
    }

    if state.view == View::Map {
        if rebuilt {
            state.graph = None;
        }
        let (graph, layout, _) = state.graph.get_or_insert_with(|| {
            let graph = service_map::build(rows, resolver, state.include_dns);
            let layout = service_map::layout(&graph);
            (graph, layout, state.include_dns)
        });
        if graph.nodes.is_empty() {
            super::empty(
                ui,
                "No calls between workloads yet",
                "Lines appear here once one workload calls another. Calls inside a single workload aren't drawn.",
                p,
            );
            return;
        }
        ui.label(
            RichText::new("Each line is the requests one workload sent another. Thicker means more of them, and the colour shows how many failed. Click a box to focus on it, or a line to see its requests.")
                .size(12.0)
                .color(p.muted),
        );
        ui.add_space(space::S);
        if let Some(service_map::MapAction::OpenPair(from, to)) =
            service_map::show(ui, graph, layout, &mut state.focus, p)
        {
            state.pair = Some((from, to));
            state.view = View::List;
        }
        return;
    }

    if rows.is_empty() {
        let (title, detail) = if total == 0 {
            (
                "Waiting for traffic",
                "Requests between pods appear here as they happen.",
            )
        } else {
            ("Nothing matches", "Change the filter to see the captured traffic.")
        };
        super::empty(ui, title, detail, p);
        return;
    }
    let headers = [
        ("Time", Some(104.0)),
        ("Source", Some(190.0)),
        ("Destination", Some(190.0)),
        ("", Some(64.0)),
        ("Request", None),
        ("Status", Some(150.0)),
        ("Latency", Some(80.0)),
        ("Size", Some(76.0)),
    ];
    let mut open = None;
    super::scroll_to_edge(ui, space::XL, |ui| {
        super::card(ui, p, |ui| {
            super::data_table(ui, "traffic", &headers, rows.len(), p, |ui, row, column| {
                let t = &rows[row];
                cell(ui, t, column, resolver, p, &mut open);
            });
        });
    });
    if let Some(t) = open {
        state.selected = Some(t);
        state.side = Side::Request;
    }
}

fn centered(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    ui.vertical_centered(|ui| {
        ui.add_space((ui.available_height() * 0.25).max(24.0));
        add(ui);
    });
}

fn refresh_status(state: &mut NetworkState, ctx: &egui::Context, conn: &Arc<Connection>) {
    state.status_at = Some(Instant::now());
    let conn = conn.clone();
    state.status_task = Some(Task::spawn(ctx, observe::status(conn)));
}

/// Collects results of background work.
fn poll(state: &mut NetworkState, ctx: &egui::Context, conn: &Arc<Connection>, actions: &mut Vec<Action>) {
    if let Some(result) = task::poll(&mut state.status_task) {
        state.status = Some(result.map_err(|e| format!("{e:#}")));
    }
    let finished = state.busy.as_ref().and_then(|(label, t)| t.take().map(|r| (*label, r)));
    if let Some((label, result)) = finished {
        state.busy = None;
        let installing = label.starts_with("Installing");
        match result {
            Ok(()) if installing => actions.push(Action::Toast("Traffic agent installed".into(), false)),
            Ok(()) => {
                actions.push(Action::Toast("Traffic agent removed".into(), false));
                state.capture = None;
                state.recording = None;
                state.selected = None;
                state.shown = None;
            }
            Err(err) => actions.push(Action::Toast(
                format!("{} failed: {err:#}", if installing { "Install" } else { "Uninstall" }),
                true,
            )),
        }
        state.status = None;
        state.status_task = None;
        state.status_at = None;
    }
    if let Some(result) = task::poll(&mut state.starting) {
        match result {
            Ok((pods, _)) if pods.is_empty() => actions.push(Action::Toast(
                "No agent is ready yet. Give the pods a moment to start, then try again.".into(),
                true,
            )),
            Ok((pods, ips)) => state.capture = Some(Capture::start(conn.clone(), pods, ips, ctx.clone())),
            Err(err) => actions.push(Action::Toast(format!("Couldn't start the capture: {err:#}"), true)),
        }
    }
    if let Some(result) = task::poll(&mut state.rec_pick)
        && let Ok(Some(path)) = result
    {
        let (conn, scope, ctx2) = (conn.clone(), state.scope.clone(), ctx.clone());
        state.rec_start = Some(Task::spawn(ctx, async move {
            let (pods, ips) = agents_and_addresses(&conn, scope.as_ref()).await?;
            if pods.is_empty() {
                anyhow::bail!("No agent is ready yet. Give the pods a moment to start, then try again.");
            }
            Recording::start(conn, pods, ips, path, ctx2)
        }));
    }
    if let Some(result) = task::poll(&mut state.rec_start) {
        match result {
            Ok(recording) => state.recording = Some(recording),
            Err(err) => actions.push(Action::Toast(format!("Couldn't start recording: {err:#}"), true)),
        }
    }
}

/// The ready agents and, for a scoped capture, the addresses they should report on.
async fn agents_and_addresses(
    conn: &Arc<Connection>,
    scope: Option<&Scope>,
) -> anyhow::Result<(Vec<AgentPod>, Vec<String>)> {
    let pods = observe::agent_pods(conn).await?;
    let ips = match scope {
        None => Vec::new(),
        Some(scope) => {
            let ips = observe::resolver_when_ready(conn).await.addresses_of(scope);
            if ips.is_empty() {
                anyhow::bail!("couldn't find an address for {}. Is it running?", scope.label());
            }
            ips
        }
    };
    Ok((pods, ips))
}

fn start_capture(state: &mut NetworkState, ctx: &egui::Context, conn: &Arc<Connection>) {
    let (conn, scope) = (conn.clone(), state.scope.clone());
    state.starting = Some(Task::spawn(ctx, async move {
        agents_and_addresses(&conn, scope.as_ref()).await
    }));
}

/// A line under the toolbar for what limits the capture and what is being recorded.
fn session_line(ui: &mut egui::Ui, state: &mut NetworkState, ctx: &egui::Context, p: &Palette) {
    if state.scope.is_none() && state.recording.is_none() {
        return;
    }
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = space::S;
        if let Some(scope) = state.scope.clone() {
            super::pill(ui, &format!("Only {}", scope.label()), p.accent, p)
                .on_hover_text("The agents only report traffic of this pod or workload");
            if super::mini_close(ui, "Capture all traffic again", p) {
                state.scope = None;
                state.capture = None;
                state.shown = None;
                state.selected = None;
            }
        }
        if let Some(rec) = &state.recording {
            let st = rec.state.lock().unwrap();
            let name = rec
                .path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let text = format!(
                "Recording to {name} · {} packets · {}",
                st.packets,
                util::fmt_bytes(st.bytes as f64)
            );
            match &st.error {
                Some(err) => {
                    ui.add(egui::Label::new(RichText::new(format!("{text} · {err}")).size(12.0).color(p.error)).wrap());
                }
                None => {
                    ui.label(RichText::new(text).size(12.0).color(p.muted));
                }
            }
            ctx.request_repaint_after(Duration::from_millis(500));
        }
    });
    ui.add_space(space::XS);
}

fn install_card(
    ui: &mut egui::Ui,
    state: &mut NetworkState,
    conn: &Arc<Connection>,
    settings: &Settings,
    _status: &Status,
    p: &Palette,
) {
    let ctx = ui.ctx().clone();
    ui.vertical_centered(|ui| {
        ui.add_space((ui.available_height() * 0.12).max(16.0));
        ui.set_max_width(620.0);
        // The accent border and eyebrow make this the first thing the Network section shows.
        super::card_frame(p)
            .stroke(egui::Stroke::new(1.0, p.accent))
            .inner_margin(margin(space::XXL))
            .show(ui, |ui| {
                ui.set_width(560.0);
                ui.with_layout(Layout::top_down(Align::LEFT), |ui| {
                    ui.label(
                        RichText::new("LIVE TRAFFIC · NO SIDECARS")
                            .size(11.0)
                            .semibold()
                            .color(p.accent),
                    );
                    ui.add_space(space::XS);
                    ui.label(RichText::new("Capture network traffic").size(22.0).semibold());
                    ui.add_space(space::S);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = egui::vec2(space::XS, space::XS);
                        for feature in [
                            "HTTP & gRPC",
                            "Redis · PostgreSQL · MySQL",
                            "DNS lookups",
                            "Service map",
                            "pcap export",
                        ] {
                            super::pill(ui, feature, p.accent, p);
                        }
                    });
                    ui.add_space(space::M);
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!(
                                "Kaleido runs a small agent on each node that reads the traffic of the pods there. \
                             Nothing is added to your apps: no sidecar, no code change. The agent streams \
                             requests, database commands and DNS lookups to this window through a port-forward, \
                             and listens only on its node's loopback. Captured traffic stays in memory unless \
                             you record a pcap. Everything lives in the `{NAMESPACE}` namespace, and uninstalling \
                             deletes it."
                            ))
                            .color(p.muted),
                        )
                        .wrap(),
                    );
                    ui.add_space(space::M);
                    for line in [
                        "Runs on the node's network, with only the NET_RAW capability.",
                        "Needs permission to create a namespace and a DaemonSet.",
                        "Linux nodes only. Encrypted (TLS) traffic shows its addresses but not its content.",
                    ] {
                        ui.horizontal_top(|ui| {
                            ui.label(RichText::new("•").color(p.muted));
                            ui.add(egui::Label::new(RichText::new(line).color(p.muted)).wrap());
                        });
                    }
                    ui.add_space(space::L);
                    ui.label(RichText::new("Agent image").size(12.0).color(p.muted));
                    let default = settings.observe_image();
                    let image = state.image.get_or_insert(default);
                    super::text_field(ui, image, "ghcr.io/…/kaleido-agent:0.1.0", 520.0);
                    ui.add_space(space::S);
                    let mut redact = !state.keep_credentials;
                    super::checkbox(
                        ui,
                        &mut redact,
                        "Hide Authorization, Cookie and similar header values",
                        p,
                    );
                    state.keep_credentials = !redact;
                    ui.add_space(space::XS);
                    super::checkbox(
                        ui,
                        &mut state.decrypt_tls,
                        "Also read TLS traffic (OpenSSL), with extra privileges",
                        p,
                    );
                    super::checkbox(
                        ui,
                        &mut state.read_pods,
                        "Also read inside pods with an Istio sidecar, with extra privileges",
                        p,
                    );
                    if state.read_pods {
                        ui.add(
                            egui::Label::new(
                                RichText::new(
                                    "Steps into the network namespace of each pod that runs Envoy and reads \
                                 the plaintext between the application and its sidecar, which is how \
                                 mesh traffic becomes readable. The agents get the host's PID namespace \
                                 and the SYS_ADMIN and SYS_PTRACE capabilities.",
                                )
                                .size(12.0)
                                .color(p.warning),
                            )
                            .wrap(),
                        );
                    }
                    if state.decrypt_tls {
                        ui.add(
                            egui::Label::new(
                                RichText::new(
                                    "Hooks OpenSSL inside other containers with eBPF, so the agents run with the \
                                 host's PID namespace and the BPF, PERFMON, SYS_PTRACE and SYS_ADMIN \
                                 capabilities. Needs Linux 5.8 or newer. Programs that don't use OpenSSL \
                                 (Go, Java, Envoy) stay encrypted.",
                                )
                                .size(12.0)
                                .color(p.warning),
                            )
                            .wrap(),
                        );
                    }
                    ui.add_space(space::L);
                    let busy = state.busy.is_some();
                    if ui
                        .add_enabled(
                            !image.trim().is_empty() && !busy,
                            super::Button::new("Install agent", p).primary().icon(super::Icon::Plus),
                        )
                        .on_disabled_hover_text("Enter the agent image")
                        .clicked()
                    {
                        let opts = InstallOptions {
                            image: image.trim().to_string(),
                            redact,
                            tls: state.decrypt_tls,
                            mesh: state.read_pods,
                        };
                        let conn = conn.clone();
                        state.busy = Some((
                            "Installing the agent…",
                            Task::spawn(&ctx, async move { observe::install(conn, opts).await }),
                        ));
                    }
                });
            });
    });
}

fn toolbar(ui: &mut egui::Ui, state: &mut NetworkState, conn: &Arc<Connection>, status: &Status, p: &Palette) {
    let ctx = ui.ctx().clone();
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = space::S;
        let ready = status.desired > 0 && status.ready >= status.desired;
        let (color, text) = if ready {
            (
                p.ok,
                format!("Agent ready on {} node{}", status.ready, plural(status.ready)),
            )
        } else {
            (
                p.pending,
                format!("Agent starting · {}/{} ready", status.ready, status.desired),
            )
        };
        let mut hover = status.image.clone();
        if status.tls {
            hover.push_str(" · TLS decryption on");
        }
        if status.mesh {
            hover.push_str(" · reading inside mesh pods");
        }
        super::pill(ui, &text, color, p).on_hover_text(hover);

        if state.capture.is_some() {
            if ui
                .add(super::Button::new("Stop capture", p).icon(super::Icon::Close))
                .clicked()
            {
                state.capture = None;
                state.selected = None;
                state.shown = None;
            }
        } else {
            let starting = state.starting.is_some();
            let label = if starting { "Starting…" } else { "Start capture" };
            if ui
                .add_enabled(
                    !starting && status.ready > 0,
                    super::Button::new(label, p).primary().icon(super::Icon::Pulse),
                )
                .on_disabled_hover_text("Wait for an agent to become ready")
                .clicked()
            {
                start_capture(state, &ctx, conn);
            }
        }
        if let Some(capture) = &state.capture
            && super::tool_button(ui, "Clear", p).clicked()
        {
            capture.feed.lock().unwrap().clear();
            state.selected = None;
        }

        if state.recording.is_some() {
            if super::tool_button(ui, "Stop pcap", p).clicked() {
                state.recording = None;
            }
        } else {
            let busy = state.rec_pick.is_some() || state.rec_start.is_some();
            if ui
                .add_enabled(!busy && status.ready > 0, super::Button::new("pcap", p))
                .on_hover_text("Record the packets to a file you can open in Wireshark")
                .clicked()
            {
                let name = format!("kaleido-{}.pcap", jiff::Zoned::now().strftime("%Y%m%d-%H%M%S"));
                state.rec_pick = Some(Task::spawn(&ctx, async move {
                    let picked = rfd::AsyncFileDialog::new()
                        .set_title("Record packets to")
                        .set_file_name(name)
                        .add_filter("Packet capture", &["pcap"])
                        .save_file()
                        .await;
                    Ok(picked.map(|file| file.path().to_path_buf()))
                }));
            }
        }

        let proto = state.proto;
        super::select(ui, proto.label(), 150.0, p, |ui| {
            for option in [ProtoFilter::All, ProtoFilter::Http, ProtoFilter::Dns, ProtoFilter::Db] {
                if ui.selectable_label(proto == option, option.label()).clicked() {
                    state.proto = option;
                    ui.close();
                }
            }
        });
        super::checkbox(ui, &mut state.errors_only, "Errors only", p);

        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if state.confirm_uninstall {
                if super::danger_button(ui, "Remove agent", p).clicked() {
                    state.confirm_uninstall = false;
                    let conn = conn.clone();
                    state.busy = Some((
                        "Removing the agent…",
                        Task::spawn(&ctx, async move { observe::uninstall(conn).await }),
                    ));
                }
                if super::tool_button(ui, "Cancel", p).clicked() {
                    state.confirm_uninstall = false;
                }
                ui.label(
                    RichText::new(format!("Deletes the {NAMESPACE} namespace:"))
                        .size(12.0)
                        .color(p.muted),
                );
            } else if super::tool_button(ui, "Uninstall", p)
                .on_hover_text(format!("Remove the agent by deleting the {NAMESPACE} namespace"))
                .clicked()
            {
                state.confirm_uninstall = true;
            }
        });
    });
    ui.add_space(space::S);
}

fn plural(n: i32) -> &'static str {
    if n == 1 { "" } else { "s" }
}

/// A line under the toolbar: how much was captured, and any agent that isn't streaming.
fn node_notes(
    ui: &mut egui::Ui,
    nodes: &std::collections::BTreeMap<String, NodeState>,
    notes: &std::collections::BTreeMap<(String, String), String>,
    total: u64,
    lagged: u64,
    shown: usize,
    p: &Palette,
) {
    let capturing = nodes.values().filter(|s| **s == NodeState::Capturing).count();
    let mut line = format!(
        "{total} captured · {shown} shown · {capturing}/{} nodes capturing",
        nodes.len()
    );
    if lagged > 0 {
        line.push_str(&format!(" · {lagged} dropped (too fast to keep up)"));
    }
    ui.label(RichText::new(line).size(12.0).color(p.muted));
    // What each agent said about itself; the same for every node is said once.
    let mut said: Vec<(&String, Vec<&String>)> = Vec::new();
    let nodes_total = notes
        .keys()
        .map(|(n, _)| n)
        .collect::<std::collections::BTreeSet<_>>()
        .len();
    for ((node, _), note) in notes {
        match said.iter_mut().find(|(n, _)| *n == note) {
            Some((_, nodes)) => nodes.push(node),
            None => said.push((note, vec![node])),
        }
    }
    for (note, on) in said {
        let text = if on.len() == nodes_total {
            note.clone()
        } else {
            format!("{note} (on {} of {} nodes)", on.len(), nodes_total)
        };
        let bad = text.contains("is off");
        ui.add(
            egui::Label::new(
                RichText::new(text)
                    .size(12.0)
                    .color(if bad { p.warning } else { p.muted }),
            )
            .wrap(),
        );
    }
    for (node, state) in nodes {
        if let NodeState::Failed(why) = state {
            ui.add(egui::Label::new(RichText::new(format!("{node}: {why}")).size(12.0).color(p.error)).wrap());
        }
    }
    ui.add_space(space::S);
}

/// Whether a row passes the page's filters.
fn matches(t: &Traffic, key: &FilterKey, resolver: Option<&Resolver>) -> bool {
    if key.proto != ProtoFilter::All && ProtoFilter::of(t) != key.proto {
        return false;
    }
    if key.errors_only && !is_error(t) {
        return false;
    }
    let (client, server) = ends(t);
    // A call between two meshed workloads is read on both sides, in the caller's pod and in the
    // callee's; one view of it is enough unless both are asked for.
    if key.hide_duplicates
        && t.mesh().is_some_and(|m| m.leg == "out")
        && resolver.and_then(|r| r.named_end(t, false)).is_some_and(|n| n.meshed)
    {
        return false;
    }
    if let Some((from, to)) = &key.pair {
        let group = |e: &Endpoint, is_client: bool| {
            resolver
                .and_then(|r| r.named_end(t, is_client))
                .map_or_else(|| e.ip.clone(), |n| n.group.key())
        };
        if group(client, true) != *from || group(server, false) != *to {
            return false;
        }
    }
    if !key.namespaces.is_empty() {
        let in_scope = [true, false].iter().any(|is_client| {
            resolver
                .and_then(|r| r.named_end(t, *is_client))
                .is_some_and(|n| key.namespaces.contains(&n.namespace))
        });
        if !in_scope {
            return false;
        }
    }
    if key.search.is_empty() {
        return true;
    }
    let mut hay = String::new();
    match t {
        Traffic::Http(h) => {
            hay.push_str(&h.method);
            hay.push(' ');
            hay.push_str(&h.path);
            hay.push(' ');
            hay.push_str(h.host().unwrap_or(""));
            hay.push(' ');
            hay.push_str(&h.status.to_string());
        }
        Traffic::Dns(d) => {
            hay.push_str(&d.name);
            hay.push(' ');
            hay.push_str(&d.qtype);
        }
        Traffic::Query(q) => {
            hay.push_str(&q.protocol);
            hay.push(' ');
            hay.push_str(&q.statement);
            hay.push(' ');
            hay.push_str(q.database.as_deref().unwrap_or(""));
        }
    }
    for e in [client, server] {
        hay.push(' ');
        hay.push_str(&label(resolver, t, std::ptr::eq(e, client)).0);
    }
    hay.to_lowercase().contains(&key.search)
}

fn ends(t: &Traffic) -> (&Endpoint, &Endpoint) {
    match t {
        Traffic::Http(h) => (&h.client, &h.server),
        Traffic::Dns(d) => (&d.client, &d.server),
        Traffic::Query(q) => (&q.client, &q.server),
    }
}

fn is_error(t: &Traffic) -> bool {
    match t {
        Traffic::Http(h) => match h.grpc_status {
            Some(code) => code != 0,
            None => h.status == 0 || h.status >= 400,
        },
        Traffic::Dns(d) => d.rcode.as_deref() != Some("NOERROR"),
        Traffic::Query(q) => !q.ok,
    }
}

/// An address as a pod, service or node name when we know it, and a longer description for hover.
fn label(resolver: Option<&Resolver>, t: &Traffic, client: bool) -> (String, String) {
    let (c, s) = ends(t);
    let e = if client { c } else { s };
    match resolver.and_then(|r| r.named_end(t, client)) {
        Some(n) => {
            let scope = if n.namespace.is_empty() {
                n.name.clone()
            } else {
                format!("{}/{}", n.namespace, n.name)
            };
            let how = match t.mesh() {
                Some(m) if client && m.leg == "in" && resolver.is_some_and(|r| r.get(&e.ip).is_none()) => {
                    format!("{} {scope} · through its sidecar", n.kind)
                }
                _ => format!("{} {scope} · {}:{}", n.kind, e.ip, e.port),
            };
            let shown = if client && t.mesh().is_some_and(|m| m.leg == "in") {
                n.name.clone()
            } else {
                format!("{}:{}", n.name, e.port)
            };
            (shown, how)
        }
        None => (format!("{}:{}", e.ip, e.port), format!("{}:{}", e.ip, e.port)),
    }
}

fn cell(
    ui: &mut egui::Ui,
    t: &Arc<Traffic>,
    column: usize,
    resolver: Option<&Resolver>,
    p: &Palette,
    open: &mut Option<Arc<Traffic>>,
) {
    match column {
        0 => {
            ui.label(
                RichText::new(fmt_time(t.time_ms()))
                    .monospace()
                    .size(12.0)
                    .color(p.muted),
            );
        }
        1 | 2 => {
            let (text, hover) = label(resolver, t, column == 1);
            let known = resolver.and_then(|r| r.named_end(t, column == 1)).is_some();
            let color = if known { p.text } else { p.muted };
            ui.add(egui::Label::new(RichText::new(text).color(color)).truncate())
                .on_hover_text(hover);
        }
        3 => {
            let (text, color) = match &**t {
                Traffic::Http(h) => (method_label(h), p.accent),
                Traffic::Dns(_) => ("DNS", p.warning),
                Traffic::Query(q) => (q.operation.as_str(), DB_COLOR),
            };
            let text: String = text.chars().take(8).collect();
            super::tag(ui, &text, color, p);
        }
        4 => {
            let text = match &**t {
                Traffic::Http(h) => {
                    let scheme = if h.tls { "https://" } else { "" };
                    match h.host() {
                        Some(host) if !host.is_empty() => format!("{scheme}{host}{}", h.path),
                        _ => h.path.clone(),
                    }
                }
                Traffic::Dns(d) => format!("{} {}", d.qtype, d.name),
                Traffic::Query(q) => one_line(&q.statement),
            };
            if super::link(ui, &text, p) {
                *open = Some(t.clone());
            }
        }
        5 => match &**t {
            Traffic::Http(h) => {
                let (text, color) = status_look(h, p);
                super::pill(ui, &text, color, p);
            }
            Traffic::Dns(d) => {
                let (text, color) = match d.rcode.as_deref() {
                    Some("NOERROR") => ("NOERROR".to_string(), p.ok),
                    Some(other) => (other.to_string(), p.error),
                    None => ("no answer".to_string(), p.muted),
                };
                super::pill(ui, &text, color, p);
            }
            Traffic::Query(q) => {
                let (text, color) = if q.ok {
                    (q.result.clone(), p.ok)
                } else {
                    ("ERROR".to_string(), p.error)
                };
                super::pill(ui, &text, color, p).on_hover_text(&q.result);
            }
        },
        6 => {
            let us = match &**t {
                Traffic::Http(h) => h.latency_us,
                Traffic::Dns(d) => d.latency_us,
                Traffic::Query(q) => q.latency_us,
            };
            ui.label(RichText::new(fmt_latency(us)).color(p.muted));
        }
        _ => {
            if let Traffic::Http(h) = &**t {
                ui.label(RichText::new(util::fmt_bytes(h.response_body.size as f64)).color(p.muted));
            }
        }
    }
}

/// The colour of database rows' tags, apart from HTTP's and DNS's.
const DB_COLOR: egui::Color32 = egui::Color32::from_rgb(167, 139, 250);

/// A statement on one line, for the table.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// What the method column says: gRPC calls are all `POST`s underneath, so they say gRPC instead.
fn method_label(h: &HttpExchange) -> &str {
    if h.is_grpc() { "gRPC" } else { &h.method }
}

fn status_look(h: &HttpExchange, p: &Palette) -> (String, egui::Color32) {
    if let Some(code) = h.grpc_status {
        let color = match code {
            0 => p.ok,
            // The caller's doing: bad input, missing things, no permission, giving up.
            1 | 3 | 5 | 6 | 7 | 9 | 10 | 11 | 16 => p.warning,
            _ => p.error,
        };
        return (format!("gRPC {}", grpc_status_name(code)), color);
    }
    let color = match h.status {
        0 => p.muted,
        200..=299 => p.ok,
        300..=399 => p.accent,
        400..=499 => p.warning,
        _ => p.error,
    };
    let text = if h.status == 0 {
        "no response".to_string()
    } else if h.reason.is_empty() {
        h.status.to_string()
    } else {
        format!("{} {}", h.status, h.reason)
    };
    (text, color)
}

fn detail(ui: &mut egui::Ui, t: &Traffic, resolver: Option<&Resolver>, side: &mut Side, p: &Palette, close: &mut bool) {
    ui.horizontal(|ui| {
        match t {
            Traffic::Http(h) => {
                super::tag(ui, method_label(h), p.accent, p);
                ui.add(egui::Label::new(RichText::new(&h.path).semibold().size(15.0)).truncate());
            }
            Traffic::Dns(d) => {
                super::tag(ui, "DNS", p.warning, p);
                ui.add(egui::Label::new(RichText::new(&d.name).semibold().size(15.0)).truncate());
            }
            Traffic::Query(q) => {
                super::tag(ui, &q.operation, DB_COLOR, p);
                ui.add(egui::Label::new(RichText::new(one_line(&q.statement)).semibold().size(15.0)).truncate());
            }
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if super::icon_button(ui, super::Icon::Close, "Close", p).clicked() {
                *close = true;
            }
        });
    });
    ui.add_space(space::S);
    super::scroll_to_edge(ui, space::XL, |ui| {
        super::card_rows(ui, p, |ui| {
            super::kv(ui, "Time", fmt_time(t.time_ms()), p);
            super::kv(ui, "From", label(resolver, t, true).1, p);
            super::kv(ui, "To", label(resolver, t, false).1, p);
            match t {
                Traffic::Http(h) => {
                    super::kv(ui, "Latency", fmt_latency(h.latency_us), p);
                    let protocol = if h.is_grpc() {
                        format!("{} · gRPC", h.version)
                    } else {
                        h.version.clone()
                    };
                    super::kv(ui, "Protocol", protocol, p);
                    if h.tls {
                        super::kv(ui, "Transport", "TLS, read inside the process", p);
                    }
                    super::kv(ui, "Node", h.node.clone(), p);
                }
                Traffic::Dns(d) => {
                    super::kv(ui, "Type", d.qtype.clone(), p);
                    super::kv(ui, "Result", d.rcode.clone().unwrap_or_else(|| "no answer".into()), p);
                    super::kv(ui, "Latency", fmt_latency(d.latency_us), p);
                    super::kv(ui, "Node", d.node.clone(), p);
                }
                Traffic::Query(q) => {
                    let who = match (&q.user, &q.database) {
                        (Some(u), Some(d)) => format!("{u} on {d}"),
                        (Some(u), None) => u.clone(),
                        (None, Some(d)) => d.clone(),
                        (None, None) => "–".to_string(),
                    };
                    super::kv(ui, "Database", format!("{} · {who}", q.protocol), p);
                    super::kv(ui, "Result", q.result.clone(), p);
                    if q.tls {
                        super::kv(ui, "Transport", "TLS, read inside the process", p);
                    }
                    super::kv(ui, "Latency", fmt_latency(q.latency_us), p);
                    super::kv(ui, "Node", q.node.clone(), p);
                }
            }
        });
        ui.add_space(space::M);
        match t {
            Traffic::Http(h) => {
                ui.horizontal(|ui| {
                    if super::tab(ui, "Request", *side == Side::Request, p).clicked() {
                        *side = Side::Request;
                    }
                    let label = if h.status == 0 {
                        "Response".to_string()
                    } else if h.grpc_status.is_some() {
                        format!("Response · {}", status_look(h, p).0)
                    } else {
                        format!("Response · {}", h.status)
                    };
                    if super::tab(ui, &label, *side == Side::Response, p).clicked() {
                        *side = Side::Response;
                    }
                });
                ui.separator();
                let (headers, body) = match side {
                    Side::Request => (&h.request_headers, &h.request_body),
                    Side::Response => (&h.response_headers, &h.response_body),
                };
                if *side == Side::Response && h.status == 0 {
                    ui.label(RichText::new("No response was seen for this request.").color(p.muted));
                } else {
                    headers_grid(ui, headers, p);
                    ui.add_space(space::M);
                    body_view(ui, body, headers, p);
                }
            }
            Traffic::Query(q) => {
                super::section(ui, "Statement", p);
                ui.add(
                    egui::TextEdit::multiline(&mut q.statement.as_str())
                        .code_editor()
                        .desired_width(f32::INFINITY),
                );
            }
            Traffic::Dns(d) => {
                super::section(ui, "Answers", p);
                if d.answers.is_empty() {
                    ui.label(RichText::new("None").color(p.muted));
                }
                for answer in &d.answers {
                    ui.add(egui::Label::new(RichText::new(answer).monospace()).selectable(true));
                }
            }
        }
    });
}

fn headers_grid(ui: &mut egui::Ui, headers: &[(String, String)], p: &Palette) {
    if headers.is_empty() {
        ui.label(RichText::new("No headers").color(p.muted));
        return;
    }
    egui::Grid::new(ui.next_auto_id())
        .num_columns(2)
        .spacing([space::M, 4.0])
        .show(ui, |ui| {
            for (name, value) in headers {
                ui.label(RichText::new(name).monospace().size(12.0).color(p.muted));
                ui.add(
                    egui::Label::new(RichText::new(value).monospace().size(12.0))
                        .wrap()
                        .selectable(true),
                );
                ui.end_row();
            }
        });
}

fn body_view(ui: &mut egui::Ui, body: &Body, headers: &Headers, p: &Palette) {
    super::section(ui, "Body", p);
    if body.size == 0 {
        ui.label(RichText::new("Empty").color(p.muted));
        return;
    }
    if body.text.is_empty() {
        let kind = match HttpExchange::header(headers, "content-type") {
            Some(t) if t.starts_with("application/grpc") => "gRPC (protobuf)".to_string(),
            _ => HttpExchange::header(headers, "content-encoding")
                .unwrap_or("encoded")
                .to_string(),
        };
        ui.label(
            RichText::new(format!(
                "{} of {kind} data, not shown",
                util::fmt_bytes(body.size as f64)
            ))
            .color(p.muted),
        );
        return;
    }
    let text = pretty(&body.text, body.truncated);
    ui.add(
        egui::TextEdit::multiline(&mut text.as_str())
            .code_editor()
            .desired_width(f32::INFINITY),
    );
    if body.truncated {
        ui.label(
            RichText::new(format!(
                "Showing the first {} of {}",
                util::fmt_bytes(body.text.len() as f64),
                util::fmt_bytes(body.size as f64)
            ))
            .size(12.0)
            .color(p.muted),
        );
    }
}

/// JSON bodies are indented; anything else (or JSON that was cut off) is shown as it came.
fn pretty(text: &str, truncated: bool) -> String {
    if !truncated
        && let Ok(value) = serde_json::from_str::<serde_json::Value>(text)
        && let Ok(out) = serde_json::to_string_pretty(&value)
    {
        return out;
    }
    text.to_string()
}

/// Wall-clock time with milliseconds, in the computer's time zone (UTC in demo mode, so its
/// screenshots don't depend on where they are taken).
pub fn fmt_time(ms: u64) -> String {
    let ts = jiff::Timestamp::from_millisecond(ms as i64).unwrap_or(jiff::Timestamp::UNIX_EPOCH);
    let zone = if util::is_frozen() {
        jiff::tz::TimeZone::UTC
    } else {
        jiff::tz::TimeZone::system()
    };
    ts.to_zoned(zone).strftime("%H:%M:%S%.3f").to_string()
}

pub fn fmt_latency(us: u64) -> String {
    match us {
        0 => "–".into(),
        u if u < 1_000 => format!("{u}µs"),
        u if u < 1_000_000 => format!("{:.1}ms", u as f64 / 1_000.0),
        u => format!("{:.2}s", u as f64 / 1_000_000.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latency_is_shown_in_the_unit_that_fits() {
        assert_eq!(fmt_latency(0), "–");
        assert_eq!(fmt_latency(850), "850µs");
        assert_eq!(fmt_latency(12_340), "12.3ms");
        assert_eq!(fmt_latency(2_500_000), "2.50s");
    }

    #[test]
    fn times_show_milliseconds() {
        let text = fmt_time(1_700_000_000_123);
        assert_eq!(text.len(), "12:34:56.789".len(), "{text}");
        assert!(text.ends_with(".123"), "{text}");
    }

    #[test]
    fn json_bodies_are_indented_and_cut_off_ones_are_left_alone() {
        assert_eq!(pretty(r#"{"a":1}"#, false), "{\n  \"a\": 1\n}");
        assert_eq!(pretty(r#"{"a":"#, true), r#"{"a":"#);
        assert_eq!(pretty("plain", false), "plain");
    }
}
