//! Just enough IP, TCP and UDP parsing to follow conversations.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

pub const FIN: u8 = 0x01;
pub const SYN: u8 = 0x02;
pub const RST: u8 = 0x04;

#[derive(Debug, PartialEq)]
pub enum Transport<'a> {
    Tcp { seq: u32, flags: u8, payload: &'a [u8] },
    Udp { payload: &'a [u8] },
}

#[derive(Debug, PartialEq)]
pub struct Packet<'a> {
    pub src: IpAddr,
    pub src_port: u16,
    pub dst: IpAddr,
    pub dst_port: u16,
    pub transport: Transport<'a>,
}

fn be16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn be32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// Parses a packet that starts at the IP header (what a cooked `AF_PACKET` socket delivers).
/// Anything that isn't a whole TCP or UDP packet, including fragments, gives `None`.
pub fn parse(data: &[u8]) -> Option<Packet<'_>> {
    match data.first()? >> 4 {
        4 => parse_v4(data),
        6 => parse_v6(data),
        _ => None,
    }
}

fn parse_v4(data: &[u8]) -> Option<Packet<'_>> {
    let header_len = usize::from(data[0] & 0x0f) * 4;
    let total = usize::from(be16(data, 2)?);
    if header_len < 20 || data.len() < header_len {
        return None;
    }
    // A fragment other than the first has no transport header, and later ones can't be rebuilt here.
    let frag = be16(data, 6)?;
    if frag & 0x3fff != 0 {
        return None;
    }
    let src = IpAddr::V4(Ipv4Addr::from(be32(data, 12)?));
    let dst = IpAddr::V4(Ipv4Addr::from(be32(data, 16)?));
    // Trailing padding (the Ethernet minimum frame size) isn't part of the packet.
    let end = total.min(data.len()).max(header_len);
    transport(src, dst, data[9], &data[header_len..end])
}

fn parse_v6(data: &[u8]) -> Option<Packet<'_>> {
    if data.len() < 40 {
        return None;
    }
    let payload_len = usize::from(be16(data, 4)?);
    let mut src = [0u8; 16];
    let mut dst = [0u8; 16];
    src.copy_from_slice(&data[8..24]);
    dst.copy_from_slice(&data[24..40]);
    let mut next = data[6];
    let mut at = 40;
    let end = (40 + payload_len).min(data.len());
    // Skip hop-by-hop, routing and destination option headers.
    while matches!(next, 0 | 43 | 60) {
        let len = (usize::from(*data.get(at + 1)?) + 1) * 8;
        next = *data.get(at)?;
        at += len;
    }
    if at > end {
        return None;
    }
    transport(
        Ipv6Addr::from(src).into(),
        Ipv6Addr::from(dst).into(),
        next,
        &data[at..end],
    )
}

fn transport(src: IpAddr, dst: IpAddr, proto: u8, seg: &[u8]) -> Option<Packet<'_>> {
    match proto {
        6 => {
            let offset = usize::from(*seg.get(12)? >> 4) * 4;
            if offset < 20 || seg.len() < offset {
                return None;
            }
            Some(Packet {
                src,
                src_port: be16(seg, 0)?,
                dst,
                dst_port: be16(seg, 2)?,
                transport: Transport::Tcp {
                    seq: be32(seg, 4)?,
                    flags: seg[13],
                    payload: &seg[offset..],
                },
            })
        }
        17 => {
            let len = usize::from(be16(seg, 4)?);
            let end = len.clamp(8, seg.len());
            Some(Packet {
                src,
                src_port: be16(seg, 0)?,
                dst,
                dst_port: be16(seg, 2)?,
                transport: Transport::Udp { payload: &seg[8..end] },
            })
        }
        _ => None,
    }
}

/// Builders for tests in this crate.
#[cfg(test)]
pub mod build {
    use std::net::Ipv4Addr;

    fn ipv4(proto: u8, src: [u8; 4], dst: [u8; 4], seg: Vec<u8>) -> Vec<u8> {
        let mut p = vec![0x45, 0, 0, 0, 0, 0, 0x40, 0, 64, proto, 0, 0];
        p.extend_from_slice(&src);
        p.extend_from_slice(&dst);
        p.extend(seg);
        let len = p.len() as u16;
        p[2..4].copy_from_slice(&len.to_be_bytes());
        p
    }

