//! SDP for H.264 video, matching the Linefacet server (V26.12.272900+) and the Android client:
//! payload 96, Constrained Baseline (profile-level-id=42e01f;packetization-mode=1), b=AS:1500,
//! rtcp-fb nack pli / ccm fir, RTCP on its own port (never rtcp-mux), optional SDES SRTP that matches
//! the audio stream. A video port of 0 means "audio only". Media may be server-relayed, so the address
//! is not restricted to the LAN.

use std::net::Ipv4Addr;

pub const PT: u8 = 96;
pub const PROFILE: &str = "profile-level-id=42e01f;packetization-mode=1";

#[derive(Debug, Clone, PartialEq)]
pub struct VideoDesc {
    pub host: String,
    pub port: u16,
    pub rtcp_port: u16,
    pub secure: bool,
    pub crypto: Option<String>,
    pub direction: String,
    pub index: usize,
    pub disabled: bool,
}

/// Build an H.264 `m=video` section. `crypto` (the SDES line body after `a=crypto:`) switches to RTP/SAVP.
pub fn video_offer(
    host: &str,
    port: u16,
    crypto: Option<&str>,
    rtcp_port: Option<u16>,
    direction: &str,
) -> String {
    let proto = if crypto.is_some() {
        "RTP/SAVP"
    } else {
        "RTP/AVP"
    };
    let mut s = String::new();
    s.push_str(&format!("m=video {port} {proto} {PT}\r\n"));
    s.push_str(&format!("c=IN IP4 {host}\r\n"));
    s.push_str("b=AS:1500\r\n");
    s.push_str(&format!("a=rtpmap:{PT} H264/90000\r\n"));
    s.push_str(&format!("a=fmtp:{PT} {PROFILE}\r\n"));
    s.push_str(&format!("a=rtcp-fb:{PT} nack pli\r\n"));
    s.push_str(&format!("a=rtcp-fb:{PT} ccm fir\r\n"));
    if let Some(r) = rtcp_port {
        s.push_str(&format!("a=rtcp:{r}\r\n"));
    }
    if let Some(c) = crypto {
        s.push_str(&format!("a=crypto:{c}\r\n"));
    }
    s.push_str(&format!("a={direction}\r\n"));
    s
}

/// Build an `m=audio` section offering PCMA, PCMU and telephone-event (RFC 2833), matching the
/// Android client and server. `crypto` switches to RTP/SAVP with an SDES line.
pub fn audio_offer(
    host: &str,
    port: u16,
    crypto: Option<&str>,
    rtcp_port: Option<u16>,
    direction: &str,
) -> String {
    let proto = if crypto.is_some() {
        "RTP/SAVP"
    } else {
        "RTP/AVP"
    };
    let mut s = String::new();
    s.push_str(&format!("m=audio {port} {proto} 8 0 101\r\n"));
    s.push_str(&format!("c=IN IP4 {host}\r\n"));
    s.push_str("a=rtpmap:8 PCMA/8000\r\n");
    s.push_str("a=rtpmap:0 PCMU/8000\r\n");
    s.push_str("a=rtpmap:101 telephone-event/8000\r\n");
    s.push_str("a=fmtp:101 0-16\r\n");
    s.push_str("a=ptime:20\r\n");
    if let Some(r) = rtcp_port {
        s.push_str(&format!("a=rtcp:{r}\r\n"));
    }
    if let Some(c) = crypto {
        s.push_str(&format!("a=crypto:{c}\r\n"));
    }
    s.push_str(&format!("a={direction}\r\n"));
    s
}

/// A complete session-level SDP: origin/session lines then the audio offer and, when `video` is set,
/// the H.264 video offer (audio first, per the server spec).
pub fn session_offer(
    host: &str,
    audio_port: u16,
    video_port: Option<u16>,
    audio_crypto: Option<&str>,
    video_crypto: Option<&str>,
) -> String {
    let mut s = format!(
        "v=0\r\no=- {0} {0} IN IP4 {host}\r\ns=-\r\nc=IN IP4 {host}\r\nt=0 0\r\n",
        1
    );
    s.push_str(&audio_offer(
        host,
        audio_port,
        audio_crypto,
        Some(audio_port + 1),
        "sendrecv",
    ));
    if let Some(vp) = video_port {
        s.push_str(&video_offer(
            host,
            vp,
            video_crypto,
            Some(vp + 1),
            "sendrecv",
        ));
    }
    s
}

fn conn(lines: &[&str]) -> Option<String> {
    lines
        .iter()
        .find_map(|l| l.strip_prefix("c=IN IP4 ").map(|h| h.trim().to_string()))
}

fn direction_of(lines: &[&str]) -> Option<String> {
    for l in lines {
        if matches!(
            *l,
            "a=sendrecv" | "a=sendonly" | "a=recvonly" | "a=inactive"
        ) {
            return Some(l[2..].to_string());
        }
    }
    None
}

