//! Allowlisted shell execution for MCP clients on the local machine.
//!
//! A command line never reaches `sh` until `segments` has parsed it: only plain words and
//! single pipes survive, so an allowlist entry on the first words of every segment fully
//! bounds what can run. Everything that lets `sh` escape that bound — separators, redirection,
//! expansion — is rejected before spawn.

use std::process::Stdio;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

const MAX_COMMAND_BYTES: usize = 8192;
const MAX_SEGMENTS: usize = 8;
const MAX_WORDS: usize = 64;
/// Matches the per-stream cap of `k8s::ops::mcp_exec`.
const MAX_STREAM_BYTES: usize = 100_000;

/// Splits a command line into pipe segments and their words, rejecting anything that would let
/// `sh` run more than these plain words: separators, redirection, expansion, unterminated
/// quotes, control characters. Quoted text stays one argument, so `echo 'a|b'` is one segment.
pub fn segments(line: &str) -> Result<Vec<Vec<String>>> {
    anyhow::ensure!(
        line.len() <= MAX_COMMAND_BYTES,
        "command exceeds {MAX_COMMAND_BYTES} bytes"
    );
    anyhow::ensure!(
        line.bytes()
            .all(|b| b == b'\t' || (0x20..0x7f).contains(&b) || b >= 0x80),
        "control characters are not allowed in a shell command"
    );
    // The scanner only finds unquoted pipe boundaries and forbidden characters; it keeps every
    // other byte raw so each segment is exactly the text `sh` would see between the pipes.
    let mut raw = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match quote {
            Some(q) => {
                if c == '\\' && q == '"' {
                    current.push(c);
                    // Only these four lose the backslash in a double-quoted sh string, so a
                    // following `$` or backtick never expands even though it stays raw here.
                    if let Some(&next) = chars.peek()
                        && matches!(next, '"' | '\\' | '$' | '`')
                    {
                        current.push(chars.next().unwrap());
                    }
                } else if c == q {
                    quote = None;
                } else {
                    if q == '"' && matches!(c, '$' | '`') {
                        bail!("shell expansion inside double quotes is not allowed");
                    }
                    current.push(c);
                }
            }
            None => match c {
                '\'' | '"' => {
                    quote = Some(c);
                    current.push(c);
                }
                '|' => raw.push(std::mem::take(&mut current)),
                // An escaped character is an argument to `sh`, never an operator.
                '\\' => {
                    current.push(c);
                    if let Some(next) = chars.next() {
                        current.push(next);
                    }
                }
                ';' | '&' | '$' | '`' | '(' | ')' | '<' | '>' => {
                    bail!("unquoted {c:?} is not allowed; quote it to pass it as an argument");
                }
                _ => current.push(c),
            },
        }
    }
    anyhow::ensure!(quote.is_none(), "unterminated quote");
    raw.push(current);
    anyhow::ensure!(
        raw.len() <= MAX_SEGMENTS,
        "at most {MAX_SEGMENTS} pipe segments are allowed"
    );
    let mut parts = Vec::new();
    for part in raw {
        let words = crate::ai::tools::shell_split(part.trim());
        anyhow::ensure!(!words.is_empty(), "empty pipe segment");
        anyhow::ensure!(words.len() <= MAX_WORDS, "a pipe segment exceeds {MAX_WORDS} words");
        parts.push(words);
    }
    Ok(parts)
}

/// Runs the validated command line with the user's shell, in its own process group so a timeout
/// can kill the whole tree. Output is drained and discarded past `MAX_STREAM_BYTES` per stream,
/// so a chatty command never blocks on a full pipe.
pub async fn run(line: &str, cwd: Option<&str>, timeout: Duration) -> Result<Value> {
    let started = Instant::now();
    let mut command = tokio::process::Command::new("sh");
    command
        .arg("-c")
        .arg(line)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    let dir = match cwd {
        Some(dir) if !dir.is_empty() => std::path::PathBuf::from(dir),
        _ => match std::env::var_os("HOME") {
            Some(home) => std::path::PathBuf::from(home),
            None => std::env::current_dir().context("no home or current directory")?,
        },
    };
    anyhow::ensure!(dir.is_dir(), "working directory {} does not exist", dir.display());
    command.current_dir(&dir);
    let mut child = command.spawn().context("cannot start the shell")?;
    let mut stdout = child.stdout.take().context("shell has no stdout")?;
    let mut stderr = child.stderr.take().context("shell has no stderr")?;
    let mut out = Vec::new();
    let mut err = Vec::new();
    let finished = tokio::time::timeout(timeout, async {
        tokio::join!(drain(&mut stdout, &mut out), drain(&mut stderr, &mut err), child.wait())
    })
    .await;
    let status = match finished {
        Ok((_, _, status)) => status,
        Err(_) => {
            kill_group(&mut child).await;
            bail!(
                "shell command timed out after {}s; its processes were killed",
                timeout.as_secs()
            );
        }
    };
    let status = status.context("shell exited without a status")?;
    Ok(json!({
        "exit_code": status.code(),
        "stdout": String::from_utf8_lossy(&out),
        "stderr": String::from_utf8_lossy(&err),
        "truncated": out.len() >= MAX_STREAM_BYTES || err.len() >= MAX_STREAM_BYTES,
        "duration_ms": started.elapsed().as_millis() as u64,
    }))
}

