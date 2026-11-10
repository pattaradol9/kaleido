//! MySQL and MariaDB statements and their results (the text and prepared-statement protocols).
//!
//! Like Postgres it needs the connection from its start: the server's greeting and the client's
//! login set how every later packet is read.

use std::collections::{HashMap, VecDeque};

use kaleido_observe_proto::QueryExchange;

use crate::db::{Ctx, Reader, UNANSWERED_US, operation_of, show_sql};

const CLIENT_CONNECT_WITH_DB: u32 = 0x0000_0008;
const CLIENT_COMPRESS: u32 = 0x0000_0020;
const CLIENT_SSL: u32 = 0x0000_0800;
const CLIENT_SECURE_CONNECTION: u32 = 0x0000_8000;
const CLIENT_PLUGIN_AUTH_LENENC_DATA: u32 = 0x0020_0000;
const CLIENT_DEPRECATE_EOF: u32 = 0x0100_0000;
const CLIENT_QUERY_ATTRIBUTES: u32 = 0x0800_0000;
const MORE_RESULTS: u16 = 0x0008;
const MAX_PACKET: usize = 16 * 1024 * 1024;
const MAX_STATEMENTS: usize = 512;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Waiting for the server's greeting.
    Greeting,
    /// Waiting for the client's login.
    Login,
    /// Authenticating, until the server says OK.
    Auth,
    Commands,
}

enum Kind {
    Query,
    Prepare,
}

struct Command {
    started_us: u64,
    sent_us: u64,
    kind: Kind,
    sql: String,
}

/// Where the server is in answering the command at the front of the queue.
enum Reply {
    First,
    /// Column definitions still to come.
    Columns(u64),
    /// The EOF that ends the column definitions (when EOF packets are in use).
    ColumnsEnd,
    Rows(u64),
    /// A prepare reply: definition packets still to skip, and the statement's id.
    Skip(u32, u32),
}

pub struct Mysql {
    ctx: Ctx,
    client_buf: Vec<u8>,
    server_buf: Vec<u8>,
    phase: Phase,
    caps: u32,
    user: Option<String>,
    database: Option<String>,
    statements: HashMap<u32, String>,
    waiting: VecDeque<Command>,
    reply: Reply,
    /// When the server first answered the command at the front.
    answered_us: Option<u64>,
    dead: bool,
}

/// A length-encoded integer: its value and how many bytes it took.
fn lenenc(b: &[u8]) -> Option<(u64, usize)> {
    match *b.first()? {
        n @ 0..=250 => Some((u64::from(n), 1)),
        0xfc => Some((u64::from(u16::from_le_bytes([*b.get(1)?, *b.get(2)?])), 3)),
        0xfd => Some((
            u64::from(*b.get(1)?) | u64::from(*b.get(2)?) << 8 | u64::from(*b.get(3)?) << 16,
            4,
        )),
        0xfe => {
            let bytes: [u8; 8] = b.get(1..9)?.try_into().ok()?;
            Some((u64::from_le_bytes(bytes), 9))
        }
        _ => None,
    }
}

fn cstr(b: &[u8], at: usize) -> Option<(String, usize)> {
    let end = b.get(at..)?.iter().position(|x| *x == 0)?;
    Some((String::from_utf8_lossy(&b[at..at + end]).into_owned(), at + end + 1))
}

/// A whole packet from the front of `buf`: its payload and the bytes it took.
fn packet(buf: &[u8]) -> Option<(Vec<u8>, usize)> {
    if buf.len() < 4 {
        return None;
    }
    let len = usize::from(buf[0]) | usize::from(buf[1]) << 8 | usize::from(buf[2]) << 16;
    (buf.len() >= 4 + len).then(|| (buf[4..4 + len].to_vec(), 4 + len))
}

