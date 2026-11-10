//! Application state, the action dispatcher and the top-level frame layout.

use crate::ui::space;
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{self, RichText};

use crate::catalog::{self, Catalog, ClusterEntry};
use crate::k8s::conn::Connection;
use crate::k8s::kinds::{self, Page};
use crate::k8s::logs::LogQuery;
use crate::k8s::portforward::{Forward, Target};
use crate::k8s::{ops, util};
use crate::settings::Settings;
use crate::task::Task;
use crate::theme::{self, Palette};
use crate::ui;
use crate::ui::dock::{Dock, DockKind};
use crate::update;

/// Where the monitor's display factor is kept between runs, in eframe's own storage.
const DISPLAY_FACTOR_KEY: &str = "display_factor";

/// An object in a cluster, addressed by kind key, namespace and name.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ObjRef {
    pub key: String,
    pub namespace: String,
    pub name: String,
}

impl ObjRef {
    pub fn new(key: &str, namespace: &str, name: &str) -> Self {
        Self {
            key: key.into(),
            namespace: namespace.into(),
            name: name.into(),
        }
    }

    pub fn label(&self) -> String {
        let kind = self.key.split('.').next().unwrap_or(&self.key);
        if self.namespace.is_empty() {
            format!("{kind} {}", self.name)
        } else {
            format!("{kind} {}/{}", self.namespace, self.name)
        }
    }
}

/// How many objects a bulk action works on at once.
const BULK_PARALLEL: usize = 8;

/// Runs `act` on each object, a few at a time. Each one is tried on its own, so one that fails
/// doesn't stop the rest; the failures are named together at the end.
async fn each_object<F, Fut>(objs: Vec<ObjRef>, act: F) -> anyhow::Result<usize>
where
    F: Fn(ObjRef) -> Fut + Send,
    Fut: std::future::Future<Output = anyhow::Result<()>> + Send,
{
    let n = objs.len();
    use futures::StreamExt as _;
    let failed: Vec<String> = futures::stream::iter(objs)
        .map(|o| {
            let label = o.label();
            let fut = act(o);
            async move { fut.await.err().map(|err| format!("{label}: {err:#}")) }
        })
        .buffer_unordered(BULK_PARALLEL)
        .filter_map(futures::future::ready)
        .collect()
        .await;
    if failed.is_empty() {
        Ok(n)
    } else {
        anyhow::bail!("{} of {n} not done. {}", failed.len(), failed.join("; "))
    }
}

/// Cluster-changing operations. Destructive ones go through a confirmation dialog first.
#[derive(Debug, Clone)]
pub enum Op {
    Delete(Vec<ObjRef>),
    /// A rollout restart for each of several workloads, run side by side.
    RestartMany(Vec<ObjRef>),
    Restart(ObjRef),
    Scale(ObjRef, i64),
    /// The same replica count for each of several workloads, run side by side.
    ScaleMany(Vec<ObjRef>, i64),
    Cordon(String),
    Uncordon(String),
    Drain(String),
    Suspend(ObjRef, bool),
    TriggerCronJob(ObjRef),
    /// A merge patch, from the details drawer's Configure form.
    Patch(ObjRef, serde_json::Value),
    HelmUninstall {
        namespace: String,
        name: String,
    },
    HelmRollback {
        namespace: String,
        name: String,
        revision: i64,
    },
}

impl Op {
    /// The objects a bulk operation works on, so the confirmation can list them.
    pub fn bulk_objects(&self) -> Option<&[ObjRef]> {
        match self {
            Op::Delete(objs) | Op::RestartMany(objs) | Op::ScaleMany(objs, _) => Some(objs),
            _ => None,
        }
    }

    /// The objects the operation acts on, when the lists' bulk actions can start it. Their rows are
    /// unchecked once it has ended.
    fn targets(&self) -> &[ObjRef] {
        match self {
            Op::Delete(objs) | Op::RestartMany(objs) | Op::ScaleMany(objs, _) => objs,
            Op::Restart(obj) | Op::Scale(obj, _) => std::slice::from_ref(obj),
            _ => &[],
        }
    }
}

#[derive(Debug, Clone)]
pub enum Action {
    Navigate(Page),
    Back,
    Forward,
    Select(ObjRef),
    CloseDetails,
    OpenLogs {
        namespace: String,
        pod: String,
        container: Option<String>,
    },
    OpenShell {
        namespace: String,
        pod: String,
        container: Option<String>,
    },
    OpenTerminal,
    Edit(ObjRef),
    /// Opens the Create tab: manifests written as YAML in the dock.
    Create,
    /// Opens the smart form, which builds the manifest from a few fields.
    CreateWithForm,
    Confirm {
        title: String,
        message: String,
        op: Op,
    },
    Run(Op),
    ScaleDialog(Vec<ObjRef>, i64),
    ForwardDialog {
        target: Target,
        namespace: String,
        name: String,
        port: u16,
    },
    StopForward(usize),
    /// Opens the Traffic page limited to a pod or workload and starts capturing.
    CaptureTraffic(crate::k8s::observe::Scope),
    OpenUrl(String),
    Connect(String),
    Disconnect(String),
    ShowCatalog,
    ShowPreferences,
    /// Opens the About dialog.
    ShowAbout,
    /// Starts the Kaleido binary at this path and closes this copy.
    Restart(std::path::PathBuf),
    Pin(String),
    Unpin(String),
    AddKubeconfig,
    ReloadCatalog,
    CommandPalette,
    SetTheme(String),
    Toast(String, bool),
    /// Hides the window; the app keeps running from the tray.
    HideWindow,
    /// The titlebar's close button.
    CloseWindow,
    /// Opens the icon editor for a cluster.
    EditIcon(String),
    /// Sets the avatar colour; `None` goes back to the default.
    SetClusterColor(String, Option<String>),
    /// Opens a file dialog for the cluster's picture.
    PickClusterImage(String),
    SetClusterImage(String, PathBuf),
    ClearClusterImage(String),
    /// Quits for real, from the tray or the titlebar's File menu.
    Quit,
}

pub enum ConnState {
    Connecting(Task<Connection>),
    Ready(Arc<Connection>),
    Failed(String),
}

#[derive(Default)]
pub struct ListState {
    pub sort: Option<(usize, bool)>,
    pub checked: BTreeSet<(String, String)>,
    pub cache: Option<ui::list::RowCache>,
    /// Column titles the user switched off; `None` until first shown, then seeded with defaults.
    pub hidden: Option<BTreeSet<String>>,
}

pub struct ClusterView {
    pub entry: ClusterEntry,
    pub state: ConnState,
    pub page: Page,
    pub back: Vec<Page>,
    pub forward: Vec<Page>,
    /// Selected namespaces; empty means all.
    pub namespaces: BTreeSet<String>,
    /// Namespaces starred in the namespace menu, which lists them first.
    pub favorite_namespaces: BTreeSet<String>,
    /// Text in the namespace menu's filter field; cleared when the menu closes.
    pub namespace_filter: String,
    pub search: String,
    pub lists: HashMap<String, ListState>,
    /// The object open in the details drawer on the current page.
    pub details: Option<ObjRef>,
    pub details_view: ui::details::DetailsView,
    /// Drawers left open on other pages, restored when the user goes back to that page.
    pub parked: HashMap<Page, (ObjRef, ui::details::DetailsView)>,
    pub dock: Dock,
    /// Sidebar groups the user opened.
    pub expanded: BTreeSet<String>,
    /// Sidebar groups the user closed, which stay closed even while they hold the current page.
    pub collapsed: BTreeSet<String>,
    /// Text in the sidebar's "Find a resource" field.
    pub nav_filter: String,
    pub helm: ui::helm::HelmState,
    pub istio: ui::istio::IstioState,
    pub network: ui::network::NetworkState,
    /// The cluster overview's figures, rebuilt only when the cluster's data changes.
    pub overview: Option<ui::overview::Summary>,
    /// The Create menu's smart form, kept while closed so reopening it resumes the draft.
    pub smart_form: Option<ui::create::SmartForm>,
}

