//! SDES SRTP/SRTCP, suite AES_CM_128_HMAC_SHA1_80 (RFC 3711) — the only suite the Linefacet server
//! and Android client use. The 30-byte SDES key is 16-byte master key || 14-byte master salt. Keys are
//! derived once (bounded state, no per-packet allocation of contexts), so a long call stays flat in
//! memory. Interop is ultimately confirmed against libsrtp, but the key-derivation and AES-CM core are
//! checked here against the RFC 3711 Appendix B.3 test vector.

use aes::Aes128;
use ctr::cipher::{KeyIvInit, StreamCipher};
use hmac::{Hmac, Mac};
use sha1::Sha1;

type Aes128Ctr = ctr::Ctr128BE<Aes128>;
type HmacSha1 = Hmac<Sha1>;

const TAG_LEN: usize = 10; // 80-bit auth tag
pub const SUITE: &str = "AES_CM_128_HMAC_SHA1_80";

/// Fresh 30-byte SDES master key (16-byte key || 14-byte salt) from the OS CSPRNG.
pub fn new_key() -> [u8; 30] {
    let mut k = [0u8; 30];
    getrandom::getrandom(&mut k).expect("OS RNG");
    k
}

/// The `a=crypto:` line body for an offer (the part after `a=crypto:`).
pub fn crypto_line(key: &[u8; 30]) -> String {
    use base64::{engine::general_purpose::STANDARD, Engine};
    format!("1 {SUITE} inline:{}", STANDARD.encode(key))
}

/// Parse a peer's `a=crypto:` line body; only the supported suite with a 30-byte inline key is accepted.
pub fn parse_crypto(body: &str) -> Option<[u8; 30]> {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let mut it = body.split_whitespace();
    let _tag = it.next()?;
    if it.next()? != SUITE {
        return None;
    }
    let params = it.next()?.strip_prefix("inline:")?;
    let raw = params.split(['|', ';']).next().unwrap_or(params);
    let bytes = STANDARD.decode(raw).ok()?;
    if bytes.len() != 30 {
        return None;
    }
    let mut k = [0u8; 30];
    k.copy_from_slice(&bytes);
    Some(k)
}

fn aes_cm(key: &[u8; 16], iv: &[u8; 16], buf: &mut [u8]) {
    Aes128Ctr::new(key.into(), iv.into()).apply_keystream(buf);
}

/// RFC 3711 §4.3 key derivation (key_derivation_rate = 0): session key of `out` bytes for `label`.
fn kdf(master_key: &[u8; 16], master_salt: &[u8; 14], label: u8, out: usize) -> Vec<u8> {
    let mut iv = [0u8; 16];
    iv[..14].copy_from_slice(master_salt);
    iv[7] ^= label; // key_id = label in the low byte of the 56-bit field -> byte index 7
    let mut ks = vec![0u8; out];
    aes_cm(master_key, &iv, &mut ks);
    ks
}

/// One direction of an SRTP session (derived cipher key, cipher salt and auth key) plus the rollover
/// state needed to form the 48-bit packet index.
pub struct Srtp {
    cipher_key: [u8; 16],
    cipher_salt: [u8; 14],
    auth_key: [u8; 20],
    roc: u32,
    last_seq: u32, // 0x1_0000 means "unset"
    srtcp_index: u32,
}

