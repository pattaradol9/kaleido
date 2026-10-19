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
    pub log_tail_lines: i64,
    pub log_timestamps: bool,
    pub terminal_font_size: f32,
    pub log_font_size: f32,
    /// Shell for local terminals; empty means `$SHELL`, or PowerShell on Windows.
    pub shell: String,
    /// Path to the helm binary; empty means `helm` from `PATH`.
    pub helm_path: String,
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
            // Same initial window as Lens' pod log view.
            log_tail_lines: 500,
            log_timestamps: false,
            terminal_font_size: 13.0,
            log_font_size: 12.5,
            shell: String::new(),
            helm_path: String::new(),
            read_only: false,
        }
    }
}

impl Settings {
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
