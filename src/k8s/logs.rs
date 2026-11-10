//! Streams pod container logs into a bounded buffer the log view renders.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use eframe::egui;
use futures::{AsyncBufRead, AsyncBufReadExt, Stream, StreamExt};
use k8s_openapi::api::core::v1::Pod;
use kube::Api;
use kube::api::LogParams;
use tokio::task::JoinHandle;

use super::conn::Connection;

/// Lines kept in memory per log tab.
const MAX_LINES: usize = 50_000;

#[derive(Debug, Clone, PartialEq)]
pub struct LogQuery {
    pub namespace: String,
    pub pod: String,
    pub container: String,
    pub tail_lines: i64,
    pub timestamps: bool,
    pub previous: bool,
    pub follow: bool,
}

#[derive(Default)]
pub struct LogBuffer {
    pub lines: VecDeque<String>,
    pub error: Option<String>,
    pub finished: bool,
    pub revision: u64,
}

pub struct LogStream {
    pub buffer: Arc<Mutex<LogBuffer>>,
    task: JoinHandle<()>,
}

impl Drop for LogStream {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl LogStream {
    pub fn start(conn: &Connection, query: LogQuery, ctx: egui::Context) -> Self {
        let buffer = Arc::new(Mutex::new(LogBuffer::default()));
        let out = buffer.clone();
        let api: Api<Pod> = Api::namespaced(conn.client.clone(), &query.namespace);
        let params = LogParams {
            container: Some(query.container.clone()).filter(|c| !c.is_empty()),
            follow: query.follow && !query.previous,
            tail_lines: Some(query.tail_lines).filter(|n| *n > 0),
            timestamps: query.timestamps,
            previous: query.previous,
            ..Default::default()
        };
        let task = tokio::spawn(async move {
            let result = async {
                let stream = api.log_stream(&query.pod, &params).await?;
                pump(lossy_lines(Box::pin(stream)), &out, || ctx.request_repaint()).await
            }
            .await;
            let mut buf = out.lock().unwrap();
            buf.finished = true;
            if let Err(err) = result {
                buf.error = Some(err.to_string());
            }
            buf.revision += 1;
            ctx.request_repaint();
        });
        Self { buffer, task }
    }
}

/// Moves the lines of a log into `out` until the log ends or fails, publishing whatever has
/// arrived together under one lock.
///
/// The stream's last word, its end or an error, is kept until what came before it is published,
/// and the stream is not asked again after it: the end often arrives along with the last lines (a
/// short log, a container that has exited), and a finished [`lossy_lines`] panics when polled.
async fn pump(
    mut lines: impl Stream<Item = std::io::Result<String>> + Unpin,
    out: &Mutex<LogBuffer>,
    repaint: impl Fn(),
) -> anyhow::Result<()> {
    let mut batch = Vec::new();
    loop {
        let mut ended = match lines.next().await {
            Some(Ok(line)) => {
                batch.push(line);
                None
            }
            Some(Err(err)) => Some(Err(err)),
            None => Some(Ok(())),
        };
        // Drain whatever else is immediately available.
        while ended.is_none() && batch.len() < 2000 {
            match futures::FutureExt::now_or_never(lines.next()) {
                Some(Some(Ok(line))) => batch.push(line),
                Some(Some(Err(err))) => ended = Some(Err(err)),
                Some(None) => ended = Some(Ok(())),
                None => break,
            }
        }
        {
            let mut buf = out.lock().unwrap();
            buf.lines.extend(batch.drain(..));
            let excess = buf.lines.len().saturating_sub(MAX_LINES);
            buf.lines.drain(..excess);
            buf.revision += 1;
        }
        repaint();
        if let Some(result) = ended {
            return result.map_err(Into::into);
        }
    }
}

/// The lines of `reader` without their `\n` or `\r\n`. Containers can log any bytes, as
/// `kubectl logs` shows: bytes that aren't UTF-8 become U+FFFD instead of ending the stream, which
/// is what `AsyncBufReadExt::lines` does with them.
fn lossy_lines<R: AsyncBufRead + Unpin>(reader: R) -> impl Stream<Item = std::io::Result<String>> + Unpin {
    Box::pin(futures::stream::unfold(reader, |mut reader| async move {
        let mut line = Vec::new();
        match reader.read_until(b'\n', &mut line).await {
            Ok(0) => None,
            Ok(_) => {
                if line.ends_with(b"\n") {
                    line.pop();
                    if line.ends_with(b"\r") {
                        line.pop();
                    }
                }
                Some((Ok(String::from_utf8_lossy(&line).into_owned()), reader))
            }
            Err(err) => Some((Err(err), reader)),
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn bytes_that_are_not_utf8_do_not_end_the_log() {
        let reader = futures::io::Cursor::new(b"first\r\nbad \xff\xfe byte\nlast".to_vec());
        let lines: Vec<String> = lossy_lines(reader).map(Result::unwrap).collect().await;
        assert_eq!(lines, ["first", "bad \u{fffd}\u{fffd} byte", "last"]);
    }

    #[tokio::test]
    async fn a_log_whose_end_arrives_with_its_last_lines_finishes_cleanly() {
        // Lines and end are all there at once, so the end is met while draining.
        let reader = futures::io::Cursor::new(b"one\ntwo\nthree\n".to_vec());
        let out = Mutex::new(LogBuffer::default());
        pump(lossy_lines(reader), &out, || {}).await.unwrap();
        assert_eq!(out.lock().unwrap().lines, ["one", "two", "three"]);

        let empty = futures::io::Cursor::new(Vec::new());
        pump(lossy_lines(empty), &out, || {}).await.unwrap();
        assert_eq!(out.lock().unwrap().lines.len(), 3);
    }

    #[tokio::test]
    async fn lines_read_before_a_failure_are_kept() {
        let lines = futures::stream::iter(vec![
            Ok("one".to_string()),
            Ok("two".to_string()),
            Err(std::io::Error::other("connection reset")),
        ]);
        let out = Mutex::new(LogBuffer::default());
        let err = pump(lines, &out, || {}).await.unwrap_err();
        assert!(err.to_string().contains("connection reset"), "{err}");
        assert_eq!(out.lock().unwrap().lines, ["one", "two"]);
    }

    #[tokio::test]
    async fn only_the_newest_lines_are_kept() {
        let lines = futures::stream::iter((0..MAX_LINES + 5).map(|n| Ok(n.to_string())));
        let out = Mutex::new(LogBuffer::default());
        pump(lines, &out, || {}).await.unwrap();
        let buf = out.lock().unwrap();
        assert_eq!(buf.lines.len(), MAX_LINES);
        assert_eq!(buf.lines.front().map(String::as_str), Some("5"));
    }
}