impl ClusterView {
    pub fn new(entry: ClusterEntry, state: ConnState, namespaces: BTreeSet<String>) -> Self {
        Self {
            entry,
            state,
            page: Page::ClusterOverview,
            back: Vec::new(),
            forward: Vec::new(),
            namespaces,
            favorite_namespaces: BTreeSet::new(),
            namespace_filter: String::new(),
            search: String::new(),
            lists: HashMap::new(),
            details: None,
            details_view: Default::default(),
            parked: HashMap::new(),
            dock: Dock::default(),
            expanded: BTreeSet::from(["Workloads".to_string()]),
            collapsed: BTreeSet::new(),
            nav_filter: String::new(),
            helm: Default::default(),
            istio: Default::default(),
            network: Default::default(),
            overview: None,
            smart_form: None,
        }
    }

    /// Switches to `page`, parking the current page's drawer and bringing back the one left open
    /// on `page`, so each page keeps its own drawer. Returns the page left.
    pub fn set_page(&mut self, page: Page) -> Page {
        let view = std::mem::take(&mut self.details_view);
        if let Some(obj) = self.details.take() {
            self.parked.insert(self.page.clone(), (obj, view));
        }
        if let Some((obj, view)) = self.parked.remove(&page) {
            self.details = Some(obj);
            self.details_view = view;
        }
        std::mem::replace(&mut self.page, page)
    }

    pub fn conn(&self) -> Option<&Arc<Connection>> {
        match &self.state {
            ConnState::Ready(c) => Some(c),
            _ => None,
        }
    }

    /// Default namespace for new objects: the single selected namespace, else the context's.
    pub fn target_namespace(&self) -> String {
        if self.namespaces.len() == 1 {
            return self.namespaces.iter().next().cloned().unwrap_or_default();
        }
        self.conn()
            .map(|c| c.default_namespace.clone())
            .unwrap_or_else(|| "default".into())
    }
}

pub enum Screen {
    Catalog,
    Preferences,
    Cluster(String),
}

pub enum Dialog {
    Confirm {
        title: String,
        message: String,
        op: Op,
    },
    Scale {
        objs: Vec<ObjRef>,
        replicas: i64,
    },
    Forward {
        target: Target,
        namespace: String,
        name: String,
        port: u16,
        local: String,
        open: bool,
    },
    AddKubeconfig {
        path: String,
        pasted: String,
        error: Option<String>,
    },
    About,
}

pub struct Toast {
    pub text: String,
    pub error: bool,
    pub at: Instant,
}

/// A cluster-changing operation under way; a toast says how it ended.
struct PendingOp {
    label: String,
    task: Task<String>,
    /// The cluster whose Helm releases the operation changes. Its list is read again once the
    /// operation has ended: read while helm still runs, it would show the release as it was.
    helm: Option<String>,
    /// The cluster and the objects the operation worked on. Their rows are unchecked once it has
    /// ended; rows it did not touch, or that were checked while it ran, stay as they are.
    selection: Option<(String, Vec<ObjRef>)>,
}

