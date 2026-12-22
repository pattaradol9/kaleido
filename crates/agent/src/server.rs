//! Serves captured events to clients, capturing only while at least one is connected.

use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use kaleido_observe_proto::{AGENT_PORT, AGENT_VERSION, Command, Event};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{broadcast, watch};

use crate::capture::Packets;
use crate::engine::Engine;

/// Events a slow client can fall behind by before the oldest are dropped.
const BACKLOG: usize = 4096;
/// Packets a pcap client can fall behind by. Each is held up to [`SNAPLEN`] bytes.
const RAW_BACKLOG: usize = 2048;
/// Longest part of a packet kept in a pcap.
const SNAPLEN: usize = 16 * 1024;

/// A packet as read from the wire, for pcap clients.
pub struct Raw {
    pub ts_us: u64,
    /// Starts at the IP header, cut at [`SNAPLEN`].
    pub data: Vec<u8>,
    /// Length before it was cut.
    pub full_len: usize,
}

pub struct Config {
    pub node: String,
    pub redact: bool,
    /// Also read the plaintext of OpenSSL connections.
    pub tls: bool,
    /// Also read inside pods that have a mesh sidecar.
    pub mesh: bool,
}

struct Subscription {
    events: broadcast::Receiver<Arc<Event>>,
    interfaces: Vec<String>,
    ended: watch::Receiver<()>,
}

struct Running {
    ended: watch::Receiver<()>,
    stop: Arc<AtomicBool>,
    thread: std::thread::JoinHandle<()>,
}

pub struct Hub {
    web: crate::web::Sessions,
    config: Config,
    events: broadcast::Sender<Arc<Event>>,
    raw: broadcast::Sender<Arc<Raw>>,
    /// How many clients want raw packets; the capture only copies them while this is above zero.
    raw_clients: Arc<AtomicUsize>,
    state: Mutex<(usize, Option<Running>)>,
}

impl Hub {
    pub fn new(config: Config) -> Arc<Self> {
        Arc::new(Self {
            web: Default::default(),
            config,
            events: broadcast::channel(BACKLOG).0,
            raw: broadcast::channel(RAW_BACKLOG).0,
            raw_clients: Arc::new(AtomicUsize::new(0)),
            state: Mutex::new((0, None)),
        })
    }

    /// Registers a client and starts capturing if it is the first. Returns the interfaces in use.
    fn join(&self) -> Result<Subscription> {
        let mut state = self.state.lock().unwrap();
        let rx = self.events.subscribe();
        if let Some(running) = &state.1
            && running.ended.has_changed().is_ok()
        {
            let ended = running.ended.clone();
            state.0 += 1;
            return Ok(Subscription {
                events: rx,
                interfaces: Vec::new(),
                ended,
            });
        }
        // A terminated worker may still have clients unwinding. Keep their reference count.
        let (lifetime, ended) = watch::channel(());
        {
            let packets = Packets::open()?;
            let interfaces = packets.interfaces.clone();
            let stop = Arc::new(AtomicBool::new(false));
            let thread = {
                let stop = stop.clone();
                let tx = self.events.clone();
                let raw = (self.raw.clone(), self.raw_clients.clone());
                let engine = Engine::new(self.config.node.clone(), self.config.redact);
                let (tls, mesh) = (self.config.tls, self.config.mesh);
                let node = self.config.node.clone();
                let redact = self.config.redact;
                std::thread::spawn(move || {
                    let _lifetime = lifetime;
                    run(packets, engine, tx, raw, (tls, mesh.then_some((node, redact))), stop)
                })
            };
            state.1 = Some(Running {
                stop,
                thread,
                ended: ended.clone(),
            });
            tracing::info!(?interfaces, "capture started");
            state.0 += 1;
            Ok(Subscription {
                events: rx,
                interfaces,
                ended,
            })
        }
    }

    /// Unregisters a client and stops capturing when none are left.
    fn leave(&self) {
        let mut state = self.state.lock().unwrap();
        state.0 = state.0.saturating_sub(1);
        if state.0 == 0
            && let Some(running) = state.1.take()
        {
            running.stop.store(true, Ordering::Relaxed);
            let _ = running.thread.join();
            tracing::info!("capture stopped");
        }
    }
}

fn now_us() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0)
}