async fn drain(stream: &mut (impl tokio::io::AsyncRead + Unpin), sink: &mut Vec<u8>) -> bool {
    use tokio::io::AsyncReadExt;
    let mut buf = [0u8; 8192];
    let mut truncated = false;
    loop {
        match stream.read(&mut buf).await {
            Ok(0) | Err(_) => return truncated,
            Ok(n) => {
                let keep = MAX_STREAM_BYTES.saturating_sub(sink.len()).min(n);
                sink.extend_from_slice(&buf[..keep]);
                truncated |= sink.len() >= MAX_STREAM_BYTES;
            }
        }
    }
}

/// Kills the process group; killing only `sh` would leave its pipe children running.
async fn kill_group(child: &mut tokio::process::Child) {
    #[cfg(unix)]
    if let Some(id) = child.id() {
        unsafe { libc::kill(-(id as libc::pid_t), libc::SIGKILL) };
    }
    let _ = child.kill().await;
    let _ = child.wait().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(line: &str) -> Vec<Vec<String>> {
        segments(line).unwrap()
    }

    #[test]
    fn escapes_inside_double_quotes_stay_literal() {
        // sh reads `\"`, `\\`, `\$` and `` \` `` as literal characters inside double quotes.
        assert_eq!(words(r#"echo "a\"b""#), vec![vec!["echo", r#"a"b"#]]);
        assert_eq!(words(r#"echo "a\\b""#), vec![vec!["echo", r"a\b"]]);
        assert_eq!(words(r#"echo "\$HOME""#), vec![vec!["echo", "$HOME"]]);
        assert_eq!(words(r#"echo "\`x\`""#), vec![vec!["echo", "`x`"]]);
        // A backslash before any other character is kept as typed.
        assert_eq!(words(r#"echo "a\nb""#), vec![vec!["echo", r"a\nb"]]);
        assert!(segments(r#"echo "$HOME""#).is_err());
        assert!(segments(r#"echo "`id`""#).is_err());
        assert!(segments("echo \"\u{1}\"").is_err());
    }

    #[test]
    fn control_characters_are_rejected_before_parsing() {
        assert!(segments("echo a\nrm b").is_err());
        assert!(segments("echo a\rb").is_err());
        assert!(segments("echo\x7f").is_err());
        // Tabs are ordinary separators, and text above ASCII is allowed.
        assert_eq!(words("echo\ta"), vec![vec!["echo", "a"]]);
        assert_eq!(words("echo café"), vec![vec!["echo", "café"]]);
    }

    #[test]
    fn plain_words_and_pipes_split_into_segments() {
        assert_eq!(words("kubectl get pods"), vec![vec!["kubectl", "get", "pods"]]);
        assert_eq!(
            words("kubectl logs web | grep err"),
            vec![vec!["kubectl", "logs", "web"], vec!["grep", "err"]]
        );
        assert_eq!(words("echo 'a | b'"), vec![vec!["echo", "a | b"]]);
        assert_eq!(words("echo \"a ; b\""), vec![vec!["echo", "a ; b"]]);
    }

    #[test]
    fn shell_syntax_is_rejected() {
        for line in [
            "echo a; echo b",
            "echo a & echo b",
            "echo a && echo b",
            "echo a | | echo b",
            "echo $HOME",
            "echo `id`",
            "echo \"$(id)\"",
            "echo \"${x}\"",
            "echo a > /tmp/out",
            "cat < /etc/passwd",
            "echo (id)",
            "echo 'unterminated",
            "echo \"unterminated",
        ] {
            assert!(segments(line).is_err(), "accepted {line}");
        }
    }

    #[test]
    fn escaped_operators_stay_arguments() {
        assert_eq!(words("echo 'a;b'"), vec![vec!["echo", "a;b"]]);
        assert_eq!(words("echo a\\;b"), vec![vec!["echo", "a;b"]]);
    }

    #[test]
    fn limits_are_enforced() {
        assert!(segments("echo ".repeat(70).trim_end()).is_err());
        assert!(segments(&"a | ".repeat(9).replace(" | |", " | ")).is_err());
        assert!(segments(&"echo x".repeat(1400)).is_err());
        assert!(segments("   ").is_err(), "blank segment is empty");
    }

    #[tokio::test]
    async fn run_captures_exit_code_and_streams() {
        let value = run("echo hello | tr a-z A-Z", None, Duration::from_secs(10))
            .await
            .unwrap();
        assert_eq!(value["exit_code"], 0);
        assert_eq!(value["stdout"], "HELLO\n");
        assert_eq!(value["stderr"], "");
        assert_eq!(value["truncated"], false);
    }

    #[tokio::test]
    async fn run_reports_failure_and_stderr() {
        let value = run("sh -c 'echo boom >&2'; exit 3", None, Duration::from_secs(10))
            .await
            .unwrap();
        assert_eq!(value["exit_code"], 3);
        assert_eq!(value["stderr"], "boom\n");
    }

    #[tokio::test]
    async fn run_kills_the_whole_group_on_timeout() {
        let started = Instant::now();
        let error = run("sleep 10 | sleep 10", None, Duration::from_millis(500))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("timed out"));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn run_discards_output_beyond_the_cap() {
        let value = run("head -c 150000 /dev/zero", None, Duration::from_secs(10))
            .await
            .unwrap();
        assert_eq!(value["truncated"], true);
        assert_eq!(value["stdout"].as_str().unwrap().len(), MAX_STREAM_BYTES);
    }

    #[tokio::test]
    async fn run_rejects_a_missing_working_directory() {
        assert!(
            run("echo hi", Some("/no/such/dir"), Duration::from_secs(5))
                .await
                .is_err()
        );
    }
}
