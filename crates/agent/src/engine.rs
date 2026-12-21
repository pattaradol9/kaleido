//! Turns captured packets into events: HTTP exchanges and DNS lookups.

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::IpAddr;

use kaleido_observe_proto::{Body, DnsExchange, Endpoint, Event, HttpExchange};

use crate::db::{self, Proto, Reader, Sniff};
use crate::dns;
use crate::h2::{self, H2Flow};
use crate::http::{self, Message, Parser, Role, StartLine};
use crate::packet::{self, ACK, FIN, RST, SYN, Transport};
use crate::reassembly::Reassembler;

/// A request nobody answered is reported after this long.
const UNANSWERED_US: u64 = 30_000_000;
/// A connection that stays silent this long is forgotten.
const IDLE_US: u64 = 120_000_000;
/// The same exchange is seen again when it is captured at two points; this is how long we remember.
const DEDUP_US: u64 = 60_000_000;
const MAX_FLOWS: usize = 20_000;
const MAX_DEDUP: usize = 100_000;
const MAX_DNS: usize = 10_000;
/// Global cap on buffered out-of-order TCP bytes across all flows (keeps RSS inside the 256Mi limit).
const MAX_TOTAL_PENDING: usize = 64 * 1024 * 1024;

pub type Addr = (IpAddr, u16);

pub fn ep((ip, port): Addr) -> Endpoint {
    Endpoint {
        ip: ip.to_string(),
        port,
    }
}

