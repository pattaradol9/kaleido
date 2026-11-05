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
    /// Display names overriding the context name per cluster id.
    pub cluster_names: BTreeMap<String, String>,
    /// Avatar colour or uploaded picture per cluster id.
    pub cluster_icons: BTreeMap<String, ClusterIcon>,
    /// How the catalog lists clusters.
    pub catalog_layout: CatalogLayout,
    /// Colour theme id from [`crate::theme::THEMES`].
    pub theme: String,
    /// Size in points of the interface's body text. The whole interface scales with it.
    pub font_size: f32,
    /// Zoom of the whole interface on top of `font_size`; `None` follows the monitor, which makes
    /// it larger where the system leaves a high-resolution monitor at 100% (see [`crate::display`]).
    pub display_scale: Option<f32>,
    /// The first window has been sized to the monitor (see [`crate::display::first_window`]); set
    /// once so a launch that never got to save its window is not taken for a first run again.
    pub window_fitted: bool,
    pub log_tail_lines: i64,
    pub log_timestamps: bool,
    pub terminal_font_size: f32,
    pub log_font_size: f32,
    /// Shell for local terminals; empty means `$SHELL`, or PowerShell on Windows.
    pub shell: String,
    /// Path to the helm binary; empty means `helm` from `PATH`.
    pub helm_path: String,
    /// Path to the istioctl binary; empty means `istioctl` from `PATH`. Upgrades need the istioctl
    /// of the version being installed, so this is the one to change before an upgrade.
    pub istioctl_path: String,
    /// Image the traffic agent is installed from; empty means the one this version of Kaleido ships with.
    pub observe_image: String,
    /// Never written to disk, as in demo mode and tests, so they can't touch the user's settings.
    #[serde(skip)]
    pub read_only: bool,
}

/// How a cluster's avatar looks. Both parts are optional: without them the avatar is the default
/// colour with the cluster's initials.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ClusterIcon {
    /// `#rrggbb`.
    pub color: Option<String>,
    /// File name of the uploaded picture in the icons folder (see [`crate::icons`]).
    pub image: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CatalogLayout {
    #[default]
    Cards,
    Compact,
    List,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            kubeconfigs: Vec::new(),
            hotbar: Vec::new(),
            namespaces: BTreeMap::new(),
            cluster_names: BTreeMap::new(),
            cluster_icons: BTreeMap::new(),
            catalog_layout: CatalogLayout::default(),
            theme: "kaleido-dark".into(),
            font_size: DEFAULT_FONT_SIZE,
            display_scale: None,
            window_fitted: false,
            // Same initial window as Lens' pod log view.
            log_tail_lines: 500,
            log_timestamps: false,
            terminal_font_size: 13.0,
            log_font_size: 12.5,
            shell: String::new(),
            helm_path: String::new(),
            istioctl_path: String::new(),
            observe_image: String::new(),
            read_only: false,
        }
    }
}

/// Body text size, in points, that the interface is designed at: a scale of 1.
pub const BASE_FONT_SIZE: f32 = 13.5;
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
        std::fs::read(Self::path())
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        if self.read_only {
            return;
        }
        let result = std::fs::create_dir_all(Self::dir()).and_then(|()| {
            let json = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
            std::fs::write(Self::path(), json)
        });
        if let Err(err) = result {
            tracing::warn!("saving settings: {err}");
        }
    }

    pub fn helm(&self) -> &str {
        if self.helm_path.is_empty() {
            "helm"
        } else {
            &self.helm_path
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

    #[test]
    fn settings_files_without_a_font_size_get_the_default() {
        let s: Settings = serde_json::from_str("{\"theme\":\"nord\"}").unwrap();
        assert_eq!(s.font_size, DEFAULT_FONT_SIZE);
    }
}
