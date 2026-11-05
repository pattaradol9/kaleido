//! PostgreSQL statements and their results (protocol 3.0, simple and extended queries).
//!
//! A connection can only be read from its first bytes: messages have no markers to resync on, and
//! the startup message names the user and database.

use std::collections::{HashMap, VecDeque};

use kaleido_observe_proto::QueryExchange;

use crate::db::{Ctx, Reader, UNANSWERED_US, operation_of, show_sql};

const SSL_REQUEST: u32 = 80_877_103;
const GSS_REQUEST: u32 = 80_877_104;
const PROTOCOL_3: u32 = 196_608;
/// Messages bigger than this aren't followed.
const MAX_MESSAGE: usize = 64 * 1024 * 1024;
const MAX_NAMES: usize = 512;

struct Stmt {
    started_us: u64,
    sql: String,
    /// What came back: the command tag or the error message, and whether it worked.
    result: Option<(bool, String)>,
}

/// What the client sent between two syncs, which the server answers with one ReadyForQuery.
struct Batch {
    sent_us: u64,
    stmts: Vec<Stmt>,
    /// When the server first answered.
    answered_us: Option<u64>,
    /// How many of `stmts` have a result.
    done: usize,
}

pub struct Postgres {
    ctx: Ctx,
    client_buf: Vec<u8>,
    server_buf: Vec<u8>,
    /// Waiting for the untagged startup message.
    startup: bool,
    /// The client asked for SSL or GSS encryption; the server's one-byte answer comes next.
    ssl_reply: bool,
    user: Option<String>,
    database: Option<String>,
    /// Prepared statements by name, and the statement each portal was bound from.
    prepared: HashMap<String, String>,
    portals: HashMap<String, String>,
    /// The batch the client is still building (extended protocol, until Sync).
    open: Option<Batch>,
    pending: VecDeque<Batch>,
    dead: bool,
}

