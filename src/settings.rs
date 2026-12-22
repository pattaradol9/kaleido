//! User preferences persisted as JSON under the platform config directory.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Extra kubeconfig files added from the catalog, on top of `~/.kube/config` and `$KUBECONFIG`.
    pub kubeconfigs: Vec<PathBuf>,
    /// Cluster ids pinned to the hotbar, in display order.
    pub hotbar: Vec<String>,
    /// Last namespace selection per cluster id; empty means all namespaces.
    pub namespaces: BTreeMap<String, Vec<String>>,
    /// Namespaces starred in the namespace menu per cluster id, listed first there.
    pub favorite_namespaces: BTreeMap<String, Vec<String>>,
    /// Display names overriding the context name per cluster id.
    pub cluster_names: BTreeMap<String, String>,
    /// Avatar colour or uploaded picture per cluster id.
    pub cluster_icons: BTreeMap<String, ClusterIcon>,
    /// Port forwards to restore when their cluster reconnects.
    pub port_forwards: BTreeMap<String, Vec<SavedForward>>,
    /// Named snapshots of port forwards, scoped to a cluster.
    pub forward_groups: BTreeMap<String, Vec<ForwardGroup>>,
    /// How the catalog lists clusters.
    pub catalog_layout: CatalogLayout,
    /// Colour theme id from [`crate::theme::THEMES`].
    pub theme: String,
    /// App icon style id from [`crate::app_icon::APP_ICONS`].
    pub app_icon: String,
    /// Size in points of the interface's body text. The whole interface scales with it.
    pub font_size: f32,
    /// Fonts for chat messages, VS Code style (see [`crate::theme::font_list`]); absent, the
    /// interface's Open Sans.
    pub ai_chat_font_family: Option<String>,
    /// Loads a CJK fallback font (15-20 MB held for the whole run) for Chinese, Japanese and
    /// Korean glyphs in cluster data; off, those render as the system tofu boxes.
    pub cjk_fallback: bool,
    /// Distinguishes a saved Hack terminal font from the value older builds wrote by default.
    #[serde(default)]
    pub font_defaults_updated: bool,
    /// Zoom of the whole interface on top of `font_size`; `None` follows the monitor, which makes
    /// it larger where the system leaves a high-resolution monitor at 100% (see [`crate::display`]).
    pub display_scale: Option<f32>,
    /// The first window has been sized to the monitor (see [`crate::display::first_window`]); set
    /// once so a launch that never got to save its window is not taken for a first run again.
    pub window_fitted: bool,
    pub log_tail_lines: i64,
    pub log_timestamps: bool,
    /// Installs a new release as soon as it is found, where that needs no password. Off, Kaleido
    /// only says that one is out.
    pub auto_update: bool,
    pub terminal_font_size: f32,
    pub terminal_font_family: String,
    pub log_font_size: f32,
    /// Shell for local terminals; empty means `$SHELL`, or PowerShell on Windows.
    pub shell: String,
    /// Path to the helm binary; empty means the one Kaleido finds: its own installs, then `PATH`.
    pub helm_path: String,
    /// Path to the istioctl binary; empty means `istioctl` from `PATH`. Upgrades need the istioctl
    /// of the version being installed, so this is the one to change before an upgrade.
    pub istioctl_path: String,
    /// Path to the k6 binary that load tests run; empty means the one Kaleido finds itself, from
    /// the releases it installed in Preferences and the usual places on this computer.
    pub k6_path: String,
    /// Image the traffic agent is installed from; empty means the one this version of Kaleido ships with.
    pub observe_image: String,
    /// `None` identifies settings written before connections were introduced.
    pub ai_connections: Option<Vec<crate::ai::Connection>>,
    pub ai_default_connection: Option<u64>,
    // Legacy settings kept for migration.
    pub ai_provider: crate::ai::Provider,
    pub ai_endpoint: String,
    /// Model name understood by the configured compatible endpoint.
    pub ai_model: String,
    /// Optional model override for the AI chat agent; `None` means "use `ai_model`".
    pub ai_chat_model: Option<String>,
    /// Whether Secret resource data is sent to the AI provider unredacted.
    pub ai_reveal_secrets: bool,
    /// The permission mode the AI chat composer starts in; the composer switches it live.
    #[serde(default)]
    pub chat_mode: ChatMode,
    /// Whether assistant responses stream into the chat as they are generated.
    #[serde(default = "enabled_by_default")]
    pub ai_streaming: bool,
    /// Token budget of the chat's context window, counted against for auto-compaction: when the
    /// transcript would overflow it, it is summarized instead of sent in full.
    #[serde(default = "default_context_window")]
    pub ai_context_window: u32,
    /// Tools the user permanently allowed from a chat approval card; they run without asking
    /// again. Only removed from the AI preferences page.
    #[serde(default)]
    pub ai_allow_always: Vec<String>,
    pub ai_models: Vec<String>,
    pub ai_models_for: Option<(crate::ai::Provider, String)>,
    /// What the Load Test page was last set to, per cluster id.
    #[serde(default)]
    pub load_tests: BTreeMap<String, LoadTestPrefs>,
    /// Never written to disk, as in demo mode and tests, so they can't touch the user's settings.
    #[serde(skip)]
    pub read_only: bool,
}

