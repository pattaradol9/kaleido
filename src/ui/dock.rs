//! The bottom dock: terminals, pod logs and YAML editors as tabs, like Lens' dock.

use super::{margin_xy, size, space};
use std::collections::{BTreeSet, VecDeque};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::Context as _;
use eframe::egui::{self, Align, Layout, Margin, RichText};
use kube::api::DynamicObject;

use crate::app::{Action, ClusterView, ObjRef};
use crate::catalog::{self, ClusterEntry};
use crate::k8s::conn::Connection;
use crate::k8s::logs::{LogBuffer, LogLine, LogQuery, LogStream, LogTarget};
use crate::k8s::{ops, util};
use crate::settings::Settings;
use crate::task::{self, Task};
use crate::term::TermSession;
use crate::theme::Palette;
use crate::theme::Weight as _;
use crate::ui::terminal::{self, TermView};
use crate::ui::yaml;

pub struct TerminalTab {
    label: String,
    pending: Option<Task<TermSession>>,
    session: Option<TermSession>,
    error: Option<String>,
    view: TermView,
}

pub struct LogsTab {
    pub query: LogQuery,
    pub containers: Vec<String>,
    stream: LogStream,
    selected_pods: BTreeSet<String>,
    selected_containers: BTreeSet<String>,
    search: LogSearch,
    wrap: bool,
    /// The query the current stream was started with; a change restarts the stream.
    started: LogQuery,
    /// The file being written by Save.
    saving: Option<Task<PathBuf>>,
}

#[derive(Clone, Copy, Default, PartialEq)]
enum LogSearchMode {
    #[default]
    Filter,
    Search,
}

#[derive(Default)]
struct LogSearch {
    text: String,
    pattern: Option<regex::Regex>,
    error: Option<String>,
    mode: LogSearchMode,
    active: Option<(usize, usize)>,
    case_sensitive: bool,
    whole_word: bool,
    regex: bool,
    paused_follow: bool,
    index: LogIndex,
}

#[derive(Clone)]
struct LogRow {
    id: usize,
    line: Arc<LogLine>,
    matches: usize,
    // Cumulative count including expired rows. Eviction never renumbers the remaining hits.
    through: usize,
}

#[derive(Default)]
struct LogIndex {
    pods: BTreeSet<String>,
    containers: BTreeSet<String>,
    next: usize,
    rows: VecDeque<LogRow>,
    wrapped: WrappedRows,
}

impl LogIndex {
    fn update(
        &mut self,
        buffer: &Mutex<LogBuffer>,
        pods: &BTreeSet<String>,
        containers: &BTreeSet<String>,
        pattern: Option<&regex::Regex>,
        mode: Option<LogSearchMode>,
    ) {
        if &self.pods != pods || &self.containers != containers {
            *self = Self {
                pods: pods.clone(),
                containers: containers.clone(),
                ..Default::default()
            };
        }
        // Clone handles only for unseen lines. Regex matching and painting never hold the writer's lock.
        let (first, start, added) = {
            let buf = buffer.lock().unwrap();
            let end = buf.first_line + buf.lines.len();
            if end == self.next {
                return;
            }
            let start = self.next.max(buf.first_line);
            self.next = end;
            (
                buf.first_line,
                start,
                buf.lines.range(start - buf.first_line..).cloned().collect::<Vec<_>>(),
            )
        };
        while self.rows.front().is_some_and(|r| r.id < first) {
            self.rows.pop_front();
            self.wrapped.offsets.pop_front();
        }
        let mut through = self.rows.back().map_or(0, |r| r.through);
        for (i, line) in added.into_iter().enumerate() {
            if !pods.is_empty() && !line.pod.as_deref().is_some_and(|p| pods.contains(p)) {
                continue;
            }
            if !containers.is_empty() && !line.container.as_deref().is_some_and(|c| containers.contains(c)) {
                continue;
            }
            let matches = match mode {
                Some(LogSearchMode::Filter) if !pattern.is_some_and(|p| p.is_match(&line.text)) => continue,
                Some(LogSearchMode::Search) => pattern.map_or(0, |p| p.find_iter(&line.text).count()),
                _ => 0,
            };
            through += matches;
            self.rows.push_back(LogRow {
                id: start + i,
                line,
                matches,
                through,
            });
        }
    }
}

#[derive(Default)]
struct WrappedRows {
    layout: Option<(f32, f32, f32, f32, f32)>,
    // One boundary per row plus an end sentinel. Absolute offsets let the ring drop its head.
    offsets: VecDeque<f64>,
}

struct LogSearchResults {
    jump: Option<usize>,
    cleared: bool,
}

impl LogSearch {
    fn update_pattern(&mut self) {
        self.index = LogIndex::default();
        self.active = None;
        self.pattern = None;
        self.error = None;
        if self.text.is_empty() {
            return;
        }
        let advanced = self.mode == LogSearchMode::Search;
        let mut pattern = if advanced && self.regex {
            self.text.clone()
        } else {
            regex::escape(&self.text)
        };
        if advanced && self.whole_word {
            pattern = format!(r"\b{{start-half}}(?:{pattern})\b{{end-half}}");
        }
        match regex::RegexBuilder::new(&pattern)
            .case_insensitive(!(advanced && self.case_sensitive))
            .build()
        {
            Ok(pattern) => self.pattern = Some(pattern),
            Err(error) => self.error = Some(error.to_string()),
        }
    }
}

pub struct EditTab {
    pub obj: ObjRef,
    text: String,
    original: String,
    saving: Option<Task<DynamicObject>>,
    error: Option<String>,
    message: Option<String>,
    editor: yaml::Editor,
    show_diff: bool,
}

pub struct CreateTab {
    namespace: String,
    text: String,
    creating: Option<Task<Vec<String>>>,
    error: Option<String>,
    message: Option<String>,
    editor: yaml::Editor,
}

pub enum DockKind {
    Terminal(Box<TerminalTab>),
    Logs(Box<LogsTab>),
    Edit(Box<EditTab>),
    Create(Box<CreateTab>),
}

pub struct DockTab {
    pub title: String,
    pub kind: DockKind,
}

pub struct Dock {
    pub tabs: Vec<DockTab>,
    pub active: usize,
    pub open: bool,
    pub maximized: bool,
    /// Height of the open dock, changed by dragging its top edge.
    pub height: f32,
}

impl Default for Dock {
    fn default() -> Self {
        Self {
            tabs: Vec::new(),
            active: 0,
            open: false,
            maximized: false,
            height: 320.0,
        }
    }
}

impl Dock {
    /// Hidden tabs keep streaming. Drop the index so it cannot pin lines evicted from the ring.
    pub(crate) fn release_hidden_logs(&mut self, visible: bool) {
        for (i, tab) in self.tabs.iter_mut().enumerate() {
            if !(visible && self.open && i == self.active)
                && let DockKind::Logs(logs) = &mut tab.kind
                && logs.search.index.next != 0
            {
                logs.search.index = LogIndex::default();
            }
        }
    }

    pub fn open_tab(&mut self, kind: DockKind) {
        let title = match &kind {
            DockKind::Terminal(t) => t.label.clone(),
            DockKind::Logs(l) => format!("Logs: {}", l.query.target.name()),
            DockKind::Edit(e) => format!("Edit: {}", e.obj.name),
            DockKind::Create(_) => "Create resource".into(),
        };
        self.tabs.push(DockTab { title, kind });
        self.active = self.tabs.len() - 1;
        self.open = true;
    }

    /// Closes tab `index`. The tab that was active stays active: a tab closed to its left moves it
    /// one place down, and closing the active tab itself hands over to the one that takes its place.
    fn close_tab(&mut self, index: usize) {
        if index >= self.tabs.len() {
            return;
        }
        self.tabs.remove(index);
        if index < self.active {
            self.active -= 1;
        }
        if self.active >= self.tabs.len() {
            self.active = self.tabs.len().saturating_sub(1);
        }
        if self.tabs.is_empty() {
            self.open = false;
            self.maximized = false;
        }
    }
}

impl DockKind {
    pub fn local_terminal(entry: &ClusterEntry, shell: &str, ctx: &egui::Context) -> Self {
        Self::local_terminal_running(entry, shell, None, ctx)
    }

    /// A local terminal that starts by running `command`, as if it had been typed and entered.
    pub fn local_terminal_running(
        entry: &ClusterEntry,
        shell: &str,
        command: Option<&str>,
        ctx: &egui::Context,
    ) -> Self {
        let result = catalog::kubeconfig_env(entry).and_then(|kubeconfig| {
            let envs = vec![("KUBECONFIG".to_string(), kubeconfig)];
            TermSession::local(shell, &envs, ctx.clone())
        });
        if let (Ok(session), Some(command)) = (&result, command) {
            session.write(format!("{command}\n").as_bytes());
        }
        let (session, error) = match result {
            Ok(s) => (Some(s), None),
            Err(e) => (None, Some(format!("{e:#}"))),
        };
        Self::Terminal(Box::new(TerminalTab {
            label: format!("Terminal: {}", entry.context),
            pending: None,
            session,
            error,
            view: TermView::default(),
        }))
    }

    pub fn pod_shell(
        conn: Arc<Connection>,
        namespace: String,
        pod: String,
        container: String,
        ctx: &egui::Context,
    ) -> Self {
        let c = ctx.clone();
        let label = format!("Shell: {pod}");
        let task = Task::spawn(ctx, async move {
            TermSession::pod_exec(conn, namespace, pod, container, c).await
        });
        Self::Terminal(Box::new(TerminalTab {
            label,
            pending: Some(task),
            session: None,
            error: None,
            view: TermView::default(),
        }))
    }

    pub fn logs(conn: &Connection, query: LogQuery, containers: Vec<String>, ctx: &egui::Context) -> Self {
        let stream = LogStream::start(conn, query.clone(), ctx.clone());
        Self::Logs(Box::new(LogsTab {
            started: query.clone(),
            query,
            containers,
            stream,
            selected_pods: BTreeSet::new(),
            selected_containers: BTreeSet::new(),
            search: LogSearch::default(),
            wrap: false,
            saving: None,
        }))
    }

    pub fn edit(conn: &Connection, obj: ObjRef) -> Self {
        let text = conn
            .store(&obj.key)
            .and_then(|s| s.get(&obj.namespace, &obj.name))
            .map(|o| util::to_yaml(&o, conn.resource(&obj.key).map(|i| i.resource).as_ref()))
            .unwrap_or_else(|| "# object not found in the cluster cache\n".into());
        Self::Edit(Box::new(EditTab {
            obj,
            original: text.clone(),
            text,
            saving: None,
            error: None,
            message: None,
            editor: Default::default(),
            show_diff: false,
        }))
    }