pub struct App {
    pub settings: Settings,
    pub catalog: Catalog,
    pub clusters: HashMap<String, ClusterView>,
    pub screen: Screen,
    pub palette: Palette,
    pub dialog: Option<Dialog>,
    pub toasts: Vec<Toast>,
    /// The About dialog's update check and download, kept while the dialog is closed.
    pub update: update::State,
    /// The istioctl programs found on this machine and an install under way, for Preferences.
    pub istioctl_setup: ui::prefs::IstioctlSetup,
    pub forwards: Vec<Forward>,
    pending_forwards: Vec<(Task<Forward>, bool)>,
    ops: Vec<PendingOp>,
    pub catalog_view: ui::catalog::CatalogView,
    pub command_palette: Option<ui::palette::PaletteState>,
    /// Theme shown while the palette highlights a theme entry; reverted if the palette is dismissed.
    previewing: Option<String>,
    /// Context and page from the command line, opened on the first frame.
    startup: Option<Startup>,
    /// The tray icon, when the platform has one. Without it, closing the window quits the app.
    tray: Option<crate::tray::Tray>,
    /// The native menu bar, on platforms that have one.
    menu: Option<crate::app_menu::AppMenu>,
    /// Set when the user asked to quit, so the close request is not turned into a hide.
    quitting: bool,
    /// Menu-bar actions read in [`App::window_events`], waiting for the next drawn frame.
    menu_pending: Vec<Action>,
    /// While set and in the future, the catalog's Reload button shows its busy state.
    pub catalog_reloading_until: Option<std::time::Instant>,
    /// True while the window is hidden in the tray.
    hidden: bool,
    /// Decoded cluster pictures, loaded on first use and dropped when the picture changes.
    pub icon_textures: HashMap<String, egui::TextureHandle>,
    /// The file dialog open for a cluster's picture, and the cluster it is for.
    icon_pick: Option<(String, Task<Option<PathBuf>>)>,
    /// What the app itself uses of the machine, shown under Preferences.
    pub usage: crate::usage::Usage,
    /// How much the monitor adds to the Font size's zoom, see [`crate::display::factor`]. It is 1
    /// until the window has reported its monitor.
    display_factor: f32,
    /// The scale (egui's pixels per point) of the last frame, to tell a monitor measurement that
    /// can be trusted from one taken while the zoom was changing.
    seen_ppp: f32,
    /// A first run still has to size its window to the monitor, see [`crate::display::first_window`].
    fit_window: bool,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let settings = Settings::load();
        theme::apply(&cc.egui_ctx, theme::theme(&settings.theme));
        // The factor the monitor gave last time, so the first frames are already the right size
        // rather than jumping once the window has measured its monitor.
        let display_factor = cc
            .storage
            .and_then(|s| s.get_string(DISPLAY_FACTOR_KEY))
            .and_then(|v| v.parse::<f32>().ok())
            .filter(|v| (1.0..=4.0).contains(v))
            .unwrap_or(1.0);
        theme::apply_scale(
            &cc.egui_ctx,
            settings.ui_scale() * settings.display_scale.unwrap_or(display_factor).clamp(0.5, 4.0),
        );
        theme::install_fallback_fonts(&cc.egui_ctx);
        let catalog = catalog::load(&settings.kubeconfigs);
        let fitted = settings.window_fitted;
        Self {
            palette: theme::theme(&settings.theme).palette,
            settings,
            catalog,
            clusters: HashMap::new(),
            screen: Screen::Catalog,
            dialog: None,
            toasts: Vec::new(),
            // One check at launch, so the top bar can offer an update without About being opened.
            update: update::State::check(&cc.egui_ctx),
            istioctl_setup: Default::default(),
            forwards: Vec::new(),
            pending_forwards: Vec::new(),
            ops: Vec::new(),
            catalog_view: Default::default(),
            command_palette: None,
            previewing: None,
            startup: startup_args(),
            tray: None,
            menu: None,
            quitting: false,
            menu_pending: Vec::new(),
            catalog_reloading_until: None,
            hidden: false,
            icon_textures: HashMap::new(),
            icon_pick: None,
            usage: crate::usage::Usage::new(),
            display_factor,
            seen_ppp: 0.0,
            // Nothing saved about the window yet: this is the first run on this machine.
            fit_window: !fitted && cc.storage.is_some_and(|s| s.get_string("window").is_none()),
        }
    }

    /// Gives the app its tray icon, which keeps the window reachable after it is closed.
    pub fn set_tray(&mut self, tray: crate::tray::Tray) {
        self.tray = Some(tray);
    }

    /// Gives the app its native menu bar.
    pub fn set_menu(&mut self, menu: crate::app_menu::AppMenu) {
        self.menu = Some(menu);
    }

    /// The app on the made-up demo cluster, already connected. Settings are read-only, so a demo
    /// session never changes the user's real settings.
    pub fn demo(ctx: &egui::Context) -> anyhow::Result<Self> {
        let settings = Settings {
            read_only: true,
            hotbar: vec![crate::demo::CLUSTER_ID.into()],
            ..Default::default()
        };
        theme::apply(ctx, theme::theme(&settings.theme));
        theme::apply_scale(ctx, settings.ui_scale());
        theme::install_fonts(ctx);
        let entry = crate::demo::entry();
        let conn = Arc::new(crate::demo::connection(ctx.clone())?);
        let mut view = ClusterView::new(entry.clone(), ConnState::Ready(conn), BTreeSet::new());
        view.network = crate::demo::network();
        Ok(Self {
            palette: theme::theme(&settings.theme).palette,
            settings,
            catalog: catalog::Catalog {
                clusters: vec![entry.clone()],
                errors: Vec::new(),
            },
            clusters: HashMap::from([(entry.id.clone(), view)]),
            screen: Screen::Cluster(entry.id),
            dialog: None,
            toasts: Vec::new(),
            update: Default::default(),
            istioctl_setup: Default::default(),
            forwards: Vec::new(),
            pending_forwards: Vec::new(),
            ops: Vec::new(),
            catalog_view: Default::default(),
            command_palette: None,
            previewing: None,
            startup: None,
            tray: None,
            menu: None,
            quitting: false,
            menu_pending: Vec::new(),
            catalog_reloading_until: None,
            hidden: false,
            icon_textures: HashMap::new(),
            icon_pick: None,
            usage: crate::usage::Usage::demo(),
            display_factor: 1.0,
            seen_ppp: 0.0,
            fit_window: false,
        })
    }

    /// Tray commands, and the window's close button: with a tray icon, closing hides the window
    /// instead of ending the process.
    fn window_events(&mut self, ctx: &egui::Context) {
        if let Some(tray) = &self.tray {
            tray.pump();
        }
        let events = crate::tray::menu_events();
        let menu_actions = self.menu.as_ref().map(|menu| menu.actions(&events)).unwrap_or_default();
        let commands = self.tray.as_ref().map(|tray| tray.poll(&events)).unwrap_or_default();
        for command in commands {
            match command {
                crate::tray::Command::Show => self.show_window(ctx),
                crate::tray::Command::CheckUpdates => {
                    self.show_window(ctx);
                    self.update = update::State::check(ctx);
                    self.dialog = Some(Dialog::About);
                }
                crate::tray::Command::ResourceUsage => {
                    self.show_window(ctx);
                    ui::prefs::open_resources(ctx);
                    self.screen = Screen::Preferences;
                }
                crate::tray::Command::Quit => self.quit(ctx),
            }
        }
        // A Dock click while the window is hidden activates the app: bring the window back.
        #[cfg(target_os = "macos")]
        if crate::reopen::take_activation() && self.hidden {
            self.show_window(ctx);
        }
        if !self.hidden && ctx.input(|i| i.viewport().close_requested()) && !self.quitting && self.tray.is_some() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.close_window(ctx);
        }
        // A hidden window gets no frames of its own, so wake up now and then to read the tray.
        if self.hidden {
            ctx.request_repaint_after(std::time::Duration::from_millis(200));
        }
        self.menu_pending.extend(menu_actions);
    }

    fn show_window(&mut self, ctx: &egui::Context) {
        self.hidden = false;
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        if !cfg!(target_os = "macos") {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        ctx.request_repaint();
    }

    /// The close button: hides to the tray where that works, and quits where it does not.
    fn close_window(&mut self, ctx: &egui::Context) {
        if crate::tray::can_hide_window() {
            self.hide_window(ctx);
        } else {
            self.quit(ctx);
        }
    }

    fn hide_window(&mut self, ctx: &egui::Context) {
        // Without a tray there is no way back to a hidden window, so minimize it instead.
        if self.tray.is_none() {
            return ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
        }
        self.hidden = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        // Wayland cannot hide a window (winit ignores `Visible` there), so minimizing is what
        // works there. On macOS a hidden window that is also miniaturized does not come back
        // cleanly, so hiding alone is enough.
        if !cfg!(target_os = "macos") {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
        }
    }

    /// Changes one cluster's icon settings, dropping the entry once it is back to the defaults.
    /// Returns whether anything changed.
    fn edit_icon(&mut self, id: &str, change: impl FnOnce(&mut crate::settings::ClusterIcon)) -> bool {
        let mut icon = self.settings.cluster_icons.get(id).cloned().unwrap_or_default();
        let before = icon.clone();
        change(&mut icon);
        if icon == before {
            return false;
        }
        if icon == Default::default() {
            self.settings.cluster_icons.remove(id);
        } else {
            self.settings.cluster_icons.insert(id.to_string(), icon);
        }
        true
    }

    /// Decodes the uploaded pictures that are not on the GPU yet.
    fn load_icons(&mut self, ctx: &egui::Context) {
        for (id, icon) in &self.settings.cluster_icons {
            let Some(file) = &icon.image else { continue };
            if self.icon_textures.contains_key(id) {
                continue;
            }
            if let Some(image) = crate::icons::load(file) {
                let texture = ctx.load_texture(format!("cluster-icon-{id}"), image, Default::default());
                self.icon_textures.insert(id.clone(), texture);
            }
        }
    }

    /// The action for a picture the file dialog returned, if the user picked one.
    fn take_icon_pick(&mut self) -> Option<Action> {
        let result = self.icon_pick.as_ref()?.1.take()?;
        let (id, _) = self.icon_pick.take()?;
        match result {
            Ok(Some(path)) => Some(Action::SetClusterImage(id, path)),
            Ok(None) => None,
            Err(err) => {
                self.toast(format!("Couldn't open the file dialog: {err}"), true);
                None
            }
        }
    }

    fn quit(&mut self, ctx: &egui::Context) {
        self.quitting = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        // Closing needs the UI to run. If it stalls, end the process instead of leaving it running.
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_secs(3));
            std::process::exit(0);
        });
    }

    pub fn toast(&mut self, text: impl Into<String>, error: bool) {
        self.toasts.push(Toast {
            text: text.into(),
            error,
            at: Instant::now(),
        });
    }

    fn active_view(&mut self) -> Option<&mut ClusterView> {
        match &self.screen {
            Screen::Cluster(id) => self.clusters.get_mut(id),
            _ => None,
        }
    }

    fn connect(&mut self, ctx: &egui::Context, id: &str) {
        if let Some(view) = self.clusters.get(id)
            && !matches!(view.state, ConnState::Failed(_))
        {
            self.screen = Screen::Cluster(id.to_string());
            return;
        }
        let Some(entry) = self.catalog.clusters.iter().find(|c| c.id == id).cloned() else {
            self.toast(format!("Cluster {id} is no longer in any kubeconfig"), true);
            return;
        };
        let repaint = ctx.clone();
        let e = entry.clone();
        let task = Task::spawn(ctx, async move { Connection::connect(e, repaint).await });
        let namespaces = self.settings.namespaces.get(id).cloned().unwrap_or_default();
        let mut view = ClusterView::new(entry, ConnState::Connecting(task), namespaces.into_iter().collect());
        view.favorite_namespaces = self
            .settings
            .favorite_namespaces
            .get(id)
            .into_iter()
            .flatten()
            .cloned()
            .collect();
        self.clusters.insert(id.to_string(), view);
        self.screen = Screen::Cluster(id.to_string());
    }

    fn run_op(&mut self, ctx: &egui::Context, op: Op) {
        let Some(view) = self.active_view() else { return };
        let Some(conn) = view.conn().cloned() else { return };
        let helm = ui::helm::helm_for(&self.settings, &conn.entry);
        if let Op::Delete(objs) = &op
            && let Some(view) = self.active_view()
            && view.details.as_ref().is_some_and(|d| objs.contains(d))
        {
            view.details = None;
        }
        if let Op::Delete(objs) = &op
            && let Some(view) = self.active_view()
        {
            view.parked.retain(|_, (obj, _)| !objs.contains(obj));
        }
        let helm_cluster =
            matches!(op, Op::HelmUninstall { .. } | Op::HelmRollback { .. }).then(|| conn.entry.id.clone());
        let selection = Some(op.targets())
            .filter(|objs| !objs.is_empty())
            .map(|objs| (conn.entry.id.clone(), objs.to_vec()));
        let (label, task): (String, Task<String>) = match op {
            Op::Delete(objs) => {
                let label = if objs.len() == 1 {
                    format!("Delete {}", objs[0].label())
                } else {
                    format!("Delete {} objects", objs.len())
                };
                let n = objs.len();
                (
                    label,
                    Task::spawn(ctx, async move {
                        if n == 1 {
                            let o = objs.into_iter().next().expect("one object");
                            ops::delete(conn, o.key, o.namespace, o.name).await?;
                            return Ok("Deleted".into());
                        }
                        // One failure doesn't stop the rest: each object is tried, and the ones
                        // that failed are named together at the end.
                        each_object(objs, move |o: ObjRef| {
                            let conn = conn.clone();
                            async move { ops::delete(conn, o.key, o.namespace, o.name).await }
                        })
                        .await
                        .map(|n| format!("Deleted {n} objects"))
                    }),
                )
            }
            Op::RestartMany(objs) => (
                format!("Restart {} workloads", objs.len()),
                Task::spawn(ctx, async move {
                    let n = each_object(objs, move |o: ObjRef| {
                        let conn = conn.clone();
                        async move { ops::restart(conn, o.key, o.namespace, o.name).await }
                    })
                    .await?;
                    Ok(format!("Rollout restart triggered for {n} workloads"))
                }),
            ),
            Op::ScaleMany(objs, replicas) => (
                format!("Scale {} workloads", objs.len()),
                Task::spawn(ctx, async move {
                    let n = each_object(objs, move |o: ObjRef| {
                        let conn = conn.clone();
                        async move { ops::scale(conn, o.key, o.namespace, o.name, replicas).await }
                    })
                    .await?;
                    Ok(format!("Scaled {n} workloads to {replicas} replicas"))
                }),
            ),
            Op::Restart(o) => (
                format!("Restart {}", o.label()),
                Task::spawn(ctx, async move {
                    ops::restart(conn, o.key, o.namespace, o.name).await?;
                    Ok("Rollout restart triggered".into())
                }),
            ),
            Op::Scale(o, n) => (
                format!("Scale {}", o.label()),
                Task::spawn(ctx, async move {
                    ops::scale(conn, o.key, o.namespace, o.name, n).await?;
                    Ok(format!("Scaled to {n} replicas"))
                }),
            ),
            Op::Cordon(node) => (
                format!("Cordon {node}"),
                Task::spawn(ctx, async move {
                    ops::set_unschedulable(conn, node, true).await?;
                    Ok("Node cordoned".into())
                }),
            ),
            Op::Uncordon(node) => (
                format!("Uncordon {node}"),
                Task::spawn(ctx, async move {
                    ops::set_unschedulable(conn, node, false).await?;
                    Ok("Node uncordoned".into())
                }),
            ),
            Op::Drain(node) => (
                format!("Drain {node}"),
                Task::spawn(ctx, async move {
                    let n = ops::drain(conn, node).await?;
                    Ok(format!("Node drained, {n} pods evicted"))
                }),
            ),
            Op::Suspend(o, s) => (
                format!("{} {}", if s { "Suspend" } else { "Resume" }, o.label()),
                Task::spawn(ctx, async move {
                    ops::set_suspend(conn, o.namespace, o.name, s).await?;
                    Ok(if s { "Suspended".into() } else { "Resumed".into() })
                }),
            ),
            Op::TriggerCronJob(o) => (
                format!("Trigger {}", o.label()),
                Task::spawn(ctx, async move {
                    let job = ops::trigger_cronjob(conn, o.namespace, o.name).await?;
                    Ok(format!("Created Job {job}"))
                }),
            ),
            Op::Patch(o, patch) => (
                format!("Update {}", o.label()),
                Task::spawn(ctx, async move {
                    ops::patch(conn, o.key, o.namespace, o.name, patch).await?;
                    Ok("Changes applied".into())
                }),
            ),
            Op::HelmUninstall { namespace, name } => (
                format!("Uninstall release {name}"),
                Task::spawn(ctx, async move {
                    helm.uninstall(namespace, name)
                        .await
                        .map(|_| "Release uninstalled".into())
                }),
            ),
            Op::HelmRollback {
                namespace,
                name,
                revision,
            } => (
                format!("Rollback {name}"),
                Task::spawn(ctx, async move {
                    helm.rollback(namespace, name, revision)
                        .await
                        .map(|_| format!("Rolled back to revision {revision}"))
                }),
            ),
        };
        self.ops.push(PendingOp {
            label,
            task,
            helm: helm_cluster,
            selection,
        });
    }

    fn apply(&mut self, ctx: &egui::Context, action: Action) {
        match action {
            Action::Navigate(page) => {
                if let Some(view) = self.active_view()
                    && view.page != page
                {
                    let previous = view.set_page(page);
                    view.back.push(previous);
                    view.forward.clear();
                }
            }
            Action::CaptureTraffic(scope) => {
                if let Some(view) = self.active_view() {
                    if view.page != Page::Traffic {
                        let previous = view.set_page(Page::Traffic);
                        view.back.push(previous);
                        view.forward.clear();
                    }
                    view.network.capture_scope(scope);
                }
            }
            Action::Back => {
                if let Some(view) = self.active_view()
                    && let Some(page) = view.back.pop()
                {
                    let current = view.set_page(page);
                    view.forward.push(current);
                }
            }
            Action::Forward => {
                if let Some(view) = self.active_view()
                    && let Some(page) = view.forward.pop()
                {
                    let current = view.set_page(page);
                    view.back.push(current);
                }
            }
            Action::Select(obj) => {
                if let Some(view) = self.active_view() {
                    view.details = Some(obj);
                    view.details_view = Default::default();
                }
            }
            Action::CloseDetails => {
                if let Some(view) = self.active_view() {
                    view.details = None;
                }
            }
            Action::OpenLogs {
                namespace,
                pod,
                container,
            } => {
                let (tail, timestamps) = (self.settings.log_tail_lines, self.settings.log_timestamps);
                if let Some(view) = self.active_view()
                    && let Some(conn) = view.conn().cloned()
                {
                    let containers = view_containers(&conn, &namespace, &pod);
                    let container = container.or_else(|| containers.first().cloned()).unwrap_or_default();
                    let query = LogQuery {
                        namespace,
                        pod,
                        container,
                        tail_lines: tail,
                        timestamps,
                        previous: false,
                        follow: true,
                    };
                    view.dock.open_tab(DockKind::logs(&conn, query, containers, ctx));
                }
            }
            Action::OpenShell {
                namespace,
                pod,
                container,
            } => {
                if let Some(view) = self.active_view()
                    && let Some(conn) = view.conn().cloned()
                {
                    let containers = view_containers(&conn, &namespace, &pod);
                    let container = container.or_else(|| containers.first().cloned()).unwrap_or_default();
                    view.dock
                        .open_tab(DockKind::pod_shell(conn, namespace, pod, container, ctx));
                }
            }
            Action::OpenTerminal => {
                let shell = self.settings.shell();
                if let Some(view) = self.active_view() {
                    let kind = DockKind::local_terminal(&view.entry, &shell, ctx);
                    view.dock.open_tab(kind);
                }
            }
            Action::Edit(obj) => {
                if let Some(view) = self.active_view()
                    && let Some(conn) = view.conn().cloned()
                {
                    view.dock.open_tab(DockKind::edit(&conn, obj));
                }
            }
            Action::Create => {
                if let Some(view) = self.active_view() {
                    let ns = view.target_namespace();
                    view.dock.open_tab(DockKind::create(ns));
                }
            }
            Action::CreateWithForm => {
                if let Some(view) = self.active_view()
                    && view.conn().is_some()
                {
                    ui::create::open(view);
                }
            }
            Action::Confirm { title, message, op } => self.dialog = Some(Dialog::Confirm { title, message, op }),
            Action::Run(op) => self.run_op(ctx, op),
            Action::ScaleDialog(objs, replicas) => self.dialog = Some(Dialog::Scale { objs, replicas }),
            Action::ForwardDialog {
                target,
                namespace,
                name,
                port,
            } => {
                self.dialog = Some(Dialog::Forward {
                    target,
                    namespace,
                    name,
                    port,
                    local: String::new(),
                    open: true,
                });
            }
            Action::StopForward(i) => {
                if i < self.forwards.len() {
                    let f = self.forwards.remove(i);
                    self.toast(format!("Stopped forwarding localhost:{}", f.local_port), false);
                }
            }
            Action::OpenUrl(url) => {
                if let Err(err) = open::that_detached(&url) {
                    self.toast(format!("Opening {url}: {err}"), true);
                }
            }
            Action::Connect(id) => self.connect(ctx, &id),
            Action::Disconnect(id) => {
                self.clusters.remove(&id);
                self.forwards.retain(|f| f.cluster_id != id);
                if matches!(&self.screen, Screen::Cluster(active) if *active == id) {
                    self.screen = Screen::Catalog;
                }
            }
            Action::ShowCatalog => self.screen = Screen::Catalog,
            Action::ShowPreferences => self.screen = Screen::Preferences,
            Action::ShowAbout => self.dialog = Some(Dialog::About),
            Action::Restart(path) => match std::process::Command::new(&path).spawn() {
                Ok(_) => self.quit(ctx),
                Err(err) => self.toast(format!("Couldn't start the new Kaleido: {err}"), true),
            },
            Action::Pin(id) => {
                if !self.settings.hotbar.contains(&id) {
                    self.settings.hotbar.push(id);
                    self.settings.save();
                }
            }
            Action::Unpin(id) => {
                self.settings.hotbar.retain(|h| *h != id);
                self.settings.save();
            }
            Action::AddKubeconfig => {
                self.dialog = Some(Dialog::AddKubeconfig {
                    path: String::new(),
                    pasted: String::new(),
                    error: None,
                });
            }
            Action::ReloadCatalog => {
                // Reading the kubeconfigs is instant; hold the busy state a moment so it can be seen.
                self.catalog_reloading_until = Some(std::time::Instant::now() + Duration::from_millis(700));
                self.catalog = catalog::load(&self.settings.kubeconfigs);
                let n = self.catalog.clusters.len();
                self.toast(format!("Found {n} clusters"), false);
            }
            Action::CommandPalette => self.command_palette = Some(Default::default()),
            Action::SetTheme(id) => {
                let t = theme::theme(&id);
                theme::apply(ctx, t);
                self.palette = t.palette;
                self.settings.theme = t.id.to_string();
                self.settings.save();
            }
            Action::Toast(text, error) => self.toast(text, error),
            Action::HideWindow => self.hide_window(ctx),
            // The titlebar's X: hides to the tray, or quits when there is no tray to come back from.
            Action::CloseWindow if self.tray.is_some() => self.close_window(ctx),
            Action::EditIcon(id) => self.catalog_view.icon_editor = Some(id),
            Action::SetClusterColor(id, color) => {
                if self.edit_icon(&id, |icon| icon.color = color) {
                    self.settings.save();
                }
            }
            Action::PickClusterImage(id) => {
                if self.icon_pick.is_none() {
                    let task = Task::spawn(ctx, async {
                        let picked = rfd::AsyncFileDialog::new()
                            .set_title("Choose a picture for this cluster")
                            .add_filter("Pictures", &["png", "jpg", "jpeg"])
                            .pick_file()
                            .await;
                        Ok(picked.map(|file| file.path().to_path_buf()))
                    });
                    self.icon_pick = Some((id, task));
                }
            }
            Action::SetClusterImage(id, path) => {
                if self.settings.read_only {
                    self.toast("Demo mode doesn't change icons", true);
                    return;
                }
                match crate::icons::import(&id, &path) {
                    Ok(file) => {
                        self.edit_icon(&id, |icon| icon.image = Some(file));
                        self.icon_textures.remove(&id);
                        self.settings.save();
                    }
                    Err(err) => self.toast(format!("Couldn't use that picture: {err}"), true),
                }
            }
            Action::ClearClusterImage(id) => {
                if let Some(file) = self.settings.cluster_icons.get(&id).and_then(|i| i.image.clone()) {
                    crate::icons::remove(&file);
                }
                self.icon_textures.remove(&id);
                if self.edit_icon(&id, |icon| icon.image = None) {
                    self.settings.save();
                }
            }
            Action::CloseWindow => self.quit(ctx),
            Action::Quit => self.quit(ctx),
        }
    }

    fn poll_background(&mut self) {
        let mut istio_actions = Vec::new();
        for view in self.clusters.values_mut() {
            view.istio.poll_background(&view.entry.id, &mut istio_actions);
            if let ConnState::Connecting(task) = &view.state
                && let Some(result) = task.take()
            {
                view.state = match result {
                    Ok(conn) => {
                        let conn = Arc::new(conn);
                        // Warm the stores the sidebar and namespace picker need right away.
                        let _ = conn.store("Namespace");
                        conn.ensure_metrics();
                        ConnState::Ready(conn)
                    }
                    Err(err) => ConnState::Failed(format!("{err:#}")),
                };
            }
        }
        for action in istio_actions {
            if let Action::Toast(message, error) = action {
                self.toast(message, error);
            }
        }

        // The check made at launch, and any made since: without this the top bar would only learn
        // of an update once About or Preferences had been opened.
        self.update.poll();

        let mut finished = Vec::new();
        self.ops.retain_mut(|op| match op.task.take() {
            Some(result) => {
                let label = &op.label;
                let toast = match result {
                    Ok(msg) => (format!("{label}: {msg}"), false),
                    Err(err) => (format!("{label} failed: {err:#}"), true),
                };
                finished.push((toast, op.helm.take(), op.selection.take()));
                false
            }
            None => true,
        });
        for ((text, error), helm, selection) in finished {
            self.toast(text, error);
            // Also after a failure: helm may have changed part of the release before it gave up.
            if let Some(view) = helm.and_then(|id| self.clusters.get_mut(&id)) {
                view.helm.op_finished();
            }
            // Ended either way: the rows it worked on are no longer selected.
            if let Some((cluster, objs)) = selection
                && let Some(view) = self.clusters.get_mut(&cluster)
            {
                for obj in objs {
                    if let Some(list) = view.lists.get_mut(&obj.key) {
                        list.checked.remove(&(obj.namespace, obj.name));
                    }
                }
            }
        }

        let mut started = Vec::new();
        self.pending_forwards.retain_mut(|(task, open)| match task.take() {
            Some(result) => {
                started.push((result, *open));
                false
            }
            None => true,
        });
        for (result, open) in started {
            match result {
                // The cluster was disconnected while the forward was starting: dropping it stops it,
                // instead of leaving a listener on a cluster that is no longer open.
                Ok(forward) if !self.clusters.contains_key(&forward.cluster_id) => drop(forward),
                Ok(forward) => {
                    let url = forward.url();
                    self.toast(
                        format!(
                            "Forwarding {url} -> {}/{}:{}",
                            forward.namespace, forward.name, forward.remote_port
                        ),
                        false,
                    );
                    if open {
                        let _ = open::that_detached(&url);
                    }
                    self.forwards.push(forward);
                }
                Err(err) => self.toast(format!("Port forward failed: {err:#}"), true),
            }
        }
    }

    fn dialogs(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        let Some(dialog) = &mut self.dialog else { return };
        let mut close = false;
        let p = self.palette;
        let modal = egui::Modal::new(egui::Id::new("dialog"))
            .frame(ui::dialog_frame(&p))
            .backdrop_color(egui::Color32::from_black_alpha(150))
            .show(ctx, |ui| {
                ui.set_width(460.0);
                match dialog {
                    Dialog::Confirm { title, message, op } => {
                        ui::dialog_title(ui, title, message, &p);
                        // Several objects are listed one per line, so they can be checked before
                        // confirming.
                        if let Some(objs) = op.bulk_objects()
                            && objs.len() > 1
                        {
                            egui::Frame::new()
                                .fill(p.terminal_bg)
                                .stroke(egui::Stroke::new(1.0, p.border))
                                .corner_radius(ui::radius::M)
                                .inner_margin(ui::margin_xy(ui::space::M, ui::space::S))
                                .show(ui, |ui| {
                                    crate::ui::scroll_within(
                                        ui,
                                        space::M,
                                        egui::ScrollArea::vertical().max_height(200.0),
                                        |area, ui| {
                                            area.show(ui, |ui| {
                                                ui.set_width(ui.available_width());
                                                ui.spacing_mut().item_spacing.y = ui::space::XS;
                                                for obj in objs.iter() {
                                                    let text = if obj.namespace.is_empty() {
                                                        obj.name.clone()
                                                    } else {
                                                        format!("{}/{}", obj.namespace, obj.name)
                                                    };
                                                    ui.add(
                                                        egui::Label::new(RichText::new(text).monospace()).truncate(),
                                                    );
                                                }
                                            })
                                        },
                                    );
                                });
                        }
                        let verb = match op {
                            Op::Delete(_) => "Delete",
                            Op::RestartMany(_) => "Restart",
                            _ => "Confirm",
                        };
                        ui::dialog_footer(ui, |ui| {
                            if ui::danger_button(ui, verb, &p).clicked() {
                                actions.push(Action::Run(op.clone()));
                                close = true;
                            }
                            if ui::tool_button(ui, "Cancel", &p).clicked() {
                                close = true;
                            }
                        });
                    }
                    Dialog::Scale { objs, replicas } => {
                        match objs.as_slice() {
                            [one] => ui::dialog_title(ui, &format!("Scale {}", one.name), &one.label(), &p),
                            _ => ui::dialog_title(
                                ui,
                                &format!(
                                    "Scale {} {}",
                                    objs.len(),
                                    kinds::title_for(objs.first().map_or("", |o| o.key.as_str()))
                                ),
                                "Each one is set to this many replicas.",
                                &p,
                            ),
                        }
                        ui.horizontal(|ui| {
                            ui.label("Desired replicas");
                            ui.add_space(space::S);
                            if ui
                                .add(
                                    ui::Button::new("", &p)
                                        .icon(ui::Icon::Minus)
                                        .name("Fewer replicas")
                                        .min_width(ui::size::CONTROL),
                                )
                                .clicked()
                            {
                                *replicas = (*replicas - 1).max(0);
                            }
                            ui::number_field(ui, replicas, 0..=1000, 0.1, 64.0, &p);
                            if ui
                                .add(
                                    ui::Button::new("", &p)
                                        .icon(ui::Icon::Plus)
                                        .name("More replicas")
                                        .min_width(ui::size::CONTROL),
                                )
                                .clicked()
                            {
                                *replicas += 1;
                            }
                        });
                        ui.add_space(space::S);
                        ui.add_space(space::XS);
                        ui.scope(|ui| {
                            ui.spacing_mut().slider_width = ui.available_width();
                            // The rail is a visible track, the filled part is the accent, and the
                            // handle is light with an accent ring, so the slider reads on the card.
                            let visuals = ui.visuals_mut();
                            visuals.slider_trailing_fill = true;
                            visuals.extreme_bg_color = p.border;
                            visuals.selection.bg_fill = p.accent;
                            visuals.widgets.inactive.bg_fill = p.text;
                            visuals.widgets.inactive.weak_bg_fill = p.text;
                            visuals.widgets.inactive.bg_stroke = egui::Stroke::new(2.0, p.accent);
                            visuals.widgets.hovered.bg_fill = p.text;
                            visuals.widgets.hovered.weak_bg_fill = p.text;
                            visuals.widgets.hovered.bg_stroke = egui::Stroke::new(2.0, p.accent);
                            visuals.widgets.active.bg_fill = p.text;
                            visuals.widgets.active.weak_bg_fill = p.text;
                            visuals.widgets.active.bg_stroke = egui::Stroke::new(2.0, p.accent);
                            // Only a drag is held to the slider's range: by default egui also clamps the
                            // value it is given, which would turn 80 replicas into 50 as the dialog opens.
                            ui.add(
                                egui::Slider::new(replicas, 0..=50)
                                    .clamping(egui::SliderClamping::Edits)
                                    .show_value(false),
                            );
                        });
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("0").size(11.0).color(p.muted));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.label(RichText::new("50").size(11.0).color(p.muted));
                            });
                        });
                        ui::dialog_footer(ui, |ui| {
                            if ui::primary_button(ui, "Scale", &p).clicked() {
                                let op = match objs.as_slice() {
                                    [one] => Op::Scale(one.clone(), *replicas),
                                    _ => Op::ScaleMany(objs.clone(), *replicas),
                                };
                                actions.push(Action::Run(op));
                                close = true;
                            }
                            if ui::tool_button(ui, "Cancel", &p).clicked() {
                                close = true;
                            }
                        });
                    }
                    Dialog::Forward {
                        target,
                        namespace,
                        name,
                        port,
                        local,
                        open,
                    } => {
                        let kind = if *target == Target::Pod { "pod" } else { "service" };
                        ui::dialog_title(
                            ui,
                            "Port Forwarding",
                            &format!("Forward {kind} {namespace}/{name} port {port} to a local port."),
                            &p,
                        );
                        ui.horizontal(|ui| {
                            ui.label("Local port");
                            ui::text_field(ui, local, "random", 90.0);
                        });
                        ui.add_space(space::XS);
                        ui::checkbox(ui, open, "Open in browser", &p);
                        ui::dialog_footer(ui, |ui| {
                            if ui::primary_button(ui, "Start", &p).clicked() {
                                match local
                                    .trim()
                                    .parse::<u16>()
                                    .or_else(|e| if local.trim().is_empty() { Ok(0) } else { Err(e) })
                                {
                                    Ok(local_port) => {
                                        if let Screen::Cluster(id) = &self.screen
                                            && let Some(conn) = self.clusters.get(id).and_then(|v| v.conn().cloned())
                                        {
                                            let (t, ns, n, rp, c) =
                                                (*target, namespace.clone(), name.clone(), *port, ctx.clone());
                                            let task = Task::spawn(ctx, async move {
                                                Forward::start(conn, t, ns, n, rp, local_port, c).await
                                            });
                                            self.pending_forwards.push((task, *open));
                                        }
                                        close = true;
                                    }
                                    Err(_) => actions.push(Action::Toast(
                                        "Local port must be a number from 1 to 65535".into(),
                                        true,
                                    )),
                                }
                            }
                            if ui::tool_button(ui, "Cancel", &p).clicked() {
                                close = true;
                            }
                        });
                    }
                    Dialog::About => close |= ui::about::show(ui, &p, &mut self.update, actions),
                    Dialog::AddKubeconfig { path, pasted, error } => {
                        ui::dialog_title(
                            ui,
                            "Add Clusters",
                            "Add a kubeconfig file or folder to sync, or paste kubeconfig content.",
                            &p,
                        );
                        ui.label("Kubeconfig file or folder");
                        ui::text_field(ui, path, "~/.kube/other-config", f32::INFINITY);
                        ui.add_space(space::M);
                        ui.label("…or paste kubeconfig YAML");
                        crate::ui::scroll_within(
                            ui,
                            space::XL,
                            egui::ScrollArea::vertical().max_height(220.0),
                            |area, ui| {
                                area.show(ui, |ui| {
                                    ui.add(
                                        egui::TextEdit::multiline(pasted)
                                            .code_editor()
                                            .desired_rows(10)
                                            .desired_width(f32::INFINITY),
                                    );
                                })
                            },
                        );
                        if let Some(err) = error {
                            ui.colored_label(p.error, err.as_str());
                        }
                        ui::dialog_footer(ui, |ui| {
                            if ui::primary_button(ui, "Add", &p).clicked() {
                                let result = if !pasted.trim().is_empty() {
                                    catalog::save_pasted(&Settings::dir(), pasted)
                                } else {
                                    let expanded = expand_home(path.trim());
                                    if expanded.exists() {
                                        Ok(expanded)
                                    } else {
                                        Err(anyhow::anyhow!("{} does not exist", expanded.display()))
                                    }
                                };
                                match result {
                                    Ok(file) => {
                                        if !self.settings.kubeconfigs.contains(&file) {
                                            self.settings.kubeconfigs.push(file);
                                            self.settings.save();
                                        }
                                        actions.push(Action::ReloadCatalog);
                                        close = true;
                                    }
                                    Err(err) => *error = Some(format!("{err:#}")),
                                }
                            }
                            if ui::tool_button(ui, "Cancel", &p).clicked() {
                                close = true;
                            }
                        });
                    }
                }
            });
        if close || modal.should_close() {
            self.dialog = None;
        }
    }

    fn toasts(&mut self, ctx: &egui::Context) {
        self.toasts
            .retain(|t| t.at.elapsed() < Duration::from_secs(if t.error { 12 } else { 5 }));
        if self.toasts.is_empty() {
            return;
        }
        let p = self.palette;
        egui::Area::new(egui::Id::new("toasts"))
            .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-16.0, -36.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                let mut dismiss = None;
                for (i, t) in self.toasts.iter().enumerate() {
                    if ui::toast::show(ui, &t.text, t.error, &p) {
                        dismiss = Some(i);
                    }
                    ui.add_space(space::S);
                }
                if let Some(i) = dismiss {
                    self.toasts.remove(i);
                }
            });
        ctx.request_repaint_after(Duration::from_millis(500));
    }

    fn shortcuts(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        let (palette, escape, back, fwd, zoom) = ctx.input_mut(|i| {
            let cmd = egui::Modifiers::COMMAND;
            let bigger = i.consume_key(cmd, egui::Key::Equals) | i.consume_key(cmd, egui::Key::Plus);
            let smaller = i.consume_key(cmd, egui::Key::Minus);
            let reset = i.consume_key(cmd, egui::Key::Num0);
            (
                i.consume_key(egui::Modifiers::COMMAND | egui::Modifiers::SHIFT, egui::Key::P)
                    | i.consume_key(egui::Modifiers::COMMAND, egui::Key::K),
                i.key_pressed(egui::Key::Escape),
                i.consume_key(egui::Modifiers::ALT, egui::Key::ArrowLeft),
                i.consume_key(egui::Modifiers::ALT, egui::Key::ArrowRight),
                if bigger {
                    Some(1)
                } else if smaller {
                    Some(-1)
                } else if reset {
                    Some(0)
                } else {
                    None
                },
            )
        });
        if let Some(step) = zoom {
            self.settings.step_font_size(step);
            theme::apply_scale(ctx, self.scale());
            self.settings.save();
        }
        if palette {
            actions.push(Action::CommandPalette);
        }
        if back {
            actions.push(Action::Back);
        }
        if fwd {
            actions.push(Action::Forward);
        }
        let focused_widget = ctx.memory(|m| m.focused().is_some());
        if escape && self.dialog.is_none() && self.command_palette.is_none() && !focused_widget {
            actions.push(Action::CloseDetails);
        }
    }
}