impl Mysql {
    pub fn new(ctx: Ctx) -> Self {
        Self {
            ctx,
            client_buf: Vec::new(),
            server_buf: Vec::new(),
            phase: Phase::Greeting,
            caps: 0,
            user: None,
            database: None,
            statements: HashMap::new(),
            waiting: VecDeque::new(),
            reply: Reply::First,
            answered_us: None,
            dead: false,
        }
    }

    fn deprecate_eof(&self) -> bool {
        self.caps & CLIENT_DEPRECATE_EOF != 0
    }

    fn client(&mut self, now_us: u64) {
        while let Some((payload, used)) = packet(&self.client_buf) {
            let seq = self.client_buf[3];
            if payload.len() >= MAX_PACKET - 1 {
                self.dead = true;
                return;
            }
            self.client_buf.drain(..used);
            match self.phase {
                Phase::Greeting => {}
                Phase::Login => {
                    if !self.login(&payload) {
                        self.dead = true;
                        return;
                    }
                }
                Phase::Auth => {}
                Phase::Commands => {
                    // Only the first packet of an exchange is a command; the rest is data.
                    if seq == 0 {
                        self.command(&payload, now_us);
                        if self.dead {
                            return;
                        }
                    }
                }
            }
        }
        if self.client_buf.len() > 2 * MAX_PACKET {
            self.dead = true;
        }
    }

    /// Reads the login response. False if this connection can't be followed.
    fn login(&mut self, p: &[u8]) -> bool {
        if p.len() < 32 {
            return false;
        }
        let caps = u32::from_le_bytes([p[0], p[1], p[2], p[3]]);
        // A bare SSL request means TLS follows; compression garbles every later packet.
        if caps & CLIENT_SSL != 0 || caps & CLIENT_COMPRESS != 0 {
            return false;
        }
        self.caps = caps;
        let Some((user, mut at)) = cstr(p, 32) else {
            return false;
        };
        self.user = Some(user);
        // Skip the auth response, whose length is coded in one of three ways.
        if caps & CLIENT_PLUGIN_AUTH_LENENC_DATA != 0 {
            let Some((len, used)) = lenenc(&p[at.min(p.len())..]) else {
                return false;
            };
            at += used + len as usize;
        } else if caps & CLIENT_SECURE_CONNECTION != 0 {
            at += 1 + usize::from(p.get(at).copied().unwrap_or(0));
        } else if let Some((_, next)) = cstr(p, at) {
            at = next;
        }
        if caps & CLIENT_CONNECT_WITH_DB != 0
            && let Some((db, _)) = cstr(p, at)
            && !db.is_empty()
        {
            self.database = Some(db);
        }
        self.phase = Phase::Auth;
        true
    }

