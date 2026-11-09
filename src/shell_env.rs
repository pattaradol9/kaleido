//! Apps opened from Finder or Launchpad get a bare `PATH` (`/usr/bin:/bin:...`), so kubeconfig exec
//! plugins such as `gke-gcloud-auth-plugin` and `aws` are not found. This borrows the `PATH` of the
//! user's login shell, the way editors like VS Code do.

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::Duration;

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
    let stdout = child.stdout.take()?;
    // An rc file that waits for input must not hang start-up, and neither may one that leaves a
    // background job holding the shell's stdout open: the output never reaches end-of-file then,
    // so the reader stops at the closing mark instead, and start-up waits for it at most 3 s.
    let out = read_marked(stdout, Duration::from_secs(3));
    let _ = child.kill();
    let _ = child.wait();
    marked(&out?).map(str::to_string)
}

/// Reads `source` on a thread until it holds the `PATH` between two marks, ends, or `timeout`
/// passes, and returns what was read by then (`None` on timeout).
fn read_marked(mut source: impl Read + Send + 'static, timeout: Duration) -> Option<String> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut out = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            match source.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    out.extend_from_slice(&buf[..n]);
                    if marked(&String::from_utf8_lossy(&out)).is_some() {
                        break;
                    }
                }
            }
        }
        let _ = tx.send(String::from_utf8_lossy(&out).into_owned());
    });
    rx.recv_timeout(timeout).ok()
}

/// The text between the first two marks.
fn marked(out: &str) -> Option<&str> {
    Some(out.split_once(MARK)?.1.split_once(MARK)?.0)
}

#[cfg(test)]
mod reading {
    use super::*;

    /// Output that is complete but never ends, like a pipe a background job keeps open.
    struct HeldOpen(Option<Vec<u8>>);

    impl Read for HeldOpen {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            match self.0.take() {
                Some(bytes) => {
                    buf[..bytes.len()].copy_from_slice(&bytes);
                    Ok(bytes.len())
                }
                None => {
                    std::thread::sleep(Duration::from_secs(60));
                    Ok(0)
                }
            }
        }
    }

    #[test]
    fn a_stdout_held_open_by_a_background_job_does_not_hang_start_up() {
        let output = format!("motd noise\n{MARK}/opt/homebrew/bin:/usr/bin{MARK}");
        let started = std::time::Instant::now();
        let out = read_marked(HeldOpen(Some(output.into_bytes())), Duration::from_secs(5)).unwrap();
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!(marked(&out), Some("/opt/homebrew/bin:/usr/bin"));
    }

    #[test]
    fn output_without_the_marks_gives_no_path() {
        let out = read_marked(std::io::Cursor::new(b"no marks here".to_vec()), Duration::from_secs(5)).unwrap();
        assert_eq!(marked(&out), None);
    }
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