    pub fn create(namespace: String) -> Self {
        let text = TEMPLATES[0].1.replace("{ns}", &namespace);
        Self::create_with(namespace, text)
    }

    /// The Create tab with `text` in the editor, such as a manifest from the smart form.
    pub fn create_with(namespace: String, text: String) -> Self {
        Self::Create(Box::new(CreateTab {
            namespace,
            text,
            creating: None,
            error: None,
            message: None,
            editor: Default::default(),
        }))
    }
}

/// Starter manifests for the Create resource tab. `{ns}` is replaced with the target namespace.
const TEMPLATES: &[(&str, &str)] = &[
    (
        "Pod",
        "apiVersion: v1\nkind: Pod\nmetadata:\n  name: example\n  namespace: {ns}\nspec:\n  containers:\n    - name: main\n      image: nginx:stable\n      ports:\n        - containerPort: 80\n",
    ),
    (
        "Deployment",
        "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: example\n  namespace: {ns}\nspec:\n  replicas: 1\n  selector:\n    matchLabels:\n      app: example\n  template:\n    metadata:\n      labels:\n        app: example\n    spec:\n      containers:\n        - name: main\n          image: nginx:stable\n          ports:\n            - containerPort: 80\n",
    ),
    (
        "Service",
        "apiVersion: v1\nkind: Service\nmetadata:\n  name: example\n  namespace: {ns}\nspec:\n  selector:\n    app: example\n  ports:\n    - port: 80\n      targetPort: 80\n",
    ),
    (
        "ConfigMap",
        "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: example\n  namespace: {ns}\ndata:\n  key: value\n",
    ),
    (
        "Secret",
        "apiVersion: v1\nkind: Secret\nmetadata:\n  name: example\n  namespace: {ns}\ntype: Opaque\nstringData:\n  password: change-me\n",
    ),
    (
        "Job",
        "apiVersion: batch/v1\nkind: Job\nmetadata:\n  name: example\n  namespace: {ns}\nspec:\n  template:\n    spec:\n      restartPolicy: Never\n      containers:\n        - name: main\n          image: busybox:stable\n          command: [\"sh\", \"-c\", \"echo hello\"]\n",
    ),
    (
        "CronJob",
        "apiVersion: batch/v1\nkind: CronJob\nmetadata:\n  name: example\n  namespace: {ns}\nspec:\n  schedule: \"*/5 * * * *\"\n  jobTemplate:\n    spec:\n      template:\n        spec:\n          restartPolicy: OnFailure\n          containers:\n            - name: main\n              image: busybox:stable\n              command: [\"sh\", \"-c\", \"date\"]\n",
    ),
    (
        "Ingress",
        "apiVersion: networking.k8s.io/v1\nkind: Ingress\nmetadata:\n  name: example\n  namespace: {ns}\nspec:\n  rules:\n    - host: example.local\n      http:\n        paths:\n          - path: /\n            pathType: Prefix\n            backend:\n              service:\n                name: example\n                port:\n                  number: 80\n",
    ),
    (
        "PersistentVolumeClaim",
        "apiVersion: v1\nkind: PersistentVolumeClaim\nmetadata:\n  name: example\n  namespace: {ns}\nspec:\n  accessModes: [ReadWriteOnce]\n  resources:\n    requests:\n      storage: 1Gi\n",
    ),
    (
        "Namespace",
        "apiVersion: v1\nkind: Namespace\nmetadata:\n  name: example\n",
    ),
];

pub fn show(root: &mut egui::Ui, view: &mut ClusterView, settings: &Settings, p: &Palette, actions: &mut Vec<Action>) {
    let dock = &mut view.dock;
    let conn = match &view.state {
        crate::app::ConnState::Ready(c) => c.clone(),
        _ => return,
    };
    poll(dock, &conn, actions);
    // No tabs, no dock: the top bar already offers a terminal and Create.
    if dock.tabs.is_empty() {
        return;
    }

    // A fixed-size panel with our own drag handle: egui's resizable panels shrink to their content
    // on the first frame, which would leave a just-opened terminal a few lines tall.
    let max_height = (root.available_height() - 80.0).max(140.0);
    dock.height = dock.height.clamp(120.0, max_height);
    let height = match (dock.open, dock.maximized) {
        // Closed, the dock is its tab row plus the hairline along its top edge.
        (false, _) => size::DOCK_TAB_ROW + 1.0,
        (true, true) => max_height + 20.0,
        (true, false) => dock.height,
    };
    let panel = egui::Panel::bottom("dock")
        .frame(egui::Frame::new().fill(p.panel).inner_margin(Margin::symmetric(0, 0)))
        .resizable(false)
        .exact_size(height);
    panel.show(root, |ui| {
        if dock.open && !dock.maximized {
            let edge = egui::Rect::from_min_size(
                ui.max_rect().min - egui::vec2(0.0, 3.0),
                egui::vec2(ui.max_rect().width(), 6.0),
            );
            let handle = ui.interact(edge, ui.scope_id().with("dock-resize"), egui::Sense::drag());
            if handle.hovered() || handle.dragged() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
            }
            if handle.dragged() {
                dock.height = (dock.height - handle.drag_delta().y).clamp(120.0, max_height);
            }
        }
        let mut close = None;
        egui::Frame::new()
            .fill(p.sidebar)
            .inner_margin(Margin {
                left: space::S as i8,
                right: space::S as i8,
                top: 0,
                bottom: 0,
            })
            .show(ui, |ui| {
                ui.set_height(size::DOCK_TAB_ROW);
                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    for (i, tab) in dock.tabs.iter().enumerate() {
                        let selected = dock.open && i == dock.active;
                        let icon = match tab.kind {
                            DockKind::Terminal(_) => super::Icon::Terminal,
                            DockKind::Logs(_) => super::Icon::Lines,
                            DockKind::Edit(_) => super::Icon::Edit,
                            DockKind::Create(_) => super::Icon::Plus,
                        };
                        let (clicked, closed) = dock_tab(ui, icon, &tab.title, selected, p);
                        if clicked {
                            if selected {
                                dock.open = false;
                            } else {
                                dock.active = i;
                                dock.open = true;
                            }
                        }
                        if closed {
                            close = Some(i);
                        }
                    }
                    ui.add_space(space::S);
                    if super::icon_button(ui, super::Icon::Terminal, "New terminal", p).clicked() {
                        actions.push(Action::OpenTerminal);
                    }
                    if super::icon_button(ui, super::Icon::Plus, "Create resource", p).clicked() {
                        actions.push(Action::Create);
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if !dock.tabs.is_empty() {
                            let (arrow, tip) = if dock.open {
                                (super::Icon::ChevronDown, "Hide panel")
                            } else {
                                (super::Icon::ChevronUp, "Show panel")
                            };
                            if super::icon_button(ui, arrow, tip, p).clicked() {
                                dock.open = !dock.open;
                            }
                            if dock.open {
                                let (icon, tip) = if dock.maximized {
                                    (super::Icon::Restore, "Restore")
                                } else {
                                    (super::Icon::Maximize, "Maximize")
                                };
                                if super::icon_button(ui, icon, tip, p).clicked() {
                                    dock.maximized = !dock.maximized;
                                }
                            }
                        }
                    });
                });
            });
        if let Some(i) = close {
            dock.close_tab(i);
        }
        if !dock.open || dock.tabs.is_empty() {
            return;
        }
        let active = dock.active;
        let body_rect = ui.available_rect_before_wrap();
        // Keep tab content overflow from changing the bottom panel's reported bounds.
        let mut body = ui.new_child(egui::UiBuilder::new().max_rect(body_rect));
        body.shrink_clip_rect(body_rect);
        egui::Frame::new()
            .inner_margin(margin_xy(space::M, space::S))
            .show(&mut body, |ui| {
                let tab = &mut dock.tabs[active];
                match &mut tab.kind {
                    DockKind::Terminal(t) => terminal_tab(ui, t, settings, p),
                    DockKind::Logs(l) => logs_tab(ui, l, &conn, settings.log_font_size.clamp(6.0, 48.0), p, actions),
                    DockKind::Edit(e) => edit_tab(ui, e, &conn, p),
                    DockKind::Create(c) => create_tab(ui, c, &conn, p),
                }
            });
    });
}

/// A VS Code style editor tab: the active one is lifted onto the panel colour with an accent top
/// edge; the close button shows on the active or hovered tab. Returns (clicked, close clicked).
fn dock_tab(ui: &mut egui::Ui, icon: super::Icon, title: &str, selected: bool, p: &Palette) -> (bool, bool) {
    let font = egui::FontId::proportional(super::text::M);
    let text_color = if selected { p.text } else { p.muted };
    let galley = ui.painter().layout_no_wrap(title.to_string(), font, text_color);
    let width = galley.size().x + 64.0;
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, size::DOCK_TAB_ROW), egui::Sense::click());
    let painter = ui.painter();
    let corners = egui::CornerRadius {
        nw: 6,
        ne: 6,
        sw: 0,
        se: 0,
    };
    if selected {
        painter.rect_filled(rect, corners, p.accent);
        painter.rect_filled(
            egui::Rect::from_min_max(rect.min + egui::vec2(0.0, 2.0), rect.max),
            corners,
            p.panel,
        );
    } else if response.hovered() {
        painter.rect_filled(rect, corners, p.tint(p.text, p.sidebar, 0.05));
    }
    icon.paint(
        painter,
        rect.left_center() + egui::vec2(16.0, 0.0),
        super::glyph::SIZE_S + 2.0,
        if selected { p.accent } else { p.muted },
    );
    painter.galley(
        egui::pos2(rect.left() + 30.0, rect.center().y - galley.size().y / 2.0),
        galley,
        text_color,
    );
    let close_rect = egui::Rect::from_center_size(rect.right_center() - egui::vec2(16.0, 0.0), egui::vec2(18.0, 18.0));
    let close = ui.interact(close_rect, response.id.with("close"), egui::Sense::click());
    if selected || response.hovered() || close.hovered() {
        if close.hovered() {
            ui.painter().rect_filled(close_rect, 4.0, p.tint(p.text, p.panel, 0.12));
        }
        super::Icon::Close.paint(ui.painter(), close_rect.center(), super::glyph::SIZE_S, p.muted);
    }
    let closed = close.clicked() || response.middle_clicked();
    (response.clicked() && !closed, closed)
}

