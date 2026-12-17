//! The app icon styles offered in Preferences, and putting the chosen one on the window, the Dock
//! or taskbar and the in-app logo (the tray takes it from [`crate::tray`]).
//!
//! The installed bundle and the executable always carry Classic, so a closed app shows that one. On
//! Linux the launcher icon in the user's icon theme follows the choice instead (see
//! [`install_launcher_icon`]).
//! The pictures are rendered from `assets/icon*.svg` by `assets/build-icons.sh`.

use std::sync::Arc;

use eframe::egui;

pub struct AppIcon {
    /// What the settings file stores.
    pub id: &'static str,
    pub name: &'static str,
    /// The tile at 128 px with no margin around it, for drawing inside the app.
    pub logo: &'static [u8],
    /// The tile at 256 px, for the window and the Dock. Linux draws its own tile from `logo`.
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    window: &'static [u8],
    /// The tray picture. On Linux the panel shows it as a bare picture, with no tile around it, so
    /// there it is the mark alone.
    pub tray: &'static [u8],
}

macro_rules! app_icon {
    ($id:literal, $name:literal, $dir:literal, $tray_linux:literal) => {
        AppIcon {
            id: $id,
            name: $name,
            logo: include_bytes!(concat!("../assets/icons/", $dir, "logo.png")),
            window: include_bytes!(concat!("../assets/icons/", $dir, "256x256.png")),
            #[cfg(target_os = "linux")]
            tray: include_bytes!(concat!("../assets/icons/", $tray_linux)),
            #[cfg(not(target_os = "linux"))]
            tray: include_bytes!(concat!("../assets/icons/", $dir, "32x32.png")),
        }
    };
}

/// Every style, Classic (the default) first.
pub const APP_ICONS: &[AppIcon] = &[
    app_icon!("classic", "Classic", "", "tray-64x64.png"),
    app_icon!("midnight", "Midnight", "midnight/", "midnight/tray-64x64.png"),
    app_icon!("hologram", "Hologram", "hologram/", "hologram/tray-64x64.png"),
    app_icon!("prism", "Prism", "prism/", "prism/tray-64x64.png"),
    app_icon!("snow", "Snow", "snow/", "snow/tray-64x64.png"),
    app_icon!("neon", "Neon", "neon/", "neon/tray-64x64.png"),
    app_icon!("sunset", "Sunset", "sunset/", "sunset/tray-64x64.png"),
];

/// The style stored as `id`; Classic when there is no such style.
pub fn app_icon(id: &str) -> &'static AppIcon {
    APP_ICONS.iter().find(|icon| icon.id == id).unwrap_or(&APP_ICONS[0])
}

impl AppIcon {
    /// The picture the window system is given.
    pub fn window_icon(&self) -> egui::IconData {
        #[cfg(target_os = "linux")]
        {
            // The Dock draws this picture for the running app, so it gets the same tile as the
            // launcher icon: without the margin the tile would look small beside the other apps.
            let logo = image::load_from_memory_with_format(self.logo, image::ImageFormat::Png)
                .expect("the bundled app logo is a valid PNG")
                .to_rgba8();
            let tile = image::imageops::resize(&opaque_part(&logo), 256, 256, image::imageops::FilterType::Lanczos3);
            egui::IconData {
                rgba: tile.into_raw(),
                width: 256,
                height: 256,
            }
        }
        #[cfg(not(target_os = "linux"))]
        eframe::icon_data::from_png_bytes(self.window).expect("the bundled app icon is a valid PNG")
    }
}

fn selected_id() -> egui::Id {
    egui::Id::unique("kaleido-app-icon")
}

/// Makes `icon` the one the in-app logo draws. At startup this is all it takes: the window and the
/// Dock get their icon from the options the window is opened with.
pub fn select(ctx: &egui::Context, icon: &AppIcon) {
    ctx.data_mut(|d| d.insert_temp(selected_id(), icon.id));
}

/// The style last [`select`]ed; Classic before that.
pub fn selected(ctx: &egui::Context) -> &'static AppIcon {
    app_icon(
        ctx.data(|d| d.get_temp::<&'static str>(selected_id()))
            .unwrap_or_default(),
    )
}

