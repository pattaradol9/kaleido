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
use crate::k8s::logs::{LogQuery, LogTarget};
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

/// The app's own name: the window's title while no cluster is open.
pub const APP_NAME: &str = "Kaleido";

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

pub(crate) fn operation_error(err: &anyhow::Error) -> String {
    let mut context = Vec::new();
    for cause in err.chain() {
        if let Some(kube::Error::Api(status)) = cause.downcast_ref::<kube::Error>() {
            if status.code == 403 {
                let explanation = status.message.trim();
                context.push(if explanation.is_empty() {
                    "Permission denied by the cluster".to_string()
                } else {
                    format!("Permission denied by the cluster: {explanation}")
                });
                return context.join(": ");
            }
            break;
        }
        context.push(cause.to_string());
    }
    format!("{err:#}")
}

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
            async move { fut.await.err().map(|err| format!("{label}: {}", operation_error(&err))) }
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
    /// One merge patch per object, from the Security page's auto fix, applied side by side.
    PatchMany(Vec<(ObjRef, serde_json::Value)>),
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
    pub fn bulk_objects(&self) -> Option<Vec<ObjRef>> {
        match self {
            Op::Delete(objs) | Op::RestartMany(objs) | Op::ScaleMany(objs, _) => Some(objs.clone()),
            Op::PatchMany(patches) => Some(patches.iter().map(|(o, _)| o.clone()).collect()),
            _ => None,
        }
    }

    /// The objects the operation acts on, when the lists' bulk actions can start it. Their rows are
    /// unchecked once it has ended.
    fn targets(&self) -> Vec<ObjRef> {
        match self {
            Op::Delete(objs) | Op::RestartMany(objs) | Op::ScaleMany(objs, _) => objs.clone(),
            Op::Restart(obj) | Op::Scale(obj, _) => vec![obj.clone()],
            Op::PatchMany(patches) => patches.iter().map(|(o, _)| o.clone()).collect(),
            _ => Vec::new(),
        }
    }
}

/// A cluster's namespace list fetched for the MCP Permissions namespace menu.
#[derive(Clone, Debug)]
pub enum McpNamespaces {
    /// The one-shot fetch is running.
    Loading,
    /// The namespace names, sorted.
    Ready(BTreeSet<String>),
    /// The fetch failed; the Permissions page falls back to typing names.
    Failed(String),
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
    OpenWorkloadLogs {
        namespace: String,
        /// The Deployment or StatefulSet whose pods are read together.
        target: LogTarget,
    },
    OpenShell {
        namespace: String,
        pod: String,
        container: Option<String>,
    },
    OpenTerminal,
    /// Opens a terminal for the active cluster and runs the command in it.
    RunInTerminal(String),
    Edit(ObjRef),
    /// Opens the Create tab: manifests written as YAML in the dock.
    Create,
    /// Opens the smart form, which builds the manifest from a few fields.
    CreateWithForm,
    /// Fetches a cluster's namespaces for the MCP Permissions namespace menu.
    ListNamespaces(String),
    CreateWithWizard,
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
    AddToForwardGroup(String, Vec<crate::settings::SavedForward>),
    ShowForwardGroup(String, crate::settings::ForwardGroup),
    SaveForwardGroup(String, Vec<crate::settings::SavedForward>),
    ResumeForwardGroup(String, crate::settings::ForwardGroup),
    DeleteForwardGroup(String, String),
    ApplyForwardGroup(String, Vec<crate::settings::SavedForward>),
    PauseSelectedForwards(String, Vec<u16>),
    DeleteSelectedForwards(String, Vec<u16>),
    PauseForward(String, u16),
    ResumeForward(String, crate::settings::SavedForward),
    DeleteForward(String, u16),
    /// Opens the Traffic page limited to a pod or workload and starts capturing.
    CaptureTraffic(crate::k8s::observe::Scope),
    /// Remembers the Load Test page's inputs for a cluster.
    SaveLoadTest(String, crate::settings::LoadTestPrefs),
    OpenUrl(String),
    Connect(String),
    Disconnect(String),
    ShowCatalog,
    ShowPreferences,
    /// Opens Preferences on the AI provider settings.
    ShowAiPreferences,
    /// Opens the AI assistant page: the active cluster's, or the first ready cluster's.
    OpenChat,
    /// Opens the assistant focused on one object, with a snapshot of its state already in the
    /// prompt and the question drafted in the composer for the user to confirm or edit.
    AskAiAbout(ObjRef),
    /// Opens the About dialog.
    ShowAbout,
    /// Opens the change log dialog.
    ShowChangelog,
    /// Starts the Kaleido binary at this path and closes this copy.
    Restart(std::path::PathBuf),
    Pin(String),
    Unpin(String),
    /// Moves a pinned cluster to a slot in the hotbar's pinned list, before the item now there.
    MoveHotbar(String, usize),
    /// Opens the editor for the kubeconfig file at this path.
    EditKubeconfig(std::path::PathBuf),
    AddKubeconfig,
    ReloadCatalog,
    CommandPalette,
    SetTheme(String),
    /// Switches the app icon to a style of [`crate::app_icon::APP_ICONS`].
    SetAppIcon(String),
    Toast(String, bool),
    /// Hides the window; the app keeps running from the tray.
    HideWindow,
    /// The titlebar's close button.
    CloseWindow,
    /// Opens the icon editor for a cluster.
    EditIcon(String),
    /// Sets the avatar colour; `None` goes back to the default.
    SetClusterColor(String, Option<String>),
    /// Sets what the avatar draws on its colour: initials, nothing, or a symbol.
    SetClusterMark(String, crate::settings::AvatarMark),
    /// Opens a file dialog for the cluster's picture.
    PickClusterImage(String),
    SetClusterImage(String, PathBuf),
    ClearClusterImage(String),
    /// Quits for real, from the tray or the titlebar's File menu.
    Quit,
    /// The AI chat's model override; `None` follows `ai_model`.
    SetChatModel(Option<String>),
    /// The AI chat's permission mode, switched from the composer's Plan/Build/Yolo control.
    SetChatMode(crate::settings::ChatMode),
    /// An approval card's "Always allow" click: the tool joins the persistent allow-list, which
    /// the Preferences > AI manager lists and can remove from.
    AddAlwaysAllow(String),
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
    pub helm: ui::helm::HelmState,
    pub istio: ui::istio::IstioState,
    pub istio_dashboard: ui::istio_dashboard::DashboardState,
    pub network: ui::network::NetworkState,
    /// The cluster overview's figures, rebuilt only when the cluster's data changes.
    pub overview: Option<ui::overview::Summary>,
    pub(crate) workloads: ui::overview::WorkloadCache,
    /// The Create menu's smart form, kept while closed so reopening it resumes the draft.
    pub smart_form: Option<ui::create::SmartForm>,
    /// The Create menu's app wizard, kept while closed like the smart form.
    pub wizard: Option<ui::wizard::AppWizard>,
    /// The AI assistant conversation, which belongs to this cluster.
    pub chat: ui::chat::ChatState,
    /// The Load Test page's inputs, checks and any run in progress.
    pub load_test: ui::loadtest::LoadTestState,
    /// The Security pages' shared scan and the last reports.
    pub security: ui::security::SecurityState,
}

impl ClusterView {
    pub fn new(entry: ClusterEntry, state: ConnState, namespaces: BTreeSet<String>) -> Self {
        // The conversation saved for this cluster comes back with the view.
        let chat = ui::chat::ChatState::load(&entry.id);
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
            expanded: BTreeSet::new(),
            collapsed: BTreeSet::new(),
            helm: Default::default(),
            istio: Default::default(),
            istio_dashboard: Default::default(),
            network: Default::default(),
            overview: None,
            workloads: Default::default(),
            smart_form: None,
            wizard: None,
            chat,
            load_test: Default::default(),
            security: Default::default(),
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
        let previous = std::mem::replace(&mut self.page, page);
        if self.page != Page::WorkloadsOverview {
            self.workloads = Default::default();
        }
        self.drop_left_row_caches();
        previous
    }

