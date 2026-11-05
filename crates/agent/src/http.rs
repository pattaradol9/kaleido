//! Follows HTTP/1.x messages through a reassembled byte stream.

use std::collections::VecDeque;

use kaleido_observe_proto::{Body, Headers};

/// How much of a body is kept for display. The rest is counted but not stored.
pub const BODY_CAP: usize = 16 * 1024;
/// A head bigger than this isn't HTTP we want to follow.
const MAX_HEAD: usize = 64 * 1024;

/// Headers whose values never leave the node.
const SENSITIVE: [&str; 6] = [
    "authorization",
    "proxy-authorization",
    "cookie",
    "set-cookie",
    "x-api-key",
    "x-auth-token",
];

#[derive(Debug, Clone, PartialEq)]
pub enum StartLine {
    Request {
        method: String,
        path: String,
        version: String,
    },
    Response {
        status: u16,
        reason: String,
        version: String,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub start: StartLine,
    pub headers: Headers,
    pub body: Body,
    pub started_us: u64,
    pub finished_us: u64,
    /// Offset in the stream where the message began.
    pub offset: u64,
}

/// What kind of stream a parser reads.
#[derive(Clone, Copy, PartialEq)]
pub enum Role {
    Requests,
    Responses,
}

enum Chunk {
    Size,
    Data(u64),
    DataEnd,
    Trailer,
}

enum Framing {
    Length(u64),
    Chunked(Chunk),
    UntilClose,
}

struct Open {
    start: StartLine,
    headers: Headers,
    framing: Framing,
    body: Vec<u8>,
    size: u64,
    encoded: bool,
    started_us: u64,
    offset: u64,
}

enum Phase {
    Head,
    Body(Box<Open>),
    Dead,
}

pub struct Parser {
    role: Role,
    redact: bool,
    buf: Vec<u8>,
    phase: Phase,
    /// When the first byte of the message being read arrived.
    since_us: u64,
    /// Stream offset of `buf[0]`.
    offset: u64,
    /// For a response stream: whether each request that is waiting for its response was a `HEAD`.
    pub head_requests: VecDeque<bool>,
}

impl Parser {
    pub fn new(role: Role, redact: bool) -> Self {
        Self {
            role,
            redact,
            buf: Vec::new(),
            phase: Phase::Head,
            since_us: 0,
            offset: 0,
            head_requests: VecDeque::new(),
        }
    }

    pub fn is_dead(&self) -> bool {
        matches!(self.phase, Phase::Dead)
    }

    /// Feeds the next in-order bytes and returns the messages they completed.
    pub fn feed(&mut self, data: &[u8], now_us: u64) -> Vec<Message> {
        if self.is_dead() {
            return Vec::new();
        }
        if self.buf.is_empty() && matches!(self.phase, Phase::Head) {
            self.since_us = now_us;
        }
        self.buf.extend_from_slice(data);
        let mut done = Vec::new();
        loop {
            match &mut self.phase {
                Phase::Dead => break,
                Phase::Head => {
                    if self.buf.is_empty() {
                        break;
                    }
                    match self.parse_head(now_us) {
                        Head::Partial => break,
                        Head::Bad => {
                            self.die();
                            break;
                        }
                        Head::Skipped => {}
                        Head::Open(open) => {
                            self.phase = Phase::Body(open);
                        }
                    }
                }
                Phase::Body(_) => {
                    if !self.step_body(now_us, &mut done) {
                        break;
                    }
                }
            }
        }
        done
    }

    /// The connection ended: a response that runs until close is now complete.
    pub fn close(&mut self, now_us: u64) -> Option<Message> {
        let Phase::Body(open) = std::mem::replace(&mut self.phase, Phase::Head) else {
            return None;
        };
        if matches!(open.framing, Framing::UntilClose) {
            Some(self.finish(*open, now_us))
        } else {
            None
        }
    }

