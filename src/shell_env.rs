//! Apps opened from Finder, Launchpad or a desktop launcher get a bare `PATH` (`/usr/bin:/bin:...`),
//! so kubeconfig exec plugins such as `gke-gcloud-auth-plugin` and `aws` are not found. This borrows
//! the `PATH` of the user's login shell, the way editors like VS Code do. That includes the folders
//! `mise` puts its tools in, since the shell's rc files activate mise before the `PATH` is read.

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::Duration;

/// Marks the `PATH` in the shell's output, which may also carry noise from rc files.
const MARK: &str = "__KALEIDO_PATH__";

/// Merges the login shell's `PATH` into this process's. Call before any other thread starts.
///
/// The order is: the login shell's entries, what this process already had, then the usual folders
/// that exist on this machine. The last group covers a shell that cannot be run or does not set
/// `PATH` (a desktop session with no `SHELL`, or an rc file that hangs), so tools installed there
/// still resolve.
pub fn import_login_path() {
    let shell_path = login_shell_path().unwrap_or_default();
    let current = std::env::var("PATH").unwrap_or_default();
    let usual = usual_dirs().join(":");
    let merged = merge_paths(&[&shell_path, &current, &usual]);
    // SAFETY: called from `main` before the runtime or any other thread exists.
    unsafe { std::env::set_var("PATH", merged) };
}

/// Joins the `:`-separated lists in order, dropping empty and repeated entries (the first kept).
fn merge_paths(lists: &[&str]) -> String {
    let mut seen = std::collections::HashSet::new();
    lists
        .iter()
        .flat_map(|list| list.split(':'))
        .filter(|dir| !dir.is_empty() && seen.insert(*dir))
        .collect::<Vec<_>>()
        .join(":")
}

/// The folders where CLIs are commonly installed, kept only when they exist here: home-based
/// installers (pip, cargo, go, krew, snap-style links) and Homebrew or system folders.
fn usual_dirs() -> Vec<String> {
    let home = std::env::var("HOME").unwrap_or_default();
    let mut dirs: Vec<String> = [".local/bin", "bin", ".cargo/bin", "go/bin", ".krew/bin"]
        .iter()
        .map(|rel| format!("{home}/{rel}"))
        .collect();
    dirs.extend(
        [
            "/snap/bin",
            "/usr/local/bin",
            "/usr/local/sbin",
            "/opt/homebrew/bin",
            "/opt/homebrew/sbin",
        ]
        .map(String::from),
    );
    dirs.retain(|dir| std::path::Path::new(dir).is_dir());
    dirs
}

/// The `PATH` line from `env` output, which every shell (bash, zsh, fish, sh) prints the same way.
fn path_from_env(env_output: &str) -> Option<String> {
    env_output
        .lines()
        .find_map(|line| line.strip_prefix("PATH="))
        .map(str::to_string)
}

fn login_shell_path() -> Option<String> {
    // The user's shell, else a POSIX shell that every system has.
    let shell = std::env::var("SHELL")
        .ok()
        .filter(|s| !s.is_empty() && std::path::Path::new(s).exists());
    let shell = shell.unwrap_or_else(|| "/bin/sh".into());
    // `env` rather than `$PATH`: fish keeps PATH as a list, which `$PATH` would print space-separated.
    let mut child = login_shell_command(&shell, &format!("printf '{MARK}'; env; printf '{MARK}'"))
        .spawn()
        .ok()?;
    let stdout = child.stdout.take()?;
    // An rc file that waits for input must not hang start-up, and neither may one that leaves a
    // background job holding the shell's stdout open: the output never reaches end-of-file then,
    // so the reader stops at the closing mark instead, and start-up waits for it at most 3 s.
    let out = read_marked(stdout, Duration::from_secs(3));
    let _ = child.kill();
    let _ = child.wait();
    path_from_env(marked(&out?)?)
}

/// An interactive login shell running `script`, with only its stdout connected. On Unix it gets a
/// session of its own, so it has no controlling terminal: an interactive shell otherwise takes the
/// terminal's foreground for job control, and a program that started `kaleido mcp` from that
/// terminal is then suspended with `SIGTTIN` on its next read.
fn login_shell_command(shell: &str, script: &str) -> Command {
    let mut command = Command::new(shell);
    command
        .args(["-ilc", script])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: only the async-signal-safe `setsid` runs between fork and exec.
        unsafe {
            command.pre_exec(|| match libc::setsid() {
                -1 => Err(std::io::Error::last_os_error()),
                _ => Ok(()),
            });
        }
    }
    command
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

#[cfg(all(test, unix))]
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

    #[test]
    fn the_login_shell_cannot_take_the_terminal_from_the_program_that_started_kaleido() {
        let mut child = super::login_shell_command("/bin/sh", "sleep 5").spawn().unwrap();
        let pid = child.id() as libc::pid_t;
        // SAFETY: getsid only reads the process table.
        let session = unsafe { libc::getsid(pid) };
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(
            session, pid,
            "the shell shares our session, so it can reach our controlling terminal"
        );
    }

    #[test]
    fn the_path_line_is_read_from_env_output_whatever_the_shell() {
        let env = "HOME=/home/u\nPATH=/opt/tools/bin:/usr/bin\nSHLVL=1\n";
        assert_eq!(super::path_from_env(env).as_deref(), Some("/opt/tools/bin:/usr/bin"));
        assert_eq!(super::path_from_env("HOME=/home/u\n"), None);
    }

    #[test]
    fn merge_keeps_the_shell_order_and_drops_repeats_and_empties() {
        let merged = super::merge_paths(&["/a:/b::/c", "/b:/d", ""]);
        assert_eq!(merged, "/a:/b:/c:/d");
    }

    #[test]
    fn usual_folders_are_only_added_when_they_exist() {
        for dir in super::usual_dirs() {
            assert!(std::path::Path::new(&dir).is_dir(), "{dir} is not a folder");
        }
    }
}