/// Switches the running app to `icon`.
pub fn apply(ctx: &egui::Context, icon: &AppIcon) {
    select(ctx, icon);
    #[cfg(target_os = "linux")]
    install_launcher_icon(icon);
    let image = icon.window_icon();
    // winit has no window icon on macOS: the Dock tile is the application's to set.
    #[cfg(target_os = "macos")]
    set_dock_icon(&image);
    ctx.send_viewport_cmd(egui::ViewportCommand::Icon(Some(Arc::new(image))));
}

/// Does nothing off the main thread, which is where the UI tests run.
#[cfg(target_os = "macos")]
fn set_dock_icon(icon: &egui::IconData) {
    use objc2::{AnyThread as _, MainThreadMarker};
    use objc2_app_kit::{NSApplication, NSBitmapImageRep, NSDeviceRGBColorSpace, NSImage};
    use objc2_foundation::NSSize;

    let Some(main_thread) = MainThreadMarker::new() else {
        return;
    };
    let (width, height) = (icon.width as isize, icon.height as isize);
    // Built from raw pixels, as eframe does: reading a PNG through NSImage can crash on some macOS
    // versions (https://github.com/emilk/egui/issues/7155).
    // SAFETY: with no planes given, the bitmap allocates and owns its pixels.
    let Some(bitmap) = (unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(),
            std::ptr::null_mut(),
            width,
            height,
            8,
            4,
            true,
            false,
            NSDeviceRGBColorSpace,
            width * 4,
            32,
        )
    }) else {
        tracing::warn!("could not make a bitmap for the Dock icon");
        return;
    };
    let pixels = premultiplied(&icon.rgba);
    // SAFETY: the bitmap holds `height` rows of `width * 4` bytes, which is what `pixels` is.
    unsafe { std::ptr::copy_nonoverlapping(pixels.as_ptr(), bitmap.bitmapData(), pixels.len()) };
    let image = NSImage::initWithSize(NSImage::alloc(), NSSize::new(width as f64, height as f64));
    image.addRepresentation(&bitmap);
    // SAFETY: a complete image, set from the main thread.
    unsafe { NSApplication::sharedApplication(main_thread).setApplicationIconImage(Some(&image)) };
}

/// AppKit bitmaps hold colours already multiplied by their alpha.
#[cfg(any(target_os = "macos", test))]
fn premultiplied(rgba: &[u8]) -> Vec<u8> {
    rgba.as_chunks::<4>()
        .0
        .iter()
        .flat_map(|pixel| {
            let alpha = u16::from(pixel[3]);
            let scale = |channel: u8| ((u16::from(channel) * alpha + 127) / 255) as u8;
            [scale(pixel[0]), scale(pixel[1]), scale(pixel[2]), pixel[3]]
        })
        .collect()
}

/// The sizes of the launcher icon the Linux icon theme gets. The logo is the largest picture with no
/// margin around the tile, so it is the largest size written; the theme scales it up beyond that.
#[cfg(target_os = "linux")]
const LAUNCHER_SIZES: [u32; 6] = [16, 24, 32, 48, 64, 128];

/// On Linux the launcher and the Dock draw the icon named by the desktop entry (`Icon=`), looked up
/// in the user's icon theme, and Wayland ignores the window icon. So the chosen style is written
/// there, and the entry is pointed at it. The shell keeps the icon of a name it has already loaded,
/// which is why each style other than Classic gets a name of its own.
#[cfg(target_os = "linux")]
pub fn install_launcher_icon(icon: &AppIcon) {
    let Some(data) = dirs::data_dir() else {
        return;
    };
    let theme = data.join("icons").join("hicolor");
    let name = launcher_name(icon);
    match write_launcher_icon(&theme, &name, icon) {
        Ok(true) => refresh_icon_cache(&theme),
        Ok(false) => {}
        Err(err) => tracing::warn!("updating the launcher icon: {err:#}"),
    }
    if let Err(err) = point_desktop_entry(&data.join("applications").join("kaleido.desktop"), &name) {
        tracing::warn!("updating the desktop entry: {err:#}");
    }
}

