//! Load testing with k6: Kaleido's copy of a script and what it needs, trial runs with AI fixes
//! until it passes, checks against the cluster, the run itself with the cluster's figures recorded
//! beside it, and the report made from both. k6 runs on this computer, so its requests take the
//! same road into the cluster as anyone else's. See `docs/load-test.md`.

pub mod analyze;
pub mod fixer;
pub mod k6;
pub mod library;
pub mod preflight;
pub mod record;
pub mod report;
pub mod run;
pub mod session;
pub mod stats;
pub mod verify;

/// Whether a variable of this name is likely to hold a secret: it is typed into a masked field and
/// its value is never written to disk.
pub fn is_secret_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    [
        "token", "secret", "password", "passwd", "pwd", "apikey", "api_key", "auth", "cred", "cookie", "private",
        "session",
    ]
    .iter()
    .any(|part| name.contains(part))
        || name == "key"
        || name.ends_with("_key")
}

#[cfg(test)]
mod tests {
    #[test]
    fn secret_looking_names_are_recognised() {
        for name in ["API_TOKEN", "password", "CLIENT_SECRET", "STRIPE_KEY", "Authorization"] {
            assert!(super::is_secret_name(name), "{name}");
        }
        for name in ["BASE_URL", "VUS", "MONKEY_COUNT", "REGION"] {
            assert!(!super::is_secret_name(name), "{name}");
        }
    }
}
