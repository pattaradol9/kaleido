//! Kaleido: a desktop Kubernetes IDE in Rust, modelled on the workflow of Lens Desktop.

// Release builds on Windows are GUI apps: no console window opens next to the main one.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use anyhow::Result;
use eframe::egui;
use kaleido::{app, app_icon, settings, shell_env, tray};

// The whole process — UI, watch tasks and the MCP subprocess — allocates through mimalloc, which
// releases freed heap back to the OS instead of parking it in arena high-water marks like glibc.
#[global_allocator]
static GLOBAL_ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

// `PR_SET_THP_DISABLE`, from linux/prctl.h; the libc crate leaves it out of the gnu module.
#[cfg(target_os = "linux")]
const PR_SET_THP_DISABLE: libc::c_int = 41;

/// Opts the process out of transparent huge pages. mimalloc madvises its arenas for them on
/// kernels in `madvise` mode, and khugepaged then makes whole 2 MiB pages resident — over a
/// hundred megabytes of RSS holding untouched space, which the Resource usage page reports.
/// Huge pages buy nothing here, so the allocator's purging alone keeps the working set resident.
#[cfg(target_os = "linux")]
fn disable_transparent_huge_pages() {
    // Safe: prctl on the calling thread only; a failure (old kernel) just keeps THP as it was.
    let ok = unsafe { libc::prctl(PR_SET_THP_DISABLE, 1, 0, 0, 0) } == 0;
    if !ok {
        tracing::warn!("could not disable transparent huge pages; the RSS may read higher than it should");
    }
}

/// At most `most` runtime workers. The work is waiting on API servers, and every further thread
/// keeps an allocator heap of its own: one per core holds memory for parallelism nothing uses.
fn worker_threads(most: usize) -> usize {
    std::thread::available_parallelism().map_or(most, |cores| cores.get().min(most))
}

/// The renderer's settings. wgpu's default takes video memory in blocks sized for games, which
/// for this window held about 180 MB that were never drawn with.
fn graphics() -> eframe::egui_wgpu::WgpuConfiguration {
    use eframe::egui_wgpu::WgpuSetup;
    let mut config = eframe::egui_wgpu::WgpuConfiguration::default();
    if let WgpuSetup::CreateNew(setup) = &mut config.wgpu_setup {
        let describe = setup.device_descriptor.clone();
        setup.device_descriptor = std::sync::Arc::new(move |adapter| eframe::wgpu::DeviceDescriptor {
            memory_hints: eframe::wgpu::MemoryHints::MemoryUsage,
            ..describe(adapter)
        });
    }
    config
}

fn main() -> Result<()> {
    // An update asks the new program this before putting it in place, so it comes before anything
    // that could take long or fail.
    if std::env::args().nth(1).as_deref() == Some("--self-check") {
        println!("{}", kaleido::update::self_check_line());
        return Ok(());
    }

    // Before the runtime starts any thread: Finder- and desktop-launched apps lack the shell's PATH.
    shell_env::import_login_path();

    // Before an update can move the program: see `own_exe`.
    let _ = kaleido::update::own_exe();

    let mut args = std::env::args().skip(1);
    if args.next().as_deref() == Some("mcp") {
        tracing_subscriber::fmt().with_writer(std::io::stderr).init();
        #[cfg(target_os = "linux")]
        disable_transparent_huge_pages();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(worker_threads(2))
            .enable_all()
            .build()?;
        return runtime.block_on(kaleido::mcp::run(args));
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "kaleido=info,kube=warn".into()),
        )
        .init();

    #[cfg(target_os = "linux")]
    disable_transparent_huge_pages();

    if kaleido::update::guard_start() {
        return Ok(());
    }
    kaleido::update::remove_leftovers();

    // Published builds and MCP subprocesses never participate in desktop instance replacement.
    let instance = if option_env!("KALEIDO_BUILD_ID").is_some() {
        Some(kaleido::dev_instance::DevInstance::acquire()?)
    } else {
        None
    };
    let replacement_request = instance.as_ref().map(|instance| instance.request_path());

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(worker_threads(4))
        .enable_all()
        .thread_name("kaleido-worker")
        .build()?;
    // Keep the runtime entered on the UI thread so UI code can `tokio::spawn`.
    let _guard = runtime.enter();

    // `--demo` opens a made-up cluster: no kubeconfig, no network, and settings stay untouched.
    let demo = std::env::args().any(|arg| arg == "--demo");
    // The style chosen in Preferences, known before the window opens so it never shows another.
    let icon = app_icon::app_icon(&if demo {
        String::new()
    } else {
        settings::Settings::load().app_icon
    });
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Kaleido")
            .with_app_id("kaleido")
            .with_icon(icon.window_icon())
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
        wgpu_options: graphics(),
        ..Default::default()
    };

    eframe::run_native(
        "kaleido",
        options,
        Box::new(move |cc| {
            kaleido::update::confirm_start_later();
            if let Some(request) = &replacement_request {
                let wake = cc.egui_ctx.clone();
                kaleido::dev_instance::wake_on_request(request, move || wake.request_repaint());
            }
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
            match tray::Tray::new(icon) {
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
    .map_err(|err| anyhow::anyhow!("{err}"))?;
    kaleido::update::confirm_start();
    Ok(())
}