/// The icon name for `icon`: Classic keeps the installer's `kaleido`.
#[cfg(target_os = "linux")]
fn launcher_name(icon: &AppIcon) -> String {
    if icon.id == APP_ICONS[0].id {
        "kaleido".into()
    } else {
        format!("kaleido-{}", icon.id)
    }
}

/// Sets the `Icon=` line of the user's Kaleido desktop entry to `name`. An entry that does not exist
/// is left alone: Kaleido does not create one.
#[cfg(target_os = "linux")]
fn point_desktop_entry(path: &std::path::Path, name: &str) -> anyhow::Result<()> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Ok(());
    };
    let wanted = format!("Icon={name}");
    if !text.lines().any(|line| line.starts_with("Icon=") && line != wanted) {
        return Ok(());
    }
    let mut updated = String::new();
    for line in text.lines() {
        updated.push_str(if line.starts_with("Icon=") { &wanted } else { line });
        updated.push('\n');
    }
    Ok(std::fs::write(path, updated)?)
}

/// Writes `icon` into the icon `theme` under `name`, returning whether anything changed.
#[cfg(target_os = "linux")]
fn write_launcher_icon(theme: &std::path::Path, name: &str, icon: &AppIcon) -> anyhow::Result<bool> {
    use anyhow::Context as _;
    let file = |size: u32| {
        theme
            .join(format!("{size}x{size}"))
            .join("apps")
            .join(format!("{name}.png"))
    };
    let source = image::load_from_memory_with_format(icon.logo, image::ImageFormat::Png)
        .context("reading the app logo")?
        .to_rgba8();
    let tile = opaque_part(&source);
    let mut changed = false;
    for size in LAUNCHER_SIZES {
        let scaled = image::imageops::resize(&tile, size, size, image::imageops::FilterType::Lanczos3);
        let mut png = std::io::Cursor::new(Vec::new());
        scaled.write_to(&mut png, image::ImageFormat::Png)?;
        let bytes = png.into_inner();
        let path = file(size);
        if std::fs::read(&path).ok().as_deref() == Some(bytes.as_slice()) {
            continue;
        }
        std::fs::create_dir_all(path.parent().context("icon path has no folder")?)?;
        std::fs::write(&path, &bytes)?;
        changed = true;
    }
    if !changed {
        return Ok(false);
    }
    // Copies at sizes not written here, from an earlier install, would still be picked for large
    // requests, so they go.
    for stale in [256, 512] {
        match std::fs::remove_file(file(stale)) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
    }
    Ok(true)
}

/// The part of `image` that is not transparent, stretched to a square. The logos keep a margin of
/// transparent pixels around the tile, which would make the tile smaller than the icons beside it.
#[cfg(target_os = "linux")]
fn opaque_part(image: &image::RgbaImage) -> image::RgbaImage {
    let (mut x0, mut y0, mut x1, mut y1) = (image.width(), image.height(), 0, 0);
    for (x, y, pixel) in image.enumerate_pixels() {
        if pixel[3] > 0 {
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x);
            y1 = y1.max(y);
        }
    }
    if x0 > x1 || y0 > y1 {
        return image.clone();
    }
    let part = image::imageops::crop_imm(image, x0, y0, x1 - x0 + 1, y1 - y0 + 1).to_image();
    let side = part.width().max(part.height());
    image::imageops::resize(&part, side, side, image::imageops::FilterType::Lanczos3)
}

/// GTK reads the theme's cache in preference to the PNGs, so the cache is rebuilt for the change to
/// show.
#[cfg(target_os = "linux")]
fn refresh_icon_cache(theme: &std::path::Path) {
    let rebuilt = std::process::Command::new("gtk-update-icon-cache")
        // `-t`: the user's theme folder has no index.theme, which the tool would otherwise require.
        .args(["-q", "-f", "-t"])
        .arg(theme)
        .status();
    if !matches!(rebuilt, Ok(status) if status.success()) {
        tracing::warn!("gtk-update-icon-cache did not run; the launcher may keep the old icon");
    }
}

#[cfg(all(test, target_os = "linux"))]
mod launcher_tests {
    use super::*;

