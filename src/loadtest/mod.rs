//! Load testing with k6: static script analysis to discover target routes and which cluster
//! workloads to focus on, preflight checks against the cluster, the run itself with the cluster's
//! figures recorded beside it, and the report made from both. k6 runs on this computer, so its
//! requests take the same road into the cluster as anyone else's. See `docs/load-test.md`.

pub mod analyze;
pub(crate) mod envoy;
pub mod fixer;
pub mod k6;
pub mod k6install;
pub mod library;
pub mod preflight;
pub mod record;
pub mod report;
pub mod run;
pub mod scaling;
pub mod session;
pub mod stats;
mod targets;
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
