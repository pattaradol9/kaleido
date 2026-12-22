//! Terminal sessions: a local shell on a PTY, or a shell inside a pod container via `exec`.
//! Both feed a vt100 parser that the terminal widget renders.

use std::io::{Read, Write};
use std::num::NonZeroU16;
use std::sync::{Arc, Mutex};

use anyhow::{Context as _, Result};
use eframe::egui;
use futures::SinkExt;
use k8s_openapi::api::core::v1::Pod;
use kube::Api;
use kube::api::{AttachParams, TerminalSize};
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

use crate::k8s::conn::Connection;
use crate::task::Looked;

const INITIAL_ROWS: NonZeroU16 = NonZeroU16::new(24).unwrap();
const INITIAL_COLS: NonZeroU16 = NonZeroU16::new(100).unwrap();
const SCROLLBACK: usize = 5_000;

/// Feeds what the program printed to the screen model. The bytes are whatever the program sends;
/// should vt100 panic on some sequence, the screen starts afresh instead. Left alone, the panic
/// would poison the lock, and the next frame that draws the terminal would take the app down.
fn feed(parser: &Mutex<vt100::Parser>, bytes: &[u8]) {
    let mut parser = parser.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let fed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| parser.process(bytes)));
    if fed.is_err() {
        tracing::warn!("the terminal screen could not follow the output; it was reset");
        let (rows, cols) = parser.screen().size();
        *parser = vt100::Parser::new(rows, cols, SCROLLBACK);
    }
}

enum Resizer {
    Pty(Box<dyn MasterPty + Send>),
    /// The latest size for the pod's terminal, which one task sends on in order (see
    /// [`TermSession::from_attached`]).
    Kube(tokio::sync::watch::Sender<(u16, u16)>),
    None,
}

pub struct TermSession {
    pub parser: Arc<Mutex<vt100::Parser>>,
    input: mpsc::UnboundedSender<Vec<u8>>,
    resizer: Mutex<Resizer>,
    /// Set once the process ends, with a short reason.
    pub exited: Arc<Mutex<Option<String>>>,
    looked: Arc<Looked>,
    size: Mutex<(u16, u16)>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
    /// Hangs up a local shell. Dropping our end of the PTY isn't enough to do that: the reader
    /// thread holds a copy of it until the shell ends, so the shell, and whatever it runs, would
    /// outlive its tab.
    killer: Option<Box<dyn ChildKiller + Send + Sync>>,
}

impl Drop for TermSession {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
        // A shell that already ended has been reaped, and its pid may belong to someone else now.
        if let Some(mut killer) = self.killer.take()
            && self.exited.lock().unwrap().is_none()
        {
            // SIGHUP, as when a terminal window closes: the shell passes it on to its jobs, and
            // the foreground command gets it from the kernel when the shell goes.
            let _ = killer.kill();
        }
    }
}

impl TermSession {
    pub fn write(&self, bytes: &[u8]) {
        let _ = self.input.send(bytes.to_vec());
    }

    /// Resizes both the local screen model and the remote process's terminal.
    pub fn resize(&self, rows: u16, cols: u16) {
        let mut size = self.size.lock().unwrap();
        let (Some(height), Some(width)) = (NonZeroU16::new(rows), NonZeroU16::new(cols)) else {
            return;
        };
        if *size == (rows, cols) {
            return;
        }
        *size = (rows, cols);
        self.parser.lock().unwrap().set_size(height, width);
        match &mut *self.resizer.lock().unwrap() {
            Resizer::Pty(master) => {
                let _ = master.resize(PtySize {
                    rows,
                    cols,
                    pixel_width: 0,
                    pixel_height: 0,
                });
            }
            Resizer::Kube(tx) => {
                let _ = tx.send((rows, cols));
            }
            Resizer::None => {}
        }
    }

    /// Call before drawing the screen, so that new output redraws the window.
    pub fn look(&self) {
        self.looked.look();
    }

