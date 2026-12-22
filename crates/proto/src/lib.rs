//! What the traffic agent and the Kaleido app say to each other.
//!
//! The app opens a port-forward to an agent pod, sends one [`Command`] as a line of JSON, and then
//! reads one JSON [`Event`] per line until it hangs up. The agent only captures while a client is
//! connected.

use serde::{Deserialize, Serialize};

/// Version of the agent this build of the app installs. It is also the image tag, so bump it only
/// together with a new agent image.
pub const AGENT_VERSION: &str = "0.0.1-beta.3";
/// Image repository the app installs from unless the user points it elsewhere.
pub const IMAGE_REPO: &str = "ghcr.io/pattaradol9/kaleido-agent";
/// Namespace that holds everything the app installs. Deleting it uninstalls the lot.
pub const NAMESPACE: &str = "kaleido-observe";
pub const DAEMONSET: &str = "kaleido-agent";
/// Label on every pod of the agent, used to find them.
pub const APP_LABEL: (&str, &str) = ("app.kubernetes.io/name", "kaleido-agent");
/// Port the agent listens on, on the node's loopback only.
pub const AGENT_PORT: u16 = 7788;
/// Read-only browser listener. Never forward the command socket to a browser.
pub const WEB_PORT: u16 = 7789;

/// A reserved record length that can never be a captured packet. The first eight
/// bytes carry the number of missed records instead of the timestamp.
pub fn loss_marker(missed: u64) -> [u8; 16] {
    let mut bytes = [0; 16];
    bytes[..8].copy_from_slice(&missed.to_le_bytes());
    bytes[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
    bytes
}

pub fn missed_records(header: &[u8; 16]) -> Option<u64> {
    (header[8..12] == u32::MAX.to_le_bytes() && header[12..] == [0; 4])
        .then(|| u64::from_le_bytes(header[..8].try_into().unwrap()))
}

pub fn default_image() -> String {
    format!("{IMAGE_REPO}:{AGENT_VERSION}")
}

/// The first line a client sends.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Command {
    /// Only report traffic where the client or the server is one of these addresses. Empty means all.
    #[serde(default)]
    pub ips: Vec<String>,
    /// Per-connection browser credential. Absent on probes, recordings and older clients.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_token: Option<String>,
    /// Only check that the agent is serving: it answers with a hello and does not start capturing.
    /// This is what the pod's health probe sends.
    #[serde(default)]
    pub probe: bool,
    /// Stream the raw packets instead of events: the agent answers with a classic pcap file (link
    /// type RAW, so each record starts at the IP header) that runs until the client hangs up.
    #[serde(default)]
    pub pcap: bool,
    /// Opt in to wire-only loss markers. Older agents ignore this field.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub report_loss: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Endpoint {
    pub ip: String,
    pub port: u16,
}

/// A captured message body, cut off at the agent's size limit.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Body {
    /// Size on the wire, including what was cut off.
    pub size: u64,
    /// The captured start of the body, as lossy UTF-8. Empty for encoded (e.g. gzip) bodies.
    pub text: String,
    pub truncated: bool,
}

pub type Headers = Vec<(String, String)>;

/// Where a service mesh's sidecar sits in an exchange read inside a pod.
///
/// With Istio, an application talks to its own sidecar over the pod's loopback, in plaintext, and the
/// sidecar talks to the other pod's sidecar over mTLS. Reading the loopback sees the first kind of
/// hop, from the application's side. Neither end of it is the real peer, so what names the peer
/// is carried here.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Mesh {
    /// `out` for the application calling out through its sidecar, `in` for the sidecar passing a
    /// call to the application.
    pub leg: String,
    /// The other end, as far as the message says: the `Host` of an outgoing request, or the
    /// `namespace/service-account` the sidecar verified for an incoming one.
    pub peer: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HttpExchange {
    /// Stable across nodes and capture points, so the same exchange seen twice can be told apart.
    pub id: u64,
    pub node: String,
    /// When the request started, in milliseconds since the Unix epoch.
    pub time_ms: u64,
    /// From the end of the request to the start of the response; zero without a response.
    pub latency_us: u64,
    pub client: Endpoint,
    pub server: Endpoint,
    pub method: String,
    pub path: String,
    pub version: String,
    pub request_headers: Headers,
    pub request_body: Body,
    /// Zero when no response was seen.
    pub status: u16,
    pub reason: String,
    pub response_headers: Headers,
    pub response_body: Body,
    /// The `grpc-status` code of a gRPC call, from its response headers or trailers.
    #[serde(default)]
    pub grpc_status: Option<u32>,
    /// Read as plaintext inside the process that made the TLS connection.
    #[serde(default)]
    pub tls: bool,
    /// Read on a pod's loopback, between an application and its mesh sidecar.
    #[serde(default)]
    pub mesh: Option<Mesh>,
}

