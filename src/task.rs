//! One-shot background work whose result the UI polls each frame.

use std::future::Future;
use std::sync::{Arc, Mutex};

use eframe::egui;

/// The eventual result of a future spawned on the tokio runtime.
pub struct Task<T> {
    slot: Arc<Mutex<Option<anyhow::Result<T>>>>,
}

impl<T: Send + 'static> Task<T> {
    /// Spawns `future` and repaints the UI once it finishes.
    pub fn spawn<F>(ctx: &egui::Context, future: F) -> Self
    where
        F: Future<Output = anyhow::Result<T>> + Send + 'static,
    {
        let slot = Arc::new(Mutex::new(None));
        let out = slot.clone();
        let ctx = ctx.clone();
        tokio::spawn(async move {
            let result = future.await;
            *out.lock().unwrap() = Some(result);
            ctx.request_repaint();
        });
        Self { slot }
    }

    /// Takes the result if it is ready. Returns `None` while still running and after taking.
    pub fn take(&self) -> Option<anyhow::Result<T>> {
        self.slot.lock().unwrap().take()
    }
}

/// Polls an optional task, clearing it once it yields.
pub fn poll<T: Send + 'static>(task: &mut Option<Task<T>>) -> Option<anyhow::Result<T>> {
    let result = task.as_ref()?.take()?;
    *task = None;
    Some(result)
}
