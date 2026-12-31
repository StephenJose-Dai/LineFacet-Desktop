//! HTTP file-service client (Linefacet V26.12.273000+): uploads/downloads SMS attachments with HTTP
//! Digest auth (same credentials as SIP, reusing the engine's digest). Uploading also creates the
//! server's audit copy. Blocking (ureq); callers run it off the UI thread.

use linefacet_engine::messaging::{parse_info, FileInfo};
use linefacet_engine::sip::{token, Challenge};

pub struct FileClient {
    agent: ureq::Agent,
    base: String,
    user: String,
    pass: String,
    chal: Option<Challenge>,
    nc: u32,
}

fn percent(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

impl FileClient {
    pub fn new(base: String, user: String, pass: String) -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout(std::time::Duration::from_secs(130)) // large files are fetched from cold storage
            .build();
        FileClient {
            agent,
            base,
            user,
            pass,
            chal: None,
            nc: 0,
        }
    }

    fn auth(&mut self, method: &str, uri: &str) -> Option<String> {
        self.chal.as_ref().map(|c| {
            self.nc += 1;
            c.authorize(&self.user, &self.pass, method, uri, &token(6), self.nc)
        })
    }

    /// One request with Digest; on 401 it parses the challenge and retries once. Returns (status, body).
    pub fn request(
        &mut self,
        method: &str,
        uri: &str,
        body: Option<&[u8]>,
    ) -> Result<(u16, Vec<u8>), String> {
        for attempt in 0..2 {
            let url = format!("{}{}", self.base, uri);
            let mut req = self.agent.request(method, &url);
            if let Some(a) = self.auth(method, uri) {
                req = req.set("Authorization", &a);
            }
            if body.is_some() && uri.starts_with("/v1/settings") {
                req = req.set("Content-Type", "application/json");
            }
            let result = match body {
                Some(b) => req.send_bytes(b),
                None => req.call(),
            };
            match result {
                Ok(resp) => return Ok((resp.status(), read_body(resp))),
                Err(ureq::Error::Status(401, resp)) if attempt == 0 => {
                    // refresh the Digest challenge and retry
                    if let Some(c) = resp.header("WWW-Authenticate").and_then(Challenge::parse) {
                        self.chal = Some(c);
                        continue;
                    }
                    return Ok((401, read_body(resp)));
                }
                Err(ureq::Error::Status(code, resp)) => return Ok((code, read_body(resp))),
                Err(e) => return Err(e.to_string()),
            }
        }
        Err("auth retry exhausted".into())
    }

    /// Log in (a cheap GET) so the upload only transfers once.
    pub fn login(&mut self) -> bool {
        matches!(self.request("GET", "/v1/files/limits", None), Ok((200, _)))
    }

    /// Whether the peer number accepts file messages (`GET /v1/numbers/{n}` -> files:true).
    pub fn number_allows_files(&mut self, number: &str) -> bool {
        match self.request("GET", &format!("/v1/numbers/{}", percent(number)), None) {
            Ok((200, body)) => serde_json::from_slice::<serde_json::Value>(&body)
                .ok()
                .and_then(|v| v.get("files").and_then(|f| f.as_bool()))
                .unwrap_or(false),
            _ => false,
        }
    }

    /// Upload raw bytes; returns the file info (id etc.) on 201.
    pub fn upload(&mut self, name: &str, bytes: &[u8]) -> Result<FileInfo, String> {
        let uri = format!("/v1/files?name={}", percent(name));
        match self.request("POST", &uri, Some(bytes)) {
            Ok((201, body)) => parse_info(&String::from_utf8_lossy(&body))
                .ok_or_else(|| crate::i18n::tr("上传响应无法解析")),
            Ok((code, body)) => Err(http_err(code, &body)),
            Err(e) => Err(e),
        }
    }

    pub fn download(&mut self, id: &str) -> Result<Vec<u8>, String> {
        match self.request("GET", &format!("/v1/files/{}", percent(id)), None) {
            Ok((200, body)) => Ok(body),
            Ok((code, body)) => Err(http_err(code, &body)),
            Err(e) => Err(e),
        }
    }

    pub fn preview(&mut self, id: &str) -> Result<Vec<u8>, String> {
        match self.request("GET", &format!("/v1/files/{}/preview", percent(id)), None) {
            Ok((200, body)) => Ok(body),
            Ok((code, _)) => Err(format!("HTTP {code}")),
            Err(e) => Err(e),
        }
    }

    pub fn info(&mut self, id: &str) -> Option<FileInfo> {
        match self.request("GET", &format!("/v1/files/{}/info", percent(id)), None) {
            Ok((200, body)) => parse_info(&String::from_utf8_lossy(&body)),
            _ => None,
        }
    }
}

fn read_body(resp: ureq::Response) -> Vec<u8> {
    let mut v = Vec::new();
    let _ = std::io::Read::read_to_end(&mut resp.into_reader(), &mut v);
    v
}

/// "HTTP 413: <server message>" — the caller adds the localized action ("上传失败：").
fn http_err(code: u16, body: &[u8]) -> String {
    let m = err_msg(body);
    if m.is_empty() {
        format!("HTTP {code}")
    } else {
        format!("HTTP {code}: {}", crate::i18n::tr_dyn(&m))
    }
}

fn err_msg(body: &[u8]) -> String {
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(String::from))
        .unwrap_or_default()
}