    fn die(&mut self) {
        self.phase = Phase::Dead;
        self.buf = Vec::new();
    }

    fn parse_head(&mut self, now_us: u64) -> Head {
        let mut slots = [httparse::EMPTY_HEADER; 96];
        let (len, start, headers) = match self.role {
            Role::Requests => {
                let mut req = httparse::Request::new(&mut slots);
                match req.parse(&self.buf) {
                    Ok(httparse::Status::Complete(n)) => (
                        n,
                        StartLine::Request {
                            method: req.method.unwrap_or_default().to_string(),
                            path: req.path.unwrap_or_default().to_string(),
                            version: format!("HTTP/1.{}", req.version.unwrap_or(1)),
                        },
                        collect(req.headers),
                    ),
                    Ok(httparse::Status::Partial) => return partial(self.buf.len()),
                    Err(_) => return Head::Bad,
                }
            }
            Role::Responses => {
                let mut resp = httparse::Response::new(&mut slots);
                match resp.parse(&self.buf) {
                    Ok(httparse::Status::Complete(n)) => (
                        n,
                        StartLine::Response {
                            status: resp.code.unwrap_or_default(),
                            reason: resp.reason.unwrap_or_default().to_string(),
                            version: format!("HTTP/1.{}", resp.version.unwrap_or(1)),
                        },
                        collect(resp.headers),
                    ),
                    Ok(httparse::Status::Partial) => return partial(self.buf.len()),
                    Err(_) => return Head::Bad,
                }
            }
        };
        let offset = self.offset;
        self.buf.drain(..len);
        self.offset += len as u64;
        let started_us = self.since_us;
        // The next message, if its bytes are already here, started with this delivery.
        self.since_us = now_us;

        let framing = match &start {
            StartLine::Request { .. } => request_framing(&headers),
            StartLine::Response { status, .. } => {
                if (100..200).contains(status) {
                    if *status == 101 {
                        return Head::Bad;
                    }
                    // `100 Continue` and friends come before the real response.
                    return Head::Skipped;
                }
                let head_request = self.head_requests.pop_front().unwrap_or(false);
                response_framing(*status, head_request, &headers)
            }
        };
        let encoded = header(&headers, "content-encoding").is_some_and(|v| !v.eq_ignore_ascii_case("identity"));
        Head::Open(Box::new(Open {
            start,
            headers,
            framing,
            body: Vec::new(),
            size: 0,
            encoded,
            started_us,
            offset,
        }))
    }

    /// Reads body bytes. Returns whether it made progress and should be called again.
    fn step_body(&mut self, now_us: u64, done: &mut Vec<Message>) -> bool {
        let Phase::Body(open) = &mut self.phase else {
            return false;
        };
        let mut progressed = true;
        let complete = match &mut open.framing {
            Framing::Length(remaining) => {
                let n = (*remaining as usize).min(self.buf.len());
                take(open.encoded, &mut open.body, &mut open.size, &self.buf[..n]);
                self.buf.drain(..n);
                self.offset += n as u64;
                *remaining -= n as u64;
                progressed = n > 0;
                *remaining == 0
            }
            Framing::UntilClose => {
                let n = self.buf.len();
                take(open.encoded, &mut open.body, &mut open.size, &self.buf[..n]);
                self.buf.clear();
                self.offset += n as u64;
                progressed = false;
                false
            }
            Framing::Chunked(state) => match chunked(
                state,
                &mut self.buf,
                &mut self.offset,
                open.encoded,
                &mut open.body,
                &mut open.size,
            ) {
                Chunked::More => {
                    progressed = false;
                    false
                }
                Chunked::Progress => false,
                Chunked::Done => true,
                Chunked::Bad => {
                    self.die();
                    return false;
                }
            },
        };
        if complete {
            let Phase::Body(open) = std::mem::replace(&mut self.phase, Phase::Head) else {
                return false;
            };
            done.push(self.finish(*open, now_us));
            return true;
        }
        progressed
    }

