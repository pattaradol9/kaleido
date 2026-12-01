//! The app icon styles offered in Preferences, and putting the chosen one on the window, the Dock
//! or taskbar and the in-app logo (the tray takes it from [`crate::tray`]).
//!
//! The installed bundle and the executable always carry Classic, so a closed app shows that one.
//! The pictures are rendered from `assets/icon*.svg` by `assets/build-icons.sh`.

use std::sync::Arc;

use eframe::egui;

pub struct AppIcon {
    /// What the settings file stores.
    pub id: &'static str,
    pub name: &'static str,
    /// The tile at 128 px with no margin around it, for drawing inside the app.
    pub logo: &'static [u8],
    /// The tile at 256 px, for the window and the Dock.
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
        eframe::icon_data::from_png_bytes(self.window).expect("the bundled app icon is a valid PNG")
    }
}

fn selected_id() -> egui::Id {
    egui::Id::new("kaleido-app-icon")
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
