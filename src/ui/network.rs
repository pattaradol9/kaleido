//! The Traffic page: installs Kaleido's agent in the cluster and shows the HTTP and DNS traffic
//! it captures, live.

mod web;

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
use crate::k8s::traffic_query::{self, End, Field, ParseError, Query, Row, Suggestions};
use crate::k8s::util;
use crate::settings::Settings;
use crate::task::{self, Task};
use crate::theme::Palette;
use crate::theme::Weight as _;

/// How often the agent's rollout is checked while it isn't fully ready.
const STATUS_POLL: Duration = Duration::from_secs(2);

/// How long an uninstall is waited on before the page shows whatever the cluster still says.
const REMOVAL_WAIT: Duration = Duration::from_secs(120);

/// Align the labels, flexible inputs and trailing actions across the capture card.
const HEADER_LABEL_WIDTH: f32 = 112.0;
const HEADER_ACTION_WIDTH: f32 = 120.0;

fn header_label(ui: &mut egui::Ui, label: &str, color: egui::Color32) -> egui::Response {
    ui.allocate_ui_with_layout(
        egui::vec2(HEADER_LABEL_WIDTH, super::size::CONTROL),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.set_min_width(HEADER_LABEL_WIDTH);
            ui.label(RichText::new(label).semibold().color(color))
        },
    )
    .inner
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
#[derive(Default, PartialEq)]
struct FilterKey {
    feed: u64,
    resolver: u64,
    /// The query in force, as typed.
    query: String,
    /// The second, for queries about how long ago something happened.
    clock: u64,
    /// Leave out the caller's view of a call between meshed workloads (the callee's shows it).
    hide_duplicates: bool,
    /// Keep only requests from outside the cluster.
    inbound: bool,
    /// Only the requests of one line of the map: the keys of the caller and the callee.
    pair: Option<(String, String)>,
}

#[derive(Clone, Copy)]
enum AgentAction {
    Install,
    Upgrade,
    Uninstall,
}

impl AgentAction {
    fn progress(self) -> &'static str {
        match self {
            Self::Install => "Installing the agent…",
            Self::Upgrade => "Upgrading the agent…",
            Self::Uninstall => "Removing the agent…",
        }
    }
}