/// The name of a gRPC status code, as in the gRPC spec.
pub fn grpc_status_name(code: u32) -> &'static str {
    match code {
        0 => "OK",
        1 => "CANCELLED",
        2 => "UNKNOWN",
        3 => "INVALID_ARGUMENT",
        4 => "DEADLINE_EXCEEDED",
        5 => "NOT_FOUND",
        6 => "ALREADY_EXISTS",
        7 => "PERMISSION_DENIED",
        8 => "RESOURCE_EXHAUSTED",
        9 => "FAILED_PRECONDITION",
        10 => "ABORTED",
        11 => "OUT_OF_RANGE",
        12 => "UNIMPLEMENTED",
        13 => "INTERNAL",
        14 => "UNAVAILABLE",
        15 => "DATA_LOSS",
        16 => "UNAUTHENTICATED",
        _ => "UNKNOWN",
    }
}

impl HttpExchange {
    pub fn header<'a>(headers: &'a Headers, name: &str) -> Option<&'a str> {
        headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn host(&self) -> Option<&str> {
        Self::header(&self.request_headers, "host")
    }

    pub fn is_grpc(&self) -> bool {
        Self::header(&self.request_headers, "content-type").is_some_and(|v| v.starts_with("application/grpc"))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DnsExchange {
    pub id: u64,
    pub node: String,
    pub time_ms: u64,
    pub latency_us: u64,
    pub client: Endpoint,
    pub server: Endpoint,
    pub name: String,
    pub qtype: String,
    /// `NOERROR`, `NXDOMAIN` and so on; `None` when no answer came.
    pub rcode: Option<String>,
    pub answers: Vec<String>,
}

/// One command sent to a database and what came back.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct QueryExchange {
    pub id: u64,
    pub node: String,
    pub time_ms: u64,
    /// From the end of the command to the start of the reply; zero when there was no reply.
    pub latency_us: u64,
    pub client: Endpoint,
    pub server: Endpoint,
    /// `postgres`, `mysql` or `redis`.
    pub protocol: String,
    /// The verb: `SELECT`, `INSERT`, `GET`...
    pub operation: String,
    /// The statement or command line. With redaction on, literals and values are replaced by `?`.
    pub statement: String,
    pub ok: bool,
    /// What the server said: a command tag such as `SELECT 5`, `OK`, or the error message.
    pub result: String,
    pub user: Option<String>,
    pub database: Option<String>,
    /// Read as plaintext inside the process that made the TLS connection.
    #[serde(default)]
    pub tls: bool,
    /// Read on a pod's loopback, between an application and its mesh sidecar.
    #[serde(default)]
    pub mesh: Option<Mesh>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    /// Sent first, once the agent accepted the command.
    Hello {
        node: String,
        version: String,
        /// Interfaces the agent listens on.
        interfaces: Vec<String>,
    },
    /// The agent registered this capture on its loopback web listener.
    WebReady,
    Http(Box<HttpExchange>),
    Dns(Box<DnsExchange>),
    Query(Box<QueryExchange>),
    /// The client was too slow and this many events were dropped.
    Lagged {
        missed: u64,
    },
    /// Something went wrong on the agent, such as no permission to capture.
    Error {
        message: String,
    },
    /// Something worth showing that doesn't stop the capture, like what TLS decryption covers.
    Notice {
        message: String,
    },
}

impl Event {
    pub fn to_line(&self) -> String {
        let mut line = serde_json::to_string(self).unwrap_or_default();
        line.push('\n');
        line
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_round_trip_as_tagged_json() {
        let event = Event::Hello {
            node: "n1".into(),
            version: AGENT_VERSION.into(),
            interfaces: vec!["veth1".into()],
        };
        let line = event.to_line();
        assert!(line.contains(r#""type":"hello""#));
        assert!(line.ends_with('\n'));
        assert_eq!(serde_json::from_str::<Event>(line.trim()).unwrap(), event);
    }

    #[test]
    fn command_defaults_to_all_traffic() {
        let cmd: Command = serde_json::from_str("{}").unwrap();
        assert!(cmd.ips.is_empty());
        assert!(!cmd.report_loss);
    }

    #[test]
    fn loss_markers_are_distinct_from_packets() {
        assert_eq!(missed_records(&loss_marker(1 << 35)), Some(1 << 35));
        assert_eq!(missed_records(&[0; 16]), None);
    }

    #[test]
    fn default_image_pins_the_agent_version() {
        assert_eq!(
            default_image(),
            format!("ghcr.io/pattaradol9/kaleido-agent:{AGENT_VERSION}")
        );
    }
}