/// The capture thread: read, decode, publish, and sweep once a second.
fn run(
    mut packets: Packets,
    mut engine: Engine,
    tx: broadcast::Sender<Arc<Event>>,
    (raw_tx, raw_clients): (broadcast::Sender<Arc<Raw>>, Arc<AtomicUsize>),
    (want_tls, want_mesh): (bool, Option<(String, bool)>),
    stop: Arc<AtomicBool>,
) {
    let mut buf = vec![0u8; 65536];
    let mut last_sweep = Instant::now();
    let publish = |events: Vec<Event>| {
        for event in events {
            // No receivers just means everyone left.
            let _ = tx.send(Arc::new(event));
        }
    };
    let (node, redact) = engine.settings();
    let notice = |message: String| {
        let _ = tx.send(Arc::new(Event::Notice { message }));
    };
    let tls = if want_tls {
        match crate::tls::Tls::start() {
            Ok(tls) => Some(tls),
            Err(err) => {
                tracing::warn!("TLS decryption is off: {err:#}");
                notice(format!("TLS decryption is off: {err:#}"));
                None
            }
        }
    } else {
        None
    };
    let mesh = want_mesh.and_then(
        |(node, redact)| match crate::netns::MeshCapture::start(node, redact, tx.clone()) {
            Ok(mesh) => Some(mesh),
            Err(err) => {
                tracing::warn!("reading inside pods is off: {err:#}");
                notice(format!("Reading inside pods is off: {err:#}"));
                None
            }
        },
    );
    let mut tls_status = String::new();
    let mut mesh_status = String::new();
    while !stop.load(Ordering::Relaxed) {
        if let Some(tls) = &tls {
            for chunk in tls.drain(1024) {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| engine.plaintext(&chunk)));
                match result {
                    Ok(events) => publish(events),
                    Err(_) => {
                        tracing::error!("plaintext made the parser panic; resetting it");
                        engine = Engine::new(node.clone(), redact);
                    }
                }
            }
        }
        match packets.next(&mut buf, &stop) {
            Ok(Some(n)) => {
                let ts_us = now_us();
                if raw_clients.load(Ordering::Relaxed) > 0 {
                    let kept = n.min(SNAPLEN);
                    let _ = raw_tx.send(Arc::new(Raw {
                        ts_us,
                        data: buf[..kept].to_vec(),
                        full_len: n,
                    }));
                }
                // A packet we can't make sense of must not take the agent down: drop what was
                // tracked and carry on.
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| engine.packet(&buf[..n], ts_us)));
                match result {
                    Ok(events) => publish(events),
                    Err(_) => {
                        tracing::error!("a packet made the parser panic; resetting it");
                        engine = Engine::new(node.clone(), redact);
                    }
                }
            }
            Ok(None) => {}
            Err(err) => {
                let _ = tx.send(Arc::new(Event::Error {
                    message: format!("capture failed: {err}"),
                }));
                break;
            }
        }
        if last_sweep.elapsed().as_secs() >= 1 {
            last_sweep = Instant::now();
            if let Some(mesh) = &mesh {
                let status = mesh.status();
                if status != mesh_status {
                    notice(format!("Sidecars: {status}"));
                    mesh_status = status;
                }
            }
            if let Some(tls) = &tls {
                let status = tls.status();
                if status != tls_status {
                    notice(format!("TLS decryption: {status}"));
                    tls_status = status;
                }
            }
            publish(engine.sweep(now_us()));
        }
    }
}

pub async fn serve(hub: Arc<Hub>, bind: &str) -> Result<()> {
    let listener = TcpListener::bind(bind).await?;
    if let Err(err) = hub.web.listen(hub.events.clone()).await {
        tracing::warn!("Traffic web unavailable: {err}");
    }
    tracing::info!(%bind, "listening");
    loop {
        let (socket, peer) = listener.accept().await?;
        let hub = hub.clone();
        tokio::spawn(async move {
            if let Err(err) = client(hub, socket).await {
                tracing::debug!(%peer, "client ended: {err}");
            }
        });
    }
}

