//! The bottom dock: terminals, pod logs and YAML editors as tabs, like Lens' dock.

use super::{margin_xy, size, space};
use std::sync::Arc;

use eframe::egui::{self, Align, Layout, Margin, RichText};
use kube::api::DynamicObject;

use crate::app::{Action, ClusterView, ObjRef};
use crate::catalog::{self, ClusterEntry};
use crate::k8s::conn::Connection;
use crate::k8s::logs::{LogQuery, LogStream};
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
    search: String,
    wrap: bool,
    /// The query the current stream was started with; a change restarts the stream.
    started: LogQuery,
}

pub struct EditTab {
    pub obj: ObjRef,
    text: String,
    original: String,
    saving: Option<Task<DynamicObject>>,
    error: Option<String>,
    message: Option<String>,
    editor: yaml::Editor,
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
    pub fn open_tab(&mut self, kind: DockKind) {
        let title = match &kind {
            DockKind::Terminal(t) => t.label.clone(),
            DockKind::Logs(l) => format!("Logs: {}", l.query.pod),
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
            search: String::new(),
            wrap: false,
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
            let handle = ui.interact(edge, ui.id().with("dock-resize"), egui::Sense::drag());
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

fn logs_tab(
    ui: &mut egui::Ui,
    l: &mut LogsTab,
    conn: &Connection,
    font_size: f32,
    p: &Palette,
    actions: &mut Vec<Action>,
) {
    // Row 1: what is being read (left) and what to do with it (right). Row 2: how it streams.
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = space::M;
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if super::tool_button(ui, "Save…", p)
                .on_hover_text("Save the loaded lines to ~/Downloads")
                .clicked()
            {
                let mut text: String = {
                    let buffer = l.stream.buffer.lock().unwrap();
                    buffer.lines.iter().map(|line| format!("{line}\n")).collect()
                };
                if text.is_empty() {
                    text.push('\n');
                }
                let dir = dirs::download_dir().or_else(dirs::home_dir).unwrap_or_default();
                let stem = if l.query.container.is_empty() {
                    l.query.pod.clone()
                } else {
                    format!("{}-{}", l.query.pod, l.query.container)
                };
                let path = unused_path(&dir, &stem, "log");
                match std::fs::write(&path, text) {
                    Ok(()) => {
                        actions.push(Action::Toast(format!("Saved the logs to {}", path.display()), false));
                        let _ = open::that_detached(&dir);
                    }
                    Err(e) => actions.push(Action::Toast(
                        format!("Couldn't save the logs to {}: {e}", path.display()),
                        true,
                    )),
                }
            }
            super::search_field(ui, &mut l.search, "Search logs", 240.0, p);
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = space::M;
                if l.containers.len() > 1 {
                    let current = l.query.container.clone();
                    super::select(ui, &current, 160.0, p, |ui| {
                        for c in &l.containers {
                            ui.selectable_value(&mut l.query.container, c.clone(), c);
                        }
                    });
                } else {
                    ui.label(RichText::new(&l.query.container).color(p.muted));
                }
                let mut path = egui::text::LayoutJob::default();
                let body = egui::TextStyle::Body.resolve(ui.style());
                path.append(
                    &format!("{}/", l.query.namespace),
                    0.0,
                    egui::TextFormat::simple(body.clone(), p.muted),
                );
                path.append(&l.query.pod, 0.0, egui::TextFormat::simple(body, p.text));
                ui.add(egui::Label::new(path).truncate());
            });
        });
    });
    ui.add_space(space::XS);
    ui.scope(|ui| {
        ui.spacing_mut().interact_size.y = super::size::CONTROL;
        ui.spacing_mut().item_spacing = egui::vec2(space::L, space::XS);
        ui.horizontal_wrapped(|ui| {
            super::checkbox(ui, &mut l.query.follow, "Follow", p);
            super::checkbox(ui, &mut l.query.timestamps, "Timestamps", p);
            super::checkbox(ui, &mut l.query.previous, "Previous container", p);
            super::checkbox(ui, &mut l.wrap, "Wrap", p);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = space::S;
                ui.label(RichText::new("Tail").color(p.muted));
                super::number_field(ui, &mut l.query.tail_lines, 0..=100_000, 50.0, 80.0, p);
            });
        });
    });
    if l.query != l.started {
        l.stream = LogStream::start(conn, l.query.clone(), ui.ctx().clone());
        l.started = l.query.clone();
    }

    let buffer = l.stream.buffer.lock().unwrap();
    if let Some(err) = &buffer.error {
        ui.colored_label(p.error, err);
    }
    let needle = l.search.to_lowercase();
    let lines: Vec<&String> = if needle.is_empty() {
        buffer.lines.iter().collect()
    } else {
        buffer
            .lines
            .iter()
            .filter(|line| line.to_lowercase().contains(&needle))
            .collect()
    };
    if !needle.is_empty() {
        ui.label(
            RichText::new(format!("{} matching lines", lines.len()))
                .color(p.muted)
                .size(12.0),
        );
    }
    ui.add_space(space::XS);
    egui::Frame::new()
        .fill(p.terminal_bg)
        .corner_radius(6)
        .inner_margin(margin_xy(space::M, space::S))
        .show(ui, |ui| {
            if lines.is_empty() && buffer.finished && buffer.error.is_none() {
                ui.set_min_size(ui.available_size());
                ui.label(RichText::new("No logs").color(p.muted));
                return;
            }
            let font = egui::FontId::monospace(font_size);
            let row_h = ui.fonts_mut(|f| f.row_height(&font));
            // The box has the dock's margin on its right, so the bar sits in from the box's edge by that.
            let follow = l.query.follow && needle.is_empty();
            if l.wrap {
                let area = egui::ScrollArea::vertical().stick_to_bottom(follow);
                super::scroll_within(ui, space::M, area, |area, ui| {
                    area.show(ui, |ui| {
                        for line in &lines {
                            ui.add(egui::Label::new(RichText::new(line.as_str()).font(font.clone())).wrap());
                        }
                    })
                });
            } else {
                let mut area = egui::ScrollArea::both();
                if follow {
                    area = area.stick_to_bottom(true);
                }
                super::scroll_within(ui, space::M, area, |area, ui| {
                    area.show_rows(ui, row_h, lines.len(), |ui, range| {
                        for line in &lines[range] {
                            let text = RichText::new(line.as_str()).font(font.clone());
                            let text = if !needle.is_empty() {
                                text.color(p.text)
                            } else {
                                text.color(p.terminal_fg)
                            };
                            ui.add(egui::Label::new(text).extend());
                        }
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
            let busy = e.saving.is_some();
            if ui
                .add_enabled(dirty && !busy, super::Button::new("Save", p).primary())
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
                .add_enabled(dirty && !busy, super::Button::new("Revert", p))
                .clicked()
            {
                e.text = e.original.clone();
                e.error = None;
            }
            if super::tool_button(ui, "Format", p)
                .on_hover_text("Sort the top-level fields and re-indent. Documents with comments are left alone.")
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
            if super::tool_button(ui, "Reload", p)
                .on_hover_text("Discard edits and load the latest version")
                .clicked()
                && let Some(o) = conn
                    .store(&e.obj.key)
                    .and_then(|s| s.get(&e.obj.namespace, &e.obj.name))
            {
                e.text = util::to_yaml(&o, conn.resource(&e.obj.key).map(|i| i.resource).as_ref());
                e.original = e.text.clone();
                e.error = None;
            }
            if busy {
                ui.add(egui::Spinner::new());
            }
        });
    });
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
    let fill = ui.available_height();
    super::scroll_within(ui, space::M, egui::ScrollArea::vertical(), |area, ui| {
        area.show(ui, |ui| {
            e.editor.set_min_height(fill);
            e.editor.show(ui, &mut e.text, conn, editable, p);
        })
    });
}

fn create_tab(ui: &mut egui::Ui, c: &mut CreateTab, conn: &Arc<Connection>, p: &Palette) {
    ui.horizontal(|ui| {
        ui.label("Template");
        super::select(ui, "Choose…", 180.0, p, |ui| {
            for (name, body) in TEMPLATES {
                if ui.selectable_label(false, *name).clicked() {
                    c.text = body.replace("{ns}", &c.namespace);
                }
            }
        });
        ui.label(RichText::new(format!("Default namespace: {}", c.namespace)).color(p.muted));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let busy = c.creating.is_some();
            if super::tool_button(ui, "Format", p)
                .on_hover_text("Sort the top-level fields and re-indent. Documents with comments are left alone.")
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
            if ui
                .add_enabled(!busy, super::Button::new("Create", p).primary())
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
            if busy {
                ui.add(egui::Spinner::new());
            }
        });
    });
    if let Some(err) = &c.error {
        ui.colored_label(p.error, err);
    }
    if let Some(msg) = &c.message {
        ui.colored_label(p.ok, msg);
    }
    // Read-only while the object is being created.
    let editable = c.creating.is_none();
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
