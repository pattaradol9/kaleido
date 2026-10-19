//! Terminal sessions: a local shell on a PTY, or a shell inside a pod container via `exec`.
//! Both feed a vt100 parser that the terminal widget renders.

use std::io::{Read, Write};
use std::sync::{Arc, Mutex};

use anyhow::{Context as _, Result};
use eframe::egui;
use futures::SinkExt;
use k8s_openapi::api::core::v1::Pod;
use kube::Api;
use kube::api::{AttachParams, TerminalSize};
use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

use crate::k8s::conn::Connection;

const SCROLLBACK: usize = 10_000;

enum Resizer {
    Pty(Box<dyn MasterPty + Send>),
    Kube(futures::channel::mpsc::Sender<TerminalSize>),
    None,
}

pub struct TermSession {
    pub parser: Arc<Mutex<vt100::Parser>>,
    input: mpsc::UnboundedSender<Vec<u8>>,
    resizer: Mutex<Resizer>,
    /// Set once the process ends, with a short reason.
    pub exited: Arc<Mutex<Option<String>>>,
    size: Mutex<(u16, u16)>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Drop for TermSession {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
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
        if *size == (rows, cols) || rows == 0 || cols == 0 {
            return;
        }
        *size = (rows, cols);
        self.parser.lock().unwrap().screen_mut().set_size(rows, cols);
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
                let mut tx = tx.clone();
                tokio::spawn(async move {
                    let _ = tx
                        .send(TerminalSize {
                            width: cols,
                            height: rows,
                        })
                        .await;
                });
            }
            Resizer::None => {}
        }
    }

    /// Starts a local shell with `KUBECONFIG` pointing at the cluster, like Lens' terminal tab.
    pub fn local(shell: &str, envs: &[(String, String)], ctx: egui::Context) -> Result<Self> {
        let (rows, cols) = (24, 100);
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

        let parser = Arc::new(Mutex::new(vt100::Parser::new(rows, cols, SCROLLBACK)));
        let exited = Arc::new(Mutex::new(None));

        let mut reader = pty.master.try_clone_reader()?;
        let mut writer = pty.master.take_writer()?;
        let (tx, mut rx) = mpsc::unbounded_channel::<Vec<u8>>();

        let out = parser.clone();
        let repaint = ctx.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 {
                    break;
                }
                out.lock().unwrap().process(&buf[..n]);
                repaint.request_repaint();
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
            size: Mutex::new((rows, cols)),
            tasks: Vec::new(),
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
            }));
            s
        })
    }

    fn from_attached(process: &mut kube::api::AttachedProcess, ctx: egui::Context) -> Result<Self> {
        let (rows, cols) = (24, 100);
        let parser = Arc::new(Mutex::new(vt100::Parser::new(rows, cols, SCROLLBACK)));
        let mut stdout = process.stdout().context("exec has no stdout")?;
        let mut stdin = process.stdin().context("exec has no stdin")?;
        let resizer = process.terminal_size().map(Resizer::Kube).unwrap_or(Resizer::None);
        let (tx, mut rx) = mpsc::unbounded_channel::<Vec<u8>>();

        let out = parser.clone();
        let reader = tokio::spawn(async move {
            let mut buf = vec![0u8; 8192];
            while let Ok(n) = stdout.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                out.lock().unwrap().process(&buf[..n]);
                ctx.request_repaint();
            }
        });
        let writer = tokio::spawn(async move {
            while let Some(bytes) = rx.recv().await {
                if stdin.write_all(&bytes).await.is_err() || stdin.flush().await.is_err() {
                    break;
                }
            }
        });
        Ok(Self {
            parser,
            input: tx,
            resizer: Mutex::new(resizer),
            exited: Arc::new(Mutex::new(None)),
            size: Mutex::new((rows, cols)),
            tasks: vec![reader, writer],
        })
    }
}