struct Startup {
    context: String,
    page: Option<Page>,
    select: Option<String>,
}

/// `kaleido [CONTEXT] [--page PAGE] [--select [NAMESPACE/]NAME]`, where PAGE is a kind key such as
/// `Pod` or `Deployment.apps`, or one of `overview`, `workloads`, `port-forwards`, `traffic`, `helm-charts`,
/// `helm-releases`, `istio-upgrade`. `--select` opens that object's details on the page's kind.
fn startup_args() -> Option<Startup> {
    let mut args = std::env::args().skip(1);
    let (mut context, mut page, mut select) = (None, None, None);
    while let Some(arg) = args.next() {
        if arg == "--select" {
            select = args.next();
            continue;
        }
        if arg == "--page" {
            page = args.next().map(|p| match p.as_str() {
                "overview" => Page::ClusterOverview,
                "workloads" => Page::WorkloadsOverview,
                "port-forwards" => Page::PortForwards,
                "traffic" => Page::Traffic,
                "helm-charts" => Page::HelmCharts,
                "helm-releases" => Page::HelmReleases,
                "istio-upgrade" => Page::IstioUpgrade,
                _ => Page::Kind(p),
            });
        } else if !arg.starts_with('-') {
            context = Some(arg);
        }
    }
    context.map(|context| Startup { context, page, select })
}