#[derive(Default)]
pub struct NetworkState {
    status: Option<Result<Status, String>>,
    status_task: Option<Task<Status>>,
    status_at: Option<Instant>,
    busy: Option<(AgentAction, Task<()>)>,
    /// When an uninstall was accepted. The agent's DaemonSet outlives that call for a moment, so
    /// the status is read again until it is gone, instead of taking the first answer for good.
    removing: Option<Instant>,
    starting: Option<Task<(Vec<AgentPod>, Vec<String>)>>,
    /// What the capture is limited to, if anything.
    scope: Option<Scope>,
    /// Start a capture as soon as the agent is known to be ready (set by "Capture traffic").
    want_start: bool,
    recording: Option<Recording>,
    rec_pick: Option<Task<Option<PathBuf>>>,
    rec_start: Option<Task<Recording>>,
    capture: Option<Capture>,
    /// Last capture's rows remain visible after its live session is paused.
    feed: Option<Arc<std::sync::Mutex<observe::Feed>>>,
    /// Edits in the install form; `None` until the user changes them.
    image: Option<String>,
    keep_credentials: bool,
    /// Install the agent with TLS decryption.
    decrypt_tls: bool,
    /// Install the agent so it reads inside pods with a mesh sidecar.
    read_pods: bool,
    manage: bool,
    agent_list: Option<Result<Vec<observe::AgentInfo>, String>>,
    agent_task: Option<Task<Vec<observe::AgentInfo>>>,
    target_image: String,
    confirm_upgrade: bool,
    last_missed: u64,
    confirm_uninstall: bool,
    selected: Option<Arc<Traffic>>,
    side: Side,
    /// What is typed in the query bar.
    query: String,
    /// The last query that could be read, which is the one the list is filtered by.
    active: Query,
    /// The text `active` was made from.
    active_text: String,
    /// The text the bar was last read from.
    parsed_text: String,
    query_error: Option<ParseError>,
    /// Natural language request for the BYOK traffic query helper.
    ai_question: String,
    ai_task: Option<Task<String>>,
    ai_proposal: Option<String>,
    ai_error: Option<String>,
    /// Guided filter builder state.
    filter_builder_open: bool,
    filter_builder_field: usize,
    filter_builder_match: usize,
    filter_builder_value: String,
    /// Where the caret was in the query bar, in characters.
    caret: usize,
    /// The suggestion picked with the arrow keys.
    suggest_pick: Option<usize>,
    /// Where the list of suggestions was drawn, so a click on it isn't taken as leaving the bar.
    suggest_area: Option<egui::Rect>,
    /// The text and caret for which Escape closed the suggestions.
    suggest_closed: Option<(String, usize)>,
    /// Show both sidecar views of a call between meshed workloads.
    both_legs: bool,
    /// Keep only requests from outside the cluster; in-cluster calls are hidden.
    inbound_only: bool,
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
        let feed = capture.as_ref().map(|capture| capture.feed.clone());
        Self {
            status: Some(Ok(status)),
            capture,
            feed,
            fixed: true,
            ..Default::default()
        }
    }

    /// An installed agent with traffic already captured.
    pub fn demo(capture: Capture, status: Status) -> Self {
        Self::fixed(status, Some(capture))
    }

    /// The capture state visible to local MCP clients.
    pub fn mcp_status(&self) -> serde_json::Value {
        let rows = self.feed.as_ref().map(|feed| feed.lock().unwrap().rows.len());
        let installed = self
            .status
            .as_ref()
            .and_then(|status| status.as_ref().ok())
            .map(|status| status.installed);
        serde_json::json!({"installed":installed,"capturing":self.capture.is_some(),"rows":rows,"scope":self.scope.as_ref().map(Scope::label)})
    }

    /// Answers a traffic request without changing the capture or the page's filters.
    pub fn mcp_traffic(
        &self,
        conn: &Connection,
        tool: &str,
        args: &serde_json::Value,
        reveal: bool,
    ) -> anyhow::Result<serde_json::Value> {
        let capture = self
            .capture
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("start a traffic capture in Kaleido first"))?;
        let feed = capture
            .feed
            .lock()
            .map_err(|_| anyhow::anyhow!("traffic feed unavailable"))?;
        let rows: Vec<Arc<Traffic>> = feed
            .rows
            .iter()
            .rev()
            .map(|item| {
                let mut row = (**item).clone();
                if !reveal && let Traffic::Http(http) = &mut row {
                    for (name, value) in http.request_headers.iter_mut().chain(http.response_headers.iter_mut()) {
                        if ["authorization", "cookie", "set-cookie"]
                            .iter()
                            .any(|s| name.eq_ignore_ascii_case(s))
                        {
                            *value = "[REDACTED]".into();
                        }
                    }
                }
                Arc::new(row)
            })
            .collect();
        drop(feed);
        let resolver = Resolver::build(conn);
        if tool == "kaleido_get_traffic_exchange" {
            let id = args["id"]
                .as_u64()
                .ok_or_else(|| anyhow::anyhow!("exchange id is required"))?;
            let row = rows
                .iter()
                .find(|row| row.id() == id)
                .ok_or_else(|| anyhow::anyhow!("exchange not found"))?;
            return traffic_value(row);
        }
        if tool == "kaleido_service_map" {
            let graph = service_map::build(&rows, Some(&resolver), args["include_dns"].as_bool().unwrap_or(false));
            let truncated = graph.edges.len() > 100;
            let edges: Vec<_> = graph.edges.iter().take(100).map(|edge| serde_json::json!({
                "from":graph.nodes[edge.from].key,"to":graph.nodes[edge.to].key,
                "requests":edge.requests,"errors":edge.errors,"error_rate":edge.error_rate(),"average_latency_us":edge.average_us(),"p95_latency_us":edge.percentile_us(95)
            })).collect();
            return Ok(serde_json::json!({"edges":edges,"truncated":truncated}));
        }
        let text = args["query"].as_str().unwrap_or("");
        let query = Query::parse(text).map_err(|err| anyhow::anyhow!("invalid traffic query: {}", err.message))?;
        let limit = args["limit"].as_u64().unwrap_or(100).clamp(1, 2000) as usize;
        let now = now_ms().max(0) as u64;
        let matching: Vec<_> = rows
            .iter()
            .filter(|row| {
                let src = end_of(Some(&resolver), row, true);
                let dst = end_of(Some(&resolver), row, false);
                query.matches(&Row {
                    traffic: row,
                    src: &src,
                    dst: &dst,
                    now_ms: now,
                })
            })
            .collect();
        let truncated = matching.len() > limit;
        let items = matching
            .into_iter()
            .take(limit)
            .map(|row| traffic_value(row))
            .collect::<anyhow::Result<Vec<_>>>()?;
        Ok(serde_json::json!({"items":items,"truncated":truncated}))
    }

    /// Limits the capture to a pod or workload and starts it once the agent is ready: what the
    /// "Capture traffic" action of a pod or workload does.
    pub fn capture_scope(&mut self, scope: Scope) {
        self.scope = Some(scope);
        self.capture = None;
        self.feed = None;
        self.starting = None;
        self.shown = None;
        self.selected = None;
        self.pair = None;
        self.view = View::List;
        self.want_start = true;
    }

    /// Reads the query bar's text. The list keeps the last query that could be read, and the
    /// bar says what is wrong with the one that couldn't.
    fn reparse(&mut self) {
        self.parsed_text = self.query.clone();
        match Query::parse(&self.query) {
            Ok(query) => {
                self.active = query;
                self.active_text = self.query.trim().to_string();
                self.query_error = None;
            }
            Err(error) => self.query_error = Some(error),
        }
    }

    /// Filters the list by this query, as if it had been typed in the bar.
    pub fn set_query(&mut self, text: &str) {
        self.query = text.to_string();
        self.caret = text.chars().count();
        self.reparse();
    }

    /// What is typed in the query bar.
    pub fn query_text(&self) -> &str {
        &self.query
    }

    /// What is wrong with the text in the query bar, when it can't be read.
    pub fn query_problem(&self) -> Option<&str> {
        self.query_error.as_ref().map(|e| e.message.as_str())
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

fn traffic_value(row: &Traffic) -> anyhow::Result<serde_json::Value> {
    Ok(match row {
        Traffic::Http(value) => serde_json::json!({"type":"http","exchange":value}),
        Traffic::Dns(value) => serde_json::json!({"type":"dns","exchange":value}),
        Traffic::Query(value) => serde_json::json!({"type":"query","exchange":value}),
    })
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
    let ClusterView { network: state, .. } = view;

    poll(state, &ctx, conn, actions);
    if !state.fixed && state.busy.is_none() {
        if state.removing.is_some_and(|since| since.elapsed() >= REMOVAL_WAIT) {
            state.removing = None;
        }
        let waiting =
            state.manage || state.removing.is_some() || matches!(&state.status, Some(Ok(s)) if s.rolling_out());
        let due = state.status_at.is_none_or(|at| waiting && at.elapsed() >= STATUS_POLL);
        if state.status_task.is_none() && (state.status.is_none() || due) {
            refresh_status(state, &ctx, conn);
            if state.manage && state.agent_task.is_none() {
                let conn = conn.clone();
                state.agent_task = Some(Task::spawn(&ctx, async move { observe::agents(&conn).await }));
            }
        }
        if waiting {
            ctx.request_repaint_after(STATUS_POLL);
        }
    }

    if let Some((label, _)) = &state.busy {
        centered(ui, |ui| {
            ui.add(egui::Spinner::new());
            ui.add_space(space::S);
            ui.label(RichText::new(label.progress()).color(p.muted));
        });
        return;
    }
    let status = match &state.status {
        None => {
            super::page_loading(ui, p);
            return;
        }
        Some(Err(err)) => {
            if super::page_error(
                ui,
                "Couldn't check for the traffic agent",
                "Check the cluster connection and your access to the agent.",
                err,
                super::Icon::Network,
                true,
                p,
            ) {
                state.status = None;
            }
            return;
        }
        Some(Ok(status)) => status.clone(),
    };

    if !status.installed {
        state.manage = false;
        state.confirm_upgrade = false;
        state.want_start = false;
        state.removing = None;
        install_card(ui, state, conn, settings, &status, p);
        return;
    }
    if state.removing.is_some() {
        // Uninstalled, but the cluster has not let go of the DaemonSet yet.
        centered(ui, |ui| {
            ui.add(egui::Spinner::new());
            ui.add_space(space::S);
            ui.label(RichText::new("Removing the agent…").color(p.muted));
        });
        return;
    }
    if state.manage {
        manage_agents(ui, state, conn, &status, settings, p);
        return;
    }
    if state.want_start && status.ready > 0 && state.capture.is_none() && state.starting.is_none() {
        state.want_start = false;
        start_capture(state, &ctx, conn);
    }
    super::card(ui, p, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = space::S;
        toolbar(ui, state, conn, &status, settings, p);
        ui.separator();
        query_bar(ui, state, settings, p);
    });
    // With the line gap the ui adds after it, this makes the block's gap below one `space::M`.
    ui.add_space(space::M - ui.spacing().item_spacing.y);
    session_line(ui, state, &ctx, p);

    let Some(feed) = &state.feed else {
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
        let feed = feed.lock().unwrap();
        (
            FilterKey {
                feed: feed.revision,
                resolver: revision,
                query: state.active_text.clone(),
                clock: if state.active.uses_time() {
                    (now_ms() / 1000) as u64
                } else {
                    0
                },
                hide_duplicates: !state.both_legs,
                inbound: state.inbound_only,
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
        let feed = feed.lock().unwrap();
        let rows: Vec<Arc<Traffic>> = feed
            .rows
            .iter()
            .rev()
            .filter(|t| matches(t, &key, &state.active, resolver))
            .cloned()
            .collect();
        drop(feed);
        state.shown = Some((key, rows));
    }
    let rows = state.shown.as_ref().map(|(_, r)| r.as_slice()).unwrap_or(&[]);

    let attention = notes.values().any(|note| note.contains("is off"));
    let mut details = egui::collapsing_header::CollapsingState::load_with_default_open(
        ui.ctx(),
        ui.make_persistent_id("traffic-agent-details"),
        attention,
    );
    let capturing = nodes.values().filter(|s| **s == NodeState::Capturing).count();
    let warning = if attention { "Agent attention needed · " } else { "" };
    let summary = format!(
        "{warning}{total} captured · {} shown · {capturing}/{} nodes capturing",
        rows.len(),
        nodes.len()
    );
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(space::S, space::XS);
        for (view, label) in [(View::List, "List"), (View::Map, "Map")] {
            if super::tab(ui, label, state.view == view, p).clicked() {
                state.view = view;
            }
        }
        ui.separator();
        super::checkbox(ui, &mut state.inbound_only, "Inbound only", p).on_hover_text(
            "Show only traffic from outside the cluster. Requests between in-cluster workloads \
             — health checks, DNS lookups and pod-to-pod calls — are hidden.",
        );
        if notes.keys().any(|(_, topic)| topic == "Sidecars") {
            ui.add_space(space::XS);
            super::checkbox(ui, &mut state.both_legs, "Both sidecar views", p).on_hover_text(
                "A call between two meshed workloads is read in the caller's pod and in the callee's. Showing one is enough; tick this to see both.",
            );
        }
        if state.view == View::Map {
            ui.add_space(space::XS);
            let before = state.include_dns;
            super::checkbox(ui, &mut state.include_dns, "Include DNS lookups", p);
            if before != state.include_dns {
                state.graph = None;
            }
        } else if let Some((from, to)) = state.pair.clone() {
            ui.add_space(space::XS);
            super::pill(ui, &format!("{from} → {to}"), p.accent, p);
            if super::mini_close(ui, "Show all traffic again", p) {
                state.pair = None;
            }
        }
        let summary = ui.painter().layout_no_wrap(summary, egui::FontId::proportional(super::text::S), if attention { p.warning } else { p.muted });
        let button_space = if notes.is_empty() { 0.0 } else { HEADER_ACTION_WIDTH + space::S };
        if ui.available_size_before_wrap().x < summary.size().x + button_space + space::L {
            ui.end_row();
            ui.set_row_height(super::size::CONTROL);
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if !notes.is_empty() && ui.add(super::Button::new("Agent details", p).min_width(HEADER_ACTION_WIDTH)).clicked() {
                details.toggle(ui);
            }
            ui.add(egui::Label::new(summary).truncate());
        });
    });
    if !notes.is_empty() {
        details.show_body_unindented(ui, |ui| agent_notes(ui, &notes, p));
    }
    if lagged > 0 {
        ui.label(
            RichText::new(format!("{lagged} dropped (too fast to keep up)"))
                .size(super::text::S)
                .color(p.warning),
        );
    }
    for (node, state) in &nodes {
        if let NodeState::Failed(why) = state {
            ui.add(
                egui::Label::new(
                    RichText::new(format!("{node}: {why}"))
                        .size(super::text::S)
                        .color(p.error),
                )
                .wrap(),
            );
        }
    }
    ui.add_space(space::M - ui.spacing().item_spacing.y);

    if let Some(selected) = state.selected.clone() {
        let mut close = false;
        let area = ctx
            .data(|d| d.get_temp::<egui::Rect>(super::details::page_area_id()))
            .unwrap_or(ui.max_rect());
        super::details::shell(&ctx, area, egui::Id::unique("traffic-detail"), p, |ui| {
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
            ("Nothing matches", "Change the query to see the captured traffic.")
        };
        super::empty(ui, title, detail, p);
        return;
    }
    // Keep enough room for timestamps and source addresses when Path has to shrink.
    let narrow = ui.available_width() < 820.0;
    let headers = [
        ("Time", Some(if narrow { 96.0 } else { 112.0 })),
        ("From IP Address", Some(if narrow { 120.0 } else { 144.0 })),
        ("Method", Some(if narrow { 64.0 } else { 80.0 })),
        ("Path", None),
        ("Status", Some(if narrow { 104.0 } else { 168.0 })),
        ("Latency", Some(if narrow { 68.0 } else { 88.0 })),
        ("Size", Some(if narrow { 52.0 } else { 72.0 })),
    ];
    let mut open = None;
    let mut add_term = None;
    super::scroll_to_edge(ui, space::XL, |ui| {
        super::card(ui, p, |ui| {
            super::data_table(ui, "traffic", &headers, rows.len(), p, |ui, row, column| {
                let t = &rows[row];
                cell(ui, t, column, p, &mut open, &mut add_term);
            });
        });
    });
    if let Some(t) = open {
        state.selected = Some(t);
        state.side = Side::Request;
    }
    if let Some(term) = add_term {
        add_to_query(&mut state.query, &term);
        state.caret = state.query.chars().count();
        state.reparse();
    }
}

