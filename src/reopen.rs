//! macOS: a click on the Dock icon brings the app to the front, and with the window hidden in the
//! tray that is the only signal there is. winit does not report it, so listen for activation.

use std::sync::atomic::{AtomicBool, Ordering};

use block2::RcBlock;
use objc2_app_kit::NSApplicationDidBecomeActiveNotification;
use objc2_foundation::{NSNotification, NSNotificationCenter};

static ACTIVATED: AtomicBool = AtomicBool::new(false);

/// Starts listening; every activation also wakes the UI so the window can be shown.
pub fn watch(ctx: &eframe::egui::Context) {
    let ctx = ctx.clone();
    let block = RcBlock::new(move |_: std::ptr::NonNull<NSNotification>| {
        ACTIVATED.store(true, Ordering::SeqCst);
        ctx.request_repaint();
    });
    // The observer lives as long as the process.
    unsafe {
        let observer = NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
            Some(NSApplicationDidBecomeActiveNotification),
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