    fn command(&mut self, p: &[u8], now_us: u64) {
        let Some(&op) = p.first() else { return };
        let redact = self.ctx.redact;
        let text = |bytes: &[u8]| show_sql(&String::from_utf8_lossy(bytes), redact);
        let (kind, sql) = match op {
            0x03 => {
                let mut body = &p[1..];
                // Newer clients put a count of query attributes (and of attribute sets) before the
                // statement. Without any, those are two bytes to skip.
                if self.caps & CLIENT_QUERY_ATTRIBUTES != 0 {
                    let Some((count, used)) = lenenc(body) else {
                        self.dead = true;
                        return;
                    };
                    let Some((_, used2)) = lenenc(&body[used..]) else {
                        self.dead = true;
                        return;
                    };
                    if count > 0 {
                        // The attributes' encoding isn't worth following; say so rather than guess.
                        self.waiting.push_back(Command {
                            started_us: now_us,
                            sent_us: now_us,
                            kind: Kind::Query,
                            sql: "(query with attributes)".into(),
                        });
                        return;
                    }
                    body = &body[used + used2..];
                }
                (Kind::Query, text(body))
            }
            0x16 => (Kind::Prepare, text(&p[1..])),
            0x17 => {
                let Some(id) = p.get(1..5).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])) else {
                    self.dead = true;
                    return;
                };
                let sql = self
                    .statements
                    .get(&id)
                    .cloned()
                    .unwrap_or_else(|| "(statement prepared before the capture began)".into());
                (Kind::Query, sql)
            }
            // Quit, send-long-data and close-statement get no reply.
            0x01 | 0x18 => return,
            0x19 => {
                if let Some(b) = p.get(1..5) {
                    self.statements.remove(&u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
                }
                return;
            }
            // Ping, change database, reset: answered with a plain OK or error.
            0x0e | 0x02 | 0x1f => {
                let name = match op {
                    0x0e => "PING",
                    0x02 => "USE",
                    _ => "RESET",
                };
                self.waiting.push_back(Command {
                    started_us: now_us,
                    sent_us: now_us,
                    kind: Kind::Query,
                    sql: name.into(),
                });
                return;
            }
            // Anything else has a reply we don't know how to read.
            _ => {
                self.dead = true;
                return;
            }
        };
        self.waiting.push_back(Command {
            started_us: now_us,
            sent_us: now_us,
            kind,
            sql,
        });
    }

    fn server(&mut self, now_us: u64, out: &mut Vec<QueryExchange>) {
        while let Some((p, used)) = packet(&self.server_buf) {
            if p.len() >= MAX_PACKET - 1 {
                self.dead = true;
                return;
            }
            self.server_buf.drain(..used);
            match self.phase {
                Phase::Greeting => self.phase = Phase::Login,
                Phase::Login => {}
                Phase::Auth => match p.first() {
                    Some(0x00) => self.phase = Phase::Commands,
                    Some(0xff) => {
                        self.dead = true;
                        return;
                    }
                    // More authentication steps (switch request, more data).
                    _ => {}
                },
                Phase::Commands => {
                    self.answered_us.get_or_insert(now_us);
                    self.reply_packet(&p, now_us, out);
                    if self.dead {
                        return;
                    }
                }
            }
        }
        if self.server_buf.len() > 2 * MAX_PACKET {
            self.dead = true;
        }
    }

    fn done(&mut self, ok: bool, result: String, out: &mut Vec<QueryExchange>) {
        let Some(cmd) = self.waiting.pop_front() else {
            return;
        };
        let latency = self.answered_us.map_or(0, |at| at.saturating_sub(cmd.sent_us));
        self.answered_us = None;
        self.reply = Reply::First;
        let operation = match cmd.kind {
            Kind::Prepare => "PREPARE".to_string(),
            Kind::Query => operation_of(&cmd.sql),
        };
        out.push(self.ctx.exchange(
            "mysql",
            cmd.started_us,
            latency,
            operation,
            cmd.sql,
            ok,
            result,
            self.user.clone(),
            self.database.clone(),
        ));
    }

    fn reply_packet(&mut self, p: &[u8], _now_us: u64, out: &mut Vec<QueryExchange>) {
        if self.waiting.is_empty() {
            // Something we have no command for (the reply to one sent before the capture began).
            return;
        }
        // No reply is an empty packet: the framing is lost, and reading on would only misreport.
        let Some(&first) = p.first() else {
            self.dead = true;
            return;
        };
        match &mut self.reply {
            Reply::First => match first {
                0x00 => {
                    if matches!(self.waiting.front().map(|c| &c.kind), Some(Kind::Prepare)) {
                        let (Some(id), Some(cols), Some(params)) = (
                            p.get(1..5).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])),
                            p.get(5..7).map(|b| u32::from(u16::from_le_bytes([b[0], b[1]]))),
                            p.get(7..9).map(|b| u32::from(u16::from_le_bytes([b[0], b[1]]))),
                        ) else {
                            self.dead = true;
                            return;
                        };
                        if self.statements.len() < MAX_STATEMENTS
                            && let Some(cmd) = self.waiting.front()
                        {
                            self.statements.insert(id, cmd.sql.clone());
                        }
                        // The definitions of the parameters and columns follow, each group closed by
                        // an EOF packet unless those are retired.
                        let eofs = if self.deprecate_eof() {
                            0
                        } else {
                            u32::from(params > 0) + u32::from(cols > 0)
                        };
                        let skip = params + cols + eofs;
                        if skip == 0 {
                            self.done(true, format!("statement {id}"), out);
                        } else {
                            self.reply = Reply::Skip(skip, id);
                        }
                    } else {
                        let affected = p.get(1..).and_then(lenenc).map_or(0, |(n, _)| n);
                        let result = if affected == 0 {
                            "OK".to_string()
                        } else {
                            format!("OK, {affected} rows affected")
                        };
                        self.done(true, result, out);
                    }
                }
                0xff => {
                    let message = error_text(p);
                    self.done(false, message, out);
                }
                0xfb => self.dead = true,
                _ => match lenenc(p) {
                    Some((n, _)) if n > 0 && n < 4096 => self.reply = Reply::Columns(n),
                    _ => self.dead = true,
                },
            },
            Reply::Skip(left, id) => {
                *left -= 1;
                if *left == 0 {
                    let id = *id;
                    self.done(true, format!("statement {id}"), out);
                }
            }
            Reply::Columns(left) => {
                *left -= 1;
                if *left == 0 {
                    self.reply = if self.caps & CLIENT_DEPRECATE_EOF != 0 {
                        Reply::Rows(0)
                    } else {
                        Reply::ColumnsEnd
                    };
                }
            }
            Reply::ColumnsEnd => self.reply = Reply::Rows(0),
            Reply::Rows(count) => {
                if first == 0xff {
                    let message = error_text(p);
                    self.done(false, message, out);
                } else if first == 0xfe && p.len() < 0xff_ffff {
                    let rows = *count;
                    let more = self.more_results(p);
                    let result = if rows == 1 {
                        "1 row".to_string()
                    } else {
                        format!("{rows} rows")
                    };
                    if more {
                        // Another result set follows this one; report both as one exchange.
                        self.reply = Reply::First;
                        return;
                    }
                    self.done(true, result, out);
                } else {
                    *count += 1;
                }
            }
        }
    }

    /// Whether the packet that ended a result set says another one follows.
    fn more_results(&self, p: &[u8]) -> bool {
        let status = if self.deprecate_eof() {
            // OK packet: 0xfe, affected rows, last insert id, then the status flags.
            let Some((_, a)) = lenenc(&p[1..]) else { return false };
            let Some((_, b)) = lenenc(&p[1 + a..]) else {
                return false;
            };
            p.get(1 + a + b..3 + a + b)
        } else {
            // EOF packet: 0xfe, warnings, then the status flags.
            p.get(3..5)
        };
        status.is_some_and(|s| u16::from_le_bytes([s[0], s[1]]) & MORE_RESULTS != 0)
    }
}