    /// Drops the row caches of the list pages the view has left. Only the list page being shown
    /// keeps its cache; every other kind keeps its state — sort, checks, hidden columns, and the
    /// dragged column widths, which egui persists on its own — but rebuilds its rows when visited
    /// again, so browsing kinds does not pin one string set per kind for the cluster's lifetime.
    fn drop_left_row_caches(&mut self) {
        let shown = match &self.page {
            Page::Kind(kind) => Some(kind.as_str()),
            _ => None,
        };
        for (kind, state) in &mut self.lists {
            if Some(kind.as_str()) != shown {
                state.cache = None;
            }
        }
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
    McpConfirm {
        description: String,
        details: Option<String>,
    },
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
    AddToForwardGroup {
        cluster_id: String,
        forwards: Vec<crate::settings::SavedForward>,
        selected_group: Option<String>,
    },
    ShowForwardGroup {
        cluster_id: String,
        group: crate::settings::ForwardGroup,
        editing: bool,
        remove: Vec<bool>,
    },
    SaveForwardGroup {
        cluster_id: String,
        forwards: Vec<crate::settings::SavedForward>,
        name: String,
    },
    ResumeForwardGroup {
        cluster_id: String,
        forwards: Vec<crate::settings::SavedForward>,
        ports: Vec<String>,
    },
    AddKubeconfig {
        path: String,
        pasted: String,
        error: Option<String>,
    },
    EditKubeconfig {
        path: std::path::PathBuf,
        text: String,
        error: Option<String>,
    },
    About,
    Changelog,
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

#[derive(Default)]
struct ForwardRestore {
    remaining: usize,
    restored: usize,
    errors: Vec<String>,
}

struct PendingForward {
    restore: Option<std::rc::Rc<std::cell::RefCell<ForwardRestore>>>,
    task: Task<Forward>,
    open: bool,
    cluster_id: String,
    requested: crate::settings::SavedForward,
}

fn remember_forward(settings: &mut Settings, cluster_id: &str, forward: crate::settings::SavedForward) {
    let entries = settings.port_forwards.entry(cluster_id.to_string()).or_default();
    if let Some(existing) = entries.iter_mut().find(|entry| entry.local_port == forward.local_port) {
        *existing = forward;
    } else {
        entries.push(forward);
    }
    settings.save();
}

fn same_forward_target(a: &crate::settings::SavedForward, b: &crate::settings::SavedForward) -> bool {
    a.target == b.target && a.namespace == b.namespace && a.name == b.name && a.remote_port == b.remote_port
}

fn merge_group_forwards(
    existing: &mut Vec<crate::settings::SavedForward>,
    incoming: &[crate::settings::SavedForward],
) -> (usize, usize) {
    let mut merged = Vec::with_capacity(existing.len() + incoming.len());
    let mut duplicates = 0;
    for forward in existing.drain(..) {
        if merged.iter().any(|saved| same_forward_target(saved, &forward)) {
            duplicates += 1;
        } else {
            merged.push(forward);
        }
    }
    let mut added = 0;
    for forward in incoming {
        if merged.iter().any(|saved| same_forward_target(saved, forward)) {
            duplicates += 1;
        } else {
            merged.push(forward.clone());
            added += 1;
        }
    }
    *existing = merged;
    (added, duplicates)
}

fn saved_from_live(forward: &Forward) -> crate::settings::SavedForward {
    crate::settings::SavedForward {
        target: forward.target,
        namespace: forward.namespace.clone(),
        name: forward.name.clone(),
        remote_port: forward.remote_port,
        local_port: forward.local_port,
        active: true,
    }
}

pub struct App {
    pub settings: Settings,
    mcp_bridge: Option<crate::mcp::bridge::Bridge>,
    mcp_pending: Option<crate::mcp::bridge::Pending>,
    mcp_write_tasks: Vec<tokio::task::JoinHandle<()>>,
    mcp_forwards: Vec<(Task<Forward>, crate::mcp::bridge::Pending)>,
    /// Namespace lists fetched for the MCP Permissions namespace menu, keyed by cluster id.
    pub mcp_namespaces: HashMap<String, McpNamespaces>,
    /// The namespace fetches above, in flight.
    mcp_namespace_tasks: Vec<(String, Task<BTreeSet<String>>)>,
    mcp_active_forwards: Vec<(String, u16, String)>,
    mcp_forward_policy_cache: Option<(std::time::Instant, Result<crate::mcp::policy::Policy, String>)>,
    pub catalog: Catalog,
    pub clusters: HashMap<String, ClusterView>,
    pub screen: Screen,
    pub palette: Palette,
    pub dialog: Option<Dialog>,
    pub toasts: Vec<Toast>,
    /// The About dialog's update check and download, kept while the dialog is closed.
    pub update: update::State,
    /// Set once this run has installed a release on its own.
    update_attempted: bool,
    /// The istioctl programs found on this machine and an install under way, for Preferences.
    pub istioctl_setup: ui::prefs::IstioctlSetup,
    /// The k6 programs found on this machine and an install under way, for Preferences.
    pub k6_setup: ui::prefs::K6Setup,
    /// The helm programs found on this machine and an install under way, for Preferences.
    pub helm_setup: ui::prefs::HelmSetup,
    /// The provider connection and model catalog shown in Preferences > AI.
    pub ai_setup: ui::prefs::AiSetupState,
    pub mcp_install: Option<crate::task::Task<String>>,
    pub forwards: Vec<Forward>,
    pending_forwards: Vec<PendingForward>,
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
    /// Development-only request from a newer desktop instance.
    replacement_request: Option<PathBuf>,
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
    /// The name last given to the window system's title, so it is only sent when it changes.
    window_title: String,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let mut settings = Settings::load();
        settings.migrate_ai_connections();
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
        theme::install_selected_fonts(&cc.egui_ctx, &settings);
        let icon = crate::app_icon::app_icon(&settings.app_icon);
        crate::app_icon::select(&cc.egui_ctx, icon);
        #[cfg(target_os = "linux")]
        crate::app_icon::install_launcher_icon(icon);
        let catalog = catalog::load(&settings.kubeconfigs);
        let fitted = settings.window_fitted;
        Self {
            palette: theme::theme(&settings.theme).palette,
            mcp_pending: None,
            mcp_write_tasks: Vec::new(),
            mcp_forwards: Vec::new(),
            mcp_namespaces: HashMap::new(),
            mcp_namespace_tasks: Vec::new(),
            mcp_active_forwards: Vec::new(),
            mcp_forward_policy_cache: None,
            mcp_bridge: match crate::mcp::bridge::Bridge::start(cc.egui_ctx.clone()) {
                Ok(bridge) => Some(bridge),
                Err(err) => {
                    tracing::warn!("MCP bridge unavailable: {err:#}");
                    None
                }
            },
            settings,
            catalog,
            clusters: HashMap::new(),
            screen: Screen::Catalog,
            dialog: None,
            toasts: Vec::new(),
            // One check at launch, so the top bar can offer an update without About being opened.
            update: update::State::check(&cc.egui_ctx),
            update_attempted: false,
            istioctl_setup: Default::default(),
            k6_setup: Default::default(),
            helm_setup: Default::default(),
            ai_setup: Default::default(),
            mcp_install: None,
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
            replacement_request: None,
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
            // The titlebar startup gave the window; one more send on the first frame is harmless.
            window_title: String::new(),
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

    pub fn set_replacement_request(&mut self, request: Option<PathBuf>) {
        self.replacement_request = request;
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
            mcp_bridge: None,
            mcp_pending: None,
            mcp_write_tasks: Vec::new(),
            mcp_forwards: Vec::new(),
            mcp_namespaces: HashMap::new(),
            mcp_namespace_tasks: Vec::new(),
            mcp_active_forwards: Vec::new(),
            mcp_forward_policy_cache: None,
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
            update_attempted: false,
            istioctl_setup: Default::default(),
            k6_setup: Default::default(),
            helm_setup: Default::default(),
            ai_setup: Default::default(),
            mcp_install: None,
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
            replacement_request: None,
            menu_pending: Vec::new(),
            catalog_reloading_until: None,
            hidden: false,
            icon_textures: HashMap::new(),
            icon_pick: None,
            usage: crate::usage::Usage::demo(),
            display_factor: 1.0,
            seen_ppp: 0.0,
            fit_window: false,
            window_title: String::new(),
        })
    }

    /// Tray commands, and the window's close button: with a tray icon, closing hides the window
    /// instead of ending the process.
    fn window_events(&mut self, ctx: &egui::Context) {
        if !self.quitting
            && self
                .replacement_request
                .as_ref()
                .is_some_and(|request| request.exists())
        {
            // Unlike the ordinary quit watchdog, replacement must let eframe save and unwind.
            self.quitting = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        let events = crate::tray::menu_events();
        let menu_actions = self.menu.as_ref().map(|menu| menu.actions(&events)).unwrap_or_default();
        let commands = self.tray.as_ref().map(|tray| tray.poll(&events)).unwrap_or_default();
        for command in commands {
            match command {
                crate::tray::Command::Show => self.show_window(ctx),
                crate::tray::Command::CheckUpdates => {
                    self.show_window(ctx);
                    // Checking over an install would lose track of it and offer it again.
                    if !self.update.is_installing() {
                        self.update = update::State::check(ctx);
                    }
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
        // A hidden window gets no frames of its own. Tray events wake it (see `wake_on_events`);
        // this is only the safety net for one that did not.
        if self.hidden {
            ctx.request_repaint_after(std::time::Duration::from_secs(1));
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
        // Wayland cannot hide a window, and it cannot restore a minimized one either: the tray's
        // Show does nothing there. So keep the window on screen rather than minimize it for good.
        if !crate::tray::can_hide_window() {
            return self.toast("Hiding to the tray isn't available on Wayland", false);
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
        // Chats save on a short delay; whatever is still waiting goes to disk before the exit.
        ui::chat::flush(self);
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

    /// What the window calls itself: the cluster on screen — by the same name the catalog shows,
    /// so a name set in the icon editor is the one in the titlebar — and the app's own name while
    /// no cluster is open.
    pub fn title_name(&self) -> String {
        match &self.screen {
            Screen::Cluster(id) => self
                .catalog
                .clusters
                .iter()
                .find(|c| &c.id == id)
                .map_or_else(|| APP_NAME.to_string(), |entry| self.cluster_name(entry)),
            _ => APP_NAME.to_string(),
        }
    }

    /// The name a cluster shows: the one the user gave it, else its kubeconfig context.
    pub fn cluster_name(&self, entry: &ClusterEntry) -> String {
        self.settings
            .cluster_names
            .get(&entry.id)
            .cloned()
            .unwrap_or_else(|| entry.context.clone())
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
            .map(|objs| (conn.entry.id.clone(), objs));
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
            Op::PatchMany(patches) => {
                let n = patches.len();
                (
                    format!("Auto fix {n} objects"),
                    Task::spawn(ctx, async move {
                        use futures::StreamExt as _;
                        let failed: Vec<String> = futures::stream::iter(patches)
                            .map(|(o, patch)| {
                                let label = o.label();
                                let conn = conn.clone();
                                async move {
                                    ops::patch(conn, o.key, o.namespace, o.name, patch)
                                        .await
                                        .err()
                                        .map(|err| format!("{label}: {}", operation_error(&err)))
                                }
                            })
                            .buffer_unordered(BULK_PARALLEL)
                            .filter_map(futures::future::ready)
                            .collect()
                            .await;
                        if failed.is_empty() {
                            Ok(format!("Auto-fixed {n} objects"))
                        } else {
                            Err(anyhow::anyhow!(
                                "{} of {} not fixed. {}",
                                failed.len(),
                                n,
                                failed.join("; ")
                            ))
                        }
                    }),
                )
            }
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

    /// Opens the AI assistant page for the active, connected cluster only.
    fn open_chat_page(&mut self) -> Option<String> {
        let target = match &self.screen {
            Screen::Cluster(id) if self.clusters.get(id).and_then(|view| view.conn()).is_some() => Some(id.clone()),
            _ => None,
        };
        let Some(id) = target else {
            self.toast("Open a connected cluster to chat with its assistant", true);
            return None;
        };
        self.screen = Screen::Cluster(id.clone());
        if let Some(view) = self.clusters.get_mut(&id)
            && view.page != Page::Chat
        {
            let previous = view.set_page(Page::Chat);
            view.back.push(previous);
            view.forward.clear();
        }
        Some(id)
    }

    /// The details drawer's "Ask AI": opens the assistant focused on the object, with a snapshot of
    /// its state in the prompt and a question derived from that snapshot in the composer, so the
    /// user confirms or edits it before anything is sent.
    fn ask_ai_about(&mut self, target: ObjRef) {
        let Some(id) = self.open_chat_page() else { return };
        let Some(view) = self.clusters.get_mut(&id) else { return };
        let conn = match &view.state {
            ConnState::Ready(conn) => conn.clone(),
            _ => return,
        };
        let Some(obj) = conn
            .store(&target.key)
            .and_then(|store| store.get(&target.namespace, &target.name))
        else {
            self.toast(format!("{} is no longer loaded", target.label()), true);
            return;
        };
        let focus = crate::ai::brief::for_object(&conn, &target.key, &obj);
        // Every click starts a conversation of its own: the question is about this one object, and
        // mixing it into whatever was on screen would drag that transcript (and its earlier tool
        // results) along. The session that was open is archived first, so it keeps its file and
        // its place in the history dropdown.
        let cluster_id = view.entry.id.clone();
        crate::ui::chat::ChatState::new_session(&cluster_id, &mut view.chat);
        view.chat.input = crate::thai::ThaiBuffer::new(focus.question());
        view.chat.focus = Some(focus);
        // The drawer gives way to the conversation about it; Back from the chat returns to the
        // list the drawer came from, with the selection cleared rather than re-opened.
        view.details = None;
        view.chat.follow = true;
        // The composer does not exist in this frame — the page has not been drawn yet — so the
        // chat page takes the focus on its next draw, when the field is there to receive it.
        view.chat.focus_input = true;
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
                        target: LogTarget::Pod { name: pod, container },
                        tail_lines: tail,
                        timestamps,
                        previous: false,
                        follow: true,
                    };
                    view.dock.open_tab(DockKind::logs(&conn, query, containers, ctx));
                }
            }
            Action::OpenWorkloadLogs { namespace, target } => {
                let (tail, timestamps) = (self.settings.log_tail_lines, self.settings.log_timestamps);
                if let Some(view) = self.active_view()
                    && let Some(conn) = view.conn().cloned()
                {
                    let query = LogQuery {
                        namespace,
                        target,
                        tail_lines: tail,
                        timestamps,
                        previous: false,
                        follow: true,
                    };
                    view.dock.open_tab(DockKind::logs(&conn, query, Vec::new(), ctx));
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
            Action::RunInTerminal(command) => {
                let shell = self.settings.shell();
                if let Some(view) = self.active_view() {
                    let kind = DockKind::local_terminal_running(&view.entry, &shell, Some(&command), ctx);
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
            Action::CreateWithWizard => {
                if let Some(view) = self.active_view()
                    && view.conn().is_some()
                {
                    ui::wizard::open(view);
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
                    open: false,
                });
            }
            Action::AddToForwardGroup(cluster_id, forwards) => {
                self.dialog = Some(Dialog::AddToForwardGroup {
                    cluster_id,
                    forwards,
                    selected_group: None,
                });
            }
            Action::ShowForwardGroup(cluster_id, group) => {
                let remove = vec![false; group.forwards.len()];
                self.dialog = Some(Dialog::ShowForwardGroup {
                    cluster_id,
                    group,
                    editing: false,
                    remove,
                });
            }
            Action::SaveForwardGroup(cluster_id, forwards) => {
                self.dialog = Some(Dialog::SaveForwardGroup {
                    cluster_id,
                    forwards,
                    name: String::new(),
                });
            }
            Action::DeleteForwardGroup(cluster_id, name) => {
                if let Some(groups) = self.settings.forward_groups.get_mut(&cluster_id) {
                    groups.retain(|group| group.name != name);
                    self.settings.save();
                }
            }
            Action::ResumeForwardGroup(cluster_id, group) => {
                let forwards: Vec<_> =
                    group
                        .forwards
                        .into_iter()
                        .filter(|requested| {
                            !self.forwards.iter().any(|f| {
                                f.cluster_id == cluster_id && same_forward_target(&saved_from_live(f), requested)
                            }) && !self
                                .pending_forwards
                                .iter()
                                .any(|f| f.cluster_id == cluster_id && same_forward_target(&f.requested, requested))
                        })
                        .collect();
                if forwards.is_empty() {
                    self.toast("All group connections are already running or starting", false);
                } else {
                    let ports = forwards.iter().map(|f| f.local_port.to_string()).collect();
                    self.dialog = Some(Dialog::ResumeForwardGroup {
                        cluster_id,
                        forwards,
                        ports,
                    });
                }
            }
            Action::ApplyForwardGroup(cluster_id, forwards) => {
                let restore = std::rc::Rc::new(std::cell::RefCell::new(ForwardRestore::default()));
                for forward in forwards {
                    if let Err(error) = self.resume_forward(ctx, cluster_id.clone(), forward, Some(restore.clone())) {
                        restore.borrow_mut().errors.push(error);
                    }
                }
                if restore.borrow().remaining == 0 && !restore.borrow().errors.is_empty() {
                    self.toast(
                        format!("Failed to resume connections: {}", restore.borrow().errors.join("; ")),
                        true,
                    );
                }
            }
            Action::PauseSelectedForwards(cluster_id, ports) => {
                self.forwards
                    .retain(|f| f.cluster_id != cluster_id || !ports.contains(&f.local_port));
                if let Some(saved) = self.settings.port_forwards.get_mut(&cluster_id) {
                    for config in saved.iter_mut().filter(|f| ports.contains(&f.local_port)) {
                        config.active = false;
                    }
                    self.settings.save();
                }
                self.toast(
                    format!(
                        "Paused {} port forward{}",
                        ports.len(),
                        if ports.len() == 1 { "" } else { "s" }
                    ),
                    false,
                );
            }
            Action::DeleteSelectedForwards(cluster_id, ports) => {
                self.forwards
                    .retain(|f| f.cluster_id != cluster_id || !ports.contains(&f.local_port));
                if let Some(saved) = self.settings.port_forwards.get_mut(&cluster_id) {
                    saved.retain(|f| !ports.contains(&f.local_port));
                    if saved.is_empty() {
                        self.settings.port_forwards.remove(&cluster_id);
                    }
                    self.settings.save();
                }
                self.toast(
                    format!(
                        "Deleted {} port forward{}",
                        ports.len(),
                        if ports.len() == 1 { "" } else { "s" }
                    ),
                    false,
                );
            }
            Action::PauseForward(cluster_id, local_port) => {
                self.forwards
                    .retain(|f| f.cluster_id != cluster_id || f.local_port != local_port);
                if let Some(saved) = self.settings.port_forwards.get_mut(&cluster_id) {
                    if let Some(config) = saved.iter_mut().find(|s| s.local_port == local_port) {
                        config.active = false;
                    }
                    self.settings.save();
                }
                self.toast(format!("Paused forwarding on localhost:{local_port}"), false);
            }
            Action::ResumeForward(cluster_id, requested) => {
                if let Err(error) = self.resume_forward(ctx, cluster_id, requested, None) {
                    self.toast(error, true);
                }
            }
            Action::DeleteForward(cluster_id, local_port) => {
                self.forwards
                    .retain(|f| f.cluster_id != cluster_id || f.local_port != local_port);
                if let Some(saved) = self.settings.port_forwards.get_mut(&cluster_id) {
                    saved.retain(|s| s.local_port != local_port);
                    if saved.is_empty() {
                        self.settings.port_forwards.remove(&cluster_id);
                    }
                    self.settings.save();
                }
                self.toast(format!("Deleted port forward on localhost:{local_port}"), false);
            }
            Action::OpenUrl(url) => {
                if let Err(err) = open::that_detached(&url) {
                    self.toast(format!("Opening {url}: {err}"), true);
                }
            }
            Action::ListNamespaces(id) => {
                // One fetch at a time; a finished list is kept for the session.
                if !matches!(
                    self.mcp_namespaces.get(&id),
                    Some(McpNamespaces::Loading | McpNamespaces::Ready(_))
                ) {
                    match self.catalog.clusters.iter().find(|c| c.id == *id).cloned() {
                        Some(entry) => {
                            self.mcp_namespaces.insert(id.clone(), McpNamespaces::Loading);
                            let task = Task::spawn(ctx, async move {
                                let client = Connection::bare_client(&entry).await?;
                                let api: kube::Api<k8s_openapi::api::core::v1::Namespace> = kube::Api::all(client);
                                let list = api.list(&kube::api::ListParams::default()).await?;
                                Ok(list
                                    .items
                                    .into_iter()
                                    .filter_map(|ns| ns.metadata.name)
                                    .collect::<BTreeSet<_>>())
                            });
                            self.mcp_namespace_tasks.push((id.clone(), task));
                        }
                        None => {
                            self.mcp_namespaces.insert(
                                id.clone(),
                                McpNamespaces::Failed("cluster is not in any kubeconfig".into()),
                            );
                        }
                    }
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
            Action::ShowAiPreferences => {
                ui::prefs::open_ai(ctx);
                self.screen = Screen::Preferences;
            }
            Action::OpenChat => {
                self.open_chat_page();
            }
            Action::AskAiAbout(target) => self.ask_ai_about(target),
            Action::ShowAbout => self.dialog = Some(Dialog::About),
            Action::ShowChangelog => self.dialog = Some(Dialog::Changelog),
            Action::Restart(path) => match update::relaunch(&path) {
                Ok(()) => self.quit(ctx),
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
            Action::MoveHotbar(id, slot) => {
                if let Some(from) = self.settings.hotbar.iter().position(|h| *h == id) {
                    let item = self.settings.hotbar.remove(from);
                    // Taking the item out shifts the slots after it up by one.
                    let to = if from < slot { slot - 1 } else { slot };
                    self.settings.hotbar.insert(to.min(self.settings.hotbar.len()), item);
                    self.settings.save();
                }
            }
            Action::EditKubeconfig(path) => match std::fs::read_to_string(&path) {
                Ok(text) => {
                    self.dialog = Some(Dialog::EditKubeconfig {
                        path,
                        text,
                        error: None,
                    })
                }
                Err(err) => self.toast(format!("Couldn't read {}: {err}", path.display()), true),
            },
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
            Action::SetAppIcon(id) => {
                let icon = crate::app_icon::app_icon(&id);
                crate::app_icon::apply(ctx, icon);
                if let Some(Err(err)) = self.tray.as_ref().map(|tray| tray.set_icon(icon)) {
                    tracing::warn!("changing the tray icon: {err}");
                }
                self.settings.app_icon = icon.id.to_string();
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
            Action::SetClusterMark(id, mark) => {
                if self.edit_icon(&id, |icon| icon.mark = mark) {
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
            Action::SetChatModel(model) => {
                if let Some(id) = self.settings.default_ai_connection().map(|connection| connection.id)
                    && let Some(connection) = self
                        .settings
                        .ai_connections
                        .iter_mut()
                        .flatten()
                        .find(|connection| connection.id == id)
                    && connection.chat_model != model
                {
                    connection.chat_model = model;
                    self.settings.save();
                }
            }
            Action::SaveLoadTest(cluster_id, prefs) => {
                if self.settings.load_tests.get(&cluster_id) != Some(&prefs) {
                    self.settings.load_tests.insert(cluster_id, prefs);
                    self.settings.save();
                }
            }
            Action::SetChatMode(mode) => {
                if self.settings.chat_mode != mode {
                    self.settings.chat_mode = mode;
                    self.settings.save();
                }
            }
            Action::AddAlwaysAllow(name) => {
                // A list, not a set: repeated approvals of the same tool must not pile up
                // entries the Preferences manager would show once per copy.
                if !self.settings.ai_allow_always.contains(&name) {
                    self.settings.ai_allow_always.push(name);
                    self.settings.save();
                }
            }
            Action::CloseWindow => self.quit(ctx),
            Action::Quit => self.quit(ctx),
        }
    }

    fn resume_forward(
        &mut self,
        ctx: &egui::Context,
        cluster_id: String,
        mut requested: crate::settings::SavedForward,
        restore: Option<std::rc::Rc<std::cell::RefCell<ForwardRestore>>>,
    ) -> Result<(), String> {
        let duplicate = self
            .forwards
            .iter()
            .filter(|forward| forward.cluster_id == cluster_id)
            .find_map(|forward| {
                let active = saved_from_live(forward);
                (same_forward_target(&active, &requested)
                    || (requested.local_port != 0 && active.local_port == requested.local_port))
                    .then(|| {
                        format!(
                            "{}/{} port {} is already connected",
                            requested.namespace, requested.name, requested.remote_port
                        )
                    })
            })
            .or_else(|| {
                self.pending_forwards
                    .iter()
                    .filter(|pending| pending.cluster_id == cluster_id)
                    .find_map(|pending| {
                        (same_forward_target(&pending.requested, &requested)
                            || (requested.local_port != 0 && pending.requested.local_port == requested.local_port))
                            .then(|| {
                                format!(
                                    "{}/{} port {} is already connecting",
                                    requested.namespace, requested.name, requested.remote_port
                                )
                            })
                    })
            });
        if let Some(reason) = duplicate {
            return Err(reason);
        }
        let Some(conn) = self.clusters.get(&cluster_id).and_then(|v| v.conn().cloned()) else {
            return Err("Connect to this cluster to resume the port forward".into());
        };
        requested.active = true;
        let configs = self.settings.port_forwards.entry(cluster_id.clone()).or_default();
        if let Some(config) = configs.iter_mut().find(|s| same_forward_target(s, &requested)) {
            *config = requested.clone();
        } else {
            configs.push(requested.clone());
        }
        self.settings.save();
        let (target, namespace, name, remote_port, local_port, repaint) = (
            requested.target,
            requested.namespace.clone(),
            requested.name.clone(),
            requested.remote_port,
            requested.local_port,
            ctx.clone(),
        );
        let task = Task::spawn(ctx, async move {
            Forward::start(conn, target, namespace, name, remote_port, local_port, repaint).await
        });
        if let Some(restore) = &restore {
            restore.borrow_mut().remaining += 1;
        }
        self.pending_forwards.push(PendingForward {
            restore,
            task,
            open: false,
            cluster_id,
            requested,
        });
        Ok(())
    }

    fn poll_background(&mut self, ctx: &egui::Context) {
        let mut istio_actions = Vec::new();
        let mut connected = Vec::new();
        for (id, view) in &mut self.clusters {
            view.dock
                .release_hidden_logs(matches!(&self.screen,Screen::Cluster(active) if active==id));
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
                        connected.push((view.entry.id.clone(), conn.clone()));
                        ConnState::Ready(conn)
                    }
                    Err(err) => ConnState::Failed(format!("{err:#}")),
                };
            }
        }
        for (id, conn) in connected {
            if let Some(saved) = self.settings.port_forwards.get(&id).cloned() {
                let restore = std::rc::Rc::new(std::cell::RefCell::new(ForwardRestore::default()));
                for forward in saved {
                    if !forward.active {
                        continue;
                    }
                    let already_running = self
                        .forwards
                        .iter()
                        .any(|f| f.cluster_id == id && f.local_port == forward.local_port);
                    let already_starting = self
                        .pending_forwards
                        .iter()
                        .any(|pending| pending.cluster_id == id && pending.requested.local_port == forward.local_port);
                    if already_running || already_starting {
                        continue;
                    }
                    let requested = forward.clone();
                    let (t, ns, name, remote, local, repaint) = (
                        forward.target,
                        forward.namespace.clone(),
                        forward.name.clone(),
                        forward.remote_port,
                        forward.local_port,
                        ctx.clone(),
                    );
                    let conn = conn.clone();
                    let task = Task::spawn(ctx, async move {
                        Forward::start(conn, t, ns, name, remote, local, repaint).await
                    });
                    restore.borrow_mut().remaining += 1;
                    self.pending_forwards.push(PendingForward {
                        restore: Some(restore.clone()),
                        task,
                        open: false,
                        cluster_id: id.clone(),
                        requested,
                    });
                }
            }
        }
        for action in istio_actions {
            if let Action::Toast(message, error) = action {
                self.toast(message, error);
            }
        }

        // The AI assistant's agent loop: takes finished tasks and keeps the conversation going.
        ui::chat::poll(self, ctx);

        // The check made at launch, and any made since: without this the top bar would only learn
        // of an update once About or Preferences had been opened.
        self.update.poll();
        // Only the first time: after a failure the user is offered the button instead.
        if !self.update_attempted && self.settings.auto_update {
            self.update_attempted = self.update.install_unattended(ctx);
        }

        let mut finished = Vec::new();
        self.ops.retain_mut(|op| match op.task.take() {
            Some(result) => {
                let label = &op.label;
                let toast = match result {
                    Ok(msg) => (format!("{label}: {msg}"), false),
                    Err(err) => (format!("{label} failed: {}", operation_error(&err)), true),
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
        self.pending_forwards.retain_mut(|pending| match pending.task.take() {
            Some(result) => {
                started.push((
                    result,
                    pending.open,
                    pending.cluster_id.clone(),
                    pending.requested.clone(),
                    pending.restore.clone(),
                ));
                false
            }
            None => true,
        });
        for (result, open, cluster_id, requested, restore) in started {
            let mut restored = false;
            let mut restore_error = None;
            match result {
                // The cluster was disconnected while the forward was starting: dropping it stops it,
                // instead of leaving a listener on a cluster that is no longer open.
                Ok(forward) if !self.clusters.contains_key(&forward.cluster_id) => drop(forward),
                Ok(forward) => {
                    let still_active = requested.local_port == 0
                        || self
                            .settings
                            .port_forwards
                            .get(&cluster_id)
                            .is_some_and(|saved| saved.iter().any(|entry| entry == &requested && entry.active));
                    if !still_active {
                        drop(forward);
                    } else {
                        let url = forward.url();
                        if restore.is_some() {
                            restored = true;
                        } else {
                            self.toast(
                                format!(
                                    "Forwarding {url} -> {}/{}:{}",
                                    forward.namespace, forward.name, forward.remote_port
                                ),
                                false,
                            );
                        }
                        if open {
                            let _ = open::that_detached(&url);
                        }
                        let saved = saved_from_live(&forward);
                        remember_forward(&mut self.settings, &forward.cluster_id, saved);
                        self.forwards.push(forward);
                    }
                }
                Err(err) => {
                    if requested.local_port != 0
                        && let Some(saved) = self.settings.port_forwards.get_mut(&cluster_id)
                        && let Some(entry) = saved.iter_mut().find(|entry| entry.local_port == requested.local_port)
                    {
                        entry.active = false;
                        self.settings.save();
                    }
                    if restore.is_some() {
                        restore_error = Some(format!(
                            "{}/{}:{}: {err:#}",
                            requested.namespace, requested.name, requested.remote_port
                        ));
                    } else {
                        self.toast(format!("Port forward failed: {err:#}"), true);
                    }
                }
            }
            if let Some(restore) = restore {
                let mut restore = restore.borrow_mut();
                restore.remaining -= 1;
                restore.restored += usize::from(restored);
                if let Some(error) = restore_error {
                    restore.errors.push(error);
                }
                if restore.remaining == 0 && (restore.restored > 0 || !restore.errors.is_empty()) {
                    let mut message = format!(
                        "Restored {} port forward{}",
                        restore.restored,
                        if restore.restored == 1 { "" } else { "s" }
                    );
                    if !restore.errors.is_empty() {
                        message.push_str(&format!(
                            "; {} failed: {}",
                            restore.errors.len(),
                            restore.errors.join("; ")
                        ));
                    }
                    self.toast(message, !restore.errors.is_empty());
                }
            }
        }
    }

    fn dialogs(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        let Some(dialog) = &mut self.dialog else { return };
        let mut close = false;
        let mut mcp_approved = false;
        let p = self.palette;
        let modal = egui::Modal::new(egui::Id::unique("dialog"))
            .frame(ui::dialog_frame(&p))
            .backdrop_color(egui::Color32::from_black_alpha(150))
            .show(ctx, |ui| {
                ui.set_width(ui::width::DIALOG);
                match dialog {
                    Dialog::McpConfirm { description, details } => {
                        ui::dialog_title(ui, "Confirm MCP action", description, &p);
                        if let Some(details) = details {
                            egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
                                ui.monospace(details.as_str());
                            });
                        }
                        ui::dialog_footer(ui, |ui| {
                            if ui::danger_button(ui, "Allow once", &p).clicked() {
                                mcp_approved = true;
                                close = true;
                            }
                            if ui::tool_button(ui, "Deny", &p).clicked() {
                                close = true;
                            }
                        });
                    }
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
                    Dialog::AddToForwardGroup {
                        cluster_id,
                        forwards,
                        selected_group,
                    } => {
                        ui::dialog_title(
                            ui,
                            "Add to group",
                            &format!("Choose a group for {} selected connections.", forwards.len()),
                            &p,
                        );
                        ui.label(RichText::new("Group").color(p.muted));
                        ui.add_space(space::XS);
                        let label = selected_group.as_deref().unwrap_or("Choose a group").to_string();
                        let width = ui.available_width();
                        ui::select(ui, &label, width, &p, |ui| {
                            let menu_width = ui.available_width();
                            egui::ScrollArea::vertical()
                                .max_height(240.0)
                                .auto_shrink([false, true])
                                .show(ui, |ui| {
                                    ui.set_min_width(menu_width);
                                    if let Some(groups) = self.settings.forward_groups.get(cluster_id) {
                                        for group in groups {
                                            let option = egui::Button::selectable(
                                                selected_group.as_ref() == Some(&group.name),
                                                "",
                                            );
                                            let response =
                                                ui.add_sized([ui.available_width(), ui::size::CONTROL], option);
                                            let font = egui::TextStyle::Body.resolve(ui.style());
                                            let count = format!("{} connections", group.forwards.len());
                                            let count_width = ui
                                                .painter()
                                                .layout_no_wrap(count.clone(), font.clone(), p.muted)
                                                .size()
                                                .x;
                                            let rect = response.rect.shrink2(egui::vec2(space::M, 0.0));
                                            let name_rect = egui::Rect::from_min_max(
                                                rect.min,
                                                egui::pos2(
                                                    (rect.right() - count_width - space::M).max(rect.left()),
                                                    rect.bottom(),
                                                ),
                                            );
                                            ui.painter().with_clip_rect(name_rect).text(
                                                name_rect.left_center(),
                                                egui::Align2::LEFT_CENTER,
                                                &group.name,
                                                font.clone(),
                                                p.text,
                                            );
                                            ui.painter().text(
                                                rect.right_center(),
                                                egui::Align2::RIGHT_CENTER,
                                                count,
                                                font,
                                                p.muted,
                                            );
                                            if response.on_hover_text(&group.name).clicked() {
                                                *selected_group = Some(group.name.clone());
                                                ui.close();
                                            }
                                        }
                                    }
                                });
                        });
                        ui::dialog_footer(ui, |ui| {
                            if ui
                                .add_enabled_ui(selected_group.is_some(), |ui| ui::primary_button(ui, "Add", &p))
                                .inner
                                .clicked()
                            {
                                if let Some(group) =
                                    self.settings.forward_groups.get_mut(cluster_id).and_then(|groups| {
                                        groups
                                            .iter_mut()
                                            .find(|group| Some(&group.name) == selected_group.as_ref())
                                    })
                                {
                                    let (added, duplicates) = merge_group_forwards(&mut group.forwards, forwards);
                                    let mut message = format!(
                                        "Added {added} connection{} to {}",
                                        if added == 1 { "" } else { "s" },
                                        group.name
                                    );
                                    if duplicates > 0 {
                                        message.push_str(&format!(
                                            "; removed {duplicates} duplicate{}",
                                            if duplicates == 1 { "" } else { "s" }
                                        ));
                                    }
                                    self.settings.save();
                                    actions.push(Action::Toast(message, false));
                                }
                                close = true;
                            }
                            if ui::tool_button(ui, "Cancel", &p).clicked() {
                                close = true;
                            }
                        });
                    }
                    Dialog::ShowForwardGroup {
                        cluster_id,
                        group,
                        editing,
                        remove,
                    } => {
                        let subtitle = if *editing {
                            "Select connections to remove from this group."
                        } else {
                            "Connections saved in this group."
                        };
                        ui::dialog_title(ui, &group.name, subtitle, &p);
                        if group.forwards.is_empty() {
                            ui.label(RichText::new("No connections in this group.").color(p.muted));
                        } else {
                            let mut table = egui_extras::TableBuilder::new(ui)
                                .id_salt("show_group_connections")
                                .max_scroll_height(320.0)
                                .cell_layout(egui::Layout::left_to_right(egui::Align::Center));
                            if *editing {
                                table = table.column(egui_extras::Column::exact(32.0));
                            }
                            table = table
                                .column(egui_extras::Column::remainder().clip(true))
                                .column(egui_extras::Column::exact(88.0));
                            table
                                .header(ui::size::TABLE_HEADER, |mut header| {
                                    if *editing {
                                        header.col(|ui| {
                                            let mut all = remove.iter().all(|selected| *selected);
                                            if ui::checkbox_centered(ui, &mut all, "Select all", &p).changed() {
                                                remove.fill(all);
                                            }
                                        });
                                    }
                                    for title in ["CONNECTION", "LOCAL PORT"] {
                                        header.col(|ui| {
                                            ui.label(RichText::new(title).size(11.0).strong().color(p.muted));
                                        });
                                    }
                                })
                                .body(|body| {
                                    body.rows(64.0, group.forwards.len(), |mut row| {
                                        let i = row.index();
                                        let forward = &group.forwards[i];
                                        if *editing {
                                            row.col(|ui| {
                                                ui::checkbox_centered(
                                                    ui,
                                                    &mut remove[i],
                                                    &format!(
                                                        "Select {}/{} port {}",
                                                        forward.namespace, forward.name, forward.local_port
                                                    ),
                                                    &p,
                                                );
                                            });
                                        }
                                        let kind = if forward.target == Target::Pod {
                                            "Pod"
                                        } else {
                                            "Service"
                                        };
                                        let details = format!(
                                            "{kind} · {} · target port {}",
                                            forward.namespace, forward.remote_port
                                        );
                                        row.col(|ui| {
                                            ui.vertical(|ui| {
                                                ui.spacing_mut().item_spacing.y = space::XXS;
                                                ui.add(
                                                    egui::Label::new(RichText::new(&forward.name).strong()).truncate(),
                                                )
                                                .on_hover_text(&forward.name);
                                                ui.add(
                                                    egui::Label::new(RichText::new(&details).color(p.muted)).truncate(),
                                                )
                                                .on_hover_text(&details);
                                            });
                                        });
                                        row.col(|ui| {
                                            ui.label(forward.local_port.to_string());
                                        });
                                    });
                                });
                        }
                        ui::dialog_footer(ui, |ui| {
                            if *editing {
                                let count = remove.iter().filter(|selected| **selected).count();
                                if ui
                                    .add_enabled_ui(count > 0, |ui| {
                                        ui::primary_button(ui, &format!("Remove selected ({count})"), &p)
                                    })
                                    .inner
                                    .clicked()
                                {
                                    let mut index = 0;
                                    group.forwards.retain(|_| {
                                        let keep = !remove[index];
                                        index += 1;
                                        keep
                                    });
                                    if let Some(saved) = self
                                        .settings
                                        .forward_groups
                                        .get_mut(cluster_id)
                                        .and_then(|groups| groups.iter_mut().find(|saved| saved.name == group.name))
                                    {
                                        saved.forwards = group.forwards.clone();
                                        self.settings.save();
                                    }
                                    *remove = vec![false; group.forwards.len()];
                                    *editing = false;
                                }
                                if ui::tool_button(ui, "Cancel", &p).clicked() {
                                    remove.fill(false);
                                    *editing = false;
                                }
                            } else {
                                if !group.forwards.is_empty() && ui::primary_button(ui, "Edit", &p).clicked() {
                                    *editing = true;
                                }
                                if ui::tool_button(ui, "Close", &p).clicked() {
                                    close = true;
                                }
                            }
                        });
                    }
                    Dialog::SaveForwardGroup {
                        cluster_id,
                        forwards,
                        name,
                    } => {
                        ui::dialog_title(
                            ui,
                            "Save port forwarding group",
                            "Save the selected connections for this cluster.",
                            &p,
                        );
                        ui::text_field(ui, name, "Group name", 260.0);
                        let valid = !name.trim().is_empty()
                            && !self
                                .settings
                                .forward_groups
                                .get(cluster_id)
                                .is_some_and(|groups| groups.iter().any(|g| g.name == name.trim()));
                        if !valid {
                            ui.label(RichText::new("Enter a unique group name.").color(p.muted));
                        }
                        ui::dialog_footer(ui, |ui| {
                            if valid && ui::primary_button(ui, "Save", &p).clicked() {
                                self.settings
                                    .forward_groups
                                    .entry(cluster_id.clone())
                                    .or_default()
                                    .push(crate::settings::ForwardGroup {
                                        name: name.trim().to_owned(),
                                        forwards: forwards.clone(),
                                    });
                                self.settings.save();
                                close = true;
                            }
                            if ui::tool_button(ui, "Cancel", &p).clicked() {
                                close = true;
                            }
                        });
                    }
                    Dialog::ResumeForwardGroup {
                        cluster_id,
                        forwards,
                        ports,
                    } => {
                        ui::dialog_title(
                            ui,
                            "Resume group connections",
                            "Choose a unique local port for each connection. Existing connections are kept.",
                            &p,
                        );
                        let mut valid = true;
                        let parsed: Vec<_> = ports
                            .iter()
                            .map(|port| port.trim().parse::<u16>().ok().filter(|p| *p != 0))
                            .collect();
                        let conflicts: Vec<bool> = forwards
                            .iter()
                            .enumerate()
                            .map(|(i, forward)| {
                                parsed[i].is_none_or(|port| {
                                    parsed
                                        .iter()
                                        .enumerate()
                                        .any(|(j, other)| j != i && *other == Some(port))
                                        || self.forwards.iter().any(|f| f.local_port == port)
                                        || self.pending_forwards.iter().any(|f| f.requested.local_port == port)
                                        || self.settings.port_forwards.get(cluster_id).is_some_and(|saved| {
                                            saved
                                                .iter()
                                                .any(|f| f.local_port == port && !same_forward_target(f, forward))
                                        })
                                })
                            })
                            .collect();
                        valid &= !conflicts.iter().any(|conflict| *conflict);
                        egui_extras::TableBuilder::new(ui)
                            .id_salt("resume_group_connections")
                            .max_scroll_height(320.0)
                            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                            .column(egui_extras::Column::remainder().clip(true))
                            .column(egui_extras::Column::exact(88.0))
                            .header(ui::size::TABLE_HEADER, |mut header| {
                                for title in ["CONNECTION", "LOCAL PORT"] {
                                    header.col(|ui| {
                                        ui.label(RichText::new(title).size(11.0).strong().color(p.muted));
                                    });
                                }
                            })
                            .body(|body| {
                                body.rows(64.0, forwards.len(), |mut row| {
                                    let i = row.index();
                                    let forward = &forwards[i];
                                    let kind = if forward.target == Target::Pod {
                                        "Pod"
                                    } else {
                                        "Service"
                                    };
                                    let details =
                                        format!("{kind} · {} · target port {}", forward.namespace, forward.remote_port);
                                    row.col(|ui| {
                                        ui.vertical(|ui| {
                                            ui.spacing_mut().item_spacing.y = space::XXS;
                                            ui.add(egui::Label::new(RichText::new(&forward.name).strong()).truncate())
                                                .on_hover_text(&forward.name);
                                            ui.add(egui::Label::new(RichText::new(&details).color(p.muted)).truncate())
                                                .on_hover_text(&details);
                                            if conflicts[i] {
                                                ui.label(
                                                    RichText::new("Choose an available local port").color(p.warning),
                                                );
                                            }
                                        });
                                    });
                                    row.col(|ui| {
                                        ui::text_field(ui, &mut ports[i], "Local port", 88.0);
                                    });
                                });
                            });
                        ui::dialog_footer(ui, |ui| {
                            if valid && ui::primary_button(ui, "Resume connections", &p).clicked() {
                                let requested = forwards
                                    .iter()
                                    .zip(&parsed)
                                    .map(|(f, port)| {
                                        let mut f = f.clone();
                                        f.local_port = port.unwrap();
                                        f
                                    })
                                    .collect();
                                actions.push(Action::ApplyForwardGroup(cluster_id.clone(), requested));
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
                        let requested_port = local.trim().parse::<u16>().ok();
                        let current_cluster = match &self.screen {
                            Screen::Cluster(id) => Some(id.as_str()),
                            _ => None,
                        };
                        let conflicts: Vec<usize> = requested_port
                            .map(|port| {
                                self.forwards
                                    .iter()
                                    .enumerate()
                                    .filter(|(_, f)| {
                                        f.local_port == port && Some(f.cluster_id.as_str()) != current_cluster
                                    })
                                    .map(|(i, _)| i)
                                    .collect()
                            })
                            .unwrap_or_default();
                        if !conflicts.is_empty() {
                            ui.label(
                                RichText::new("This local port is forwarded by another connected cluster.")
                                    .color(p.warning),
                            );
                        }
                        ui::dialog_footer(ui, |ui| {
                            if conflicts.is_empty() && ui::primary_button(ui, "Start", &p).clicked() {
                                match local
                                    .trim()
                                    .parse::<u16>()
                                    .or_else(|e| if local.trim().is_empty() { Ok(0) } else { Err(e) })
                                {
                                    Ok(local_port) => {
                                        if let Screen::Cluster(id) = &self.screen
                                            && let Some(conn) = self.clusters.get(id).and_then(|v| v.conn().cloned())
                                        {
                                            let requested = crate::settings::SavedForward {
                                                target: *target,
                                                namespace: namespace.clone(),
                                                name: name.clone(),
                                                remote_port: *port,
                                                local_port,
                                                active: true,
                                            };
                                            if local_port != 0 {
                                                remember_forward(&mut self.settings, id, requested.clone());
                                            }
                                            let (t, ns, n, rp, c) =
                                                (*target, namespace.clone(), name.clone(), *port, ctx.clone());
                                            let task = Task::spawn(ctx, async move {
                                                Forward::start(conn, t, ns, n, rp, local_port, c).await
                                            });
                                            self.pending_forwards.push(PendingForward {
                                                restore: None,
                                                task,
                                                open: *open,
                                                cluster_id: id.clone(),
                                                requested,
                                            });
                                        }
                                        close = true;
                                    }
                                    Err(_) => actions.push(Action::Toast(
                                        "Local port must be a number from 1 to 65535".into(),
                                        true,
                                    )),
                                }
                            }
                            if !conflicts.is_empty() && ui::primary_button(ui, "Force", &p).clicked() {
                                for i in conflicts.iter().rev() {
                                    if *i < self.forwards.len() {
                                        let stopped = self.forwards.remove(*i);
                                        if let Some(saved) = self.settings.port_forwards.get_mut(&stopped.cluster_id)
                                            && let Some(config) =
                                                saved.iter_mut().find(|s| s.local_port == stopped.local_port)
                                        {
                                            config.active = false;
                                        }
                                    }
                                }
                                self.settings.save();
                                if let (Some(local_port), Screen::Cluster(id)) = (requested_port, &self.screen)
                                    && let Some(conn) = self.clusters.get(id).and_then(|v| v.conn().cloned())
                                {
                                    let requested = crate::settings::SavedForward {
                                        target: *target,
                                        namespace: namespace.clone(),
                                        name: name.clone(),
                                        remote_port: *port,
                                        local_port,
                                        active: true,
                                    };
                                    remember_forward(&mut self.settings, id, requested.clone());
                                    let (t, ns, n, rp, c) =
                                        (*target, namespace.clone(), name.clone(), *port, ctx.clone());
                                    let task = Task::spawn(ctx, async move {
                                        Forward::start(conn, t, ns, n, rp, local_port, c).await
                                    });
                                    self.pending_forwards.push(PendingForward {
                                        restore: None,
                                        task,
                                        open: *open,
                                        cluster_id: id.clone(),
                                        requested,
                                    });
                                }
                                close = true;
                            }
                            if ui::tool_button(ui, "Cancel", &p).clicked() {
                                close = true;
                            }
                        });
                    }
                    Dialog::EditKubeconfig { path, text, error } => {
                        ui::dialog_title(
                            ui,
                            "Edit kubeconfig",
                            &format!(
                                "{}. Saving keeps the old file in Kaleido's backups folder.",
                                path.display()
                            ),
                            &p,
                        );
                        crate::ui::scroll_within(
                            ui,
                            space::XL,
                            egui::ScrollArea::vertical().max_height(380.0),
                            |area, ui| {
                                area.show(ui, |ui| {
                                    ui.add(
                                        egui::TextEdit::multiline(text)
                                            .code_editor()
                                            .desired_rows(22)
                                            .desired_width(f32::INFINITY),
                                    );
                                })
                            },
                        );
                        if let Some(err) = error {
                            ui.colored_label(p.error, err.as_str());
                        }
                        ui::dialog_footer(ui, |ui| {
                            if ui::primary_button(ui, "Save", &p).clicked() {
                                match catalog::save_edited(path, text) {
                                    Ok(()) => {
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
                    Dialog::About => close |= ui::about::show(ui, &p, &mut self.update, actions),
                    Dialog::Changelog => close |= ui::changelog::show(ui, &p),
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
            if matches!(self.dialog, Some(Dialog::McpConfirm { .. })) {
                self.finish_mcp_confirmation(mcp_approved, ctx);
            }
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
        egui::Area::new(egui::Id::unique("toasts"))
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
        let (palette, escape, back, fwd, zoom, chat) = ctx.input_mut(|i| {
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
                i.consume_key(cmd, egui::Key::J),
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
        if chat
            && matches!(&self.screen, Screen::Cluster(id)
                if self.clusters.get(id).and_then(|view| view.conn()).is_some())
        {
            actions.push(Action::OpenChat);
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
/// `helm-releases`, `istio-dashboard`, `istio-upgrade`, `load-test`. `--select` opens that object's details on the page's kind.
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
                "istio-dashboard" => Page::IstioDashboard,
                "istio-upgrade" => Page::IstioUpgrade,
                "load-test" => Page::LoadTest,
                "security-advisor" | "advisor" => Page::SecurityAdvisor,
                "security-cis" | "cis-benchmarks" => Page::SecurityCis,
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

impl Drop for App {
    fn drop(&mut self) {
        for task in &self.mcp_write_tasks {
            task.abort();
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, root: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.show(root);
    }

    // Runs even while the window is hidden, when `ui` does not: the only place that can read the
    // tray and show the window again.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        #[cfg(target_os = "macos")]
        if crate::reopen::take_restore() && ctx.input(|i| i.viewport().minimized == Some(true)) {
            // eframe caches Minimized(true) on macOS even after the Dock restores the window.
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.request_repaint();
        }
        self.window_events(ctx);
        self.pump_mcp(ctx);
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
    fn finish_mcp_confirmation(&mut self, approved: bool, ctx: &egui::Context) {
        let Some(pending) = self.mcp_pending.take() else {
            return;
        };
        let message = &pending.message;
        let namespace = message.arguments["namespace"].as_str().unwrap_or_default();
        let still_allowed = crate::mcp::policy::Policy::load()
            .is_ok_and(|p| p.permits_write(&message.tool, &message.cluster, namespace));
        let conn = self
            .clusters
            .get(&message.cluster)
            .and_then(|view| view.conn().cloned());
        if !approved || !still_allowed || pending.reply.is_closed() || conn.is_none() {
            if pending
                .reply
                .send(serde_json::json!({"error":"action denied, cluster disconnected, or permission changed"}))
                .is_err()
            {
                tracing::debug!("MCP confirmation caller disconnected");
            }
            return;
        }
        let conn = conn.expect("connection checked above");
        if message.tool == "kaleido_port_forward" {
            if let Err(error) = crate::mcp::bridge::validate_mutation(&message.tool, &message.arguments, &conn) {
                let _ = pending.reply.send(serde_json::json!({"error":error.to_string()}));
                return;
            }
            let namespace = namespace.to_owned();
            let name = message.arguments["name"].as_str().unwrap_or_default().to_owned();
            let remote_port = message.arguments["remote_port"].as_u64().unwrap_or_default() as u16;
            let local_port = message.arguments["local_port"].as_u64().unwrap_or_default() as u16;
            let ctx = ctx.clone();
            let task = Task::spawn(&ctx.clone(), async move {
                Forward::start(conn, Target::Pod, namespace, name, remote_port, local_port, ctx).await
            });
            self.mcp_forwards.push((task, pending));
            return;
        }
        self.mcp_write_tasks.retain(|task| !task.is_finished());
        self.mcp_write_tasks.push(tokio::spawn(async move {
            let message = pending.message;
            let namespace = message.arguments["namespace"].as_str().unwrap_or_default().to_owned();
            let name = message.arguments["name"].as_str().unwrap_or_default().to_owned();
            let kind = message.arguments["kind"].as_str().unwrap_or_default().to_owned();
            let outcome = async {
                anyhow::ensure!(!pending.reply.is_closed(), "caller disconnected");
                anyhow::ensure!(
                    crate::mcp::policy::Policy::load()?.permits_write(&message.tool, &message.cluster, &namespace),
                    "write permission changed"
                );
                crate::mcp::bridge::validate_mutation(&message.tool, &message.arguments, &conn)?;
                let mut output = serde_json::Value::Null;
                match message.tool.as_str() {
                    "kaleido_exec_pod" => {
                        let command = match message.arguments["script"].as_str() {
                            Some(script) => vec!["sh".to_owned(), "-c".to_owned(), script.to_owned()],
                            None => serde_json::from_value(message.arguments["command"].clone())?,
                        };
                        output = crate::k8s::ops::mcp_exec(
                            conn,
                            namespace,
                            name,
                            message.arguments["container"].as_str().map(str::to_owned),
                            command,
                        )
                        .await?;
                    }
                    "kaleido_scale_resource" => {
                        let replicas = message.arguments["replicas"]
                            .as_u64()
                            .and_then(|n| u32::try_from(n).ok())
                            .ok_or_else(|| anyhow::anyhow!("invalid replica count"))?;
                        crate::k8s::ops::scale(conn, kind, namespace, name, i64::from(replicas)).await?;
                    }
                    "kaleido_delete_resource" => crate::k8s::ops::delete(conn, kind, namespace, name).await?,
                    "kaleido_patch_resource" => {
                        crate::k8s::ops::patch(conn, kind, namespace, name, message.arguments["payload"].clone())
                            .await?
                    }
                    "kaleido_apply_resource" => {
                        crate::k8s::ops::apply(conn, kind, namespace, name, message.arguments["payload"].clone())
                            .await?
                    }
                    "kaleido_restart_resource" => crate::k8s::ops::restart(conn, kind, namespace, name).await?,
                    "kaleido_cordon_node" => crate::k8s::ops::set_unschedulable(conn, name, true).await?,
                    "kaleido_uncordon_node" => crate::k8s::ops::set_unschedulable(conn, name, false).await?,
                    "kaleido_drain_node" => {
                        crate::k8s::ops::drain(conn, name).await?;
                    }
                    _ => anyhow::bail!("unsupported operation"),
                }
                Ok::<_, anyhow::Error>(output)
            }
            .await;
            let response = match outcome {
                Ok(output) => {
                    serde_json::json!({"result":{"token":message.arguments["token"],"applied":true,"output":output}})
                }
                Err(err) => serde_json::json!({"error":format!("{err:#}")}),
            };
            if pending.reply.send(response).is_err() {
                tracing::debug!("MCP write caller disconnected");
            }
        }));
    }

    /// One bounded line of an error chain: API servers that answer with an HTML page must not
    /// push a whole document into a hint line.
    fn short_error(err: &anyhow::Error) -> String {
        let text = format!("{err:#}")
            .split("<!DOCTYPE")
            .next()
            .unwrap_or_default()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        text.chars().take(160).collect()
    }

    fn pump_mcp(&mut self, ctx: &egui::Context) {
        self.mcp_namespace_tasks.retain_mut(|(id, task)| {
            if let Some(result) = task.take() {
                let state = match result {
                    Ok(names) => McpNamespaces::Ready(names),
                    Err(err) => {
                        let error = match err.downcast_ref::<kube::Error>() {
                            Some(kube::Error::Api(response)) => {
                                let detail = if response.message.contains('<') {
                                    // Some API servers answer a forbidden request with an HTML
                                    // page; the status code is the only usable part of it.
                                    "the API server returned an error page".to_owned()
                                } else if response.message.is_empty() {
                                    response.reason.clone()
                                } else {
                                    response.message.chars().take(160).collect()
                                };
                                format!("HTTP {}: {detail}", response.code)
                            }
                            _ => Self::short_error(&err),
                        };
                        McpNamespaces::Failed(error)
                    }
                };
                self.mcp_namespaces.insert(id.clone(), state);
                false
            } else {
                true
            }
        });
        if !self.mcp_active_forwards.is_empty() || !self.mcp_forwards.is_empty() {
            ctx.request_repaint_after(std::time::Duration::from_secs(1));
        }
        // Cache the policy for 2s so an active port forward doesn't read the disk on every UI frame.
        let policy = if self.mcp_active_forwards.is_empty() {
            self.mcp_forward_policy_cache = None;
            None
        } else {
            let stale = self
                .mcp_forward_policy_cache
                .as_ref()
                .is_none_or(|(at, _)| at.elapsed() >= Duration::from_secs(2));
            if stale {
                let loaded = crate::mcp::policy::Policy::load().map_err(|e| e.to_string());
                self.mcp_forward_policy_cache = Some((std::time::Instant::now(), loaded));
            }
            self.mcp_forward_policy_cache.as_ref().map(|(_, p)| p)
        };
        for (cluster, port, namespace) in &self.mcp_active_forwards {
            let allowed = self.clusters.get(cluster).and_then(|view| view.conn()).is_some()
                && policy.is_some_and(|result| {
                    result
                        .as_ref()
                        .is_ok_and(|p| p.permits_write("kaleido_port_forward", cluster, namespace))
                });
            if !allowed {
                self.forwards
                    .retain(|forward| &forward.cluster_id != cluster || forward.local_port != *port);
            }
        }
        self.mcp_active_forwards.retain(|(cluster, port, _)| {
            self.forwards
                .iter()
                .any(|forward| &forward.cluster_id == cluster && forward.local_port == *port)
        });
        let mut completed = Vec::new();
        let mut index = 0;
        while index < self.mcp_forwards.len() {
            if let Some(result) = self.mcp_forwards[index].0.take() {
                let (_, pending) = self.mcp_forwards.remove(index);
                completed.push((result, pending));
            } else {
                index += 1;
            }
        }
        for (result, pending) in completed {
            let message = &pending.message;
            let namespace = message.arguments["namespace"].as_str().unwrap_or_default();
            let allowed = !pending.reply.is_closed()
                && self
                    .clusters
                    .get(&message.cluster)
                    .and_then(|view| view.conn())
                    .is_some()
                && crate::mcp::policy::Policy::load()
                    .is_ok_and(|p| p.permits_write(&message.tool, &message.cluster, namespace));
            match result {
                Ok(forward) if allowed => {
                    let port = forward.local_port;
                    let response = serde_json::json!({"result":{"token":message.arguments["token"],"applied":true,"output":{"local_address":format!("127.0.0.1:{port}")}}});
                    let cluster = forward.cluster_id.clone();
                    let namespace = forward.namespace.clone();
                    if pending.reply.send(response).is_ok() {
                        self.mcp_active_forwards.push((cluster, port, namespace));
                        self.forwards.push(forward);
                    }
                }
                Ok(_) => {
                    let _ = pending
                        .reply
                        .send(serde_json::json!({"error":"permission changed or cluster disconnected"}));
                }
                Err(error) => {
                    let _ = pending.reply.send(serde_json::json!({"error":format!("{error:#}")}));
                }
            }
        }
        if self
            .mcp_pending
            .as_ref()
            .is_some_and(|pending| pending.reply.is_closed())
        {
            self.mcp_pending = None;
            if matches!(self.dialog, Some(Dialog::McpConfirm { .. })) {
                self.dialog = None;
            }
        }
        while let Some(pending) = self.mcp_bridge.as_ref().and_then(|bridge| bridge.next()) {
            if pending.reply.is_closed() {
                continue;
            }
            if crate::mcp::bridge::is_mutation(&pending.message.tool) {
                let message = &pending.message;
                let namespace = message.arguments["namespace"].as_str().unwrap_or_default();
                let name = message.arguments["name"].as_str().unwrap_or_default();
                let kind = message.arguments["kind"].as_str().unwrap_or_default();
                let token = message.arguments["token"].as_str().unwrap_or_default();
                let permitted = crate::mcp::policy::Policy::load()
                    .is_ok_and(|p| p.permits_write(&message.tool, &message.cluster, namespace));
                let valid = self
                    .clusters
                    .get(&message.cluster)
                    .and_then(|view| view.conn())
                    .is_some_and(|conn| {
                        crate::mcp::bridge::validate_mutation(&message.tool, &message.arguments, conn).is_ok()
                    });
                if !permitted || !valid || self.dialog.is_some() || self.mcp_pending.is_some() || token.len() != 43 {
                    let _ = pending
                        .reply
                        .send(serde_json::json!({"error":"confirmation unavailable or access denied"}));
                    continue;
                }
                let detail = match message.tool.as_str() {
                    "kaleido_scale_resource" => format!("Scale to {} replicas", message.arguments["replicas"]),
                    "kaleido_delete_resource" => "Delete resource".into(),
                    "kaleido_exec_pod" => match message.arguments["script"].as_str() {
                        Some(_) => format!(
                            "Run script with sh -c in container {:?}",
                            message.arguments["container"]
                        ),
                        None => format!("Execute command in container {:?}", message.arguments["container"]),
                    },
                    "kaleido_port_forward" => format!(
                        "Forward localhost port {} to pod port {}. Pause it in Port Forwarding.",
                        message.arguments["local_port"], message.arguments["remote_port"]
                    ),
                    "kaleido_patch_resource" => "Apply JSON merge patch".into(),
                    "kaleido_apply_resource" => "Server-side apply".into(),
                    "kaleido_restart_resource" => "Restart rollout".into(),
                    "kaleido_cordon_node" => "Cordon node".into(),
                    "kaleido_uncordon_node" => "Uncordon node".into(),
                    "kaleido_drain_node" => {
                        "Drain node: cordon and evict pods. An interruption can leave it cordoned or partially drained."
                            .into()
                    }
                    _ => unreachable!(),
                };
                let description = format!(
                    "{detail}\nCluster: {:?}\nKind: {kind}\nNamespace: {namespace}\nName: {name}",
                    message.cluster
                );
                let details_key = if message.tool == "kaleido_exec_pod" {
                    if message.arguments["script"].is_string() {
                        "script"
                    } else {
                        "command"
                    }
                } else {
                    "payload"
                };
                let details = message
                    .arguments
                    .get(details_key)
                    .and_then(|v| serde_json::to_string_pretty(v).ok());
                self.dialog = Some(Dialog::McpConfirm { description, details });
                self.mcp_pending = Some(pending);
                self.show_window(ctx);
                continue;
            }
            let message = pending.message;
            let response = (|| -> anyhow::Result<serde_json::Value> {
                let policy = crate::mcp::policy::Policy::load()?;
                let namespace = if message.tool == "kaleido_open_in_app" {
                    message.arguments["namespace"].as_str()
                } else {
                    None
                };
                anyhow::ensure!(
                    policy.permits(&message.tool, &message.cluster, namespace),
                    "access denied by MCP policy"
                );
                let view = self
                    .clusters
                    .get_mut(&message.cluster)
                    .ok_or_else(|| anyhow::anyhow!("open the cluster in Kaleido first"))?;
                match message.tool.as_str() {
                    "kaleido_traffic_status" => Ok(view.network.mcp_status()),
                    "kaleido_query_traffic" | "kaleido_get_traffic_exchange" | "kaleido_service_map" => {
                        let ConnState::Ready(conn) = &view.state else {
                            anyhow::bail!("cluster is not connected");
                        };
                        view.network
                            .mcp_traffic(conn, &message.tool, &message.arguments, policy.reveal_secrets)
                    }
                    "kaleido_open_in_app" => {
                        let kind = message.arguments["kind"]
                            .as_str()
                            .ok_or_else(|| anyhow::anyhow!("kind is required"))?;
                        let name = message.arguments["name"]
                            .as_str()
                            .ok_or_else(|| anyhow::anyhow!("name is required"))?;
                        let namespace = message.arguments["namespace"].as_str().unwrap_or_default();
                        let conn = view.conn().ok_or_else(|| anyhow::anyhow!("cluster is not connected"))?;
                        let kind = &conn.resolve_kind(kind)?;
                        let resource = conn
                            .resource(kind)
                            .ok_or_else(|| anyhow::anyhow!("unknown resource kind"))?;
                        anyhow::ensure!(!name.is_empty(), "name is required");
                        if resource.namespaced {
                            anyhow::ensure!(crate::mcp::bridge::valid_name(namespace, 63), "namespace is required");
                        } else {
                            anyhow::ensure!(
                                namespace.is_empty() && !policy.namespaces.contains_key(&message.cluster),
                                "cluster-scoped resources require unrestricted access"
                            );
                        }
                        view.set_page(Page::Kind(kind.to_owned()));
                        view.details = Some(ObjRef::new(kind, namespace, name));
                        self.screen = Screen::Cluster(message.cluster);
                        self.show_window(ctx);
                        Ok(serde_json::json!({"opened":true}))
                    }
                    _ => anyhow::bail!("unsupported bridge operation"),
                }
            })();
            let body = match response {
                Ok(value) => serde_json::json!({"result":value}),
                Err(err) => serde_json::json!({"error":format!("{err:#}")}),
            };
            if pending.reply.send(body).is_err() {
                tracing::debug!("MCP bridge caller disconnected");
            }
        }
    }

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
        self.poll_background(&ctx);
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
        // The window's name follows the cluster on screen, in the bar and in the window system's
        // own title (Mission Control, the window menu, the taskbar).
        let title = self.title_name();
        if self.window_title != title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.window_title = title.clone();
        }
        let title_cluster = match &self.screen {
            Screen::Cluster(id) if self.catalog.clusters.iter().any(|c| &c.id == id) => {
                Some(ui::titlebar::TitleCluster {
                    id,
                    textures: &self.icon_textures,
                    icons: &self.settings.cluster_icons,
                })
            }
            _ => None,
        };
        ui::titlebar::show(
            root,
            &title,
            title_cluster,
            can_back,
            can_forward,
            &self.update,
            &self.palette,
            &mut actions,
        );
        ui::titlebar::resize_edges(&ctx);

        ui::catalog::hotbar(root, self, &mut actions);

        if !matches!(self.screen, Screen::Cluster(_))
            && let Some(id) = option_env!("KALEIDO_BUILD_ID")
        {
            egui::Panel::bottom("build-id")
                .exact_size(ui::size::STATUS_BAR)
                .frame(
                    egui::Frame::new()
                        .fill(self.palette.sidebar)
                        .inner_margin(ui::margin_xy(space::L, 0.0)),
                )
                .show(root, |ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            RichText::new(format!("Build {id}"))
                                .color(self.palette.muted)
                                .size(ui::text::XS),
                        );
                    });
                });
        }

        match &self.screen {
            Screen::Catalog => ui::catalog::show(root, self, &mut actions),
            Screen::Preferences => ui::prefs::show(root, self, &mut actions),
            Screen::Cluster(id) => {
                let id = id.clone();
                let (settings, palette, forwards) = (&mut self.settings, self.palette, &self.forwards);
                let textures = &self.icon_textures;
                match self.clusters.get_mut(&id) {
                    Some(view) => ui::cluster::show(root, view, settings, textures, &palette, forwards, &mut actions),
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
        for text in ui::take_copied(&ctx) {
            self.toast(text, false);
        }
        self.toasts(&ctx);
        ui::titlebar::finish(&ctx, &self.palette);

        // Persist namespace choices and favorites, which Lens remembers per cluster.
        let mut changed = false;
        for (id, view) in &self.clusters {
            let namespaces_match = self.settings.namespaces.get(id).is_some_and(|saved| {
                saved
                    .iter()
                    .map(String::as_str)
                    .eq(view.namespaces.iter().map(String::as_str))
            });
            if !namespaces_match {
                let current: Vec<String> = view.namespaces.iter().cloned().collect();
                self.settings.namespaces.insert(id.clone(), current);
                changed = true;
            }
            let saved_fav = self.settings.favorite_namespaces.get(id);
            let fav_match = match saved_fav {
                None => view.favorite_namespaces.is_empty(),
                Some(saved) => saved
                    .iter()
                    .map(String::as_str)
                    .eq(view.favorite_namespaces.iter().map(String::as_str)),
            };
            if !fav_match {
                if view.favorite_namespaces.is_empty() {
                    self.settings.favorite_namespaces.remove(id);
                } else {
                    let favorites: Vec<String> = view.favorite_namespaces.iter().cloned().collect();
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

#[cfg(test)]
mod operation_error_tests {
    use super::*;

    fn api_error(code: u16, message: &str) -> anyhow::Error {
        kube::Error::Api(Box::new(kube::core::Status {
            code,
            message: message.into(),
            reason: if code == 403 { "Forbidden" } else { "Invalid" }.into(),
            ..Default::default()
        }))
        .into()
    }

    #[test]
    fn forbidden_operation_retains_context_and_server_message_without_debug_status() {
        let error = api_error(403, "deployments.apps \"frontend\" is forbidden: cannot patch resource")
            .context("The cluster rejected this change")
            .context("dry run");
        let toast = format!("Update Deployment web/frontend failed: {}", operation_error(&error));
        assert_eq!(
            toast,
            "Update Deployment web/frontend failed: dry run: The cluster rejected this change: Permission denied by the cluster: deployments.apps \"frontend\" is forbidden: cannot patch resource"
        );
    }

    #[test]
    fn forbidden_without_message_still_explains_denial() {
        assert_eq!(operation_error(&api_error(403, "")), "Permission denied by the cluster");
    }

    #[test]
    fn other_errors_keep_their_original_chain() {
        let error = api_error(422, "replicas must be nonnegative").context("validating change");
        assert_eq!(operation_error(&error), format!("{error:#}"));
        let error = anyhow::anyhow!("connection timed out").context("sending request");
        assert_eq!(operation_error(&error), "sending request: connection timed out");
    }

    #[tokio::test]
    async fn bulk_failures_keep_object_labels_and_readable_permission_errors() {
        let objects = vec![ObjRef::new("Deployment.apps", "web", "frontend")];
        let error = each_object(objects, |_| async { Err(api_error(403, "cannot delete deployments")) })
            .await
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "1 of 1 not done. Deployment web/frontend: Permission denied by the cluster: cannot delete deployments"
        );
    }
}

#[cfg(test)]
mod mcp_tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn bridge_rechecks_policy_before_confirmed_writes() {
        if std::env::var_os("KALEIDO_MCP_TEST_CHILD").is_none() {
            let directory = std::env::temp_dir().join(format!(
                "kaleido-bridge-test-{}-{}",
                std::process::id(),
                rand::random::<u64>()
            ));
            std::fs::create_dir_all(&directory).unwrap();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "app::mcp_tests::bridge_rechecks_policy_before_confirmed_writes",
                    "--nocapture",
                ])
                .env("KALEIDO_MCP_TEST_CHILD", "1")
                .env("XDG_CONFIG_HOME", &directory)
                .output()
                .unwrap();
            std::fs::remove_dir_all(directory).unwrap();
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
            return;
        }
        let ctx = egui::Context::default();
        let mut app = App::demo(&ctx).unwrap();
        app.mcp_bridge = Some(crate::mcp::bridge::Bridge::start(ctx.clone()).unwrap());
        let mut policy = crate::mcp::policy::Policy::default();
        policy.allowed_clusters.insert(crate::demo::CLUSTER_ID.into());
        policy.mode = crate::mcp::policy::Mode::Full;
        policy.save().unwrap();
        let message = crate::mcp::bridge::Message {
            tool: "kaleido_delete_resource".into(),
            cluster: crate::demo::CLUSTER_ID.into(),
            arguments: serde_json::json!({"namespace":"default","name":"example","kind":"Pod","token":"a".repeat(43)}),
        };
        let call = tokio::task::spawn_blocking(move || crate::mcp::bridge::call(&message));
        for _ in 0..100 {
            app.pump_mcp(&ctx);
            if app.mcp_pending.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(app.mcp_pending.is_some(), "confirmation was not requested");
        policy.mode = crate::mcp::policy::Mode::ReadOnly;
        policy.save().unwrap();
        app.finish_mcp_confirmation(true, &egui::Context::default());
        let response = call.await.unwrap().unwrap();
        assert!(response["error"].is_string());
        assert!(app.mcp_write_tasks.is_empty());

        app.dialog = None;
        policy
            .namespaces
            .insert(crate::demo::CLUSTER_ID.into(), ["web".into()].into());
        policy.save().unwrap();
        let open = crate::mcp::bridge::Message {
            tool: "kaleido_open_in_app".into(),
            cluster: crate::demo::CLUSTER_ID.into(),
            arguments: serde_json::json!({"namespace":"web","name":"frontend","kind":"Deployment.apps"}),
        };
        let call = tokio::task::spawn_blocking(move || crate::mcp::bridge::call(&open));
        for _ in 0..100 {
            app.pump_mcp(&ctx);
            if call.is_finished() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(call.await.unwrap().unwrap()["result"]["opened"], true);
        let open = crate::mcp::bridge::Message {
            tool: "kaleido_open_in_app".into(),
            cluster: crate::demo::CLUSTER_ID.into(),
            arguments: serde_json::json!({"namespace":"web","name":"node-1","kind":"Node"}),
        };
        let call = tokio::task::spawn_blocking(move || crate::mcp::bridge::call(&open));
        for _ in 0..100 {
            app.pump_mcp(&ctx);
            if call.is_finished() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(call.await.unwrap().unwrap()["error"].is_string());

        // A confirmed scale goes to a local mock Kubernetes API, never a real cluster.
        policy.mode = crate::mcp::policy::Mode::ReadWrite;
        policy.save().unwrap();
        app.dialog = None;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let view = app.clusters.get_mut(crate::demo::CLUSTER_ID).unwrap();
        let ConnState::Ready(conn) = &mut view.state else {
            panic!("demo cluster disconnected")
        };
        let conn = Arc::get_mut(conn).expect("demo connection shared unexpectedly");
        conn.client = kube::Client::try_from(kube::Config::new(format!("http://{address}").parse().unwrap())).unwrap();
        let message = crate::mcp::bridge::Message {
            tool: "kaleido_scale_resource".into(),
            cluster: crate::demo::CLUSTER_ID.into(),
            arguments: serde_json::json!({"namespace":"web","name":"frontend","kind":"Deployment.apps","replicas":3,"token":"b".repeat(43)}),
        };
        let call = tokio::task::spawn_blocking(move || crate::mcp::bridge::call(&message));
        for _ in 0..100 {
            app.pump_mcp(&ctx);
            if app.mcp_pending.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(app.mcp_pending.is_some());
        assert!(
            tokio::time::timeout(Duration::from_millis(50), listener.accept())
                .await
                .is_err(),
            "write was sent before approval"
        );
        let api = tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut bytes = Vec::new();
            let mut buffer = [0u8; 4096];
            loop {
                let n = stream.read(&mut buffer).await.unwrap();
                assert_ne!(n, 0);
                bytes.extend_from_slice(&buffer[..n]);
                if let Some(at) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&bytes[..at]);
                    let length = headers
                        .lines()
                        .find_map(|line| {
                            line.split_once(':').and_then(|(key, val)| {
                                key.eq_ignore_ascii_case("content-length")
                                    .then(|| val.trim().parse::<usize>().ok())
                                    .flatten()
                            })
                        })
                        .unwrap_or(0);
                    if bytes.len() >= at + 4 + length {
                        break;
                    }
                }
            }
            let body =
                r#"{"apiVersion":"apps/v1","kind":"Deployment","metadata":{"name":"frontend","namespace":"web"}}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(response.as_bytes()).await.unwrap();
            String::from_utf8(bytes).unwrap()
        });
        app.finish_mcp_confirmation(true, &egui::Context::default());
        let response = tokio::time::timeout(Duration::from_secs(5), call)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(response["result"]["applied"], true);
        let request = api.await.unwrap();
        assert!(
            request.starts_with("PATCH /apis/apps/v1/namespaces/web/deployments/frontend"),
            "{request}"
        );
        assert!(request.contains("\"replicas\":3"), "{request}");

        // A localhost forward is kept by the app and closed when its MCP permission is revoked.
        policy.mode = crate::mcp::policy::Mode::Full;
        policy.save().unwrap();
        let (reply, mut response) = tokio::sync::oneshot::channel();
        app.mcp_pending = Some(crate::mcp::bridge::Pending {
            message: crate::mcp::bridge::Message {
                tool: "kaleido_port_forward".into(),
                cluster: crate::demo::CLUSTER_ID.into(),
                arguments: serde_json::json!({"namespace":"web","name":"frontend","kind":"Pod","remote_port":8080,"local_port":0,"token":"c".repeat(43)}),
            },
            reply,
        });
        app.finish_mcp_confirmation(true, &ctx);
        for _ in 0..100 {
            app.pump_mcp(&ctx);
            if !app.forwards.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let value = response.try_recv().expect("forward response");
        assert_eq!(value["result"]["applied"], true);
        assert_eq!(app.forwards.len(), 1);
        let port = app.forwards[0].local_port;
        assert!(tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_ok());
        policy.mode = crate::mcp::policy::Mode::ReadOnly;
        policy.save().unwrap();
        app.pump_mcp(&ctx);
        assert!(app.forwards.is_empty());
        tokio::task::yield_now().await;
        assert!(tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_err());
    }

    #[tokio::test]
    async fn refusing_confirmation_never_dispatches_the_write() {
        let mut app = App::demo(&egui::Context::default()).unwrap();
        let (reply, response) = tokio::sync::oneshot::channel();
        app.mcp_pending = Some(crate::mcp::bridge::Pending {
            message: crate::mcp::bridge::Message {
                tool: "kaleido_delete_resource".into(),
                cluster: crate::demo::CLUSTER_ID.into(),
                arguments: serde_json::json!({"namespace":"default", "name":"example", "kind":"Pod", "token":"test"}),
            },
            reply,
        });
        app.finish_mcp_confirmation(false, &egui::Context::default());
        assert!(response.await.unwrap()["error"].is_string());
        assert!(app.mcp_write_tasks.is_empty());
    }
}

#[cfg(test)]
mod title_tests {
    use super::*;

    /// An app with two clusters in its catalog and no cluster open.
    fn app_with_two_clusters() -> App {
        let ctx = egui::Context::default();
        let mut app = App::demo(&ctx).unwrap();
        let other = ClusterEntry {
            id: "kubeconfig#gke-tagthai-prd".into(),
            kubeconfig: PathBuf::from("/tmp/kubeconfig"),
            context: "gke-tagthai-prd".into(),
            server: "https://127.0.0.1:26443".into(),
            namespace: None,
        };
        app.catalog.clusters.push(other);
        app.screen = Screen::Catalog;
        app
    }

    #[tokio::test]
    async fn the_window_is_named_after_the_cluster_on_screen() {
        let mut app = app_with_two_clusters();
        app.screen = Screen::Cluster(crate::demo::CLUSTER_ID.into());
        assert_eq!(app.title_name(), "demo-cluster");

        app.screen = Screen::Cluster("kubeconfig#gke-tagthai-prd".into());
        assert_eq!(app.title_name(), "gke-tagthai-prd");
    }

    #[tokio::test]
    async fn a_cluster_named_by_the_user_shows_that_name() {
        let mut app = app_with_two_clusters();
        app.settings
            .cluster_names
            .insert("kubeconfig#gke-tagthai-prd".into(), "Tagthai PRD".into());
        app.screen = Screen::Cluster("kubeconfig#gke-tagthai-prd".into());
        assert_eq!(app.title_name(), "Tagthai PRD");
    }

    #[tokio::test]
    async fn the_app_names_itself_when_no_cluster_is_open() {
        let mut app = app_with_two_clusters();
        assert_eq!(app.title_name(), APP_NAME);
        app.screen = Screen::Preferences;
        assert_eq!(app.title_name(), APP_NAME);
        // A cluster that has left the catalog still names the window with the app.
        app.screen = Screen::Cluster("gone#nowhere".into());
        assert_eq!(app.title_name(), APP_NAME);
    }
}

#[cfg(test)]
mod forward_group_merge_tests {
    use super::*;

    fn forward(name: &str, port: u16) -> crate::settings::SavedForward {
        crate::settings::SavedForward {
            target: Target::Service,
            namespace: "shop".into(),
            name: name.into(),
            remote_port: 80,
            local_port: port,
            active: true,
        }
    }

    #[test]
    fn merge_preserves_existing_ports_and_reports_all_duplicates() {
        let mut existing = vec![forward("api", 8000), forward("api", 8001)];
        let incoming = vec![forward("api", 9000), forward("web", 8002), forward("web", 9002)];
        assert_eq!(merge_group_forwards(&mut existing, &incoming), (1, 3));
        assert_eq!(existing, vec![forward("api", 8000), forward("web", 8002)]);
    }
}
