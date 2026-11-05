//! Plaintext of TLS connections, read inside the processes that make them.
//!
//! An eBPF program hooks OpenSSL's `SSL_write` and `SSL_read` (in `libssl`, or in a binary that
//! carries OpenSSL, like Node) and hands over the bytes before they are encrypted and after they are
//! decrypted. They're then followed like any other stream. Needs Linux 5.8+ and, in a container,
//! the BPF, PERFMON and SYS_PTRACE capabilities and the host's PID namespace.

#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::net::IpAddr;

/// Which way a piece of plaintext was going.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    /// Written by the process: leaving it.
    Write,
    /// Read by the process: arriving at it.
    Read,
    /// The connection's SSL object was freed.
    Close,
}

/// Plaintext of one connection, as seen by one process.
#[derive(Debug, Clone)]
pub struct Chunk {
    pub ts_us: u64,
    pub pid: u32,
    pub dir: Dir,
    /// The process's own end of the connection.
    pub local: (IpAddr, u16),
    pub remote: (IpAddr, u16),
    pub data: Vec<u8>,
    /// Bytes that came after `data` in the same call and weren't kept.
    pub lost: u32,
}

impl Chunk {
    /// Where the bytes came from and where they went.
    pub fn path(&self) -> ((IpAddr, u16), (IpAddr, u16)) {
        match self.dir {
            Dir::Read => (self.remote, self.local),
            _ => (self.local, self.remote),
        }
    }
}

/// Reads a piece as the eBPF program lays it out: pid, dir, saddr, daddr (4 bytes each), sport and
/// dport (2 each), len and lost (4 each), then the data.
pub fn parse_piece(raw: &[u8], ts_us: u64) -> Option<Chunk> {
    const HEAD: usize = 28;
    if raw.len() < HEAD {
        return None;
    }
    let u32_at = |at: usize| u32::from_ne_bytes([raw[at], raw[at + 1], raw[at + 2], raw[at + 3]]);
    let u16_at = |at: usize| u16::from_ne_bytes([raw[at], raw[at + 1]]);
    let dir = match u32_at(4) {
        0 => Dir::Write,
        1 => Dir::Read,
        2 => Dir::Close,
        _ => return None,
    };
    let len = u32_at(20) as usize;
    if raw.len() < HEAD + len {
        return None;
    }
    // Addresses are kept in network order, so their bytes are the octets as they are.
    let ip = |at: usize| IpAddr::from([raw[at], raw[at + 1], raw[at + 2], raw[at + 3]]);
    Some(Chunk {
        ts_us,
        pid: u32_at(0),
        dir,
        local: (ip(8), u16_at(16)),
        remote: (ip(12), u16_at(18)),
        data: raw[HEAD..HEAD + len].to_vec(),
        lost: u32_at(24),
    })
}

/// One line of `/proc/<pid>/maps`: the mapped file's device, inode and path, for a mapping that can
/// be executed.
pub fn executable_mapping(line: &str) -> Option<(String, u64, String)> {
    let mut parts = line.split_whitespace();
    let _range = parts.next()?;
    let perms = parts.next()?;
    let _offset = parts.next()?;
    let dev = parts.next()?;
    let inode: u64 = parts.next()?.parse().ok()?;
    // The path may contain spaces; it is everything after the inode.
    let path = line.splitn(6, char::is_whitespace).nth(5).map(str::trim)?;
    if !perms.contains('x') || inode == 0 || !path.starts_with('/') {
        return None;
    }
    Some((dev.to_string(), inode, path.trim_end_matches(" (deleted)").to_string()))
}

/// Whether a mapped file is worth looking into for OpenSSL's functions.
pub fn is_ssl_library(path: &str) -> bool {
    path.rsplit('/').next().is_some_and(|name| name.starts_with("libssl"))
}

#[cfg(target_os = "linux")]
pub use imp::Tls;

#[cfg(not(target_os = "linux"))]
pub use stub::Tls;

#[cfg(not(target_os = "linux"))]
mod stub {
    use anyhow::{Result, bail};

    use super::Chunk;

    pub struct Tls;

    impl Tls {
        pub fn start() -> Result<Self> {
            bail!("TLS decryption needs Linux")
        }
        pub fn drain(&self, _max: usize) -> Vec<Chunk> {
            Vec::new()
        }
        pub fn status(&self) -> String {
            String::new()
        }
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use std::collections::HashSet;
    use std::os::fd::AsRawFd;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::sync::{Arc, Mutex};
    use std::thread::JoinHandle;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use anyhow::{Context as _, Result, bail};
    use aya::maps::RingBuf;
    use aya::programs::KProbe;
    use aya::programs::UProbe;
    use aya::programs::uprobe::UProbeScope;
    use aya::{Ebpf, EbpfLoader};
    use object::{Object, ObjectSymbol};

