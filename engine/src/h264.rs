//! H.264 over RTP, RFC 6184 (packetization-mode=1): single NAL units, FU-A fragmentation and STAP-A
//! aggregation for SPS/PPS. The caller sets payload type and timestamps; one access unit shares a
//! timestamp and its last packet carries the RTP marker bit. Ported from the (tested) Android engine.

pub const FU_A: u8 = 28;
pub const STAP_A: u8 = 24;
pub const START: [u8; 4] = [0, 0, 0, 1];

/// Split an Annex B buffer into NAL units (each including its 1-byte header, without the start code).
pub fn iter_nals(data: &[u8]) -> Vec<&[u8]> {
    let n = data.len();
    let mut starts: Vec<(usize, usize)> = Vec::new();
    let mut j = 0;
    while j + 3 <= n {
        if data[j] == 0 && data[j + 1] == 0 {
            if data[j + 2] == 1 {
                starts.push((j, 3));
                j += 3;
                continue;
            }
            if j + 4 <= n && data[j + 2] == 0 && data[j + 3] == 1 {
                starts.push((j, 4));
                j += 4;
                continue;
            }
        }
        j += 1;
    }
    let mut out = Vec::new();
    for (k, &(pos, sc)) in starts.iter().enumerate() {
        let begin = pos + sc;
        let end = if k + 1 < starts.len() {
            starts[k + 1].0
        } else {
            n
        };
        if begin < end {
            out.push(&data[begin..end]);
        }
    }
    out
}

#[inline]
pub fn nal_type(nal: &[u8]) -> u8 {
    nal[0] & 0x1F
}

fn rtp(marker: bool, pt: u8, seq: u16, ts: u32, ssrc: u32, payload: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(12 + payload.len());
    v.push(0x80);
    v.push((pt & 0x7F) | if marker { 0x80 } else { 0 });
    v.extend_from_slice(&seq.to_be_bytes());
    v.extend_from_slice(&ts.to_be_bytes());
    v.extend_from_slice(&ssrc.to_be_bytes());
    v.extend_from_slice(payload);
    v
}

fn stap_a(nals: &[&[u8]]) -> Vec<u8> {
    let mut f_nri = 0u8;
    let mut body = Vec::new();
    for nal in nals {
        f_nri = f_nri.max(nal[0] & 0xE0);
        body.extend_from_slice(&(nal.len() as u16).to_be_bytes());
        body.extend_from_slice(nal);
    }
    let mut out = Vec::with_capacity(1 + body.len());
    out.push(f_nri | STAP_A);
    out.extend_from_slice(&body);
    out
}

