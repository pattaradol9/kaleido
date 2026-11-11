//! The query language of the Traffic page.
//!
//! A query is a list of terms, all of which a row has to satisfy:
//!
//! ```text
//! status:>=500 method:POST,PUT dst:payments latency:>250ms -path:/health*
//! (proto:http OR proto:grpc) error:true age:<5m
//! header:authorization body:"order_id" sql:select*orders
//! ```
//!
//! * `field:value` tests one field; a bare word or quoted phrase searches all of a row's text.
//! * Terms are joined by `AND` (implied), `OR`, parentheses; `-term` or `NOT term` negates one.
//! * Text values match anywhere, ignoring case. `*` is a wildcard that then has to span the whole
//!   value (`path:/api/*`), `=value` must match exactly, `~regex` is a regular expression, and a
//!   quoted value is taken literally. Several values separated by commas mean "any of these".
//! * Numeric fields take `404`, `>=500`, `400..499`, `4xx`, and units: `250ms`, `1.5s`, `10KiB`, `5m`.
//!
//! A field that a row doesn't have (`status` on a DNS lookup) doesn't match it, so `-status:500`
//! keeps DNS lookups.

use std::borrow::Cow;

use kaleido_observe_proto::{Endpoint, HttpExchange, grpc_status_name};
use regex::{Regex, RegexBuilder};

use super::observe::Traffic;

/// One end of an exchange, as the table names it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct End {
    /// What the table shows: a pod, service or node name, or the address when nothing is known.
    pub label: String,
    pub name: String,
    pub namespace: String,
    pub kind: String,
    /// The Deployment, StatefulSet... a pod belongs to.
    pub workload: String,
    pub ip: String,
    pub port: u16,
}

impl End {
    /// The names a `src:` or `dst:` term is tried against.
    fn names(&self) -> Vec<Cow<'_, str>> {
        let mut names = vec![Cow::Borrowed(self.label.as_str())];
        for s in [&self.name, &self.workload] {
            if !s.is_empty() {
                names.push(Cow::Borrowed(s.as_str()));
            }
        }
        if !self.namespace.is_empty() {
            names.push(Cow::Owned(format!("{}/{}", self.namespace, self.name)));
            if !self.workload.is_empty() {
                names.push(Cow::Owned(format!("{}/{}", self.namespace, self.workload)));
            }
        }
        names.push(Cow::Borrowed(self.ip.as_str()));
        names.push(Cow::Owned(format!("{}:{}", self.ip, self.port)));
        names
    }
}

/// What a query is asked about: an exchange and its two ends.
pub struct Row<'a> {
    pub traffic: &'a Traffic,
    pub src: &'a End,
    pub dst: &'a End,
    pub now_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    pub message: String,
    /// Where it went wrong, in characters from the start of the query.
    pub start: usize,
    pub end: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Field {
    Text,
    Proto,
    Method,
    Path,
    Host,
    Url,
    Status,
    Grpc,
    Dns,
    Qtype,
    Rcode,
    Op,
    Statement,
    Result,
    Database,
    User,
    Src,
    Dst,
    Service,
    Ns,
    SrcNs,
    DstNs,
    Ip,
    SrcIp,
    DstIp,
    Port,
    SrcPort,
    DstPort,
    Node,
    Latency,
    Size,
    ReqSize,
    Age,
    Header,
    ReqHeader,
    ResHeader,
    Body,
    ReqBody,
    ResBody,
    Error,
    Tls,
    Mesh,
}

/// A field as the help and the suggestions describe it.
pub struct FieldInfo {
    pub field: Field,
    pub name: &'static str,
    pub aliases: &'static [&'static str],
    pub help: &'static str,
    /// Values worth suggesting.
    pub values: &'static [&'static str],
}

const fn info(
    field: Field,
    name: &'static str,
    aliases: &'static [&'static str],
    help: &'static str,
    values: &'static [&'static str],
) -> FieldInfo {
    FieldInfo {
        field,
        name,
        aliases,
        help,
        values,
    }
}

pub const FIELDS: &[FieldInfo] = &[
    info(
        Field::Proto,
        "proto",
        &["protocol"],
        "http (gRPC included), grpc, dns, db, redis, postgres, mysql",
        &["http", "grpc", "dns", "db", "redis", "postgres", "mysql"],
    ),
    info(
        Field::Method,
        "method",
        &[],
        "HTTP method",
        &["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"],
    ),
    info(Field::Path, "path", &[], "HTTP path and query string", &[]),
    info(Field::Host, "host", &[], "HTTP Host header", &[]),
    info(Field::Url, "url", &[], "Host and path together", &[]),
    info(
        Field::Status,
        "status",
        &["code"],
        "HTTP status: 404, >=500, 400..499, 5xx (0 is no response)",
        &["2xx", "3xx", "4xx", "5xx", ">=400", ">=500", "0"],
    ),
    info(
        Field::Grpc,
        "grpc",
        &["grpc-status"],
        "gRPC status: a number or name such as UNAVAILABLE",
        &["OK", "NOT_FOUND", "UNAVAILABLE", "INTERNAL", "DEADLINE_EXCEEDED", ">0"],
    ),
    info(Field::Dns, "dns", &["qname"], "DNS name asked for", &[]),
    info(
        Field::Qtype,
        "qtype",
        &[],
        "DNS record type",
        &["A", "AAAA", "CNAME", "SRV", "PTR", "TXT"],
    ),
    info(
        Field::Rcode,
        "rcode",
        &[],
        "DNS answer code (none: no answer)",
        &["NOERROR", "NXDOMAIN", "SERVFAIL", "none"],
    ),
    info(
        Field::Op,
        "op",
        &["operation", "verb"],
        "Database command: SELECT, GET...",
        &["SELECT", "INSERT", "UPDATE", "DELETE", "GET", "SET"],
    ),
    info(
        Field::Statement,
        "sql",
        &["statement", "query", "cmd"],
        "Database statement or command line",
        &[],
    ),
    info(Field::Result, "result", &[], "What the database answered", &[]),
    info(Field::Database, "db", &["database"], "Database name", &[]),
    info(Field::User, "user", &[], "Database user", &[]),
    info(
        Field::Src,
        "src",
        &["source", "from", "client"],
        "Caller: name, namespace/name, workload or address",
        &[],
    ),
    info(
        Field::Dst,
        "dst",
        &["destination", "dest", "to", "server"],
        "Callee: name, namespace/name, workload or address",
        &[],
    ),
    info(
        Field::Service,
        "service",
        &["svc"],
        "Name of either Kubernetes Service",
        &[],
    ),
    info(Field::Ns, "ns", &["namespace"], "Namespace of either end", &[]),
    info(Field::SrcNs, "src.ns", &[], "Namespace of the caller", &[]),
    info(Field::DstNs, "dst.ns", &[], "Namespace of the callee", &[]),
    info(Field::Ip, "ip", &[], "Address of either end (10.42.* works)", &[]),
    info(Field::SrcIp, "src.ip", &[], "Address of the caller", &[]),
    info(Field::DstIp, "dst.ip", &[], "Address of the callee", &[]),
    info(Field::Port, "port", &[], "Port of either end", &[]),
    info(Field::SrcPort, "src.port", &[], "Port of the caller", &[]),
    info(Field::DstPort, "dst.port", &[], "Port of the callee", &[]),
    info(Field::Node, "node", &[], "Node whose agent saw it", &[]),
    info(
        Field::Latency,
        "latency",
        &["duration"],
        "Time to the response: >250ms, <1s, 100ms..2s",
        &[">100ms", ">500ms", ">1s"],
    ),
    info(
        Field::Size,
        "size",
        &[],
        "Response body size: >10KiB",
        &[">1KiB", ">100KiB", ">1MiB"],
    ),
    info(Field::ReqSize, "req.size", &[], "Request body size", &[]),
    info(
        Field::Age,
        "age",
        &[],
        "How long ago: <5m is the last five minutes",
        &["<1m", "<5m", "<1h"],
    ),
    info(
        Field::Header,
        "header",
        &[],
        "A header of either message: name or name=value",
        &["content-type=", "authorization", "x-request-id"],
    ),
    info(Field::ReqHeader, "req.header", &[], "A request header", &[]),
    info(
        Field::ResHeader,
        "res.header",
        &["resp.header"],
        "A response header",
        &[],
    ),
    info(Field::Body, "body", &[], "Either body (the captured start of it)", &[]),
    info(Field::ReqBody, "req.body", &[], "Request body", &[]),
    info(Field::ResBody, "res.body", &["resp.body"], "Response body", &[]),
    info(
        Field::Error,
        "error",
        &["failed"],
        "Failed: 4xx/5xx, gRPC errors, DNS failures, database errors",
        &["true", "false"],
    ),
    info(
        Field::Tls,
        "tls",
        &[],
        "Read as plaintext inside a TLS connection",
        &["true", "false"],
    ),
    info(
        Field::Mesh,
        "mesh",
        &[],
        "Read beside a sidecar: out (caller's) or in (callee's)",
        &["in", "out"],
    ),
];