/// The inputs of the Load Test page that are worth keeping between visits.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LoadTestPrefs {
    pub namespaces: Vec<String>,
    pub workloads_by_script: BTreeMap<String, Vec<crate::loadtest::record::WorkloadRef>>,
    /// Seconds recorded before and after the load.
    pub quiet_secs: u64,
    pub tester: String,
}

fn enabled_by_default() -> bool {
    true
}

fn default_context_window() -> u32 {
    DEFAULT_CONTEXT_WINDOW
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SavedForward {
    pub target: crate::k8s::portforward::Target,
    pub namespace: String,
    pub name: String,
    pub remote_port: u16,
    pub local_port: u16,
    /// Whether Kaleido should run this forward now and restore it on reconnect.
    #[serde(default = "forward_active_by_default")]
    pub active: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForwardGroup {
    pub name: String,
    pub forwards: Vec<SavedForward>,
}

fn forward_active_by_default() -> bool {
    true
}

/// What a cluster avatar draws on its colour.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum AvatarMark {
    /// The cluster's initials: what a cluster with no icon of its own shows.
    #[default]
    Initials,
    /// The colour on its own, with nothing drawn on it.
    Plain,
    /// One of the built-in symbols, by id (see `ui::catalog::SYMBOLS`).
    Symbol(String),
}

/// How a cluster's avatar looks. Every part is optional: without them the avatar is the default
/// colour with the cluster's initials.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ClusterIcon {
    /// `#rrggbb`.
    pub color: Option<String>,
    /// File name of the uploaded picture in the icons folder (see [`crate::icons`]).
    pub image: Option<String>,
    /// What is drawn on the colour when there is no picture. Settings written before symbols
    /// existed leave it out, and read back as initials.
    #[serde(default)]
    pub mark: AvatarMark,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CatalogLayout {
    #[default]
    Cards,
    Compact,
    List,
}

/// How much the AI assistant asks before its write tools touch the cluster. The chat composer
/// switches the mode live; this preference is the mode it starts in.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChatMode {
    /// Read-only exploration: write tools are refused outright.
    Plan,
    /// Write tools ask for approval on a card before they run.
    #[default]
    Build,
    /// Write tools run without asking; the cluster's RBAC is still enforced.
    Yolo,
}

