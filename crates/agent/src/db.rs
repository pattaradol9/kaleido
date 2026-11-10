//! What the database protocol readers share: how they report, and how they recognise a connection.

use kaleido_observe_proto::{Endpoint, QueryExchange};

use crate::engine::{Addr, ep, fnv, ip_bytes};

/// Statements longer than this are cut off.
pub const STATEMENT_CAP: usize = 4096;

/// Who is talking to whom, and how to report it.
pub struct Ctx {
    pub client: Addr,
    pub server: Addr,
    pub node: String,
    pub redact: bool,
    /// Numbers the exchanges of this connection, so the same one seen twice has the same id.
    seq: u64,
}

impl Ctx {
    pub fn new(client: Addr, server: Addr, node: &str, redact: bool) -> Self {
        Self {
            client,
            server,
            node: node.to_string(),
            redact,
            seq: 0,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn exchange(
        &mut self,
        protocol: &str,
        started_us: u64,
        latency_us: u64,
        operation: String,
        statement: String,
        ok: bool,
        result: String,
        user: Option<String>,
        database: Option<String>,
    ) -> QueryExchange {
        self.seq += 1;
        let id = fnv(&[
            b"db",
            &ip_bytes(self.client.0),
            &self.client.1.to_be_bytes(),
            &self.seq.to_be_bytes(),
        ]);
        QueryExchange {
            id,
            node: self.node.clone(),
            time_ms: started_us / 1000,
            latency_us,
            client: ep(self.client),
            server: Endpoint { ..ep(self.server) },
            protocol: protocol.to_string(),
            operation,
            statement: truncate(statement),
            ok,
            result: truncate(result),
            user,
            database,
            tls: false,
            mesh: None,
        }
    }
}

fn truncate(mut text: String) -> String {
    if text.len() > STATEMENT_CAP {
        let mut end = STATEMENT_CAP;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push('…');
    }
    text
}

/// A reader for one database connection.
pub trait Reader: Send {
    /// Takes the next in-order bytes of one direction and returns the exchanges they finished.
    fn feed(&mut self, from_client: bool, data: &[u8], now_us: u64) -> Vec<QueryExchange>;
    /// Reports commands that have waited too long for an answer.
    fn expire(&mut self, now_us: u64) -> Vec<QueryExchange>;
    /// Reports what is still open, when the connection ends.
    fn flush(&mut self) -> Vec<QueryExchange>;
    fn is_dead(&self) -> bool;
}

/// A command nobody answered is reported after this long.
pub const UNANSWERED_US: u64 = 30_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Proto {
    Redis,
    Postgres,
    Mysql,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Sniff {
    /// This is `Proto`, and the sender of these bytes is the client (`true`) or the server.
    Is(Proto, bool),
    /// Too few bytes to tell.
    Need,
    No,
}

fn be32(b: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

/// Recognises a database connection from the first bytes seen in it. Redis and Postgres clients
/// speak first, MySQL's server does.
pub fn sniff(held: &[u8]) -> Sniff {
    // Redis: an array of bulk strings, `*2\r\n$3\r\nGET...`.
    if held.first() == Some(&b'*') {
        let digits = held[1..].iter().take_while(|b| b.is_ascii_digit()).count();
        // A command has at most 1024 arguments. Do not keep buffering an unbounded count
        // while the connection is still being identified.
        if digits > 4 {
            return Sniff::No;
        }
        let after = 1 + digits;
        if digits == 0 {
            return if held.len() < 2 { Sniff::Need } else { Sniff::No };
        }
        let want = b"\r\n$";
        let rest = &held[after.min(held.len())..];
        return if rest.starts_with(want) {
            Sniff::Is(Proto::Redis, true)
        } else if want.starts_with(rest) {
            Sniff::Need
        } else {
            Sniff::No
        };
    }
    // Postgres: a startup message is a length, then 196608 (protocol 3.0) or an SSL/GSS request.
    if held.len() >= 8 && held[0] == 0 && held[1] == 0 {
        let len = be32(held, 0);
        let code = be32(held, 4);
        let known = matches!(code, 196_608 | 80_877_103 | 80_877_104);
        return if known && (8..=10_000).contains(&len) {
            Sniff::Is(Proto::Postgres, true)
        } else {
            Sniff::No
        };
    }
    // MySQL: the server's greeting is a packet (sequence 0) whose payload starts with version 10
    // and a version string such as `8.0.36`.
    if held.len() >= 6 && held[3] == 0 && held[4] == 10 && held[5].is_ascii_digit() {
        let len = usize::from(held[0]) | usize::from(held[1]) << 8 | usize::from(held[2]) << 16;
        if (20..=1024).contains(&len) {
            return Sniff::Is(Proto::Mysql, false);
        }
    }
    // A length or greeting may be split at any byte, including after the nonzero part of
    // its length. Neither protocol can be ruled out from a partial header alone.
    if held.len() < 8 { Sniff::Need } else { Sniff::No }
}

/// The first word of a statement, upper-cased: `SELECT`, `INSERT`, `WITH`.
pub fn operation_of(sql: &str) -> String {
    let mut rest = sql.trim_start();
    loop {
        if let Some(after) = rest.strip_prefix("/*") {
            rest = after.split_once("*/").map_or("", |(_, r)| r).trim_start();
        } else if let Some(after) = rest.strip_prefix("--") {
            rest = after.split_once('\n').map_or("", |(_, r)| r).trim_start();
        } else if let Some(after) = rest.strip_prefix('(') {
            rest = after.trim_start();
        } else {
            break;
        }
    }
    let word: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphabetic() || *c == '_')
        .collect::<String>()
        .to_ascii_uppercase();
    if word.is_empty() { "QUERY".into() } else { word }
}

/// Replaces the literals in a statement with `?`, so data doesn't leave the node: `'bob'` and `42`
/// in `WHERE name = 'bob' AND age > 42`. Placeholders (`$1`, `?`), identifiers (`t1`) and quoted
/// identifiers are left alone.
pub fn redact_sql(sql: &str) -> String {
    let chars: Vec<char> = sql.chars().collect();
    let mut out = String::with_capacity(sql.len());
    let mut i = 0;
    let ident = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    while i < chars.len() {
        let c = chars[i];
        match c {
            '$' if i == 0 || !ident(chars[i - 1]) => {
                let start = i;
                let mut end = i + 1;
                if chars.get(end).is_some_and(|c| c.is_alphabetic() || *c == '_') {
                    end += 1;
                    while chars.get(end).is_some_and(|c| c.is_alphanumeric() || *c == '_') {
                        end += 1;
                    }
                }
                if chars.get(end) == Some(&'$') {
                    let delimiter = &chars[start..=end];
                    i = end + 1;
                    while i + delimiter.len() <= chars.len() && &chars[i..i + delimiter.len()] != delimiter {
                        i += 1;
                    }
                    i = (i + delimiter.len()).min(chars.len());
                    out.push('?');
                } else {
                    // $1 is a placeholder, and a lone $ is not a quoted string.
                    out.push(c);
                    i += 1;
                }
            }
            '\'' => {
                i += 1;
                while i < chars.len() {
                    if chars[i] == '\\' && i + 1 < chars.len() {
                        i += 2;
                    } else if chars[i] == '\'' {
                        // A doubled quote is an escaped one.
                        if chars.get(i + 1) == Some(&'\'') {
                            i += 2;
                        } else {
                            i += 1;
                            break;
                        }
                    } else {
                        i += 1;
                    }
                }
                out.push('?');
            }
            '"' | '`' => {
                // A quoted identifier: keep it.
                out.push(c);
                i += 1;
                while i < chars.len() {
                    out.push(chars[i]);
                    i += 1;
                    if chars[i - 1] == c {
                        break;
                    }
                }
            }
            c if c.is_ascii_digit() && (i == 0 || !ident(chars[i - 1])) => {
                while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '.') {
                    i += 1;
                }
                out.push('?');
            }
            _ => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

/// Statement text as shown: literals removed when redacting.
pub fn show_sql(sql: &str, redact: bool) -> String {
    let sql = sql.trim();
    if redact { redact_sql(sql) } else { sql.to_string() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn operations_are_the_first_word() {
        assert_eq!(operation_of("select * from t"), "SELECT");
        assert_eq!(operation_of("  /* trace */ INSERT INTO t VALUES (1)"), "INSERT");
        assert_eq!(operation_of("-- note\nUPDATE t SET a=1"), "UPDATE");
        assert_eq!(operation_of("(SELECT 1) UNION (SELECT 2)"), "SELECT");
        assert_eq!(operation_of("123"), "QUERY");
    }

    #[test]
    fn literals_are_removed_but_names_and_placeholders_stay() {
        assert_eq!(
            redact_sql("SELECT a1 FROM t2 WHERE name = 'bob' AND age > 42 AND id = $1 AND x = ?"),
            "SELECT a1 FROM t2 WHERE name = ? AND age > ? AND id = $1 AND x = ?"
        );
        assert_eq!(
            redact_sql("INSERT INTO t VALUES ('it''s', 3.5, 0x1F)"),
            "INSERT INTO t VALUES (?, ?, ?)"
        );
        assert_eq!(
            redact_sql(r#"SELECT "Col1" FROM `t1` WHERE a='x\'y'"#),
            r#"SELECT "Col1" FROM `t1` WHERE a=?"#
        );
        assert_eq!(redact_sql("SELECT 'unterminated"), "SELECT ?");
    }

    #[test]
    fn redaction_can_be_off() {
        assert_eq!(show_sql(" SELECT 'x' ", false), "SELECT 'x'");
        assert_eq!(show_sql("SELECT 'x'", true), "SELECT ?");
    }

    #[test]
    fn dollar_quoted_literals_are_redacted_but_placeholders_stay() {
        assert_eq!(
            redact_sql("SELECT $$secret$$, $tag$private 'text'$tag$, $1"),
            "SELECT ?, ?, $1"
        );
        assert_eq!(redact_sql("SELECT $tag$unfinished secret"), "SELECT ?");
        assert_eq!(redact_sql("SELECT column$name, $1, $2"), "SELECT column$name, $1, $2");
    }

    #[test]
    fn connections_are_recognised_from_their_first_bytes() {
        assert_eq!(sniff(b"*2\r\n$3\r\nGET\r\n$1\r\nk\r\n"), Sniff::Is(Proto::Redis, true));
        assert_eq!(sniff(b"*2\r\n"), Sniff::Need);
        assert_eq!(sniff(b"*"), Sniff::Need);
        assert_eq!(sniff(b"*x"), Sniff::No);
        let mut pg = 40u32.to_be_bytes().to_vec();
        pg.extend_from_slice(&196_608u32.to_be_bytes());
        pg.extend_from_slice(b"user\0bob\0\0");
        assert_eq!(sniff(&pg), Sniff::Is(Proto::Postgres, true));
        let mut ssl = 8u32.to_be_bytes().to_vec();
        ssl.extend_from_slice(&80_877_103u32.to_be_bytes());
        assert_eq!(sniff(&ssl), Sniff::Is(Proto::Postgres, true));
        let mut my = vec![0x4a, 0, 0, 0, 10];
        my.extend_from_slice(b"8.0.36\0abcdefghijklmnopqrstuvwxyz0123456789abcdefghijklmnopqrstuvwxy");
        assert_eq!(sniff(&my), Sniff::Is(Proto::Mysql, false));
        assert_eq!(sniff(b"\x16\x03\x01\x02\x00\x01\x00\x01\xfc"), Sniff::No);
        assert_eq!(sniff(b"GET / HTTP/1.1\r\n"), Sniff::No);
    }

    #[test]
    fn split_database_greetings_wait_for_enough_bytes() {
        assert_eq!(
            sniff(b"*12345"),
            Sniff::No,
            "an invalid Redis count must not grow without a limit"
        );
        for (head, expected) in [
            (
                &b"\x00\x00\x00\x28\x00\x03\x00\x00"[..],
                Sniff::Is(Proto::Postgres, true),
            ),
            (&b"\x4a\x00\x00\x00\x0a8"[..], Sniff::Is(Proto::Mysql, false)),
        ] {
            for end in 0..head.len() {
                assert_eq!(sniff(&head[..end]), Sniff::Need, "prefix {:?}", &head[..end]);
            }
            assert_eq!(sniff(head), expected);
        }
    }
}