/// The field a name or alias stands for, ignoring case.
pub fn field_named(name: &str) -> Option<Field> {
    FIELDS
        .iter()
        .find(|i| i.name.eq_ignore_ascii_case(name) || i.aliases.iter().any(|a| a.eq_ignore_ascii_case(name)))
        .map(|i| i.field)
}

fn info_of(field: Field) -> Option<&'static FieldInfo> {
    FIELDS.iter().find(|i| i.field == field)
}

// ---------------------------------------------------------------------------------------------
// Values

#[derive(Debug, Clone)]
enum Pattern {
    Contains(String),
    Exact(String),
    Regex(Regex),
}

impl Pattern {
    fn is_match(&self, hay: &str) -> bool {
        match self {
            Pattern::Contains(needle) => contains_ignore_case(hay, needle),
            Pattern::Exact(want) => hay.eq_ignore_ascii_case(want) || hay.to_lowercase() == *want,
            Pattern::Regex(re) => re.is_match(hay),
        }
    }
}

/// `needle` (already lower case) in `hay`, ignoring case, without allocating for ASCII text.
fn contains_ignore_case(hay: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    if hay.is_ascii() && needle.is_ascii() {
        let (h, n) = (hay.as_bytes(), needle.as_bytes());
        return h.len() >= n.len() && h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n));
    }
    hay.to_lowercase().contains(needle)
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Num {
    Eq(f64),
    Lt(f64),
    Le(f64),
    Gt(f64),
    Ge(f64),
    Range(f64, f64),
}

impl Num {
    fn holds(self, v: f64) -> bool {
        match self {
            Num::Eq(x) => v == x,
            Num::Lt(x) => v < x,
            Num::Le(x) => v <= x,
            Num::Gt(x) => v > x,
            Num::Ge(x) => v >= x,
            Num::Range(a, b) => v >= a && v <= b,
        }
    }
}

#[derive(Debug, Clone)]
enum Test {
    Text(Pattern),
    Nums(Num),
    Bool(bool),
    Header { name: Pattern, value: Option<Pattern> },
}

#[derive(Debug, Clone)]
struct Term {
    field: Field,
    /// Any of these (values separated by commas).
    any: Vec<Test>,
}

#[derive(Debug, Clone)]
enum Expr {
    Term(Term),
    Not(Box<Expr>),
    And(Vec<Expr>),
    Or(Vec<Expr>),
}

#[derive(Debug, Clone, Default)]
pub struct Query {
    expr: Option<Expr>,
    needs_ends: bool,
    uses_time: bool,
}

// ---------------------------------------------------------------------------------------------
// Lexing

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Open,
    Close,
    And,
    Or,
    Not,
    Word {
        negated: bool,
        field: Option<String>,
        value: String,
        quoted: bool,
    },
}

struct Lexed {
    tok: Tok,
    start: usize,
    end: usize,
}

fn err(message: impl Into<String>, start: usize, end: usize) -> ParseError {
    ParseError {
        message: message.into(),
        start,
        end,
    }
}