fn poll(dock: &mut Dock, conn: &Connection, actions: &mut Vec<Action>) {
    for tab in &mut dock.tabs {
        match &mut tab.kind {
            DockKind::Terminal(t) => {
                if let Some(result) = task::poll(&mut t.pending) {
                    match result {
                        Ok(s) => t.session = Some(s),
                        Err(e) => t.error = Some(format!("{e:#}")),
                    }
                }
            }
            DockKind::Edit(e) => {
                if let Some(result) = task::poll(&mut e.saving) {
                    match result {
                        Ok(obj) => {
                            e.text = util::to_yaml(&obj, conn.resource(&e.obj.key).map(|i| i.resource).as_ref());
                            e.original = e.text.clone();
                            e.show_diff = false;
                            e.error = None;
                            e.message = Some(format!(
                                "Saved, resourceVersion {}",
                                obj.metadata.resource_version.unwrap_or_default()
                            ));
                            actions.push(Action::Toast(format!("{} updated", e.obj.label()), false));
                        }
                        Err(err) => e.error = Some(crate::app::operation_error(&err)),
                    }
                }
            }
            DockKind::Create(c) => {
                if let Some(result) = task::poll(&mut c.creating) {
                    match result {
                        Ok(names) => {
                            c.error = None;
                            c.message = Some(format!("Created {}", names.join(", ")));
                            actions.push(Action::Toast(format!("Created {}", names.join(", ")), false));
                        }
                        Err(err) => c.error = Some(crate::app::operation_error(&err)),
                    }
                }
            }
            DockKind::Logs(_) => {}
        }
    }
}

fn terminal_tab(ui: &mut egui::Ui, t: &mut TerminalTab, settings: &Settings, p: &Palette) {
    if let Some(err) = &t.error {
        ui.colored_label(p.error, err);
        return;
    }
    let Some(session) = &t.session else {
        ui.horizontal(|ui| {
            ui.add(egui::Spinner::new());
            ui.label("Connecting…");
        });
        return;
    };
    if let Some(reason) = session.exited.lock().unwrap().clone() {
        ui.label(RichText::new(format!("[process {reason}]")).color(p.muted));
    }
    // Held to sane sizes: the settings file can be edited by hand, and a size of 0 would make
    // the terminal thousands of columns wide.
    terminal::show(
        ui,
        session,
        &mut t.view,
        p,
        settings.terminal_font_size.clamp(6.0, 48.0),
    );
}

/// `dir/stem.ext`, or `dir/stem-2.ext` and so on when that file is already there, so saving the
/// same pod's logs again never overwrites the earlier file.
fn unused_path(dir: &std::path::Path, stem: &str, ext: &str) -> std::path::PathBuf {
    let first = dir.join(format!("{stem}.{ext}"));
    if !first.exists() {
        return first;
    }
    (2u32..)
        .map(|n| dir.join(format!("{stem}-{n}.{ext}")))
        .find(|path| !path.exists())
        .unwrap_or(first)
}

/// Writes `lines` to a new `.log` file in `dir`.
fn save_log(dir: &Path, stem: &str, lines: &VecDeque<Arc<LogLine>>) -> anyhow::Result<PathBuf> {
    let path = unused_path(dir, stem, "log");
    let write = || -> std::io::Result<()> {
        let mut file = std::io::BufWriter::new(std::fs::File::create(&path)?);
        for line in lines {
            writeln!(file, "{}", line.text)?;
        }
        if lines.is_empty() {
            writeln!(file)?;
        }
        file.flush()
    };
    write().with_context(|| path.display().to_string())?;
    Ok(path)
}

fn logs_tab(
    ui: &mut egui::Ui,
    l: &mut LogsTab,
    conn: &Connection,
    font_size: f32,
    p: &Palette,
    actions: &mut Vec<Action>,
) {
    match crate::task::poll(&mut l.saving) {
        Some(Ok(path)) => {
            actions.push(Action::Toast(format!("Saved the logs to {}", path.display()), false));
            if let Some(dir) = path.parent() {
                let _ = open::that_detached(dir);
            }
        }
        Some(Err(e)) => actions.push(Action::Toast(format!("Couldn't save the logs: {e:#}"), true)),
        None => {}
    }
    let back_to_bottom = ui
        .horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = space::S;
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add_enabled(
                        l.saving.is_none(),
                        super::Button::new("", p).icon(super::Icon::Save).square().name("Save"),
                    )
                    .on_hover_text("Save the loaded lines to ~/Downloads")
                    .clicked()
                {
                    let lines = l.stream.buffer.lock().unwrap().lines.clone();
                    let dir = dirs::download_dir().or_else(dirs::home_dir).unwrap_or_default();
                    let stem = match &l.query.target {
                        LogTarget::Pod { name, container } if !container.is_empty() => format!("{name}-{container}"),
                        target => target.name().to_owned(),
                    };
                    // Tens of megabytes can take a while to write, so off the drawing thread.
                    l.saving = Some(Task::spawn(ui.ctx(), async move {
                        tokio::task::spawn_blocking(move || save_log(&dir, &stem, &lines)).await?
                    }));
                }
                let back_to_bottom = ui
                    .add(
                        super::Button::new("", p)
                            .icon(super::Icon::ArrowDownToLine)
                            .square()
                            .name("Back to bottom"),
                    )
                    .on_hover_text("Jump to the latest logs and resume Follow")
                    .clicked();
                log_toggle(ui, super::Icon::Restore, "Previous container", &mut l.query.previous, p);
                log_toggle(ui, super::Icon::History, "Timestamps", &mut l.query.timestamps, p);
                log_toggle(ui, super::Icon::Wrap, "Wrap", &mut l.wrap, p);
                log_toggle(ui, super::Icon::Play, "Follow", &mut l.query.follow, p);
                super::number_field(ui, &mut l.query.tail_lines, 0..=100_000, 50.0, 80.0, p);
                ui.label(RichText::new("Tail lines").color(p.muted));
                match &mut l.query.target {
                    LogTarget::Pod { container, .. } => {
                        let source_width = (ui.available_width() * 0.5).min(super::width::LOG_SOURCE_PICKER);
                        ui.scope(|ui| {
                            ui.set_max_width(source_width);
                            if l.containers.len() > 1 {
                                let current = container.clone();
                                log_source_menu(ui, &current, source_width, p, |ui| {
                                    for name in &l.containers {
                                        if ui.selectable_label(name == &current, name).clicked() {
                                            container.clone_from(name);
                                        }
                                    }
                                });
                            } else {
                                ui.add(egui::Label::new(RichText::new(container.as_str()).color(p.muted)).truncate())
                                    .on_hover_text(container.as_str());
                            }
                        });
                    }
                    LogTarget::Deployment { .. } | LogTarget::StatefulSet { .. } => {
                        let (pods, containers, pod_containers) = {
                            let buf = l.stream.buffer.lock().unwrap();
                            (buf.pods.clone(), buf.containers.clone(), buf.pod_containers.clone())
                        };
                        let filtered_containers: Option<Vec<String>> = match pod_containers.as_ref() {
                            Some(map) if !l.selected_pods.is_empty() => {
                                let mut set = BTreeSet::new();
                                for pod in &l.selected_pods {
                                    if let Some(cs) = map.get(pod) {
                                        set.extend(cs.iter().cloned());
                                    }
                                }
                                Some(set.into_iter().collect())
                            }
                            _ => containers,
                        };
                        let picker_width =
                            ((ui.available_width() - space::S) * 0.32).min(super::width::LOG_SOURCE_PICKER);
                        if log_multi_select(
                            ui,
                            &mut l.selected_containers,
                            filtered_containers.as_deref(),
                            "All containers",
                            "containers",
                            picker_width,
                            p,
                        ) {
                            l.search.active = None;
                        }
                        if log_multi_select(
                            ui,
                            &mut l.selected_pods,
                            pods.as_deref(),
                            "All pods",
                            "pods",
                            picker_width,
                            p,
                        ) {
                            l.search.active = None;
                        }
                    }
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    let source = format!("{}/{}", l.query.namespace, l.query.target.name());
                    let mut path = egui::text::LayoutJob::default();
                    let body = egui::TextStyle::Body.resolve(ui.style());
                    path.append(
                        &format!("{}/", l.query.namespace),
                        0.0,
                        egui::TextFormat::simple(body.clone(), p.muted),
                    );
                    path.append(
                        l.query.target.name(),
                        0.0,
                        egui::TextFormat::simple(egui::FontId::new(body.size, crate::theme::semibold()), p.text),
                    );
                    ui.add(egui::Label::new(path).truncate()).on_hover_text(source);
                });
                back_to_bottom
            })
            .inner
        })
        .inner;
    ui.add_space(space::XS);
    ui.separator();
    ui.add_space(space::XS);
    l.stream.look();
    let (error, finished) = {
        let buffer = l.stream.buffer.lock().unwrap();
        (buffer.error.clone(), buffer.finished)
    };
    let empty = finished && error.is_none();
    if let Some(err) = error {
        ui.colored_label(p.error, err);
    }
    let results = log_search(
        ui,
        &mut l.search,
        &l.stream.buffer,
        &l.selected_pods,
        &l.selected_containers,
        p,
    );
    let resume = back_to_bottom || results.cleared;
    if resume {
        l.query.follow = true;
        l.query.previous = false;
        l.search.paused_follow = false;
    }
    log_rows(
        ui,
        &mut l.search.index,
        LogRowsOptions {
            jump: if resume { None } else { results.jump },
            bottom: resume,
            active: l.search.active,
            pattern: l.search.pattern.as_ref(),
            follow: l.query.follow && !l.query.previous && !l.search.paused_follow,
            wrap: l.wrap,
            font_size,
            empty: empty && l.search.text.is_empty(),
        },
        p,
    );
    if l.query != l.started {
        l.stream = LogStream::start(conn, l.query.clone(), ui.ctx().clone());
        l.started = l.query.clone();
        l.search.index = LogIndex::default();
        l.search.active = None;
        ui.ctx().request_repaint();
    }
}

fn log_source_menu(ui: &mut egui::Ui, label: &str, width: f32, p: &Palette, add: impl FnOnce(&mut egui::Ui)) {
    super::select(ui, label, width, p, |ui| {
        ui.set_max_width(ui.min_rect().width());
        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
        egui::ScrollArea::vertical()
            .max_height(320.0)
            .auto_shrink([false, true])
            .show(ui, add);
    });
}

fn log_multi_select(
    ui: &mut egui::Ui,
    selection: &mut BTreeSet<String>,
    sources: Option<&[String]>,
    all_label: &str,
    plural: &str,
    width: f32,
    p: &Palette,
) -> bool {
    let items = sources.unwrap_or_default();
    let mut changed = false;
    if sources.is_some() {
        let before = selection.len();
        selection.retain(|name| items.binary_search(name).is_ok());
        changed |= selection.len() != before;
    }
    let label = match selection.len() {
        0 => all_label.to_string(),
        1 => selection.iter().next().cloned().unwrap_or_default(),
        n => format!("{n} {plural}"),
    };
    super::select_multi(ui, &label, width, p, |ui| {
        ui.set_max_width(ui.min_rect().width());
        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
        egui::ScrollArea::vertical()
            .max_height(320.0)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = space::XS;
                let mut all = selection.is_empty();
                if super::checkbox(ui, &mut all, all_label, p).changed() {
                    selection.clear();
                    changed = true;
                }
                if !items.is_empty() {
                    ui.separator();
                }
                for name in items {
                    let mut checked = selection.contains(name);
                    if super::checkbox(ui, &mut checked, name, p).changed() {
                        if checked {
                            selection.insert(name.clone());
                        } else {
                            selection.remove(name);
                        }
                        if !items.is_empty() && selection.len() == items.len() {
                            selection.clear();
                        }
                        changed = true;
                    }
                }
            });
    });
    changed
}

