//! Fitting the interface and the window to the monitor.
//!
//! The OS decides how big a point is. A 4K monitor left at 100% gives apps 3840x2160 points, so
//! everything drawn at a normal size looks tiny on it. Kaleido adds a factor on top of the
//! user's Font size when the monitor offers many more points than a typical desktop, and opens
//! its first window in proportion to the monitor instead of at a fixed size.

use eframe::egui::{self, Vec2};

/// Height in points of the monitor the interface is designed for (a 27" 1440p at 100%). Monitors
/// with more points than this get a larger interface so the content keeps its physical size.
const REFERENCE_HEIGHT: f32 = 1440.0;
/// Ceiling of [`factor`]; beyond it (8K at 100%) the OS scale setting is the right tool.
const MAX_FACTOR: f32 = 2.0;

/// What the first window is made of, before the monitor is known: a size in points that works
/// anywhere. The real size follows once the monitor has been measured, see [`first_window`].
pub const FALLBACK_WINDOW: [f32; 2] = [1440.0, 900.0];
/// The window never opens smaller than this, nor larger than [`MAX_SHARE`] of the monitor.
const MIN_WINDOW: Vec2 = Vec2::new(1440.0, 900.0);
/// The share of the monitor a first window covers.
const WINDOW_SHARE: f32 = 0.7;
const MAX_SHARE: f32 = 0.92;

/// The size of the monitor in the points the OS gives apps (before Kaleido's own zoom), or `None`
/// until the window knows which monitor it is on.
///
/// egui reports the monitor in its own points, which include the zoom, so that is taken back out
/// through the pixel count: physical pixels over the OS scale.
pub fn os_monitor_size(ctx: &egui::Context) -> Option<Vec2> {
    ctx.input(|i| {
        let info = i.viewport();
        let size = info.monitor_size?;
        let native = info.native_pixels_per_point?;
        (native > 0.0 && size.x > 0.0 && size.y > 0.0).then(|| size * i.pixels_per_point() / native)
    })
}

/// How much larger than designed the interface should be on a monitor of `os_size` points: 1 up
/// to a 1440p desktop, growing with the height beyond that. A 4K monitor at 100% gets 1.5, which
/// is what 150% in the OS settings would have given.
pub fn factor(os_size: Vec2) -> f32 {
    let raw = (os_size.y / REFERENCE_HEIGHT).clamp(1.0, MAX_FACTOR);
    // Whole hundredths, so a tiny change in the reported size never rescales the interface.
    (raw * 100.0).round() / 100.0
}

/// The size, in the OS's points, of the window a first run opens on a monitor of `os_size`
/// points: most of the monitor, but never less than [`MIN_WINDOW`] and never beyond the monitor.
pub fn first_window(os_size: Vec2) -> Vec2 {
    let wanted = (os_size * WINDOW_SHARE).max(MIN_WINDOW);
    wanted.min(os_size * MAX_SHARE).floor()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(x: f32, y: f32) -> Vec2 {
        Vec2::new(x, y)
    }

    #[test]
    fn desktops_up_to_1440p_keep_the_designed_size() {
        assert_eq!(factor(v(1920.0, 1080.0)), 1.0);
        assert_eq!(factor(v(2560.0, 1440.0)), 1.0);
        // Ultrawide: width alone says nothing about how big things look.
        assert_eq!(factor(v(5120.0, 1440.0)), 1.0);
    }

    #[test]
    fn a_4k_monitor_left_at_100_percent_is_scaled_up() {
        assert_eq!(factor(v(3840.0, 2160.0)), 1.5);
        assert_eq!(factor(v(3200.0, 1800.0)), 1.25);
    }

    #[test]
    fn a_monitor_the_os_already_scales_is_left_alone() {
        // 4K at 150% and at 200% show up as 2560x1440 and 1920x1080 points.
        assert_eq!(factor(v(2560.0, 1440.0)), 1.0);
        assert_eq!(factor(v(1920.0, 1080.0)), 1.0);
    }

    #[test]
    fn the_factor_has_a_ceiling() {
        assert_eq!(factor(v(7680.0, 4320.0)), MAX_FACTOR);
    }

    #[test]
    fn a_first_window_covers_most_of_a_big_monitor() {
        assert_eq!(first_window(v(3840.0, 2160.0)), v(2688.0, 1512.0));
    }

    #[test]
    fn a_first_window_on_a_small_monitor_stays_inside_it() {
        let size = first_window(v(1366.0, 768.0));
        assert!(size.x <= 1366.0 * MAX_SHARE && size.y <= 768.0 * MAX_SHARE);
        // The fixed default wins where the monitor is roomy enough for it.
        assert_eq!(first_window(v(1920.0, 1080.0)), v(1440.0, 900.0));
    }
}