fn rtcp_port(lines: &[&str]) -> Option<u16> {
    for l in lines {
        if let Some(rest) = l.strip_prefix("a=rtcp:") {
            if let Some(tok) = rest.split_whitespace().next() {
                if let Ok(p) = tok.parse() {
                    return Some(p);
                }
            }
        }
    }
    None
}

/// Parse the peer's video description, or `None` if there is no usable H.264 video. A port of 0 yields
/// a `disabled` descriptor so the answer can keep the m-line order.
pub fn parse_video(sdp: &str) -> Option<VideoDesc> {
    let mut session: Vec<&str> = Vec::new();
    let mut sections: Vec<(Vec<&str>, Vec<&str>)> = Vec::new();
    for raw in sdp.lines() {
        let line = raw.trim();
        if let Some(m) = line.strip_prefix("m=") {
            sections.push((m.split_whitespace().collect(), Vec::new()));
        } else if let Some(last) = sections.last_mut() {
            last.1.push(line);
        } else {
            session.push(line);
        }
    }
    for (i, (fields, lines)) in sections.iter().enumerate() {
        if fields.first() != Some(&"video") {
            continue;
        }
        let port: u16 = fields.get(1)?.parse().ok()?;
        if port == 0 {
            return Some(VideoDesc {
                host: String::new(),
                port: 0,
                rtcp_port: 0,
                secure: false,
                crypto: None,
                direction: "inactive".into(),
                index: i,
                disabled: true,
            });
        }
        let proto = *fields.get(2)?;
        if proto != "RTP/AVP" && proto != "RTP/SAVP" {
            return None;
        }
        if !fields[3..].contains(&"96") {
            return None;
        }
        if !lines
            .iter()
            .any(|l| l.to_ascii_uppercase().starts_with("A=RTPMAP:96 H264/90000"))
        {
            return None;
        }
        let host = conn(lines).or_else(|| conn(&session))?;
        host.parse::<Ipv4Addr>().ok()?;
        let secure = proto == "RTP/SAVP";
        let crypto = if secure {
            lines
                .iter()
                .find_map(|l| l.strip_prefix("a=crypto:").map(|s| s.to_string()))
        } else {
            None
        };
        if secure && crypto.is_none() {
            return None;
        }
        return Some(VideoDesc {
            host,
            port,
            rtcp_port: rtcp_port(lines).unwrap_or(port + 1),
            secure,
            crypto,
            direction: direction_of(lines)
                .or_else(|| direction_of(&session))
                .unwrap_or_else(|| "sendrecv".into()),
            index: i,
            disabled: false,
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offer_contains_required_lines() {
        let o = video_offer("192.168.1.20", 40002, None, Some(40003), "sendrecv");
        assert!(o.contains("m=video 40002 RTP/AVP 96"));
        assert!(o.contains("a=fmtp:96 profile-level-id=42e01f;packetization-mode=1"));
        assert!(o.contains("a=rtcp-fb:96 nack pli"));
        assert!(o.contains("a=rtcp:40003"));
    }

    #[test]
    fn roundtrip_offer_parse() {
        let sdp = format!(
            "v=0\r\no=- 1 1 IN IP4 10.0.0.5\r\ns=-\r\nt=0 0\r\nm=audio 40000 RTP/AVP 8\r\nc=IN IP4 10.0.0.5\r\na=rtpmap:8 PCMA/8000\r\n{}",
            video_offer("10.0.0.5", 50000, None, None, "sendrecv")
        );
        let v = parse_video(&sdp).unwrap();
        assert_eq!(v.host, "10.0.0.5");
        assert_eq!(v.port, 50000);
        assert_eq!(v.rtcp_port, 50001);
        assert!(!v.secure && !v.disabled);
    }

    #[test]
    fn port_zero_is_disabled() {
        let sdp = "v=0\r\nm=video 0 RTP/AVP 96\r\nc=IN IP4 1.2.3.4\r\na=rtpmap:96 H264/90000\r\n";
        assert!(parse_video(sdp).unwrap().disabled);
    }

    #[test]
    fn non_h264_rejected() {
        let sdp =
            "v=0\r\nm=video 5000 RTP/AVP 26\r\nc=IN IP4 1.2.3.4\r\na=rtpmap:26 JPEG/90000\r\n";
        assert!(parse_video(sdp).is_none());
    }

    #[test]
    fn savp_requires_crypto() {
        let sdp =
            "v=0\r\nm=video 5000 RTP/SAVP 96\r\nc=IN IP4 1.2.3.4\r\na=rtpmap:96 H264/90000\r\n";
        assert!(parse_video(sdp).is_none());
        let ok = format!(
            "v=0\r\n{}",
            video_offer(
                "1.2.3.4",
                5000,
                Some("1 AES_CM_128_HMAC_SHA1_80 inline:abc"),
                None,
                "sendrecv"
            )
        );
        assert!(parse_video(&ok).unwrap().secure);
    }
}