pub fn expand_home(path: &str) -> std::path::PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => dirs::home_dir().unwrap_or_default().join(rest),
        None => std::path::PathBuf::from(path),
    }
}

fn view_containers(conn: &Connection, namespace: &str, pod: &str) -> Vec<String> {
    conn.store("Pod")
        .and_then(|s| s.get(namespace, pod))
        .map(|p| {
            util::arr_at(&p, "/spec/containers")
                .iter()
                .chain(util::arr_at(&p, "/spec/initContainers"))
                .map(|c| util::vstr(c, "/name").to_string())
                .collect()
        })
        .unwrap_or_default()
}

impl eframe::App for App {
    fn ui(&mut self, root: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.show(root);
    }

    // Runs even while the window is hidden, when `ui` does not: the only place that can read the
    // tray and show the window again.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.window_events(ctx);
        self.fit_display(ctx);
    }

    // The window system swallows the button release of a move or a resize; see the function.
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        ui::titlebar::release_after_grab(ctx, raw_input);
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        storage.set_string(DISPLAY_FACTOR_KEY, self.display_factor.to_string());
    }

    // The window is transparent (see main.rs): outside the rounded corners nothing is painted.
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0; 4]
    }
}

impl App {
    /// The zoom the interface runs at: the Font size times the Display scale, which is the
    /// monitor's own factor unless the user chose one.
    pub fn scale(&self) -> f32 {
        let monitor = self.settings.display_scale.unwrap_or(self.display_factor);
        self.settings.ui_scale() * monitor.clamp(0.5, 4.0)
    }

