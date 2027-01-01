//! Rich messaging (Linefacet server V26.12.273000+): file attachments (image/audio/video/file) and
//! stickers over the HTTP file service, plus the gate for the rich SMS controls. Emoji are ordinary
//! Unicode text sent as `text/plain;charset=utf-8` and need nothing here.
//!
//! Flow: the file service is discovered from the REGISTER 200 OK header `X-LineFacet-Files`; the client
//! logs in with HTTP Digest (same credentials as SIP), uploads the raw bytes to `POST /v1/files`, then
//! sends a SIP MESSAGE with `Content-Type: application/vnd.linefacet.file+json` and body `{"id":"…"}`.
//! The receiver gets the file info JSON (plus a `message` id), replies 200 OK at once, shows the preview
//! and downloads the original on demand. Rich controls are shown only when `GET /v1/numbers/{n}` reports
//! `files:true` (extension peer). The server keeps every file for audit.

use serde::Deserialize;

/// SIP Content-Type for a file message.
pub const FILE_CONTENT_TYPE: &str = "application/vnd.linefacet.file+json";

/// The HTTP file service advertised in the REGISTER 200 OK: `http;port=8769;max=104857600`.
#[derive(Debug, Clone, PartialEq)]
pub struct FileService {
    pub scheme: String, // "http" / "https"
    pub port: u16,
    pub max_bytes: u64,
}

impl FileService {
    pub fn parse(h: &str) -> Option<FileService> {
        let mut parts = h.split(';').map(str::trim);
        let scheme = parts.next()?.to_string();
        if scheme != "http" && scheme != "https" {
            return None;
        }
        let mut port = None;
        let mut max_bytes = 0u64;
        for p in parts {
            if let Some((k, v)) = p.split_once('=') {
                match k.trim() {
                    "port" => port = v.trim().parse().ok(),
                    "max" => max_bytes = v.trim().parse().unwrap_or(0),
                    _ => {} // ignore unknown params
                }
            }
        }
        Some(FileService {
            scheme,
            port: port?,
            max_bytes,
        })
    }

    /// Base URL using the SIP server host the client registered to.
    pub fn base_url(&self, server_host: &str) -> String {
        format!("{}://{}:{}", self.scheme, server_host, self.port)
    }
}

/// File metadata returned by the service (upload 201 / `/info`) and carried in an incoming file message.
#[derive(Debug, Clone, PartialEq, Deserialize, Default)]
pub struct FileInfo {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub kind: String, // image / audio / video / file
    #[serde(default)]
    pub mime: String,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub sha256: String,
    #[serde(default)]
    pub preview: bool,
    #[serde(default)]
    pub state: String, // original / compact / gone
    #[serde(default)]
    pub width: u32,
    #[serde(default)]
    pub height: u32,
    #[serde(default)]
    pub duration: Option<u32>,
    /// a voice message (server doc 文件短信 §2): shown as voice, without the file name
    #[serde(default)]
    pub voice: bool,
    /// when it was sent (unix seconds), in received file messages
    #[serde(default)]
    pub time: u64,
}

/// The SIP MESSAGE body to send a file: `{"id":"…"}`.
pub fn file_message_body(id: &str) -> String {
    serde_json::json!({ "id": id }).to_string()
}

/// A voice message (server doc 文件短信 §2): `{"id":"…","voice":true}`; the receiver shows it as voice.
pub fn voice_message_body(id: &str) -> String {
    serde_json::json!({ "id": id, "voice": true }).to_string()
}

#[derive(Deserialize)]
struct Incoming {
    #[serde(flatten)]
    info: FileInfo,
    message: String,
}

/// Parse an incoming file-message body into (file info, server message id for de-duplication).
pub fn parse_incoming(body: &str) -> Option<(FileInfo, String)> {
    let inc: Incoming = serde_json::from_str(body).ok()?;
    if inc.info.id.is_empty() || inc.message.is_empty() {
        return None;
    }
    Some((inc.info, inc.message))
}

/// Parse the JSON returned by an upload (201) or `/v1/files/{id}/info`.
pub fn parse_info(body: &str) -> Option<FileInfo> {
    serde_json::from_str(body).ok()
}

/// Fallback heuristic for an instant UI pre-gate before `/v1/numbers/{n}` answers: a short all-digit
/// number looks like an extension. The authoritative gate is the numbers API (`files:true`).
pub fn looks_like_extension(peer: &str) -> bool {
    let user = peer
        .trim_start_matches("sips:")
        .trim_start_matches("sip:")
        .split('@')
        .next()
        .unwrap_or("");
    !user.is_empty() && user.len() <= 7 && user.bytes().all(|b| b.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_service_parse() {
        let s = FileService::parse("http;port=8769;max=104857600;future=x").unwrap();
        assert_eq!(
            (s.scheme.as_str(), s.port, s.max_bytes),
            ("http", 8769, 104857600)
        );
        assert_eq!(s.base_url("192.168.1.9"), "http://192.168.1.9:8769");
        assert!(FileService::parse("ftp;port=1").is_none());
    }

    #[test]
    fn file_message_body_is_json() {
        assert_eq!(file_message_body("abc123"), r#"{"id":"abc123"}"#);
    }

    #[test]
    fn incoming_file_parse() {
        let body = r#"{"v":1,"id":"ff00","name":"假期.jpg","kind":"image","mime":"image/jpeg","size":2718281,"sha256":"aa","preview":true,"state":"original","width":4032,"height":3024,"message":"m-9","time":1798383168}"#;
        let (info, msg) = parse_incoming(body).unwrap();
        assert_eq!(msg, "m-9");
        assert_eq!(info.kind, "image");
        assert_eq!(info.width, 4032);
        assert!(info.preview);
        assert!(parse_incoming(r#"{"id":"x"}"#).is_none()); // no message id
    }

    #[test]
    fn upload_info_parse() {
        let body = r#"{"v":1,"id":"a","name":"c.mp4","kind":"video","mime":"video/mp4","size":10,"sha256":"b","preview":true,"state":"original","duration":12}"#;
        let info = parse_info(body).unwrap();
        assert_eq!(info.kind, "video");
        assert_eq!(info.duration, Some(12));
    }

    #[test]
    fn extension_heuristic() {
        assert!(looks_like_extension("1202"));
        assert!(looks_like_extension("sip:1001@NexusLink"));
        assert!(!looks_like_extension("13800138000"));
    }
}
