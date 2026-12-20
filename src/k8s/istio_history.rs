//! Istio upgrade runs, kept on disk so a run can be picked up again after the page is left or the
//! app is closed. A run is saved every time its state changes; each is the settings it was started
//! with, the plan, and how far it got.

use std::path::{Path, PathBuf};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use super::istio::{Config, Planned};

/// What happened to one step of a run.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StepState {
    pub done: bool,
    pub skipped: bool,
    /// Started and not returned yet when the run was saved.
    #[serde(default)]
    pub running: bool,
    pub output: String,
    /// The last failure, while the step is not done.
    pub error: Option<String>,
}

/// One upgrade run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub id: String,
    /// The cluster it runs against (`ClusterEntry::id`).
    pub cluster: String,
    /// When the run started, as an RFC 3339 timestamp.
    pub started: String,
    /// The run this one undoes, when it is a downgrade.
    #[serde(default)]
    pub parent: Option<String>,
    pub config: Config,
    pub planned: Planned,
    /// One entry per step of `planned.steps`, in the same order.
    pub steps: Vec<StepState>,
    #[serde(default)]
    pub cancelled: bool,
    #[serde(default)]
    pub cancel_requested: bool,
}

impl Record {
    pub fn terminal(&self) -> bool {
        self.cancelled || self.finished()
    }
    /// Every step completed; a skipped prerequisite in an older history needs resuming.
    pub fn finished(&self) -> bool {
        self.steps.len() == self.planned.steps.len() && self.steps.iter().all(|s| s.done)
    }

    /// Steps that completed successfully.
    pub fn settled(&self) -> usize {
        self.steps.iter().filter(|s| s.done).count()
    }

    pub fn running(&self) -> bool {
        self.steps.iter().any(|s| s.running)
    }

    pub fn failed(&self) -> bool {
        self.steps.iter().any(|s| !s.done && s.error.is_some())
    }
}

pub fn path() -> PathBuf {
    crate::settings::Settings::dir().join("istio-upgrades.json")
}

/// The saved runs. A missing file has none. A file that can't be read is moved aside, so the next
/// save doesn't overwrite it.
pub fn load_from(path: &Path) -> Vec<Record> {
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    match serde_json::from_slice(&bytes) {
        Ok(records) => records,
        Err(err) => {
            let aside = path.with_extension("json.invalid");
            tracing::warn!(
                "{} is not a list of Istio upgrades ({err}); moved to {}",
                path.display(),
                aside.display()
            );
            let _ = std::fs::rename(path, &aside);
            Vec::new()
        }
    }
}

/// Stores `record` in place of the run with the same id, or adds it. The file is read again first,
/// so runs saved by other open clusters are kept.
pub fn save_to(path: &Path, record: &Record) -> Result<()> {
    let mut all = load_from(path);
    match all.iter_mut().find(|r| r.id == record.id) {
        Some(existing) => *existing = record.clone(),
        None => all.push(record.clone()),
    }
    write(path, &all)
}

/// Forgets the run with `id`, if it is saved.
pub fn remove_from(path: &Path, id: &str) -> Result<()> {
    let mut all = load_from(path);
    let before = all.len();
    all.retain(|r| r.id != id);
    if all.len() == before {
        return Ok(());
    }
    write(path, &all)
}

fn write(path: &Path, all: &[Record]) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let json = serde_json::to_vec_pretty(all)?;
    crate::catalog::write_private(path, &json)
}

pub fn load() -> Vec<Record> {
    load_from(&path())
}

pub fn save(record: &Record) -> Result<()> {
    save_to(&path(), record)
}

pub fn remove(id: &str) -> Result<()> {
    remove_from(&path(), id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(id: &str) -> Record {
        Record {
            id: id.into(),
            cluster: "kube:ctx".into(),
            started: "2026-11-10T04:00:00Z".into(),
            parent: None,
            cancelled: false,
            cancel_requested: false,
            config: Config {
                mode: super::super::istio::Mode::Canary,
                driver: super::super::istio::Driver::Istioctl,
                version: "1.31.4".into(),
                revision: "1-31-4".into(),
                tag: String::new(),
                from: "1-30-4".into(),
                retire_old: true,
                make_default: false,
                namespaces: vec!["shop".into()],
                move_tags: Vec::new(),
                profile: String::new(),
                ingress: None,
                ingress_release: None,
                istioctl_args: String::new(),
                overlay: String::new(),
                cni: false,
            },
            planned: Planned {
                steps: (0..2)
                    .map(|i| super::super::istio::Step {
                        title: format!("Step {i}"),
                        why: String::new(),
                        destructive: false,
                        retires: None,
                        action: super::super::istio::Action::Verify { namespaces: vec![] },
                    })
                    .collect(),
                issues: vec![],
            },
            steps: vec![
                StepState {
                    done: true,
                    ..StepState::default()
                },
                StepState {
                    error: Some("boom".into()),
                    ..StepState::default()
                },
            ],
        }
    }

    #[test]
    fn a_run_is_saved_once_per_id_and_survives_a_reload() {
        let dir = std::env::temp_dir().join(format!("kaleido-history-{}-{}", std::process::id(), id_suffix()));
        let path = dir.join("istio-upgrades.json");
        let mut first = record("a");
        save_to(&path, &first).unwrap();
        save_to(&path, &record("b")).unwrap();
        first.steps[1].done = true;
        first.steps[1].error = None;
        save_to(&path, &first).unwrap();

        let saved = load_from(&path);
        assert_eq!(saved.len(), 2);
        assert_eq!(saved.iter().find(|r| r.id == "a"), Some(&first));
        assert!(saved.iter().find(|r| r.id == "a").unwrap().finished());
        assert!(!saved.iter().find(|r| r.id == "b").unwrap().finished());

        remove_from(&path, "b").unwrap();
        assert_eq!(load_from(&path).len(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn progress_counts_only_successful_steps() {
        let mut r = record("c");
        assert_eq!(
            (r.settled(), r.finished(), r.failed(), r.running(), r.terminal()),
            (1, false, true, false, false)
        );
        r.steps[1].running = true;
        assert!(r.running());
        r.steps[1].running = false;
        r.steps[1].skipped = true;
        assert!(!r.finished(), "a skipped prerequisite must remain resumable");
        assert_eq!(r.settled(), 1);
        r.cancelled = true;
        assert!(r.terminal());
        r.cancelled = false;
        r.steps[1].done = true;
        assert!(r.finished());
        assert!(r.terminal());
    }

    #[test]
    fn invalid_history_file_is_moved_aside_and_missing_remove_is_noop() {
        let dir = std::env::temp_dir().join(format!("kaleido-history-err-{}-{}", std::process::id(), id_suffix()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("istio-upgrades.json");
        std::fs::write(&file, b"{not valid json").unwrap();
        assert!(load_from(&file).is_empty());
        assert!(!file.exists());
        assert!(file.with_extension("json.invalid").exists());

        // Missing file and removing unknown id are harmless.
        assert!(load_from(&file).is_empty());
        save_to(&file, &record("keep")).unwrap();
        remove_from(&file, "missing").unwrap();
        assert_eq!(load_from(&file).len(), 1);
        assert!(path().ends_with("istio-upgrades.json"));
        let _ = std::fs::remove_dir_all(dir);
    }

    fn id_suffix() -> u128 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    }
}