/// Quick filters: the label, and the term each one adds to the query.
const CHIPS: [(&str, &str); 9] = [
    ("Errors", "error:true"),
    ("5xx", "status:5xx"),
    ("4xx", "status:4xx"),
    ("Slow", "latency:>500ms"),
    ("HTTP", "proto:http"),
    ("gRPC", "proto:grpc"),
    ("DNS", "proto:dns"),
    ("Databases", "proto:db"),
    ("Last 5 min", "age:<5m"),
];

/// Queries the syntax help offers to try: what it finds, and the query.
const EXAMPLES: [(&str, &str); 11] = [
    ("Failed calls", "error:true"),
    ("Server errors from one service", "status:5xx dst:payments"),
    ("Slow calls", "latency:>500ms"),
    ("Writes that failed", "method:POST,PUT,DELETE status:>=400"),
    ("Calls from one namespace to another", "src.ns:shop dst.ns:billing"),
    ("Everything but health checks", "-path:/health* -path:/ready*"),
    ("Requests carrying a header", "header:authorization"),
    ("JSON that mentions an id", "res.body:order_id"),
    ("Slow queries on a table", "sql:*orders* latency:>100ms"),
    ("gRPC failures in the last minute", "proto:grpc grpc:>0 age:<1m"),
    ("Traffic to a service", "service:checkout"),
];

/// Adds a term to the end of a query.
fn add_to_query(query: &mut String, term: &str) {
    let trimmed = query.trim_end();
    *query = if trimmed.is_empty() {
        term.to_string()
    } else {
        format!("{trimmed} {term}")
    };
}

/// Whether the query holds this term as a word of its own.
fn term_position(query: &str, term: &str) -> Option<usize> {
    query.match_indices(term).map(|(i, _)| i).find(|&i| {
        let before = query[..i].chars().next_back();
        let after = query[i + term.len()..].chars().next();
        before.is_none_or(char::is_whitespace) && after.is_none_or(char::is_whitespace)
    })
}

/// Adds the term, or takes it out when the query already holds it.
fn toggle_term(query: &mut String, term: &str) {
    match term_position(query, term) {
        Some(at) => {
            query.replace_range(at..at + term.len(), "");
            *query = query.split("  ").collect::<Vec<_>>().join(" ").trim().to_string();
        }
        None => add_to_query(query, term),
    }
}

/// Values for a field that only the capture knows: the names at either end, namespaces, hosts.
fn dynamic_values(
    feed: Option<&Arc<std::sync::Mutex<observe::Feed>>>,
    resolver: Option<&Resolver>,
    field: Field,
) -> Vec<String> {
    let Some(feed) = feed else { return Vec::new() };
    let feed = feed.lock().unwrap();
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    fn add(out: &mut Vec<String>, seen: &mut std::collections::HashSet<String>, v: String) {
        if !v.is_empty() && seen.insert(v.clone()) {
            out.push(v);
        }
    }
    if field == Field::Node {
        feed.nodes.keys().for_each(|n| add(&mut out, &mut seen, n.clone()));
        return out;
    }
    for t in feed.rows.iter().rev().take(2000) {
        match field {
            Field::Src => add(&mut out, &mut seen, label(resolver, t, true).0),
            Field::Dst => add(&mut out, &mut seen, label(resolver, t, false).0),
            Field::Service => {
                for client in [true, false] {
                    if let Some(named) = resolver.and_then(|r| r.named_end(t, client))
                        && named.kind.eq_ignore_ascii_case("service")
                    {
                        let name = if named.namespace.is_empty() {
                            named.name
                        } else {
                            format!("{}/{}", named.namespace, named.name)
                        };
                        add(&mut out, &mut seen, name);
                    }
                }
            }
            Field::Ns | Field::SrcNs | Field::DstNs => {
                for (client, wanted) in [(true, field != Field::DstNs), (false, field != Field::SrcNs)] {
                    if wanted && let Some(n) = resolver.and_then(|r| r.named_end(t, client)) {
                        add(&mut out, &mut seen, n.namespace);
                    }
                }
            }
            Field::Host => {
                if let Traffic::Http(h) = &**t {
                    add(&mut out, &mut seen, h.host().unwrap_or("").to_string());
                }
            }
            Field::Dns => {
                if let Traffic::Dns(d) = &**t {
                    add(&mut out, &mut seen, d.name.clone());
                }
            }
            _ => return out,
        }
        if out.len() >= 60 {
            break;
        }
    }
    out
}

/// The query field: a magnifier, the text in a monospace font, and a button that clears it.
fn query_field(
    ui: &mut egui::Ui,
    text: &mut String,
    width: f32,
    id: egui::Id,
    completion_open: bool,
    hint: &str,
    p: &Palette,
) -> (egui::text_edit::TextEditOutput, egui::Rect) {
    super::search_edit(ui, text, hint, width, p, |edit| {
        edit.id(id)
            .event_filter(egui::EventFilter {
                tab: completion_open,
                horizontal_arrows: true,
                vertical_arrows: true,
                escape: completion_open,
            })
            .font(egui::TextStyle::Monospace)
    })
}