impl ChatMode {
    /// Short name shown in the composer and the preferences selector.
    pub fn label(self) -> &'static str {
        match self {
            Self::Plan => "Plan",
            Self::Build => "Build",
            Self::Yolo => "Yolo",
        }
    }

    /// One-line explanation of what the mode changes, shown under the selectors.
    pub fn hint(self) -> &'static str {
        match self {
            Self::Plan => "Read-only exploration; write tools are refused",
            Self::Build => "Write tools ask for approval before they run",
            Self::Yolo => "Auto-approve write tools; RBAC is still enforced",
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            kubeconfigs: Vec::new(),
            hotbar: Vec::new(),
            namespaces: BTreeMap::new(),
            favorite_namespaces: BTreeMap::new(),
            cluster_names: BTreeMap::new(),
            cluster_icons: BTreeMap::new(),
            port_forwards: BTreeMap::new(),
            forward_groups: BTreeMap::new(),
            catalog_layout: CatalogLayout::default(),
            theme: "kaleido-dark".into(),
            app_icon: crate::app_icon::APP_ICONS[0].id.into(),
            font_size: DEFAULT_FONT_SIZE,
            ai_chat_font_family: None,
            cjk_fallback: false,
            font_defaults_updated: true,
            display_scale: None,
            window_fitted: false,
            // Same initial window as Lens' pod log view.
            log_tail_lines: 500,
            log_timestamps: false,
            auto_update: true,
            terminal_font_size: 13.0,
            terminal_font_family: crate::theme::DEFAULT_TERMINAL_FONT.into(),
            log_font_size: 12.5,
            shell: String::new(),
            helm_path: String::new(),
            istioctl_path: String::new(),
            k6_path: String::new(),
            observe_image: String::new(),
            ai_connections: None,
            ai_default_connection: None,
            ai_provider: crate::ai::Provider::default(),
            ai_endpoint: crate::ai::Provider::OpenAi.endpoint().into(),
            ai_model: crate::ai::Provider::OpenAi.model().into(),
            ai_chat_model: None,
            ai_reveal_secrets: false,
            chat_mode: ChatMode::default(),
            ai_streaming: true,
            ai_context_window: DEFAULT_CONTEXT_WINDOW,
            ai_allow_always: Vec::new(),
            ai_models: Vec::new(),
            ai_models_for: None,
            load_tests: BTreeMap::new(),
            read_only: false,
        }
    }
}

/// Body text size, in points, that the interface is designed at: a scale of 1.
pub const BASE_FONT_SIZE: f32 = 13.5;
/// Context window the AI chat assumes when the provider's real one is unknown: large enough for
/// long tool-heavy sessions, small enough that auto-compaction starts before typical models run out.
pub const DEFAULT_CONTEXT_WINDOW: u32 = 128_000;
/// What a fresh install uses: compact, so more data fits on screen.
pub const DEFAULT_FONT_SIZE: f32 = 12.0;
/// The display scales offered in Preferences besides Auto.
pub const DISPLAY_SCALES: [f32; 8] = [0.75, 1.0, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0];
/// The sizes offered in Preferences and stepped through by Ctrl/Cmd + and -.
pub const FONT_SIZES: [f32; 10] = [9.0, 10.0, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0, 18.0, 20.0];

impl Settings {
    /// Zoom factor that makes the body text `font_size` points.
    pub fn ui_scale(&self) -> f32 {
        self.font_size.clamp(FONT_SIZES[0], FONT_SIZES[FONT_SIZES.len() - 1]) / BASE_FONT_SIZE
    }

    /// The next larger (`step > 0`) or smaller (`step < 0`) size in [`FONT_SIZES`], or the default
    /// for `0`. Stays put at either end.
    pub fn step_font_size(&mut self, step: i32) {
        self.font_size = match step {
            0 => DEFAULT_FONT_SIZE,
            s if s > 0 => FONT_SIZES
                .iter()
                .copied()
                .find(|v| *v > self.font_size)
                .unwrap_or(self.font_size),
            _ => FONT_SIZES
                .iter()
                .rev()
                .copied()
                .find(|v| *v < self.font_size)
                .unwrap_or(self.font_size),
        };
    }

    pub fn dir() -> PathBuf {
        dirs::config_dir().unwrap_or_else(|| PathBuf::from(".")).join("kaleido")
    }

    fn path() -> PathBuf {
        Self::dir().join("settings.json")
    }

    pub fn load() -> Self {
        Self::load_from(&Self::path())
    }

