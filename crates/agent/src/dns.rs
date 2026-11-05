//! Reads DNS queries and answers.

#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub id: u16,
    pub response: bool,
    pub name: String,
    pub qtype: String,
    pub rcode: String,
    pub answers: Vec<String>,
}

fn be16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

/// Reads a possibly compressed name starting at `at`; returns it and the offset after it.
fn name(msg: &[u8], at: usize) -> Option<(String, usize)> {
    let mut labels: Vec<String> = Vec::new();
    let mut pos = at;
    let mut end = None;
    let mut jumps = 0;
    loop {
        let len = *msg.get(pos)?;
        match len & 0xc0 {
            0 => {
                if len == 0 {
                    pos += 1;
                    break;
                }
                let label = msg.get(pos + 1..pos + 1 + usize::from(len))?;
                labels.push(String::from_utf8_lossy(label).into_owned());
                pos += 1 + usize::from(len);
            }
            0xc0 => {
                let target = usize::from(be16(msg, pos)? & 0x3fff);
                end.get_or_insert(pos + 2);
                jumps += 1;
                if jumps > 16 {
                    return None;
                }
                pos = target;
            }
            _ => return None,
        }
    }
    let name = if labels.is_empty() {
        ".".to_string()
    } else {
        labels.join(".")
    };
    Some((name, end.unwrap_or(pos)))
}

fn qtype(code: u16) -> String {
    match code {
        1 => "A".into(),
        2 => "NS".into(),
        5 => "CNAME".into(),
        6 => "SOA".into(),
        12 => "PTR".into(),
        15 => "MX".into(),
        16 => "TXT".into(),
        28 => "AAAA".into(),
        33 => "SRV".into(),
        65 => "HTTPS".into(),
        other => format!("TYPE{other}"),
    }
}

fn rcode(code: u8) -> String {
    match code {
        0 => "NOERROR".into(),
        1 => "FORMERR".into(),
        2 => "SERVFAIL".into(),
        3 => "NXDOMAIN".into(),
        4 => "NOTIMP".into(),
        5 => "REFUSED".into(),
        other => format!("RCODE{other}"),
    }
}

pub fn parse(msg: &[u8]) -> Option<Message> {
    if msg.len() < 12 {
        return None;
    }
    let flags = be16(msg, 2)?;
    // Only standard queries; no zone transfers, updates or notifies.
    if (flags >> 11) & 0xf != 0 {
        return None;
    }
    let questions = be16(msg, 4)?;
    let answers_n = be16(msg, 6)?;
    if questions != 1 {
        return None;
    }
    let (qname, mut pos) = name(msg, 12)?;
    let qt = be16(msg, pos)?;
    pos += 4;
    let response = flags & 0x8000 != 0;
    let mut answers = Vec::new();
    if response {
        for _ in 0..answers_n.min(32) {
            let Some((_, after)) = name(msg, pos) else { break };
            let (Some(ty), Some(len)) = (be16(msg, after), be16(msg, after + 8)) else {
                break;
            };
            let data = after + 10;
            let len = usize::from(len);
            let Some(rdata) = msg.get(data..data + len) else { break };
            answers.push(match (ty, len) {
                (1, 4) => format!("{}.{}.{}.{}", rdata[0], rdata[1], rdata[2], rdata[3]),
                (28, 16) => std::net::Ipv6Addr::from(<[u8; 16]>::try_from(rdata).ok()?).to_string(),
                (5 | 2 | 12, _) => name(msg, data).map(|(n, _)| n).unwrap_or_default(),
                _ => format!("{} ({len} bytes)", self::qtype(ty)),
            });
            pos = data + len;
        }
    }
    Some(Message {
        id: be16(msg, 0)?,
        response,
        name: qname,
        qtype: qtype(qt),
        rcode: rcode((flags & 0xf) as u8),
        answers,
    })
}

#[cfg(test)]
pub mod build {
    fn encode(name: &str) -> Vec<u8> {
        let mut out = Vec::new();
        for label in name.split('.').filter(|l| !l.is_empty()) {
            out.push(label.len() as u8);
            out.extend_from_slice(label.as_bytes());
        }
        out.push(0);
        out
    }

    pub fn query(id: u16, name: &str, qtype: u16) -> Vec<u8> {
        let mut m = id.to_be_bytes().to_vec();
        m.extend_from_slice(&[0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0]);
        m.extend(encode(name));
        m.extend_from_slice(&qtype.to_be_bytes());
        m.extend_from_slice(&[0, 1]);
        m
    }

    /// An answer with one A record, using a compression pointer back to the question.
    pub fn answer_a(id: u16, name: &str, ip: [u8; 4], rcode: u8) -> Vec<u8> {
        let mut m = id.to_be_bytes().to_vec();
        let ancount = if rcode == 0 { 1 } else { 0 };
        m.extend_from_slice(&[0x81, 0x80 | rcode, 0, 1, 0, ancount, 0, 0, 0, 0]);
        m.extend(encode(name));
        m.extend_from_slice(&[0, 1, 0, 1]);
        if rcode == 0 {
            m.extend_from_slice(&[0xc0, 12, 0, 1, 0, 1, 0, 0, 0, 30, 0, 4]);
            m.extend_from_slice(&ip);
        }
        m
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_query() {
        let m = parse(&build::query(7, "api.default.svc.cluster.local", 1)).unwrap();
        assert_eq!(m.id, 7);
        assert!(!m.response);
        assert_eq!(m.name, "api.default.svc.cluster.local");
        assert_eq!(m.qtype, "A");
    }

    #[test]
    fn reads_an_answer_with_a_compressed_name() {
        let m = parse(&build::answer_a(7, "example.com", [93, 184, 216, 34], 0)).unwrap();
        assert!(m.response);
        assert_eq!(m.rcode, "NOERROR");
        assert_eq!(m.answers, vec!["93.184.216.34"]);
    }

    #[test]
    fn reads_an_error_code() {
        let m = parse(&build::answer_a(9, "nope.example", [0; 4], 3)).unwrap();
        assert_eq!(m.rcode, "NXDOMAIN");
        assert!(m.answers.is_empty());
    }

    #[test]
    fn rejects_truncated_input_and_pointer_loops() {
        assert!(parse(&[0; 5]).is_none());
        let mut looped = build::query(1, "a.b", 1);
        looped[12] = 0xc0;
        looped[13] = 12;
        assert!(parse(&looped).is_none());
    }
}
