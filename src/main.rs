//! Kaleido: a desktop Kubernetes IDE in Rust, modelled on the workflow of Lens Desktop.

// Release builds on Windows are GUI apps: no console window opens next to the main one.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use anyhow::Result;
use eframe::egui;
use kaleido::{app, tray};

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "kaleido=info,kube=warn".into()),
        )
        .init();

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("kaleido-worker")
        .build()?;
    // Keep the runtime entered on the UI thread so UI code can `tokio::spawn`.
    let _guard = runtime.enter();

    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icons/256x256.png"))?;
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Kaleido")
            .with_app_id("kaleido")
            .with_icon(icon)
            .with_inner_size([1440.0, 900.0])
            .with_min_inner_size([960.0, 600.0])
            // Kaleido draws its own titlebar (see ui::titlebar), so the native frame stays off.
            .with_decorations(false)
            // Transparent, so the rounded corners of the window show what is behind them.
            .with_transparent(true),
        ..Default::default()
    };

    // `--demo` opens a made-up cluster: no kubeconfig, no network, and settings stay untouched.
    let demo = std::env::args().any(|arg| arg == "--demo");
    eframe::run_native(
        "kaleido",
        options,
        Box::new(move |cc| {
            if demo {
                kaleido::theme::install_fallback_fonts(&cc.egui_ctx);
                return Ok(Box::new(app::App::demo(&cc.egui_ctx)?));
            }
            let mut app = app::App::new(cc);
            match tray::Tray::new() {
                Ok(tray) => app.set_tray(tray),
                Err(err) => tracing::warn!("no tray icon; closing the window will quit: {err}"),
            }
            Ok(Box::new(app))
        }),
    )
    .map_err(|err| anyhow::anyhow!("{err}"))
}