fn error_text(p: &[u8]) -> String {
    let code = p.get(1..3).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]));
    let rest = p.get(3..).unwrap_or(&[]);
    let rest = if rest.first() == Some(&b'#') && rest.len() >= 6 {
        &rest[6..]
    } else {
        rest
    };
    format!("{code} {}", String::from_utf8_lossy(rest))
}

impl Reader for Mysql {
    fn feed(&mut self, from_client: bool, data: &[u8], now_us: u64) -> Vec<QueryExchange> {
        let mut out = Vec::new();
        if self.dead {
            return out;
        }
        if from_client {
            self.client_buf.extend_from_slice(data);
            self.client(now_us);
        } else {
            self.server_buf.extend_from_slice(data);
            self.server(now_us, &mut out);
        }
        out
    }

    fn expire(&mut self, now_us: u64) -> Vec<QueryExchange> {
        let mut out = Vec::new();
        while self
            .waiting
            .front()
            .is_some_and(|c| now_us.saturating_sub(c.sent_us) > UNANSWERED_US)
        {
            self.done(false, "no reply".into(), &mut out);
        }
        out
    }

    fn flush(&mut self) -> Vec<QueryExchange> {
        let mut out = Vec::new();
        while !self.waiting.is_empty() {
            self.done(false, "no reply".into(), &mut out);
        }
        out
    }

