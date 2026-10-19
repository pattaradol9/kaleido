//! Prints `namespace name ready/total status restarts` for every pod, to diff against `kubectl get pods -A`.
use anyhow::{Context as _, Result};
use kaleido::k8s::{conn::Connection, util};

#[tokio::main]
async fn main() -> Result<()> {
    let context = std::env::args().nth(1).context("usage: pods <context>")?;
    let entry = kaleido::catalog::load(&[])
        .clusters
        .into_iter()
        .find(|c| c.context == context)
        .context("no such context")?;
    let conn = Connection::connect(entry, eframe::egui::Context::default()).await?;
    let store = conn.store("Pod").context("pods not served")?;
    while store.read().state != kaleido::k8s::store::StoreState::Ready {
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    for pod in store.list() {
        let s = util::pod_summary(&pod);
        println!(
            "{} {} {}/{} {} {}",
            util::namespace(&pod),
            util::name(&pod),
            s.ready,
            s.total,
            s.status,
            s.restarts
        );
    }
    Ok(())
}
