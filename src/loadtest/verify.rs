//! Whether a script runs properly: k6 can read it, and one iteration of every scenario finishes
//! with no exception, no failed request and no failed check.

use std::path::Path;

use super::k6::{self, Vars};
use super::run::redact;

/// How many problems of one run are kept.
const MAX_PROBLEMS: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The script can't be read, or threw an exception.
    Script,
    Request,
    Check,
    /// Nothing was sent at all.
    Silent,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Script => "Script error",
            Kind::Request => "Failed request",
            Kind::Check => "Failed check",
            Kind::Silent => "No request",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Problem {
    pub kind: Kind,
    /// What went wrong, without secret values, query strings or this computer's folders.
    pub text: String,
}

#[derive(Debug, Clone, Default)]
pub struct Verification {
    /// The script version that was run.
    pub version: u32,
    pub inspect: Option<k6::Inspect>,
    pub smoke: Option<k6::Smoke>,
    pub problems: Vec<Problem>,
    /// What the script and k6 printed, cleaned like the problems.
    pub log: Vec<String>,
}

impl Verification {
    pub fn passed(&self) -> bool {
        self.inspect.is_some() && self.smoke.is_some() && self.problems.is_empty()
    }

    /// Only answers and checks went wrong, which a script that tests error handling may expect:
    /// the person can accept them.
    pub fn acceptable(&self) -> bool {
        self.smoke.is_some()
            && !self.problems.is_empty()
            && self
                .problems
                .iter()
                .all(|p| matches!(p.kind, Kind::Request | Kind::Check))
    }

    /// The problems without what differs from run to run, so two runs can be compared.
    pub fn fingerprint(&self) -> Vec<(Kind, String)> {
        let mut out: Vec<(Kind, String)> = self
            .problems
            .iter()
            .map(|p| (p.kind, p.text.chars().filter(|c| !c.is_ascii_digit()).collect()))
            .collect();
        out.sort_by(|a, b| a.1.cmp(&b.1));
        out.dedup();
        out
    }
}

/// `text` as it may be shown and sent on: the script's folder, queries and secrets taken out.
pub fn clean(text: &str, folder: &Path, vars: &Vars) -> String {
    let hidden: Vec<String> = vars
        .env
        .iter()
        .filter(|(name, _)| super::is_secret_name(name))
        .chain(&vars.secrets)
        .map(|(_, value)| value.clone())
        .filter(|value| value.len() >= 4)
        .collect();
    let mut text = text.to_string();
    // k6 may name the folder through its real path, such as /private/var for /var on macOS.
    let real = folder.canonicalize().ok();
    for folder in real.iter().map(|p| p.as_path()).chain([folder]) {
        let folder = folder.display().to_string();
        if folder.len() > 1 {
            text = text
                .replace(&format!("file://{folder}/"), "")
                .replace(&format!("{folder}/"), "")
                .replace(&folder, ".");
        }
    }
    redact(&text, &hidden)
}

/// Reads the script and runs one iteration of each scenario. This sends real requests.
pub async fn verify(k6: &Path, entry: &Path, folder: &Path, vars: &Vars, version: u32) -> Verification {
    let mut out = Verification {
        version,
        ..Default::default()
    };
    let problem = |kind, text: &str| Problem {
        kind,
        text: clean(text, folder, vars),
    };
    let inspect = match k6::inspect(k6, entry, vars).await {
        Ok(inspect) => inspect,
        Err(err) => {
            out.problems.push(problem(Kind::Script, &format!("{err:#}")));
            return out;
        }
    };
    let smoke = match k6::smoke(k6, entry, vars, &inspect.scenarios).await {
        Ok(smoke) => smoke,
        Err(err) => {
            out.inspect = Some(inspect);
            out.problems.push(problem(Kind::Script, &format!("{err:#}")));
            return out;
        }
    };
    out.inspect = Some(inspect);
    for (scenario, message) in &smoke.errors {
        out.problems
            .push(problem(Kind::Script, &format!("{scenario}: {message}")));
    }
    for r in smoke.requests.iter().filter(|r| r.failed) {
        let status = if r.status == 0 {
            "no answer".to_string()
        } else {
            format!("status {}", r.status)
        };
        let text = format!("{} {}{} got {status} {}", r.method, r.origin, r.path, r.error);
        out.problems.push(problem(Kind::Request, text.trim_end()));
    }
    for check in &smoke.checks_failed {
        out.problems.push(problem(Kind::Check, check));
    }
    if smoke.requests.is_empty() && !smoke.other_traffic && smoke.errors.is_empty() {
        out.problems.push(problem(
            Kind::Silent,
            "the iteration finished without sending any request",
        ));
    }
    out.problems.truncate(MAX_PROBLEMS);
    out.log = smoke.log.iter().map(|line| clean(line, folder, vars)).collect();
    out.smoke = Some(smoke);
    out
}