fn lex(text: &str) -> Result<Vec<Lexed>, ParseError> {
    let c: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < c.len() {
        if c[i].is_whitespace() {
            i += 1;
            continue;
        }
        let start = i;
        if c[i] == '(' || c[i] == ')' {
            out.push(Lexed {
                tok: if c[i] == '(' { Tok::Open } else { Tok::Close },
                start,
                end: i + 1,
            });
            i += 1;
            continue;
        }
        // `-(` negates a group, as `NOT (` does.
        if c[i] == '-' && c.get(i + 1) == Some(&'(') {
            out.push(Lexed {
                tok: Tok::Not,
                start,
                end: i + 1,
            });
            i += 1;
            continue;
        }
        let mut negated = false;
        if c[i] == '-' && c.get(i + 1).is_some_and(|n| !n.is_whitespace() && *n != ')') {
            negated = true;
            i += 1;
        }
        // `field:` is an identifier that starts with a letter and is followed by a colon.
        let mut field = None;
        if c.get(i).is_some_and(|ch| ch.is_ascii_alphabetic()) {
            let mut j = i;
            while c
                .get(j)
                .is_some_and(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
            {
                j += 1;
            }
            if c.get(j) == Some(&':') {
                field = Some(c[i..j].iter().collect::<String>());
                i = j + 1;
            }
        }
        let (value, quoted) = if c.get(i) == Some(&'"') {
            let mut j = i + 1;
            let mut v = String::new();
            loop {
                match c.get(j) {
                    None => return Err(err("this quote is never closed", i, c.len())),
                    Some('\\') if matches!(c.get(j + 1), Some('"' | '\\')) => {
                        v.push(c[j + 1]);
                        j += 2;
                    }
                    Some('"') => break,
                    Some(ch) => {
                        v.push(*ch);
                        j += 1;
                    }
                }
            }
            i = j + 1;
            (v, true)
        } else {
            let mut j = i;
            let regex = c.get(i) == Some(&'~');
            let mut groups = 0usize;
            let mut classes = 0usize;
            while let Some(&ch) = c.get(j) {
                if ch.is_whitespace() {
                    break;
                }
                if regex && ch == '\\' {
                    j = (j + 2).min(c.len());
                    continue;
                }
                if regex {
                    match ch {
                        '[' => classes += 1,
                        ']' => classes = classes.saturating_sub(1),
                        '(' if classes == 0 => groups += 1,
                        ')' if classes == 0 && groups > 0 => groups -= 1,
                        ')' if classes == 0 => break,
                        _ => {}
                    }
                } else if ch == ')' {
                    break;
                }
                j += 1;
            }
            let v: String = c[i..j].iter().collect();
            i = j;
            (v, false)
        };
        let tok = match (&field, negated, quoted, value.as_str()) {
            (None, false, false, "AND") => Tok::And,
            (None, false, false, "OR") => Tok::Or,
            (None, false, false, "NOT") => Tok::Not,
            _ => Tok::Word {
                negated,
                field,
                value,
                quoted,
            },
        };
        out.push(Lexed { tok, start, end: i });
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// Parsing

struct Parser {
    toks: Vec<Lexed>,
    at: usize,
    needs_ends: bool,
    uses_time: bool,
    len: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Lexed> {
        self.toks.get(self.at)
    }

    fn expr(&mut self) -> Result<Expr, ParseError> {
        let mut parts = vec![self.and()?];
        while matches!(self.peek().map(|l| &l.tok), Some(Tok::Or)) {
            let or = self.at;
            self.at += 1;
            if !self.starts_primary() {
                let l = &self.toks[or];
                return Err(err("OR needs a search on both sides", l.start, l.end));
            }
            parts.push(self.and()?);
        }
        Ok(if parts.len() == 1 {
            parts.remove(0)
        } else {
            Expr::Or(parts)
        })
    }

    fn starts_primary(&self) -> bool {
        matches!(
            self.peek().map(|l| &l.tok),
            Some(Tok::Open | Tok::Not | Tok::Word { .. })
        )
    }

    fn and(&mut self) -> Result<Expr, ParseError> {
        let mut parts = vec![self.unary()?];
        loop {
            if matches!(self.peek().map(|l| &l.tok), Some(Tok::And)) {
                let and = self.at;
                self.at += 1;
                if !self.starts_primary() {
                    let l = &self.toks[and];
                    return Err(err("AND needs a search on both sides", l.start, l.end));
                }
            } else if !self.starts_primary() {
                break;
            }
            parts.push(self.unary()?);
        }
        Ok(if parts.len() == 1 {
            parts.remove(0)
        } else {
            Expr::And(parts)
        })
    }

    fn unary(&mut self) -> Result<Expr, ParseError> {
        if matches!(self.peek().map(|l| &l.tok), Some(Tok::Not)) {
            let not = self.at;
            self.at += 1;
            if !self.starts_primary() {
                let l = &self.toks[not];
                return Err(err("NOT needs something to negate", l.start, l.end));
            }
            return Ok(Expr::Not(Box::new(self.unary()?)));
        }
        self.primary()
    }

    fn primary(&mut self) -> Result<Expr, ParseError> {
        let Some(l) = self.toks.get(self.at) else {
            return Err(err("the query ends too soon", self.len, self.len));
        };
        let (start, end) = (l.start, l.end);
        match l.tok.clone() {
            Tok::Open => {
                self.at += 1;
                if matches!(self.peek().map(|l| &l.tok), Some(Tok::Close)) {
                    return Err(err("nothing between the parentheses", start, end + 1));
                }
                let inner = self.expr()?;
                match self.peek().map(|l| &l.tok) {
                    Some(Tok::Close) => {
                        self.at += 1;
                        Ok(inner)
                    }
                    _ => Err(err("this ( has no closing )", start, end)),
                }
            }
            Tok::Close => Err(err("this ) closes nothing", start, end)),
            Tok::And | Tok::Or | Tok::Not => Err(err("a search is missing here", start, end)),
            Tok::Word {
                negated,
                field,
                value,
                quoted,
            } => {
                self.at += 1;
                let term = self.term(field.as_deref(), &value, quoted, start, end)?;
                let expr = Expr::Term(term);
                Ok(if negated { Expr::Not(Box::new(expr)) } else { expr })
            }
        }
    }

    fn term(
        &mut self,
        field: Option<&str>,
        value: &str,
        quoted: bool,
        start: usize,
        end: usize,
    ) -> Result<Term, ParseError> {
        let field = match field {
            None => Field::Text,
            Some(name) => field_named(name).ok_or_else(|| {
                err(
                    format!(
                        "unknown field {name:?}. Quote the word to search for it as text, or pick one of: {}",
                        FIELDS.iter().map(|i| i.name).collect::<Vec<_>>().join(", ")
                    ),
                    start,
                    end,
                )
            })?,
        };
        if value.is_empty() && !quoted {
            let name = info_of(field).map_or("", |i| i.name);
            return Err(err(format!("{name}: needs a value"), start, end));
        }
        if matches!(
            field,
            Field::Text
                | Field::Src
                | Field::Dst
                | Field::Service
                | Field::Ns
                | Field::SrcNs
                | Field::DstNs
                | Field::Ip
                | Field::SrcIp
                | Field::DstIp
                | Field::Port
                | Field::SrcPort
                | Field::DstPort
        ) {
            self.needs_ends = true;
        }
        if field == Field::Age {
            self.uses_time = true;
        }
        let parts: Vec<&str> = if !quoted && splits(field) {
            value.split(',').filter(|p| !p.is_empty()).collect()
        } else {
            vec![value]
        };
        if parts.is_empty() {
            return Err(err("provide at least one value between the commas", start, end));
        }
        let mut any = Vec::new();
        for part in parts {
            any.push(test_for(field, part, quoted).map_err(|m| err(m, start, end))?);
        }
        Ok(Term { field, any })
    }
}

/// Fields whose value may list alternatives with commas.
fn splits(field: Field) -> bool {
    !matches!(
        field,
        Field::Text
            | Field::Path
            | Field::Url
            | Field::Host
            | Field::Statement
            | Field::Result
            | Field::Body
            | Field::ReqBody
            | Field::ResBody
            | Field::Header
            | Field::ReqHeader
            | Field::ResHeader
            | Field::Dns
    )
}

/// Fields compared as a whole rather than as a part of the text.
fn exact_by_default(field: Field) -> bool {
    matches!(
        field,
        Field::Proto
            | Field::Method
            | Field::Qtype
            | Field::Rcode
            | Field::Op
            | Field::Mesh
            | Field::Ip
            | Field::SrcIp
            | Field::DstIp
    )
}

fn test_for(field: Field, raw: &str, quoted: bool) -> Result<Test, String> {
    match field {
        Field::Status | Field::Port | Field::SrcPort | Field::DstPort => {
            Ok(Test::Nums(parse_num(raw, Unit::Plain, field == Field::Status)?))
        }
        Field::Grpc => Ok(Test::Nums(parse_grpc(raw)?)),
        Field::Latency => Ok(Test::Nums(parse_num(raw, Unit::Duration, false)?)),
        Field::Size | Field::ReqSize => Ok(Test::Nums(parse_num(raw, Unit::Bytes, false)?)),
        Field::Age => Ok(Test::Nums(parse_num(raw, Unit::Age, false)?)),
        Field::Error | Field::Tls => match raw.to_ascii_lowercase().as_str() {
            "true" | "yes" | "1" => Ok(Test::Bool(true)),
            "false" | "no" | "0" => Ok(Test::Bool(false)),
            _ => Err(format!("{} is true or false", info_of(field).map_or("", |i| i.name))),
        },
        Field::Header | Field::ReqHeader | Field::ResHeader => {
            let (name, value) = match raw.split_once('=') {
                Some((n, v)) => (n, Some(v)),
                None => (raw, None),
            };
            if name.is_empty() {
                return Err("a header needs a name: header:content-type=json".into());
            }
            Ok(Test::Header {
                name: Pattern::Exact(name.to_lowercase()),
                value: match value {
                    Some(v) if !v.is_empty() => Some(parse_pattern(v, quoted, false)?),
                    _ => None,
                },
            })
        }
        _ => Ok(Test::Text(parse_pattern(raw, quoted, exact_by_default(field))?)),
    }
}

fn parse_pattern(raw: &str, quoted: bool, exact: bool) -> Result<Pattern, String> {
    if quoted {
        return Ok(Pattern::Contains(raw.to_lowercase()));
    }
    if let Some(re) = raw.strip_prefix('~') {
        return RegexBuilder::new(re)
            .case_insensitive(true)
            .build()
            .map(Pattern::Regex)
            .map_err(|e| {
                format!(
                    "not a regular expression: {}",
                    e.to_string().lines().last().unwrap_or("")
                )
            });
    }
    if let Some(want) = raw.strip_prefix('=') {
        return Ok(Pattern::Exact(want.to_lowercase()));
    }
    if raw.contains('*') {
        let body: String = raw.split('*').map(regex::escape).collect::<Vec<_>>().join(".*");
        return RegexBuilder::new(&format!("^{body}$"))
            .case_insensitive(true)
            .dot_matches_new_line(true)
            .build()
            .map(Pattern::Regex)
            .map_err(|e| e.to_string());
    }
    Ok(if exact {
        Pattern::Exact(raw.to_lowercase())
    } else {
        Pattern::Contains(raw.to_lowercase())
    })
}

#[derive(Clone, Copy, PartialEq)]
enum Unit {
    Plain,
    /// Microseconds; a bare number is milliseconds.
    Duration,
    Bytes,
    /// Milliseconds; a bare number is seconds.
    Age,
}

fn parse_num(raw: &str, unit: Unit, classes: bool) -> Result<Num, String> {
    if classes && raw.len() == 3 && raw.as_bytes()[0].is_ascii_digit() && raw[1..].eq_ignore_ascii_case("xx") {
        let hundreds = f64::from(raw.as_bytes()[0] - b'0') * 100.0;
        return Ok(Num::Range(hundreds, hundreds + 99.0));
    }
    if let Some((a, b)) = raw.split_once("..") {
        let (a, b) = (parse_amount(a, unit)?, parse_amount(b, unit)?);
        return Ok(Num::Range(a.min(b), a.max(b)));
    }
    for (prefix, make) in [
        (">=", Num::Ge as fn(f64) -> Num),
        ("<=", Num::Le),
        (">", Num::Gt),
        ("<", Num::Lt),
        ("=", Num::Eq),
    ] {
        if let Some(rest) = raw.strip_prefix(prefix) {
            return Ok(make(parse_amount(rest, unit)?));
        }
    }
    Ok(Num::Eq(parse_amount(raw, unit)?))
}

/// A number with its unit, in the base unit of the field (microseconds, bytes, milliseconds).
fn parse_amount(raw: &str, unit: Unit) -> Result<f64, String> {
    let raw = raw.trim();
    let split = raw
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(raw.len());
    let (digits, suffix) = raw.split_at(split);
    let n: f64 = digits.parse().map_err(|_| match unit {
        Unit::Plain => format!("{raw:?} isn't a number"),
        Unit::Duration => format!("{raw:?} isn't a duration such as 250ms or 1.5s"),
        Unit::Bytes => format!("{raw:?} isn't a size such as 512 or 10KiB"),
        Unit::Age => format!("{raw:?} isn't an age such as 30s, 5m or 2h"),
    })?;
    let suffix = suffix.to_lowercase();
    let factor = match (unit, suffix.as_str()) {
        (Unit::Plain, "") => 1.0,
        (Unit::Duration, "us" | "µs") => 1.0,
        (Unit::Duration, "ms" | "") => 1_000.0,
        (Unit::Duration, "s") => 1_000_000.0,
        (Unit::Duration, "m") => 60_000_000.0,
        (Unit::Bytes, "b" | "") => 1.0,
        (Unit::Bytes, "kb" | "kib" | "k") => 1024.0,
        (Unit::Bytes, "mb" | "mib" | "m") => 1024.0 * 1024.0,
        (Unit::Bytes, "gb" | "gib" | "g") => 1024.0 * 1024.0 * 1024.0,
        (Unit::Age, "ms") => 1.0,
        (Unit::Age, "s" | "") => 1_000.0,
        (Unit::Age, "m") => 60_000.0,
        (Unit::Age, "h") => 3_600_000.0,
        (Unit::Age, "d") => 86_400_000.0,
        _ => {
            return Err(format!(
                "{suffix:?} isn't a unit here{}",
                match unit {
                    Unit::Plain => ": this is a plain number",
                    Unit::Duration => " (use us, ms, s or m)",
                    Unit::Bytes => " (use B, KiB, MiB or GiB)",
                    Unit::Age => " (use s, m, h or d)",
                }
            ));
        }
    };
    Ok(n * factor)
}

fn parse_grpc(raw: &str) -> Result<Num, String> {
    if raw.starts_with(['>', '<', '=']) || raw.contains("..") || raw.starts_with(|c: char| c.is_ascii_digit()) {
        return parse_num(raw, Unit::Plain, false);
    }
    let want = raw.to_uppercase().replace('-', "_");
    (0..=16u32)
        .find(|c| grpc_status_name(*c) == want)
        .map(|c| Num::Eq(f64::from(c)))
        .ok_or_else(|| format!("{raw:?} is no gRPC status; use a number or a name such as UNAVAILABLE"))
}

impl Query {
    /// An empty query matches everything.
    pub fn parse(text: &str) -> Result<Query, ParseError> {
        let toks = lex(text)?;
        if toks.is_empty() {
            return Ok(Query::default());
        }
        let mut parser = Parser {
            toks,
            at: 0,
            needs_ends: false,
            uses_time: false,
            len: text.chars().count(),
        };
        let expr = parser.expr()?;
        if let Some(extra) = parser.peek() {
            return Err(match extra.tok {
                Tok::Close => err("this ) closes nothing", extra.start, extra.end),
                _ => err("didn't expect this here", extra.start, extra.end),
            });
        }
        Ok(Query {
            expr: Some(expr),
            needs_ends: parser.needs_ends,
            uses_time: parser.uses_time,
        })
    }

    pub fn is_empty(&self) -> bool {
        self.expr.is_none()
    }

    /// Whether [`matches`](Self::matches) looks at the names of the two ends, which the caller
    /// would otherwise not need to work out.
    pub fn needs_ends(&self) -> bool {
        self.needs_ends
    }

    /// Whether the answer changes as time passes (`age:`), so the rows have to be judged again.
    pub fn uses_time(&self) -> bool {
        self.uses_time
    }

    pub fn matches(&self, row: &Row) -> bool {
        self.expr.as_ref().is_none_or(|e| eval(e, row))
    }
}

// ---------------------------------------------------------------------------------------------
// Matching

fn eval(expr: &Expr, row: &Row) -> bool {
    match expr {
        Expr::Term(t) => t.any.iter().any(|test| eval_test(t.field, test, row)),
        Expr::Not(e) => !eval(e, row),
        Expr::And(parts) => parts.iter().all(|e| eval(e, row)),
        Expr::Or(parts) => parts.iter().any(|e| eval(e, row)),
    }
}

fn ends(t: &Traffic) -> (&Endpoint, &Endpoint) {
    t.ends()
}

fn eval_test(field: Field, test: &Test, row: &Row) -> bool {
    match test {
        Test::Text(p) => texts(field, row).iter().any(|s| p.is_match(s)),
        Test::Nums(n) if field == Field::Port => {
            let (client, server) = ends(row.traffic);
            n.holds(f64::from(client.port)) || n.holds(f64::from(server.port))
        }
        Test::Nums(n) => number(field, row).is_some_and(|v| n.holds(v)),
        Test::Bool(want) => match field {
            Field::Error => row.traffic.is_error() == *want,
            _ => {
                let tls = match row.traffic {
                    Traffic::Http(h) => h.tls,
                    Traffic::Query(q) => q.tls,
                    Traffic::Dns(_) => false,
                };
                tls == *want
            }
        },
        Test::Header { name, value } => {
            let Traffic::Http(h) = row.traffic else { return false };
            let sides: &[&Vec<(String, String)>] = match field {
                Field::ReqHeader => &[&h.request_headers],
                Field::ResHeader => &[&h.response_headers],
                _ => &[&h.request_headers, &h.response_headers],
            };
            sides
                .iter()
                .flat_map(|hs| hs.iter())
                .any(|(k, v)| name.is_match(k) && value.as_ref().is_none_or(|p| p.is_match(v)))
        }
    }
}

fn number(field: Field, row: &Row) -> Option<f64> {
    let (client, server) = ends(row.traffic);
    match field {
        Field::Status => match row.traffic {
            Traffic::Http(h) => Some(f64::from(h.status)),
            _ => None,
        },
        Field::Grpc => match row.traffic {
            Traffic::Http(HttpExchange {
                grpc_status: Some(code),
                ..
            }) => Some(f64::from(*code)),
            _ => None,
        },
        Field::SrcPort => Some(f64::from(client.port)),
        Field::DstPort => Some(f64::from(server.port)),
        Field::Latency => Some(match row.traffic {
            Traffic::Http(h) => h.latency_us,
            Traffic::Dns(d) => d.latency_us,
            Traffic::Query(q) => q.latency_us,
        } as f64),
        Field::Size => match row.traffic {
            Traffic::Http(h) => Some(h.response_body.size as f64),
            _ => None,
        },
        Field::ReqSize => match row.traffic {
            Traffic::Http(h) => Some(h.request_body.size as f64),
            _ => None,
        },
        Field::Age => Some(row.now_ms.saturating_sub(row.traffic.time_ms()) as f64),
        _ => None,
    }
}

/// The strings a text term is tried against for this row; none when the row has no such field.
fn texts<'a>(field: Field, row: &'a Row) -> Vec<Cow<'a, str>> {
    let b = Cow::Borrowed;
    let (client, server) = ends(row.traffic);
    match (field, row.traffic) {
        (Field::Text, t) => haystack(t, row),
        (Field::Proto, Traffic::Http(h)) => {
            if h.is_grpc() {
                vec![b("http"), b("grpc")]
            } else {
                vec![b("http")]
            }
        }
        (Field::Proto, Traffic::Dns(_)) => vec![b("dns")],
        (Field::Proto, Traffic::Query(q)) => vec![b("db"), b(q.protocol.as_str())],
        (Field::Method, Traffic::Http(h)) => vec![b(h.method.as_str())],
        (Field::Path, Traffic::Http(h)) => vec![b(h.path.as_str())],
        (Field::Host, Traffic::Http(h)) => h.host().map(b).into_iter().collect(),
        (Field::Url, Traffic::Http(h)) => vec![Cow::Owned(format!("{}{}", h.host().unwrap_or(""), h.path))],
        (Field::Dns, Traffic::Dns(d)) => vec![b(d.name.as_str())],
        (Field::Qtype, Traffic::Dns(d)) => vec![b(d.qtype.as_str())],
        (Field::Rcode, Traffic::Dns(d)) => vec![b(d.rcode.as_deref().unwrap_or("none"))],
        (Field::Op, Traffic::Query(q)) => vec![b(q.operation.as_str())],
        (Field::Statement, Traffic::Query(q)) => vec![b(q.statement.as_str())],
        (Field::Result, Traffic::Query(q)) => vec![b(q.result.as_str())],
        (Field::Database, Traffic::Query(q)) => q.database.as_deref().map(b).into_iter().collect(),
        (Field::User, Traffic::Query(q)) => q.user.as_deref().map(b).into_iter().collect(),
        (Field::Node, t) => vec![b(match t {
            Traffic::Http(h) => h.node.as_str(),
            Traffic::Dns(d) => d.node.as_str(),
            Traffic::Query(q) => q.node.as_str(),
        })],
        (Field::Src, _) => row.src.names(),
        (Field::Dst, _) => row.dst.names(),
        (Field::Service, _) => [&row.src, &row.dst]
            .into_iter()
            .filter(|end| end.kind.eq_ignore_ascii_case("service"))
            .flat_map(|end| {
                let mut names = vec![b(end.name.as_str())];
                if !end.namespace.is_empty() {
                    names.push(Cow::Owned(format!("{}/{}", end.namespace, end.name)));
                }
                names
            })
            .collect(),
        (Field::Ns, _) => [&row.src.namespace, &row.dst.namespace]
            .into_iter()
            .filter(|n| !n.is_empty())
            .map(|n| b(n.as_str()))
            .collect(),
        (Field::SrcNs, _) => vec![b(row.src.namespace.as_str())],
        (Field::DstNs, _) => vec![b(row.dst.namespace.as_str())],
        (Field::Ip, _) => vec![b(client.ip.as_str()), b(server.ip.as_str())],
        (Field::SrcIp, _) => vec![b(client.ip.as_str())],
        (Field::DstIp, _) => vec![b(server.ip.as_str())],
        (Field::Mesh, t) => t.mesh().map(|m| b(m.leg.as_str())).into_iter().collect(),
        (Field::Body | Field::ReqBody | Field::ResBody, Traffic::Http(h)) => {
            let mut out = Vec::new();
            if field != Field::ResBody {
                out.push(b(h.request_body.text.as_str()));
            }
            if field != Field::ReqBody {
                out.push(b(h.response_body.text.as_str()));
            }
            out
        }
        _ => Vec::new(),
    }
}

/// What a bare word is looked for in: the request, the answer and the names at both ends.
fn haystack<'a>(t: &'a Traffic, row: &'a Row) -> Vec<Cow<'a, str>> {
    let b = Cow::Borrowed;
    let mut out: Vec<Cow<'a, str>> = match t {
        Traffic::Http(h) => {
            let mut v = vec![
                b(h.method.as_str()),
                b(h.path.as_str()),
                b(h.host().unwrap_or("")),
                Cow::Owned(h.status.to_string()),
                b(h.reason.as_str()),
                b(h.request_body.text.as_str()),
                b(h.response_body.text.as_str()),
            ];
            for (name, value) in h.request_headers.iter().chain(&h.response_headers) {
                v.extend([b(name.as_str()), b(value.as_str())]);
            }
            v
        }
        Traffic::Dns(d) => {
            let mut v = vec![
                b(d.name.as_str()),
                b(d.qtype.as_str()),
                b(d.rcode.as_deref().unwrap_or("")),
            ];
            v.extend(d.answers.iter().map(|a| b(a.as_str())));
            v
        }
        Traffic::Query(q) => vec![
            b(q.protocol.as_str()),
            b(q.operation.as_str()),
            b(q.statement.as_str()),
            b(q.result.as_str()),
            b(q.database.as_deref().unwrap_or("")),
            b(q.user.as_deref().unwrap_or("")),
        ],
    };
    out.extend(row.src.names());
    out.extend(row.dst.names());
    out
}