async fn client(hub: Arc<Hub>, socket: TcpStream) -> Result<()> {
    let (read, mut write) = socket.into_split();
    use tokio::io::AsyncReadExt as _;
    let mut reader = BufReader::new(read);
    let mut line = String::new();
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        (&mut reader).take(256 * 1024).read_line(&mut line),
    )
    .await??;
    anyhow::ensure!(line.ends_with('\n'), "missing or oversized command");
    let command: Command = serde_json::from_str(&line)?;
    let ips: Vec<String> = command.ips;

    if command.probe {
        let hello = Event::Hello {
            node: hub.config.node.clone(),
            version: AGENT_VERSION.into(),
            interfaces: Vec::new(),
        };
        write.write_all(hello.to_line().as_bytes()).await?;
        return Ok(());
    }

    if command.pcap {
        let Ok(wanted) = parse_filter(&ips) else {
            let error = Event::Error {
                message: "Invalid IP address in capture filter".into(),
            };
            write.write_all(error.to_line().as_bytes()).await?;
            return Ok(());
        };
        return pcap_client(hub, write, reader, &wanted, command.report_loss).await;
    }

    let joined = {
        let hub = hub.clone();
        tokio::task::spawn_blocking(move || hub.join()).await?
    };
    let mut subscription = match joined {
        Ok(joined) => joined,
        Err(err) => {
            let event = Event::Error {
                message: err.to_string(),
            };
            write.write_all(event.to_line().as_bytes()).await?;
            return Ok(());
        }
    };
    let registration = command.web_token.and_then(|token| hub.web.register(token, ips.clone()));
    let result = stream(
        &hub,
        &mut subscription,
        &mut write,
        &mut reader,
        &ips,
        registration.is_some(),
    )
    .await;
    drop(registration);
    let hub2 = hub.clone();
    let _ = tokio::task::spawn_blocking(move || hub2.leave()).await;
    result
}

/// The pcap file header: classic pcap, link type RAW (101), so each record is an IP packet.
pub fn pcap_header() -> Vec<u8> {
    let mut h = Vec::with_capacity(24);
    h.extend_from_slice(&0xa1b2_c3d4u32.to_le_bytes());
    h.extend_from_slice(&2u16.to_le_bytes());
    h.extend_from_slice(&4u16.to_le_bytes());
    h.extend_from_slice(&0i32.to_le_bytes());
    h.extend_from_slice(&0u32.to_le_bytes());
    h.extend_from_slice(&(SNAPLEN as u32).to_le_bytes());
    h.extend_from_slice(&101u32.to_le_bytes());
    h
}

#[cfg(test)]
pub fn pcap_record(raw: &Raw) -> Vec<u8> {
    let mut r = Vec::with_capacity(16 + raw.data.len());
    r.extend_from_slice(&((raw.ts_us / 1_000_000) as u32).to_le_bytes());
    r.extend_from_slice(&((raw.ts_us % 1_000_000) as u32).to_le_bytes());
    r.extend_from_slice(&(raw.data.len() as u32).to_le_bytes());
    r.extend_from_slice(&(raw.full_len as u32).to_le_bytes());
    r.extend_from_slice(&raw.data);
    r
}

fn parse_filter(ips: &[String]) -> Result<Vec<IpAddr>, std::net::AddrParseError> {
    ips.iter().map(|ip| ip.parse()).collect()
}

// Only the network header is needed. Snaplen can truncate the payload, and
// raw captures also include fragments and protocols other than TCP and UDP.
fn endpoints(data: &[u8]) -> Option<(IpAddr, IpAddr)> {
    match data.first()? >> 4 {
        4 => Some((
            IpAddr::from(<[u8; 4]>::try_from(data.get(12..16)?).ok()?),
            IpAddr::from(<[u8; 4]>::try_from(data.get(16..20)?).ok()?),
        )),
        6 => Some((
            IpAddr::from(<[u8; 16]>::try_from(data.get(8..24)?).ok()?),
            IpAddr::from(<[u8; 16]>::try_from(data.get(24..40)?).ok()?),
        )),
        _ => None,
    }
}

/// Whether a packet touches one of `ips` (or `ips` is empty).
pub fn raw_wanted(raw: &Raw, ips: &[IpAddr]) -> bool {
    ips.is_empty() || endpoints(&raw.data).is_some_and(|(src, dst)| ips.contains(&src) || ips.contains(&dst))
}

