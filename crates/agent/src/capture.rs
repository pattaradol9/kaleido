//! Reads packets from the node's pod-facing network interfaces.
//!
//! Linux only: it needs an `AF_PACKET` socket, which takes the `NET_RAW` capability.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use anyhow::Result;

/// Names of the interfaces that face pods. Traffic is read here, and not on the node's own
/// interface, so a conversation isn't seen again after NAT or encapsulation.
const POD_FACING: [&str; 8] = ["veth", "cali", "lxc", "eni", "azv", "gke", "tap", "ovn"];

pub fn is_pod_facing(name: &str) -> bool {
    POD_FACING.iter().any(|prefix| name.starts_with(prefix))
}

/// Which interfaces to read, given every interface on the node: the pod-facing ones, or everything
/// but loopback and bridges when the node has none (a single-container sandbox, for instance).
pub fn choose(all: &[String]) -> Vec<String> {
    let pods: Vec<String> = all.iter().filter(|n| is_pod_facing(n)).cloned().collect();
    if !pods.is_empty() {
        return pods;
    }
    all.iter()
        .filter(|n| n.as_str() != "lo" && !n.starts_with("docker") && !n.starts_with("br-") && !n.starts_with("cni"))
        .cloned()
        .collect()
}

pub struct Packets {
    pub interfaces: Vec<String>,
    inner: imp::Socket,
}

impl Packets {
    pub fn open() -> Result<Self> {
        let inner = imp::Socket::open()?;
        Ok(Self {
            interfaces: choose(&imp::interfaces()),
            inner,
        })
    }

    /// Reads the next packet that arrived on a wanted interface into `buf`, waiting a short while.
    /// Returns the IP packet's length, or `None` on timeout or for a packet we skip.
    pub fn next(&mut self, buf: &mut [u8], stop: &Arc<AtomicBool>) -> Result<Option<usize>> {
        self.inner.next(buf, stop)
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use std::collections::HashMap;
    use std::ffi::CStr;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    use std::time::{Duration, Instant};

    use anyhow::{Result, bail};

    pub fn interfaces() -> Vec<String> {
        std::fs::read_dir("/sys/class/net")
            .map(|dir| {
                dir.filter_map(|e| e.ok())
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default()
    }

    pub struct Socket {
        fd: i32,
        /// Interface index -> (whether to read it, when we looked).
        wanted: HashMap<i32, (bool, Instant)>,
    }

    impl Drop for Socket {
        fn drop(&mut self) {
            unsafe { libc::close(self.fd) };
        }
    }

    impl Socket {
        pub fn open() -> Result<Self> {
            let proto = (libc::ETH_P_ALL as u16).to_be() as i32;
            // SOCK_DGRAM hands over the packet without its link header, whatever the interface type.
            let fd = unsafe { libc::socket(libc::AF_PACKET, libc::SOCK_DGRAM, proto) };
            if fd < 0 {
                let err = std::io::Error::last_os_error();
                bail!("opening a packet socket failed ({err}); the agent needs the NET_RAW capability");
            }
            let timeout = libc::timeval {
                tv_sec: 0,
                tv_usec: 50_000,
            };
            unsafe {
                libc::setsockopt(
                    fd,
                    libc::SOL_SOCKET,
                    libc::SO_RCVTIMEO,
                    &timeout as *const _ as *const libc::c_void,
                    std::mem::size_of::<libc::timeval>() as u32,
                );
                // Room for bursts, so a busy node doesn't drop packets while we parse.
                let size: i32 = 8 * 1024 * 1024;
                libc::setsockopt(
                    fd,
                    libc::SOL_SOCKET,
                    libc::SO_RCVBUF,
                    &size as *const _ as *const libc::c_void,
                    std::mem::size_of::<i32>() as u32,
                );
            }
            Ok(Self {
                fd,
                wanted: HashMap::new(),
            })
        }

        fn wants(&mut self, ifindex: i32) -> bool {
            if let Some((want, at)) = self.wanted.get(&ifindex)
                && at.elapsed() < Duration::from_secs(30)
            {
                return *want;
            }
            let mut name = [0 as libc::c_char; libc::IF_NAMESIZE];
            let ptr = unsafe { libc::if_indextoname(ifindex as u32, name.as_mut_ptr()) };
            let want = if ptr.is_null() {
                false
            } else {
                let name = unsafe { CStr::from_ptr(name.as_ptr()) }.to_string_lossy().into_owned();
                super::choose(&interfaces()).contains(&name)
            };
            self.wanted.insert(ifindex, (want, Instant::now()));
            want
        }

        pub fn next(&mut self, buf: &mut [u8], _stop: &Arc<AtomicBool>) -> Result<Option<usize>> {
            let mut addr: libc::sockaddr_ll = unsafe { std::mem::zeroed() };
            let mut addr_len = std::mem::size_of::<libc::sockaddr_ll>() as libc::socklen_t;
            let n = unsafe {
                libc::recvfrom(
                    self.fd,
                    buf.as_mut_ptr() as *mut libc::c_void,
                    buf.len(),
                    0,
                    &mut addr as *mut _ as *mut libc::sockaddr,
                    &mut addr_len,
                )
            };
            if n < 0 {
                let err = std::io::Error::last_os_error();
                return match err.kind() {
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut | std::io::ErrorKind::Interrupted => {
                        Ok(None)
                    }
                    _ => Err(err.into()),
                };
            }
            Ok(self.wants(addr.sll_ifindex).then_some(n as usize))
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod imp {
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    use anyhow::{Result, bail};

    pub fn interfaces() -> Vec<String> {
        Vec::new()
    }

    pub struct Socket;

    impl Socket {
        pub fn open() -> Result<Self> {
            bail!("packet capture needs Linux; the agent runs in the cluster's Linux nodes")
        }

        pub fn next(&mut self, _buf: &mut [u8], _stop: &Arc<AtomicBool>) -> Result<Option<usize>> {
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn prefers_pod_facing_interfaces() {
        let all = names(&["lo", "eth0", "cni0", "veth1a2b", "caliabc", "docker0"]);
        assert_eq!(choose(&all), names(&["veth1a2b", "caliabc"]));
    }

    #[test]
    fn falls_back_to_real_interfaces_without_any_pod_ones() {
        let all = names(&["lo", "eth0", "docker0", "br-1"]);
        assert_eq!(choose(&all), names(&["eth0"]));
    }
}
