//! RTP packet framing (RFC 3550) for the audio stream and a small, strictly bounded jitter buffer.
//! The buffer never grows past `cap` packets, so a long call cannot leak memory; on overflow it skips
//! ahead (a gap is better than unbounded latency/memory).

use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq)]
pub struct RtpPacket {
    pub marker: bool,
    pub payload_type: u8,
    pub seq: u16,
    pub timestamp: u32,
    pub ssrc: u32,
    pub payload: Vec<u8>,
}

impl RtpPacket {
    pub fn new(payload_type: u8, seq: u16, timestamp: u32, ssrc: u32, payload: Vec<u8>) -> Self {
        RtpPacket {
            marker: false,
            payload_type,
            seq,
            timestamp,
            ssrc,
            payload,
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(12 + self.payload.len());
        v.push(0x80); // V=2, no padding/extension, CC=0
        v.push((self.payload_type & 0x7F) | if self.marker { 0x80 } else { 0 });
        v.extend_from_slice(&self.seq.to_be_bytes());
        v.extend_from_slice(&self.timestamp.to_be_bytes());
        v.extend_from_slice(&self.ssrc.to_be_bytes());
        v.extend_from_slice(&self.payload);
        v
    }

    pub fn parse(data: &[u8]) -> Option<RtpPacket> {
        if data.len() < 12 || (data[0] >> 6) != 2 {
            return None;
        }
        let cc = (data[0] & 0x0F) as usize;
        let has_ext = data[0] & 0x10 != 0;
        let mut off = 12 + cc * 4;
        if data.len() < off {
            return None;
        }
        if has_ext {
            if data.len() < off + 4 {
                return None;
            }
            let ext_len = ((data[off + 2] as usize) << 8 | data[off + 3] as usize) * 4;
            off += 4 + ext_len;
            if data.len() < off {
                return None;
            }
        }
        Some(RtpPacket {
            marker: data[1] & 0x80 != 0,
            payload_type: data[1] & 0x7F,
            seq: u16::from_be_bytes([data[2], data[3]]),
            timestamp: u32::from_be_bytes([data[4], data[5], data[6], data[7]]),
            ssrc: u32::from_be_bytes([data[8], data[9], data[10], data[11]]),
            payload: data[off..].to_vec(),
        })
    }
}

/// Signed distance a - b over the 16-bit sequence space.
fn ahead(a: u16, b: u16) -> i32 {
    (a.wrapping_sub(b) as i16) as i32
}

/// A bounded, reordering jitter buffer keyed by RTP sequence number. Late duplicates and packets
/// older than the play head are dropped; when it would exceed `cap`, the play head jumps forward.
pub struct JitterBuffer {
    cap: usize,
    next: Option<u16>,
    started: bool,
    buf: BTreeMap<u16, Vec<u8>>,
}

impl JitterBuffer {
    pub fn new(cap: usize) -> Self {
        JitterBuffer {
            cap: cap.max(1),
            next: None,
            started: false,
            buf: BTreeMap::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.buf.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    pub fn push(&mut self, seq: u16, payload: Vec<u8>) {
        if self.started {
            if let Some(n) = self.next {
                if ahead(seq, n) < 0 {
                    return; // already played past this one
                }
            }
        }
        self.buf.insert(seq, payload);
        if !self.started {
            // Before playback starts the head tracks the lowest buffered seq (calls don't begin at the
            // 0xFFFF wrap), so an earlier packet that arrives late still plays in order.
            self.next = self.buf.keys().next().copied();
        }
        while self.buf.len() > self.cap {
            let n = self.next.unwrap();
            let oldest = *self.buf.keys().min_by_key(|&&k| k.wrapping_sub(n)).unwrap();
            self.buf.remove(&oldest);
            self.next = Some(oldest.wrapping_add(1));
        }
    }

    /// Return the next in-order payload if present, advancing the play head; else None (a gap).
    pub fn pop(&mut self) -> Option<Vec<u8>> {
        let n = self.next?;
        let out = self.buf.remove(&n)?;
        self.next = Some(n.wrapping_add(1));
        self.started = true;
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_parse_roundtrip() {
        let mut p = RtpPacket::new(8, 1000, 160, 0xDEADBEEF, vec![1, 2, 3, 4]);
        p.marker = true;
        let bytes = p.encode();
        let q = RtpPacket::parse(&bytes).unwrap();
        assert_eq!(q, p);
        assert_eq!(bytes[1] & 0x80, 0x80);
    }

    #[test]
    fn parse_skips_csrc_and_extension() {
        // CC=1 (one CSRC) + extension header of 1 word
        let mut data = vec![0x80 | 0x10 | 0x01, 8];
        data.extend_from_slice(&5u16.to_be_bytes()); // seq
        data.extend_from_slice(&160u32.to_be_bytes()); // ts
        data.extend_from_slice(&1u32.to_be_bytes()); // ssrc
        data.extend_from_slice(&9u32.to_be_bytes()); // one CSRC
        data.extend_from_slice(&[0, 0, 0, 1]); // ext header: profile + length=1
        data.extend_from_slice(&[0xAA, 0xBB, 0xCC, 0xDD]); // ext body
        data.extend_from_slice(&[7, 7]); // payload
        let p = RtpPacket::parse(&data).unwrap();
        assert_eq!(p.seq, 5);
        assert_eq!(p.payload, vec![7, 7]);
    }

    #[test]
    fn jitter_reorders() {
        let mut j = JitterBuffer::new(8);
        j.push(2, vec![2]);
        j.push(1, vec![1]);
        j.push(3, vec![3]);
        assert_eq!(j.pop(), Some(vec![1]));
        assert_eq!(j.pop(), Some(vec![2]));
        assert_eq!(j.pop(), Some(vec![3]));
        assert_eq!(j.pop(), None);
    }

    #[test]
    fn jitter_drops_too_old_and_is_bounded() {
        let mut j = JitterBuffer::new(3);
        j.push(10, vec![10]);
        assert_eq!(j.pop(), Some(vec![10])); // head now 11
        j.push(9, vec![9]); // older than head -> dropped
        assert!(j.is_empty());
        // overflow: never exceeds cap
        for s in 20..40u16 {
            j.push(s, vec![s as u8]);
            assert!(j.len() <= 3);
        }
    }
}