fn log_search(
    ui: &mut egui::Ui,
    search: &mut LogSearch,
    buffer: &Mutex<LogBuffer>,
    selected_pods: &BTreeSet<String>,
    selected_containers: &BTreeSet<String>,
    p: &Palette,
) -> LogSearchResults {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(space::M, space::XS);
        ui.set_row_height(size::CONTROL);
        ui.spacing_mut().interact_size.y = size::CONTROL;
        let field_width = (ui.available_width() * 0.30).clamp(super::width::SEARCH * 0.65, super::width::LOG_SEARCH);
        let previous_mode = search.mode;
        let previous = search.text.clone();
        // ⌘F or Ctrl+F on macOS, Ctrl+F elsewhere. The Logs tab is the only one on screen that
        // takes it: the dock shows one tab at a time.
        let find = ui.input_mut(|i| {
            i.consume_key(egui::Modifiers::COMMAND, egui::Key::F) | i.consume_key(egui::Modifiers::CTRL, egui::Key::F)
        });
        if find {
            super::selection::request(ui.ctx());
        }
        // A highlight over several lines searches for the first: matches are found line by line.
        let highlighted = super::selection::take(ui.ctx())
            .and_then(|text| text.lines().find(|line| !line.trim().is_empty()).map(str::to_owned));
        let found_highlight = highlighted.is_some();
        // The highlight is text to find as it stands, not a pattern.
        let mut left_regex = false;
        if let Some(text) = highlighted {
            search.text = text;
            left_regex = std::mem::take(&mut search.regex);
        }
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = space::XS;
            for (mode, icon, label) in [
                (LogSearchMode::Filter, super::Icon::Filter, "Filter"),
                (LogSearchMode::Search, super::Icon::Search, "Search"),
            ] {
                let selected = search.mode == mode;
                let response = log_option(ui, icon, label, selected, p);
                response.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, true, selected, label));
                if response.clicked() {
                    search.mode = mode;
                }
            }
        });
        let field = super::search_field(ui, &mut search.text, "Search logs", field_width, p);
        if find || found_highlight {
            // All selected, so that typing starts a new search.
            select_all(ui.ctx(), field.id, &search.text);
            field.request_focus();
        }
        let advanced = search.mode == LogSearchMode::Search;
        let options_changed = advanced
            && ui
                .horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = space::XS;
                    let case = log_toggle(ui, super::Icon::MatchCase, "Match case", &mut search.case_sensitive, p);
                    let word = log_toggle(ui, super::Icon::WholeWord, "Whole word", &mut search.whole_word, p);
                    let regex = log_toggle(ui, super::Icon::Regex, "Regex", &mut search.regex, p);
                    case || word || regex
                })
                .inner;
        let has_query = !search.text.is_empty();
        let cleared = !previous.is_empty() && !has_query;
        if previous != search.text || options_changed || left_regex || search.mode != previous_mode {
            search.update_pattern();
            search.paused_follow = has_query;
        }
        if let Some(error) = &search.error {
            ui.colored_label(p.error, "Invalid search pattern").on_hover_text(error);
        }
        search.index.update(
            buffer,
            selected_pods,
            selected_containers,
            search.pattern.as_ref(),
            has_query.then_some(search.mode),
        );
        if !advanced {
            if has_query {
                ui.label(RichText::new(format!("{} matching lines", search.index.rows.len())).color(p.muted));
            }
            return LogSearchResults { jump: None, cleared };
        }
        let jump = ui
            .horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = space::XS;
                log_find_navigation(ui, search, field, p)
            })
            .inner;
        LogSearchResults { jump, cleared }
    })
    .inner
}

/// Selects everything in the text field `id`.
fn select_all(ctx: &egui::Context, id: egui::Id, text: &str) {
    let mut state = egui::text_edit::TextEditState::load(ctx, id).unwrap_or_default();
    state.cursor.set_char_range(Some(egui::text::CCursorRange::two(
        egui::text::CCursor::new(0),
        egui::text::CCursor::new(text.chars().count()),
    )));
    state.store(ctx, id);
}

fn log_option(ui: &mut egui::Ui, icon: super::Icon, label: &str, selected: bool, p: &Palette) -> egui::Response {
    let button = super::Button::new("", p).icon(icon).square().name(label);
    ui.add(if selected { button.primary() } else { button })
        .on_hover_text(label)
}

fn log_toggle(ui: &mut egui::Ui, icon: super::Icon, label: &str, selected: &mut bool, p: &Palette) -> bool {
    let response = log_option(ui, icon, label, *selected, p);
    let clicked = response.clicked();
    *selected ^= clicked;
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, ui.is_enabled(), *selected, label));
    clicked
}

fn log_find_navigation(ui: &mut egui::Ui, search: &mut LogSearch, field: egui::Response, p: &Palette) -> Option<usize> {
    let rows = &search.index.rows;
    let base = rows.front().map_or(0, |r| r.through - r.matches);
    let total = rows.back().map_or(0, |r| r.through - base);
    let mut current = search.active.and_then(|(id, occurrence)| {
        let row = rows.binary_search_by_key(&id, |row| row.id).ok()?;
        (occurrence < rows[row].matches).then(|| rows[row].through - rows[row].matches - base + occurrence)
    });
    let enter = (field.has_focus() || field.lost_focus())
        .then(|| {
            ui.input(|i| {
                i.events.iter().find_map(|event| match event {
                    egui::Event::Key {
                        key: egui::Key::Enter,
                        pressed: true,
                        modifiers,
                        ..
                    } => Some(modifiers.shift),
                    _ => None,
                })
            })
        })
        .flatten();
    if enter.is_some() {
        field.request_focus();
    }
    let arrow = |ui: &mut egui::Ui, icon, name, hint| {
        ui.add_enabled(total > 0, super::Button::new("", p).icon(icon).square().name(name))
            .on_hover_text(hint)
            .clicked()
    };
    let previous = arrow(
        ui,
        super::Icon::ChevronLeft,
        "Previous match",
        "Previous match (Shift+Enter)",
    ) || enter == Some(true);
    let next = arrow(ui, super::Icon::ChevronRight, "Next match", "Next match (Enter)") || enter == Some(false);
    if total == 0 {
        search.active = None;
        ui.label(RichText::new("0 matches").color(p.muted));
        return None;
    }
    if previous {
        current = Some(current.map_or(total - 1, |i| (i + total - 1) % total));
    } else if next {
        current = Some(current.map_or(0, |i| (i + 1) % total));
    }
    let position = current.unwrap_or_default();
    ui.label(RichText::new(format!("{} of {total}", position + 1)).color(p.muted));
    let row = rows.partition_point(|r| r.through <= base + position);
    let item = &rows[row];
    let occurrence = base + position - (item.through - item.matches);
    let active = Some((item.id, occurrence));
    let jump = previous || next || (search.paused_follow && active != search.active);
    search.active = active;
    if jump {
        search.paused_follow = true;
    }
    jump.then_some(row)
}

struct LogRowsOptions<'a> {
    jump: Option<usize>,
    bottom: bool,
    active: Option<(usize, usize)>,
    pattern: Option<&'a regex::Regex>,
    follow: bool,
    wrap: bool,
    font_size: f32,
    empty: bool,
}

fn log_match_job(
    text: &str,
    pattern: &regex::Regex,
    base: egui::TextFormat,
    fill: egui::Color32,
    active: Option<(usize, egui::Color32)>,
) -> egui::text::LayoutJob {
    let highlight = egui::TextFormat {
        background: fill,
        ..base.clone()
    };
    let mut job = egui::text::LayoutJob::default();
    let mut start = 0;
    for (index, matched) in pattern.find_iter(text).enumerate() {
        if start < matched.start() {
            job.append(&text[start..matched.start()], 0.0, base.clone());
        }
        let mut format = highlight.clone();
        if let Some((_, color)) = active.filter(|(current, _)| *current == index) {
            format.background = color;
        }
        job.append(matched.as_str(), 0.0, format);
        start = matched.end();
    }
    if start < text.len() {
        job.append(&text[start..], 0.0, base);
    }
    job
}