    /// Reads the settings at `path`. A file that can't be read as settings is moved aside to
    /// `settings.json.invalid` rather than left for the next save to overwrite with defaults, so
    /// the person's hotbar, kubeconfigs and names can still be recovered from it.
    fn load_from(path: &std::path::Path) -> Self {
        let Ok(bytes) = std::fs::read(path) else {
            return Self::default();
        };
        match serde_json::from_slice::<Self>(&bytes) {
            Ok(mut settings) => {
                if !settings.font_defaults_updated {
                    if settings.terminal_font_family == "Hack" {
                        settings.terminal_font_family = crate::theme::DEFAULT_TERMINAL_FONT.into();
                    }
                    settings.font_defaults_updated = true;
                }
                settings
            }
            Err(err) => {
                let aside = path.with_extension("json.invalid");
                tracing::warn!(
                    "{} is not valid settings ({err}); moved to {}",
                    path.display(),
                    aside.display()
                );
                if let Err(err) = std::fs::rename(path, &aside) {
                    tracing::warn!("moving the invalid settings aside: {err}");
                }
                Self::default()
            }
        }
    }

    pub fn migrate_ai_connections(&mut self) {
        if self.ai_connections.is_some() {
            return;
        }
        let has_key = match crate::ai::has_legacy_key(self.ai_provider) {
            Ok(has_key) => has_key,
            Err(error) => {
                tracing::warn!("could not migrate AI connection: {error:#}");
                return;
            }
        };
        let legacy_configured = self.ai_provider != crate::ai::Provider::default()
            || self.ai_endpoint != self.ai_provider.endpoint()
            || self.ai_model != self.ai_provider.model()
            || self.ai_chat_model.is_some();
        let mut connections = Vec::new();
        if has_key || legacy_configured {
            connections.push(crate::ai::Connection {
                id: 0,
                name: self.ai_provider.name().into(),
                provider: self.ai_provider,
                endpoint: self.ai_endpoint.clone(),
                model: self.ai_model.clone(),
                chat_model: self.ai_chat_model.clone(),
                models: if self.ai_models_for.as_ref() == Some(&(self.ai_provider, self.ai_endpoint.clone())) {
                    self.ai_models.clone()
                } else {
                    Vec::new()
                },
                has_key,
            });
            self.ai_default_connection = Some(0);
        }
        self.ai_connections = Some(connections);
    }

    pub fn ai_connections(&self) -> &[crate::ai::Connection] {
        self.ai_connections.as_deref().unwrap_or_default()
    }

    pub fn default_ai_connection(&self) -> Option<&crate::ai::Connection> {
        let mut ready = self.ai_connections().iter().filter(|connection| connection.has_key);
        ready
            .clone()
            .find(|connection| Some(connection.id) == self.ai_default_connection)
            .or_else(|| ready.next())
    }

    pub fn ai_attempts(&self) -> Vec<crate::ai::Connection> {
        let Some(primary) = self.default_ai_connection() else {
            return Vec::new();
        };
        std::iter::once(primary)
            .chain(
                self.ai_connections()
                    .iter()
                    .filter(|other| other.id != primary.id && other.has_key),
            )
            .cloned()
            .collect()
    }

    pub fn save(&self) {
        if self.read_only {
            return;
        }
        if let Err(err) = self.save_to(&Self::path()) {
            tracing::warn!("saving settings: {err}");
        }
    }

