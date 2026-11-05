//! Redis commands and their replies (RESP2 and RESP3).

use std::collections::VecDeque;

use kaleido_observe_proto::QueryExchange;

use crate::db::{Ctx, Reader, UNANSWERED_US};

const MAX_DEPTH: usize = 8;
const MAX_ELEMENTS: usize = 100_000;
const MAX_BUFFER: usize = 8 * 1024 * 1024;
/// Commands whose arguments are credentials: they are never shown.
const SECRET: [&str; 3] = ["AUTH", "HELLO", "MIGRATE"];
/// After these the connection carries pushed messages that no command answers.
const STREAMING: [&str; 4] = ["SUBSCRIBE", "PSUBSCRIBE", "SSUBSCRIBE", "MONITOR"];

struct Pending {
    started_us: u64,
    sent_us: u64,
    operation: String,
    statement: String,
}

pub struct Redis {
    ctx: Ctx,
    client_buf: Vec<u8>,
    server_buf: Vec<u8>,
    /// When the bytes now at the start of the reply buffer arrived.
    reply_since_us: u64,
    waiting: VecDeque<Pending>,
    dead: bool,
}

enum Parsed<T> {
    Need,
    Bad,
    Done(T, usize),
}

fn line(buf: &[u8], at: usize) -> Option<(&[u8], usize)> {
    let end = buf.get(at..)?.windows(2).position(|w| w == b"\r\n")?;
    Some((&buf[at..at + end], at + end + 2))
}

fn number(text: &[u8]) -> Option<i64> {
    std::str::from_utf8(text).ok()?.parse().ok()
}

/// One command: an array of bulk strings, or an inline line.
fn command(buf: &[u8]) -> Parsed<Vec<Vec<u8>>> {
    if buf.first() != Some(&b'*') {
        let Some((text, next)) = line(buf, 0) else {
            return if buf.len() > 64 * 1024 {
                Parsed::Bad
            } else {
                Parsed::Need
            };
        };
        let parts = text
            .split(|b| *b == b' ')
            .filter(|p| !p.is_empty())
            .map(<[u8]>::to_vec)
            .collect();
        return Parsed::Done(parts, next);
    }
    let Some((head, mut at)) = line(buf, 1) else {
        return Parsed::Need;
    };
    let Some(count) = number(head).filter(|n| (0..=1024).contains(n)) else {
        return Parsed::Bad;
    };
    let mut args = Vec::new();
    for _ in 0..count {
        if buf.get(at).is_none() {
            return Parsed::Need;
        }
        if buf[at] != b'$' {
            return Parsed::Bad;
        }
        let Some((len, next)) = line(buf, at + 1) else {
            return Parsed::Need;
        };
        let Some(len) = number(len).filter(|n| (0..=512 * 1024 * 1024).contains(n)) else {
            return Parsed::Bad;
        };
        let end = next + len as usize;
        if buf.len() < end + 2 {
            return Parsed::Need;
        }
        args.push(buf[next..end].to_vec());
        at = end + 2;
    }
    Parsed::Done(args, at)
}

/// What a reply was, for display: its text, and whether it was an error.
struct Reply {
    text: String,
    ok: bool,
    /// A pushed message, which no command asked for.
    push: bool,
}

fn reply(buf: &[u8], at: usize, depth: usize) -> Parsed<Reply> {
    if depth > MAX_DEPTH {
        return Parsed::Bad;
    }
    let Some(&kind) = buf.get(at) else {
        return Parsed::Need;
    };
    let Some((head, next)) = line(buf, at + 1) else {
        return Parsed::Need;
    };
    let simple = |text: String, ok: bool| Parsed::Done(Reply { text, ok, push: false }, next);
    match kind {
        b'+' => simple(String::from_utf8_lossy(head).into_owned(), true),
        b'-' => simple(String::from_utf8_lossy(head).into_owned(), false),
        b':' => simple(String::from_utf8_lossy(head).into_owned(), true),
        b'_' => simple("nil".into(), true),
        b'#' => simple(if head == b"t" { "true" } else { "false" }.into(), true),
        b',' | b'(' => simple(String::from_utf8_lossy(head).into_owned(), true),
        b'$' | b'=' | b'!' => {
            let Some(len) = number(head) else { return Parsed::Bad };
            if len < 0 {
                return simple("nil".into(), true);
            }
            let end = next + len as usize;
            if buf.len() < end + 2 {
                return Parsed::Need;
            }
            let ok = kind != b'!';
            let text = if kind == b'!' {
                String::from_utf8_lossy(&buf[next..end]).into_owned()
            } else {
                format!("{len} bytes")
            };
            Parsed::Done(Reply { text, ok, push: false }, end + 2)
        }
        b'*' | b'~' | b'>' | b'%' | b'|' => {
            let Some(n) = number(head) else { return Parsed::Bad };
            if n < 0 {
                return simple("nil".into(), true);
            }
            let n = n as usize;
            if n > MAX_ELEMENTS {
                return Parsed::Bad;
            }
            let items = if kind == b'%' || kind == b'|' { n * 2 } else { n };
            let mut at = next;
            let mut first_error = None;
            for _ in 0..items {
                match reply(buf, at, depth + 1) {
                    Parsed::Done(r, end) => {
                        if !r.ok && first_error.is_none() {
                            first_error = Some(r.text);
                        }
                        at = end;
                    }
                    Parsed::Need => return Parsed::Need,
                    Parsed::Bad => return Parsed::Bad,
                }
            }
            let text = match kind {
                b'%' => format!("map of {n}"),
                b'~' => format!("set of {n}"),
                _ => format!("array of {n}"),
            };
            Parsed::Done(
                Reply {
                    text,
                    ok: first_error.is_none(),
                    push: kind == b'>',
                },
                at,
            )
        }
        _ => Parsed::Bad,
    }
}

