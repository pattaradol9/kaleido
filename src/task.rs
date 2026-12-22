//! One-shot background work whose result the UI polls each frame.

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use eframe::egui;
use futures::FutureExt;

/// Whether a live source (a terminal, a log) was drawn since it last asked for a frame. One that
/// nothing on screen shows, such as a background tab, goes on filling without redrawing the window.
pub struct Looked(AtomicBool);

impl Default for Looked {
    fn default() -> Self {
        Self(AtomicBool::new(true))
    }
}

impl Looked {
    /// Called by the drawing code before it reads the source.
    pub fn look(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    /// Called by the source after it changed: whether to ask for a frame.
    pub fn take(&self) -> bool {
        self.0.swap(false, Ordering::Relaxed)
    }
}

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
            // A panic must complete the slot too, otherwise the UI spins forever.
            let result = std::panic::AssertUnwindSafe(future)
                .catch_unwind()
                .await
                .unwrap_or_else(|_| Err(anyhow::anyhow!("background task panicked")));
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

#[cfg(test)]
mod tests {
    use super::*;

    async fn finish<T: Send + 'static>(task: Task<T>) -> anyhow::Result<T> {
        let mut task = Some(task);
        let result = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if let Some(result) = poll(&mut task) {
                    break result;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the task must finish");
        assert!(task.is_none());
        result
    }

    #[tokio::test]
    async fn completion_and_errors_clear_the_task() {
        let ctx = egui::Context::default();
        assert_eq!(finish(Task::spawn(&ctx, async { Ok(42) })).await.unwrap(), 42);
        let result = finish(Task::<()>::spawn(&ctx, async { anyhow::bail!("failed") })).await;
        assert_eq!(result.unwrap_err().to_string(), "failed");
    }

    #[tokio::test]
    async fn a_panic_returns_an_error_instead_of_leaving_the_task_pending() {
        let task = Task::<()>::spawn(&egui::Context::default(), async { panic!("test panic") });
        assert_eq!(finish(task).await.unwrap_err().to_string(), "background task panicked");
    }
}