    fn is_dead(&self) -> bool {
        self.dead
    }
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr};

    use super::*;

    fn my(redact: bool) -> Mysql {
        Mysql::new(Ctx::new(
            (IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)), 40000),
            (IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2)), 3306),
            "n",
            redact,
        ))
    }

    fn pkt(seq: u8, payload: &[u8]) -> Vec<u8> {
        let len = payload.len();
        let mut p = vec![len as u8, (len >> 8) as u8, (len >> 16) as u8, seq];
        p.extend_from_slice(payload);
        p
    }

    fn greeting() -> Vec<u8> {
        let mut g = vec![10];
        g.extend_from_slice(b"8.0.36\0");
        g.extend_from_slice(&[0; 30]);
        pkt(0, &g)
    }

    fn login(caps: u32, user: &str, db: &str) -> Vec<u8> {
        let mut p = caps.to_le_bytes().to_vec();
        p.extend_from_slice(&[0; 28]);
        p.extend_from_slice(user.as_bytes());
        p.push(0);
        // A one-byte-length auth response of four bytes.
        p.push(4);
        p.extend_from_slice(&[1, 2, 3, 4]);
        p.extend_from_slice(db.as_bytes());
        p.push(0);
        pkt(1, &p)
    }

    const CAPS: u32 = CLIENT_CONNECT_WITH_DB | CLIENT_SECURE_CONNECTION;

    fn ok() -> Vec<u8> {
        pkt(2, &[0, 0, 0, 2, 0, 0, 0])
    }

    fn opened(caps: u32) -> Mysql {
        let mut m = my(true);
        m.feed(false, &greeting(), 1);
        m.feed(true, &login(caps, "app", "shop"), 2);
        m.feed(false, &ok(), 3);
        m
    }

    fn query(sql: &str) -> Vec<u8> {
        let mut p = vec![0x03];
        p.extend_from_slice(sql.as_bytes());
        pkt(0, &p)
    }

    fn eof(seq: u8) -> Vec<u8> {
        pkt(seq, &[0xfe, 0, 0, 2, 0])
    }

    /// A result set with one column and `rows` rows, in the classic EOF framing.
    fn result_set(rows: usize) -> Vec<u8> {
        let mut r = pkt(1, &[1]);
        r.extend(pkt(2, b"\x03def\0\0\0\x01a\0\x0c\x21\0\0\0\0\0\xfd\0\0\0\0\0"));
        r.extend(eof(3));
        for i in 0..rows {
            r.extend(pkt(4 + i as u8, &[1, b'x']));
        }
        r.extend(eof(4 + rows as u8));
        r
    }

    #[test]
    fn a_text_query_reports_its_rows_user_and_database() {
        let mut m = opened(CAPS);
        m.feed(true, &query("SELECT a FROM t WHERE id = 7"), 1_000);
        let got = m.feed(false, &result_set(3), 3_500);
        assert_eq!(got.len(), 1);
        let q = &got[0];
        assert_eq!((q.protocol.as_str(), q.operation.as_str()), ("mysql", "SELECT"));
        assert_eq!(q.statement, "SELECT a FROM t WHERE id = ?");
        assert_eq!(q.result, "3 rows");
        assert!(q.ok);
        assert_eq!(q.latency_us, 2_500);
        assert_eq!((q.user.as_deref(), q.database.as_deref()), (Some("app"), Some("shop")));
    }

    #[test]
    fn query_attributes_before_the_statement_are_skipped() {
        let mut m = opened(CAPS | CLIENT_QUERY_ATTRIBUTES);
        let mut p = vec![0x03, 0, 1];
        p.extend_from_slice(b"SELECT 1");
        m.feed(true, &pkt(0, &p), 10);
        let got = m.feed(false, &result_set(1), 20);
        assert_eq!(got[0].statement, "SELECT ?");
        assert_eq!(got[0].operation, "SELECT");
    }

    #[test]
    fn writes_report_the_rows_they_changed() {
        let mut m = opened(CAPS);
        m.feed(true, &query("UPDATE t SET a = 1"), 10);
        let got = m.feed(false, &pkt(1, &[0, 5, 0, 2, 0, 0, 0]), 20);
        assert_eq!(got[0].result, "OK, 5 rows affected");
        m.feed(true, &query("DELETE FROM t WHERE 1=0"), 30);
        assert_eq!(m.feed(false, &pkt(1, &[0, 0, 0, 2, 0, 0, 0]), 40)[0].result, "OK");
    }

    #[test]
    fn errors_carry_the_code_and_message() {
        let mut m = opened(CAPS);
        m.feed(true, &query("SELECT * FROM nope"), 10);
        let mut e = vec![0xff, 0x7a, 0x04];
        e.extend_from_slice(b"#42S02Table 'shop.nope' doesn't exist");
        let got = m.feed(false, &pkt(1, &e), 20);
        assert!(!got[0].ok);
        assert_eq!(got[0].result, "1146 Table 'shop.nope' doesn't exist");
    }

    #[test]
    fn result_sets_without_eof_packets_end_at_the_ok() {
        let mut m = opened(CAPS | CLIENT_DEPRECATE_EOF);
        m.feed(true, &query("SELECT a FROM t"), 10);
        let mut r = pkt(1, &[1]);
        r.extend(pkt(2, b"\x03def\0\0\0\x01a\0\x0c\x21\0\0\0\0\0\xfd\0\0\0\0\0"));
        r.extend(pkt(3, &[1, b'x']));
        r.extend(pkt(4, &[1, b'y']));
        r.extend(pkt(5, &[0xfe, 0, 0, 2, 0, 0, 0]));
        let got = m.feed(false, &r, 20);
        assert_eq!(got[0].result, "2 rows");
    }

    #[test]
    fn prepared_statements_are_named_by_their_text() {
        let mut m = opened(CAPS);
        let mut prep = vec![0x16];
        prep.extend_from_slice(b"SELECT a FROM t WHERE id = ?");
        m.feed(true, &pkt(0, &prep), 10);
        // Statement 9, one column, one parameter; each definition group ends in an EOF.
        let mut r = pkt(1, &[0, 9, 0, 0, 0, 1, 0, 1, 0, 0, 0, 0]);
        r.extend(pkt(2, b"\x03def\0\0\0\x01?\0\x0c\x3f\0\0\0\0\0\xfd\0\0\0\0\0"));
        r.extend(eof(3));
        r.extend(pkt(4, b"\x03def\0\0\0\x01a\0\x0c\x21\0\0\0\0\0\xfd\0\0\0\0\0"));
        r.extend(eof(5));
        let got = m.feed(false, &r, 20);
        assert_eq!(got[0].operation, "PREPARE");
        // Executing statement 9 reports the prepared text, not binary parameters.
        let mut exec = vec![0x17, 9, 0, 0, 0, 0, 1, 0, 0, 0];
        exec.extend_from_slice(&[0, 1, 0xfd, 0, 1, b'x']);
        m.feed(true, &pkt(0, &exec), 30);
        let got = m.feed(false, &result_set(1), 40);
        assert_eq!(got[0].statement, "SELECT a FROM t WHERE id = ?");
        assert_eq!(got[0].operation, "SELECT");
    }

    #[test]
    fn pipelined_commands_are_answered_in_order() {
        let mut m = opened(CAPS);
        m.feed(true, &query("INSERT INTO t VALUES (1)"), 10);
        m.feed(true, &query("SELECT 1"), 11);
        let mut r = pkt(1, &[0, 1, 1, 2, 0, 0, 0]);
        r.extend(result_set(1));
        let got = m.feed(false, &r, 20);
        let ops: Vec<_> = got.iter().map(|q| (q.operation.as_str(), q.result.as_str())).collect();
        assert_eq!(ops, [("INSERT", "OK, 1 rows affected"), ("SELECT", "1 row")]);
    }

    #[test]
    fn packets_split_across_segments_are_joined() {
        let mut m = opened(CAPS);
        let q = query("SELECT 1");
        m.feed(true, &q[..6], 10);
        m.feed(true, &q[6..], 11);
        let rs = result_set(2);
        let (a, b) = rs.split_at(rs.len() / 2);
        assert!(m.feed(false, a, 12).is_empty());
        assert_eq!(m.feed(false, b, 13)[0].result, "2 rows");
    }

    #[test]
    fn tls_and_compression_connections_are_dropped() {
        let mut m = my(true);
        m.feed(false, &greeting(), 1);
        let mut p = CLIENT_SSL.to_le_bytes().to_vec();
        p.extend_from_slice(&[0; 28]);
        m.feed(true, &pkt(1, &p), 2);
        assert!(m.is_dead());

        let mut m = my(true);
        m.feed(false, &greeting(), 1);
        m.feed(true, &login(CAPS | CLIENT_COMPRESS, "a", "b"), 2);
        assert!(m.is_dead());
    }

    #[test]
    fn failed_logins_end_the_connection() {
        let mut m = my(true);
        m.feed(false, &greeting(), 1);
        m.feed(true, &login(CAPS, "app", "shop"), 2);
        m.feed(
            false,
            &pkt(2, &[0xff, 0x15, 0x04, b'#', b'2', b'8', b'0', b'0', b'0', b'x']),
            3,
        );
        assert!(m.is_dead());
    }

    #[test]
    fn unanswered_commands_expire() {
        let mut m = opened(CAPS);
        m.feed(true, &query("SELECT SLEEP(100)"), 1_000);
        assert!(m.expire(1_000_000).is_empty());
        let got = m.expire(40_000_000);
        assert_eq!((got.len(), got[0].result.as_str()), (1, "no reply"));
    }

    #[test]
    fn commands_without_replies_do_not_shift_the_queue() {
        let mut m = opened(CAPS);
        m.feed(true, &pkt(0, &[0x19, 9, 0, 0, 0]), 5); // close statement
        m.feed(true, &query("SELECT 1"), 6);
        assert_eq!(m.feed(false, &result_set(1), 7)[0].operation, "SELECT");
    }

    #[test]
    fn packets_cut_short_or_empty_never_panic() {
        // Each length prefix with the bytes after it missing.
        for cut in [
            &[0xfc][..],
            &[0xfc, 1],
            &[0xfd],
            &[0xfd, 1],
            &[0xfd, 1, 2],
            &[0xfe, 1, 2, 3],
        ] {
            assert_eq!(lenenc(cut), None, "{cut:?}");
        }
        assert_eq!(lenenc(&[0xfd, 1, 2, 3]), Some((0x03_02_01, 4)));

        // An OK whose row count is cut off still answers its command.
        let mut m = opened(CAPS);
        m.feed(true, &query("UPDATE t SET a = 1"), 10);
        assert_eq!(m.feed(false, &pkt(1, &[0, 0xfd]), 20)[0].result, "OK");
        // An empty packet where a reply should be is not a reply: the connection is let go.
        m.feed(true, &query("SELECT 1"), 30);
        assert!(m.feed(false, &pkt(1, &[]), 40).is_empty());
        assert!(m.is_dead());

        // A query whose attribute count is cut off (the client's side).
        let mut m = opened(CAPS | CLIENT_QUERY_ATTRIBUTES);
        m.feed(true, &pkt(0, &[0x03, 0xfd]), 50);
        assert!(m.is_dead());
    }

    #[test]
    fn unknown_commands_stop_the_reader_rather_than_misalign() {
        let mut m = opened(CAPS);
        m.feed(true, &pkt(0, &[0x0c, 1, 0, 0, 0]), 5);
        assert!(m.is_dead());
    }
}