impl Srtp {
    /// `key30` is the SDES master key||salt (16+14). Same for both directions; ROC state is per-instance.
    pub fn new(key30: &[u8]) -> Result<Srtp, &'static str> {
        if key30.len() != 30 {
            return Err("SRTP key must be 30 bytes");
        }
        let mut mk = [0u8; 16];
        mk.copy_from_slice(&key30[..16]);
        let mut ms = [0u8; 14];
        ms.copy_from_slice(&key30[16..]);
        let ck = kdf(&mk, &ms, 0, 16);
        let cs = kdf(&mk, &ms, 2, 14);
        let ak = kdf(&mk, &ms, 1, 20);
        let mut cipher_key = [0u8; 16];
        cipher_key.copy_from_slice(&ck);
        let mut cipher_salt = [0u8; 14];
        cipher_salt.copy_from_slice(&cs);
        let mut auth_key = [0u8; 20];
        auth_key.copy_from_slice(&ak);
        Ok(Srtp {
            cipher_key,
            cipher_salt,
            auth_key,
            roc: 0,
            last_seq: 0x1_0000,
            srtcp_index: 0,
        })
    }

    fn iv(&self, ssrc: u32, index: u64) -> [u8; 16] {
        let mut iv = [0u8; 16];
        iv[..14].copy_from_slice(&self.cipher_salt);
        let s = ssrc.to_be_bytes();
        for k in 0..4 {
            iv[4 + k] ^= s[k];
        }
        let i = index.to_be_bytes(); // 8 bytes; take low 48 bits = bytes 2..8
        for k in 0..6 {
            iv[8 + k] ^= i[2 + k];
        }
        iv
    }

    fn tag(&self, data: &[u8], roc: u32) -> [u8; TAG_LEN] {
        let mut m = HmacSha1::new_from_slice(&self.auth_key).unwrap();
        m.update(data);
        m.update(&roc.to_be_bytes());
        let full = m.finalize().into_bytes();
        let mut t = [0u8; TAG_LEN];
        t.copy_from_slice(&full[..TAG_LEN]);
        t
    }

    /// Protect an outbound RTP packet (12-byte header assumed, CC=0): encrypt payload, append tag.
    pub fn protect(&mut self, rtp: &[u8]) -> Vec<u8> {
        let seq = u16::from_be_bytes([rtp[2], rtp[3]]) as u32;
        if self.last_seq != 0x1_0000 && seq < self.last_seq && self.last_seq - seq > 0x8000 {
            self.roc = self.roc.wrapping_add(1);
        }
        self.last_seq = seq;
        let ssrc = u32::from_be_bytes([rtp[8], rtp[9], rtp[10], rtp[11]]);
        let index = ((self.roc as u64) << 16) | seq as u64;
        let mut out = rtp.to_vec();
        let iv = self.iv(ssrc, index);
        aes_cm(&self.cipher_key, &iv, &mut out[12..]);
        let tag = self.tag(&out, self.roc);
        out.extend_from_slice(&tag);
        out
    }

    /// Unprotect an inbound SRTP packet: verify tag, then decrypt payload. None if authentication fails.
    pub fn unprotect(&mut self, srtp: &[u8]) -> Option<Vec<u8>> {
        if srtp.len() < 12 + TAG_LEN {
            return None;
        }
        let body = &srtp[..srtp.len() - TAG_LEN];
        let recv_tag = &srtp[srtp.len() - TAG_LEN..];
        let seq = u16::from_be_bytes([srtp[2], srtp[3]]) as u32;
        // Estimate ROC for this packet (RFC 3711 §3.3.1), without committing until the tag checks out.
        let guess_roc = if self.last_seq == 0x1_0000 {
            self.roc
        } else if seq < self.last_seq && self.last_seq - seq > 0x8000 {
            self.roc.wrapping_add(1)
        } else if seq > self.last_seq && seq - self.last_seq > 0x8000 {
            self.roc.wrapping_sub(1)
        } else {
            self.roc
        };
        if self.tag(body, guess_roc) != recv_tag[..] {
            return None;
        }
        let ssrc = u32::from_be_bytes([srtp[8], srtp[9], srtp[10], srtp[11]]);
        let index = ((guess_roc as u64) << 16) | seq as u64;
        let mut out = body.to_vec();
        let iv = self.iv(ssrc, index);
        aes_cm(&self.cipher_key, &iv, &mut out[12..]);
        if self.last_seq == 0x1_0000
            || guess_roc > self.roc
            || (guess_roc == self.roc && seq >= self.last_seq)
        {
            self.roc = guess_roc;
            self.last_seq = seq;
        }
        Some(out)
    }

    /// Protect an outbound RTCP packet (SRTCP, encrypted): append the 31-bit index (E=1) and tag.
    pub fn protect_rtcp(&mut self, rtcp: &[u8]) -> Vec<u8> {
        self.srtcp_index = self.srtcp_index.wrapping_add(1) & 0x7FFF_FFFF;
        let ssrc = u32::from_be_bytes([rtcp[4], rtcp[5], rtcp[6], rtcp[7]]);
        let mut out = rtcp.to_vec();
        let iv = self.iv(ssrc, self.srtcp_index as u64);
        aes_cm(&self.cipher_key, &iv, &mut out[8..]);
        out.extend_from_slice(&(self.srtcp_index | 0x8000_0000).to_be_bytes()); // E=1
        let tag = {
            let mut m = HmacSha1::new_from_slice(&self.auth_key).unwrap();
            m.update(&out);
            let full = m.finalize().into_bytes();
            let mut t = [0u8; TAG_LEN];
            t.copy_from_slice(&full[..TAG_LEN]);
            t
        };
        out.extend_from_slice(&tag);
        out
    }

    /// Unprotect an inbound SRTCP packet. None if authentication fails.
    pub fn unprotect_rtcp(&mut self, srtcp: &[u8]) -> Option<Vec<u8>> {
        if srtcp.len() < 8 + 4 + TAG_LEN {
            return None;
        }
        let tag_off = srtcp.len() - TAG_LEN;
        let idx_off = tag_off - 4;
        let recv_tag = &srtcp[tag_off..];
        let mut m = HmacSha1::new_from_slice(&self.auth_key).unwrap();
        m.update(&srtcp[..tag_off]);
        if &m.finalize().into_bytes()[..TAG_LEN] != recv_tag {
            return None;
        }
        let e_index = u32::from_be_bytes([
            srtcp[idx_off],
            srtcp[idx_off + 1],
            srtcp[idx_off + 2],
            srtcp[idx_off + 3],
        ]);
        let index = e_index & 0x7FFF_FFFF;
        let ssrc = u32::from_be_bytes([srtcp[4], srtcp[5], srtcp[6], srtcp[7]]);
        let mut out = srtcp[..idx_off].to_vec();
        if e_index & 0x8000_0000 != 0 {
            let iv = self.iv(ssrc, index as u64);
            aes_cm(&self.cipher_key, &iv, &mut out[8..]);
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn kdf_rfc3711_b3_vector() {
        let mut mk = [0u8; 16];
        mk.copy_from_slice(&hex("E1F97A0D3E018BE0D64FA32C06DE4139"));
        let mut ms = [0u8; 14];
        ms.copy_from_slice(&hex("0EC675AD498AFEEBB6960B3AABE6"));
        assert_eq!(
            kdf(&mk, &ms, 0, 16),
            hex("C61E7A93744F39EE10734AFE3FF7A087")
        ); // cipher key
        assert_eq!(kdf(&mk, &ms, 2, 14), hex("30CBBC08863D8C85D49DB34A9AE1")); // cipher salt
        assert_eq!(
            kdf(&mk, &ms, 1, 20),
            hex("CEBE321F6FF7716B6FD4AB49AF256A156D38BAA4")
        ); // auth key
    }

    #[test]
    fn rtp_protect_unprotect_roundtrip() {
        let key: Vec<u8> = (0..30).collect();
        let mut tx = Srtp::new(&key).unwrap();
        let mut rx = Srtp::new(&key).unwrap();
        // header seq=0x0102, ssrc=0x0A0B0C0D, payload 8 bytes
        let mut rtp = vec![0x80, 0x08, 0x01, 0x02, 0, 0, 0, 0, 0x0A, 0x0B, 0x0C, 0x0D];
        rtp.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        let prot = tx.protect(&rtp);
        assert_eq!(prot.len(), rtp.len() + TAG_LEN);
        assert_ne!(&prot[12..20], &rtp[12..20]); // payload encrypted
        assert_eq!(rx.unprotect(&prot).unwrap(), rtp);
        // a tampered packet fails authentication
        let mut bad = prot.clone();
        bad[14] ^= 1;
        assert!(rx.unprotect(&bad).is_none());
    }

    #[test]
    fn crypto_line_roundtrip() {
        let k = new_key();
        let line = crypto_line(&k);
        assert!(line.starts_with("1 AES_CM_128_HMAC_SHA1_80 inline:"));
        assert_eq!(parse_crypto(&line), Some(k));
        assert!(parse_crypto("1 AES_256_CM_HMAC_SHA1_80 inline:xxxx").is_none());
    }

    #[test]
    fn rtcp_protect_unprotect_roundtrip() {
        let key: Vec<u8> = (10..40).collect();
        let mut tx = Srtp::new(&key).unwrap();
        let mut rx = Srtp::new(&key).unwrap();
        // a PLI-like RTCP: V=2 PT=206 FMT=1, sender+media ssrc
        let rtcp = vec![0x81, 206, 0, 2, 0, 0, 0, 1, 0, 0, 0, 2];
        let prot = tx.protect_rtcp(&rtcp);
        assert_eq!(rx.unprotect_rtcp(&prot).unwrap(), rtcp);
    }
}
