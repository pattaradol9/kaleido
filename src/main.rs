//! Kaleido: a desktop Kubernetes IDE in Rust, modelled on the workflow of Lens Desktop.

// Release builds on Windows are GUI apps: no console window opens next to the main one.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use anyhow::Result;
use eframe::egui;
use kaleido::{app, shell_env, tray};

fn main() -> Result<()> {
    // Before the runtime starts any thread: Finder-launched apps lack the shell's PATH.
    shell_env::import_login_path();

    let mut args = std::env::args().skip(1);
    if args.next().as_deref() == Some("mcp") {
        tracing_subscriber::fmt().with_writer(std::io::stderr).init();
        let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
        return runtime.block_on(kaleido::mcp::run(args));
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "kaleido=info,kube=warn".into()),
        )
        .init();

    // Published builds and MCP subprocesses never participate in desktop instance replacement.
    let instance = if option_env!("KALEIDO_BUILD_ID").is_some() {
        Some(kaleido::dev_instance::DevInstance::acquire()?)
    } else {
        None
    };
    let replacement_request = instance.as_ref().map(|instance| instance.request_path());

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("kaleido-worker")
        .build()?;
    // Keep the runtime entered on the UI thread so UI code can `tokio::spawn`.
    let _guard = runtime.enter();

    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icons/256x256.png"))?;
    // `--demo` opens a made-up cluster: no kubeconfig, no network, and settings stay untouched.
    let demo = std::env::args().any(|arg| arg == "--demo");
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Kaleido")
            .with_app_id("kaleido")
            .with_icon(icon)
            .with_inner_size(kaleido::display::FALLBACK_WINDOW)
            .with_min_inner_size([960.0, 600.0])
            // macOS keeps its own frame — the rounded corners, the shadow, the resize edges and the
            // window controls — and the content fills the transparent titlebar. The controls are the
            // system's own; Kaleido moves them onto its taller bar (see window_controls).
            .with_decorations(cfg!(target_os = "macos"))
            .with_fullsize_content_view(cfg!(target_os = "macos"))
            .with_titlebar_shown(!cfg!(target_os = "macos"))
            .with_title_shown(!cfg!(target_os = "macos"))
            // Elsewhere Kaleido draws its own frame, which is transparent so the rounded corners of
            // the window show what is behind them. macOS's own frame needs no such help, and winit
            // warns that transparency there ghosts against the window's shadow.
            .with_transparent(!cfg!(target_os = "macos")),
        // Reopen where and how large the window was left (or maximized), kept on a visible monitor.
        // The demo never remembers anything.
        persist_window: !demo,
        ..Default::default()
    };

    eframe::run_native(
        "kaleido",
        options,
        Box::new(move |cc| {
            #[cfg(target_os = "macos")]
            kaleido::reopen::watch(&cc.egui_ctx);
            if demo {
                let mut app = app::App::demo(&cc.egui_ctx)?;
                app.set_replacement_request(replacement_request);
                // After the demo's own fonts, which leave the system's out for the UI tests.
                kaleido::theme::install_fallback_fonts(&cc.egui_ctx);
                return Ok(Box::new(app));
            }
            tray::wake_on_events(&cc.egui_ctx);
            let mut app = app::App::new(cc);
            app.set_replacement_request(replacement_request);
            match tray::Tray::new() {
                Ok(tray) => app.set_tray(tray),
                Err(err) => tracing::warn!("no tray icon; closing the window will quit: {err}"),
            }
            #[cfg(target_os = "macos")]
            match kaleido::app_menu::AppMenu::install() {
                Ok(menu) => app.set_menu(menu),
                Err(err) => tracing::warn!("no menu bar: {err}"),
            }
            Ok(Box::new(app))
        }),
    )
    .map_err(|err| anyhow::anyhow!("{err}"))
}
