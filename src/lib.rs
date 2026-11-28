//! Kaleido's library crate: cluster access and the egui views, shared by the app and its smoke test.

pub mod ai;
pub mod app;
pub mod app_menu;
pub mod catalog;
pub mod demo;
pub mod dev_instance;
pub mod display;
pub mod icons;
pub mod k8s;
pub mod loadtest;
pub mod mcp;
#[cfg(target_os = "macos")]
pub mod reopen;
pub mod security;
pub mod settings;
pub mod shell_env;
pub mod task;
pub mod term;
pub mod thai;
pub mod theme;
pub mod tray;
pub mod ui;
pub mod update;
pub mod usage;
#[cfg(target_os = "macos")]
pub mod window_controls;