/// Streams a pcap file until the client hangs up. A refusal is a line of JSON instead of the header,
/// which the client tells apart by its first byte.
async fn pcap_client(
    hub: Arc<Hub>,
    mut write: tokio::net::tcp::OwnedWriteHalf,
    mut reader: BufReader<tokio::net::tcp::OwnedReadHalf>,
    wanted: &[IpAddr],
    report_loss: bool,
) -> Result<()> {
    let joined = {
        let hub = hub.clone();
        tokio::task::spawn_blocking(move || hub.join()).await?
    };
    let mut ended = match joined {
        Ok(subscription) => subscription.ended,
        Err(err) => {
            let event = Event::Error {
                message: err.to_string(),
            };
            write.write_all(event.to_line().as_bytes()).await?;
            return Ok(());
        }
    };
    let mut rx = hub.raw.subscribe();
    hub.raw_clients.fetch_add(1, Ordering::Relaxed);
    let result = async {
        write.write_all(&pcap_header()).await?;
        loop {
            tokio::select! {
                _ = ended.changed() => return anyhow::Ok(()),
                _ = reader.fill_buf() => return Ok(()),
                raw = rx.recv() => match raw {
                    Ok(raw) => {
                        if raw_wanted(&raw, wanted) {
                            let mut header = [0u8; 16];
                            header[0..4].copy_from_slice(&((raw.ts_us / 1_000_000) as u32).to_le_bytes());
                            header[4..8].copy_from_slice(&((raw.ts_us % 1_000_000) as u32).to_le_bytes());
                            header[8..12].copy_from_slice(&(raw.data.len() as u32).to_le_bytes());
                            header[12..16].copy_from_slice(&(raw.full_len as u32).to_le_bytes());
                            write.write_all(&header).await?;
                            write.write_all(&raw.data).await?;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(missed)) => {
                        if report_loss {
                            write.write_all(&kaleido_observe_proto::loss_marker(missed)).await?;
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => return Ok(()),
                }
            }
        }
    }
    .await;
    hub.raw_clients.fetch_sub(1, Ordering::Relaxed);
    let hub2 = hub.clone();
    let _ = tokio::task::spawn_blocking(move || hub2.leave()).await;
    result
}

async fn stream(
    hub: &Hub,
    subscription: &mut Subscription,
    write: &mut tokio::net::tcp::OwnedWriteHalf,
    reader: &mut BufReader<tokio::net::tcp::OwnedReadHalf>,
    ips: &[String],
    web_ready: bool,
) -> Result<()> {
    let hello = Event::Hello {
        node: hub.config.node.clone(),
        version: AGENT_VERSION.into(),
        interfaces: std::mem::take(&mut subscription.interfaces),
    };
    write.write_all(hello.to_line().as_bytes()).await?;
    if web_ready {
        write.write_all(Event::WebReady.to_line().as_bytes()).await?;
    }
    loop {
        tokio::select! {
            // The client hanging up (or sending anything) is the signal to stop.
            _ = reader.fill_buf() => return Ok(()),
            _ = subscription.ended.changed() => return Ok(()),
            event = subscription.events.recv() => {
                match event {
                    Ok(event) => {
                        if wanted(&event, ips) {
                            write.write_all(event.to_line().as_bytes()).await?;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(missed)) => {
                        let event = Event::Lagged { missed };
                        write.write_all(event.to_line().as_bytes()).await?;
                    }
                    Err(broadcast::error::RecvError::Closed) => return Ok(()),
                }
            }
        }
    }
}

/// Whether a client that asked for `ips` should get `event`.
pub fn wanted(event: &Event, ips: &[String]) -> bool {
    if ips.is_empty() {
        return true;
    }
    let (a, b) = match event {
        Event::Http(h) => (&h.client.ip, &h.server.ip),
        Event::Dns(d) => (&d.client.ip, &d.server.ip),
        Event::Query(q) => (&q.client.ip, &q.server.ip),
        _ => return true,
    };
    ips.iter().any(|ip| ip == a || ip == b)
}

pub fn default_bind() -> String {
    format!("127.0.0.1:{AGENT_PORT}")
}

#[cfg(test)]
mod tests {
    use kaleido_observe_proto::{DnsExchange, Endpoint};

    use super::*;

    fn dns(client: &str, server: &str) -> Event {
        Event::Dns(Box::new(DnsExchange {
            id: 1,
            node: "n".into(),
            time_ms: 0,
            latency_us: 0,
            client: Endpoint {
                ip: client.into(),
                port: 1,
            },
            server: Endpoint {
                ip: server.into(),
                port: 53,
            },
            name: "x".into(),
            qtype: "A".into(),
            rcode: None,
            answers: vec![],
        }))
    }

    fn ipv4_packet(src: [u8; 4], dst: [u8; 4]) -> Vec<u8> {
        let mut p = vec![0x45, 0, 0, 28, 0, 0, 0x40, 0, 64, 17, 0, 0];
        p.extend_from_slice(&src);
        p.extend_from_slice(&dst);
        p.extend_from_slice(&[0, 1, 0, 2, 0, 8, 0, 0]);
        p
    }

    #[test]
    fn the_pcap_header_is_a_classic_raw_ip_capture() {
        let h = pcap_header();
        assert_eq!(h.len(), 24);
        assert_eq!(&h[..4], &[0xd4, 0xc3, 0xb2, 0xa1]);
        assert_eq!(u32::from_le_bytes(h[20..24].try_into().unwrap()), 101);
    }

    #[test]
    fn a_pcap_record_carries_the_time_and_both_lengths() {
        let raw = Raw {
            ts_us: 1_700_000_000_123_456,
            data: vec![1, 2, 3],
            full_len: 9,
        };
        let r = pcap_record(&raw);
        assert_eq!(u32::from_le_bytes(r[0..4].try_into().unwrap()), 1_700_000_000);
        assert_eq!(u32::from_le_bytes(r[4..8].try_into().unwrap()), 123_456);
        assert_eq!(u32::from_le_bytes(r[8..12].try_into().unwrap()), 3);
        assert_eq!(u32::from_le_bytes(r[12..16].try_into().unwrap()), 9);
        assert_eq!(&r[16..], &[1, 2, 3]);
    }

    #[test]
    fn pcap_clients_can_ask_for_packets_of_some_addresses() {
        let raw = Raw {
            ts_us: 0,
            data: ipv4_packet([10, 0, 0, 1], [10, 0, 0, 2]),
            full_len: 28,
        };
        assert!(raw_wanted(&raw, &[]));
        assert!(raw_wanted(&raw, &["10.0.0.2".parse().unwrap()]));
        assert!(!raw_wanted(&raw, &["10.0.0.9".parse().unwrap()]));
    }

    #[tokio::test]
    async fn worker_exit_closes_a_quiet_recording() {
        use tokio::io::AsyncReadExt as _;
        let hub = Hub::new(Config {
            node: "test".into(),
            redact: true,
            tls: false,
            mesh: false,
        });
        let (lifetime, ended) = watch::channel(());
        hub.state.lock().unwrap().1 = Some(Running {
            stop: Arc::new(AtomicBool::new(false)),
            ended,
            thread: std::thread::spawn(|| {}),
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut socket = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
        let (peer, _) = listener.accept().await.unwrap();
        let task = tokio::spawn(client(hub.clone(), peer));
        socket.write_all(b"{\"pcap\":true}\n").await.unwrap();
        let mut header = [0; 24];
        socket.read_exact(&mut header).await.unwrap();
        assert_eq!(header.as_slice(), pcap_header());
        drop(lifetime);
        tokio::time::timeout(std::time::Duration::from_secs(3), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(hub.raw_clients.load(Ordering::Relaxed), 0);
        assert!(hub.state.lock().unwrap().1.is_none());
    }

    #[test]
    fn invalid_addresses_never_broaden_a_capture() {
        assert!(parse_filter(&["bad".into()]).is_err());
        assert!(parse_filter(&["::1".into(), "bad".into()]).is_err());
        assert!(parse_filter(&[]).unwrap().is_empty());
    }

    #[test]
    fn scoped_capture_keeps_truncated_packets() {
        let mut data = ipv4_packet([10, 0, 0, 1], [10, 0, 0, 2]);
        data[2..4].copy_from_slice(&32000u16.to_be_bytes());
        data.resize(SNAPLEN, 0);
        let mut raw = Raw {
            ts_us: 0,
            data,
            full_len: 32000,
        };
        assert!(raw_wanted(&raw, &["10.0.0.1".parse().unwrap()]));
        raw.data[0] = 0x60;
        raw.data[4..6].copy_from_slice(&31960u16.to_be_bytes());
        raw.data[24..40].copy_from_slice(&std::net::Ipv6Addr::LOCALHOST.octets());
        assert!(raw_wanted(&raw, &["::1".parse().unwrap()]));
        assert!(!raw_wanted(&raw, &["::2".parse().unwrap()]));
    }

    #[test]
    fn an_empty_filter_passes_everything() {
        assert!(wanted(&dns("1.1.1.1", "2.2.2.2"), &[]));
    }

    #[test]
    fn the_filter_matches_either_end() {
        let ips = vec!["2.2.2.2".to_string()];
        assert!(wanted(&dns("1.1.1.1", "2.2.2.2"), &ips));
        assert!(wanted(&dns("2.2.2.2", "1.1.1.1"), &ips));
        assert!(!wanted(&dns("1.1.1.1", "3.3.3.3"), &ips));
    }

    #[test]
    fn control_events_always_pass() {
        assert!(wanted(&Event::Lagged { missed: 3 }, &["9.9.9.9".into()]));
    }
}
