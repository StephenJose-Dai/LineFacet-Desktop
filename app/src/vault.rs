//! Secrets at rest (the saved SIP password, the voicemail token): AES-128-CTR + HMAC-SHA1 with a random
//! per-installation key in the user's data folder (`settings/key`, readable only by the user on Linux).
//! Like Android's Keystore use: the value cannot be read back from the settings file, and nothing secret is
//! ever written to the log. Format: base64(nonce16 || ciphertext || tag10), bound to a purpose label.

use aes::cipher::{KeyIvInit, StreamCipher};
use base64::{engine::general_purpose::STANDARD, Engine};
use hmac::{Hmac, Mac};

type Ctr = ctr::Ctr128BE<aes::Aes128>;

fn key() -> Option<[u8; 32]> {
    let path = crate::paths::sub("settings").join("key");
    if let Ok(b) = std::fs::read(&path) {
        if b.len() == 32 {
            let mut k = [0u8; 32];
            k.copy_from_slice(&b);
            return Some(k);
        }
    }
    let mut k = [0u8; 32];
    getrandom::getrandom(&mut k).ok()?;
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, k).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, &path).ok()?;
    Some(k)
}

fn tag(k: &[u8; 32], label: &str, data: &[u8]) -> [u8; 10] {
    let mut m = <Hmac<sha1::Sha1> as Mac>::new_from_slice(&k[16..]).expect("hmac key");
    m.update(label.as_bytes());
    m.update(&[0]);
    m.update(data);
    let full = m.finalize().into_bytes();
    let mut t = [0u8; 10];
    t.copy_from_slice(&full[..10]);
    t
}

/// Encrypt `text` for `label` ("" stays "").
pub fn seal(label: &str, text: &str) -> String {
    match key() {
        Some(k) if !text.is_empty() => seal_with(&k, label, text),
        _ => String::new(),
    }
}

fn seal_with(k: &[u8; 32], label: &str, text: &str) -> String {
    let mut nonce = [0u8; 16];
    if getrandom::getrandom(&mut nonce).is_err() {
        return String::new();
    }
    let mut body = text.as_bytes().to_vec();
    Ctr::new(k[..16].into(), &nonce.into()).apply_keystream(&mut body);
    let mut out = nonce.to_vec();
    out.extend_from_slice(&body);
    let t = tag(k, label, &out);
    out.extend_from_slice(&t);
    STANDARD.encode(out)
}

/// Decrypt what [`seal`] made; "" when missing, damaged or made on another installation.
pub fn open(label: &str, sealed: &str) -> String {
    if sealed.trim().is_empty() {
        return String::new();
    }
    key()
        .map(|k| open_with(&k, label, sealed))
        .unwrap_or_default()
}

fn open_with(k: &[u8; 32], label: &str, sealed: &str) -> String {
    let Ok(raw) = STANDARD.decode(sealed.trim()) else {
        return String::new();
    };
    if raw.len() < 27 {
        return String::new();
    }
    let (data, t) = raw.split_at(raw.len() - 10);
    if tag(k, label, data) != t {
        return String::new();
    }
    let mut nonce = [0u8; 16];
    nonce.copy_from_slice(&data[..16]);
    let mut body = data[16..].to_vec();
    Ctr::new(k[..16].into(), &nonce.into()).apply_keystream(&mut body);
    String::from_utf8(body).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_tamper() {
        let k = [7u8; 32];
        let s = seal_with(&k, "password", "pässwörd");
        assert!(!s.contains("pässwörd"));
        assert_eq!(open_with(&k, "password", &s), "pässwörd");
        assert_eq!(open_with(&k, "token", &s), "", "bound to its label");
        assert_eq!(
            open_with(&[8u8; 32], "password", &s),
            "",
            "another installation"
        );
        let mut b = STANDARD.decode(&s).unwrap();
        b[20] ^= 1;
        assert_eq!(open_with(&k, "password", &STANDARD.encode(b)), "");
    }
}
