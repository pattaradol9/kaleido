//! Follows cleartext HTTP/2 (and the gRPC calls inside it) through a reassembled byte stream.
//!
//! Only connections seen from their start can be read: HPACK keeps a table of earlier headers, so
//! a connection joined halfway can't be decoded.

use std::collections::{HashMap, VecDeque};

use fluke_hpack::Decoder;
use kaleido_observe_proto::{Body, Headers, HttpExchange};

use crate::engine::{Addr, ep, fnv, ip_bytes};
use crate::http::BODY_CAP;

pub const PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";
/// Streams followed at once on one connection; the oldest are reported and dropped past this.
const MAX_STREAMS: usize = 256;
/// A frame bigger than this isn't something we follow (the protocol allows up to 16 MiB).
const MAX_FRAME: usize = 1 << 20;
/// A request nobody answered is reported after this long.
pub const UNANSWERED_US: u64 = 30_000_000;

const SENSITIVE: [&str; 6] = [
    "authorization",
    "proxy-authorization",
    "cookie",
    "set-cookie",
    "x-api-key",
    "x-auth-token",
];

const DATA: u8 = 0;
const HEADERS: u8 = 1;
const RST_STREAM: u8 = 3;
const PUSH_PROMISE: u8 = 5;
const CONTINUATION: u8 = 9;
const END_STREAM: u8 = 0x1;
const END_HEADERS: u8 = 0x4;
const PADDED: u8 = 0x8;
const PRIORITY: u8 = 0x20;

#[derive(Default)]
struct Msg {
    headers: Headers,
    body: Vec<u8>,
    size: u64,
    /// The body is binary (gRPC) or compressed, so only its size is kept.
    opaque: bool,
    /// The head has been read, so any later HEADERS are trailers.
    head: bool,
}

impl Msg {
    fn data(&mut self, bytes: &[u8]) {
        self.size += bytes.len() as u64;
        if !self.opaque && self.body.len() < BODY_CAP {
            let room = BODY_CAP - self.body.len();
            self.body.extend_from_slice(&bytes[..bytes.len().min(room)]);
        }
    }

    fn body(self) -> Body {
        Body {
            size: self.size,
            truncated: !self.opaque && self.size > self.body.len() as u64,
            text: String::from_utf8_lossy(&self.body).into_owned(),
        }
    }
}

#[derive(Default)]
struct Stream {
    req: Msg,
    resp: Msg,
    started_us: u64,
    req_end_us: Option<u64>,
    resp_start_us: Option<u64>,
}

struct Side {
    buf: Vec<u8>,
    decoder: Decoder<'static>,
    /// A header block that continues in the next frame: the stream, the bytes so far, and whether
    /// the first frame ended the stream.
    block: Option<(u32, Vec<u8>, bool)>,
    /// The client's connection preface still to come.
    preface: bool,
}

impl Side {
    fn new(preface: bool) -> Self {
        Self {
            buf: Vec::new(),
            decoder: Decoder::new(),
            block: None,
            preface,
        }
    }
}

pub struct H2Flow {
    pub client: Addr,
    pub server: Addr,
    redact: bool,
    node: String,
    sides: [Side; 2],
    streams: HashMap<u32, Stream>,
    order: VecDeque<u32>,
    dead: bool,
}

fn hpack_decode(decoder: &mut Decoder<'static>, block: &[u8]) -> Option<Vec<(String, String)>> {
    // The HPACK decoder has panicked on malformed input before, and this is bytes off the wire.
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| decoder.decode(block)));
    let decoded = result.ok()?.ok()?;
    Some(
        decoded
            .into_iter()
            .map(|(k, v)| {
                (
                    String::from_utf8_lossy(&k).into_owned(),
                    String::from_utf8_lossy(&v).into_owned(),
                )
            })
            .collect(),
    )
}

fn header<'a>(headers: &'a Headers, name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

impl H2Flow {
    pub fn new(client: Addr, server: Addr, redact: bool, node: &str) -> Self {
        Self {
            client,
            server,
            redact,
            node: node.to_string(),
            sides: [Side::new(true), Side::new(false)],
            streams: HashMap::new(),
            order: VecDeque::new(),
            dead: false,
        }
    }

    pub fn is_dead(&self) -> bool {
        self.dead
    }