/// The query bar under the capture controls: a field that takes the page's query language, the
/// quick filters, and a help that lists what can be asked.
fn query_bar(ui: &mut egui::Ui, state: &mut NetworkState, settings: &Settings, p: &Palette) {
    use egui::{Key, Modifiers};
    let ctx = ui.ctx().clone();
    let id = egui::Id::unique("traffic-query");
    let resolver = state.resolver.take();
    let feed = state.feed.clone();

    // What to suggest follows the text and the caret as the last frame left them. Clicking a
    // suggestion takes the focus off the field before the click lands, so the list also stays
    // while the pointer is over it.
    let focused = ctx.memory(|m| m.has_focus(id));
    let over_list = state
        .suggest_area
        .zip(ctx.input(|i| i.pointer.hover_pos()))
        .is_some_and(|(area, pos)| area.contains(pos));
    if focused && ctx.input_mut(|i| i.consume_key(Modifiers::CTRL, Key::Space)) {
        state.suggest_closed = None;
    }
    let closed = state
        .suggest_closed
        .as_ref()
        .is_some_and(|(text, caret)| *text == state.query && *caret == state.caret);
    let mut suggestions = Suggestions::default();
    if (focused || over_list) && !closed {
        suggestions = traffic_query::suggest(&state.query, state.caret, &|f| {
            dynamic_values(feed.as_ref(), resolver.as_ref().map(|(_, r)| r), f)
        });
    }
    let count = suggestions.items.len();
    if count > 0 && state.suggest_pick.is_none_or(|i| i >= count) {
        state.suggest_pick = Some(0);
    } else if count == 0 {
        state.suggest_pick = None;
    }
    let mut accept = None;
    if focused && count > 0 {
        let mut escaped = false;
        ctx.input_mut(|i| {
            if i.consume_key(Modifiers::NONE, Key::ArrowDown) {
                state.suggest_pick = Some(state.suggest_pick.map_or(0, |n| (n + 1) % count));
            }
            if i.consume_key(Modifiers::NONE, Key::ArrowUp) {
                state.suggest_pick = Some(state.suggest_pick.map_or(count - 1, |n| (n + count - 1) % count));
            }
            if i.consume_key(Modifiers::NONE, Key::Tab) {
                accept = Some(state.suggest_pick.unwrap_or(0));
            }
            if state.suggest_pick.is_some() && i.consume_key(Modifiers::NONE, Key::Enter) {
                accept = state.suggest_pick;
            }
            escaped = i.consume_key(Modifiers::NONE, Key::Escape);
        });
        if escaped {
            state.suggest_closed = Some((state.query.clone(), state.caret));
            suggestions = Suggestions::default();
        }
    }

    let mut field_rect = egui::Rect::NOTHING;
    let mut example = None;
    super::control_row(ui, |ui| {
        ui.spacing_mut().item_spacing.x = space::S;
        header_label(ui, "Filter traffic", p.text).on_hover_text("Ctrl+Space for suggestions");
        // Right to left: the button sits against the edge, and the field takes what is left.
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            syntax_help(ui, &mut example, p);
            let (out, rect) = query_field(
                ui,
                &mut state.query,
                ui.available_width().max(super::width::SEARCH_NARROW_MIN),
                id,
                !suggestions.items.is_empty(),
                "Query the traffic… e.g. status:5xx service:checkout   ·   Ctrl+Space for suggestions",
                p,
            );
            field_rect = rect;
            if out.response.has_focus()
                && let Some(range) = out.cursor_range
            {
                state.caret = range.primary.index.into();
            }
        });
    });

    super::control_row(ui, |ui| {
        ui.spacing_mut().item_spacing.x = space::S;
        header_label(ui, "Quick filters", p.muted);
        let available = ui.available_width() - HEADER_ACTION_WIDTH - space::S;
        ui.allocate_ui_with_layout(
            egui::vec2(available, super::size::CONTROL),
            Layout::left_to_right(Align::Center).with_main_wrap(true),
            |ui| {
                ui.set_min_width(available);
                ui.spacing_mut().item_spacing = egui::vec2(space::S, space::XS);
                for (label, term) in CHIPS {
                    let on = term_position(&state.query, term).is_some();
                    if chip(ui, label, on, p).on_hover_text(term).clicked() {
                        toggle_term(&mut state.query, term);
                        state.caret = state.query.chars().count();
                        state.reparse();
                    }
                }
            },
        );
        if ui
            .add(
                super::Button::new("Build filter", p)
                    .icon(super::Icon::Sliders)
                    .min_width(HEADER_ACTION_WIDTH),
            )
            .on_hover_text("Choose a field and value; Kaleido writes the term for you")
            .clicked()
        {
            state.filter_builder_open = !state.filter_builder_open;
        }
    });
    if state.filter_builder_open {
        let field_help = traffic_query::FIELDS
            .get(state.filter_builder_field)
            .map(|field| field.help)
            .unwrap_or("Choose a field to filter by.");
        egui::Frame::new()
            .fill(p.panel)
            .stroke(egui::Stroke::new(1.0, p.border))
            .corner_radius(super::radius::L)
            .inner_margin(super::margin(space::L))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    super::glyph::show(ui, super::Icon::Sliders, 16.0, p.accent);
                    ui.vertical(|ui| {
                        ui.label(RichText::new("Add a condition").semibold().color(p.text));
                        ui.label(
                            RichText::new("New conditions are combined with AND")
                                .size(11.0)
                                .color(p.muted),
                        );
                    });
                });
                ui.add_space(space::S);
                ui.separator();
                ui.add_space(space::S);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = space::M;
                    let fields = traffic_query::FIELDS;
                    if state.filter_builder_field >= fields.len() {
                        state.filter_builder_field = 0;
                    }
                    ui.vertical(|ui| {
                        ui.label(RichText::new("FIELD").size(super::text::XS).semibold().color(p.muted));
                        ui.push_id("traffic-filter-field", |ui| {
                            super::select(ui, fields[state.filter_builder_field].name, 136.0, p, |ui| {
                                egui::ScrollArea::vertical().max_height(280.0).show(ui, |ui| {
                                    for (index, field) in fields.iter().enumerate() {
                                        if ui
                                            .selectable_label(state.filter_builder_field == index, field.name)
                                            .on_hover_text(field.help)
                                            .clicked()
                                        {
                                            state.filter_builder_field = index;
                                            ui.close();
                                        }
                                    }
                                });
                            });
                        });
                    });
                    ui.vertical(|ui| {
                        ui.label(RichText::new("MATCH").size(super::text::XS).semibold().color(p.muted));
                        const MATCHES: [&str; 4] = ["contains", "exactly", "greater than", "less than"];
                        ui.push_id("traffic-filter-match", |ui| {
                            super::select(ui, MATCHES[state.filter_builder_match.min(3)], 136.0, p, |ui| {
                                for (index, label) in MATCHES.iter().enumerate() {
                                    if ui
                                        .selectable_label(state.filter_builder_match == index, *label)
                                        .clicked()
                                    {
                                        state.filter_builder_match = index;
                                        ui.close();
                                    }
                                }
                            });
                        });
                    });
                    let input_width = (ui.available_size_before_wrap().x - HEADER_ACTION_WIDTH - space::M)
                        .max(super::width::SEARCH_NARROW_MIN);
                    ui.vertical(|ui| {
                        ui.label(RichText::new("VALUE").size(super::text::XS).semibold().color(p.muted));
                        ui.add_sized(
                            [input_width, super::size::CONTROL],
                            super::text_edit(&mut state.filter_builder_value, "Type a value…", input_width),
                        );
                    });
                    let valid = !state.filter_builder_value.trim().is_empty();
                    ui.vertical(|ui| {
                        ui.label(" ");
                        if ui
                            .add_enabled(
                                valid,
                                super::Button::new("Add condition", p)
                                    .primary()
                                    .min_width(HEADER_ACTION_WIDTH),
                            )
                            .clicked()
                        {
                            let name = fields[state.filter_builder_field].name;
                            let value = state.filter_builder_value.trim();
                            let value = if value.chars().any(char::is_whitespace) {
                                format!("\"{}\"", value.replace('"', "\\\""))
                            } else {
                                value.to_string()
                            };
                            let operator = match state.filter_builder_match {
                                1 => "=",
                                2 => ">",
                                3 => "<",
                                _ => "",
                            };
                            let term = format!("{name}:{operator}{value}");
                            if !state.query.trim().is_empty() {
                                state.query.push(' ');
                            }
                            state.query.push_str(&term);
                            state.caret = state.query.chars().count();
                            state.filter_builder_value.clear();
                            state.reparse();
                        }
                    });
                });
                ui.add_space(space::XS);
                ui.label(RichText::new(field_help).size(11.0).color(p.muted));
            });
    }

    // The list of suggestions, under the field.
    state.suggest_area = None;
    let mut clicked = None;
    if !suggestions.items.is_empty() && field_rect.is_positive() {
        let list = egui::Area::new(id.with("suggestions"))
            .order(egui::Order::Foreground)
            .fixed_pos(field_rect.left_bottom() + egui::vec2(0.0, space::XS))
            .show(&ctx, |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_width(field_rect.width().min(620.0));
                    ui.spacing_mut().item_spacing.y = 0.0;
                    ui.label(RichText::new("Suggestions").size(11.0).color(p.muted));
                    ui.add_space(space::XS);
                    for (i, item) in suggestions.items.iter().enumerate() {
                        let (rect, response) =
                            ui.allocate_exact_size(egui::vec2(ui.available_width(), 24.0), egui::Sense::click());
                        response.widget_info(|| {
                            egui::WidgetInfo::labeled(egui::Role::Button, true, format!("Suggestion {}", item.insert))
                        });
                        let lit = state.suggest_pick == Some(i) || response.hovered();
                        if lit {
                            ui.painter()
                                .rect_filled(rect, super::radius::S, p.tint(p.text, p.panel, 0.08));
                        }
                        let font = egui::FontId::monospace(13.0);
                        let galley = ui.painter().layout_no_wrap(item.insert.clone(), font, p.text);
                        let width = galley.size().x;
                        ui.painter().galley(
                            egui::pos2(rect.left() + space::S, rect.center().y - galley.size().y / 2.0),
                            galley,
                            p.text,
                        );
                        if !item.help.is_empty() {
                            ui.painter().with_clip_rect(rect.shrink(space::XS)).text(
                                egui::pos2(rect.left() + space::S + width + space::M, rect.center().y),
                                egui::Align2::LEFT_CENTER,
                                &item.help,
                                egui::FontId::proportional(12.0),
                                p.muted,
                            );
                        }
                        if response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                            clicked = Some(i);
                        }
                    }
                    ui.add_space(space::S);
                    ui.separator();
                    ui.label(
                        RichText::new("↑ ↓ navigate    Enter / Tab insert    Esc dismiss")
                            .size(11.0)
                            .color(p.muted),
                    );
                });
            });
        state.suggest_area = Some(list.response.rect);
    }
    if let Some(item) = accept.or(clicked).and_then(|i| suggestions.items.get(i)) {
        let mut chars: Vec<char> = state.query.chars().collect();
        let mut insert = item.insert.clone();
        // A finished value is followed by a space, ready for the next term.
        if !insert.ends_with(':') && chars.get(suggestions.end).is_none_or(|c| !c.is_whitespace()) {
            insert.push(' ');
        }
        let caret = suggestions.start + insert.chars().count();
        chars.splice(suggestions.start..suggestions.end.min(chars.len()), insert.chars());
        state.query = chars.into_iter().collect();
        state.caret = caret;
        state.suggest_pick = None;
        if let Some(mut edit) = egui::TextEdit::load_state(&ctx, id) {
            edit.cursor
                .set_char_range(Some(egui::text::CCursorRange::one(egui::text::CCursor::new(caret))));
            edit.store(&ctx, id);
        }
        ctx.memory_mut(|m| m.request_focus(id));
    }
    if let Some(text) = example {
        state.caret = text.chars().count();
        state.query = text;
    }
    if state.query != state.parsed_text {
        state.reparse();
    }
    if let Some(error) = &state.query_error {
        ui.add(
            egui::Label::new(
                RichText::new(format!(
                    "{} (at character {}). The list still shows the last query that worked.",
                    error.message,
                    error.start + 1
                ))
                .size(12.0)
                .color(p.error),
            )
            .wrap(),
        );
    }

    super::control_row(ui, |ui| {
        ui.spacing_mut().item_spacing.x = space::S;
        header_label(ui, "Ask AI", p.accent);
        let field_width = (ui.available_width() - HEADER_ACTION_WIDTH - space::S).max(super::width::SEARCH_NARROW_MIN);
        let (response, _) = query_field(
            ui,
            &mut state.ai_question,
            field_width,
            egui::Id::unique("traffic-ai-question"),
            false,
            "Ask in plain language… e.g. failed requests to checkout in the last 5 minutes",
            p,
        );
        let can_ask = state.ai_task.is_none() && !state.ai_question.trim().is_empty();
        let clicked = ui
            .add_enabled(
                can_ask,
                super::Button::new("Suggest query", p).min_width(HEADER_ACTION_WIDTH),
            )
            .clicked();
        let enter = response.response.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        if clicked || (enter && can_ask) {
            state.ai_error = None;
            state.ai_proposal = None;
            let connections = settings.ai_attempts();
            let question = state.ai_question.trim().to_string();
            let context = ai_context(feed.as_ref(), resolver.as_ref().map(|(_, r)| r), &state.query);
            state.ai_task = Some(Task::spawn(&ctx, async move {
                crate::ai::with_failover(connections, |connection, key| {
                    crate::ai::suggest_query(
                        connection.provider,
                        connection.endpoint,
                        connection.model,
                        key,
                        question.clone(),
                        context.clone(),
                    )
                })
                .await
            }));
        }
    });
    if state.ai_task.is_some() {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(RichText::new("Suggesting a query…").color(p.muted));
        });
    }
    if let Some(proposal) = state.ai_proposal.clone() {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Suggested:").color(p.muted));
            ui.label(RichText::new(&proposal).monospace().color(p.accent));
            if ui.add(super::Button::new("Use query", p).primary()).clicked() {
                state.set_query(&proposal);
                state.ai_proposal = None;
            }
            if super::mini_close(ui, "Dismiss suggestion", p) {
                state.ai_proposal = None;
            }
        });
    }
    if let Some(error) = &state.ai_error {
        ui.add(egui::Label::new(RichText::new(error).size(12.0).color(p.error)).wrap());
    }

    state.resolver = resolver;
}