/// FNV-1a, so ids agree between agents without depending on the standard hasher.
pub fn fnv(parts: &[&[u8]]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for part in parts {
        for b in *part {
            h ^= u64::from(*b);
            h = h.wrapping_mul(0x100000001b3);
        }
        h ^= 0xff;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

pub fn ip_bytes(ip: IpAddr) -> Vec<u8> {
    match ip {
        IpAddr::V4(v) => v.octets().to_vec(),
        IpAddr::V6(v) => v.octets().to_vec(),
    }
}

/// Remembers ids for a while so an exchange seen at two capture points is reported once.
#[derive(Default)]
struct Dedup {
    seen: HashSet<u64>,
    order: VecDeque<(u64, u64)>,
}

impl Dedup {
    fn first(&mut self, id: u64, now_us: u64) -> bool {
        while let Some(&(at, old)) = self.order.front() {
            if self.order.len() < MAX_DEDUP && now_us.saturating_sub(at) < DEDUP_US {
                break;
            }
            self.order.pop_front();
            self.seen.remove(&old);
        }
        let fresh = self.seen.insert(id);
        if fresh {
            self.order.push_back((now_us, id));
        }
        fresh
    }
}

struct DbFlow {
    client: Addr,
    reader: Box<dyn Reader>,
}

fn reader(proto: Proto, ctx: db::Ctx) -> Box<dyn Reader> {
    match proto {
        Proto::Redis => Box::new(crate::redis::Redis::new(ctx)),
        Proto::Postgres => Box::new(crate::pg::Postgres::new(ctx)),
        Proto::Mysql => Box::new(crate::mysql::Mysql::new(ctx)),
    }
}

fn queries(list: Vec<kaleido_observe_proto::QueryExchange>) -> Vec<Event> {
    list.into_iter().map(|q| Event::Query(Box::new(q))).collect()
}

struct HttpFlow {
    client: Addr,
    server: Addr,
    requests: Parser,
    responses: Parser,
    /// Requests read in full that wait for their response.
    waiting: VecDeque<Message>,
}

enum Kind {
    /// Not enough bytes yet to know what this is.
    Unknown {
        held: Vec<u8>,
        held_from: usize,
    },
    Http(Box<HttpFlow>),
    /// Cleartext HTTP/2, which includes gRPC.
    H2(Box<H2Flow>),
    /// A database: Redis, PostgreSQL or MySQL.
    Db(Box<DbFlow>),
    /// Something we don't read (TLS, a database…).
    Other,
}

struct Flow {
    /// `streams[0]` carries `a -> b`, `streams[1]` carries `b -> a`.
    streams: [Reassembler; 2],
    kind: Kind,
    last_us: u64,
    fin: [bool; 2],
}

/// A connection followed through a process's OpenSSL calls.
struct TlsFlow {
    flow: Flow,
    /// The process whose view is followed. Both ends of a connection on one node would otherwise
    /// feed the same stream twice.
    observer: u32,
}

/// Filler for bytes the eBPF side had to drop, so the stream keeps its framing; past this much in
/// one go the connection is given up on.
const MAX_FILL: usize = 1 << 20;

struct PendingDns {
    at_us: u64,
    server: Addr,
    query: dns::Message,
}

pub struct Engine {
    node: String,
    redact: bool,
    flows: HashMap<(Addr, Addr), Flow>,
    /// Connections read as plaintext inside a process, apart from the packets of the same
    /// connection, which are encrypted.
    tls_flows: HashMap<(Addr, Addr), TlsFlow>,
    dns: HashMap<(IpAddr, u16, u16), PendingDns>,
    dedup: Dedup,
    total_pending_bytes: usize,
}

impl Engine {
    pub fn new(node: impl Into<String>, redact: bool) -> Self {
        Self {
            node: node.into(),
            redact,
            flows: HashMap::new(),
            tls_flows: HashMap::new(),
            dns: HashMap::new(),
            dedup: Dedup::default(),
            total_pending_bytes: 0,
        }
    }

    /// What the engine was made with, to build a fresh one.
    pub fn settings(&self) -> (String, bool) {
        (self.node.clone(), self.redact)
    }

    #[cfg(test)]
    pub fn flow_count(&self) -> usize {
        self.flows.len()
    }

    /// Handles plaintext read from a process.
    pub fn plaintext(&mut self, chunk: &crate::tls::Chunk) -> Vec<Event> {
        use crate::tls::Dir;
        let (src, dst) = chunk.path();
        let (key, dir) = if src <= dst { ((src, dst), 0) } else { ((dst, src), 1) };
        let mut out = Vec::new();
        if chunk.dir == Dir::Close {
            if self.tls_flows.get(&key).is_some_and(|t| t.observer == chunk.pid)
                && let Some(mut tls) = self.tls_flows.remove(&key)
            {
                out.extend(flush_flow(&mut tls.flow, &self.node));
            }
            mark_tls(&mut out);
            return self.dedupe(out, chunk.ts_us);
        }
        if !self.tls_flows.contains_key(&key) && self.tls_flows.len() >= MAX_FLOWS {
            return out;
        }
        let tls = self.tls_flows.entry(key).or_insert_with(|| TlsFlow {
            observer: chunk.pid,
            flow: Flow {
                streams: Default::default(),
                kind: Kind::Unknown {
                    held: Vec::new(),
                    held_from: dir,
                },
                last_us: chunk.ts_us,
                fin: [false; 2],
            },
        });
        if tls.observer != chunk.pid || matches!(tls.flow.kind, Kind::Other) {
            return out;
        }
        tls.flow.last_us = chunk.ts_us;
        let mut bytes = chunk.data.clone();
        if chunk.lost as usize > MAX_FILL {
            tls.flow.kind = Kind::Other;
            return out;
        }
        bytes.resize(bytes.len() + chunk.lost as usize, 0);
        if !bytes.is_empty() {
            out.extend(feed(
                &mut tls.flow,
                dir,
                bytes,
                src,
                dst,
                chunk.ts_us,
                self.redact,
                &self.node,
            ));
        }
        mark_tls(&mut out);
        self.dedupe(out, chunk.ts_us)
    }

    /// Handles one packet that starts at its IP header.
    pub fn packet(&mut self, data: &[u8], now_us: u64) -> Vec<Event> {
        let Some(pkt) = packet::parse(data) else {
            return Vec::new();
        };
        let (src, dst) = ((pkt.src, pkt.src_port), (pkt.dst, pkt.dst_port));
        match pkt.transport {
            Transport::Udp { payload } => {
                if src.1 == 53 || dst.1 == 53 {
                    self.dns_packet(src, dst, payload, now_us)
                } else {
                    Vec::new()
                }
            }
            Transport::Tcp { seq, flags, payload } => self.tcp_packet(src, dst, seq, flags, payload, now_us),
        }
    }

    fn tcp_packet(&mut self, src: Addr, dst: Addr, seq: u32, flags: u8, payload: &[u8], now_us: u64) -> Vec<Event> {
        let (key, dir) = if src <= dst { ((src, dst), 0) } else { ((dst, src), 1) };
        let mut out = Vec::new();
        // A SYN that opens a connection, on a pair of addresses still being followed: the end of
        // the earlier connection went unseen. Its sequence numbers and half-read messages mean
        // nothing to the new one, so what it still owed is reported and the new one starts clean.
        if flags & SYN != 0
            && flags & ACK == 0
            && let Some(mut old) = self.flows.remove(&key)
        {
            out.extend(flush_flow(&mut old, &self.node));
        }
        if !self.flows.contains_key(&key) {
            // A new connection is tracked from its SYN, which pins the sequence numbers; one we join
            // late from its first data. A bare ACK or FIN isn't worth a slot.
            if (payload.is_empty() && flags & SYN == 0) || self.flows.len() >= MAX_FLOWS {
                return self.dedupe(out, now_us);
            }
            self.flows.insert(
                key,
                Flow {
                    streams: Default::default(),
                    kind: Kind::Unknown {
                        held: Vec::new(),
                        held_from: dir,
                    },
                    last_us: now_us,
                    fin: [false; 2],
                },
            );
        }
        let redact = self.redact;
        let flow = self.flows.get_mut(&key).expect("flow was just inserted");
        flow.last_us = now_us;

        if matches!(flow.kind, Kind::Other) {
            // Nothing to read, but still watch for the end of the connection.
        } else {
            let before = flow.streams[dir].pending_bytes();
            let bytes = flow.streams[dir].push(seq, flags & SYN != 0, payload);
            let after = flow.streams[dir].pending_bytes();
            if after >= before {
                self.total_pending_bytes = self.total_pending_bytes.saturating_add(after - before);
            } else {
                self.total_pending_bytes = self.total_pending_bytes.saturating_sub(before - after);
            }
            if self.total_pending_bytes > MAX_TOTAL_PENDING {
                let cleared = flow.streams[dir].clear_pending();
                self.total_pending_bytes = self.total_pending_bytes.saturating_sub(cleared);
            }
            if !bytes.is_empty() {
                out.extend(feed(flow, dir, bytes, src, dst, now_us, redact, &self.node));
            }
        }
        let mut gone = false;
        if flags & RST != 0 {
            gone = true;
        } else if flags & FIN != 0 {
            flow.fin[dir] = true;
            if let Kind::Http(http) = &mut flow.kind {
                // The server hanging up ends a response that had no length.
                let server_dir = if http.server == key.0 { 0 } else { 1 };
                if dir == server_dir
                    && let Some(resp) = http.responses.close(now_us)
                {
                    out.extend(exchange(http, Some(resp), &self.node));
                }
            }
            gone = flow.fin[0] && flow.fin[1];
        }
        if gone && let Some(mut flow) = self.flows.remove(&key) {
            let released = flow.streams[0].pending_bytes() + flow.streams[1].pending_bytes();
            self.total_pending_bytes = self.total_pending_bytes.saturating_sub(released);
            out.extend(flush_flow(&mut flow, &self.node));
        }
        self.dedupe(out, now_us)
    }

    fn dns_packet(&mut self, src: Addr, dst: Addr, payload: &[u8], now_us: u64) -> Vec<Event> {
        let Some(msg) = dns::parse(payload) else {
            return Vec::new();
        };
        if !msg.response {
            let key = (src.0, src.1, msg.id);
            if !self.dns.contains_key(&key) && self.dns.len() >= MAX_DNS {
                return Vec::new();
            }
            self.dns.insert(
                key,
                PendingDns {
                    at_us: now_us,
                    server: dst,
                    query: msg,
                },
            );
            return Vec::new();
        }
        let key = (dst.0, dst.1, msg.id);
        let (at_us, latency_us, server) = match self.dns.remove(&key) {
            Some(q) => (q.at_us, now_us.saturating_sub(q.at_us), q.server),
            None => (now_us, 0, src),
        };
        let event = self.dns_event((dst.0, dst.1), server, at_us, latency_us, &msg, true);
        self.dedupe(vec![event], now_us)
    }

    fn dns_event(
        &self,
        client: Addr,
        server: Addr,
        at_us: u64,
        latency_us: u64,
        msg: &dns::Message,
        answered: bool,
    ) -> Event {
        let id = fnv(&[
            b"dns",
            &ip_bytes(client.0),
            &client.1.to_be_bytes(),
            &msg.id.to_be_bytes(),
        ]);
        Event::Dns(Box::new(DnsExchange {
            id,
            node: self.node.clone(),
            time_ms: at_us / 1000,
            latency_us,
            client: ep(client),
            server: ep(server),
            name: msg.name.clone(),
            qtype: msg.qtype.clone(),
            rcode: answered.then(|| msg.rcode.clone()),
            answers: msg.answers.clone(),
        }))
    }

    fn dedupe(&mut self, events: Vec<Event>, now_us: u64) -> Vec<Event> {
        events
            .into_iter()
            .filter(|event| match event {
                Event::Http(h) => self.dedup.first(h.id, now_us),
                Event::Dns(d) => self.dedup.first(d.id, now_us),
                Event::Query(q) => self.dedup.first(q.id, now_us),
                _ => true,
            })
            .collect()
    }

    /// Reports requests that never got an answer and forgets idle connections. Call it about once
    /// a second.
    pub fn sweep(&mut self, now_us: u64) -> Vec<Event> {
        let mut out = Vec::new();
        for flow in self.flows.values_mut() {
            out.extend(expire_flow(flow, now_us, &self.node));
        }
        for tls in self.tls_flows.values_mut() {
            let mut events = expire_flow(&mut tls.flow, now_us, &self.node);
            mark_tls(&mut events);
            out.extend(events);
        }
        let idle: Vec<_> = self
            .flows
            .iter()
            .filter(|(_, f)| now_us.saturating_sub(f.last_us) > IDLE_US)
            .map(|(k, _)| *k)
            .collect();
        for key in idle {
            if let Some(mut flow) = self.flows.remove(&key) {
                let released = flow.streams[0].pending_bytes() + flow.streams[1].pending_bytes();
                self.total_pending_bytes = self.total_pending_bytes.saturating_sub(released);
                out.extend(flush_flow(&mut flow, &self.node));
            }
        }
        let idle: Vec<_> = self
            .tls_flows
            .iter()
            .filter(|(_, t)| now_us.saturating_sub(t.flow.last_us) > IDLE_US)
            .map(|(k, _)| *k)
            .collect();
        for key in idle {
            if let Some(mut tls) = self.tls_flows.remove(&key) {
                let mut events = flush_flow(&mut tls.flow, &self.node);
                mark_tls(&mut events);
                out.extend(events);
            }
        }
        let stale: Vec<_> = self
            .dns
            .iter()
            .filter(|(_, q)| now_us.saturating_sub(q.at_us) > 5_000_000)
            .map(|(k, _)| *k)
            .collect();
        for key in stale {
            if let Some(q) = self.dns.remove(&key) {
                let client = (key.0, key.1);
                out.push(self.dns_event(client, q.server, q.at_us, 0, &q.query, false));
            }
        }
        self.dedupe(out, now_us)
    }
}

/// Says of events that they were read from inside a process, past the encryption.
fn mark_tls(events: &mut [Event]) {
    for event in events {
        match event {
            Event::Http(h) => h.tls = true,
            Event::Query(q) => q.tls = true,
            _ => {}
        }
    }
}

/// Reports requests that have waited too long for an answer.
fn expire_flow(flow: &mut Flow, now_us: u64, node: &str) -> Vec<Event> {
    let mut out = Vec::new();
    match &mut flow.kind {
        Kind::Db(db) => out.extend(queries(db.reader.expire(now_us))),
        Kind::H2(h2) => out.extend(h2.expire(now_us).into_iter().map(|x| Event::Http(Box::new(x)))),
        Kind::Http(http) => {
            while http
                .waiting
                .front()
                .is_some_and(|req| now_us.saturating_sub(req.finished_us) > UNANSWERED_US)
            {
                let Some(req) = http.waiting.pop_front() else { break };
                // Responses come in the order of their requests, so one being read now answers
                // this request: a stream of events or a slow download was answered, and is
                // reported with what has come of it rather than as a request nobody answered.
                let started = http.responses.take_started(now_us);
                if started.is_none() {
                    // Never answered: its place among the responses still expected goes with it.
                    http.responses.head_requests.pop_front();
                }
                out.push(build(http, req, started, node));
            }
        }
        _ => {}
    }
    out
}

/// Reports what a connection still owes when it ends.
fn flush_flow(flow: &mut Flow, node: &str) -> Vec<Event> {
    match &mut flow.kind {
        Kind::Http(http) => flush(http, node),
        Kind::H2(h2) => h2.flush().into_iter().map(|x| Event::Http(Box::new(x))).collect(),
        Kind::Db(db) => queries(db.reader.flush()),
        _ => Vec::new(),
    }
}

#[allow(clippy::too_many_arguments)]
fn feed(
    flow: &mut Flow,
    dir: usize,
    bytes: Vec<u8>,
    src: Addr,
    dst: Addr,
    now_us: u64,
    redact: bool,
    node: &str,
) -> Vec<Event> {
    if let Kind::Unknown { held, held_from } = &mut flow.kind {
        if held.is_empty() {
            *held_from = dir;
        }
        // Bytes from the two directions can't be mixed while we are still guessing.
        if *held_from != dir {
            return Vec::new();
        }
        held.extend_from_slice(&bytes);
        // HTTP/2 starts with a fixed preface; wait for all of it before deciding.
        if held.starts_with(h2::PREFACE) {
            let mut flow_h2 = H2Flow::new(src, dst, redact, node);
            let first = std::mem::take(held);
            let out = flow_h2.feed(true, &first, now_us);
            flow.kind = if flow_h2.is_dead() {
                Kind::Other
            } else {
                Kind::H2(Box::new(flow_h2))
            };
            return out.into_iter().map(|x| Event::Http(Box::new(x))).collect();
        }
        if held.len() < h2::PREFACE.len() && h2::PREFACE.starts_with(held) {
            return Vec::new();
        }
        // Databases: Redis and Postgres clients speak first, MySQL's server does.
        match db::sniff(held) {
            Sniff::Is(proto, sender_is_client) => {
                let (client, server) = if sender_is_client { (src, dst) } else { (dst, src) };
                let mut reader = reader(proto, db::Ctx::new(client, server, node, redact));
                let first = std::mem::take(held);
                let out = queries(reader.feed(sender_is_client, &first, now_us));
                flow.kind = if reader.is_dead() {
                    Kind::Other
                } else {
                    Kind::Db(Box::new(DbFlow { client, reader }))
                };
                return out;
            }
            Sniff::Need => return Vec::new(),
            Sniff::No => {}
        }
        match http::sniff(held) {
            Err(()) => return Vec::new(),
            Ok(None) => {
                flow.kind = Kind::Other;
                return Vec::new();
            }
            Ok(Some(is_request)) => {
                let (client, server) = if is_request { (src, dst) } else { (dst, src) };
                let mut http = HttpFlow {
                    client,
                    server,
                    requests: Parser::new(Role::Requests, redact),
                    responses: Parser::new(Role::Responses, redact),
                    waiting: VecDeque::new(),
                };
                let first = std::mem::take(held);
                let out = on_data(&mut http, is_request, &first, now_us, node);
                flow.kind = Kind::Http(Box::new(http));
                return out;
            }
        }
    }
    if let Kind::Db(db) = &mut flow.kind {
        let out = queries(db.reader.feed(src == db.client, &bytes, now_us));
        if db.reader.is_dead() {
            flow.kind = Kind::Other;
        }
        return out;
    }
    if let Kind::H2(h2) = &mut flow.kind {
        let out = h2.feed(src == h2.client, &bytes, now_us);
        if h2.is_dead() {
            flow.kind = Kind::Other;
        }
        return out.into_iter().map(|x| Event::Http(Box::new(x))).collect();
    }
    let Kind::Http(http) = &mut flow.kind else {
        return Vec::new();
    };
    let from_client = src == http.client;
    let out = on_data(http, from_client, &bytes, now_us, node);
    if http.requests.is_dead() && http.responses.is_dead() {
        flow.kind = Kind::Other;
    }
    out
}

fn on_data(http: &mut HttpFlow, from_client: bool, bytes: &[u8], now_us: u64, node: &str) -> Vec<Event> {
    let mut out = Vec::new();
    if from_client {
        for req in http.requests.feed(bytes, now_us) {
            let is_head = matches!(&req.start, StartLine::Request { method, .. } if method == "HEAD");
            http.responses.head_requests.push_back(is_head);
            http.waiting.push_back(req);
        }
    } else {
        for resp in http.responses.feed(bytes, now_us) {
            out.extend(exchange(http, Some(resp), node));
        }
        // Once the responses can't be read (the connection became a WebSocket, or went out of
        // step), later requests could only ever be reported as unanswered: stop reading them too.
        if http.responses.is_dead() {
            http.requests.stop();
        }
    }
    out
}

/// Pairs a response with the oldest waiting request.
fn exchange(http: &mut HttpFlow, resp: Option<Message>, node: &str) -> Option<Event> {
    let req = http.waiting.pop_front()?;
    Some(build(http, req, resp, node))
}

/// Reports every request still waiting, without a response.
fn flush(http: &mut HttpFlow, node: &str) -> Vec<Event> {
    let waiting: Vec<_> = http.waiting.drain(..).collect();
    waiting.into_iter().map(|req| build(http, req, None, node)).collect()
}

fn build(http: &HttpFlow, req: Message, resp: Option<Message>, node: &str) -> Event {
    let StartLine::Request { method, path, version } = req.start else {
        unreachable!("only requests wait for responses")
    };
    let (status, reason, response_headers, response_body, latency_us) = match resp {
        Some(Message {
            start: StartLine::Response { status, reason, .. },
            headers,
            body,
            started_us,
            ..
        }) => (
            status,
            reason,
            headers,
            body,
            started_us.saturating_sub(req.finished_us),
        ),
        _ => (0, String::new(), Vec::new(), Body::default(), 0),
    };
    // What was asked goes into the id with where in the connection it was asked. The place alone
    // is not enough: a client's port is soon used for another connection, whose first request sits
    // at the same offset, and would be dropped as a second sighting of the earlier one. The
    // request reads the same at every capture point, which only differ in the addresses.
    let host = req
        .headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("host"))
        .map_or("", |(_, value)| value.as_str());
    let id = fnv(&[
        b"http",
        &ip_bytes(http.client.0),
        &http.client.1.to_be_bytes(),
        &req.offset.to_be_bytes(),
        method.as_bytes(),
        path.as_bytes(),
        host.as_bytes(),
    ]);
    Event::Http(Box::new(HttpExchange {
        id,
        node: node.to_string(),
        time_ms: req.started_us / 1000,
        latency_us,
        client: ep(http.client),
        server: ep(http.server),
        method,
        path,
        version,
        request_headers: req.headers,
        request_body: req.body,
        status,
        reason,
        response_headers,
        response_body,
        grpc_status: None,
        tls: false,
        mesh: None,
    }))
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;
    use crate::packet::build::{tcp, udp};

    const C: (Ipv4Addr, u16) = (Ipv4Addr::new(10, 0, 1, 5), 41000);
    const S: (Ipv4Addr, u16) = (Ipv4Addr::new(10, 0, 2, 9), 8080);
    const PSH: u8 = 0x18;

    fn http_events(events: Vec<Event>) -> Vec<HttpExchange> {
        events
            .into_iter()
            .filter_map(|e| if let Event::Http(h) = e { Some(*h) } else { None })
            .collect()
    }

    #[test]
    fn pairs_a_request_with_its_response() {
        let mut e = Engine::new("node-a", true);
        let req = b"GET /health HTTP/1.1\r\nHost: api\r\n\r\n";
        let resp = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok";
        assert!(e.packet(&tcp(C, S, 100, SYN, b""), 1_000).is_empty());
        assert!(e.packet(&tcp(C, S, 101, PSH, req), 2_000).is_empty());
        let got = http_events(e.packet(&tcp(S, C, 500, PSH, resp), 7_000));
        assert_eq!(got.len(), 1);
        let x = &got[0];
        assert_eq!((x.method.as_str(), x.path.as_str(), x.status), ("GET", "/health", 200));
        assert_eq!(x.client.ip, "10.0.1.5");
        assert_eq!(x.server.port, 8080);
        assert_eq!(x.response_body.text, "ok");
        assert_eq!(x.latency_us, 5_000);
        assert_eq!(x.time_ms, 2);
        assert_eq!(x.node, "node-a");
    }

    #[test]
    fn works_when_the_response_is_the_first_thing_seen() {
        let mut e = Engine::new("n", true);
        // The capture joined mid-conversation: the request went by unseen, so there is no pair.
        let got = e.packet(&tcp(S, C, 500, PSH, b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n"), 1);
        assert!(http_events(got).is_empty());
    }

    #[test]
    fn handles_segments_out_of_order_and_duplicated() {
        let mut e = Engine::new("n", true);
        let req = b"POST /x HTTP/1.1\r\nContent-Length: 4\r\n\r\nabcd";
        let (a, b) = req.split_at(20);
        e.packet(&tcp(C, S, 999, SYN, b""), 0);
        e.packet(&tcp(C, S, 1000 + 20, PSH, b), 1); // wrong order: the gap is filled later
        e.packet(&tcp(C, S, 1000, PSH, a), 2);
        e.packet(&tcp(C, S, 1000, PSH, a), 2); // retransmission
        let got = http_events(e.packet(
            &tcp(S, C, 1, PSH, b"HTTP/1.1 201 Created\r\nContent-Length: 0\r\n\r\n"),
            3,
        ));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].request_body.text, "abcd");
        assert_eq!(got[0].status, 201);
    }

    #[test]
    fn keep_alive_connections_yield_one_exchange_per_request() {
        let mut e = Engine::new("n", true);
        let mut seq_c = 1;
        let mut seq_s = 1;
        let mut all = Vec::new();
        for i in 0..3 {
            let req = format!("GET /{i} HTTP/1.1\r\n\r\n");
            let resp = format!("HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\n{i}");
            e.packet(&tcp(C, S, seq_c, PSH, req.as_bytes()), 10 * i);
            seq_c += req.len() as u32;
            all.extend(http_events(
                e.packet(&tcp(S, C, seq_s, PSH, resp.as_bytes()), 10 * i + 1),
            ));
            seq_s += resp.len() as u32;
        }
        let paths: Vec<_> = all.iter().map(|x| x.path.as_str()).collect();
        assert_eq!(paths, ["/0", "/1", "/2"]);
    }

    #[test]
    fn the_same_exchange_seen_twice_is_reported_once() {
        let mut e = Engine::new("n", true);
        // Once with the service address as the destination, once after kube-proxy rewrote it.
        let svc = (Ipv4Addr::new(10, 96, 0, 7), 80);
        let req = b"GET / HTTP/1.1\r\n\r\n";
        let resp = b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n";
        e.packet(&tcp(C, svc, 1, PSH, req), 1);
        e.packet(&tcp(C, S, 1, PSH, req), 1);
        let first = http_events(e.packet(&tcp(svc, C, 1, PSH, resp), 2));
        let second = http_events(e.packet(&tcp(S, C, 1, PSH, resp), 2));
        assert_eq!(first.len() + second.len(), 1);
    }

    #[test]
    fn a_port_used_again_for_another_request_is_not_taken_for_a_second_sighting() {
        let mut e = Engine::new("n", true);
        let other = (Ipv4Addr::new(10, 0, 3, 3), 8080);
        let resp = b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n";
        // Two connections from the same port to two services, each with one request at offset 0.
        e.packet(&tcp(C, S, 1, PSH, b"GET /cart HTTP/1.1\r\nHost: cart\r\n\r\n"), 1);
        let first = http_events(e.packet(&tcp(S, C, 1, PSH, resp), 2));
        e.packet(&tcp(C, other, 1, PSH, b"GET /cart HTTP/1.1\r\nHost: orders\r\n\r\n"), 3);
        let second = http_events(e.packet(&tcp(other, C, 1, PSH, resp), 4));
        assert_eq!((first.len(), second.len()), (1, 1));
        assert_ne!(first[0].id, second[0].id);
    }

    #[test]
    fn unanswered_requests_are_reported_after_a_timeout() {
        let mut e = Engine::new("n", true);
        e.packet(&tcp(C, S, 1, PSH, b"GET /slow HTTP/1.1\r\n\r\n"), 1_000);
        assert!(e.sweep(5_000_000).is_empty());
        let got = http_events(e.sweep(40_000_000));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].status, 0);
        assert_eq!(got[0].path, "/slow");
    }

    #[test]
    fn a_response_still_streaming_is_reported_with_its_status_not_as_unanswered() {
        let mut e = Engine::new("n", true);
        e.packet(&tcp(C, S, 1, PSH, b"GET /events HTTP/1.1\r\n\r\n"), 1_000);
        let head =
            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n6\r\ndata:1\r\n";
        assert!(http_events(e.packet(&tcp(S, C, 1, PSH, head), 3_000)).is_empty());
        // Long after the request, the stream still runs.
        let got = http_events(e.sweep(40_000_000));
        assert_eq!(got.len(), 1);
        assert_eq!((got[0].path.as_str(), got[0].status), ("/events", 200));
        assert_eq!(got[0].latency_us, 2_000);
        assert_eq!(got[0].response_body.text, "data:1");
        // Its end, and the close of the connection, report nothing more.
        let end = b"0\r\n\r\n";
        assert!(http_events(e.packet(&tcp(S, C, 1 + head.len() as u32, PSH, end), 41_000_000)).is_empty());
        assert!(
            http_events(e.packet(&tcp(S, C, 1 + (head.len() + end.len()) as u32, RST, b""), 41_000_001)).is_empty()
        );
    }

    #[test]
    fn a_websocket_upgrade_is_reported_as_answered() {
        let mut e = Engine::new("n", true);
        let req = b"GET /ws HTTP/1.1\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n";
        e.packet(&tcp(C, S, 1, PSH, req), 1_000);
        let resp = b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\r\n";
        let got = http_events(e.packet(&tcp(S, C, 1, PSH, resp), 2_000));
        assert_eq!((got.len(), got[0].status), (1, 101));
        // The frames that follow are not HTTP, and nothing more comes of the connection.
        let frame = b"\x81\x85\x37\xfa\x21\x3d\x7f\x9f\x4d\x51\x58";
        assert!(e.packet(&tcp(C, S, 1 + req.len() as u32, PSH, frame), 3_000).is_empty());
        assert!(
            e.packet(&tcp(S, C, 1 + resp.len() as u32, PSH, b"\x81\x02hi"), 4_000)
                .is_empty()
        );
        assert!(e.sweep(60_000_000).is_empty());
    }

    #[test]
    fn a_new_connection_on_the_same_addresses_starts_clean() {
        let mut e = Engine::new("n", true);
        // The first connection still owes a response, and its close is never seen.
        e.packet(&tcp(C, S, 1_000, PSH, b"GET /old HTTP/1.1\r\n\r\n"), 1_000);
        // Later the same ports open a new connection, with sequence numbers of its own.
        let later = 90_000_000;
        let got = http_events(e.packet(&tcp(C, S, 700_000, SYN, b""), later));
        assert_eq!((got.len(), got[0].path.as_str(), got[0].status), (1, "/old", 0));
        e.packet(&tcp(S, C, 5_000_000, SYN | ACK, b""), later + 1);
        e.packet(&tcp(C, S, 700_001, PSH, b"GET /new HTTP/1.1\r\n\r\n"), later + 2);
        let resp = b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n";
        let got = http_events(e.packet(&tcp(S, C, 5_000_001, PSH, resp), later + 3));
        assert_eq!((got.len(), got[0].path.as_str(), got[0].status), (1, "/new", 200));
        assert_eq!(e.flow_count(), 1);
    }

    #[test]
    fn a_reset_flushes_waiting_requests_and_frees_the_flow() {
        let mut e = Engine::new("n", true);
        e.packet(&tcp(C, S, 1, PSH, b"GET /a HTTP/1.1\r\n\r\n"), 1);
        assert_eq!(e.flow_count(), 1);
        let got = http_events(e.packet(&tcp(S, C, 1, RST, b""), 2));
        assert_eq!(got.len(), 1);
        assert_eq!(e.flow_count(), 0);
    }

    #[test]
    fn a_response_without_length_completes_when_the_server_closes() {
        let mut e = Engine::new("n", true);
        e.packet(&tcp(C, S, 1, PSH, b"GET / HTTP/1.0\r\n\r\n"), 1);
        assert!(http_events(e.packet(&tcp(S, C, 1, PSH, b"HTTP/1.0 200 OK\r\n\r\nbody"), 2)).is_empty());
        let got = http_events(e.packet(&tcp(S, C, 1 + 25, FIN, b""), 3));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].response_body.text, "body");
    }

    #[test]
    fn follows_cleartext_http2_from_its_preface() {
        use crate::h2::{
            PREFACE,
            build::{block, frame},
        };
        use fluke_hpack::Encoder;
        let mut e = Engine::new("n", true);
        let mut enc = Encoder::new();
        let req = block(
            &mut enc,
            &[
                (":method", "POST"),
                (":path", "/pkg.Svc/Call"),
                (":authority", "svc:9000"),
                ("content-type", "application/grpc"),
            ],
        );
        let mut bytes = PREFACE.to_vec();
        bytes.extend(frame(4, 0, 0, &[]));
        bytes.extend(frame(1, 0x4, 1, &req));
        bytes.extend(frame(0, 0x1, 1, &[0, 0, 0, 0, 1, 7]));
        // The preface arrives in two segments, as it can on a real connection.
        let (a, b) = bytes.split_at(10);
        e.packet(&tcp(C, S, 1, PSH, a), 1_000);
        assert!(http_events(e.packet(&tcp(C, S, 11, PSH, b), 1_100)).is_empty());
        let mut senc = Encoder::new();
        let mut resp = frame(
            1,
            0x4,
            1,
            &block(&mut senc, &[(":status", "200"), ("content-type", "application/grpc")]),
        );
        resp.extend(frame(0, 0, 1, &[0, 0, 0, 0, 1, 8]));
        resp.extend(frame(1, 0x5, 1, &block(&mut senc, &[("grpc-status", "0")])));
        let got = http_events(e.packet(&tcp(S, C, 1, PSH, &resp), 3_000));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].path, "/pkg.Svc/Call");
        assert_eq!(got[0].grpc_status, Some(0));
        assert_eq!(got[0].version, "HTTP/2");
        assert_eq!(got[0].latency_us, 1_900);
    }

    #[test]
    fn http2_connections_flush_open_streams_when_they_end() {
        use crate::h2::{
            PREFACE,
            build::{block, frame},
        };
        use fluke_hpack::Encoder;
        let mut e = Engine::new("n", true);
        let mut enc = Encoder::new();
        let req = block(&mut enc, &[(":method", "GET"), (":path", "/hang"), (":authority", "a")]);
        let mut bytes = PREFACE.to_vec();
        bytes.extend(frame(1, 0x5, 1, &req));
        e.packet(&tcp(C, S, 1, PSH, &bytes), 1);
        let got = http_events(e.packet(&tcp(S, C, 1, RST, b""), 2));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].path, "/hang");
        assert_eq!(got[0].status, 0);
    }

    fn queries_of(events: Vec<Event>) -> Vec<kaleido_observe_proto::QueryExchange> {
        events
            .into_iter()
            .filter_map(|e| if let Event::Query(q) = e { Some(*q) } else { None })
            .collect()
    }

    #[test]
    fn follows_redis_from_its_first_command() {
        let mut e = Engine::new("n", true);
        let r = (Ipv4Addr::new(10, 0, 2, 9), 6379);
        let got = queries_of(e.packet(&tcp(C, r, 1, PSH, b"*2\r\n$3\r\nGET\r\n$1\r\nk\r\n"), 1_000));
        assert!(got.is_empty());
        let got = queries_of(e.packet(&tcp(r, C, 1, PSH, b"$2\r\nhi\r\n"), 2_500));
        assert_eq!(got.len(), 1);
        assert_eq!(
            (got[0].protocol.as_str(), got[0].statement.as_str()),
            ("redis", "GET k")
        );
        assert_eq!(got[0].client.port, 41000);
        assert_eq!(got[0].server.port, 6379);
        assert_eq!(got[0].latency_us, 1_500);
    }

    #[test]
    fn follows_mysql_from_the_servers_greeting() {
        let mut e = Engine::new("n", true);
        let m = (Ipv4Addr::new(10, 0, 2, 9), 3306);
        let mut greeting = vec![10];
        greeting.extend_from_slice(b"8.0.36\0");
        greeting.extend_from_slice(&[0; 30]);
        let mut pkt = vec![greeting.len() as u8, 0, 0, 0];
        pkt.extend(&greeting);
        e.packet(&tcp(m, C, 1, PSH, &pkt), 1);
        // Login: no SSL, with a user and no database.
        let mut login = 0x8000u32.to_le_bytes().to_vec();
        login.extend_from_slice(&[0; 28]);
        login.extend_from_slice(b"app\0\x01x");
        let mut lp = vec![login.len() as u8, 0, 0, 1];
        lp.extend(&login);
        e.packet(&tcp(C, m, 1, PSH, &lp), 2);
        e.packet(
            &tcp(m, C, 1 + pkt.len() as u32, PSH, &[7, 0, 0, 2, 0, 0, 0, 2, 0, 0, 0]),
            3,
        );
        let q = b"\x03SELECT 1";
        let mut qp = vec![q.len() as u8, 0, 0, 0];
        qp.extend_from_slice(q);
        e.packet(&tcp(C, m, 1 + lp.len() as u32, PSH, &qp), 4_000);
        let ok = [7, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0];
        let got = queries_of(e.packet(&tcp(m, C, 12 + pkt.len() as u32, PSH, &ok), 6_000));
        assert_eq!(got.len(), 1);
        assert_eq!(
            (got[0].protocol.as_str(), got[0].operation.as_str()),
            ("mysql", "SELECT")
        );
        assert_eq!(got[0].client.ip, "10.0.1.5");
        assert_eq!(got[0].user.as_deref(), Some("app"));
    }

    #[test]
    fn a_database_exchange_seen_at_two_capture_points_is_reported_once() {
        let mut e = Engine::new("n", true);
        let svc = (Ipv4Addr::new(10, 96, 0, 7), 6379);
        let r = (Ipv4Addr::new(10, 0, 2, 9), 6379);
        let cmd = b"*1\r\n$4\r\nPING\r\n";
        e.packet(&tcp(C, svc, 1, PSH, cmd), 1);
        e.packet(&tcp(C, r, 1, PSH, cmd), 1);
        let a = queries_of(e.packet(&tcp(svc, C, 1, PSH, b"+PONG\r\n"), 2));
        let b = queries_of(e.packet(&tcp(r, C, 1, PSH, b"+PONG\r\n"), 2));
        assert_eq!(a.len() + b.len(), 1);
    }

    fn chunk(pid: u32, dir: crate::tls::Dir, data: &[u8], ts_us: u64) -> crate::tls::Chunk {
        crate::tls::Chunk {
            ts_us,
            pid,
            dir,
            local: (IpAddr::V4(C.0), C.1),
            remote: (IpAddr::V4(S.0), 443),
            data: data.to_vec(),
            lost: 0,
        }
    }

    #[test]
    fn follows_plaintext_read_inside_a_process() {
        use crate::tls::Dir;
        let mut e = Engine::new("n", true);
        let req = b"GET /secure HTTP/1.1\r\nHost: api\r\nAuthorization: Bearer t\r\n\r\n";
        assert!(e.plaintext(&chunk(7, Dir::Write, req, 1_000)).is_empty());
        let resp = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok";
        let got = http_events(e.plaintext(&chunk(7, Dir::Read, resp, 4_000)));
        assert_eq!(got.len(), 1);
        let x = &got[0];
        assert_eq!((x.method.as_str(), x.path.as_str(), x.status), ("GET", "/secure", 200));
        assert_eq!(x.client.ip, "10.0.1.5");
        assert_eq!(x.server.port, 443);
        assert_eq!(x.latency_us, 3_000);
        assert_eq!(
            HttpExchange::header(&x.request_headers, "authorization"),
            Some("[redacted]")
        );
        assert!(x.tls, "marked as read from inside a TLS connection");
    }

    #[test]
    fn both_ends_of_a_connection_on_one_node_are_not_read_twice() {
        use crate::tls::Dir;
        let mut e = Engine::new("n", true);
        let req = b"GET /x HTTP/1.1\r\n\r\n";
        let resp = b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n";
        // The client (pid 7) writes and reads; the server (pid 9) sees the same bytes the other way.
        e.plaintext(&chunk(7, Dir::Write, req, 1));
        let mut server_read = chunk(9, Dir::Read, req, 2);
        std::mem::swap(&mut server_read.local, &mut server_read.remote);
        assert!(e.plaintext(&server_read).is_empty());
        let mut got = http_events(e.plaintext(&chunk(7, Dir::Read, resp, 3)));
        let mut server_write = chunk(9, Dir::Write, resp, 4);
        std::mem::swap(&mut server_write.local, &mut server_write.remote);
        got.extend(http_events(e.plaintext(&server_write)));
        assert_eq!(got.len(), 1);
    }

    #[test]
    fn bytes_the_probe_dropped_keep_the_streams_framing() {
        use crate::tls::Dir;
        let mut e = Engine::new("n", true);
        e.plaintext(&chunk(
            7,
            Dir::Write,
            b"POST /up HTTP/1.1\r\nContent-Length: 20000\r\n\r\nabcdef",
            1,
        ));
        let mut rest = chunk(7, Dir::Write, b"", 2);
        rest.lost = 20_000 - 6;
        e.plaintext(&rest);
        let resp = b"HTTP/1.1 201 Created\r\nContent-Length: 0\r\n\r\n";
        let got = http_events(e.plaintext(&chunk(7, Dir::Read, resp, 3)));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].request_body.size, 20_000);
        assert!(got[0].request_body.text.starts_with("abcdef"));
    }

    #[test]
    fn closing_the_ssl_object_flushes_the_connection() {
        use crate::tls::Dir;
        let mut e = Engine::new("n", true);
        e.plaintext(&chunk(7, Dir::Write, b"GET /hang HTTP/1.1\r\n\r\n", 1));
        let got = http_events(e.plaintext(&chunk(7, Dir::Close, b"", 2)));
        assert_eq!((got.len(), got[0].status), (1, 0));
        assert!(e.tls_flows.is_empty());
    }

    #[test]
    fn plaintext_database_traffic_is_read_too() {
        use crate::tls::Dir;
        let mut e = Engine::new("n", true);
        e.plaintext(&chunk(7, Dir::Write, b"*2\r\n$3\r\nGET\r\n$1\r\nk\r\n", 1));
        let got = queries_of(e.plaintext(&chunk(7, Dir::Read, b"$2\r\nhi\r\n", 5)));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].statement, "GET k");
        assert!(got[0].tls);
    }

    #[test]
    fn packet_exchanges_are_not_marked_as_tls() {
        let mut e = Engine::new("n", true);
        e.packet(&tcp(C, S, 1, PSH, b"GET / HTTP/1.1\r\n\r\n"), 1);
        let got = http_events(e.packet(&tcp(S, C, 1, PSH, b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n"), 2));
        assert!(!got[0].tls);
    }

    #[test]
    fn ignores_connections_that_are_not_http() {
        let mut e = Engine::new("n", true);
        let hello = [0x16, 0x03, 0x01, 0x02, 0x00, 0x01, 0x00, 0x01, 0xfc, 0x03, 0x03];
        assert!(e.packet(&tcp(C, S, 1, PSH, &hello), 1).is_empty());
        assert!(e.packet(&tcp(S, C, 1, PSH, b"HTTP/1.1 200 OK\r\n\r\n"), 2).is_empty());
    }

    #[test]
    fn redacts_credentials_unless_told_not_to() {
        let req = b"GET / HTTP/1.1\r\nAuthorization: Bearer abc\r\n\r\n";
        let resp = b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n";
        for (redact, expect) in [(true, "[redacted]"), (false, "Bearer abc")] {
            let mut e = Engine::new("n", redact);
            e.packet(&tcp(C, S, 1, PSH, req), 1);
            let got = http_events(e.packet(&tcp(S, C, 1, PSH, resp), 2));
            assert_eq!(
                HttpExchange::header(&got[0].request_headers, "authorization"),
                Some(expect)
            );
        }
    }

    #[test]
    fn reports_dns_lookups_with_latency() {
        let mut e = Engine::new("n", true);
        let kube_dns = (Ipv4Addr::new(10, 96, 0, 10), 53);
        let q = dns::build::query(0x42, "api.default.svc.cluster.local", 1);
        let a = dns::build::answer_a(0x42, "api.default.svc.cluster.local", [10, 1, 2, 3], 0);
        assert!(e.packet(&udp(C, kube_dns, &q), 1_000).is_empty());
        let got = e.packet(&udp(kube_dns, C, &a), 3_500);
        let [Event::Dns(d)] = got.as_slice() else {
            panic!("{got:?}")
        };
        assert_eq!(d.name, "api.default.svc.cluster.local");
        assert_eq!(d.answers, vec!["10.1.2.3"]);
        assert_eq!(d.latency_us, 2_500);
        assert_eq!(d.rcode.as_deref(), Some("NOERROR"));
        assert_eq!(d.client.ip, "10.0.1.5");
    }

    #[test]
    fn unanswered_dns_queries_are_reported_by_the_sweep() {
        let mut e = Engine::new("n", true);
        let q = dns::build::query(1, "slow.example", 28);
        e.packet(&udp(C, (S.0, 53), &q), 1_000);
        let got = e.sweep(10_000_000);
        let [Event::Dns(d)] = got.as_slice() else {
            panic!("{got:?}")
        };
        assert_eq!(d.rcode, None);
        assert_eq!(d.qtype, "AAAA");
    }
}