    /// The factor "Auto" stands for on the monitor the window is on.
    pub fn auto_display_scale(&self) -> f32 {
        self.display_factor
    }

    /// Fits the interface (and a first run's window) to the monitor the window is on, once the
    /// window knows which one that is, and again when it moves to another.
    fn fit_display(&mut self, ctx: &egui::Context) {
        // egui reports the monitor in the points of the frame before, so for a frame after the
        // zoom changed the measurement is off by the change. Wait until the scale holds still.
        let ppp = ctx.pixels_per_point();
        if (ppp - self.seen_ppp).abs() > 1e-4 {
            self.seen_ppp = ppp;
            return;
        }
        let Some(os_size) = crate::display::os_monitor_size(ctx) else {
            return;
        };
        let factor = crate::display::factor(os_size);
        if (factor - self.display_factor).abs() > f32::EPSILON {
            tracing::info!(
                "monitor of {} x {} points: interface scaled by {factor}",
                os_size.x,
                os_size.y
            );
            self.display_factor = factor;
        }
        theme::apply_scale(ctx, self.scale());
        if self.fit_window {
            // Sizes are in egui points, which carry the zoom: wait for it to settle first, or the
            // window comes out sized for the wrong scale.
            let native = ctx.input(|i| i.viewport().native_pixels_per_point).unwrap_or(1.0);
            if (ppp - native * self.scale()).abs() > 0.001 {
                return;
            }
            self.fit_window = false;
            self.settings.window_fitted = true;
            self.settings.save();
            let size = crate::display::first_window(os_size) * native / ppp;
            tracing::info!("first run: window of {} x {} points", size.x, size.y);
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
        }
    }