    #[test]
    fn launcher_icon_is_written_at_every_size_and_stale_copies_go() {
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str, size: u32| dir.path().join(format!("{size}x{size}/apps/{name}.png"));
        let stale = file("kaleido", 512);
        std::fs::create_dir_all(stale.parent().unwrap()).unwrap();
        std::fs::write(&stale, b"old").unwrap();

        let classic = launcher_name(app_icon("classic"));
        assert_eq!(classic, "kaleido");
        assert!(write_launcher_icon(dir.path(), &classic, app_icon("classic")).unwrap());
        assert!(!stale.exists());

        let midnight = launcher_name(app_icon("midnight"));
        assert_eq!(midnight, "kaleido-midnight");
        assert!(write_launcher_icon(dir.path(), &midnight, app_icon("midnight")).unwrap());
        for size in LAUNCHER_SIZES {
            let (w, h) = image::image_dimensions(file(&midnight, size)).unwrap();
            assert_eq!((w, h), (size, size));
        }
        // The tile fills the picture: its opaque part is the whole 128 px image edge to edge.
        let corner = image::open(file(&classic, 128)).unwrap().to_rgba8();
        assert!(
            corner
                .enumerate_pixels()
                .filter(|(x, y, _)| *x == 0 || *y == 0)
                .any(|(_, _, p)| p[3] > 0)
        );
        // The same style again changes nothing.
        assert!(!write_launcher_icon(dir.path(), &midnight, app_icon("midnight")).unwrap());
    }

    #[test]
    fn desktop_entry_points_at_the_chosen_icon_and_nothing_else_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("kaleido.desktop");
        std::fs::write(&path, "[Desktop Entry]\nName=Kaleido\nIcon=kaleido\nExec=kaleido\n").unwrap();

        point_desktop_entry(&path, "kaleido-midnight").unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "[Desktop Entry]\nName=Kaleido\nIcon=kaleido-midnight\nExec=kaleido\n"
        );
        // A missing entry is not created.
        let missing = dir.path().join("none.desktop");
        point_desktop_entry(&missing, "kaleido").unwrap();
        assert!(!missing.exists());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_style_has_pictures_of_the_expected_size_and_its_own_id() {
        let width = |png: &[u8]| eframe::icon_data::from_png_bytes(png).expect("valid PNG").width;
        let mut ids = std::collections::BTreeSet::new();
        for icon in APP_ICONS {
            assert!(ids.insert(icon.id), "{} is listed twice", icon.id);
            assert_eq!(width(icon.logo), 128, "{}", icon.id);
            assert_eq!(icon.window_icon().width, 256, "{}", icon.id);
            assert_eq!(
                width(icon.tray),
                if cfg!(target_os = "linux") { 64 } else { 32 },
                "{}",
                icon.id
            );
        }
    }

    #[test]
    fn the_in_app_logo_reaches_the_edges_of_its_picture() {
        for icon in APP_ICONS {
            let logo = eframe::icon_data::from_png_bytes(icon.logo).expect("valid PNG");
            let alpha = |x: u32, y: u32| logo.rgba[((y * logo.width + x) * 4 + 3) as usize];
            let (last, middle) = (logo.width - 1, logo.width / 2);
            for (x, y) in [(0, middle), (last, middle), (middle, 0), (middle, last)] {
                assert!(alpha(x, y) > 200, "{} has a margin at {x},{y}", icon.id);
            }
        }
    }

    #[test]
    fn an_unknown_style_falls_back_to_classic() {
        assert_eq!(app_icon("midnight").id, "midnight");
        assert_eq!(app_icon("chip").id, "classic");
        assert_eq!(app_icon("").id, "classic");
    }

    #[test]
    fn the_in_app_logo_follows_the_selected_style() {
        let ctx = egui::Context::default();
        assert_eq!(selected(&ctx).id, "classic");
        select(&ctx, app_icon("neon"));
        assert_eq!(selected(&ctx).id, "neon");
    }

    #[test]
    fn colours_are_premultiplied_for_appkit() {
        assert_eq!(
            premultiplied(&[200, 100, 50, 255, 200, 100, 50, 0, 255, 255, 255, 128]),
            [200, 100, 50, 255, 0, 0, 0, 0, 128, 128, 128, 128]
        );
    }
}