    use super::{Chunk, executable_mapping, is_ssl_library, parse_piece};

    #[cfg(has_bpf)]
    static PROGRAM: &[u8] = aya::include_bytes_aligned!(concat!(env!("OUT_DIR"), "/tls.bpf.o"));
    #[cfg(not(has_bpf))]
    static PROGRAM: &[u8] = &[];

    /// Chunks waiting for the capture loop; past this they are dropped rather than grow without bound.
    const MAX_QUEUED: usize = 50_000;

    /// (entry program, return program, function) for each OpenSSL call that moves data.
    const CALLS: [(&str, &str, &str); 4] = [
        ("ssl_write_enter", "ssl_write_leave", "SSL_write"),
        ("ssl_write_ex_enter", "ssl_write_ex_leave", "SSL_write_ex"),
        ("ssl_read_enter", "ssl_read_leave", "SSL_read"),
        ("ssl_read_ex_enter", "ssl_read_ex_leave", "SSL_read_ex"),
    ];

    pub struct Tls {
        stop: Arc<AtomicBool>,
        rx: Receiver<Chunk>,
        queued: Arc<AtomicUsize>,
        status: Arc<Mutex<String>>,
        threads: Vec<JoinHandle<()>>,
    }

    impl Drop for Tls {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            for t in self.threads.drain(..) {
                let _ = t.join();
            }
        }
    }