fn log_rows(ui: &mut egui::Ui, index: &mut LogIndex, options: LogRowsOptions<'_>, p: &Palette) {
    let rows = &index.rows;
    ui.add_space(space::S);
    egui::Frame::new()
        .fill(p.terminal_bg)
        .stroke(egui::Stroke::new(1.0, p.border))
        .corner_radius(super::radius::M)
        .inner_margin(margin_xy(space::M, space::S))
        .show(ui, |ui| {
            if rows.is_empty() && options.empty {
                ui.set_min_size(ui.available_size());
                ui.label(RichText::new("No logs").color(p.muted));
                return;
            }
            let font = egui::FontId::monospace(options.font_size);
            let row_h = ui.fonts_mut(|f| f.row_height(&font));
            let draw_line = |ui: &mut egui::Ui, index, row: &LogRow| {
                let text = row.line.text.as_str();
                let wrap_mode = if options.wrap {
                    egui::TextWrapMode::Wrap
                } else {
                    egui::TextWrapMode::Extend
                };
                if let Some(pattern) = options.pattern.filter(|_| row.matches > 0) {
                    let active = options
                        .active
                        .filter(|(id, _)| *id == row.id)
                        .map(|(_, occurrence)| occurrence);
                    let base = egui::TextFormat::simple(font.clone(), p.terminal_fg);
                    let job = log_match_job(
                        text,
                        pattern,
                        base,
                        p.tint(p.warning, p.terminal_bg, 0.22),
                        active.map(|index| (index, p.tint(p.accent, p.terminal_bg, 0.38))),
                    );
                    let target = active
                        .filter(|_| options.jump == Some(index))
                        .and_then(|occurrence| pattern.find_iter(text).nth(occurrence));
                    if let Some(target) = target {
                        let galley = egui::WidgetText::from(job).into_galley(
                            ui,
                            Some(wrap_mode),
                            ui.available_width(),
                            font.clone(),
                        );
                        let start = text[..target.start()].chars().count();
                        let end = start + target.as_str().chars().count();
                        let start = galley.pos_from_cursor(egui::text::CCursor {
                            index: start.into(),
                            prefer_next_row: true,
                        });
                        let end = galley.pos_from_cursor(egui::text::CCursor::new(end));
                        let rect = start.union(end);
                        let response = ui.add(egui::Label::new(galley));
                        ui.scroll_to_rect_animation(
                            rect.translate(response.rect.min.to_vec2()),
                            Some(Align::Center),
                            egui::style::ScrollAnimation::none(),
                        );
                    } else {
                        ui.add(egui::Label::new(job).wrap_mode(wrap_mode));
                    }
                } else {
                    let text = RichText::new(text).font(font.clone()).color(p.terminal_fg);
                    ui.add(egui::Label::new(text).wrap_mode(wrap_mode));
                }
            };
            // Each row's widgets are named after its line, not after where it is drawn, so that a
            // highlight stays on its line while new ones push it along.
            let draw = |ui: &mut egui::Ui, index, row: &LogRow| {
                let id = ui.scope_id().with(("log-line", row.id));
                ui.scope_builder(egui::UiBuilder::new().scope_id(id), |ui| draw_line(ui, index, row));
            };
            if options.wrap {
                let area = egui::ScrollArea::vertical()
                    .id_salt("wrapped")
                    .stick_to_bottom(options.follow);
                super::scroll_within(ui, space::M, area, |area, ui| {
                    area.show_viewport(ui, |ui, viewport| {
                        let spacing = ui.spacing().item_spacing.y;
                        let layout = (
                            ui.available_width(),
                            options.font_size,
                            ui.ctx().pixels_per_point(),
                            row_h,
                            spacing,
                        );
                        let wrapped = &mut index.wrapped;
                        if wrapped.layout != Some(layout) {
                            wrapped.layout = Some(layout);
                            wrapped.offsets.clear();
                        }
                        let offsets = &mut wrapped.offsets;
                        if offsets.is_empty() {
                            offsets.push_back(0.0);
                        }
                        while offsets.len() <= rows.len() {
                            offsets.push_back(offsets[offsets.len() - 1] + f64::from(row_h + spacing));
                        }
                        let origin = offsets[0];
                        let first = offsets
                            .partition_point(|y| *y <= origin + f64::from(viewport.min.y))
                            .saturating_sub(1)
                            .min(rows.len().saturating_sub(1));
                        // Measure the rows above a jump before centering the hit. A previously
                        // unseen wrapped line there can otherwise push it out of the viewport.
                        let page = (viewport.height() / row_h).ceil() as usize + 2;
                        let start = options
                            .jump
                            .map_or_else(|| first.saturating_sub(1), |row| row.saturating_sub(page));
                        let top = ui.cursor().top();
                        ui.add_space((offsets[start] - origin) as f32);
                        let mut end = start;
                        let mut delta = 0.0;
                        while end < rows.len() {
                            let before = ui.cursor().top();
                            if end > options.jump.unwrap_or(first)
                                && (options.jump.is_some() || before - top > viewport.max.y + row_h)
                            {
                                break;
                            }
                            draw(ui, end, &rows[end]);
                            let measured = f64::from(ui.cursor().top() - before);
                            end += 1;
                            let next = offsets[end - 1] + measured;
                            delta = next - offsets[end];
                            offsets[end] = next;
                        }
                        if delta.abs() > 0.001 {
                            for y in offsets.range_mut(end + 1..) {
                                *y += delta;
                            }
                            ui.ctx().request_repaint();
                        }
                        // The rows below those drawn keep their room, so the scroll bar covers the
                        // whole log. Only what is left of it: the content ends where the log does.
                        let drawn = f64::from(ui.cursor().top() - top);
                        let total = offsets[rows.len()] - origin - f64::from(spacing);
                        ui.add_space((total - drawn).max(0.0) as f32);
                        if options.bottom {
                            ui.scroll_to_rect_animation(
                                ui.min_rect(),
                                Some(Align::BOTTOM),
                                egui::style::ScrollAnimation::none(),
                            );
                        }
                    })
                });
            } else {
                let mut area = egui::ScrollArea::both()
                    .id_salt("unwrapped")
                    .stick_to_bottom(options.follow);
                if options.bottom {
                    let end = rows.len().saturating_sub(1) as f32 * (row_h + ui.spacing().item_spacing.y);
                    area = area.vertical_scroll_offset(end).horizontal_scroll_offset(0.0);
                } else if let Some(index) = options.jump {
                    let row_y = index as f32 * (row_h + ui.spacing().item_spacing.y);
                    area = area.vertical_scroll_offset((row_y - ui.available_height() * 0.5).max(0.0));
                }
                super::scroll_within(ui, space::M, area, |area, ui| {
                    area.show_rows(ui, row_h, rows.len(), |ui, range| {
                        for index in range {
                            draw(ui, index, &rows[index]);
                        }
                        super::selection::scroll_along(ui);
                    })
                });
            }
        });
}

fn edit_tab(ui: &mut egui::Ui, e: &mut EditTab, conn: &Arc<Connection>, p: &Palette) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(e.obj.label()).semibold());
        let dirty = e.text != e.original;
        if dirty {
            ui.label(RichText::new("• modified").color(p.pending));
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = space::S;
            let busy = e.saving.is_some();
            if ui
                .add_enabled(
                    dirty && !busy,
                    super::Button::new("", p)
                        .icon(super::Icon::Save)
                        .square()
                        .primary()
                        .name("Save"),
                )
                .on_hover_text("Save")
                .clicked()
            {
                // Formatting only runs when it can keep everything; a document it refuses is saved as typed.
                if let Ok(formatted) = util::format_yaml(&e.text) {
                    e.text = formatted;
                }
                let (c, text) = (conn.clone(), e.text.clone());
                e.message = None;
                e.saving = Some(Task::spawn(ui.ctx(), async move { ops::replace_yaml(c, text).await }));
            }
            if ui
                .add_enabled(
                    dirty && !busy,
                    super::Button::new("", p)
                        .icon(super::Icon::Undo)
                        .square()
                        .name("Revert"),
                )
                .on_hover_text("Revert changes")
                .clicked()
            {
                e.text = e.original.clone();
                e.show_diff = false;
                e.error = None;
            }
            if ui
                .add(
                    super::Button::new("", p)
                        .icon(super::Icon::Lines)
                        .square()
                        .name("Format"),
                )
                .on_hover_text(
                    "Format: sort the top-level fields and re-indent. Documents with comments are left alone.",
                )
                .clicked()
            {
                match util::format_yaml(&e.text) {
                    Ok(formatted) => {
                        e.text = formatted;
                        e.error = None;
                    }
                    Err(err) => e.error = Some(format!("{err:#}")),
                }
            }
            if ui
                .add(
                    super::Button::new("", p)
                        .icon(super::Icon::Reload)
                        .square()
                        .name("Reload"),
                )
                .on_hover_text("Reload: discard edits and load the latest version")
                .clicked()
                && let Some(o) = conn
                    .store(&e.obj.key)
                    .and_then(|s| s.get(&e.obj.namespace, &e.obj.name))
            {
                e.text = util::to_yaml(&o, conn.resource(&e.obj.key).map(|i| i.resource).as_ref());
                e.original = e.text.clone();
                e.show_diff = false;
                e.error = None;
            }
            let diff_btn = super::Button::new("", p)
                .icon(super::Icon::Diff)
                .square()
                .name("See changes");
            if ui
                .add_enabled(
                    dirty || e.show_diff,
                    if e.show_diff { diff_btn.primary() } else { diff_btn },
                )
                .on_hover_text(if e.show_diff {
                    "Hide changes"
                } else {
                    "See changes (diff)"
                })
                .clicked()
            {
                e.show_diff = !e.show_diff;
            }
            let find_btn = super::Button::new("", p)
                .icon(super::Icon::Search)
                .square()
                .name("Find");
            if ui
                .add_enabled(
                    !e.show_diff,
                    if !e.show_diff && e.editor.find_open() {
                        find_btn.primary()
                    } else {
                        find_btn
                    },
                )
                .on_hover_text("Find (Ctrl+F)")
                .clicked()
            {
                e.editor.toggle_find(ui.ctx(), &e.text);
            }
            if busy {
                ui.add(egui::Spinner::new());
            }
        });
    });
    ui.add_space(space::XS);
    if let Some(err) = &e.error {
        ui.colored_label(p.error, err);
    }
    if let Some(msg) = &e.message {
        ui.colored_label(p.ok, msg);
    }
    // Read-only while the save is on its way: the text being sent must not change under it.
    let editable = e.saving.is_none();
    if !editable {
        ui.label(
            RichText::new("Saving… the text is read-only until the save finishes")
                .color(p.muted)
                .size(12.0),
        );
    }
    if e.show_diff {
        yaml_diff_view(ui, &e.original, &e.text, p);
        return;
    }
    e.editor.show_find_bar(ui, &mut e.text, editable, p);
    let fill = ui.available_height();
    super::scroll_within(ui, space::M, egui::ScrollArea::vertical(), |area, ui| {
        area.show(ui, |ui| {
            e.editor.set_min_height(fill);
            e.editor.show(ui, &mut e.text, conn, editable, p);
        })
    });
}

enum DiffRow {
    Skipped(usize),
    Pair {
        left: Option<(usize, String)>,
        right: Option<(usize, String)>,
        changed: bool,
    },
}

/// Converts unified diff lines into paired left/right rows with 1-based line numbers for each side.
/// Consecutive removed/added runs are zipped together so modified lines sit directly across from
/// each other.
fn side_by_side_diff(lines: &[crate::loadtest::fixer::Line]) -> Vec<DiffRow> {
    use crate::loadtest::fixer::Line;
    let mut rows = Vec::new();
    let mut left_no = 1usize;
    let mut right_no = 1usize;
    let mut i = 0;
    while i < lines.len() {
        match &lines[i] {
            Line::Skipped(count) => {
                rows.push(DiffRow::Skipped(*count));
                left_no += count;
                right_no += count;
                i += 1;
            }
            Line::Same(text) => {
                rows.push(DiffRow::Pair {
                    left: Some((left_no, text.clone())),
                    right: Some((right_no, text.clone())),
                    changed: false,
                });
                left_no += 1;
                right_no += 1;
                i += 1;
            }
            Line::Removed(_) | Line::Added(_) => {
                let mut removed = Vec::new();
                while let Some(Line::Removed(text)) = lines.get(i) {
                    removed.push((left_no, text.clone()));
                    left_no += 1;
                    i += 1;
                }
                let mut added = Vec::new();
                while let Some(Line::Added(text)) = lines.get(i) {
                    added.push((right_no, text.clone()));
                    right_no += 1;
                    i += 1;
                }
                let max_len = removed.len().max(added.len());
                for idx in 0..max_len {
                    rows.push(DiffRow::Pair {
                        left: removed.get(idx).cloned(),
                        right: added.get(idx).cloned(),
                        changed: true,
                    });
                }
            }
        }
    }
    rows
}

