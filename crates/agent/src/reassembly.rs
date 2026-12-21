//! Puts the segments of one direction of a TCP connection back in order.

use std::collections::BTreeMap;

/// Out-of-order bytes held while waiting for a gap to fill. Past this the stream resyncs instead,
/// because a lost packet in the capture would otherwise stall it for good.
const MAX_PENDING: usize = 128 * 1024;

#[derive(Default)]
pub struct Reassembler {
    next: Option<u32>,
    pending: BTreeMap<u32, Vec<u8>>,
    pending_bytes: usize,
}

impl Reassembler {
    pub fn pending_bytes(&self) -> usize {
        self.pending_bytes
    }

    pub fn clear_pending(&mut self) -> usize {
        let cleared = self.pending_bytes;
        self.pending.clear();
        self.pending_bytes = 0;
        cleared
    }
    /// Takes a segment and returns the bytes that are now contiguous, if any. Bytes seen before
    /// (retransmissions, or the same packet captured on two interfaces) are dropped.
    pub fn push(&mut self, seq: u32, syn: bool, payload: &[u8]) -> Vec<u8> {
        let seq = if syn { seq.wrapping_add(1) } else { seq };
        let next = *self.next.get_or_insert(seq);
        if payload.is_empty() {
            return Vec::new();
        }
        let diff = seq.wrapping_sub(next) as i32;
        let mut out = Vec::new();
        if diff <= 0 {
            let skip = diff.unsigned_abs() as usize;
            if skip >= payload.len() {
                return out;
            }
            out.extend_from_slice(&payload[skip..]);
        } else {
            let previous_len = self.pending.get(&seq).map_or(0, Vec::len);
            // A retransmission may be shorter (different segmentation). Keep the longest
            // copy, and count only new bytes against the limit before deciding to resync.
            if previous_len >= payload.len() {
                return out;
            }
            let pending_bytes = self.pending_bytes - previous_len + payload.len();
            if pending_bytes > MAX_PENDING {
                // Give up on the gap and carry on from here.
                self.pending.clear();
                self.pending_bytes = 0;
                self.next = Some(seq);
                out.extend_from_slice(payload);
                return self.advance(out);
            }
            self.pending.insert(seq, payload.to_vec());
            self.pending_bytes = pending_bytes;
            return out;
        }
        self.advance(out)
    }

    fn advance(&mut self, mut out: Vec<u8>) -> Vec<u8> {
        let mut next = self.next.unwrap_or(0);
        // `out` starts at `next` unless the gap was just skipped, when `next` was reset to it.
        next = next.wrapping_add(out.len() as u32);
        loop {
            let hit = self
                .pending
                .keys()
                .copied()
                .find(|k| (k.wrapping_sub(next) as i32) <= 0);
            let Some(key) = hit else { break };
            let data = self.pending.remove(&key).unwrap_or_default();
            self.pending_bytes -= data.len();
            let skip = next.wrapping_sub(key) as usize;
            if skip < data.len() {
                out.extend_from_slice(&data[skip..]);
                next = next.wrapping_add((data.len() - skip) as u32);
            }
        }
        self.next = Some(next);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn in_order_segments_pass_through() {
        let mut r = Reassembler::default();
        assert_eq!(r.push(100, false, b"abc"), b"abc");
        assert_eq!(r.push(103, false, b"def"), b"def");
    }

    #[test]
    fn out_of_order_segments_wait_for_the_gap() {
        let mut r = Reassembler::default();
        assert_eq!(r.push(100, false, b"abc"), b"abc");
        assert!(r.push(106, false, b"ghi").is_empty());
        assert_eq!(r.push(103, false, b"def"), b"defghi");
    }

    #[test]
    fn retransmissions_and_overlaps_are_trimmed() {
        let mut r = Reassembler::default();
        assert_eq!(r.push(100, false, b"abcdef"), b"abcdef");
        assert!(r.push(100, false, b"abcdef").is_empty());
        assert_eq!(r.push(103, false, b"defgh"), b"gh");
    }

    #[test]
    fn syn_consumes_one_sequence_number() {
        let mut r = Reassembler::default();
        assert!(r.push(999, true, b"").is_empty());
        assert_eq!(r.push(1000, false, b"x"), b"x");
    }

    #[test]
    fn sequence_numbers_wrap() {
        let mut r = Reassembler::default();
        assert_eq!(r.push(u32::MAX - 1, false, b"abc"), b"abc");
        assert_eq!(r.push(1, false, b"def"), b"def");
    }

    #[test]
    fn a_huge_gap_resyncs_instead_of_stalling() {
        let mut r = Reassembler::default();
        assert_eq!(r.push(0, false, b"a"), b"a");
        let big = vec![7u8; MAX_PENDING];
        assert!(r.push(10, false, &big).is_empty());
        assert_eq!(r.push(10_000_000, false, b"zz"), b"zz");
        assert_eq!(r.push(10_000_002, false, b"!"), b"!");
    }

    #[test]
    fn a_shorter_retransmission_keeps_the_pending_tail() {
        let mut r = Reassembler::default();
        assert_eq!(r.push(100, false, b"abc"), b"abc");
        assert!(r.push(106, false, b"ghijkl").is_empty());
        assert!(r.push(106, false, b"ghi").is_empty());
        assert_eq!(r.push(103, false, b"def"), b"defghijkl");
        assert_eq!(r.pending_bytes, 0);
    }

    #[test]
    fn a_longer_retransmission_updates_the_pending_byte_count() {
        let mut r = Reassembler::default();
        r.push(100, false, b"abc");
        r.push(106, false, b"ghi");
        r.push(106, false, b"ghijkl");
        assert_eq!(r.pending_bytes, 6);
        assert_eq!(r.push(103, false, b"def"), b"defghijkl");
        assert_eq!(r.pending_bytes, 0);
    }

    #[test]
    fn retransmitting_a_full_pending_buffer_does_not_resync() {
        let mut r = Reassembler::default();
        r.push(0, false, b"a");
        let big = vec![7; MAX_PENDING];
        assert!(r.push(2, false, &big).is_empty());
        assert!(r.push(2, false, &big).is_empty());
        let out = r.push(1, false, b"b");
        assert_eq!(out.len(), MAX_PENDING + 1);
        assert_eq!(out[0], b'b');
        assert_eq!(&out[1..], big);
    }
}