    /// Starts a local shell with `KUBECONFIG` pointing at the cluster, like Lens' terminal tab.
    pub fn local(shell: &str, envs: &[(String, String)], ctx: egui::Context) -> Result<Self> {
        let (rows, cols) = (INITIAL_ROWS.get(), INITIAL_COLS.get());
        let pty = native_pty_system().openpty(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        })?;
        let mut cmd = CommandBuilder::new(shell);
        if let Some(home) = dirs::home_dir() {
            cmd.cwd(home);
        }
        cmd.env("TERM", "xterm-256color");
        for (k, v) in envs {
            cmd.env(k, v);
        }
        let mut child = pty
            .slave
            .spawn_command(cmd)
            .with_context(|| format!("starting {shell}"))?;
        drop(pty.slave);
        let killer = child.clone_killer();

        let parser = Arc::new(Mutex::new(vt100::Parser::new(INITIAL_ROWS, INITIAL_COLS, SCROLLBACK)));
        let exited = Arc::new(Mutex::new(None));

        let mut reader = pty.master.try_clone_reader()?;
        let mut writer = pty.master.take_writer()?;
        let (tx, mut rx) = mpsc::unbounded_channel::<Vec<u8>>();

        let out = parser.clone();
        let repaint = ctx.clone();
        let looked = Arc::new(Looked::default());
        let seen = looked.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 {
                    break;
                }
                feed(&out, &buf[..n]);
                if seen.take() {
                    repaint.request_repaint();
                }
            }
        });
        std::thread::spawn(move || {
            while let Some(bytes) = rx.blocking_recv() {
                if writer.write_all(&bytes).and_then(|()| writer.flush()).is_err() {
                    break;
                }
            }
        });
        let done = exited.clone();
        std::thread::spawn(move || {
            let status = child.wait();
            *done.lock().unwrap() = Some(match status {
                Ok(s) => format!("exited with code {}", s.exit_code()),
                Err(e) => e.to_string(),
            });
            ctx.request_repaint();
        });

        Ok(Self {
            parser,
            input: tx,
            resizer: Mutex::new(Resizer::Pty(pty.master)),
            exited,
            looked,
            size: Mutex::new((rows, cols)),
            tasks: Vec::new(),
            killer: Some(killer),
        })
    }

    /// Opens an interactive shell in a pod container, trying bash, then ash, then sh.
    pub async fn pod_exec(
        conn: Arc<Connection>,
        namespace: String,
        pod: String,
        container: String,
        ctx: egui::Context,
    ) -> Result<Self> {
        let api: Api<Pod> = Api::namespaced(conn.client.clone(), &namespace);
        let params = AttachParams {
            container: Some(container).filter(|c| !c.is_empty()),
            stdin: true,
            stdout: true,
            // With a TTY the server merges stderr into stdout and rejects a separate stream.
            stderr: false,
            tty: true,
            ..Default::default()
        };
        // Prefer bash, as Lens does, without printing "bash: not found" on minimal images.
        let command = [
            "sh",
            "-c",
            "clear; command -v bash >/dev/null 2>&1 && exec bash || exec sh",
        ];
        let mut process = api.exec(&pod, command, &params).await?;
        let repaint = ctx.clone();
        Self::from_attached(&mut process, ctx).map(|mut s| {
            let exited = s.exited.clone();
            let status = process.take_status();
            s.tasks.push(tokio::spawn(async move {
                let reason = match status {
                    Some(status) => match status.await {
                        Some(st) if st.status.as_deref() == Some("Success") => "session ended".to_string(),
                        Some(st) => st.message.unwrap_or_else(|| "session ended".into()),
                        None => "session ended".into(),
                    },
                    None => "session ended".into(),
                };
                // Keep the process (and its websocket) alive until the remote side is done.
                let _ = process.join().await;
                *exited.lock().unwrap() = Some(reason);
                // Nothing else is drawn when a shell ends: say so now, not at the next repaint.
                repaint.request_repaint();
            }));
            s
        })
    }

    #[cfg(test)]
    fn exited(&self) -> Option<String> {
        self.exited.lock().unwrap().clone()
    }

    fn from_attached(process: &mut kube::api::AttachedProcess, ctx: egui::Context) -> Result<Self> {
        let (rows, cols) = (INITIAL_ROWS.get(), INITIAL_COLS.get());
        let parser = Arc::new(Mutex::new(vt100::Parser::new(INITIAL_ROWS, INITIAL_COLS, SCROLLBACK)));
        let mut stdout = process.stdout().context("exec has no stdout")?;
        let mut stdin = process.stdin().context("exec has no stdin")?;
        let mut tasks = Vec::new();
        let resizer = match process.terminal_size() {
            Some(mut sizes) => {
                // One task sends the sizes, so they arrive in order and the last one wins when the
                // window is dragged faster than they can be sent. It starts with the size the
                // screen model has: until told, the pod's terminal has none, and full-screen
                // programs draw for a 0 x 0 screen.
                let (latest, mut changes) = tokio::sync::watch::channel((rows, cols));
                tasks.push(tokio::spawn(async move {
                    loop {
                        let (height, width) = *changes.borrow_and_update();
                        if sizes.send(TerminalSize { width, height }).await.is_err() {
                            break;
                        }
                        if changes.changed().await.is_err() {
                            break;
                        }
                    }
                }));
                Resizer::Kube(latest)
            }
            None => Resizer::None,
        };
        let (tx, mut rx) = mpsc::unbounded_channel::<Vec<u8>>();

        let out = parser.clone();
        let looked = Arc::new(Looked::default());
        let seen = looked.clone();
        let reader = tokio::spawn(async move {
            let mut buf = vec![0u8; 8192];
            while let Ok(n) = stdout.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                feed(&out, &buf[..n]);
                if seen.take() {
                    ctx.request_repaint();
                }
            }
        });
        let writer = tokio::spawn(async move {
            while let Some(bytes) = rx.recv().await {
                if stdin.write_all(&bytes).await.is_err() || stdin.flush().await.is_err() {
                    break;
                }
            }
        });
        tasks.extend([reader, writer]);
        Ok(Self {
            parser,
            input: tx,
            resizer: Mutex::new(resizer),
            exited: Arc::new(Mutex::new(None)),
            looked,
            size: Mutex::new((rows, cols)),
            tasks,
            // Aborting the tasks closes the exec websocket, which ends the remote shell.
            killer: None,
        })
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn alive(pid: &str) -> bool {
        std::process::Command::new("kill")
            .args(["-0", pid])
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    #[test]
    fn output_nobody_draws_asks_for_no_more_frames() {
        let ctx = egui::Context::default();
        let session = TermSession::local("/bin/sh", &[], ctx.clone()).unwrap();
        let shows = |text: &str| session.parser.lock().unwrap().screen().contents().contains(text);
        // Lets the output finish arriving, then draws until egui has nothing left to repaint.
        let settle = || {
            std::thread::sleep(Duration::from_millis(300));
            for _ in 0..3 {
                ctx.begin_pass(egui::RawInput::default());
                ctx.end_pass().textures_delta.clear();
            }
        };
        session.write(b"echo one-$((1+1))\n");
        wait_for("the first output", || shows("one-2"));
        settle();
        session.write(b"echo two-$((1+1))\n");
        wait_for("more output", || shows("two-2"));
        std::thread::sleep(Duration::from_millis(300));
        assert!(!ctx.has_requested_repaint(), "nothing drew the screen since");
        session.look();
        session.write(b"echo three-$((1+1))\n");
        wait_for("a frame for output after a draw", || ctx.has_requested_repaint());
    }

    #[test]
    fn closing_a_local_terminal_ends_what_runs_in_it() {
        let dir = std::env::temp_dir().join(format!("kaleido-term-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pid_file = dir.join("pid");
        let session = TermSession::local("/bin/sh", &[], egui::Context::default()).unwrap();
        // A long-running command in the foreground, as a port-forward would be.
        // The inner shell writes its pid, then becomes the command.
        session.write(format!("sh -c 'echo $$ > {}; exec sleep 300'\n", pid_file.display()).as_bytes());
        wait_for("the command to start", || {
            std::fs::read_to_string(&pid_file).is_ok_and(|s| s.ends_with('\n'))
        });
        let pid = std::fs::read_to_string(&pid_file).unwrap().trim().to_string();
        assert!(alive(&pid));
        drop(session);
        wait_for("the command to end", || !alive(&pid));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_shell_that_exits_reports_it() {
        let session = TermSession::local("/bin/sh", &[], egui::Context::default()).unwrap();
        session.write(b"exit 3\n");
        wait_for("the shell to exit", || session.exited().is_some());
        assert_eq!(session.exited().unwrap(), "exited with code 3");
    }
}