fn cstr(buf: &[u8], at: usize) -> Option<(String, usize)> {
    let end = buf.get(at..)?.iter().position(|b| *b == 0)?;
    Some((String::from_utf8_lossy(&buf[at..at + end]).into_owned(), at + end + 1))
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

impl Postgres {
    pub fn new(ctx: Ctx) -> Self {
        Self {
            ctx,
            client_buf: Vec::new(),
            server_buf: Vec::new(),
            startup: true,
            ssl_reply: false,
            user: None,
            database: None,
            prepared: HashMap::new(),
            portals: HashMap::new(),
            open: None,
            pending: VecDeque::new(),
            dead: false,
        }
    }

    fn client(&mut self, now_us: u64) {
        loop {
            if self.startup {
                if self.client_buf.len() < 8 {
                    return;
                }
                let len = be32(&self.client_buf) as usize;
                if !(8..=10_000).contains(&len) {
                    self.dead = true;
                    return;
                }
                if self.client_buf.len() < len {
                    return;
                }
                let code = be32(&self.client_buf[4..]);
                let body = self.client_buf[8..len].to_vec();
                self.client_buf.drain(..len);
                match code {
                    SSL_REQUEST | GSS_REQUEST => self.ssl_reply = true,
                    PROTOCOL_3 => {
                        let mut at = 0;
                        while let Some((key, next)) = cstr(&body, at) {
                            if key.is_empty() {
                                break;
                            }
                            let Some((value, after)) = cstr(&body, next) else { break };
                            match key.as_str() {
                                "user" => self.user = Some(value),
                                "database" => self.database = Some(value),
                                _ => {}
                            }
                            at = after;
                        }
                        self.startup = false;
                    }
                    _ => {
                        self.dead = true;
                        return;
                    }
                }
                continue;
            }
            if self.client_buf.len() < 5 {
                return;
            }
            let len = be32(&self.client_buf[1..]) as usize;
            if !(4..=MAX_MESSAGE).contains(&len) {
                self.dead = true;
                return;
            }
            if self.client_buf.len() < 1 + len {
                return;
            }
            let tag = self.client_buf[0];
            let body = self.client_buf[5..1 + len].to_vec();
            self.client_buf.drain(..1 + len);
            self.message(tag, &body, now_us);
            if self.dead {
                return;
            }
        }
    }

    fn message(&mut self, tag: u8, body: &[u8], now_us: u64) {
        let redact = self.ctx.redact;
        let batch = |sent_us| Batch {
            sent_us,
            stmts: Vec::new(),
            answered_us: None,
            done: 0,
        };
        match tag {
            // A simple query is a whole batch of its own.
            b'Q' => {
                let sql = cstr(body, 0).map(|(s, _)| s).unwrap_or_default();
                let mut b = batch(now_us);
                b.stmts.push(Stmt {
                    started_us: now_us,
                    sql: show_sql(&sql, redact),
                    result: None,
                });
                self.pending.push_back(b);
            }
            b'P' => {
                if let Some((name, at)) = cstr(body, 0)
                    && let Some((sql, _)) = cstr(body, at)
                    && self.prepared.len() < MAX_NAMES
                {
                    self.prepared.insert(name, show_sql(&sql, redact));
                }
            }
            b'B' => {
                if let Some((portal, at)) = cstr(body, 0)
                    && let Some((stmt, _)) = cstr(body, at)
                    && self.portals.len() < MAX_NAMES
                {
                    self.portals.insert(portal, stmt);
                }
            }
            b'E' => {
                let portal = cstr(body, 0).map(|(p, _)| p).unwrap_or_default();
                let sql = self
                    .portals
                    .get(&portal)
                    .and_then(|stmt| self.prepared.get(stmt))
                    .cloned()
                    .unwrap_or_else(|| "(statement prepared before the capture began)".into());
                self.open.get_or_insert_with(|| batch(now_us)).stmts.push(Stmt {
                    started_us: now_us,
                    sql,
                    result: None,
                });
            }
            b'S' => {
                let mut b = self.open.take().unwrap_or_else(|| batch(now_us));
                b.sent_us = now_us;
                self.pending.push_back(b);
            }
            b'C' => {
                // Close a statement or portal.
                if let Some(&kind) = body.first()
                    && let Some((name, _)) = cstr(body, 1)
                {
                    match kind {
                        b'S' => {
                            self.prepared.remove(&name);
                        }
                        _ => {
                            self.portals.remove(&name);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn server(&mut self, now_us: u64, out: &mut Vec<QueryExchange>) {
        loop {
            if self.ssl_reply {
                let Some(&answer) = self.server_buf.first() else { return };
                self.server_buf.drain(..1);
                self.ssl_reply = false;
                // `S` means the rest is TLS. `N` means carry on in the clear.
                if answer != b'N' {
                    self.dead = true;
                    return;
                }
                continue;
            }
            if self.server_buf.len() < 5 {
                return;
            }
            let len = be32(&self.server_buf[1..]) as usize;
            if !(4..=MAX_MESSAGE).contains(&len) {
                self.dead = true;
                return;
            }
            if self.server_buf.len() < 1 + len {
                return;
            }
            let tag = self.server_buf[0];
            let body = self.server_buf[5..1 + len].to_vec();
            self.server_buf.drain(..1 + len);
            if let Some(front) = self.pending.front_mut() {
                front.answered_us.get_or_insert(now_us);
            }
            match tag {
                b'C' => {
                    let text = cstr(&body, 0).map(|(t, _)| t).unwrap_or_default();
                    self.result(true, text);
                }
                b'I' => self.result(true, "empty query".into()),
                b'E' => {
                    let mut message = String::new();
                    let mut code = String::new();
                    let mut at = 0;
                    while at < body.len() && body[at] != 0 {
                        let field = body[at];
                        let Some((value, next)) = cstr(&body, at + 1) else {
                            break;
                        };
                        match field {
                            b'M' => message = value,
                            b'C' => code = value,
                            _ => {}
                        }
                        at = next;
                    }
                    let text = if code.is_empty() {
                        message
                    } else {
                        format!("{code} {message}")
                    };
                    self.result(false, text);
                }
                b'Z' => {
                    if let Some(batch) = self.pending.pop_front() {
                        out.extend(self.report(batch));
                    }
                }
                // COPY moves raw rows that don't follow the message framing we rely on.
                b'G' | b'H' | b'W' => {
                    self.dead = true;
                    return;
                }
                _ => {}
            }
        }
    }

    /// Records the outcome of the next statement of the batch the server is answering.
    fn result(&mut self, ok: bool, text: String) {
        let Some(batch) = self.pending.front_mut() else { return };
        if let Some(stmt) = batch.stmts.get_mut(batch.done) {
            stmt.result = Some((ok, text));
            batch.done += 1;
        }
    }

    fn report(&mut self, batch: Batch) -> Vec<QueryExchange> {
        let latency = batch.answered_us.map_or(0, |at| at.saturating_sub(batch.sent_us));
        let (user, database) = (self.user.clone(), self.database.clone());
        let mut out = Vec::new();
        for stmt in batch.stmts {
            // Statements after an error never ran.
            let Some((ok, result)) = stmt.result else { continue };
            let operation = operation_of(&stmt.sql);
            out.push(self.ctx.exchange(
                "postgres",
                stmt.started_us,
                latency,
                operation,
                stmt.sql,
                ok,
                result,
                user.clone(),
                database.clone(),
            ));
        }
        out
    }

    fn unanswered(&mut self, batch: Batch) -> Vec<QueryExchange> {
        let (user, database) = (self.user.clone(), self.database.clone());
        let mut out = Vec::new();
        for stmt in batch.stmts {
            let (ok, result) = stmt.result.unwrap_or((false, "no reply".into()));
            let operation = operation_of(&stmt.sql);
            out.push(self.ctx.exchange(
                "postgres",
                stmt.started_us,
                0,
                operation,
                stmt.sql,
                ok,
                result,
                user.clone(),
                database.clone(),
            ));
        }
        out
    }
}

impl Reader for Postgres {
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
            .pending
            .front()
            .is_some_and(|b| now_us.saturating_sub(b.sent_us) > UNANSWERED_US)
        {
            if let Some(batch) = self.pending.pop_front() {
                out.extend(self.unanswered(batch));
            }
        }
        out
    }

    fn flush(&mut self) -> Vec<QueryExchange> {
        let batches: Vec<_> = self.pending.drain(..).collect();
        batches.into_iter().flat_map(|b| self.unanswered(b)).collect()
    }

    fn is_dead(&self) -> bool {
        self.dead
    }
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr};

    use super::*;

    fn pg(redact: bool) -> Postgres {
        Postgres::new(Ctx::new(
            (IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)), 40000),
            (IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2)), 5432),
            "n",
            redact,
        ))
    }

    fn startup() -> Vec<u8> {
        let mut body = PROTOCOL_3.to_be_bytes().to_vec();
        body.extend_from_slice(b"user\0app\0database\0shop\0\0");
        let mut m = ((body.len() + 4) as u32).to_be_bytes().to_vec();
        m.extend(body);
        m
    }

    fn msg(tag: u8, body: &[u8]) -> Vec<u8> {
        let mut m = vec![tag];
        m.extend_from_slice(&((body.len() + 4) as u32).to_be_bytes());
        m.extend_from_slice(body);
        m
    }

    fn query(sql: &str) -> Vec<u8> {
        let mut body = sql.as_bytes().to_vec();
        body.push(0);
        msg(b'Q', &body)
    }

    fn complete(tag: &str) -> Vec<u8> {
        let mut body = tag.as_bytes().to_vec();
        body.push(0);
        msg(b'C', &body)
    }

    fn ready() -> Vec<u8> {
        msg(b'Z', b"I")
    }

    fn error(code: &str, text: &str) -> Vec<u8> {
        let mut body = vec![b'S'];
        body.extend_from_slice(b"ERROR\0");
        body.push(b'C');
        body.extend_from_slice(code.as_bytes());
        body.push(0);
        body.push(b'M');
        body.extend_from_slice(text.as_bytes());
        body.extend_from_slice(&[0, 0]);
        msg(b'E', &body)
    }

    fn opened() -> Postgres {
        let mut p = pg(true);
        p.feed(true, &startup(), 1);
        // The server's greeting: AuthenticationOk and ReadyForQuery.
        let mut hello = msg(b'R', &[0, 0, 0, 0]);
        hello.extend(ready());
        p.feed(false, &hello, 2);
        p
    }

    #[test]
    fn a_simple_query_reports_its_tag_user_and_database() {
        let mut p = opened();
        p.feed(true, &query("SELECT * FROM orders WHERE id = 42"), 1_000);
        let mut reply = msg(b'T', &[0, 0]);
        reply.extend(msg(b'D', &[0, 0]));
        reply.extend(complete("SELECT 1"));
        reply.extend(ready());
        let got = p.feed(false, &reply, 4_000);
        assert_eq!(got.len(), 1);
        let q = &got[0];
        assert_eq!((q.protocol.as_str(), q.operation.as_str()), ("postgres", "SELECT"));
        assert_eq!(q.statement, "SELECT * FROM orders WHERE id = ?");
        assert_eq!(q.result, "SELECT 1");
        assert!(q.ok);
        assert_eq!(q.latency_us, 3_000);
        assert_eq!((q.user.as_deref(), q.database.as_deref()), (Some("app"), Some("shop")));
    }

    #[test]
    fn errors_are_reported_with_their_code_and_message() {
        let mut p = opened();
        p.feed(true, &query("SELECT * FROM nope"), 10);
        let mut reply = error("42P01", "relation \"nope\" does not exist");
        reply.extend(ready());
        let got = p.feed(false, &reply, 20);
        assert!(!got[0].ok);
        assert_eq!(got[0].result, "42P01 relation \"nope\" does not exist");
    }

    #[test]
    fn the_extended_protocol_uses_the_prepared_statement_text() {
        let mut p = opened();
        let mut parse = b"s1\0".to_vec();
        parse.extend_from_slice(b"UPDATE t SET a = $1 WHERE id = $2\0");
        parse.extend_from_slice(&[0, 0]);
        let mut bind = b"\0s1\0".to_vec();
        bind.extend_from_slice(&[0; 8]);
        let mut send = msg(b'P', &parse);
        send.extend(msg(b'B', &bind));
        send.extend(msg(b'E', b"\0\0\0\0\0"));
        send.extend(msg(b'S', b""));
        p.feed(true, &send, 100);
        let mut reply = msg(b'1', b"");
        reply.extend(msg(b'2', b""));
        reply.extend(complete("UPDATE 3"));
        reply.extend(ready());
        let got = p.feed(false, &reply, 900);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].statement, "UPDATE t SET a = $1 WHERE id = $2");
        assert_eq!(got[0].operation, "UPDATE");
        assert_eq!(got[0].result, "UPDATE 3");
    }

    #[test]
    fn a_bound_statement_runs_again_without_a_new_parse() {
        let mut p = opened();
        let mut parse = b"s1\0SELECT $1\0\0\0".to_vec();
        p.feed(
            true,
            &{
                let mut m = msg(b'P', &parse);
                m.extend(msg(b'S', b""));
                m
            },
            10,
        );
        parse.clear();
        p.feed(
            false,
            &{
                let mut m = msg(b'1', b"");
                m.extend(ready());
                m
            },
            20,
        );
        for round in 0..2u64 {
            let mut send = msg(b'B', b"\0s1\0\0\0\0\0\0\0\0\0");
            send.extend(msg(b'E', b"\0\0\0\0\0"));
            send.extend(msg(b'S', b""));
            p.feed(true, &send, 100 + round);
            let mut reply = complete("SELECT 1");
            reply.extend(ready());
            let got = p.feed(false, &reply, 200 + round);
            assert_eq!(got[0].statement, "SELECT $1");
        }
    }

    #[test]
    fn statements_after_an_error_in_one_batch_are_not_reported() {
        let mut p = opened();
        let mut send = Vec::new();
        for sql in ["SELECT 1", "SELECT boom", "SELECT 3"] {
            let mut parse = b"\0".to_vec();
            parse.extend_from_slice(sql.as_bytes());
            parse.extend_from_slice(&[0, 0, 0]);
            send.extend(msg(b'P', &parse));
            send.extend(msg(b'B', b"\0\0\0\0\0\0\0\0\0\0"));
            send.extend(msg(b'E', b"\0\0\0\0\0"));
        }
        send.extend(msg(b'S', b""));
        p.feed(true, &send, 5);
        // Parse replaces the unnamed statement each time, so all three run SELECT 3 here; what
        // matters is that the batch ends at the error.
        let mut reply = complete("SELECT 1");
        reply.extend(error("22012", "division by zero"));
        reply.extend(ready());
        let got = p.feed(false, &reply, 9);
        assert_eq!(got.len(), 2);
        assert!(got[0].ok && !got[1].ok);
    }

    #[test]
    fn passwords_are_never_kept() {
        let mut p = pg(false);
        p.feed(true, &startup(), 1);
        p.feed(true, &msg(b'p', b"hunter2\0"), 2);
        p.feed(true, &query("SELECT 'x'"), 3);
        let mut reply = complete("SELECT 1");
        reply.extend(ready());
        let got = p.feed(false, &reply, 4);
        assert_eq!(got.len(), 1);
        assert!(!got[0].statement.contains("hunter2"));
        assert_eq!(got[0].statement, "SELECT 'x'", "redaction was off");
    }

    #[test]
    fn a_connection_that_turns_to_tls_is_dropped() {
        let mut p = pg(true);
        let mut ssl = 8u32.to_be_bytes().to_vec();
        ssl.extend_from_slice(&SSL_REQUEST.to_be_bytes());
        p.feed(true, &ssl, 1);
        p.feed(false, b"S", 2);
        assert!(p.is_dead());
    }

    #[test]
    fn declining_tls_carries_on_in_the_clear() {
        let mut p = pg(true);
        let mut ssl = 8u32.to_be_bytes().to_vec();
        ssl.extend_from_slice(&SSL_REQUEST.to_be_bytes());
        p.feed(true, &ssl, 1);
        p.feed(false, b"N", 2);
        p.feed(true, &startup(), 3);
        p.feed(true, &query("SELECT 1"), 4);
        let mut reply = complete("SELECT 1");
        reply.extend(ready());
        assert_eq!(p.feed(false, &reply, 5).len(), 1);
    }

    #[test]
    fn messages_split_across_segments_are_joined() {
        let mut p = opened();
        let q = query("DELETE FROM t");
        for chunk in q.chunks(3) {
            p.feed(true, chunk, 7);
        }
        let mut reply = complete("DELETE 2");
        reply.extend(ready());
        let (a, b) = reply.split_at(4);
        assert!(p.feed(false, a, 8).is_empty());
        assert_eq!(p.feed(false, b, 9)[0].result, "DELETE 2");
    }

    #[test]
    fn unanswered_statements_expire() {
        let mut p = opened();
        p.feed(true, &query("SELECT pg_sleep(100)"), 1_000);
        assert!(p.expire(1_000_000).is_empty());
        let got = p.expire(40_000_000);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].result, "no reply");
    }

    #[test]
    fn nonsense_kills_the_reader() {
        let mut p = pg(true);
        p.feed(true, &[0xff; 16], 1);
        assert!(p.is_dead());
    }
}