/// What the AI query helper is told about the capture: the query being refined, and the service
/// and namespace names it actually holds, so a suggestion can use real names.
fn ai_context(feed: Option<&Arc<std::sync::Mutex<observe::Feed>>>, resolver: Option<&Resolver>, query: &str) -> String {
    let mut context = format!(
        "Current query: {}\n",
        if query.trim().is_empty() {
            "(none)"
        } else {
            query.trim()
        }
    );
    let names = |field: Field| -> String {
        dynamic_values(feed, resolver, field)
            .into_iter()
            .take(20)
            .collect::<Vec<_>>()
            .join(", ")
    };
    let services = names(Field::Service);
    if !services.is_empty() {
        context.push_str(&format!("Services in this capture: {services}\n"));
    }
    let namespaces = names(Field::Ns);
    if !namespaces.is_empty() {
        context.push_str(&format!("Namespaces in this capture: {namespaces}\n"));
    }
    context
}

/// A quick filter: a rounded label that fills with the accent colour while it is on.
fn chip(ui: &mut egui::Ui, label: &str, on: bool, p: &Palette) -> egui::Response {
    let ink = if on { p.accent } else { p.muted };
    // As tall as a small button, with the same text and padding.
    let galley = ui.painter().layout_no_wrap(
        label.to_string(),
        egui::FontId::new(super::text::M, crate::theme::medium()),
        ink,
    );
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(galley.size().x + 2.0 * space::M, super::size::CONTROL_S),
        egui::Sense::click(),
    );
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, true, on, label));
    let hovered = response.hovered();
    let (fill, border) = if on {
        (p.tint(p.accent, p.panel, 0.16), p.tint(p.accent, p.border, 0.5))
    } else if hovered {
        (p.tint(p.text, p.panel, 0.06), p.border)
    } else {
        (egui::Color32::TRANSPARENT, p.border)
    };
    let painter = ui.painter();
    painter.rect(
        rect,
        rect.height() / 2.0,
        fill,
        egui::Stroke::new(1.0, border),
        egui::StrokeKind::Inside,
    );
    painter.galley(
        rect.center() - galley.size() / 2.0,
        galley,
        if hovered && !on { p.text } else { ink },
    );
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// The Syntax button and the list of what a query can say. Clicking an example uses it.
fn syntax_help(ui: &mut egui::Ui, example: &mut Option<String>, p: &Palette) {
    let button = ui.add(super::Button::new("Syntax", p).min_width(HEADER_ACTION_WIDTH));
    egui::Popup::menu(&button).width(600.0).show(|ui| {
        egui::ScrollArea::vertical().max_height(520.0).show(ui, |ui| {
            let note = |ui: &mut egui::Ui, text: &str| {
                ui.add(egui::Label::new(RichText::new(text).size(super::text::S).color(p.muted)).wrap());
            };
            ui.label(RichText::new("Examples").semibold());
            for (what, query) in EXAMPLES {
                ui.horizontal(|ui| {
                    if ui
                        .add(egui::Label::new(RichText::new(query).monospace().color(p.accent)).sense(egui::Sense::click()))
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    {
                        *example = Some(query.to_string());
                        ui.close();
                    }
                    ui.label(RichText::new(what).size(12.0).color(p.muted));
                });
            }
            ui.add_space(space::M);
            ui.label(RichText::new("Writing a query").semibold());
            note(ui, "Every term has to match: status:5xx method:POST. Use OR between terms, parentheses to group, and a minus (or NOT) to leave matches out: -path:/health*.");
            note(ui, "field:value tests one field. A bare word or a \"quoted phrase\" is looked for in all of a call's text, and in the names at both ends.");
            note(ui, "Text matches anywhere and ignores case. A * is a wildcard and then the whole value has to fit (path:/api/*); =value must match exactly; ~regex is a regular expression; a quoted value is taken literally. Commas mean any of: method:GET,HEAD.");
            note(ui, "Numbers take 404, >=500, 400..499 or 4xx, and units: latency:>250ms, size:>10KiB, age:<5m.");
            note(ui, "A field a call doesn't have never matches it: status:500 skips DNS lookups, and -status:500 keeps them.");
            ui.add_space(space::M);
            ui.label(RichText::new("Fields").semibold());
            egui::Grid::new("query-fields").num_columns(2).spacing([space::L, space::XS]).show(ui, |ui| {
                for info in traffic_query::FIELDS {
                    let names = std::iter::once(info.name).chain(info.aliases.iter().copied()).collect::<Vec<_>>().join(", ");
                    ui.label(RichText::new(names).monospace().size(12.0));
                    ui.add(egui::Label::new(RichText::new(info.help).size(12.0).color(p.muted)).wrap());
                    ui.end_row();
                }
            });
        });
    });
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
    if let Some(result) = task::poll(&mut state.ai_task) {
        match result {
            Ok(query) => state.ai_proposal = Some(query),
            Err(error) => state.ai_error = Some(format!("AI query failed: {error:#}")),
        }
    }
    if let Some(result) = task::poll(&mut state.agent_task) {
        state.agent_list = Some(result.map_err(|e| format!("{e:#}")));
    }
    if let Some(result) = task::poll(&mut state.status_task) {
        if let Ok(next) = &result
            && let Some(Ok(current)) = &state.status
            && current.image != next.image
        {
            state.confirm_upgrade = false;
            state.confirm_uninstall = false;
            if state.target_image == current.image {
                state.target_image = next.image.clone();
            }
        }
        state.status = Some(result.map_err(|e| format!("{e:#}")));
    }
    let finished = state.busy.as_ref().and_then(|(label, t)| t.take().map(|r| (*label, r)));
    if let Some((label, result)) = finished {
        state.busy = None;
        match (label, result) {
            (AgentAction::Upgrade, Ok(())) => actions.push(Action::Toast("Agent rollout started".into(), false)),
            (AgentAction::Install, Ok(())) => actions.push(Action::Toast("Traffic agent installed".into(), false)),
            (AgentAction::Uninstall, Ok(())) => {
                actions.push(Action::Toast("Traffic agent removed".into(), false));
                state.capture = None;
                state.starting = None;
                state.want_start = false;
                state.recording = None;
                state.selected = None;
                state.shown = None;
                state.removing = Some(Instant::now());
            }
            (operation, Err(err)) => {
                let name = match operation {
                    AgentAction::Install => "Install",
                    AgentAction::Upgrade => "Upgrade",
                    AgentAction::Uninstall => "Uninstall",
                };
                actions.push(Action::Toast(format!("{name} failed: {err:#}"), true));
            }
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
            Ok((pods, ips)) => {
                let capture = Capture::start(conn.clone(), pods, ips, ctx.clone());
                state.feed = Some(capture.feed.clone());
                state.capture = Some(capture);
                state.shown = None;
            }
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
            Ok(recording) => {
                state.last_missed = 0;
                state.recording = Some(recording);
            }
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
    if state.last_missed > 0 && state.recording.is_none() {
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(format!(
                    "Last pcap · {} records missed before filtering",
                    state.last_missed
                ))
                .color(p.warning),
            );
            if super::tool_button(ui, "Dismiss", p).clicked() {
                state.last_missed = 0;
            }
        });
    }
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
                // A capture still starting was asked for this scope: left to finish, it would
                // capture for the scope with nothing on the page saying so.
                state.starting = None;
                state.want_start = false;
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
            if st.missed > 0 {
                ui.label(RichText::new(format!("{} records missed before filtering", st.missed)).color(p.warning));
            }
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
                    ui.label(
                        RichText::new("Capture network traffic")
                            .size(super::text::XXL)
                            .semibold(),
                    );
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
                            AgentAction::Install,
                            Task::spawn(&ctx, async move { observe::install(conn, opts).await }),
                        ));
                    }
                });
            });
    });
}