// ---------------------------------------------------------------------------------------------
// Editing help

/// A value to put in a query: quoted when it would not survive as it is.
pub fn quote(value: &str) -> String {
    let plain = !value.is_empty()
        && !value.starts_with(['-', '~', '=', '"', '(', ')'])
        && !value.contains(|c: char| c.is_whitespace() || matches!(c, '"' | '(' | ')' | ',' | '*'));
    if plain {
        value.to_string()
    } else {
        format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
    }
}

/// `field:value` for adding to a query, negated when `exclude`.
pub fn term(field: &str, value: &str, exclude: bool) -> String {
    format!("{}{field}:{}", if exclude { "-" } else { "" }, quote(value))
}

/// A suggestion for the word under the caret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suggestion {
    /// What replaces the word.
    pub insert: String,
    pub help: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Suggestions {
    /// The characters of the query the suggestions replace.
    pub start: usize,
    pub end: usize,
    pub items: Vec<Suggestion>,
}

/// Suggestions for the word at `caret` (a character index): field names while a word is being
/// typed, and values once it has a `field:`. `dynamic` supplies values only the caller knows, such
/// as the names of the pods in the capture.
pub fn suggest(text: &str, caret: usize, dynamic: &dyn Fn(Field) -> Vec<String>) -> Suggestions {
    let c: Vec<char> = text.chars().collect();
    let caret = caret.min(c.len());
    let is_break = |ch: char| ch.is_whitespace() || ch == '(' || ch == ')';
    let mut start = caret;
    while start > 0 && !is_break(c[start - 1]) {
        start -= 1;
    }
    let mut end = caret;
    while end < c.len() && !is_break(c[end]) {
        end += 1;
    }
    // Inside a quote there is nothing to complete.
    if c[..start].iter().filter(|ch| **ch == '"').count() % 2 == 1 {
        return Suggestions::default();
    }
    let word: String = c[start..caret].iter().collect();
    let (minus, rest) = match word.strip_prefix('-') {
        Some(r) => ("-", r.to_string()),
        None => ("", word.clone()),
    };
    if rest.contains('"') {
        return Suggestions::default();
    }
    let mut items = Vec::new();
    match rest.split_once(':') {
        None => {
            if rest.is_empty() {
                let items = [
                    Field::Status,
                    Field::Method,
                    Field::Dst,
                    Field::Proto,
                    Field::Latency,
                    Field::Age,
                ]
                .into_iter()
                .filter_map(info_of)
                .map(|i| Suggestion {
                    insert: format!("{minus}{}:", i.name),
                    help: i.help.to_string(),
                })
                .collect();
                return Suggestions { start, end, items };
            }
            let lower = rest.to_lowercase();
            for i in FIELDS {
                if i.name.starts_with(&lower) || i.aliases.iter().any(|a| a.starts_with(&lower)) {
                    items.push(Suggestion {
                        insert: format!("{minus}{}:", i.name),
                        help: i.help.to_string(),
                    });
                }
            }
            // `-` already says NOT.
            if minus.is_empty() && rest.chars().all(|ch| ch.is_ascii_uppercase()) {
                for (kw, help) in [("AND", "both"), ("OR", "either"), ("NOT", "not this")] {
                    if kw.starts_with(&rest) {
                        items.push(Suggestion {
                            insert: kw.to_string(),
                            help: help.to_string(),
                        });
                    }
                }
            }
        }
        Some((name, value)) => {
            let Some(field) = field_named(name) else {
                return Suggestions::default();
            };
            let lower = value.to_lowercase();
            let name = info_of(field).map_or(name, |i| i.name);
            let mut seen = std::collections::HashSet::new();
            let fixed = info_of(field).map_or(&[][..], |i| i.values);
            for v in fixed.iter().map(|v| v.to_string()).chain(dynamic(field)) {
                if v.to_lowercase().starts_with(&lower) && v.to_lowercase() != lower && seen.insert(v.clone()) {
                    items.push(Suggestion {
                        insert: format!("{minus}{name}:{}", quote_value(field, &v)),
                        help: String::new(),
                    });
                }
            }
        }
    }
    items.truncate(8);
    Suggestions { start, end, items }
}