    /// Feeds the next in-order bytes of one direction; returns the exchanges they finished.
    pub fn feed(&mut self, from_client: bool, data: &[u8], now_us: u64) -> Vec<HttpExchange> {
        let mut out = Vec::new();
        if self.dead {
            return out;
        }
        let side = usize::from(!from_client);
        self.sides[side].buf.extend_from_slice(data);
        loop {
            if self.sides[side].preface {
                if self.sides[side].buf.len() < PREFACE.len() {
                    break;
                }
                if !self.sides[side].buf.starts_with(PREFACE) {
                    self.dead = true;
                    break;
                }
                self.sides[side].buf.drain(..PREFACE.len());
                self.sides[side].preface = false;
            }
            let buf = &self.sides[side].buf;
            if buf.len() < 9 {
                break;
            }
            let len = usize::from(buf[0]) << 16 | usize::from(buf[1]) << 8 | usize::from(buf[2]);
            if len > MAX_FRAME {
                self.dead = true;
                break;
            }
            if buf.len() < 9 + len {
                break;
            }
            let (kind, flags) = (buf[3], buf[4]);
            let stream = u32::from_be_bytes([buf[5], buf[6], buf[7], buf[8]]) & 0x7fff_ffff;
            let payload = buf[9..9 + len].to_vec();
            self.sides[side].buf.drain(..9 + len);
            self.frame(from_client, kind, flags, stream, payload, now_us, &mut out);
            if self.dead {
                break;
            }
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn frame(
        &mut self,
        from_client: bool,
        kind: u8,
        flags: u8,
        stream: u32,
        mut payload: Vec<u8>,
        now_us: u64,
        out: &mut Vec<HttpExchange>,
    ) {
        let side = usize::from(!from_client);
        // A header block in progress takes only CONTINUATION frames until it ends.
        if self.sides[side].block.is_some() && kind != CONTINUATION {
            self.dead = true;
            return;
        }
        if matches!(kind, HEADERS | PUSH_PROMISE | DATA) && flags & PADDED != 0 {
            let Some(&pad) = payload.first() else {
                self.dead = true;
                return;
            };
            let end = payload.len().saturating_sub(usize::from(pad));
            if end < 1 {
                self.dead = true;
                return;
            }
            payload = payload[1..end].to_vec();
        }
        match kind {
            HEADERS => {
                if flags & PRIORITY != 0 {
                    if payload.len() < 5 {
                        self.dead = true;
                        return;
                    }
                    payload.drain(..5);
                }
                self.header_block(
                    from_client,
                    stream,
                    payload,
                    flags & END_STREAM != 0,
                    flags & END_HEADERS != 0,
                    now_us,
                    out,
                );
            }
            CONTINUATION => {
                let Some((id, mut block, end_stream)) = self.sides[side].block.take() else {
                    self.dead = true;
                    return;
                };
                if id != stream {
                    self.dead = true;
                    return;
                }
                block.extend_from_slice(&payload);
                if block.len() > MAX_FRAME {
                    self.dead = true;
                    return;
                }
                self.header_block(
                    from_client,
                    id,
                    block,
                    end_stream,
                    flags & END_HEADERS != 0,
                    now_us,
                    out,
                );
            }
            DATA => {
                let Some(s) = self.streams.get_mut(&stream) else {
                    return;
                };
                let (msg, ended) = if from_client {
                    (&mut s.req, &mut s.req_end_us)
                } else {
                    (&mut s.resp, &mut s.resp_start_us)
                };
                msg.data(&payload);
                if from_client {
                    if flags & END_STREAM != 0 {
                        *ended = Some(now_us);
                    }
                } else {
                    ended.get_or_insert(now_us);
                    if flags & END_STREAM != 0 {
                        out.extend(self.finish(stream, true));
                    }
                }
            }
            RST_STREAM => {
                out.extend(self.finish(stream, false));
            }
            // A push's header block changes the HPACK table too, so rather than lose track, stop.
            PUSH_PROMISE => self.dead = true,
            _ => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn header_block(
        &mut self,
        from_client: bool,
        stream: u32,
        block: Vec<u8>,
        end_stream: bool,
        end_headers: bool,
        now_us: u64,
        out: &mut Vec<HttpExchange>,
    ) {
        let side = usize::from(!from_client);
        if !end_headers {
            self.sides[side].block = Some((stream, block, end_stream));
            return;
        }
        let Some(headers) = hpack_decode(&mut self.sides[side].decoder, &block) else {
            self.dead = true;
            return;
        };
        if stream == 0 {
            return;
        }
        if from_client && !self.streams.contains_key(&stream) {
            if self.streams.len() >= MAX_STREAMS
                && let Some(old) = self.order.pop_front()
            {
                out.extend(self.finish(old, false));
            }
            self.streams.insert(
                stream,
                Stream {
                    started_us: now_us,
                    ..Default::default()
                },
            );
            self.order.push_back(stream);
        }
        let Some(s) = self.streams.get_mut(&stream) else {
            return;
        };
        if from_client {
            apply(&mut s.req, headers);
            if end_stream {
                s.req_end_us = Some(now_us);
            }
            return;
        }
        // `1xx` responses come before the real one.
        if !s.resp.head && headers.iter().any(|(k, v)| k == ":status" && v.starts_with('1')) {
            return;
        }
        s.resp_start_us.get_or_insert(now_us);
        apply(&mut s.resp, headers);
        if end_stream {
            out.extend(self.finish(stream, true));
        }
    }

    /// Reports a stream and forgets it. `answered` is whether the server finished its response.
    fn finish(&mut self, stream: u32, answered: bool) -> Option<HttpExchange> {
        let s = self.streams.remove(&stream)?;
        self.order.retain(|id| *id != stream);
        // Streams that never carried a request head (RST of an idle stream) aren't exchanges.
        let req_headers = &s.req.headers;
        let method = header(req_headers, ":method")?.to_string();
        let path = header(req_headers, ":path").unwrap_or("/").to_string();
        let authority = header(req_headers, ":authority").map(str::to_string);
        let status = header(&s.resp.headers, ":status")
            .and_then(|v| v.parse::<u16>().ok())
            .unwrap_or(0);
        let grpc_status = header(&s.resp.headers, "grpc-status").and_then(|v| v.parse::<u32>().ok());
        let latency_us = match (s.resp_start_us, s.req_end_us) {
            (Some(resp), Some(req)) => resp.saturating_sub(req),
            (Some(resp), None) => resp.saturating_sub(s.started_us),
            _ => 0,
        };
        let _ = answered;
        let shown = |headers: Headers, redact: bool| -> Headers {
            headers
                .into_iter()
                .filter(|(k, _)| !k.starts_with(':'))
                .map(|(k, v)| {
                    if redact && SENSITIVE.iter().any(|name| k.eq_ignore_ascii_case(name)) {
                        (k, "[redacted]".into())
                    } else {
                        (k, v)
                    }
                })
                .collect()
        };
        let mut request_headers = shown(s.req.headers.clone(), self.redact);
        if let Some(authority) = &authority {
            request_headers.insert(0, ("host".into(), authority.clone()));
        }
        // The call itself goes into the id, as for HTTP/1: stream numbers start again with every
        // connection, and a client's port is soon used for another one.
        let id = fnv(&[
            b"h2",
            &ip_bytes(self.client.0),
            &self.client.1.to_be_bytes(),
            &stream.to_be_bytes(),
            method.as_bytes(),
            path.as_bytes(),
            authority.as_deref().unwrap_or("").as_bytes(),
        ]);
        Some(HttpExchange {
            id,
            node: self.node.clone(),
            time_ms: s.started_us / 1000,
            latency_us,
            client: ep(self.client),
            server: ep(self.server),
            method,
            path,
            version: "HTTP/2".into(),
            request_headers,
            request_body: s.req.body(),
            status,
            reason: String::new(),
            response_headers: shown(s.resp.headers.clone(), self.redact),
            response_body: s.resp.body(),
            grpc_status,
            tls: false,
            mesh: None,
        })
    }

    /// Reports requests that have waited too long for an answer.
    pub fn expire(&mut self, now_us: u64) -> Vec<HttpExchange> {
        let old: Vec<u32> = self
            .streams
            .iter()
            .filter(|(_, s)| now_us.saturating_sub(s.started_us) > UNANSWERED_US)
            .map(|(id, _)| *id)
            .collect();
        old.into_iter().filter_map(|id| self.finish(id, false)).collect()
    }

    /// Reports every stream still open, when the connection ends.
    pub fn flush(&mut self) -> Vec<HttpExchange> {
        let ids: Vec<u32> = self.order.iter().copied().collect();
        ids.into_iter().filter_map(|id| self.finish(id, false)).collect()
    }
}

/// Stores a decoded header block as the head, or as trailers when the head was already read.
fn apply(msg: &mut Msg, headers: Vec<(String, String)>) {
    if !msg.head {
        msg.head = true;
        let content_type = header(&headers, "content-type").unwrap_or("");
        let encoded = header(&headers, "content-encoding").is_some_and(|v| !v.eq_ignore_ascii_case("identity"));
        msg.opaque = encoded || content_type.starts_with("application/grpc");
    }
    msg.headers.extend(headers);
}

#[cfg(test)]
pub mod build {
    use fluke_hpack::Encoder;

    pub fn frame(kind: u8, flags: u8, stream: u32, payload: &[u8]) -> Vec<u8> {
        let len = payload.len();
        let mut f = vec![(len >> 16) as u8, (len >> 8) as u8, len as u8, kind, flags];
        f.extend_from_slice(&stream.to_be_bytes());
        f.extend_from_slice(payload);
        f
    }

    pub fn block(encoder: &mut Encoder<'static>, headers: &[(&str, &str)]) -> Vec<u8> {
        encoder.encode(headers.iter().map(|(k, v)| (k.as_bytes(), v.as_bytes())))
    }
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr};

    use fluke_hpack::Encoder;

    use super::build::{block, frame};
    use super::*;

    const C: Addr = (IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)), 40000);
    const S: Addr = (IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2)), 50051);

    fn flow() -> H2Flow {
        H2Flow::new(C, S, true, "n")
    }

    fn client_start(flow: &mut H2Flow) -> Vec<HttpExchange> {
        let mut bytes = PREFACE.to_vec();
        bytes.extend(frame(4, 0, 0, &[])); // SETTINGS
        flow.feed(true, &bytes, 1)
    }

    #[test]
    fn reads_a_request_and_its_response() {
        let mut f = flow();
        client_start(&mut f);
        let mut enc = Encoder::new();
        let req = block(
            &mut enc,
            &[
                (":method", "GET"),
                (":scheme", "http"),
                (":path", "/items?x=1"),
                (":authority", "api:8080"),
                ("authorization", "Bearer secret"),
            ],
        );
        f.feed(true, &frame(HEADERS, END_HEADERS | END_STREAM, 1, &req), 1_000);
        let mut senc = Encoder::new();
        let resp = block(&mut senc, &[(":status", "200"), ("content-type", "application/json")]);
        assert!(f.feed(false, &frame(HEADERS, END_HEADERS, 1, &resp), 4_000).is_empty());
        let done = f.feed(false, &frame(DATA, END_STREAM, 1, br#"{"ok":true}"#), 4_500);
        assert_eq!(done.len(), 1);
        let x = &done[0];
        assert_eq!(
            (x.method.as_str(), x.path.as_str(), x.status),
            ("GET", "/items?x=1", 200)
        );
        assert_eq!(x.version, "HTTP/2");
        assert_eq!(x.host(), Some("api:8080"));
        assert_eq!(x.latency_us, 3_000);
        assert_eq!(x.response_body.text, r#"{"ok":true}"#);
        assert_eq!(
            HttpExchange::header(&x.request_headers, "authorization"),
            Some("[redacted]")
        );
        assert!(x.request_headers.iter().all(|(k, _)| !k.starts_with(':')));
    }

    #[test]
    fn a_grpc_call_reports_its_status_from_the_trailers() {
        let mut f = flow();
        client_start(&mut f);
        let mut enc = Encoder::new();
        let req = block(
            &mut enc,
            &[
                (":method", "POST"),
                (":path", "/shop.Cart/AddItem"),
                (":authority", "cart:9000"),
                ("content-type", "application/grpc"),
                ("te", "trailers"),
            ],
        );
        f.feed(true, &frame(HEADERS, END_HEADERS, 3, &req), 10);
        f.feed(true, &frame(DATA, END_STREAM, 3, &[0, 0, 0, 0, 3, 1, 2, 3]), 20);
        let mut senc = Encoder::new();
        let head = block(&mut senc, &[(":status", "200"), ("content-type", "application/grpc")]);
        f.feed(false, &frame(HEADERS, END_HEADERS, 3, &head), 900);
        f.feed(false, &frame(DATA, 0, 3, &[0, 0, 0, 0, 2, 9, 9]), 950);
        let trailers = block(&mut senc, &[("grpc-status", "5"), ("grpc-message", "no such item")]);
        let done = f.feed(false, &frame(HEADERS, END_HEADERS | END_STREAM, 3, &trailers), 1_000);
        assert_eq!(done.len(), 1);
        let x = &done[0];
        assert!(x.is_grpc());
        assert_eq!(x.path, "/shop.Cart/AddItem");
        assert_eq!(x.grpc_status, Some(5));
        assert_eq!(x.request_body.size, 8);
        assert!(x.request_body.text.is_empty(), "protobuf isn't shown as text");
        assert_eq!(
            HttpExchange::header(&x.response_headers, "grpc-message"),
            Some("no such item")
        );
    }

    #[test]
    fn frames_split_across_segments_and_continuations_are_joined() {
        let mut f = flow();
        client_start(&mut f);
        let mut enc = Encoder::new();
        let req = block(
            &mut enc,
            &[(":method", "GET"), (":path", "/split"), (":authority", "a")],
        );
        let (a, b) = req.split_at(req.len() / 2);
        let mut bytes = frame(HEADERS, END_STREAM, 5, a);
        bytes.extend(frame(CONTINUATION, END_HEADERS, 5, b));
        // Delivered a few bytes at a time.
        for chunk in bytes.chunks(4) {
            f.feed(true, chunk, 5);
        }
        let mut senc = Encoder::new();
        let resp = block(&mut senc, &[(":status", "204")]);
        let done = f.feed(false, &frame(HEADERS, END_HEADERS | END_STREAM, 5, &resp), 9);
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].path, "/split");
        assert_eq!(done[0].status, 204);
    }

    #[test]
    fn the_hpack_table_carries_across_requests() {
        let mut f = flow();
        client_start(&mut f);
        let mut enc = Encoder::new();
        let mut senc = Encoder::new();
        for (id, path) in [(1u32, "/a"), (3, "/b")] {
            let req = block(
                &mut enc,
                &[(":method", "GET"), (":path", path), (":authority", "same.host")],
            );
            f.feed(true, &frame(HEADERS, END_HEADERS | END_STREAM, id, &req), 1);
            let resp = block(&mut senc, &[(":status", "200")]);
            let done = f.feed(false, &frame(HEADERS, END_HEADERS | END_STREAM, id, &resp), 2);
            assert_eq!(done[0].path, path);
            assert_eq!(done[0].host(), Some("same.host"));
        }
    }

    #[test]
    fn interleaved_streams_are_kept_apart() {
        let mut f = flow();
        client_start(&mut f);
        let mut enc = Encoder::new();
        let mut senc = Encoder::new();
        for (id, path) in [(1u32, "/one"), (3, "/two")] {
            let req = block(&mut enc, &[(":method", "GET"), (":path", path), (":authority", "a")]);
            f.feed(true, &frame(HEADERS, END_HEADERS | END_STREAM, id, &req), 1);
        }
        // The second request is answered first.
        let r = block(&mut senc, &[(":status", "404")]);
        let done = f.feed(false, &frame(HEADERS, END_HEADERS | END_STREAM, 3, &r), 2);
        assert_eq!((done[0].path.as_str(), done[0].status), ("/two", 404));
        let r = block(&mut senc, &[(":status", "200")]);
        let done = f.feed(false, &frame(HEADERS, END_HEADERS | END_STREAM, 1, &r), 3);
        assert_eq!((done[0].path.as_str(), done[0].status), ("/one", 200));
    }

    #[test]
    fn a_reset_stream_is_reported_without_a_response() {
        let mut f = flow();
        client_start(&mut f);
        let mut enc = Encoder::new();
        let req = block(&mut enc, &[(":method", "GET"), (":path", "/x"), (":authority", "a")]);
        f.feed(true, &frame(HEADERS, END_HEADERS, 1, &req), 1);
        let done = f.feed(false, &frame(RST_STREAM, 0, 1, &[0, 0, 0, 8]), 2);
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].status, 0);
    }

    #[test]
    fn unanswered_streams_expire_and_flush() {
        let mut f = flow();
        client_start(&mut f);
        let mut enc = Encoder::new();
        for id in [1u32, 3] {
            let req = block(&mut enc, &[(":method", "GET"), (":path", "/slow"), (":authority", "a")]);
            f.feed(true, &frame(HEADERS, END_HEADERS | END_STREAM, id, &req), 1_000);
        }
        assert!(f.expire(2_000_000).is_empty());
        assert_eq!(f.expire(40_000_000).len(), 2);
        assert!(f.flush().is_empty());
    }

    #[test]
    fn a_bad_preface_or_garbage_kills_the_flow_without_panicking() {
        let mut f = flow();
        f.feed(true, b"GET / HTTP/1.1\r\nHost: x\r\n\r\n.......", 1);
        assert!(f.is_dead());

        let mut f = flow();
        client_start(&mut f);
        // Header block that isn't valid HPACK (an index into an empty table).
        f.feed(
            true,
            &frame(HEADERS, END_HEADERS, 1, &[0xff, 0xff, 0xff, 0xff, 0x7f]),
            1,
        );
        assert!(f.is_dead());
    }
}
