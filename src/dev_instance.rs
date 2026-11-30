//! Coordinates development desktop instances without signalling unrelated processes.

use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use fs2::FileExt;

const WAIT_LIMIT: Duration = Duration::from_secs(15);
const POLL_INTERVAL: Duration = Duration::from_millis(100);

/// Holds the instance lock until the application and its runtime have shut down.
pub struct DevInstance {
    _owner: File,
    request: PathBuf,
}

fn open_lock(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
        .open(path)
        .with_context(|| format!("opening {}", path.display()))
}

fn is_contended(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::WouldBlock
        || err
            .raw_os_error()
            .is_some_and(|code| Some(code) == fs2::lock_contended_error().raw_os_error())
}

fn remove_request(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err).with_context(|| format!("removing {}", path.display())),
    }
}

impl DevInstance {
    pub fn acquire() -> Result<Self> {
        Self::acquire_in(&crate::settings::Settings::dir())
    }

    fn acquire_in(dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        let startup = open_lock(&dir.join("dev-startup.lock"))?;
        FileExt::lock_exclusive(&startup).context("locking development startup")?;
        let owner = open_lock(&dir.join("dev-instance.lock"))?;
        let request = dir.join("dev-instance.quit");
        match FileExt::try_lock_exclusive(&owner) {
            Ok(()) => {}
            Err(err) if is_contended(&err) => {
                File::create(&request).with_context(|| format!("creating {}", request.display()))?;
                let deadline = Instant::now() + WAIT_LIMIT;
                loop {
                    match FileExt::try_lock_exclusive(&owner) {
                        Ok(()) => break,
                        Err(err) if is_contended(&err) => {
                            if Instant::now() >= deadline {
                                remove_request(&request)?;
                                anyhow::bail!(
                                    "previous development instance did not shut down within {} seconds",
                                    WAIT_LIMIT.as_secs()
                                );
                            }
                            std::thread::sleep(POLL_INTERVAL);
                        }
                        Err(err) => {
                            remove_request(&request)?;
                            return Err(err).context("locking development instance");
                        }
                    }
                }
            }
            Err(err) => return Err(err).context("locking development instance"),
        }
        remove_request(&request)?;
        drop(startup);
        Ok(Self { _owner: owner, request })
    }

    pub fn request_path(&self) -> PathBuf {
        self.request.clone()
    }
}

/// Wakes the app once another instance asks it to quit. A thread looks for the request, rather
/// than the app on a timer: every look of the app's would draw a whole frame.
pub fn wake_on_request(request: &Path, wake: impl Fn() + Send + 'static) {
    let request = request.to_owned();
    std::thread::spawn(move || {
        loop {
            if request.exists() {
                wake();
            }
            std::thread::sleep(POLL_INTERVAL * 2);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn stale_request_is_removed_before_starting() {
        let dir = tempfile::tempdir().unwrap();
        let request = dir.path().join("dev-instance.quit");
        File::create(&request).unwrap();
        let _instance = DevInstance::acquire_in(dir.path()).unwrap();
        assert!(!request.exists());
    }

    #[test]
    fn a_request_wakes_the_app() {
        let dir = tempfile::tempdir().unwrap();
        let request = dir.path().join("dev-instance.quit");
        let (sender, receiver) = mpsc::channel();
        wake_on_request(&request, move || {
            let _ = sender.send(());
        });
        assert!(
            receiver.recv_timeout(POLL_INTERVAL * 4).is_err(),
            "nothing was asked yet"
        );
        File::create(&request).unwrap();
        receiver.recv_timeout(Duration::from_secs(5)).unwrap();
    }

    #[test]
    fn replacement_waits_for_owner_to_release_lock() {
        let dir = tempfile::tempdir().unwrap();
        let first = DevInstance::acquire_in(dir.path()).unwrap();
        let request = first.request_path();
        let path = dir.path().to_owned();
        let (sender, receiver) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            let instance = DevInstance::acquire_in(&path).unwrap();
            sender.send(()).unwrap();
            instance
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while !request.exists() && Instant::now() < deadline {
            std::thread::sleep(POLL_INTERVAL);
        }
        assert!(request.exists());
        assert!(receiver.try_recv().is_err());
        drop(first);
        receiver.recv_timeout(Duration::from_secs(5)).unwrap();
        let _second = thread.join().unwrap();
        assert!(!request.exists());
    }
}
