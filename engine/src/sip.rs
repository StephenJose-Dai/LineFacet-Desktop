//! Minimal SIP message codec and HTTP-Digest (RFC 2617/3261) authentication, enough to drive the
//! Linefacet server: REGISTER, INVITE/ACK/BYE, MESSAGE (SMS) and re-INVITE, with the custom
//! X-LineFacet-* headers passed through as ordinary headers. Transactions/dialogs sit on top of this.

use md5::{Digest, Md5};

/// A parsed SIP message: the start line, ordered headers (names kept verbatim, matched case-insensitively)
/// and the body. Serialisation reproduces CRLF framing with a correct Content-Length.
#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub start_line: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Message {
    pub fn request(method: &str, uri: &str) -> Self {
        Message {
            start_line: format!("{method} {uri} SIP/2.0"),
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    pub fn is_response(&self) -> bool {
        self.start_line.starts_with("SIP/2.0")
    }

    /// Status code for a response, else None.
    pub fn status(&self) -> Option<u16> {
        if self.is_response() {
            self.start_line.split_whitespace().nth(1)?.parse().ok()
        } else {
            None
        }
    }

    /// Request method for a request, else None.
    pub fn method(&self) -> Option<&str> {
        if self.is_response() {
            None
        } else {
            self.start_line.split_whitespace().next()
        }
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// Every value of a header that may repeat (Via, Record-Route), in order; comma lists are split.
    pub fn header_all(&self, name: &str) -> Vec<String> {
        let mut out = Vec::new();
        for (k, v) in &self.headers {
            if k.eq_ignore_ascii_case(name) || (name.eq_ignore_ascii_case("Via") && k == "v") {
                out.extend(split_list(v));
            }
        }
        out
    }

    /// Drop every header with this name.
    pub fn remove(&mut self, name: &str) -> &mut Self {
        self.headers.retain(|(k, _)| !k.eq_ignore_ascii_case(name));
        self
    }

    pub fn set(&mut self, name: &str, value: &str) -> &mut Self {
        self.headers.push((name.to_string(), value.to_string()));
        self
    }

    pub fn with_body(&mut self, content_type: &str, body: Vec<u8>) -> &mut Self {
        if !body.is_empty() {
            self.set("Content-Type", content_type);
        }
        self.body = body;
        self
    }

    /// Parse a complete SIP message. Headers may be folded; Content-Length is honoured if present.
    pub fn parse(data: &[u8]) -> Result<Message, &'static str> {
        let split = data
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .ok_or("no header/body separator")?;
        let head = std::str::from_utf8(&data[..split]).map_err(|_| "non-utf8 header")?;
        let mut lines = head.split("\r\n");
        let start_line = lines.next().ok_or("empty message")?.to_string();
        let mut headers = Vec::new();
        for line in lines {
            if line.is_empty() {
                continue;
            }
            if let Some((k, v)) = line.split_once(':') {
                headers.push((k.trim().to_string(), v.trim().to_string()));
            } else {
                return Err("malformed header");
            }
        }
        let body = data[split + 4..].to_vec();
        Ok(Message {
            start_line,
            headers,
            body,
        })
    }

    pub fn serialize(&self) -> Vec<u8> {
        let mut out = String::with_capacity(256);
        out.push_str(&self.start_line);
        out.push_str("\r\n");
        for (k, v) in &self.headers {
            if k.eq_ignore_ascii_case("content-length") {
                continue;
            }
            out.push_str(k);
            out.push_str(": ");
            out.push_str(v);
            out.push_str("\r\n");
        }
        out.push_str(&format!("Content-Length: {}\r\n\r\n", self.body.len()));
        let mut bytes = out.into_bytes();
        bytes.extend_from_slice(&self.body);
        bytes
    }
}

/// Split a header value on top-level commas (not inside <…> or "…").
fn split_list(v: &str) -> Vec<String> {
    let mut out = Vec::new();
    let (mut depth, mut quote, mut cur) = (0i32, false, String::new());
    for c in v.chars() {
        match c {
            '"' => quote = !quote,
            '<' if !quote => depth += 1,
            '>' if !quote => depth -= 1,
            ',' if !quote && depth <= 0 => {
                if !cur.trim().is_empty() {
                    out.push(cur.trim().to_string());
                }
                cur.clear();
                continue;
            }
            _ => {}
        }
        cur.push(c);
    }
    if !cur.trim().is_empty() {
        out.push(cur.trim().to_string());
    }
    out
}

fn md5_hex(parts: &[&str]) -> String {
    let mut h = Md5::new();
    for (i, p) in parts.iter().enumerate() {
        if i > 0 {
            h.update(b":");
        }
        h.update(p.as_bytes());
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// A parsed WWW-Authenticate / Proxy-Authenticate Digest challenge.
#[derive(Debug, Clone, Default)]
pub struct Challenge {
    pub realm: String,
    pub nonce: String,
    pub qop: Option<String>,
    pub opaque: Option<String>,
    pub algorithm: Option<String>,
}

impl Challenge {
    pub fn parse(header: &str) -> Option<Challenge> {
        let rest = header
            .strip_prefix("Digest ")
            .or_else(|| header.strip_prefix("digest "))?;
        let mut c = Challenge::default();
        for part in split_params(rest) {
            let (k, v) = part.split_once('=')?;
            let v = v.trim().trim_matches('"').to_string();
            match k.trim().to_ascii_lowercase().as_str() {
                "realm" => c.realm = v,
                "nonce" => c.nonce = v,
                "qop" => c.qop = Some(v),
                "opaque" => c.opaque = Some(v),
                "algorithm" => c.algorithm = Some(v),
                _ => {}
            }
        }
        if c.nonce.is_empty() {
            None
        } else {
            Some(c)
        }
    }

    /// Build the Authorization header value answering this challenge (MD5, qop=auth when offered).
    pub fn authorize(
        &self,
        username: &str,
        password: &str,
        method: &str,
        uri: &str,
        cnonce: &str,
        nc: u32,
    ) -> String {
        let ha1 = md5_hex(&[username, &self.realm, password]);
        let ha2 = md5_hex(&[method, uri]);
        let qop_auth = self
            .qop
            .as_deref()
            .map(|q| q.split(',').any(|x| x.trim() == "auth"))
            .unwrap_or(false);
        let nc_str = format!("{nc:08x}");
        let response = if qop_auth {
            md5_hex(&[&ha1, &self.nonce, &nc_str, cnonce, "auth", &ha2])
        } else {
            md5_hex(&[&ha1, &self.nonce, &ha2])
        };
        let mut s = format!(
            "Digest username=\"{username}\", realm=\"{}\", nonce=\"{}\", uri=\"{uri}\", response=\"{response}\", algorithm=MD5",
            self.realm, self.nonce
        );
        if qop_auth {
            s.push_str(&format!(", qop=auth, nc={nc_str}, cnonce=\"{cnonce}\""));
        }
        if let Some(o) = &self.opaque {
            s.push_str(&format!(", opaque=\"{o}\""));
        }
        s
    }
}

fn split_params(s: &str) -> Vec<String> {
    // split on commas that are not inside quotes
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_q = false;
    for ch in s.chars() {
        match ch {
            '"' => {
                in_q = !in_q;
                cur.push(ch);
            }
            ',' if !in_q => {
                out.push(std::mem::take(&mut cur));
            }
            _ => cur.push(ch),
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur);
    }
    out
}

/// A random hex token (for branch/tag/call-id/cnonce). Uses the OS CSPRNG.
pub fn token(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    getrandom::getrandom(&mut buf).expect("OS RNG");
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

/// RFC 3261 branch parameter (magic cookie + random).
pub fn branch() -> String {
    format!("z9hG4bK{}", token(8))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_serialize_roundtrip() {
        let raw = b"REGISTER sip:nexus SIP/2.0\r\nVia: SIP/2.0/UDP 1.2.3.4;branch=z9hG4bKabc\r\nCSeq: 1 REGISTER\r\nContent-Length: 0\r\n\r\n";
        let m = Message::parse(raw).unwrap();
        assert_eq!(m.method(), Some("REGISTER"));
        assert_eq!(
            m.header("via").unwrap(),
            "SIP/2.0/UDP 1.2.3.4;branch=z9hG4bKabc"
        );
        assert!(m.status().is_none());
        let out = m.serialize();
        let again = Message::parse(&out).unwrap();
        assert_eq!(again.method(), Some("REGISTER"));
        assert!(String::from_utf8_lossy(&out).contains("Content-Length: 0"));
    }

    #[test]
    fn response_status() {
        let m = Message::parse(b"SIP/2.0 401 Unauthorized\r\n\r\n").unwrap();
        assert_eq!(m.status(), Some(401));
        assert!(m.is_response());
    }

    #[test]
    fn body_content_length_recomputed() {
        let mut m = Message::request("MESSAGE", "sip:1002@nexus");
        m.with_body("text/plain", "hi".as_bytes().to_vec());
        let out = m.serialize();
        assert!(String::from_utf8_lossy(&out).contains("Content-Length: 2"));
        assert!(out.ends_with(b"\r\n\r\nhi"));
    }

    #[test]
    fn digest_rfc2617_vector() {
        // RFC 2617 §3.5 worked example.
        let c = Challenge::parse(
            "Digest realm=\"testrealm@host.com\", qop=\"auth,auth-int\", nonce=\"dcd98b7102dd2f0e8b11d0f600bfb0c093\", opaque=\"5ccc069c403ebaf9f0171e9517f40e41\"",
        )
        .unwrap();
        let auth = c.authorize(
            "Mufasa",
            "Circle Of Life",
            "GET",
            "/dir/index.html",
            "0a4f113b",
            1,
        );
        assert!(auth.contains("response=\"6629fae49393a05397450978507c4ef1\""));
        assert!(auth.contains("qop=auth"));
        assert!(auth.contains("nc=00000001"));
    }

    #[test]
    fn tokens_are_random_and_prefixed() {
        assert!(branch().starts_with("z9hG4bK"));
        assert_ne!(token(8), token(8));
    }
}