    fn finish(&self, open: Open, now_us: u64) -> Message {
        let mut headers = open.headers;
        if self.redact {
            for (name, value) in &mut headers {
                if SENSITIVE.iter().any(|s| name.eq_ignore_ascii_case(s)) {
                    *value = "[redacted]".into();
                }
            }
        }
        let truncated = open.size > open.body.len() as u64 && !open.encoded;
        Message {
            start: open.start,
            headers,
            body: Body {
                size: open.size,
                text: String::from_utf8_lossy(&open.body).into_owned(),
                truncated,
            },
            started_us: open.started_us,
            finished_us: now_us,
            offset: open.offset,
        }
    }
}

enum Head {
    Partial,
    Bad,
    /// An informational response that was read and dropped.
    Skipped,
    Open(Box<Open>),
}

fn partial(buffered: usize) -> Head {
    if buffered > MAX_HEAD { Head::Bad } else { Head::Partial }
}

fn collect(raw: &[httparse::Header]) -> Headers {
    raw.iter()
        .filter(|h| !h.name.is_empty())
        .map(|h| (h.name.to_string(), String::from_utf8_lossy(h.value).into_owned()))
        .collect()
}

fn header<'a>(headers: &'a Headers, name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.trim())
}

fn is_chunked(headers: &Headers) -> bool {
    header(headers, "transfer-encoding").is_some_and(|v| v.to_ascii_lowercase().contains("chunked"))
}

fn request_framing(headers: &Headers) -> Framing {
    if is_chunked(headers) {
        return Framing::Chunked(Chunk::Size);
    }
    match header(headers, "content-length").and_then(|v| v.parse::<u64>().ok()) {
        Some(n) if n > 0 => Framing::Length(n),
        _ => Framing::Length(0),
    }
}

fn response_framing(status: u16, head_request: bool, headers: &Headers) -> Framing {
    if head_request || status == 204 || status == 304 {
        return Framing::Length(0);
    }
    if is_chunked(headers) {
        return Framing::Chunked(Chunk::Size);
    }
    match header(headers, "content-length").and_then(|v| v.parse::<u64>().ok()) {
        Some(n) => Framing::Length(n),
        None => Framing::UntilClose,
    }
}

fn take(encoded: bool, body: &mut Vec<u8>, size: &mut u64, data: &[u8]) {
    *size += data.len() as u64;
    if !encoded && body.len() < BODY_CAP {
        let room = BODY_CAP - body.len();
        body.extend_from_slice(&data[..data.len().min(room)]);
    }
}

enum Chunked {
    /// Needs more bytes.
    More,
    Progress,
    Done,
    Bad,
}

fn chunked(
    state: &mut Chunk,
    buf: &mut Vec<u8>,
    offset: &mut u64,
    encoded: bool,
    body: &mut Vec<u8>,
    size: &mut u64,
) -> Chunked {
    match state {
        Chunk::Size => {
            let Some(end) = find_crlf(buf) else {
                return if buf.len() > 1024 { Chunked::Bad } else { Chunked::More };
            };
            let line = String::from_utf8_lossy(&buf[..end]).into_owned();
            let hex = line.split(';').next().unwrap_or("").trim();
            let Ok(n) = u64::from_str_radix(hex, 16) else {
                return Chunked::Bad;
            };
            buf.drain(..end + 2);
            *offset += end as u64 + 2;
            *state = if n == 0 { Chunk::Trailer } else { Chunk::Data(n) };
            Chunked::Progress
        }
        Chunk::Data(remaining) => {
            if buf.is_empty() {
                return Chunked::More;
            }
            let n = (*remaining as usize).min(buf.len());
            take(encoded, body, size, &buf[..n]);
            buf.drain(..n);
            *offset += n as u64;
            *remaining -= n as u64;
            if *remaining == 0 {
                *state = Chunk::DataEnd;
            }
            Chunked::Progress
        }
        Chunk::DataEnd => {
            if buf.len() < 2 {
                return Chunked::More;
            }
            if &buf[..2] != b"\r\n" {
                return Chunked::Bad;
            }
            buf.drain(..2);
            *offset += 2;
            *state = Chunk::Size;
            Chunked::Progress
        }
        Chunk::Trailer => {
            let Some(end) = find_crlf(buf) else {
                return if buf.len() > MAX_HEAD {
                    Chunked::Bad
                } else {
                    Chunked::More
                };
            };
            buf.drain(..end + 2);
            *offset += end as u64 + 2;
            if end == 0 { Chunked::Done } else { Chunked::Progress }
        }
    }
}