fn manage_agents(
    ui: &mut egui::Ui,
    state: &mut NetworkState,
    conn: &Arc<Connection>,
    status: &Status,
    settings: &Settings,
    p: &Palette,
) {
    let ctx = ui.ctx().clone();
    super::scroll_to_edge(ui, space::XL, |ui| {
        ui.spacing_mut().item_spacing.y = space::M;
        ui.horizontal_wrapped(|ui| {
            if super::tool_button(ui, "Back to traffic", p).clicked() {
                state.manage = false;
                state.confirm_upgrade = false;
                state.confirm_uninstall = false;
                state.agent_task = None;
            }
            ui.label(RichText::new("Traffic agents").semibold().color(p.text));
            ui.label(format!("{} of {} nodes ready", status.ready, status.desired));
        });
        super::card(ui, p, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("DaemonSet image").semibold());
            ui.label(&status.image);
            ui.label(RichText::new(format!("Configured image · {}", settings.observe_image())).color(p.muted));
            if state.recording.is_some() || state.rec_pick.is_some() || state.rec_start.is_some() {
                ui.label(RichText::new("Stop the pcap recording before changing the agent.").color(p.warning));
                return;
            }
            ui.separator();
            ui.label("Target image");
            let width = ui.available_width();
            if super::text_field(
                ui,
                &mut state.target_image,
                "Registry, repository and tag or digest",
                width,
            )
            .changed()
            {
                state.confirm_upgrade = false;
            }
            let target = state.target_image.trim().to_owned();
            ui.horizontal_wrapped(|ui| {
                if super::tool_button(ui, "Use configured image", p).clicked() {
                    state.target_image = settings.observe_image();
                    state.confirm_upgrade = false;
                }
                if ui
                    .add_enabled(
                        !state.fixed
                            && !target.is_empty()
                            && target != status.image
                            && !target.contains(char::is_whitespace),
                        super::Button::new("Upgrade", p).primary(),
                    )
                    .clicked()
                {
                    state.confirm_upgrade = true;
                    state.confirm_uninstall = false;
                }
                if ui.add(super::Button::new("Uninstall", p).danger()).clicked() {
                    state.confirm_uninstall = !state.confirm_uninstall;
                    state.confirm_upgrade = false;
                }
            });
            if state.confirm_upgrade {
                ui.label(RichText::new(format!("Roll out {target} on all agent nodes? Only use a trusted image. Capture may have gaps during the rollout.")).color(p.warning));
                ui.horizontal(|ui| {
                    if ui.add(super::Button::new("Start rollout", p).primary()).clicked() {
                        state.confirm_upgrade = false;
                        state.busy = Some((
                            AgentAction::Upgrade,
                            Task::spawn(&ctx, observe::upgrade(conn.clone(), status.image.clone(), target)),
                        ));
                    }
                    if super::tool_button(ui, "Cancel", p).clicked() {
                        state.confirm_upgrade = false;
                    }
                });
            }
            if state.confirm_uninstall {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        RichText::new(format!(
                            "Remove the traffic agent? This deletes the {NAMESPACE} namespace."
                        ))
                        .color(p.warning),
                    );
                    if ui
                        .add_enabled(!state.fixed, super::Button::new("Remove agent", p).danger())
                        .clicked()
                    {
                        state.confirm_uninstall = false;
                        let conn = conn.clone();
                        state.busy = Some((
                            AgentAction::Uninstall,
                            Task::spawn(&ctx, async move { observe::uninstall(conn).await }),
                        ));
                    }
                    if super::tool_button(ui, "Cancel", p).clicked() {
                        state.confirm_uninstall = false;
                    }
                });
            }
        });
        ui.label(RichText::new("Agents by node").semibold());
        match &state.agent_list {
            Some(Ok(agents)) if !agents.is_empty() => {
                for agent in agents {
                    ui.horizontal_wrapped(|ui| {
                        let (label, color) = if agent.ready {
                            ("Ready", p.ok)
                        } else {
                            ("Pending", p.pending)
                        };
                        super::pill(ui, label, color, p);
                        ui.label(if agent.pod.node.is_empty() {
                            "Unscheduled"
                        } else {
                            &agent.pod.node
                        })
                        .on_hover_text(&agent.pod.name);
                        ui.label(RichText::new(&agent.image).color(p.muted));
                    });
                    ui.separator();
                }
            }
            Some(Err(error)) => {
                ui.label(RichText::new(error).color(p.error));
            }
            Some(Ok(_)) => {
                ui.label("No agent pods found.");
            }
            None if state.fixed => {
                ui.label("No live cluster connected.");
            }
            None => {
                ui.spinner();
            }
        }
    });
}