/// Byte range in `a` and `b` that differs after stripping their shared prefix and suffix.
fn inline_diff_span(a: &str, b: &str) -> (std::ops::Range<usize>, std::ops::Range<usize>) {
    let prefix = a
        .char_indices()
        .zip(b.chars())
        .take_while(|&((_, ca), cb)| ca == cb)
        .map(|((i, ca), _)| i + ca.len_utf8())
        .last()
        .unwrap_or(0);
    let a_rest = &a[prefix..];
    let b_rest = &b[prefix..];
    let suffix = a_rest
        .chars()
        .rev()
        .zip(b_rest.chars().rev())
        .take_while(|(ca, cb)| ca == cb)
        .map(|(ca, _)| ca.len_utf8())
        .sum::<usize>();
    (prefix..a.len() - suffix, prefix..b.len() - suffix)
}

fn yaml_diff_view(ui: &mut egui::Ui, original: &str, current: &str, p: &Palette) {
    use crate::loadtest::fixer::{Line, diff};

    let lines = diff(original, current);
    let added = lines.iter().filter(|l| matches!(l, Line::Added(_))).count();
    let removed = lines.iter().filter(|l| matches!(l, Line::Removed(_))).count();
    let rows = side_by_side_diff(&lines);

    egui::Frame::new()
        .fill(p.panel)
        .stroke(egui::Stroke::new(1.0, p.border))
        .corner_radius(super::radius::M)
        .inner_margin(super::margin_xy(space::S, space::XS))
        .show(ui, |ui| {
            let total_w = ui.available_width();
            let half_w = (total_w - 1.0) * 0.5;
            let (rect, _) = ui.allocate_exact_size(egui::vec2(total_w, 20.0), egui::Sense::hover());
            let font_label = egui::FontId::proportional(super::text::S);
            let painter = ui.painter();
            painter.text(
                egui::pos2(rect.left() + space::XS, rect.center().y),
                egui::Align2::LEFT_CENTER,
                "Original",
                font_label.clone(),
                p.muted,
            );
            painter.text(
                egui::pos2(rect.left() + half_w - space::S, rect.center().y),
                egui::Align2::RIGHT_CENTER,
                format!("−{removed}"),
                font_label.clone(),
                p.error,
            );
            painter.line_segment(
                [
                    egui::pos2(rect.left() + half_w, rect.top()),
                    egui::pos2(rect.left() + half_w, rect.bottom()),
                ],
                egui::Stroke::new(1.0, p.border),
            );
            painter.text(
                egui::pos2(rect.left() + half_w + space::S, rect.center().y),
                egui::Align2::LEFT_CENTER,
                "Modified",
                font_label.clone(),
                p.muted,
            );
            painter.text(
                egui::pos2(rect.right() - space::XS, rect.center().y),
                egui::Align2::RIGHT_CENTER,
                format!("+{added}"),
                font_label,
                p.ok,
            );
        });
    ui.add_space(space::XS);

    if original == current {
        ui.add_space(space::M);
        ui.label(RichText::new("No changes from the original YAML.").color(p.muted));
        return;
    }

    let font = egui::TextStyle::Monospace.resolve(ui.style());
    let row_h = ui.fonts_mut(|f| f.row_height(&font)) + 4.0;
    let num_w = 38.0;
    let mark_w = 16.0;
    let gutter_w = num_w + mark_w;

    super::scroll_within(ui, space::M, egui::ScrollArea::vertical(), |area, ui| {
        area.show(ui, |ui| {
            let total_w = ui.available_width();
            let half_w = (total_w - 1.0) * 0.5;
            for row in &rows {
                match row {
                    DiffRow::Skipped(count) => {
                        let label = format!("⋯ {count} unchanged line{}", if *count == 1 { "" } else { "s" });
                        let (rect, _) = ui.allocate_exact_size(egui::vec2(total_w, row_h), egui::Sense::hover());
                        ui.painter().rect_filled(rect, 0.0, p.tint(p.muted, p.bg, 0.08));
                        ui.painter().text(
                            rect.left_center() + egui::vec2(space::S, 0.0),
                            egui::Align2::LEFT_CENTER,
                            label,
                            font.clone(),
                            p.muted,
                        );
                    }
                    DiffRow::Pair { left, right, changed } => {
                        let (rect, _) = ui.allocate_exact_size(egui::vec2(total_w, row_h), egui::Sense::hover());
                        let left_rect = egui::Rect::from_min_size(rect.min, egui::vec2(half_w, row_h));
                        let right_rect = egui::Rect::from_min_size(
                            egui::pos2(rect.left() + half_w + 1.0, rect.top()),
                            egui::vec2(half_w, row_h),
                        );

                        let (left_span, right_span) = match (changed, left, right) {
                            (true, Some((_, a)), Some((_, b))) => {
                                let (la, rb) = inline_diff_span(a, b);
                                (Some(la), Some(rb))
                            }
                            _ => (None, None),
                        };

                        let paint_cell =
                            |cell: egui::Rect,
                             entry: &Option<(usize, String)>,
                             is_left: bool,
                             span: Option<std::ops::Range<usize>>| {
                                let painter = ui.painter().with_clip_rect(cell);
                                match entry {
                                    None => {
                                        painter.rect_filled(cell, 0.0, p.tint(p.muted, p.bg, 0.06));
                                    }
                                    Some((line_no, text)) => {
                                        let (bg, hi_bg, marker, marker_color, text_color) = if *changed {
                                            if is_left {
                                                (
                                                    p.error.gamma_multiply(0.14),
                                                    p.error.gamma_multiply(0.34),
                                                    "-",
                                                    p.error,
                                                    p.text,
                                                )
                                            } else {
                                                (
                                                    p.ok.gamma_multiply(0.14),
                                                    p.ok.gamma_multiply(0.34),
                                                    "+",
                                                    p.ok,
                                                    p.text,
                                                )
                                            }
                                        } else {
                                            (
                                                egui::Color32::TRANSPARENT,
                                                egui::Color32::TRANSPARENT,
                                                " ",
                                                p.muted,
                                                p.muted,
                                            )
                                        };
                                        if bg != egui::Color32::TRANSPARENT {
                                            painter.rect_filled(cell, 0.0, bg);
                                        }
                                        painter.text(
                                            egui::pos2(cell.left() + num_w - 6.0, cell.center().y),
                                            egui::Align2::RIGHT_CENTER,
                                            line_no.to_string(),
                                            font.clone(),
                                            if *changed { marker_color } else { p.muted },
                                        );
                                        painter.text(
                                            egui::pos2(cell.left() + num_w + mark_w * 0.5, cell.center().y),
                                            egui::Align2::CENTER_CENTER,
                                            marker,
                                            font.clone(),
                                            marker_color,
                                        );
                                        let mut job = egui::text::LayoutJob::default();
                                        let base = egui::TextFormat::simple(font.clone(), text_color);
                                        if let Some(r) = span.filter(|r| !r.is_empty()) {
                                            job.append(&text[..r.start], 0.0, base.clone());
                                            let mut hi = base.clone();
                                            hi.background = hi_bg;
                                            job.append(&text[r.start..r.end], 0.0, hi);
                                            job.append(&text[r.end..], 0.0, base);
                                        } else {
                                            job.append(text, 0.0, base);
                                        }
                                        let galley = ui.fonts_mut(|f| f.layout_job(job));
                                        painter.galley(
                                            egui::pos2(cell.left() + gutter_w, cell.center().y - galley.size().y * 0.5),
                                            galley,
                                            text_color,
                                        );
                                    }
                                }
                            };

                        paint_cell(left_rect, left, true, left_span);
                        ui.painter().line_segment(
                            [
                                egui::pos2(rect.left() + half_w, rect.top()),
                                egui::pos2(rect.left() + half_w, rect.bottom()),
                            ],
                            egui::Stroke::new(1.0, p.border),
                        );
                        paint_cell(right_rect, right, false, right_span);
                    }
                }
            }
        })
    });
}