fn display(args: &[Vec<u8>], redact: bool) -> (String, String) {
    let name = args
        .first()
        .map(|a| String::from_utf8_lossy(a).to_ascii_uppercase())
        .unwrap_or_default();
    let text = |a: &Vec<u8>| String::from_utf8_lossy(a).replace(['\r', '\n'], " ");
    let mut parts = vec![name.clone()];
    if SECRET.contains(&name.as_str()) {
        if args.len() > 1 {
            parts.push("?".into());
        }
    } else {
        for (i, arg) in args.iter().enumerate().skip(1) {
            // Redacted, only the key (the first argument) is shown; the values stay on the node.
            parts.push(if redact && i > 1 { "?".into() } else { text(arg) });
        }
    }
    (name, parts.join(" "))
}

impl Redis {
    pub fn new(ctx: Ctx) -> Self {
        Self {
            ctx,
            client_buf: Vec::new(),
            server_buf: Vec::new(),
            reply_since_us: 0,
            waiting: VecDeque::new(),
            dead: false,
        }
    }

    fn finish(&mut self, p: Pending, reply: Option<Reply>, now_us: u64) -> QueryExchange {
        let (ok, result, latency) = match reply {
            Some(r) => (r.ok, r.text, self.reply_since_us.saturating_sub(p.sent_us)),
            None => (false, "no reply".to_string(), 0),
        };
        let _ = now_us;
        self.ctx.exchange(
            "redis",
            p.started_us,
            latency,
            p.operation,
            p.statement,
            ok,
            result,
            None,
            None,
        )
    }
}

impl Reader for Redis {
    fn feed(&mut self, from_client: bool, data: &[u8], now_us: u64) -> Vec<QueryExchange> {
        let mut out = Vec::new();
        if self.dead {
            return out;
        }
        if from_client {
            let first_byte = self.client_buf.is_empty();
            self.client_buf.extend_from_slice(data);
            let mut since = if first_byte { now_us } else { 0 };
            loop {
                match command(&self.client_buf) {
                    Parsed::Done(args, used) => {
                        self.client_buf.drain(..used);
                        let (operation, statement) = display(&args, self.ctx.redact);
                        if STREAMING.contains(&operation.as_str()) {
                            self.dead = true;
                        }
                        // A buffer that held an unfinished command carries the time it started in
                        // `since`, which is only known for the first one: later ones started now.
                        self.waiting.push_back(Pending {
                            started_us: if since != 0 { since } else { now_us },
                            sent_us: now_us,
                            operation,
                            statement,
                        });
                        since = 0;
                        if self.dead || self.client_buf.is_empty() {
                            break;
                        }
                    }
                    Parsed::Need => break,
                    Parsed::Bad => {
                        self.dead = true;
                        break;
                    }
                }
            }
            if self.client_buf.len() > MAX_BUFFER {
                self.dead = true;
            }
        } else {
            if self.server_buf.is_empty() {
                self.reply_since_us = now_us;
            }
            self.server_buf.extend_from_slice(data);
            while !self.server_buf.is_empty() {
                match reply(&self.server_buf, 0, 0) {
                    Parsed::Done(r, used) => {
                        self.server_buf.drain(..used);
                        if r.push {
                            self.dead = true;
                            break;
                        }
                        // With nothing waiting, this answers a command sent before we started listening.
                        if let Some(p) = self.waiting.pop_front() {
                            out.push(self.finish(p, Some(r), now_us));
                        }
                        self.reply_since_us = now_us;
                    }
                    Parsed::Need => break,
                    Parsed::Bad => {
                        self.dead = true;
                        break;
                    }
                }
            }
            if self.server_buf.len() > MAX_BUFFER {
                self.dead = true;
            }
        }
        out
    }

    fn expire(&mut self, now_us: u64) -> Vec<QueryExchange> {
        let mut out = Vec::new();
        while self
            .waiting
            .front()
            .is_some_and(|p| now_us.saturating_sub(p.sent_us) > UNANSWERED_US)
        {
            if let Some(p) = self.waiting.pop_front() {
                out.push(self.finish(p, None, now_us));
            }
        }
        out
    }

    fn flush(&mut self) -> Vec<QueryExchange> {
        let waiting: Vec<_> = self.waiting.drain(..).collect();
        waiting.into_iter().map(|p| self.finish(p, None, 0)).collect()
    }