fn find_crlf(buf: &[u8]) -> Option<usize> {
    buf.windows(2).position(|w| w == b"\r\n")
}

/// Whether `data` starts like an HTTP/1 request (`Some(true)`), a response (`Some(false)`), or is
/// something else (`None`). `Err` means too short to tell.
pub fn sniff(data: &[u8]) -> Result<Option<bool>, ()> {
    const METHODS: [&[u8]; 9] = [
        b"GET ",
        b"POST ",
        b"PUT ",
        b"DELETE ",
        b"HEAD ",
        b"OPTIONS ",
        b"PATCH ",
        b"CONNECT ",
        b"TRACE ",
    ];
    if data.starts_with(b"HTTP/1.") {
        return Ok(Some(false));
    }
    if METHODS.iter().any(|m| data.starts_with(m)) {
        return Ok(Some(true));
    }
    let could_be = METHODS.iter().any(|m| m.starts_with(data)) || b"HTTP/1.".starts_with(data);
    if could_be && data.len() < 8 { Err(()) } else { Ok(None) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn requests() -> Parser {
        Parser::new(Role::Requests, true)
    }

    fn responses() -> Parser {
        Parser::new(Role::Responses, true)
    }

    #[test]
    fn parses_a_get_request() {
        let msgs = requests().feed(b"GET /a?b=1 HTTP/1.1\r\nHost: svc\r\n\r\n", 5);
        assert_eq!(msgs.len(), 1);
        let StartLine::Request { method, path, version } = &msgs[0].start else {
            panic!()
        };
        assert_eq!(
            (method.as_str(), path.as_str(), version.as_str()),
            ("GET", "/a?b=1", "HTTP/1.1")
        );
        assert_eq!(msgs[0].started_us, 5);
    }

    #[test]
    fn waits_for_a_split_head_and_body() {
        let mut p = requests();
        assert!(p.feed(b"POST /x HTTP/1.1\r\nContent-Len", 1).is_empty());
        assert!(p.feed(b"gth: 5\r\n\r\nhe", 2).is_empty());
        let msgs = p.feed(b"llo", 3);
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].body.text, "hello");
        assert_eq!((msgs[0].started_us, msgs[0].finished_us), (1, 3));
    }

    #[test]
    fn pipelined_messages_come_out_in_order() {
        let mut p = requests();
        let msgs = p.feed(b"GET /1 HTTP/1.1\r\n\r\nGET /2 HTTP/1.1\r\n\r\n", 1);
        assert_eq!(msgs.len(), 2);
        assert!(msgs[1].offset > msgs[0].offset);
    }

    #[test]
    fn redacts_sensitive_headers() {
        let msgs = requests().feed(
            b"GET / HTTP/1.1\r\nAuthorization: Bearer secret\r\nCookie: a=b\r\nAccept: */*\r\n\r\n",
            1,
        );
        let h = &msgs[0].headers;
        assert_eq!(header(h, "authorization"), Some("[redacted]"));
        assert_eq!(header(h, "cookie"), Some("[redacted]"));
        assert_eq!(header(h, "accept"), Some("*/*"));
    }

    #[test]
    fn keeps_headers_when_redaction_is_off() {
        let mut p = Parser::new(Role::Requests, false);
        let msgs = p.feed(b"GET / HTTP/1.1\r\nAuthorization: Bearer secret\r\n\r\n", 1);
        assert_eq!(header(&msgs[0].headers, "authorization"), Some("Bearer secret"));
    }

    #[test]
    fn decodes_a_chunked_response() {
        let mut p = responses();
        p.head_requests.push_back(false);
        let msgs = p.feed(
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nWiki\r\n5;ext=1\r\npedia\r\n0\r\nX-T: 1\r\n\r\n",
            9,
        );
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].body.text, "Wikipedia");
        assert_eq!(msgs[0].body.size, 9);
    }

    #[test]
    fn a_response_without_length_ends_at_close() {
        let mut p = responses();
        p.head_requests.push_back(false);
        assert!(p.feed(b"HTTP/1.0 200 OK\r\n\r\nabc", 1).is_empty());
        assert!(p.feed(b"def", 2).is_empty());
        let msg = p.close(3).unwrap();
        assert_eq!(msg.body.text, "abcdef");
    }

    #[test]
    fn head_and_204_responses_have_no_body() {
        let mut p = responses();
        p.head_requests.push_back(true);
        p.head_requests.push_back(false);
        let msgs = p.feed(
            b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nHTTP/1.1 204 No Content\r\n\r\n",
            1,
        );
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].body.size, 0);
    }

    #[test]
    fn skips_100_continue() {
        let mut p = responses();
        p.head_requests.push_back(false);
        let msgs = p.feed(
            b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 201 Created\r\nContent-Length: 0\r\n\r\n",
            1,
        );
        assert_eq!(msgs.len(), 1);
        assert!(matches!(msgs[0].start, StartLine::Response { status: 201, .. }));
    }

    #[test]
    fn large_bodies_are_counted_but_cut_off() {
        let mut p = requests();
        let len = BODY_CAP * 3;
        let mut data = format!("POST / HTTP/1.1\r\nContent-Length: {len}\r\n\r\n").into_bytes();
        data.extend(std::iter::repeat_n(b'x', len));
        let msgs = p.feed(&data, 1);
        assert_eq!(msgs[0].body.size, len as u64);
        assert_eq!(msgs[0].body.text.len(), BODY_CAP);
        assert!(msgs[0].body.truncated);
    }

    #[test]
    fn encoded_bodies_are_not_shown() {
        let mut p = responses();
        p.head_requests.push_back(false);
        let msgs = p.feed(
            b"HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: 3\r\n\r\n\x1f\x8b\x08",
            1,
        );
        assert_eq!(msgs[0].body.size, 3);
        assert!(msgs[0].body.text.is_empty());
        assert!(!msgs[0].body.truncated);
    }

    #[test]
    fn garbage_kills_the_parser() {
        let mut p = requests();
        assert!(p.feed(b"\x16\x03\x01\x02\x00\x01\x00\x01\xfc\x03\x03", 1).is_empty());
        assert!(p.is_dead());
        assert!(p.feed(b"GET / HTTP/1.1\r\n\r\n", 2).is_empty());
    }

    #[test]
    fn upgrade_stops_following_the_stream() {
        let mut p = responses();
        p.head_requests.push_back(false);
        assert!(p.feed(b"HTTP/1.1 101 Switching Protocols\r\n\r\n", 1).is_empty());
        assert!(p.is_dead());
    }

    #[test]
    fn sniffing_tells_requests_from_responses_and_noise() {
        assert_eq!(sniff(b"GET / HTTP/1.1"), Ok(Some(true)));
        assert_eq!(sniff(b"HTTP/1.1 200 OK"), Ok(Some(false)));
        assert_eq!(sniff(b"\x16\x03\x01\x00"), Ok(None));
        assert_eq!(sniff(b"PRI * HTTP/2.0"), Ok(None));
        assert_eq!(sniff(b"GE"), Err(()));
    }
}