fn create_tab(ui: &mut egui::Ui, c: &mut CreateTab, conn: &Arc<Connection>, p: &Palette) {
    ui.horizontal(|ui| {
        ui.label("Template");
        super::select(ui, "Choose", 180.0, p, |ui| {
            for (name, body) in TEMPLATES {
                if ui.selectable_label(false, *name).clicked() {
                    c.text = body.replace("{ns}", &c.namespace);
                }
            }
        });
        ui.label(RichText::new(format!("Default namespace: {}", c.namespace)).color(p.muted));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = space::S;
            let busy = c.creating.is_some();
            if ui
                .add_enabled(
                    !busy,
                    super::Button::new("", p)
                        .icon(super::Icon::Plus)
                        .square()
                        .primary()
                        .name("Create"),
                )
                .on_hover_text("Create")
                .clicked()
            {
                if let Ok(formatted) = util::format_yaml(&c.text) {
                    c.text = formatted;
                }
                let (conn, text, ns) = (conn.clone(), c.text.clone(), c.namespace.clone());
                c.message = None;
                c.creating = Some(Task::spawn(
                    ui.ctx(),
                    async move { ops::create_yaml(conn, text, ns).await },
                ));
            }
            if ui
                .add(
                    super::Button::new("", p)
                        .icon(super::Icon::Lines)
                        .square()
                        .name("Format"),
                )
                .on_hover_text(
                    "Format: sort the top-level fields and re-indent. Documents with comments are left alone.",
                )
                .clicked()
            {
                match util::format_yaml(&c.text) {
                    Ok(formatted) => {
                        c.text = formatted;
                        c.error = None;
                    }
                    Err(err) => c.error = Some(format!("{err:#}")),
                }
            }
            let find_btn = super::Button::new("", p)
                .icon(super::Icon::Search)
                .square()
                .name("Find");
            if ui
                .add(if c.editor.find_open() {
                    find_btn.primary()
                } else {
                    find_btn
                })
                .on_hover_text("Find (Ctrl+F)")
                .clicked()
            {
                c.editor.toggle_find(ui.ctx(), &c.text);
            }
            if busy {
                ui.add(egui::Spinner::new());
            }
        });
    });
    ui.add_space(space::XS);
    if let Some(err) = &c.error {
        ui.colored_label(p.error, err);
    }
    if let Some(msg) = &c.message {
        ui.colored_label(p.ok, msg);
    }
    // Read-only while the object is being created.
    let editable = c.creating.is_none();
    c.editor.show_find_bar(ui, &mut c.text, editable, p);
    let fill = ui.available_height();
    super::scroll_within(ui, space::M, egui::ScrollArea::vertical(), |area, ui| {
        area.show(ui, |ui| {
            c.editor.set_min_height(fill);
            c.editor.show(ui, &mut c.text, conn, editable, p);
        })
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::k8s::logs::LogLine;
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable as _;

    #[test]
    fn log_highlight_covers_only_literal_matches_and_keeps_original_text() {
        let text = "starting: Érror.1, érrorX1, érror.1; done";
        let pattern = regex::RegexBuilder::new(&regex::escape("érror.1"))
            .case_insensitive(true)
            .build()
            .unwrap();
        let fill = egui::Color32::YELLOW;
        let active = egui::Color32::BLUE;
        let job = log_match_job(text, &pattern, egui::TextFormat::default(), fill, Some((1, active)));
        let highlights: Vec<_> = job
            .sections
            .iter()
            .filter(|section| section.format.background == fill)
            .map(|section| {
                let range = &section.byte_range;
                &job.text[range.start.0..range.end.0]
            })
            .collect();
        assert_eq!(job.text, text);
        assert_eq!(highlights, ["Érror.1"]);
        let section = job
            .sections
            .iter()
            .find(|section| section.format.background == active)
            .unwrap();
        assert_eq!(
            &job.text[section.byte_range.start.0..section.byte_range.end.0],
            "érror.1"
        );
    }

    #[test]
    fn log_navigation_centers_the_selected_text_inside_the_scroll_view() {
        for wrap in [false, true] {
            check_log_jump(wrap, false);
        }
    }

    #[test]
    fn saved_logs_are_written_line_by_line_beside_earlier_saves() {
        let dir = std::env::temp_dir().join(format!("kaleido-save-log-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let lines: VecDeque<_> = ["one", "สอง"]
            .into_iter()
            .map(|text| {
                Arc::new(LogLine {
                    text: text.into(),
                    pod: None,
                    container: None,
                })
            })
            .collect();
        let first = save_log(&dir, "web", &lines).unwrap();
        let second = save_log(&dir, "web", &VecDeque::new()).unwrap();
        assert_ne!(first, second);
        assert_eq!(std::fs::read_to_string(&first).unwrap(), "one\nสอง\n");
        assert_eq!(std::fs::read_to_string(&second).unwrap(), "\n");
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(save_log(&dir, "web", &lines).is_err());
    }

    #[test]
    fn a_highlight_dragged_to_the_edge_scrolls_the_log_along() {
        let text = "0123456789 ".repeat(100);
        let mut index = LogIndex {
            rows: VecDeque::from([LogRow {
                id: 0,
                line: Arc::new(LogLine {
                    text: text.clone(),
                    pod: None,
                    container: None,
                }),
                through: 0,
                matches: 0,
            }]),
            ..Default::default()
        };
        let mut h = Harness::builder()
            .with_size(egui::vec2(720.0, 360.0))
            .with_step_dt(0.05)
            .build_ui(|ui| {
                log_rows(
                    ui,
                    &mut index,
                    LogRowsOptions {
                        jump: None,
                        bottom: false,
                        active: None,
                        pattern: None,
                        follow: false,
                        wrap: false,
                        font_size: 12.0,
                        empty: false,
                    },
                    &crate::theme::THEMES[0].palette,
                );
            });
        h.run();
        let line = |h: &Harness<'_>| {
            h.output()
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(t) if t.galley.text() == text => Some((t.pos, shape.clip_rect)),
                    _ => None,
                })
                .expect("the line is painted")
        };
        let (start, view) = line(&h);
        let y = start.y + 4.0;

        h.drag_at(egui::pos2(start.x + 2.0, y));
        h.step();
        h.hover_at(egui::pos2(view.center().x, y));
        h.step();
        // Well past the right edge, and held there.
        h.hover_at(egui::pos2(view.right() + 200.0, y));
        for _ in 0..80 {
            h.step();
        }
        let (scrolled, _) = line(&h);
        assert!(scrolled.x < start.x - 500.0, "{start:?} -> {scrolled:?}");
        // The highlight went along: it holds far more than the box can show at once.
        h.event(egui::Event::Copy);
        h.step();
        let copied = h
            .output()
            .platform_output
            .commands
            .iter()
            .find_map(|command| match command {
                egui::OutputCommand::CopyText(copied) => Some(copied.clone()),
                _ => None,
            })
            .expect("the highlight is copied");
        assert!(copied.len() > 300, "{}", copied.len());

        // Back past the left edge, it scrolls back.
        h.drop_at(egui::pos2(view.center().x, y));
        h.step();
        h.drag_at(egui::pos2(view.center().x, y));
        h.step();
        h.hover_at(egui::pos2(view.left() - 100.0, y));
        for _ in 0..200 {
            h.step();
        }
        let (back, _) = line(&h);
        assert_eq!(back.x, start.x);
    }

    #[test]
    fn wrapped_context_above_the_hit_does_not_displace_a_jump() {
        check_log_jump(true, true);
    }

    fn check_log_jump(wrap: bool, long_context: bool) {
        let repeats = if long_context { 0 } else { 70 };
        let prefix = "log content ".repeat(repeats);
        let target = format!("{prefix}selected match{}", " more log content".repeat(repeats));
        let pattern = regex::Regex::new("selected match").unwrap();
        let rows: VecDeque<_> = (0..100)
            .map(|id| LogRow {
                id,
                line: Arc::new(LogLine {
                    text: match id {
                        50 => target.clone(),
                        48 if long_context => "long context ".repeat(500),
                        _ => "context".into(),
                    },
                    pod: None,
                    container: None,
                }),
                through: usize::from(id >= 50),
                matches: usize::from(id == 50),
            })
            .collect();

        let mut index = LogIndex {
            rows,
            ..Default::default()
        };
        let mut h = Harness::builder().with_size(egui::vec2(720.0, 360.0)).build_ui_state(
            |ui, next: &mut Option<usize>| {
                log_rows(
                    ui,
                    &mut index,
                    LogRowsOptions {
                        jump: next.take(),
                        bottom: false,
                        active: Some((50, 0)),
                        pattern: Some(&pattern),
                        follow: false,
                        wrap,
                        font_size: 12.0,
                        empty: false,
                    },
                    &crate::theme::THEMES[0].palette,
                );
            },
            None,
        );
        h.run();
        *h.state_mut() = Some(50);
        h.run();

        let (text, viewport) = h
            .output()
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.text() == target => Some((text, shape.clip_rect)),
                _ => None,
            })
            .expect("selected row should be painted");
        let start = prefix.chars().count();
        let caret = |index| {
            text.galley.pos_from_cursor(egui::text::CCursor {
                index: egui::text::CharIndex(index),
                prefer_next_row: true,
            })
        };
        let hit = caret(start).union(caret(start + "selected match".len()));
        let center = text.pos + hit.center().to_vec2();
        assert!(
            (center.y - viewport.center().y).abs() < 6.0,
            "wrap={wrap}: {center:?}, {viewport:?}"
        );
        if !wrap {
            assert!((center.x - viewport.center().x).abs() < 6.0, "{center:?}, {viewport:?}");
        }
    }

    #[test]
    fn find_shortcut_searches_what_is_highlighted_or_typed_in_both_modes() {
        let mut buffer = LogBuffer::default();
        for text in ["starting up", "ไทย v1 (deprecated)", "all done"] {
            buffer.lines.push_back(Arc::new(LogLine {
                text: text.into(),
                pod: None,
                container: None,
            }));
        }
        let buffer = Mutex::new(buffer);
        for (mode, modifiers) in [
            (LogSearchMode::Filter, egui::Modifiers::COMMAND),
            (LogSearchMode::Search, egui::Modifiers::CTRL),
        ] {
            let mut load_fonts = true;
            let mut h = Harness::builder()
                .with_max_steps(20)
                .with_size(egui::vec2(760.0, 360.0))
                .build_ui_state(
                    |ui, search: &mut LogSearch| {
                        if std::mem::take(&mut load_fonts) {
                            crate::theme::install_fonts(ui.ctx());
                            return;
                        }
                        let p = &crate::theme::THEMES[0].palette;
                        let results = log_search(ui, search, &buffer, &BTreeSet::new(), &BTreeSet::new(), p);
                        log_rows(
                            ui,
                            &mut search.index,
                            LogRowsOptions {
                                jump: results.jump,
                                bottom: results.cleared,
                                active: search.active,
                                pattern: search.pattern.as_ref(),
                                follow: false,
                                wrap: false,
                                font_size: 12.0,
                                empty: false,
                            },
                            p,
                        );
                    },
                    LogSearch {
                        mode,
                        regex: true,
                        ..Default::default()
                    },
                );
            h.run();

            // Nothing highlighted: the shortcut opens the field for typing.
            h.key_press_modifiers(modifiers, egui::Key::F);
            h.run();
            h.event(egui::Event::Text("done".into()));
            h.run();
            assert_eq!(h.state().text, "done");

            // Again, over an old search: typing replaces it.
            h.key_press_modifiers(modifiers, egui::Key::F);
            h.run();
            h.event(egui::Event::Text("x".into()));
            h.run();
            assert_eq!(h.state().text, "x");
            h.state_mut().text.clear();
            h.state_mut().update_pattern();
            h.run();

            // Drag over a line, then the shortcut: that text is searched for, as it stands.
            let line = h.get_by_label("ไทย v1 (deprecated)").rect();
            h.drag_at(line.left_center() + egui::vec2(0.5, 0.0));
            h.run();
            h.hover_at(line.right_center() - egui::vec2(0.5, 0.0));
            h.run();
            h.drop_at(line.right_center() - egui::vec2(0.5, 0.0));
            h.run();
            h.key_press_modifiers(modifiers, egui::Key::F);
            let mut copied = false;
            for _ in 0..4 {
                h.step();
                copied |= h
                    .output()
                    .platform_output
                    .commands
                    .iter()
                    .any(|command| matches!(command, egui::OutputCommand::CopyText(_)));
            }
            assert_eq!(h.state().text, "ไทย v1 (deprecated)");
            assert!(!h.state().regex);
            assert_eq!(h.state().index.rows.len() < 3, mode == LogSearchMode::Filter);
            assert!(!copied, "the clipboard must be left alone");
        }
    }

    #[test]
    fn a_highlight_stays_on_its_line_while_the_log_scrolls() {
        let line = |i: usize| {
            Arc::new(LogLine {
                text: format!("request {i} served"),
                pod: None,
                container: None,
            })
        };
        for wrap in [false, true] {
            let mut buffer = LogBuffer::default();
            buffer.lines.extend((0..100).map(line));
            let buffer = Mutex::new(buffer);
            let mut load_fonts = true;
            let mut h = Harness::builder()
                .with_max_steps(20)
                .with_size(egui::vec2(760.0, 360.0))
                .build_ui_state(
                    |ui, search: &mut LogSearch| {
                        if std::mem::take(&mut load_fonts) {
                            crate::theme::install_fonts(ui.ctx());
                            return;
                        }
                        let p = &crate::theme::THEMES[0].palette;
                        let results = log_search(ui, search, &buffer, &BTreeSet::new(), &BTreeSet::new(), p);
                        log_rows(
                            ui,
                            &mut search.index,
                            LogRowsOptions {
                                jump: results.jump,
                                bottom: results.cleared,
                                active: search.active,
                                pattern: search.pattern.as_ref(),
                                follow: true,
                                wrap,
                                font_size: 12.0,
                                empty: false,
                            },
                            p,
                        );
                    },
                    LogSearch::default(),
                );
            h.run();
            let last = buffer.lock().unwrap().lines.back().unwrap().text.clone();
            let newest = h.get_by_label(&last).rect();
            assert!(
                newest.min.y > 0.0 && newest.max.y < 360.0,
                "wrap {wrap}: following must show the newest line, it is at {newest:?}"
            );
            let target = format!(
                "request {} served",
                last.split(' ').nth(1).unwrap().parse::<usize>().unwrap() - 5
            );
            let rect = h.get_by_label(&target).rect();
            h.drag_at(rect.left_center() + egui::vec2(0.5, 0.0));
            h.run();
            h.hover_at(rect.right_center() - egui::vec2(0.5, 0.0));
            h.run();
            h.drop_at(rect.right_center() - egui::vec2(0.5, 0.0));
            h.run();
            // New lines push the highlighted one up.
            {
                let mut buffer = buffer.lock().unwrap();
                let next = buffer.lines.len();
                buffer.lines.extend((next..next + 3).map(line));
                buffer.revision += 1;
            }
            h.run();
            h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::F);
            h.run();
            assert_eq!(h.state().text, target, "wrap {wrap}");
        }
    }

    #[test]
    fn log_search_keeps_context_and_moves_between_matches_in_the_selected_pod() {
        let pod_a: Arc<str> = "pod-a".into();
        let pod_b: Arc<str> = "pod-b".into();
        let mut buffer = LogBuffer {
            pods: Some(vec![pod_a.to_string(), pod_b.to_string()]),
            ..Default::default()
        };
        for (pod, text) in [
            (&pod_a, "context at the beginning"),
            (&pod_a, "first ERROR, error and errors"),
            (&pod_b, "other pod error"),
        ] {
            buffer.lines.push_back(Arc::new(LogLine {
                text: text.into(),
                pod: Some(pod.clone()),
                container: None,
            }));
        }
        buffer.lines.extend((0..100).map(|i| {
            Arc::new(LogLine {
                text: format!("intervening line {i}"),
                pod: Some(pod_a.clone()),
                container: None,
            })
        }));
        buffer.lines.push_back(Arc::new(LogLine {
            text: "last error".into(),
            pod: Some(pod_a),
            container: None,
        }));

        let pods = buffer.pods.clone();
        let buffer = Mutex::new(buffer);
        for wrap in [false, true] {
            let mut load_fonts = true;
            // Let the scroll spring settle after jumping between distant matches.
            let mut h = Harness::builder()
                .with_max_steps(20)
                .with_size(egui::vec2(760.0, 360.0))
                .build_ui_state(
                    |ui, (search, pods_sel): &mut (LogSearch, BTreeSet<String>)| {
                        if std::mem::take(&mut load_fonts) {
                            crate::theme::install_fonts(ui.ctx());
                            return;
                        }
                        let p = &crate::theme::THEMES[0].palette;
                        if log_multi_select(
                            ui,
                            pods_sel,
                            pods.as_deref(),
                            "All pods",
                            "pods",
                            super::super::width::LOG_SOURCE_PICKER,
                            p,
                        ) {
                            search.active = None;
                        }
                        let results = log_search(ui, search, &buffer, pods_sel, &BTreeSet::new(), p);
                        log_rows(
                            ui,
                            &mut search.index,
                            LogRowsOptions {
                                jump: results.jump,
                                bottom: results.cleared,
                                active: search.active,
                                pattern: search.pattern.as_ref(),
                                follow: false,
                                wrap,
                                font_size: 12.0,
                                empty: false,
                            },
                            p,
                        );
                    },
                    (LogSearch::default(), BTreeSet::new()),
                );
            h.run();
            h.get_by_label("All pods").click();
            h.run();
            h.get_by_label("pod-a").click();
            h.run();
            h.key_press(egui::Key::Escape);
            h.run();
            let input = h.get_by(|node| node.placeholder() == Some("Search logs"));
            input.focus();
            input.type_text("error");
            h.run();
            assert!(h.query_by_label("2 matching lines").is_some());
            assert!(h.query_by_label("context at the beginning").is_none());
            assert!(h.query_by_label("other pod error").is_none());
            assert!(h.query_by_label("first ERROR, error and errors").is_some());

            h.get_by_label("Search").click();
            h.run();
            assert!(h.query_by_label("1 of 4").is_some());
            h.get_by_label("Whole word").click();
            h.run();
            assert!(h.query_by_label("1 of 3").is_some());
            assert!(h.query_by_label("context at the beginning").is_some());
            h.get_by_label("Next match").click();
            h.run();
            assert!(h.query_by_label("2 of 3").is_some());
            assert_eq!(h.state().0.active, Some((1, 1)));
            h.get_by_label("Match case").click();
            h.run();
            assert!(h.query_by_label("1 of 2").is_some());
            assert_eq!(h.state().0.active, Some((1, 0)));
            h.get_by_label("Match case").click();
            h.run();
            assert!(h.query_by_label("1 of 3").is_some());
            h.get_by_label("Match case").click();
            h.run();
            h.get_by_label("Previous match").click();
            h.run();
            assert!(h.query_by_label("2 of 2").is_some());
            let y = h.get_by_label("last error").rect().center().y;
            assert!((0.0..360.0).contains(&y), "wrap={wrap}, y={y}");
            h.get_by(|node| {
                node.role() == egui::accesskit::Role::TextInput && node.value().as_deref() == Some("error")
            })
            .focus();
            h.run();
            h.key_press(egui::Key::Enter);
            h.run();
            assert!(h.query_by_label("1 of 2").is_some());
            let y = h.get_by_label("first ERROR, error and errors").rect().center().y;
            assert!((0.0..360.0).contains(&y), "wrap={wrap}, y={y}");
            h.key_press_modifiers(egui::Modifiers::SHIFT, egui::Key::Enter);
            h.run();
            assert!(h.query_by_label("2 of 2").is_some());
            h.get_by_label("pod-a").click();
            h.run();
            h.get_by_label("All pods").click();
            h.run();
            assert!(h.query_by_label("1 of 3").is_some());
            h.get_by_label("Clear").click();
            h.run();
            let y = h.get_by_label("last error").rect().center().y;
            assert!((0.0..360.0).contains(&y), "clear with wrap={wrap}, y={y}");
        }
    }

    #[test]
    fn log_index_only_keeps_hits_in_the_retained_window() {
        let line = |text: &str| {
            Arc::new(LogLine {
                text: text.into(),
                pod: None,
                container: None,
            })
        };
        let buffer = Mutex::new(LogBuffer {
            lines: [line("x x"), line("other"), line("x")].into(),
            ..Default::default()
        });
        let mut index = LogIndex::default();
        let pattern = regex::Regex::new("x").unwrap();
        let update = |index: &mut LogIndex| {
            index.update(
                &buffer,
                &BTreeSet::new(),
                &BTreeSet::new(),
                Some(&pattern),
                Some(LogSearchMode::Search),
            )
        };
        update(&mut index);
        update(&mut index);
        assert_eq!(index.rows.len(), 3);
        assert_eq!(index.rows[2].through, 3);
        {
            let mut b = buffer.lock().unwrap();
            b.lines.pop_front();
            b.first_line += 1;
            b.lines.push_back(line("x x x"));
        }
        update(&mut index);
        assert_eq!(index.rows[0].id, 1);
        assert_eq!(index.rows[2].id, 3);
        assert_eq!(index.rows[2].through - index.rows[0].through, 4);
        assert_eq!(index.rows[2].matches, 3);
    }

    #[test]
    fn log_search_reports_invalid_regex_and_filter_keeps_literal_matching() {
        let mut search = LogSearch {
            text: "[".into(),
            mode: LogSearchMode::Search,
            regex: true,
            ..Default::default()
        };
        search.update_pattern();
        assert!(search.error.is_some());
        assert!(search.pattern.is_none());
        search.mode = LogSearchMode::Filter;
        search.update_pattern();
        assert!(search.error.is_none());
        assert!(search.pattern.as_ref().unwrap().is_match("["));
        search.mode = LogSearchMode::Search;
        search.text = "request-[0-9]+".into();
        search.update_pattern();
        assert!(search.pattern.as_ref().unwrap().is_match("request-1024"));
    }

    #[test]
    fn log_whole_word_search_respects_punctuation_and_case() {
        let mut search = LogSearch {
            text: "\"Ready\"".into(),
            mode: LogSearchMode::Search,
            whole_word: true,
            case_sensitive: true,
            ..Default::default()
        };
        let text = r#"{"method":"Ready","other":"ready","larger":"ReadyCheck","adjacent":x"Ready"}"#;
        search.update_pattern();
        let hits: Vec<_> = search
            .pattern
            .as_ref()
            .unwrap()
            .find_iter(text)
            .map(|found| found.as_str())
            .collect();
        assert_eq!(hits, ["\"Ready\""]);
        search.case_sensitive = false;
        search.update_pattern();
        assert_eq!(search.pattern.as_ref().unwrap().find_iter(text).count(), 2);
    }

    fn dock(titles: &[&str], active: usize) -> Dock {
        let mut dock = Dock::default();
        for title in titles {
            dock.open_tab(DockKind::create("default".into()));
            dock.tabs.last_mut().unwrap().title = (*title).to_string();
        }
        dock.active = active;
        dock
    }

    fn active(dock: &Dock) -> &str {
        &dock.tabs[dock.active].title
    }

    #[test]
    fn closing_another_tab_keeps_the_active_one() {
        // To the left of the active tab: the active one moves down a place with the rest.
        let mut d = dock(&["a", "b", "c"], 1);
        d.close_tab(0);
        assert_eq!(active(&d), "b");
        // To its right: nothing moves.
        let mut d = dock(&["a", "b", "c"], 1);
        d.close_tab(2);
        assert_eq!(active(&d), "b");
    }

    #[test]
    fn closing_the_active_tab_hands_over_to_its_neighbour() {
        let mut d = dock(&["a", "b", "c"], 1);
        d.close_tab(1);
        assert_eq!(active(&d), "c");
        d.close_tab(1);
        assert_eq!(active(&d), "a");
        d.close_tab(0);
        assert!(d.tabs.is_empty() && !d.open && d.active == 0);
        // Nothing left to close.
        d.close_tab(0);
    }
}