    pub fn tcp(src: (Ipv4Addr, u16), dst: (Ipv4Addr, u16), seq: u32, flags: u8, payload: &[u8]) -> Vec<u8> {
        let mut seg = Vec::new();
        seg.extend_from_slice(&src.1.to_be_bytes());
        seg.extend_from_slice(&dst.1.to_be_bytes());
        seg.extend_from_slice(&seq.to_be_bytes());
        seg.extend_from_slice(&[0, 0, 0, 0, 0x50, flags, 0, 0, 0, 0, 0, 0]);
        seg.extend_from_slice(payload);
        ipv4(6, src.0.octets(), dst.0.octets(), seg)
    }

    pub fn udp(src: (Ipv4Addr, u16), dst: (Ipv4Addr, u16), payload: &[u8]) -> Vec<u8> {
        let mut seg = Vec::new();
        seg.extend_from_slice(&src.1.to_be_bytes());
        seg.extend_from_slice(&dst.1.to_be_bytes());
        seg.extend_from_slice(&((8 + payload.len()) as u16).to_be_bytes());
        seg.extend_from_slice(&[0, 0]);
        seg.extend_from_slice(payload);
        ipv4(17, src.0.octets(), dst.0.octets(), seg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: (Ipv4Addr, u16) = (Ipv4Addr::new(10, 0, 0, 1), 40000);
    const B: (Ipv4Addr, u16) = (Ipv4Addr::new(10, 0, 0, 2), 80);

    #[test]
    fn parses_a_tcp_segment() {
        let raw = build::tcp(A, B, 1000, 0x18, b"hello");
        let p = parse(&raw).unwrap();
        assert_eq!((p.src_port, p.dst_port), (40000, 80));
        assert_eq!(p.dst, IpAddr::V4(B.0));
        assert_eq!(
            p.transport,
            Transport::Tcp {
                seq: 1000,
                flags: 0x18,
                payload: b"hello"
            }
        );
    }

    #[test]
    fn ignores_ethernet_padding_after_the_packet() {
        let mut raw = build::tcp(A, B, 1, 0x10, b"");
        raw.extend_from_slice(&[0; 6]);
        let Transport::Tcp { payload, .. } = parse(&raw).unwrap().transport else {
            panic!("not tcp")
        };
        assert!(payload.is_empty());
    }

    #[test]
    fn parses_a_udp_datagram() {
        let raw = build::udp(A, (B.0, 53), b"dns");
        let p = parse(&raw).unwrap();
        assert_eq!(p.transport, Transport::Udp { payload: b"dns" });
        assert_eq!(p.dst_port, 53);
    }

    #[test]
    fn rejects_garbage_and_fragments() {
        assert!(parse(&[]).is_none());
        assert!(parse(&[0x45, 0, 0]).is_none());
        let mut raw = build::tcp(A, B, 1, 0x10, b"x");
        raw[6] = 0x20; // more-fragments flag
        assert!(parse(&raw).is_none());
    }

    #[test]
    fn parses_ipv6_tcp() {
        let mut seg = vec![
            0x1f, 0x90, 0x00, 0x50, 0, 0, 0, 7, 0, 0, 0, 0, 0x50, 0x18, 0, 0, 0, 0, 0, 0,
        ];
        seg.extend_from_slice(b"hi");
        let mut p = vec![0x60, 0, 0, 0];
        p.extend_from_slice(&(seg.len() as u16).to_be_bytes());
        p.extend_from_slice(&[6, 64]);
        p.extend_from_slice(&Ipv6Addr::LOCALHOST.octets());
        p.extend_from_slice(&Ipv6Addr::LOCALHOST.octets());
        p.extend(seg);
        let parsed = parse(&p).unwrap();
        assert_eq!(parsed.src_port, 8080);
        assert!(matches!(
            parsed.transport,
            Transport::Tcp {
                seq: 7,
                payload: b"hi",
                ..
            }
        ));
    }
}
