//! Reads the plaintext inside pods that run a service mesh sidecar.
//!
//! With Istio a pod's application talks to its own Envoy over the pod's loopback, in plaintext, and
//! Envoy talks to the other pod's Envoy over mTLS. The node's interfaces only ever carry the
//! encrypted part, so the agent steps into each such pod's network namespace and reads the loopback
//! there. Needs the host's PID namespace and the SYS_ADMIN and SYS_PTRACE capabilities.

#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::net::IpAddr;

use std::collections::HashMap;
use std::net::Ipv4Addr;

use kaleido_observe_proto::{Endpoint, Event, HttpExchange, Mesh};

/// Where Istio's sidecar takes the application's outgoing calls.
const OUTBOUND_PORT: u16 = 15001;
/// The sidecar's own ports: admin, health, metrics, DNS, tunnels. Nothing here is a call between
/// services.
const SIDECAR_PORTS: [u16; 9] = [15000, 15004, 15006, 15008, 15020, 15021, 15053, 15090, 15014];
/// The address the sidecar calls the application from.
const INBOUND_SOURCE: &str = "127.0.0.6";

/// The `Host` a request was for, without its port: `api.shop.svc.cluster.local:8080` is
/// `api.shop.svc.cluster.local`.
pub fn host_name(host: &str) -> String {
    let host = host.trim();
    if let Some(rest) = host.strip_prefix('[') {
        // An IPv6 literal.
        return rest.split(']').next().unwrap_or(rest).to_string();
    }
    match host.rsplit_once(':') {
        Some((name, port)) if port.chars().all(|c| c.is_ascii_digit()) => name.to_string(),
        _ => host.to_string(),
    }
}

/// `namespace/service-account` from the `x-forwarded-client-cert` header the sidecar adds to a call
/// it verified. The last element is the immediate peer's.
pub fn client_identity(xfcc: &str) -> Option<String> {
    let element = xfcc.rsplit(',').next()?;
    let uri = element.split(';').find_map(|part| {
        let (key, value) = part.split_once('=')?;
        key.trim()
            .eq_ignore_ascii_case("uri")
            .then(|| value.trim().trim_matches('"').to_string())
    })?;
    // spiffe://cluster.local/ns/<namespace>/sa/<service account>
    let path = uri.strip_prefix("spiffe://")?.split_once('/')?.1;
    let mut parts = path.split('/');
    let (mut ns, mut sa) = (None, None);
    while let Some(key) = parts.next() {
        match key {
            "ns" => ns = parts.next(),
            "sa" => sa = parts.next(),
            _ => {}
        }
    }
    Some(format!("{}/{}", ns?, sa?))
}