    /// Draws one frame and applies what the user did. Separate from [`eframe::App::ui`] so tests
    /// can drive it without an eframe window.
    pub fn show(&mut self, root: &mut egui::Ui) {
        let ctx = root.ctx().clone();
        // Fill the whole window first, so any sliver between panels shows the page colour.
        root.painter().rect_filled(root.max_rect(), 0.0, self.palette.bg);
        if let Some(Startup { context, page, select }) = self.startup.take() {
            match self
                .catalog
                .clusters
                .iter()
                .find(|c| c.context == context)
                .map(|c| c.id.clone())
            {
                Some(id) => {
                    self.connect(&ctx, &id);
                    if let (Some(page), Some(view)) = (page, self.clusters.get_mut(&id)) {
                        view.set_page(page.clone());
                        if let (Page::Kind(key), Some(target)) = (&page, select) {
                            let (ns, name) = target.split_once('/').unwrap_or(("", &target));
                            view.details = Some(ObjRef::new(key, ns, name));
                        }
                    }
                }
                None => self.toast(format!("No kubeconfig context named {context}"), true),
            }
        }
        self.poll_background();
        let mut actions = std::mem::take(&mut self.menu_pending);
        self.load_icons(&ctx);
        actions.extend(self.take_icon_pick());
        self.shortcuts(&ctx, &mut actions);

        let history = match &self.screen {
            Screen::Cluster(id) => self
                .clusters
                .get(id)
                .map(|v| (!v.back.is_empty(), !v.forward.is_empty())),
            _ => None,
        };
        let (can_back, can_forward) = history.unwrap_or((false, false));
        ui::titlebar::show(root, can_back, can_forward, &self.palette, &mut actions);
        ui::titlebar::resize_edges(&ctx);

        ui::catalog::hotbar(root, self, &mut actions);

        match &self.screen {
            Screen::Catalog => ui::catalog::show(root, self, &mut actions),
            Screen::Preferences => ui::prefs::show(root, self, &mut actions),
            Screen::Cluster(id) => {
                let id = id.clone();
                let (settings, palette, forwards) = (&self.settings, self.palette, &self.forwards);
                let update = &self.update;
                match self.clusters.get_mut(&id) {
                    Some(view) => ui::cluster::show(root, view, settings, &palette, forwards, update, &mut actions),
                    None => self.screen = Screen::Catalog,
                }
            }
        }

        ui::catalog::icon_editor(&ctx, self, &mut actions);

        if self.command_palette.is_some() {
            let items = ui::palette::items(self);
            let palette = self.palette;
            let state = self.command_palette.as_mut().expect("checked above");
            let (done, chosen) = ui::palette::show(&ctx, state, &items, &palette);
            let highlighted = match ui::palette::highlighted(state, &items) {
                Some(Action::SetTheme(id)) => id.clone(),
                _ => self.settings.theme.clone(),
            };
            let picked_theme = matches!(chosen, Some(Action::SetTheme(_)));
            if let Some(action) = chosen {
                actions.push(action);
            }
            if done {
                self.command_palette = None;
                if !picked_theme && self.previewing.take().is_some_and(|t| t != self.settings.theme) {
                    let t = theme::theme(&self.settings.theme);
                    theme::apply(&ctx, t);
                    self.palette = t.palette;
                }
                self.previewing = None;
            } else if self.previewing.as_deref() != Some(highlighted.as_str()) {
                let t = theme::theme(&highlighted);
                theme::apply(&ctx, t);
                self.palette = t.palette;
                self.previewing = Some(highlighted);
            }
        }

        self.dialogs(&ctx, &mut actions);
        for action in actions {
            self.apply(&ctx, action);
        }
        self.toasts(&ctx);
        ui::titlebar::finish(&ctx, &self.palette);

        // Persist namespace choices and favorites, which Lens remembers per cluster.
        let mut changed = false;
        for (id, view) in &self.clusters {
            let current: Vec<String> = view.namespaces.iter().cloned().collect();
            if self.settings.namespaces.get(id) != Some(&current) {
                self.settings.namespaces.insert(id.clone(), current);
                changed = true;
            }
            let favorites: Vec<String> = view.favorite_namespaces.iter().cloned().collect();
            let saved = self.settings.favorite_namespaces.get(id);
            if saved.map_or(!favorites.is_empty(), |s| *s != favorites) {
                if favorites.is_empty() {
                    self.settings.favorite_namespaces.remove(id);
                } else {
                    self.settings.favorite_namespaces.insert(id.clone(), favorites);
                }
                changed = true;
            }
        }
        if changed {
            self.settings.save();
        }
        // Ages and live status tick even without watch events: each second while the window is in
        // use, rarely while it is in the background, and not at all while it is hidden (the tray
        // poll above is the only wake-up then).
        if !self.hidden {
            let focused = ctx.input(|i| i.focused);
            ctx.request_repaint_after(Duration::from_secs(if focused { 1 } else { 15 }));
        }
    }
}
