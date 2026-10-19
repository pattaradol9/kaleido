//! Apps opened from Finder or Launchpad get a bare `PATH` (`/usr/bin:/bin:...`), so kubeconfig exec
//! plugins such as `gke-gcloud-auth-plugin` and `aws` are not found. This borrows the `PATH` of the
//! user's login shell, the way editors like VS Code do.

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Marks the `PATH` in the shell's output, which may also carry noise from rc files.
const MARK: &str = "__KALEIDO_PATH__";

/// Merges the login shell's `PATH` into this process's. Call before any other thread starts.
pub fn import_login_path() {
    if !cfg!(target_os = "macos") {
        return;
    }
    let Some(shell_path) = login_shell_path() else { return };
    let current = std::env::var("PATH").unwrap_or_default();
    // The shell's entries first, then anything this process already had.
    let mut seen = Vec::new();
    let merged: Vec<&str> = shell_path
        .split(':')
        .chain(current.split(':'))
        .filter(|dir| {
            !dir.is_empty() && !seen.contains(dir) && {
                seen.push(*dir);
                true
            }
        })
        .collect();
    // SAFETY: called from `main` before the runtime or any other thread exists.
    unsafe { std::env::set_var("PATH", merged.join(":")) };
}

fn login_shell_path() -> Option<String> {
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".into());
    let mut child = Command::new(shell)
        .args(["-ilc", &format!("printf '{MARK}%s{MARK}' \"$PATH\"")])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut out = String::new();
        stdout.read_to_string(&mut out).ok().map(|_| out)
    });
    // An rc file that waits for input must not hang start-up.
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
        }
    }
    let out = reader.join().ok()??;
    let rest = out.split_once(MARK)?.1;
    Some(rest.split_once(MARK)?.0.to_string())
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    #[test]
    fn login_shell_path_is_found_from_a_bare_environment() {
        // SAFETY: this test binary runs this single test that touches the environment.
        unsafe { std::env::set_var("PATH", "/usr/bin:/bin") };
        super::import_login_path();
        let path = std::env::var("PATH").unwrap();
        assert!(path.starts_with('/') && path.contains("/usr/bin"), "{path}");
        assert!(path.split(':').count() > 2, "login PATH was not imported: {path}");
    }
}