fn toolbar(
    ui: &mut egui::Ui,
    state: &mut NetworkState,
    conn: &Arc<Connection>,
    status: &Status,
    settings: &Settings,
    p: &Palette,
) {
    let ctx = ui.ctx().clone();
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(space::S, space::S);
        ui.set_row_height(super::size::CONTROL);
        let stacked = ui.available_width() < 800.0;
        header_label(ui, "Capture session", p.text);
        let capturing = state.capture.is_some();
        super::pill(
            ui,
            if capturing { "Live" } else { "Paused" },
            if capturing { p.ok } else { p.muted },
            p,
        );
        let ready = status.settled();
        let (color, text) = if ready {
            (p.ok, format!("{} agent{} ready", status.ready, plural(status.ready)))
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
        if stacked {
            ui.end_row();
            ui.set_row_height(super::size::CONTROL);
        }
        ui.with_layout(Layout::right_to_left(Align::Center).with_main_wrap(true), |ui| {
            if ui
                .add(
                    super::Button::new("Agents", p)
                        .icon(super::Icon::Server)
                        .min_width(HEADER_ACTION_WIDTH),
                )
                .on_hover_text("View nodes, upgrade or uninstall the agent")
                .clicked()
            {
                state.manage = true;
                state.status_at = None;
                state.agent_list = if state.fixed {
                    state.feed.as_ref().map(|feed| {
                        Ok(feed
                            .lock()
                            .unwrap()
                            .nodes
                            .keys()
                            .map(|node| observe::AgentInfo {
                                pod: AgentPod {
                                    name: format!("kaleido-agent-{node}"),
                                    node: node.clone(),
                                },
                                image: status.image.clone(),
                                ready: true,
                            })
                            .collect())
                    })
                } else {
                    None
                };
                state.target_image = status.image.clone();
            }
            if state.recording.is_some() {
                if super::tool_button(ui, "Stop pcap", p).clicked()
                    && let Some(recording) = state.recording.take()
                {
                    state.last_missed = recording.state.lock().unwrap().missed;
                }
            } else {
                let busy = state.rec_pick.is_some() || state.rec_start.is_some();
                if ui
                    .add_enabled(!busy && status.ready > 0, super::Button::new("pcap", p))
                    .on_hover_text("Record the packets to a file you can open in Wireshark")
                    .clicked()
                {
                    let name = format!("kaleido-{}.pcap", jiff::ZonedDateTime::now().strftime("%Y%m%d-%H%M%S"));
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

            if let Some(feed) = &state.feed
                && super::tool_button(ui, "Clear", p).clicked()
            {
                feed.lock().unwrap().clear();
                state.selected = None;
                state.shown = None;
            }

            if let Some(capture) = &mut state.capture {
                if !state.fixed {
                    let url = capture.feed.lock().unwrap().web_url();
                    if ui
                        .add_enabled(
                            url.is_some(),
                            super::Button::new("Open web", p).icon(super::Icon::Globe),
                        )
                        .on_hover_text("Open live traffic from connected web agents in the browser")
                        .on_disabled_hover_text(
                            "Waiting for web support. Check agent versions and port forwards in Agent details.",
                        )
                        .clicked()
                        && let Some(url) = url
                    {
                        let origin = url.split_once("/#").unwrap().0;
                        if capture.filters.as_ref().is_none_or(|f| f.origin != origin) {
                            match observe::WebFilters::start(
                                origin.to_owned(),
                                Resolver::build(conn),
                                capture.feed.clone(),
                                settings.ai_attempts(),
                            ) {
                                Ok(filters) => capture.filters = Some(filters),
                                Err(err) => {
                                    capture
                                        .feed
                                        .lock()
                                        .unwrap()
                                        .notes
                                        .insert(("Local".into(), "Web".into()), format!("Web filtering is off: {err}"));
                                    return;
                                }
                            }
                        }
                        if let Some(filters) = &capture.filters {
                            ui.ctx()
                                .open_url(egui::OpenUrl::new_tab(format!("{url};{}", filters.address)));
                        }
                    }
                }
                if ui
                    .add(super::Button::new("Pause capture", p).icon(super::Icon::Pause))
                    .clicked()
                {
                    state.capture = None;
                }
            } else {
                let starting = state.starting.is_some();
                let label = if starting {
                    "Starting"
                } else if state.feed.is_some() {
                    "Resume capture"
                } else {
                    "Start capture"
                };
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
        });
    });
}

fn plural(n: i32) -> &'static str {
    if n == 1 { "" } else { "s" }
}

/// Group identical notices from agents so the expanded details stay compact.
fn agent_notes(ui: &mut egui::Ui, notes: &std::collections::BTreeMap<(String, String), String>, p: &Palette) {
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
                    .size(super::text::S)
                    .color(if bad { p.warning } else { p.muted }),
            )
            .wrap(),
        );
    }
}

