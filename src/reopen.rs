//! macOS notifications for reopening from the Dock and restoring a minimized window.

use std::sync::atomic::{AtomicBool, Ordering};

use block2::RcBlock;
use objc2_app_kit::{NSApplicationDidBecomeActiveNotification, NSWindowDidDeminiaturizeNotification};
use objc2_foundation::{NSNotification, NSNotificationCenter, NSString};

static ACTIVATED: AtomicBool = AtomicBool::new(false);
static RESTORED: AtomicBool = AtomicBool::new(false);

/// Starts listening and wakes the event loop when the Dock brings the window back.
pub fn watch(ctx: &eframe::egui::Context) {
    unsafe {
        observe(ctx, NSApplicationDidBecomeActiveNotification, &ACTIVATED);
        observe(ctx, NSWindowDidDeminiaturizeNotification, &RESTORED);
    }
}

fn observe(ctx: &eframe::egui::Context, name: &NSString, pending: &'static AtomicBool) {
    let ctx = ctx.clone();
    let block = RcBlock::new(move |_: std::ptr::NonNull<NSNotification>| {
        pending.store(true, Ordering::SeqCst);
        ctx.request_repaint();
    });
    // The observer lives as long as the process.
    unsafe {
        let observer = NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
            Some(name),
            None,
            None,
            &block,
        );
        std::mem::forget(observer);
    }
}

/// Whether the app was activated since the last call.
pub fn take_activation() -> bool {
    ACTIVATED.swap(false, Ordering::SeqCst)
}

pub fn take_restore() -> bool {
    RESTORED.swap(false, Ordering::SeqCst)
}
