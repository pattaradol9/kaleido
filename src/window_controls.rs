//! Moves macOS's own window controls onto Kaleido's titlebar, the way VS Code and other Electron apps
//! do with their `trafficLightPosition`. The buttons stay the system's, so they keep its colours, its
//! grey-out when the window is not focused and its click behaviour; only where they sit is changed.
//!
//! The strip the buttons live in is grown to a fixed height in AppKit's own points, and each button is
//! centred in the view that holds it. Nothing here is derived from egui's layout, so the lights never
//! move once they are placed: the bar is measured against them instead (see [`bar_height`]).
//!
//! Centring needs no coordinate conversion — a view's middle is half its height however it is nested
//! or flipped — which matters because `convertRect:toView:` returns nonsense for a frame set in the
//! same pass.

use std::sync::atomic::{AtomicU32, Ordering};

use objc2::MainThreadMarker;
use objc2_app_kit::{NSAnimationContext, NSApplication, NSWindowButton, NSWindowStyleMask};

/// Height of the strip the window controls are centred in, in AppKit points. This is the system's own
/// titlebar made taller, so the lights have room above and below them.
const STRIP: f64 = crate::ui::size::TITLE_BAR as f64;
/// How far the lights start from the window's left edge. The system's own is 14, which reads as tight
/// against the rounded corner once the bar is the app's own; this leaves a little more air.
const LIGHTS_INSET: f64 = 14.0;

/// How far the lights reach from the window's left edge, so the bar's content can clear them. Zero
/// until the buttons have been measured once.
static LIGHTS_RIGHT: AtomicU32 = AtomicU32::new(0);

/// Where the bar's own content may start, in AppKit points. Until the buttons are measured, this is
/// the width the system lays them out at.
pub fn lights_right() -> f32 {
    match LIGHTS_RIGHT.load(Ordering::Relaxed) {
        0 => 14.0 + 3.0 * 12.0 + 2.0 * 8.0,
        bits => f32::from_bits(bits),
    }
}

/// Height of the titlebar in AppKit points. The bar is that tall on screen, so the lights are centred
/// in it by construction.
pub fn bar_height() -> f32 {
    STRIP as f32
}

/// Daughter of the window's content view: the view holding the window controls.
pub fn place() {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    let Some(window) = app.mainWindow().or_else(|| app.keyWindow()) else {
        return;
    };
    if window.styleMask().contains(NSWindowStyleMask::FullScreen) {
        return;
    }
    let Some(close) = window.standardWindowButton(NSWindowButton::CloseButton) else {
        return;
    };
    // The buttons sit in a view of their own, inside the container the system calls the titlebar. The
    // container is what the system keeps at its own height, and what has to be grown.
    let Some(buttons_view) = (unsafe { close.superview() }) else {
        return;
    };
    let Some(container) = (unsafe { buttons_view.superview() }) else {
        return;
    };

    // Every frame change below happens with animation off: AppKit animates a view's frame by default,
    // which would slide the buttons down into place the first time the window is shown or focused,
    // rather than putting them there.
    NSAnimationContext::beginGrouping();
    NSAnimationContext::currentContext().setDuration(0.0);

    // Grow the container to the strip's height, keeping its top edge where it was: it hangs off the top
    // of the window.
    let mut container_frame = container.frame();
    let container_top = container_frame.origin.y + container_frame.size.height;
    if (container_frame.size.height - STRIP).abs() > f64::EPSILON {
        container_frame.size.height = STRIP;
        container_frame.origin.y = container_top - STRIP;
        container.setFrame(container_frame);
    }
    // The view the buttons hang off fills the container, so centring in either gives the same line.
    let mut view_frame = buttons_view.frame();
    if (view_frame.size.height - container_frame.size.height).abs() > f64::EPSILON {
        view_frame.size.height = container_frame.size.height;
        buttons_view.setFrame(view_frame);
    }

    // Centre each button in the view that holds it and line the group up on the inset. The gaps
    // between the lights are the system's, so only the first button's x is set here.
    let mut right = 0.0_f32;
    let mut left_edge = f64::MAX;
    for button in [
        Some(close.clone()),
        window.standardWindowButton(NSWindowButton::MiniaturizeButton),
        window.standardWindowButton(NSWindowButton::ZoomButton),
    ]
    .into_iter()
    .flatten()
    {
        let Some(parent) = (unsafe { button.superview() }) else {
            continue;
        };
        let mut frame = button.frame();
        let y = (parent.bounds().size.height - frame.size.height) / 2.0;
        left_edge = left_edge.min(frame.origin.x);
        if (frame.origin.y - y).abs() > f64::EPSILON {
            frame.origin.y = y;
            button.setFrame(frame);
        }
        right = right.max((frame.origin.x + frame.size.width) as f32);
    }
    // Shift the whole group so the first light starts at the inset: the system's spacing between them
    // is kept, only the group's place changes.
    if left_edge.is_finite() && (left_edge - LIGHTS_INSET).abs() > f64::EPSILON {
        let shift = LIGHTS_INSET - left_edge;
        for button in [
            Some(close.clone()),
            window.standardWindowButton(NSWindowButton::MiniaturizeButton),
            window.standardWindowButton(NSWindowButton::ZoomButton),
        ]
        .into_iter()
        .flatten()
        {
            let mut frame = button.frame();
            frame.origin.x += shift;
            button.setFrame(frame);
        }
        right += shift as f32;
    }
    LIGHTS_RIGHT.store(right.to_bits(), Ordering::Relaxed);
    NSAnimationContext::endGrouping();
}