    /// Replaces the file in one step (see [`crate::catalog::write_private`]), so a crash or a full
    /// disk mid-write leaves the previous settings in place instead of a truncated file.
    fn save_to(&self, path: &std::path::Path) -> anyhow::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let json = serde_json::to_vec_pretty(self)?;
        crate::catalog::write_private(path, &json)
    }

    /// The helm to run: the path Preferences names, else the one Kaleido finds (see `helminstall`).
    pub fn helm(&self) -> String {
        if self.helm_path.is_empty() {
            crate::k8s::helminstall::default_binary()
        } else {
            self.helm_path.clone()
        }
    }

    pub fn istioctl(&self) -> &str {
        if self.istioctl_path.is_empty() {
            "istioctl"
        } else {
            &self.istioctl_path
        }
    }

    pub fn observe_image(&self) -> String {
        if self.observe_image.trim().is_empty() {
            kaleido_observe_proto::default_image()
        } else {
            self.observe_image.trim().to_string()
        }
    }

    pub fn shell(&self) -> String {
        if !self.shell.is_empty() {
            return self.shell.clone();
        }
        if cfg!(windows) {
            return "powershell.exe".into();
        }
        std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn avatar_marks_round_trip_and_settings_without_them_read_as_initials() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        // Written before avatars could carry symbols: the `mark` key is not there at all.
        std::fs::write(
            &path,
            r##"{"cluster_icons":{"c#one":{"color":"#123456","image":null}}}"##,
        )
        .unwrap();
        let mut settings = Settings::load_from(&path);
        assert_eq!(settings.cluster_icons["c#one"].mark, AvatarMark::Initials);

        settings.cluster_icons.insert(
            "c#two".into(),
            ClusterIcon {
                color: None,
                image: None,
                mark: AvatarMark::Symbol("database".into()),
            },
        );
        settings.save_to(&path).unwrap();
        let restored = Settings::load_from(&path);
        assert_eq!(
            restored.cluster_icons["c#two"].mark,
            AvatarMark::Symbol("database".into())
        );
        assert_eq!(restored.cluster_icons["c#one"].mark, AvatarMark::Initials);
    }

    #[test]
    fn ai_connections_use_default_then_list_order_and_skip_removed_keys() {
        use crate::ai::{Connection, Provider};

        let first = Connection {
            id: 1,
            has_key: true,
            ..Connection::new(Provider::OpenAi)
        };
        let selected = Connection {
            id: 2,
            has_key: true,
            ..Connection::new(Provider::Anthropic)
        };
        let third = Connection {
            id: 3,
            has_key: true,
            ..Connection::new(Provider::Gemini)
        };
        let mut settings = Settings {
            ai_connections: Some(vec![first, selected, third]),
            ai_default_connection: Some(2),
            ..Settings::default()
        };
        let order = |settings: &Settings| {
            settings
                .ai_attempts()
                .iter()
                .map(|connection| connection.id)
                .collect::<Vec<_>>()
        };
        assert_eq!(order(&settings), [2, 1, 3]);
        settings.ai_connections.as_mut().unwrap()[1].has_key = false;
        assert_eq!(order(&settings), [1, 3]);
        settings.ai_default_connection = None;
        assert_eq!(order(&settings), [1, 3]);
    }

    #[test]
    fn old_font_defaults_migrate_once_and_other_families_are_preserved() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, r#"{"ui_font_family":"Inter","terminal_font_family":"Menlo"}"#).unwrap();
        let mut settings = Settings::load_from(&path);
        assert_eq!(settings.terminal_font_family, "Menlo");

        settings.terminal_font_family = "Hack".into();
        settings.ai_chat_font_family = Some("Open Sans".into());
        settings.cjk_fallback = true;
        settings.save_to(&path).unwrap();
        let restored = Settings::load_from(&path);
        assert_eq!(restored.terminal_font_family, "Hack");
        assert_eq!(restored.ai_chat_font_family.as_deref(), Some("Open Sans"));
        assert!(restored.cjk_fallback);
    }

    #[test]
    fn cjk_fallback_defaults_to_off_for_settings_written_before_it_existed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, r#"{"theme":"kaleido-dark"}"#).unwrap();
        assert!(!Settings::load_from(&path).cjk_fallback);
        assert!(!Settings::default().cjk_fallback);
    }

    #[test]
    fn font_size_steps_through_the_offered_sizes() {
        let mut s = Settings::default();
        assert_eq!(s.font_size, DEFAULT_FONT_SIZE);
        s.step_font_size(1);
        assert_eq!(s.font_size, 13.0);
        s.step_font_size(-1);
        s.step_font_size(-1);
        assert_eq!(s.font_size, 11.0);
        s.step_font_size(0);
        assert_eq!(s.font_size, DEFAULT_FONT_SIZE);
    }

    #[test]
    fn font_size_stops_at_either_end() {
        let mut s = Settings {
            font_size: 9.0,
            ..Default::default()
        };
        s.step_font_size(-1);
        assert_eq!(s.font_size, 9.0);
        s.font_size = 20.0;
        s.step_font_size(1);
        assert_eq!(s.font_size, 20.0);
    }

    #[test]
    fn a_stored_size_between_steps_moves_to_the_next_step() {
        let mut s = Settings {
            font_size: 12.5,
            ..Default::default()
        };
        s.step_font_size(1);
        assert_eq!(s.font_size, 13.0);
        s.font_size = 12.5;
        s.step_font_size(-1);
        assert_eq!(s.font_size, 12.0);
    }

    #[test]
    fn the_display_scale_follows_the_monitor_until_one_is_chosen() {
        let old: Settings = serde_json::from_str(r#"{"font_size": 13.0}"#).unwrap();
        assert_eq!(old.display_scale, None);
        let chosen: Settings = serde_json::from_str(r#"{"display_scale": 1.5}"#).unwrap();
        assert_eq!(chosen.display_scale, Some(1.5));
        let back: Settings = serde_json::from_str(&serde_json::to_string(&chosen).unwrap()).unwrap();
        assert_eq!(back.display_scale, Some(1.5));
    }

    #[test]
    fn scale_is_relative_to_the_design_size_and_clamped() {
        let s = Settings {
            font_size: BASE_FONT_SIZE,
            ..Default::default()
        };
        assert!((s.ui_scale() - 1.0).abs() < 1e-6);
        let tiny = Settings {
            font_size: 1.0,
            ..Default::default()
        };
        assert!((tiny.ui_scale() - 9.0 / BASE_FONT_SIZE).abs() < 1e-6);
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "kaleido-settings-{name}-{}-{}",
            std::process::id(),
            jiff::Timestamp::now().as_nanosecond()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn saving_replaces_the_file_and_leaves_no_temporary_behind() {
        let dir = temp_dir("save");
        let path = dir.join("settings.json");
        std::fs::write(&path, "{\"theme\":\"nord\"}").unwrap();
        let settings = Settings {
            hotbar: vec!["prod".into()],
            ..Default::default()
        };
        settings.save_to(&path).unwrap();
        assert_eq!(Settings::load_from(&path).hotbar, ["prod"]);
        let names: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["settings.json"]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_unreadable_settings_file_is_kept_aside_instead_of_overwritten() {
        let dir = temp_dir("invalid");
        let path = dir.join("settings.json");
        let broken = "{\"hotbar\": [\"prod\"], \"font_size\": \"big\"}";
        std::fs::write(&path, broken).unwrap();
        let settings = Settings::load_from(&path);
        assert!(settings.hotbar.is_empty());
        assert!(!path.exists());
        assert_eq!(
            std::fs::read_to_string(path.with_extension("json.invalid")).unwrap(),
            broken
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_missing_settings_file_gives_the_defaults() {
        let dir = temp_dir("missing");
        assert_eq!(Settings::load_from(&dir.join("settings.json")).theme, "kaleido-dark");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn settings_files_without_a_font_size_get_the_default() {
        let s: Settings = serde_json::from_str("{\"theme\":\"nord\"}").unwrap();
        assert_eq!(s.font_size, DEFAULT_FONT_SIZE);
    }

    #[test]
    fn chat_files_without_the_ai_fields_get_the_defaults() {
        // An old settings file predating the chat modes must keep loading, with Build as the
        // safe default and streaming on.
        let s: Settings = serde_json::from_str("{\"theme\":\"nord\"}").unwrap();
        assert_eq!(s.chat_mode, ChatMode::Build);
        assert!(s.ai_streaming);
        assert_eq!(s.ai_context_window, DEFAULT_CONTEXT_WINDOW);
        assert!(s.ai_allow_always.is_empty());
    }

    #[test]
    fn the_chat_mode_round_trips_in_lowercase() {
        for (mode, text) in [
            (ChatMode::Plan, "\"plan\""),
            (ChatMode::Build, "\"build\""),
            (ChatMode::Yolo, "\"yolo\""),
        ] {
            let written = serde_json::to_string(&mode).unwrap();
            assert_eq!(written, text);
            let read: ChatMode = serde_json::from_str(&written).unwrap();
            assert_eq!(read, mode);
        }
    }
}