    fn now_us() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_micros() as u64)
            .unwrap_or(0)
    }

    impl Tls {
        /// Loads the program and starts reading. Libraries are found and hooked from a background
        /// thread, and again as new ones appear.
        pub fn start() -> Result<Self> {
            if PROGRAM.is_empty() {
                bail!("this build of the agent has no TLS support (it was built without clang)");
            }
            // Older kernels count BPF memory against this limit.
            let unlimited = libc::rlimit {
                rlim_cur: libc::RLIM_INFINITY,
                rlim_max: libc::RLIM_INFINITY,
            };
            unsafe { libc::setrlimit(libc::RLIMIT_MEMLOCK, &unlimited) };

            let mut ebpf = EbpfLoader::new()
                .load(PROGRAM)
                .context("loading the eBPF program (needs Linux 5.8+ and the BPF and PERFMON capabilities)")?;
            for name in CALLS.iter().flat_map(|(a, b, _)| [*a, *b]).chain(["ssl_free"]) {
                let program: &mut UProbe = ebpf
                    .program_mut(name)
                    .with_context(|| format!("program {name} is missing"))?
                    .try_into()?;
                program.load().with_context(|| format!("loading {name}"))?;
            }
            for (name, function) in [("tcp_sendmsg_seen", "tcp_sendmsg"), ("tcp_recvmsg_seen", "tcp_recvmsg")] {
                let program: &mut KProbe = ebpf
                    .program_mut(name)
                    .with_context(|| format!("program {name} is missing"))?
                    .try_into()?;
                program.load().with_context(|| format!("loading {name}"))?;
                program
                    .attach(function, 0)
                    .with_context(|| format!("hooking the kernel's {function}"))?;
            }
            let ring = RingBuf::try_from(ebpf.take_map("events").context("the events map is missing")?)?;

            let stop = Arc::new(AtomicBool::new(false));
            let (tx, rx) = channel();
            let queued = Arc::new(AtomicUsize::new(0));
            let status = Arc::new(Mutex::new("starting".to_string()));
            let reader = {
                let (stop, queued) = (stop.clone(), queued.clone());
                std::thread::spawn(move || read_events(ring, tx, stop, queued))
            };
            let scanner = {
                let (stop, status) = (stop.clone(), status.clone());
                std::thread::spawn(move || scan(ebpf, stop, status))
            };
            Ok(Self {
                stop,
                rx,
                queued,
                status,
                threads: vec![reader, scanner],
            })
        }

        /// Takes up to `max` chunks that have arrived.
        pub fn drain(&self, max: usize) -> Vec<Chunk> {
            let mut out = Vec::new();
            while out.len() < max {
                match self.rx.try_recv() {
                    Ok(chunk) => {
                        self.queued.fetch_sub(1, Ordering::Relaxed);
                        out.push(chunk);
                    }
                    Err(_) => break,
                }
            }
            out
        }

        /// What the hooks cover, for the agent to report.
        pub fn status(&self) -> String {
            self.status.lock().unwrap().clone()
        }
    }

    fn read_events(
        mut ring: RingBuf<aya::maps::MapData>,
        tx: Sender<Chunk>,
        stop: Arc<AtomicBool>,
        queued: Arc<AtomicUsize>,
    ) {
        let fd = ring.as_raw_fd();
        while !stop.load(Ordering::Relaxed) {
            let mut poll = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            unsafe { libc::poll(&mut poll, 1, 200) };
            let now = now_us();
            while let Some(item) = ring.next() {
                if queued.load(Ordering::Relaxed) >= MAX_QUEUED {
                    continue;
                }
                if let Some(chunk) = parse_piece(&item, now) {
                    queued.fetch_add(1, Ordering::Relaxed);
                    if tx.send(chunk).is_err() {
                        return;
                    }
                }
            }
        }
    }

    /// Names of the functions a file defines.
    fn symbols(path: &Path) -> Option<HashSet<String>> {
        let data = std::fs::read(path).ok()?;
        let file = object::File::parse(&*data).ok()?;
        Some(
            file.dynamic_symbols()
                .chain(file.symbols())
                .filter(|s| s.is_definition())
                .filter_map(|s| s.name().ok().map(str::to_string))
                .collect(),
        )
    }

    /// Hooks the OpenSSL functions a file defines. Returns how many it hooked.
    fn hook(ebpf: &mut Ebpf, target: &Path, defined: &HashSet<String>) -> Result<usize> {
        let mut hooked = 0;
        let mut attach = |name: &str, function: &str| -> Result<()> {
            let program: &mut UProbe = ebpf
                .program_mut(name)
                .with_context(|| format!("program {name} is missing"))?
                .try_into()?;
            program.attach([function], target, UProbeScope::AllProcesses)?;
            Ok(())
        };
        for (enter, leave, function) in CALLS {
            if defined.contains(function) {
                attach(enter, function)?;
                attach(leave, function)?;
                hooked += 1;
            }
        }
        if defined.contains("SSL_free") {
            attach("ssl_free", "SSL_free")?;
        }
        Ok(hooked)
    }

    /// Looks for processes' OpenSSL libraries now and then, and hooks each one once.
    fn scan(mut ebpf: Ebpf, stop: Arc<AtomicBool>, status: Arc<Mutex<String>>) {
        let mut seen: HashSet<(String, u64)> = HashSet::new();
        let mut libraries = 0usize;
        let mut failures: Vec<String> = Vec::new();
        while !stop.load(Ordering::Relaxed) {
            let Ok(procs) = std::fs::read_dir("/proc") else { break };
            for entry in procs.flatten() {
                let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else {
                    continue;
                };
                let Ok(maps) = std::fs::read_to_string(format!("/proc/{pid}/maps")) else {
                    continue;
                };
                let exe = std::fs::read_link(format!("/proc/{pid}/exe")).ok();
                for line in maps.lines() {
                    let Some((dev, inode, path)) = executable_mapping(line) else {
                        continue;
                    };
                    let is_exe = exe.as_deref() == Some(Path::new(&path));
                    if !(is_ssl_library(&path) || is_exe) || !seen.insert((dev, inode)) {
                        continue;
                    }
                    // Through the process's own root, so a file inside a container is found.
                    let target = PathBuf::from(format!("/proc/{pid}/root{path}"));
                    let Some(defined) = symbols(&target) else { continue };
                    if !defined.contains("SSL_write") && !defined.contains("SSL_read") {
                        continue;
                    }
                    match hook(&mut ebpf, &target, &defined) {
                        Ok(n) if n > 0 => {
                            libraries += 1;
                            tracing::info!(%path, pid, "hooked OpenSSL");
                        }
                        Ok(_) => {}
                        Err(err) => {
                            tracing::warn!(%path, "couldn't hook OpenSSL: {err:#}");
                            failures.push(format!("{path}: {err:#}"));
                        }
                    }
                }
            }
            let mut text = format!(
                "hooked {libraries} OpenSSL librar{}",
                if libraries == 1 { "y" } else { "ies" }
            );
            if let Some(last) = failures.last() {
                text.push_str(&format!("; {} failed, the last was {last}", failures.len()));
            }
            *status.lock().unwrap() = text;
            // Short sleeps, so stopping doesn't wait out a whole interval.
            for _ in 0..25 {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn piece(dir: u32, local: ([u8; 4], u16), remote: ([u8; 4], u16), data: &[u8], lost: u32) -> Vec<u8> {
        let mut p = Vec::new();
        p.extend_from_slice(&1234u32.to_ne_bytes());
        p.extend_from_slice(&dir.to_ne_bytes());
        p.extend_from_slice(&local.0);
        p.extend_from_slice(&remote.0);
        p.extend_from_slice(&local.1.to_ne_bytes());
        p.extend_from_slice(&remote.1.to_ne_bytes());
        p.extend_from_slice(&(data.len() as u32).to_ne_bytes());
        p.extend_from_slice(&lost.to_ne_bytes());
        p.extend_from_slice(data);
        // The program always sends the full buffer.
        p.resize(28 + 4096, 0);
        p
    }

    #[test]
    fn pieces_are_read_as_the_program_lays_them_out() {
        let raw = piece(
            0,
            ([10, 0, 0, 1], 41000),
            ([10, 0, 0, 2], 443),
            b"GET / HTTP/1.1\r\n\r\n",
            7,
        );
        let c = parse_piece(&raw, 99).unwrap();
        assert_eq!((c.pid, c.dir, c.ts_us), (1234, Dir::Write, 99));
        assert_eq!(c.local, ("10.0.0.1".parse().unwrap(), 41000));
        assert_eq!(c.remote, ("10.0.0.2".parse().unwrap(), 443));
        assert_eq!(c.data, b"GET / HTTP/1.1\r\n\r\n");
        assert_eq!(c.lost, 7);
    }

    #[test]
    fn data_read_flows_from_the_remote_end_to_the_local_one() {
        let raw = piece(
            1,
            ([10, 0, 0, 1], 41000),
            ([10, 0, 0, 2], 443),
            b"HTTP/1.1 200 OK\r\n\r\n",
            0,
        );
        let c = parse_piece(&raw, 0).unwrap();
        assert_eq!(c.dir, Dir::Read);
        let (from, to) = c.path();
        assert_eq!((from.1, to.1), (443, 41000));
        let w = parse_piece(&piece(0, ([10, 0, 0, 1], 1), ([10, 0, 0, 2], 2), b"x", 0), 0).unwrap();
        assert_eq!((w.path().0.1, w.path().1.1), (1, 2));
    }

    #[test]
    fn short_or_unknown_pieces_are_refused() {
        assert!(parse_piece(&[0; 10], 0).is_none());
        let mut raw = piece(9, ([1, 1, 1, 1], 1), ([2, 2, 2, 2], 2), b"", 0);
        assert!(parse_piece(&raw, 0).is_none());
        // A length that runs past what was sent.
        raw = piece(0, ([1, 1, 1, 1], 1), ([2, 2, 2, 2], 2), b"", 0);
        raw[20..24].copy_from_slice(&9999u32.to_ne_bytes());
        assert!(parse_piece(&raw, 0).is_none());
    }

    #[test]
    fn maps_lines_give_executable_files_only() {
        let lib = "7f1c2a000000-7f1c2a1a0000 r-xp 00028000 fe:01 1051 /usr/lib/libssl.so.3";
        assert_eq!(
            executable_mapping(lib),
            Some(("fe:01".into(), 1051, "/usr/lib/libssl.so.3".into()))
        );
        assert_eq!(
            executable_mapping("7f1c2a1a0000-7f1c2a1b0000 r--p 00000000 fe:01 1051 /usr/lib/libssl.so.3"),
            None
        );
        assert_eq!(
            executable_mapping("7ffd1000-7ffd2000 r-xp 00000000 00:00 0 [vdso]"),
            None
        );
        assert_eq!(executable_mapping("7f00-7f10 r-xp 00000000 00:00 0"), None);
        let deleted = "7f00-7f10 r-xp 00000000 fe:01 77 /app/my lib/libssl.so.1.1 (deleted)";
        assert_eq!(executable_mapping(deleted).unwrap().2, "/app/my lib/libssl.so.1.1");
    }

    #[test]
    fn only_libssl_files_are_candidates_besides_the_executable() {
        assert!(is_ssl_library("/usr/lib/x86_64-linux-gnu/libssl.so.3"));
        assert!(is_ssl_library("/lib/libssl.so.1.1"));
        assert!(!is_ssl_library("/usr/lib/libcrypto.so.3"));
        assert!(!is_ssl_library("/usr/bin/node"));
    }
}