    fn is_dead(&self) -> bool {
        self.dead
    }
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr};

    use super::*;

    fn redis(redact: bool) -> Redis {
        Redis::new(Ctx::new(
            (IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)), 40000),
            (IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2)), 6379),
            "n",
            redact,
        ))
    }

    fn cmd(args: &[&str]) -> Vec<u8> {
        let mut out = format!("*{}\r\n", args.len()).into_bytes();
        for a in args {
            out.extend_from_slice(format!("${}\r\n{a}\r\n", a.len()).as_bytes());
        }
        out
    }

    #[test]
    fn pairs_a_command_with_its_reply() {
        let mut r = redis(true);
        assert!(r.feed(true, &cmd(&["GET", "user:1"]), 1_000).is_empty());
        let got = r.feed(false, b"$5\r\nalice\r\n", 3_000);
        assert_eq!(got.len(), 1);
        let q = &got[0];
        assert_eq!((q.protocol.as_str(), q.operation.as_str()), ("redis", "GET"));
        assert_eq!(q.statement, "GET user:1");
        assert_eq!(q.result, "5 bytes");
        assert!(q.ok);
        assert_eq!(q.latency_us, 2_000);
        assert_eq!(q.time_ms, 1);
    }

    #[test]
    fn values_are_hidden_when_redacting_and_shown_otherwise() {
        let mut r = redis(true);
        r.feed(true, &cmd(&["SET", "session:9", "tok-secret", "EX", "60"]), 1);
        let got = r.feed(false, b"+OK\r\n", 2);
        assert_eq!(got[0].statement, "SET session:9 ? ? ?");
        let mut r = redis(false);
        r.feed(true, &cmd(&["SET", "k", "v"]), 1);
        assert_eq!(r.feed(false, b"+OK\r\n", 2)[0].statement, "SET k v");
    }

    #[test]
    fn credentials_are_never_shown() {
        let mut r = redis(false);
        r.feed(true, &cmd(&["AUTH", "hunter2"]), 1);
        let got = r.feed(false, b"+OK\r\n", 2);
        assert_eq!(got[0].statement, "AUTH ?");
    }

    #[test]
    fn pipelined_commands_are_answered_in_order() {
        let mut r = redis(true);
        let mut both = cmd(&["INCR", "a"]);
        both.extend(cmd(&["GET", "missing"]));
        both.extend(cmd(&["BAD"]));
        r.feed(true, &both, 1);
        let got = r.feed(false, b":7\r\n$-1\r\n-ERR unknown command 'BAD'\r\n", 2);
        let ops: Vec<_> = got
            .iter()
            .map(|q| (q.operation.as_str(), q.result.as_str(), q.ok))
            .collect();
        assert_eq!(
            ops,
            [
                ("INCR", "7", true),
                ("GET", "nil", true),
                ("BAD", "ERR unknown command 'BAD'", false)
            ]
        );
    }

    #[test]
    fn split_segments_and_nested_replies_are_handled() {
        let mut r = redis(true);
        let c = cmd(&["LRANGE", "q", "0", "-1"]);
        let (a, b) = c.split_at(9);
        assert!(r.feed(true, a, 1).is_empty());
        r.feed(true, b, 2);
        let reply = b"*2\r\n*1\r\n:1\r\n$3\r\nabc\r\n";
        assert!(r.feed(false, &reply[..7], 3).is_empty());
        let got = r.feed(false, &reply[7..], 4);
        assert_eq!(got[0].result, "array of 2");
        assert_eq!(got[0].statement, "LRANGE q ? ?");
    }

    #[test]
    fn errors_inside_a_reply_count_as_failures() {
        let mut r = redis(true);
        r.feed(true, &cmd(&["EXEC"]), 1);
        let got = r.feed(false, b"*2\r\n+OK\r\n-WRONGTYPE bad\r\n", 2);
        assert!(!got[0].ok);
    }

    #[test]
    fn resp3_replies_are_understood() {
        let mut r = redis(true);
        r.feed(true, &cmd(&["HGETALL", "h"]), 1);
        let got = r.feed(false, b"%1\r\n$1\r\na\r\n_\r\n", 2);
        assert_eq!(got[0].result, "map of 1");
    }

    #[test]
    fn subscribing_ends_the_conversation() {
        let mut r = redis(true);
        r.feed(true, &cmd(&["SUBSCRIBE", "news"]), 1);
        assert!(r.is_dead());
    }

    #[test]
    fn unanswered_commands_expire_and_flush() {
        let mut r = redis(true);
        r.feed(true, &cmd(&["GET", "a"]), 1_000);
        r.feed(true, &cmd(&["GET", "b"]), 1_000);
        assert!(r.expire(2_000_000).is_empty());
        let got = r.expire(40_000_000);
        assert_eq!(got.len(), 2);
        assert!(!got[0].ok);
        assert!(r.flush().is_empty());
    }

    #[test]
    fn garbage_kills_the_reader() {
        let mut r = redis(true);
        r.feed(true, b"*1\r\nGET\r\n", 1);
        assert!(r.is_dead());
    }
}