/// Values such as `>=500` and `content-type=` are typed as they are; names with odd characters are quoted.
fn quote_value(field: Field, v: &str) -> String {
    match field {
        Field::Src | Field::Dst | Field::Service | Field::Ns | Field::SrcNs | Field::DstNs | Field::Node => quote(v),
        _ => v.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use kaleido_observe_proto::{Body, DnsExchange, HttpExchange, QueryExchange};

    use super::*;

    fn ep(ip: &str, port: u16) -> Endpoint {
        Endpoint { ip: ip.into(), port }
    }

    fn http(method: &str, path: &str, status: u16, latency_us: u64) -> Traffic {
        Traffic::Http(HttpExchange {
            id: 1,
            node: "node-1".into(),
            time_ms: 1_000_000,
            latency_us,
            client: ep("10.0.0.1", 40000),
            server: ep("10.0.0.2", 8080),
            method: method.into(),
            path: path.into(),
            version: "HTTP/1.1".into(),
            request_headers: vec![
                ("Host".into(), "shop.local".into()),
                ("Authorization".into(), "Bearer x".into()),
            ],
            request_body: Body::default(),
            status,
            reason: String::new(),
            response_headers: vec![("Content-Type".into(), "application/json".into())],
            response_body: Body {
                size: 2048,
                text: "{\"order_id\": 7}".into(),
                truncated: false,
            },
            grpc_status: None,
            tls: false,
            mesh: None,
        })
    }

    fn dns(name: &str, rcode: Option<&str>) -> Traffic {
        Traffic::Dns(DnsExchange {
            id: 2,
            node: "node-1".into(),
            time_ms: 1_000_000,
            latency_us: 300,
            client: ep("10.0.0.1", 5353),
            server: ep("10.0.0.53", 53),
            name: name.into(),
            qtype: "A".into(),
            rcode: rcode.map(str::to_string),
            answers: vec![],
        })
    }

    fn sql(statement: &str, ok: bool) -> Traffic {
        Traffic::Query(QueryExchange {
            id: 3,
            node: "node-1".into(),
            time_ms: 1_000_000,
            latency_us: 900,
            client: ep("10.0.0.1", 41000),
            server: ep("10.0.0.9", 5432),
            protocol: "postgres".into(),
            operation: statement.split(' ').next().unwrap_or("").to_uppercase(),
            statement: statement.into(),
            ok,
            result: if ok {
                "SELECT 1".into()
            } else {
                "relation missing".into()
            },
            user: Some("app".into()),
            database: Some("orders".into()),
            tls: false,
            mesh: None,
        })
    }

    fn end(label: &str, namespace: &str, ip: &str, port: u16) -> End {
        End {
            label: label.into(),
            name: label.into(),
            namespace: namespace.into(),
            kind: "Pod".into(),
            workload: label.split('-').next().unwrap_or("").into(),
            ip: ip.into(),
            port,
        }
    }

    fn check(query: &str, t: &Traffic) -> bool {
        let src = end("cart-7d9f", "shop", "10.0.0.1", 40000);
        let dst = end("payments-5b6c", "billing", "10.0.0.2", 8080);
        let q = Query::parse(query).unwrap_or_else(|e| panic!("{query:?}: {}", e.message));
        q.matches(&Row {
            traffic: t,
            src: &src,
            dst: &dst,
            now_ms: 1_060_000,
        })
    }

    #[test]
    fn an_empty_query_matches_everything() {
        assert!(Query::parse("").unwrap().is_empty());
        assert!(Query::parse("   ").unwrap().is_empty());
        assert!(check("", &http("GET", "/", 200, 1)));
    }

    #[test]
    fn http_fields() {
        let t = http("POST", "/api/v1/orders?x=1", 503, 250_000);
        assert!(check("method:POST", &t));
        assert!(check("method:post", &t));
        assert!(!check("method:GET", &t));
        assert!(check("method:GET,POST", &t));
        assert!(check("path:/api/v1/orders", &t));
        assert!(check("path:/api/*/orders*", &t));
        assert!(!check("path:/api/*/orders", &t), "a wildcard spans the whole value");
        assert!(check("path:~^/api/v[0-9]+/", &t));
        assert!(check("host:shop.local", &t));
        assert!(check("url:shop.local/api", &t));
        assert!(check("status:503", &t));
        assert!(check("status:5xx", &t));
        assert!(check("status:>=500", &t));
        assert!(check("status:500..599", &t));
        assert!(check("status:404,503", &t));
        assert!(!check("status:4xx", &t));
        assert!(check("proto:http", &t));
        assert!(!check("proto:dns", &t));
    }

    #[test]
    fn numbers_take_units() {
        let t = http("GET", "/", 200, 250_000);
        assert!(check("latency:>100ms", &t));
        assert!(check("latency:>=250ms", &t));
        assert!(!check("latency:>1s", &t));
        assert!(check("latency:100ms..1s", &t));
        assert!(check("latency:<0.5s", &t));
        assert!(check("latency:>100", &t), "a bare duration is milliseconds");
        assert!(check("size:>1KiB", &t));
        assert!(!check("size:>10KiB", &t));
        assert!(check("size:2048", &t));
        // The row is a minute old.
        assert!(check("age:<2m", &t));
        assert!(!check("age:<30s", &t));
        assert!(check("age:>30s", &t));
        assert!(check("dst.port:8080", &t));
        assert!(check("port:40000", &t));
    }

    #[test]
    fn headers_and_bodies() {
        let t = http("GET", "/", 200, 1);
        assert!(check("header:authorization", &t));
        assert!(check("header:content-type=json", &t));
        assert!(!check("req.header:content-type", &t));
        assert!(check("res.header:content-type", &t));
        assert!(!check("header:x-missing", &t));
        assert!(check("body:order_id", &t));
        assert!(check("res.body:\"order_id\"", &t));
        assert!(!check("req.body:order_id", &t));
    }

    #[test]
    fn names_of_the_two_ends() {
        let t = http("GET", "/", 200, 1);
        assert!(check("src:cart", &t));
        assert!(check("dst:payments", &t));
        assert!(check("dst:billing/payments-5b6c", &t));
        assert!(check("ns:billing", &t));
        assert!(check("ns:shop", &t), "either end");
        assert!(check("dst.ns:billing", &t));
        assert!(!check("src.ns:billing", &t));
        assert!(check("dst:10.0.0.2", &t));
        assert!(check("ip:10.0.0.*", &t));
        assert!(!check("ip:10.0.0", &t), "an address is compared whole");
    }

    #[test]
    fn dns_and_databases() {
        let d = dns("kubernetes.default.svc", Some("NXDOMAIN"));
        assert!(check("proto:dns", &d));
        assert!(check("dns:kubernetes", &d));
        assert!(check("rcode:nxdomain", &d));
        assert!(check("error:true", &d));
        assert!(!check("status:500", &d), "a field the row doesn't have doesn't match");
        assert!(check("-status:500", &d));
        let s = sql("select * from orders where id = ?", true);
        assert!(check("proto:postgres", &s));
        assert!(check("proto:db", &s));
        assert!(check("op:select", &s));
        assert!(check("sql:*from*orders*", &s));
        assert!(check("db:orders user:app", &s));
        assert!(check("error:false", &s));
        assert!(check("error:true", &sql("select 1", false)));
    }

    #[test]
    fn terms_combine() {
        let t = http("POST", "/pay", 500, 900_000);
        assert!(check("method:POST status:5xx", &t));
        assert!(check("method:POST AND status:5xx", &t));
        assert!(!check("method:GET status:5xx", &t));
        assert!(check("method:GET OR status:5xx", &t));
        assert!(check("(method:GET OR method:POST) status:5xx", &t));
        assert!(!check("-method:POST", &t));
        assert!(check("NOT method:GET", &t));
        assert!(check("-(method:GET OR path:/health)", &t));
        // AND binds tighter than OR.
        assert!(check("method:GET status:200 OR path:/pay", &t));
    }

    #[test]
    fn bare_words_search_the_text() {
        let t = http("GET", "/v1/cart", 200, 1);
        assert!(check("cart", &t));
        assert!(check("CART", &t));
        assert!(check("payments", &t), "the name of an end");
        assert!(check("GET 200", &t));
        assert!(!check("checkout", &t));
        assert!(check("\"v1/cart\"", &t));
        assert!(check("~v[0-9]/c", &t));
        assert!(check("/v1/*", &t));
    }

    #[test]
    fn mistakes_say_what_and_where() {
        let e = |q: &str| Query::parse(q).unwrap_err();
        let unknown = e("foo:bar");
        assert!(unknown.message.contains("unknown field"), "{}", unknown.message);
        assert_eq!((unknown.start, unknown.end), (0, 7));
        assert!(e("status:").message.contains("needs a value"));
        assert!(e("status:abc").message.contains("isn't a number"));
        assert!(e("latency:>5parsecs").message.contains("unit"));
        assert!(e("size:>1x").message.contains("unit"));
        assert!(e("error:maybe").message.contains("true or false"));
        assert!(e("grpc:SOMETHING").message.contains("gRPC status"));
        assert!(e("path:~(").message.contains("regular expression"));
        assert!(e("\"open").message.contains("never closed"));
        let paren = e("a (b");
        assert_eq!((paren.start, paren.end), (2, 3));
        assert!(e("a )").message.contains("closes nothing"));
        assert!(e("()").message.contains("nothing between"));
        assert!(e("a OR").message.contains("OR needs"));
        assert!(e("NOT").message.contains("NOT needs"));
        assert!(e("header:=x").message.contains("header needs a name"));
    }

    #[test]
    fn empty_alternatives_are_reported_instead_of_hiding_every_row() {
        for query in ["status:,,,", "method:,", "proto:,,"] {
            assert!(Query::parse(query).is_err(), "accepted {query}");
        }
    }

    #[test]
    fn regex_parentheses_and_escaped_delimiters_stay_in_the_value() {
        assert!(check("path:~^/(orders|users)$", &http("GET", "/orders", 200, 1)));
        assert!(check(
            "(path:~^/(orders|users)$ OR path:/health) status:200",
            &http("GET", "/users", 200, 1)
        ));
        assert!(check(r"path:~^/a\)b$", &http("GET", "/a)b", 200, 1)));
        assert!(check("(path:~^/[)]$)", &http("GET", "/)", 200, 1)));
    }

    #[test]
    fn bare_words_search_headers_bodies_and_database_results() {
        let t = http("GET", "/", 200, 1);
        for word in ["order_id", "application/json", "Authorization"] {
            assert!(check(word, &t), "did not find {word}");
        }
        let mut t = sql("INSERT INTO orders VALUES (1)", false);
        if let Traffic::Query(q) = &mut t {
            q.result = "duplicate key".into();
        }
        assert!(check("\"duplicate key\"", &t));
    }

    #[test]
    fn a_colon_in_text_needs_quotes_only_after_a_name() {
        // Starts with a digit: not a field.
        let t = http("GET", "/", 200, 1);
        assert!(check("10.0.0.2:8080", &t));
        assert!(check("\"localhost:80\"", &http("GET", "/localhost:80", 200, 1)));
        assert!(Query::parse("localhost:80").is_err());
    }

    #[test]
    fn grpc_status_by_name_or_number() {
        let Traffic::Http(mut h) = http("POST", "/pkg.Svc/Call", 200, 1) else {
            unreachable!()
        };
        h.request_headers
            .push(("content-type".into(), "application/grpc".into()));
        h.grpc_status = Some(14);
        let t = Traffic::Http(h);
        assert!(check("grpc:UNAVAILABLE", &t));
        assert!(check("grpc:14", &t));
        assert!(check("grpc:>0", &t));
        assert!(!check("grpc:OK", &t));
        assert!(check("proto:grpc", &t));
        assert!(check("proto:http", &t));
        assert!(check("error:true", &t));
        assert!(!check("grpc:UNAVAILABLE", &http("GET", "/", 200, 1)));
    }

    #[test]
    fn only_some_queries_need_the_names() {
        assert!(!Query::parse("status:500 method:GET").unwrap().needs_ends());
        assert!(Query::parse("dst:payments").unwrap().needs_ends());
        assert!(Query::parse("checkout").unwrap().needs_ends());
        assert!(Query::parse("ns:shop").unwrap().needs_ends());
    }

    #[test]
    fn values_are_quoted_when_they_need_it() {
        assert_eq!(quote("payments"), "payments");
        assert_eq!(quote("two words"), "\"two words\"");
        assert_eq!(quote("-x"), "\"-x\"");
        assert_eq!(quote("a\"b"), "\"a\\\"b\"");
        assert_eq!(term("dst", "shop/cart", false), "dst:shop/cart");
        assert_eq!(term("path", "/a b", true), "-path:\"/a b\"");
        // What is built can be read back.
        let q = term("path", "/a \"b\"", false);
        assert!(check(&q, &http("GET", "/a \"b\"", 200, 1)));
    }

    fn no_dynamic(_: Field) -> Vec<String> {
        Vec::new()
    }

    #[test]
    fn fields_are_suggested_while_typing() {
        let s = suggest("sta", 3, &no_dynamic);
        assert_eq!((s.start, s.end), (0, 3));
        assert_eq!(s.items[0].insert, "status:");
        // In the middle of a query, replacing only the word under the caret.
        let s = suggest("method:GET me", 13, &no_dynamic);
        assert_eq!((s.start, s.end), (11, 13));
        assert_eq!(s.items[0].insert, "method:");
        assert_eq!(suggest("", 0, &no_dynamic).items[0].insert, "status:");
        let next = suggest("method:GET ", 11, &no_dynamic);
        assert_eq!((next.start, next.end), (11, 11));
        assert_eq!(next.items[0].insert, "status:");
        // Aliases lead to the field.
        assert!(suggest("dest", 4, &no_dynamic).items.iter().any(|i| i.insert == "dst:"));
        // A minus keeps itself.
        assert_eq!(suggest("-sta", 4, &no_dynamic).items[0].insert, "-status:");
        // Keywords, for capitals only.
        assert!(suggest("O", 1, &no_dynamic).items.iter().any(|i| i.insert == "OR"));
        assert!(!suggest("o", 1, &no_dynamic).items.iter().any(|i| i.insert == "OR"));
    }

    #[test]
    fn values_are_suggested_after_a_field() {
        let s = suggest("method:P", 8, &no_dynamic);
        let all: Vec<_> = s.items.iter().map(|i| i.insert.as_str()).collect();
        assert_eq!(all, ["method:POST", "method:PUT", "method:PATCH"]);
        let dynamic = |f: Field| {
            if f == Field::Dst {
                vec!["payments-5b6c".to_string(), "cart".to_string()]
            } else {
                Vec::new()
            }
        };
        let s = suggest("dst:pay", 7, &dynamic);
        assert_eq!(s.items.len(), 1);
        assert_eq!(s.items[0].insert, "dst:payments-5b6c");
        // Nothing to add once the value is complete, or inside a quote.
        assert!(suggest("method:POST", 11, &no_dynamic).items.is_empty());
        assert!(suggest("path:\"/a ", 9, &no_dynamic).items.is_empty());
        assert!(suggest("nonsense:x", 10, &no_dynamic).items.is_empty());
    }
}