enum Unit<'a> {
    Stap(Vec<&'a [u8]>),
    Nal(&'a [u8]),
}

/// Packetise one access unit (NAL units, each with its header byte) into RTP packets. Small SPS/PPS
/// aggregate into a STAP-A when `aggregate`; large NAL units use FU-A. Returns (packets, next_seq);
/// the last packet of the access unit has the marker bit set.
pub fn packetize(
    nals: &[&[u8]],
    mut seq: u16,
    ts: u32,
    ssrc: u32,
    pt: u8,
    payload_mtu: usize,
    aggregate: bool,
) -> (Vec<Vec<u8>>, u16) {
    let mut units: Vec<Unit> = Vec::new();
    if aggregate {
        let mut pending: Vec<&[u8]> = Vec::new();
        for &nal in nals {
            let t = nal[0] & 0x1F;
            if (t == 7 || t == 8) && nal.len() <= payload_mtu.saturating_sub(3) {
                pending.push(nal);
                continue;
            }
            if pending.len() >= 2 {
                units.push(Unit::Stap(std::mem::take(&mut pending)));
            } else if pending.len() == 1 {
                units.push(Unit::Nal(pending.remove(0)));
            }
            units.push(Unit::Nal(nal));
        }
        if pending.len() >= 2 {
            units.push(Unit::Stap(pending));
        } else if pending.len() == 1 {
            units.push(Unit::Nal(pending[0]));
        }
    } else {
        for &nal in nals {
            units.push(Unit::Nal(nal));
        }
    }

    let total = units.len();
    let mut packets = Vec::new();
    for (idx, unit) in units.into_iter().enumerate() {
        let last_unit = idx + 1 == total;
        match unit {
            Unit::Stap(list) => {
                let p = stap_a(&list);
                packets.push(rtp(last_unit, pt, seq, ts, ssrc, &p));
                seq = seq.wrapping_add(1);
            }
            Unit::Nal(nal) => {
                if nal.len() <= payload_mtu {
                    packets.push(rtp(last_unit, pt, seq, ts, ssrc, nal));
                    seq = seq.wrapping_add(1);
                } else {
                    let nri = nal[0] & 0xE0;
                    let typ = nal[0] & 0x1F;
                    let body = &nal[1..];
                    let step = payload_mtu - 2;
                    let nfrag = body.len().div_ceil(step);
                    let mut off = 0;
                    let mut fi = 0;
                    while off < body.len() {
                        let s = if fi == 0 { 1u8 } else { 0 };
                        let e = if fi + 1 == nfrag { 1u8 } else { 0 };
                        let end = (off + step).min(body.len());
                        let mut payload = Vec::with_capacity(2 + (end - off));
                        payload.push(nri | FU_A);
                        payload.push((s << 7) | (e << 6) | typ);
                        payload.extend_from_slice(&body[off..end]);
                        packets.push(rtp(last_unit && e == 1, pt, seq, ts, ssrc, &payload));
                        seq = seq.wrapping_add(1);
                        off = end;
                        fi += 1;
                    }
                }
            }
        }
    }
    (packets, seq)
}

/// Reassembles RTP payloads into Annex B access units. Feed `push(payload, marker)`; it returns a
/// complete access unit (start-code framed, ready for the decoder) when the marker ends one. A broken
/// FU-A run is dropped; a keyframe requested over RTCP recovers. Buffers are bounded by one frame.
#[derive(Default)]
pub struct Depacketizer {
    nals: Vec<Vec<u8>>,
    fu: Option<(u8, Vec<u8>)>,
}

impl Depacketizer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.nals.clear();
        self.fu = None;
    }

    pub fn push(&mut self, payload: &[u8], marker: bool) -> Option<Vec<u8>> {
        if payload.is_empty() {
            return self.flush(marker);
        }
        let t = payload[0] & 0x1F;
        if t == FU_A {
            if payload.len() < 2 {
                self.fu = None;
            } else {
                let start = payload[1] & 0x80 != 0;
                let end = payload[1] & 0x40 != 0;
                if start {
                    let hdr = (payload[0] & 0xE0) | (payload[1] & 0x1F);
                    self.fu = Some((hdr, payload[2..].to_vec()));
                } else if let Some((_, body)) = self.fu.as_mut() {
                    body.extend_from_slice(&payload[2..]);
                }
                if end {
                    if let Some((hdr, body)) = self.fu.take() {
                        let mut nal = Vec::with_capacity(1 + body.len());
                        nal.push(hdr);
                        nal.extend_from_slice(&body);
                        self.nals.push(nal);
                    }
                }
            }
        } else if t == STAP_A {
            let mut i = 1;
            while i + 2 <= payload.len() {
                let size = ((payload[i] as usize) << 8) | (payload[i + 1] as usize);
                i += 2;
                if size == 0 || i + size > payload.len() {
                    break;
                }
                self.nals.push(payload[i..i + size].to_vec());
                i += size;
            }
        } else if (1..=23).contains(&t) {
            self.nals.push(payload.to_vec());
            self.fu = None;
        }
        self.flush(marker)
    }

    fn flush(&mut self, marker: bool) -> Option<Vec<u8>> {
        if !marker || self.nals.is_empty() {
            return None;
        }
        let mut au = Vec::new();
        for nal in self.nals.drain(..) {
            au.extend_from_slice(&START);
            au.extend_from_slice(&nal);
        }
        self.fu = None;
        Some(au)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nal(hdr: u8, size: usize) -> Vec<u8> {
        let mut v = vec![hdr];
        v.extend((1..size).map(|i| (i % 251) as u8));
        v
    }
    fn annexb(nals: &[Vec<u8>]) -> Vec<u8> {
        let mut v = Vec::new();
        for n in nals {
            v.extend_from_slice(&START);
            v.extend_from_slice(n);
        }
        v
    }
    fn refs(nals: &[Vec<u8>]) -> Vec<&[u8]> {
        nals.iter().map(|n| n.as_slice()).collect()
    }

    #[test]
    fn iter_nals_both_start_codes() {
        let a = nal(0x67, 10);
        let b = nal(0x68, 6);
        let c = nal(0x65, 40);
        let mut buf = Vec::new();
        buf.extend_from_slice(&START);
        buf.extend_from_slice(&a);
        buf.extend_from_slice(&[0, 0, 1]);
        buf.extend_from_slice(&b);
        buf.extend_from_slice(&START);
        buf.extend_from_slice(&c);
        assert_eq!(
            iter_nals(&buf),
            vec![a.as_slice(), b.as_slice(), c.as_slice()]
        );
    }

    #[test]
    fn single_nal_roundtrip() {
        let au = vec![nal(0x41, 300)];
        let (pkts, seq) = packetize(&refs(&au), 100, 9000, 0xABCD, 96, 1200, true);
        assert_eq!(pkts.len(), 1);
        assert_eq!(seq, 101);
        assert!(pkts[0][1] & 0x80 != 0);
        assert_eq!(pkts[0][1] & 0x7F, 96);
        let mut dep = Depacketizer::new();
        assert_eq!(dep.push(&pkts[0][12..], true), Some(annexb(&au)));
    }

    #[test]
    fn fu_a_roundtrip() {
        let au = vec![nal(0x65, 5000)];
        let (pkts, _) = packetize(&refs(&au), 0, 9000, 1, 96, 1200, true);
        assert!(pkts.len() > 1);
        for p in &pkts[..pkts.len() - 1] {
            assert!(p[1] & 0x80 == 0);
        }
        assert!(pkts.last().unwrap()[1] & 0x80 != 0);
        for p in &pkts {
            assert_eq!(p[12] & 0x1F, FU_A);
            assert!(p.len() <= 12 + 1200);
        }
        assert!(pkts[0][13] & 0x80 != 0); // S on first
        assert!(pkts.last().unwrap()[13] & 0x40 != 0); // E on last
        let mut dep = Depacketizer::new();
        let mut out = None;
        for (i, p) in pkts.iter().enumerate() {
            out = dep.push(&p[12..], i + 1 == pkts.len());
        }
        assert_eq!(out, Some(annexb(&au)));
    }

    #[test]
    fn access_unit_sps_pps_idr() {
        let au = vec![nal(0x67, 12), nal(0x68, 5), nal(0x65, 4000)];
        let (pkts, _) = packetize(&refs(&au), 7, 18000, 42, 96, 1000, true);
        assert_eq!(pkts[0][12] & 0x1F, STAP_A);
        assert_eq!(pkts.iter().filter(|p| p[1] & 0x80 != 0).count(), 1);
        assert!(pkts.last().unwrap()[1] & 0x80 != 0);
        let mut dep = Depacketizer::new();
        let mut out = None;
        for p in &pkts {
            out = dep.push(&p[12..], p[1] & 0x80 != 0);
        }
        assert_eq!(out, Some(annexb(&au)));
    }

    #[test]
    fn two_access_units() {
        let au1 = vec![nal(0x41, 200)];
        let au2 = vec![nal(0x41, 250)];
        let (p1, seq) = packetize(&refs(&au1), 0, 3000, 9, 96, 1200, true);
        let (p2, _) = packetize(&refs(&au2), seq, 6000, 9, 96, 1200, true);
        let mut dep = Depacketizer::new();
        assert_eq!(dep.push(&p1[0][12..], true), Some(annexb(&au1)));
        assert_eq!(dep.push(&p2[0][12..], true), Some(annexb(&au2)));
    }

    #[test]
    fn broken_fu_is_dropped() {
        let au = vec![nal(0x65, 4000)];
        let (pkts, _) = packetize(&refs(&au), 0, 9000, 1, 96, 1200, true);
        let mut dep = Depacketizer::new();
        let mut out = None;
        for p in &pkts[1..] {
            out = dep.push(&p[12..], p[1] & 0x80 != 0);
        }
        assert_eq!(out, None);
    }
}