fn is_loopback(ip: &str) -> bool {
    ip.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// Pairs an application's outgoing connections with their replies.
///
/// Istio redirects the application's connection to its sidecar (`127.0.0.1:15001`), and the kernel
/// rewrites the destination on the way. On the way back it rewrites the reply's source to what the
/// application dialled, so on the loopback the request and its reply look like two different
/// connections. This notices the reply, puts the sidecar's address back so the two pair up, and
/// remembers what the application really dialled: the service the call was for.
#[derive(Default)]
pub struct Redirects {
    /// The application's end -> what it dialled, once a reply has shown it.
    dialled: HashMap<(Ipv4Addr, u16), Option<(Ipv4Addr, u16)>>,
}

const MAX_REDIRECTS: usize = 8192;

impl Redirects {
    /// Looks at an IPv4 TCP packet and, if it is the reply to a redirected connection, rewrites its
    /// source to the sidecar's so it belongs to the same connection as its request.
    pub fn fix(&mut self, packet: &mut [u8]) {
        if packet.len() < 24 || packet[0] >> 4 != 4 || packet[9] != 6 {
            return;
        }
        let ihl = usize::from(packet[0] & 0x0f) * 4;
        if ihl < 20 || packet.len() < ihl + 4 {
            return;
        }
        let ip = |at: usize| Ipv4Addr::new(packet[at], packet[at + 1], packet[at + 2], packet[at + 3]);
        let (src, dst) = (ip(12), ip(16));
        let sport = u16::from_be_bytes([packet[ihl], packet[ihl + 1]]);
        let dport = u16::from_be_bytes([packet[ihl + 2], packet[ihl + 3]]);
        if dst.is_loopback() && dport == OUTBOUND_PORT && !src.is_loopback() {
            if self.dialled.len() >= MAX_REDIRECTS {
                self.dialled.clear();
            }
            // A SYN opens a new connection from this port. What an earlier one from the same port
            // dialled says nothing about it: kept, the new replies would not be paired, and the
            // call would be reported against the old destination.
            let opens = packet.get(ihl + 13).is_some_and(|flags| flags & 0x12 == 0x02);
            if opens {
                self.dialled.insert((src, sport), None);
            } else {
                self.dialled.entry((src, sport)).or_insert(None);
            }
            return;
        }
        if src.is_loopback() {
            return;
        }
        if let Some(dialled) = self.dialled.get_mut(&(dst, dport)) {
            // The first reply says what was dialled; later ones from elsewhere aren't ours.
            if *dialled != Some((src, sport)) && dialled.is_some() {
                return;
            }
            *dialled = Some((src, sport));
            packet[12..16].copy_from_slice(&Ipv4Addr::LOCALHOST.octets());
            packet[ihl..ihl + 2].copy_from_slice(&OUTBOUND_PORT.to_be_bytes());
        }
    }

    /// What the application at `client` dialled, if a reply has shown it.
    pub fn dialled(&self, client: &Endpoint) -> Option<Endpoint> {
        let ip: Ipv4Addr = client.ip.parse().ok()?;
        let (ip, port) = (*self.dialled.get(&(ip, client.port))?)?;
        Some(Endpoint {
            ip: ip.to_string(),
            port,
        })
    }
}

/// Marks an exchange read on a pod's loopback as one hop of a mesh call, and says who is on the
/// other end. Returns false for anything that isn't such a hop (the sidecar's own chatter, an
/// application talking to itself, DNS), which isn't worth reporting.
pub fn annotate(event: &mut Event, pod_ip: IpAddr, redirects: &Redirects) -> bool {
    let pod_ip = pod_ip.to_string();
    let (client, server) = match event {
        Event::Http(h) => (h.client.clone(), h.server.clone()),
        Event::Query(q) => (q.client.clone(), q.server.clone()),
        _ => return false,
    };
    let out = server.port == OUTBOUND_PORT && is_loopback(&server.ip);
    let inbound = !out
        && !SIDECAR_PORTS.contains(&server.port)
        && (client.ip == INBOUND_SOURCE)
        && (server.ip == pod_ip || is_loopback(&server.ip));
    if !out && !inbound {
        return false;
    }
    let leg = if out { "out" } else { "in" };
    // The sidecar is just where the call was sent; the service it was for is what the application dialled.
    if out && let Some(dialled) = redirects.dialled(&client) {
        match event {
            Event::Http(h) => h.server = dialled,
            Event::Query(q) => q.server = dialled,
            _ => {}
        }
    }
    let peer_of = |h: &HttpExchange| {
        if out {
            h.host().map(host_name).filter(|h| !h.is_empty())
        } else {
            HttpExchange::header(&h.request_headers, "x-forwarded-client-cert").and_then(client_identity)
        }
    };
    match event {
        Event::Http(h) => {
            let peer = peer_of(h);
            h.mesh = Some(Mesh { leg: leg.into(), peer });
        }
        Event::Query(q) => {
            q.mesh = Some(Mesh {
                leg: leg.into(),
                peer: None,
            });
        }
        _ => {}
    }
    true
}

/// Makes ids from different pods differ even when their loopback addresses and ports are the same.
pub fn salt_ids(events: &mut [Event], namespace_id: u64) {
    let salt = namespace_id.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    for event in events {
        match event {
            Event::Http(h) => h.id ^= salt,
            Event::Query(q) => q.id ^= salt,
            Event::Dns(d) => d.id ^= salt,
            _ => {}
        }
    }
}

#[cfg(target_os = "linux")]
pub use imp::MeshCapture;

#[cfg(not(target_os = "linux"))]
#[allow(unused_imports)]
pub use stub::MeshCapture;

#[cfg(not(target_os = "linux"))]
mod stub {
    use std::sync::Arc;

    use anyhow::{Result, bail};
    use kaleido_observe_proto::Event;
    use tokio::sync::broadcast;

    pub struct MeshCapture;

    impl MeshCapture {
        pub fn start(_node: String, _redact: bool, _tx: broadcast::Sender<Arc<Event>>) -> Result<Self> {
            bail!("mesh capture needs Linux")
        }
        pub fn status(&self) -> String {
            String::new()
        }
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use std::collections::HashMap;
    use std::ffi::CString;
    use std::fs::File;
    use std::net::{IpAddr, Ipv4Addr};
    use std::os::fd::AsRawFd;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use anyhow::{Context as _, Result, bail};
    use kaleido_observe_proto::Event;
    use tokio::sync::broadcast;

    use super::{Redirects, annotate, salt_ids};
    use crate::engine::Engine;

    /// The program names of sidecars whose pods are read.
    const SIDECARS: [&str; 1] = ["envoy"];
    const SCAN_EVERY: Duration = Duration::from_secs(3);

    pub struct MeshCapture {
        stop: Arc<AtomicBool>,
        status: Arc<Mutex<String>>,
        manager: Option<JoinHandle<()>>,
    }

    impl Drop for MeshCapture {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(m) = self.manager.take() {
                let _ = m.join();
            }
        }
    }

    fn now_us() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_micros() as u64)
            .unwrap_or(0)
    }

    struct Reading {
        stop: Arc<AtomicBool>,
        thread: Option<JoinHandle<()>>,
        /// Scans in a row that didn't find the pod any more.
        missed: u32,
    }

    impl MeshCapture {
        pub fn start(node: String, redact: bool, tx: broadcast::Sender<Arc<Event>>) -> Result<Self> {
            // Stepping into another namespace needs this; better to say so now than per pod.
            let probe =
                File::open("/proc/1/ns/net").context("opening /proc/1/ns/net (needs the host's PID namespace)")?;
            drop(probe);
            let stop = Arc::new(AtomicBool::new(false));
            let status = Arc::new(Mutex::new("starting".to_string()));
            let manager = {
                let (stop, status) = (stop.clone(), status.clone());
                std::thread::spawn(move || manage(node, redact, tx, stop, status))
            };
            Ok(Self {
                stop,
                status,
                manager: Some(manager),
            })
        }

        pub fn status(&self) -> String {
            self.status.lock().unwrap().clone()
        }
    }

    /// The network namespace a process is in, as the link `/proc/<pid>/ns/net` reads: `net:[4026532]`.
    fn namespace_of(pid: u32) -> Option<String> {
        std::fs::read_link(format!("/proc/{pid}/ns/net"))
            .ok()
            .map(|p| p.to_string_lossy().into_owned())
    }

    fn namespace_number(link: &str) -> u64 {
        link.trim_start_matches("net:[")
            .trim_end_matches(']')
            .parse()
            .unwrap_or(0)
    }

    /// Finds the pods with a sidecar and keeps one reader running for each.
    fn manage(
        node: String,
        redact: bool,
        tx: broadcast::Sender<Arc<Event>>,
        stop: Arc<AtomicBool>,
        status: Arc<Mutex<String>>,
    ) {
        let own = namespace_of(std::process::id());
        let mut readers: HashMap<String, Reading> = HashMap::new();
        let mut failures: Vec<String> = Vec::new();
        while !stop.load(Ordering::Relaxed) {
            let mut present: HashMap<String, u32> = HashMap::new();
            if let Ok(procs) = std::fs::read_dir("/proc") {
                for entry in procs.flatten() {
                    let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else {
                        continue;
                    };
                    let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
                    if !SIDECARS.contains(&comm.trim()) {
                        continue;
                    }
                    let Some(ns) = namespace_of(pid) else { continue };
                    // A sidecar on the host's own network (a gateway on hostNetwork) is the node's
                    // traffic, which the interfaces already show.
                    if Some(&ns) == own.as_ref() {
                        continue;
                    }
                    present.entry(ns).or_insert(pid);
                }
            }
            for (ns, pid) in &present {
                if let Some(reading) = readers.get_mut(ns) {
                    reading.missed = 0;
                    continue;
                }
                match File::open(format!("/proc/{pid}/ns/net")) {
                    Ok(file) => {
                        let reading_stop = Arc::new(AtomicBool::new(false));
                        let thread = {
                            let (node, tx, all, one) = (node.clone(), tx.clone(), stop.clone(), reading_stop.clone());
                            let number = namespace_number(ns);
                            std::thread::spawn(move || {
                                if let Err(err) = read_pod(file, number, node, redact, tx, all, one) {
                                    tracing::warn!(namespace = number, "reading a pod's loopback failed: {err:#}");
                                }
                            })
                        };
                        tracing::info!(pid, namespace = %ns, "reading a pod with a sidecar");
                        readers.insert(
                            ns.clone(),
                            Reading {
                                stop: reading_stop,
                                thread: Some(thread),
                                missed: 0,
                            },
                        );
                    }
                    Err(err) => failures.push(format!("{ns}: {err}")),
                }
            }
            // Pods that are gone (or whose reader gave up) are let go after a few scans.
            readers.retain(|ns, reading| {
                if !present.contains_key(ns) {
                    reading.missed += 1;
                }
                let finished = reading.thread.as_ref().is_some_and(|t| t.is_finished());
                let gone = reading.missed >= 3 || finished;
                if gone {
                    reading.stop.store(true, Ordering::Relaxed);
                    if let Some(t) = reading.thread.take() {
                        let _ = t.join();
                    }
                }
                !gone
            });
            let mut text = format!(
                "reading inside {} pod{} with a sidecar",
                readers.len(),
                if readers.len() == 1 { "" } else { "s" }
            );
            if let Some(last) = failures.last() {
                text.push_str(&format!("; {} failed, the last was {last}", failures.len()));
            }
            *status.lock().unwrap() = text;
            let until = Instant::now() + SCAN_EVERY;
            while Instant::now() < until && !stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(200));
            }
        }
        for reading in readers.values_mut() {
            reading.stop.store(true, Ordering::Relaxed);
            if let Some(t) = reading.thread.take() {
                let _ = t.join();
            }
        }
    }

    /// The first address of a non-loopback interface: the pod's.
    fn pod_address() -> Option<IpAddr> {
        let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
        if unsafe { libc::getifaddrs(&mut list) } != 0 {
            return None;
        }
        let mut found = None;
        let mut at = list;
        while !at.is_null() {
            let ifa = unsafe { &*at };
            at = ifa.ifa_next;
            let name = unsafe { std::ffi::CStr::from_ptr(ifa.ifa_name) }.to_string_lossy();
            if name == "lo" || ifa.ifa_addr.is_null() {
                continue;
            }
            if unsafe { (*ifa.ifa_addr).sa_family } as i32 == libc::AF_INET {
                let sin = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in) };
                found = Some(IpAddr::V4(Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr))));
                break;
            }
        }
        unsafe { libc::freeifaddrs(list) };
        found
    }

    /// Reads one pod's loopback until told to stop. Runs on a thread of its own, which steps into the
    /// pod's network namespace and stays there.
    fn read_pod(
        ns: File,
        number: u64,
        node: String,
        redact: bool,
        tx: broadcast::Sender<Arc<Event>>,
        stop_all: Arc<AtomicBool>,
        stop_this: Arc<AtomicBool>,
    ) -> Result<()> {
        if unsafe { libc::setns(ns.as_raw_fd(), libc::CLONE_NEWNET) } != 0 {
            bail!("setns failed: {} (needs SYS_ADMIN)", std::io::Error::last_os_error());
        }
        let pod_ip = pod_address().context("the pod has no address")?;
        let lo = CString::new("lo").expect("no NUL");
        let ifindex = unsafe { libc::if_nametoindex(lo.as_ptr()) };
        if ifindex == 0 {
            bail!("no loopback interface");
        }
        let proto = (libc::ETH_P_ALL as u16).to_be() as i32;
        let fd = unsafe { libc::socket(libc::AF_PACKET, libc::SOCK_DGRAM, proto) };
        if fd < 0 {
            bail!("opening a packet socket failed: {}", std::io::Error::last_os_error());
        }
        struct Fd(i32);
        impl Drop for Fd {
            fn drop(&mut self) {
                unsafe { libc::close(self.0) };
            }
        }
        let fd = Fd(fd.max(0));
        let mut bind: libc::sockaddr_ll = unsafe { std::mem::zeroed() };
        bind.sll_family = libc::AF_PACKET as u16;
        bind.sll_protocol = (libc::ETH_P_ALL as u16).to_be();
        bind.sll_ifindex = ifindex as i32;
        if unsafe {
            libc::bind(
                fd.0,
                &bind as *const _ as *const libc::sockaddr,
                std::mem::size_of::<libc::sockaddr_ll>() as u32,
            )
        } != 0
        {
            bail!("binding to the loopback failed: {}", std::io::Error::last_os_error());
        }
        let timeout = libc::timeval {
            tv_sec: 0,
            tv_usec: 50_000,
        };
        unsafe {
            libc::setsockopt(
                fd.0,
                libc::SOL_SOCKET,
                libc::SO_RCVTIMEO,
                &timeout as *const _ as *const libc::c_void,
                std::mem::size_of::<libc::timeval>() as u32,
            );
        }

        let mut engine = Engine::new(node.clone(), redact);
        let mut redirects = Redirects::default();
        let mut buf = vec![0u8; 65536];
        let mut last_sweep = Instant::now();
        let publish = |mut events: Vec<Event>, redirects: &Redirects| {
            events.retain_mut(|e| annotate(e, pod_ip, redirects));
            salt_ids(&mut events, number);
            for event in events {
                let _ = tx.send(Arc::new(event));
            }
        };
        while !stop_all.load(Ordering::Relaxed) && !stop_this.load(Ordering::Relaxed) {
            let mut addr: libc::sockaddr_ll = unsafe { std::mem::zeroed() };
            let mut addr_len = std::mem::size_of::<libc::sockaddr_ll>() as libc::socklen_t;
            let n = unsafe {
                libc::recvfrom(
                    fd.0,
                    buf.as_mut_ptr() as *mut libc::c_void,
                    buf.len(),
                    0,
                    &mut addr as *mut _ as *mut libc::sockaddr,
                    &mut addr_len,
                )
            };
            if n < 0 {
                let err = std::io::Error::last_os_error();
                match err.kind() {
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut | std::io::ErrorKind::Interrupted => {
                    }
                    _ => return Err(err.into()),
                }
            // On loopback a packet is seen leaving and again arriving; the arriving copy is enough.
            } else if addr.sll_pkttype != libc::PACKET_OUTGOING {
                let ts = now_us();
                redirects.fix(&mut buf[..n as usize]);
                let result =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| engine.packet(&buf[..n as usize], ts)));
                match result {
                    Ok(events) => publish(events, &redirects),
                    Err(_) => engine = Engine::new(node.clone(), redact),
                }
            }
            if last_sweep.elapsed().as_secs() >= 1 {
                last_sweep = Instant::now();
                publish(engine.sweep(now_us()), &redirects);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use kaleido_observe_proto::{Body, Endpoint, QueryExchange};

    use super::*;

    const POD: &str = "10.42.0.7";

    fn http(client: &str, server: (&str, u16), headers: &[(&str, &str)]) -> Event {
        Event::Http(Box::new(HttpExchange {
            id: 1,
            node: "n".into(),
            time_ms: 0,
            latency_us: 0,
            client: Endpoint {
                ip: client.into(),
                port: 40000,
            },
            server: Endpoint {
                ip: server.0.into(),
                port: server.1,
            },
            method: "GET".into(),
            path: "/".into(),
            version: "HTTP/1.1".into(),
            request_headers: headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            request_body: Body::default(),
            status: 200,
            reason: String::new(),
            response_headers: vec![],
            response_body: Body::default(),
            grpc_status: None,
            tls: false,
            mesh: None,
        }))
    }

    fn mesh_of(e: &Event) -> Option<Mesh> {
        match e {
            Event::Http(h) => h.mesh.clone(),
            Event::Query(q) => q.mesh.clone(),
            _ => None,
        }
    }

    #[test]
    fn host_names_lose_their_port() {
        assert_eq!(
            host_name("api.shop.svc.cluster.local:8080"),
            "api.shop.svc.cluster.local"
        );
        assert_eq!(host_name("checkout"), "checkout");
        assert_eq!(host_name("[::1]:80"), "::1");
        assert_eq!(host_name(" api:80 "), "api");
    }

    #[test]
    fn the_calling_service_comes_from_the_sidecars_certificate_header() {
        let one = r#"By=spiffe://cluster.local/ns/shop/sa/api;Hash=abc;Subject="";URI=spiffe://cluster.local/ns/web/sa/storefront"#;
        assert_eq!(client_identity(one).as_deref(), Some("web/storefront"));
        // A chain: the immediate peer is the last element.
        let chain = format!("By=x;URI=spiffe://cluster.local/ns/a/sa/first,{one}");
        assert_eq!(client_identity(&chain).as_deref(), Some("web/storefront"));
        assert_eq!(client_identity("uri=spiffe://td/ns/n/sa/s").as_deref(), Some("n/s"));
        assert_eq!(client_identity("Hash=abc"), None);
        assert_eq!(client_identity("URI=https://example.com/x"), None);
    }

    #[test]
    fn an_outgoing_call_names_its_destination_by_host() {
        let mut e = http(POD, ("127.0.0.1", 15001), &[("host", "checkout.payments:8080")]);
        assert!(annotate(&mut e, POD.parse().unwrap(), &Redirects::default()));
        assert_eq!(
            mesh_of(&e),
            Some(Mesh {
                leg: "out".into(),
                peer: Some("checkout.payments".into())
            })
        );
    }

    #[test]
    fn an_incoming_call_names_its_caller_by_certificate() {
        let mut e = http(
            "127.0.0.6",
            (POD, 8080),
            &[(
                "x-forwarded-client-cert",
                "By=x;URI=spiffe://cluster.local/ns/web/sa/storefront",
            )],
        );
        assert!(annotate(&mut e, POD.parse().unwrap(), &Redirects::default()));
        assert_eq!(
            mesh_of(&e),
            Some(Mesh {
                leg: "in".into(),
                peer: Some("web/storefront".into())
            })
        );
        // To an application that listens on localhost only.
        let mut local = http("127.0.0.6", ("127.0.0.1", 9000), &[]);
        assert!(annotate(&mut local, POD.parse().unwrap(), &Redirects::default()));
        assert_eq!(mesh_of(&local).unwrap().leg, "in");
        assert_eq!(mesh_of(&local).unwrap().peer, None);
    }

    #[test]
    fn the_sidecars_own_traffic_and_unrelated_loopback_traffic_are_not_reported() {
        let ip: IpAddr = POD.parse().unwrap();
        for port in [15000, 15020, 15021, 15090] {
            assert!(
                !annotate(
                    &mut http("127.0.0.6", ("127.0.0.1", port), &[]),
                    ip,
                    &Redirects::default()
                ),
                "port {port}"
            );
        }
        // An application calling another container of the pod directly.
        assert!(!annotate(
            &mut http("127.0.0.1", ("127.0.0.1", 5000), &[]),
            ip,
            &Redirects::default()
        ));
        // The kubelet's probe, which arrives on the pod's address and not from the sidecar.
        assert!(!annotate(
            &mut http("10.42.0.1", (POD, 8080), &[]),
            ip,
            &Redirects::default()
        ));
    }

    #[test]
    fn only_http_and_database_exchanges_are_kept() {
        let ip: IpAddr = POD.parse().unwrap();
        let mut query = Event::Query(Box::new(QueryExchange {
            id: 1,
            node: "n".into(),
            time_ms: 0,
            latency_us: 0,
            client: Endpoint {
                ip: POD.into(),
                port: 41000,
            },
            server: Endpoint {
                ip: "127.0.0.1".into(),
                port: 15001,
            },
            protocol: "redis".into(),
            operation: "GET".into(),
            statement: "GET k".into(),
            ok: true,
            result: "nil".into(),
            user: None,
            database: None,
            tls: false,
            mesh: None,
        }));
        assert!(annotate(&mut query, ip, &Redirects::default()));
        assert_eq!(
            mesh_of(&query),
            Some(Mesh {
                leg: "out".into(),
                peer: None
            })
        );
        assert!(!annotate(&mut Event::Lagged { missed: 1 }, ip, &Redirects::default()));
    }

    const APP: (Ipv4Addr, u16) = (Ipv4Addr::new(10, 42, 0, 7), 40350);
    const ENVOY: (Ipv4Addr, u16) = (Ipv4Addr::new(127, 0, 0, 1), 15001);
    const SERVICE: (Ipv4Addr, u16) = (Ipv4Addr::new(10, 96, 3, 9), 80);

    #[test]
    fn a_reply_with_the_dialled_address_is_paired_with_its_redirected_request() {
        use crate::packet::build::tcp;
        let mut r = Redirects::default();
        let mut request = tcp(APP, ENVOY, 100, 0x18, b"GET / HTTP/1.1\r\n\r\n");
        r.fix(&mut request);
        assert_eq!(
            r.dialled(&Endpoint {
                ip: APP.0.to_string(),
                port: APP.1
            }),
            None,
            "not known before a reply"
        );
        // The kernel rewrote the reply's source to the service the application dialled.
        let mut reply = tcp(SERVICE, APP, 500, 0x18, b"HTTP/1.1 200 OK\r\n\r\n");
        r.fix(&mut reply);
        let parsed = crate::packet::parse(&reply).unwrap();
        assert_eq!(
            (parsed.src, parsed.src_port),
            (IpAddr::V4(ENVOY.0), ENVOY.1),
            "now the sidecar's"
        );
        let dialled = r
            .dialled(&Endpoint {
                ip: APP.0.to_string(),
                port: APP.1,
            })
            .unwrap();
        assert_eq!((dialled.ip.as_str(), dialled.port), ("10.96.3.9", 80));
        // Later replies of the same connection are rewritten too.
        let mut again = tcp(SERVICE, APP, 520, 0x10, b"x");
        r.fix(&mut again);
        assert_eq!(crate::packet::parse(&again).unwrap().src_port, 15001);
    }

    #[test]
    fn a_port_used_again_forgets_what_the_last_connection_dialled() {
        use crate::packet::build::tcp;
        let other: (Ipv4Addr, u16) = (Ipv4Addr::new(10, 96, 7, 7), 8080);
        let app = Endpoint {
            ip: APP.0.to_string(),
            port: APP.1,
        };
        let mut r = Redirects::default();
        r.fix(&mut tcp(APP, ENVOY, 100, 0x02, b""));
        r.fix(&mut tcp(SERVICE, APP, 500, 0x12, b""));
        assert_eq!(r.dialled(&app).unwrap().ip, "10.96.3.9");
        // The same source port opens a connection to another service.
        r.fix(&mut tcp(APP, ENVOY, 9_000, 0x02, b""));
        assert_eq!(r.dialled(&app), None, "not known again until a reply shows it");
        let mut reply = tcp(other, APP, 7_000, 0x12, b"");
        r.fix(&mut reply);
        let parsed = crate::packet::parse(&reply).unwrap();
        assert_eq!((parsed.src, parsed.src_port), (IpAddr::V4(ENVOY.0), ENVOY.1));
        let dialled = r.dialled(&app).unwrap();
        assert_eq!((dialled.ip.as_str(), dialled.port), ("10.96.7.7", 8080));
        // Later packets of the connection don't forget it again.
        r.fix(&mut tcp(APP, ENVOY, 9_001, 0x18, b"GET / HTTP/1.1\r\n\r\n"));
        assert_eq!(r.dialled(&app).unwrap().ip, "10.96.7.7");
    }

    #[test]
    fn traffic_that_was_not_redirected_is_left_alone() {
        use crate::packet::build::tcp;
        let mut r = Redirects::default();
        let other = (Ipv4Addr::new(10, 42, 0, 7), 41000);
        let mut direct = tcp(other, (Ipv4Addr::new(10, 42, 0, 8), 8080), 1, 0x18, b"x");
        let before = direct.clone();
        r.fix(&mut direct);
        assert_eq!(direct, before);
        // A packet to an address we haven't seen the application dial from.
        let mut stray = tcp(SERVICE, other, 1, 0x18, b"y");
        let before = stray.clone();
        r.fix(&mut stray);
        assert_eq!(stray, before);
        // Garbage doesn't panic.
        r.fix(&mut [0x45, 0, 0]);
        r.fix(&mut []);
    }

    #[test]
    fn an_outgoing_call_reports_the_service_the_application_dialled() {
        use crate::packet::build::tcp;
        let mut r = Redirects::default();
        r.fix(&mut tcp(APP, ENVOY, 100, 0x18, b"x"));
        r.fix(&mut tcp(SERVICE, APP, 500, 0x18, b"y"));
        let mut e = http(&APP.0.to_string(), ("127.0.0.1", 15001), &[("host", "web")]);
        if let Event::Http(h) = &mut e {
            h.client.port = APP.1;
        }
        assert!(annotate(&mut e, APP.0.into(), &r));
        let Event::Http(h) = e else { panic!() };
        assert_eq!((h.server.ip.as_str(), h.server.port), ("10.96.3.9", 80));
        assert_eq!(h.mesh.unwrap().peer.as_deref(), Some("web"));
    }

    #[test]
    fn pods_with_the_same_loopback_ports_get_different_ids() {
        let mut a = [http(POD, ("127.0.0.1", 15001), &[])];
        let mut b = [http(POD, ("127.0.0.1", 15001), &[])];
        salt_ids(&mut a, 4026532001);
        salt_ids(&mut b, 4026532999);
        let id = |e: &Event| if let Event::Http(h) = e { h.id } else { 0 };
        assert_ne!(id(&a[0]), id(&b[0]));
    }
}