/// Whether a row passes the page's filters.
fn matches(t: &Traffic, key: &FilterKey, query: &Query, resolver: Option<&Resolver>) -> bool {
    let (client, server) = ends(t);
    // A call between two meshed workloads is read on both sides, in the caller's pod and in the
    // callee's; one view of it is enough unless both are asked for.
    if key.hide_duplicates
        && t.mesh().is_some_and(|m| m.leg == "out")
        && resolver.and_then(|r| r.named_end(t, false)).is_some_and(|n| n.meshed)
    {
        return false;
    }
    // An inbound request comes from outside the cluster: its caller isn't any workload, service
    // or node the cluster knows. The rest — health checks, DNS lookups, pod-to-pod calls — is
    // internal.
    if key.inbound && resolver.and_then(|r| r.named_end(t, true)).is_some() {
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
    if query.is_empty() {
        return true;
    }
    // The names of the ends are only worked out for queries that ask about them.
    let (src, dst) = if query.needs_ends() {
        (end_of(resolver, t, true), end_of(resolver, t, false))
    } else {
        (End::default(), End::default())
    };
    query.matches(&Row {
        traffic: t,
        src: &src,
        dst: &dst,
        now_ms: now_ms().max(0) as u64,
    })
}

fn now_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

/// One end of an exchange as the query sees it.
fn end_of(resolver: Option<&Resolver>, t: &Traffic, client: bool) -> End {
    let (c, s) = ends(t);
    let e = if client { c } else { s };
    let named = resolver.and_then(|r| r.named_end(t, client));
    End {
        label: label(resolver, t, client).0,
        name: named.as_ref().map(|n| n.name.clone()).unwrap_or_default(),
        namespace: named.as_ref().map(|n| n.namespace.clone()).unwrap_or_default(),
        kind: named.as_ref().map(|n| n.kind.to_string()).unwrap_or_default(),
        workload: named.as_ref().map(|n| n.group.name.clone()).unwrap_or_default(),
        ip: e.ip.clone(),
        port: e.port,
    }
}

fn ends(t: &Traffic) -> (&Endpoint, &Endpoint) {
    t.ends()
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

fn source_ip(t: &Traffic) -> Option<&str> {
    let ip = ends(t).0.ip.as_str();
    // An inbound sidecar's loopback address identifies the proxy, not the caller.
    if t.mesh().is_some_and(|m| m.leg == "in") && ip.parse::<std::net::IpAddr>().is_ok_and(|addr| addr.is_loopback()) {
        return None;
    }
    (!ip.is_empty()).then_some(ip)
}

fn cell(
    ui: &mut egui::Ui,
    t: &Arc<Traffic>,
    column: usize,
    p: &Palette,
    open: &mut Option<Arc<Traffic>>,
    add_term: &mut Option<String>,
) {
    // Under the cell's own widgets, so a link still gets its click, and the rest of the cell
    // answers a right click with the filters this value offers.
    let menu = ui.interact(ui.max_rect(), ui.scope_id().with("filter-menu"), egui::Sense::click());
    match column {
        0 => {
            ui.label(
                RichText::new(fmt_time(t.time_ms()))
                    .monospace()
                    .size(12.0)
                    .color(p.muted),
            );
        }
        1 => {
            let ip = source_ip(t).unwrap_or("—");
            ui.add(egui::Label::new(RichText::new(ip).monospace().size(super::text::S).color(p.muted)).truncate());
        }
        2 => {
            let (text, color) = match &**t {
                Traffic::Http(h) => (method_label(h), p.accent),
                Traffic::Dns(_) => ("DNS", p.warning),
                Traffic::Query(q) => (q.operation.as_str(), DB_COLOR),
            };
            let text: String = text.chars().take(8).collect();
            super::tag(ui, &text, color, p);
        }
        3 => {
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
        4 => match &**t {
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
        5 => {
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
    let choices = filter_choices(t, column);
    if !choices.is_empty() {
        menu.context_menu(|ui| {
            for (text, term) in &choices {
                if ui.button(text).clicked() {
                    *add_term = Some(term.clone());
                    ui.close();
                }
            }
        });
    }
}

/// What a right click on a cell offers: the menu text and the term it adds to the query.
fn filter_choices(t: &Traffic, column: usize) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut both = |what: String, field: &str, value: &str| {
        out.push((format!("Only {what}"), traffic_query::term(field, value, false)));
        out.push((format!("Hide {what}"), traffic_query::term(field, value, true)));
    };
    match column {
        1 => {
            if let Some(ip) = source_ip(t) {
                both(format!("source {ip}"), "src.ip", ip);
            }
        }
        2 => match t {
            Traffic::Http(h) if h.is_grpc() => both("gRPC calls".into(), "proto", "grpc"),
            Traffic::Http(h) => both(format!("{} requests", h.method), "method", &h.method),
            Traffic::Dns(_) => both("DNS lookups".into(), "proto", "dns"),
            Traffic::Query(q) => both(format!("{} commands", q.operation), "op", &q.operation),
        },
        3 => match t {
            Traffic::Http(h) => {
                let path = h.path.split('?').next().unwrap_or(&h.path);
                both(format!("path {path}"), "path", path);
                if let Some(host) = h.host().filter(|h| !h.is_empty()) {
                    both(format!("host {host}"), "host", host);
                }
            }
            Traffic::Dns(d) => both(format!("lookups of {}", d.name), "dns", &d.name),
            Traffic::Query(q) => both(format!("{} commands", q.operation), "op", &q.operation),
        },
        4 => match t {
            Traffic::Http(h) => match h.grpc_status {
                Some(code) => both(format!("gRPC {}", grpc_status_name(code)), "grpc", &code.to_string()),
                None => both(format!("status {}", h.status), "status", &h.status.to_string()),
            },
            Traffic::Dns(d) => both(
                format!("answer {}", d.rcode.as_deref().unwrap_or("none")),
                "rcode",
                d.rcode.as_deref().unwrap_or("none"),
            ),
            Traffic::Query(q) => both(
                if q.ok { "successful" } else { "failed" }.into(),
                "error",
                if q.ok { "false" } else { "true" },
            ),
        },
        _ => {}
    }
    out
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
    ts.to_zoned_datetime(zone).strftime("%H:%M:%S%.3f").to_string()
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
    use kaleido_observe_proto::DnsExchange;

    use super::*;

    #[tokio::test]
    async fn mcp_redacts_credentials_before_returning_or_searching_traffic() {
        let ctx = egui::Context::default();
        let conn = crate::demo::connection(ctx).unwrap();
        let state = crate::demo::network();
        let capture = state.capture.as_ref().unwrap();
        let id = {
            let mut feed = capture.feed.lock().unwrap();
            let row = feed
                .rows
                .iter_mut()
                .find(|row| matches!(row.as_ref(), Traffic::Http(_)))
                .unwrap();
            let Traffic::Http(http) = Arc::make_mut(row) else {
                unreachable!()
            };
            http.request_headers
                .push(("Authorization".into(), "private-token-123".into()));
            http.id
        };
        let args = serde_json::json!({"id":id});
        let masked = state
            .mcp_traffic(&conn, "kaleido_get_traffic_exchange", &args, false)
            .unwrap()
            .to_string();
        let revealed = state
            .mcp_traffic(&conn, "kaleido_get_traffic_exchange", &args, true)
            .unwrap()
            .to_string();
        assert!(!masked.contains("private-token-123"));
        assert!(revealed.contains("private-token-123"));
        let query = serde_json::json!({"query":"private-token-123"});
        let hidden = state
            .mcp_traffic(&conn, "kaleido_query_traffic", &query, false)
            .unwrap();
        assert!(hidden["items"].as_array().unwrap().is_empty());
    }

    #[test]
    fn terms_are_added_and_taken_out_of_a_query() {
        let mut q = String::new();
        add_to_query(&mut q, "error:true");
        assert_eq!(q, "error:true");
        add_to_query(&mut q, "path:\"/a b\"  ");
        assert_eq!(q, "error:true path:\"/a b\"  ");
        toggle_term(&mut q, "status:5xx");
        assert!(q.ends_with("status:5xx"));
        toggle_term(&mut q, "status:5xx");
        assert_eq!(q, "error:true path:\"/a b\"");
        toggle_term(&mut q, "error:true");
        assert_eq!(q, "path:\"/a b\"");
        // Only a whole word is the term: `status:5xx` is not in `-status:5xx`.
        let mut q = "-status:5xx".to_string();
        assert_eq!(term_position(&q, "status:5xx"), None);
        toggle_term(&mut q, "status:5xx");
        assert_eq!(q, "-status:5xx status:5xx");
    }

    #[test]
    fn what_a_right_click_offers_is_a_query_that_reads_back() {
        let dns = Traffic::Dns(DnsExchange {
            id: 1,
            node: "n".into(),
            time_ms: 0,
            latency_us: 0,
            client: Endpoint {
                ip: "10.0.0.1".into(),
                port: 5353,
            },
            server: Endpoint {
                ip: "10.0.0.53".into(),
                port: 53,
            },
            name: "kubernetes.default.svc".into(),
            qtype: "A".into(),
            rcode: Some("NXDOMAIN".into()),
            answers: vec![],
        });
        for column in 1..=4 {
            let choices = filter_choices(&dns, column);
            assert!(!choices.is_empty(), "column {column} offers nothing");
            for (text, term) in choices {
                assert!(Query::parse(&term).is_ok(), "{text}: {term:?} can't be read");
            }
        }
        let source = filter_choices(&dns, 1);
        assert_eq!(source[0].1, "src.ip:10.0.0.1");
        assert_eq!(source[1].1, "-src.ip:10.0.0.1");
        let status = filter_choices(&dns, 4);
        assert_eq!(status[0].1, "rcode:NXDOMAIN");
        assert_eq!(status[1].1, "-rcode:NXDOMAIN");
        assert!(filter_choices(&dns, 0).is_empty());
        assert!(filter_choices(&dns, 5).is_empty());
    }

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
