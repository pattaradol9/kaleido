//! Running a script, having it fixed, and running it again until it passes, or until only a
//! person can take it further.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use eframe::egui;

use super::fixer::{self, Masked};
use super::k6::Vars;
use super::library::{Author, Library, Script};
use super::verify::{self, Verification};
use super::{analyze, is_secret_name};

/// How many fixes are tried before the person is asked to look.
pub const MAX_FIXES: usize = 5;

/// Asks the AI: `(system prompt, question)` to its answer.
pub type Asker = Arc<dyn Fn(String, String) -> Pin<Box<dyn Future<Output = Result<String>> + Send>> + Send + Sync>;

/// A change the AI proposed, not applied yet.
#[derive(Debug, Clone)]
pub struct Proposal {
    /// The version it was made against.
    pub base: u32,
    pub diagnosis: String,
    pub files: BTreeMap<String, String>,
    /// Why it was held; empty when the person asked to see every change.
    pub risks: Vec<String>,
}

/// One trial run, and what was done about it.
#[derive(Debug, Clone, Default)]
pub struct Attempt {
    pub verification: Verification,
    /// What the AI made of it.
    pub diagnosis: String,
    /// The version its change became, once applied.
    pub fixed_as: Option<u32>,
    /// Why its change could not be used.
    pub note: String,
}

/// What a session is doing, shared with the page.
#[derive(Debug, Default)]
pub struct Progress {
    pub attempts: Vec<Attempt>,
    /// What is happening right now; empty when nothing is.
    pub doing: String,
}

/// How a session ended.
#[derive(Debug, Clone)]
pub enum Outcome {
    Passed,
    /// The trial run found problems and no fix was asked for.
    Failed,
    /// Values only the person has.
    NeedsInput {
        why: String,
        names: Vec<(String, String)>,
    },
    /// A change to look at before it is applied.
    Approval(Box<Proposal>),
    /// No further progress.
    Stuck(String),
}

pub struct Session {
    pub library: Library,
    pub script: String,
    pub k6: PathBuf,
    pub vars: Vars,
    /// `None` runs the trial only.
    pub asker: Option<Asker>,
    /// Show every change before applying it, not only the risky ones.
    pub ask_every: bool,
    pub progress: Arc<Mutex<Progress>>,
    pub ctx: egui::Context,
}

impl Session {
    fn doing(&self, text: impl Into<String>) {
        self.progress.lock().unwrap().doing = text.into();
        self.ctx.request_repaint();
    }

    /// Runs until the script passes or a person is needed. Dropping the future stops it.
    pub async fn run(self) -> Result<Outcome> {
        let outcome = self.drive().await;
        self.doing("");
        outcome
    }

    async fn drive(&self) -> Result<Outcome> {
        let mut fixes = 0;
        loop {
            let mut script = self.library.load(&self.script)?;
            let sources = self.library.sources(&script)?;
            let needs = analyze::analyze(&sources);
            // Without its values the script can only fail, and a fix would work around them.
            let missing = needs.missing(&self.vars.env, &self.vars.secrets);
            if !missing.is_empty() {
                return Ok(Outcome::NeedsInput {
                    why: "The script reads these values and none was given.".into(),
                    names: missing.into_iter().map(|n| (n, String::new())).collect(),
                });
            }
            if !script.missing.is_empty() {
                return Ok(Outcome::Stuck(format!(
                    "Files the script asks for were not found: {}. Add them in Setup.",
                    script.missing.iter().cloned().collect::<Vec<_>>().join(", ")
                )));
            }

            self.doing(format!("Running one iteration of version {}…", script.current));
            let folder = self.library.work(&script)?;
            let found = verify::verify(
                &self.k6,
                &self.library.entry(&script)?,
                &folder,
                &self.vars,
                script.current,
            )
            .await;
            let passed = found.passed();
            let same_again = {
                let mut progress = self.progress.lock().unwrap();
                // Two fixes in a row that leave the very same problems are going nowhere.
                let recent: Vec<_> = progress
                    .attempts
                    .iter()
                    .rev()
                    .take_while(|a| a.fixed_as.is_some())
                    .take(2)
                    .map(|a| a.verification.fingerprint())
                    .collect();
                let same = recent.len() == 2 && recent.iter().all(|f| *f == found.fingerprint());
                progress.attempts.push(Attempt {
                    verification: found.clone(),
                    ..Default::default()
                });
                same
            };
            if passed {
                script.verified = Some(script.current);
                self.library.save(&script)?;
                return Ok(Outcome::Passed);
            }
            let Some(asker) = &self.asker else {
                return Ok(Outcome::Failed);
            };
            if same_again {
                return Ok(Outcome::Stuck(
                    "The same problem remains after two changes. Look at it yourself, or undo them.".into(),
                ));
            }
            // A change that did not apply is worth asking again about; each try counts.
            loop {
                if fixes >= MAX_FIXES {
                    return Ok(Outcome::Stuck(format!(
                        "Still failing after {MAX_FIXES} attempts to fix it."
                    )));
                }
                fixes += 1;
                self.doing(format!("Asking AI for fix {fixes} of at most {MAX_FIXES}…"));
                match self.fix(asker, &script, &sources, &found).await? {
                    Step::Applied => break,
                    Step::Retry => continue,
                    Step::Done(outcome) => return Ok(outcome),
                }
            }
        }
    }

    async fn fix(
        &self,
        asker: &Asker,
        script: &Script,
        sources: &BTreeMap<String, String>,
        found: &Verification,
    ) -> Result<Step> {
        let hidden: Vec<String> = self
            .vars
            .env
            .iter()
            .filter(|(name, _)| is_secret_name(name))
            .chain(&self.vars.secrets)
            .map(|(_, value)| value.clone())
            .collect();
        let masked = Masked::new(sources, &hidden);
        let given: BTreeSet<String> = self
            .vars
            .env
            .iter()
            .chain(&self.vars.secrets)
            .filter(|(_, v)| !v.is_empty())
            .map(|(n, _)| n.clone())
            .collect();
        let earlier: Vec<String> = self
            .progress
            .lock()
            .unwrap()
            .attempts
            .iter()
            .filter(|a| !a.diagnosis.is_empty())
            .map(|a| match a.note.as_str() {
                "" => a.diagnosis.clone(),
                note => format!("{} (not applied: {note})", a.diagnosis),
            })
            .collect();
        let question = fixer::question(
            &masked,
            &script.entry,
            &analyze::analyze(sources),
            &given,
            &found.problems,
            &found.log,
            &earlier,
        )?;
        let answer = asker(fixer::SYSTEM.to_string(), question).await?;
        let record = |diagnosis: &str, note: &str, fixed_as: Option<u32>| {
            let mut progress = self.progress.lock().unwrap();
            if let Some(last) = progress.attempts.last_mut() {
                last.diagnosis = diagnosis.to_string();
                last.note = note.to_string();
                last.fixed_as = fixed_as;
            }
            self.ctx.request_repaint();
        };
        let reply = match fixer::parse(&answer) {
            Ok(reply) => reply,
            Err(err) => {
                record("The answer could not be read.", &format!("{err:#}"), None);
                return Ok(Step::Retry);
            }
        };
        let diagnosis = masked.restore(&reply.diagnosis);
        Ok(match reply.action {
            fixer::Action::NeedInput => {
                record(&diagnosis, "", None);
                Step::Done(Outcome::NeedsInput {
                    why: diagnosis,
                    names: reply.needs.into_iter().map(|w| (w.name, w.why)).collect(),
                })
            }
            fixer::Action::CannotFix => {
                record(&diagnosis, "", None);
                Step::Done(Outcome::Stuck(diagnosis))
            }
            fixer::Action::Edit => match fixer::apply(sources, &masked, &reply.edits) {
                Err(err) => {
                    record(&diagnosis, &format!("{err:#}"), None);
                    Step::Retry
                }
                Ok(files) => {
                    let risks = fixer::risks(sources, &files);
                    if self.ask_every || !risks.is_empty() {
                        record(&diagnosis, "", None);
                        Step::Done(Outcome::Approval(Box::new(Proposal {
                            base: script.current,
                            diagnosis,
                            files,
                            risks,
                        })))
                    } else {
                        let mut script = self.library.load(&script.id)?;
                        self.library
                            .change(&mut script, &files, Author::Ai, diagnosis.clone())?;
                        record(&diagnosis, "", Some(script.current));
                        Step::Applied
                    }
                }
            },
        })
    }
}

enum Step {
    Applied,
    Retry,
    Done(Outcome),
}

/// Applies a proposal the person approved.
pub fn accept(library: &Library, id: &str, proposal: &Proposal, progress: &Mutex<Progress>) -> Result<Script> {
    let mut script = library.load(id)?;
    anyhow::ensure!(
        script.current == proposal.base,
        "the script changed since this was proposed"
    );
    library.change(&mut script, &proposal.files, Author::Ai, proposal.diagnosis.clone())?;
    if let Some(last) = progress.lock().unwrap().attempts.last_mut() {
        last.fixed_as = Some(script.current);
    }
    Ok(script)
}
