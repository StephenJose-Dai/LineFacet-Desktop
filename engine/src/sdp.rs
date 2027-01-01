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

/// One `m=` section of a peer's SDP, as written.
#[derive(Debug, Clone, PartialEq)]
pub struct Section {
    pub kind: String,
    pub port: u16,
    pub proto: String,
    pub fmts: Vec<String>,
    pub lines: Vec<String>,
}

/// Split an SDP into its session-level lines and its media sections (in order).
pub fn sections(sdp: &str) -> (Vec<String>, Vec<Section>) {
    let mut session = Vec::new();
    let mut out: Vec<Section> = Vec::new();
    for raw in sdp.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(m) = line.strip_prefix("m=") {
            let f: Vec<&str> = m.split_whitespace().collect();
            out.push(Section {
                kind: f.first().unwrap_or(&"").to_string(),
                port: f
                    .get(1)
                    .and_then(|p| p.split('/').next()?.parse().ok())
                    .unwrap_or(0),
                proto: f.get(2).unwrap_or(&"RTP/AVP").to_string(),
                fmts: f.iter().skip(3).map(|x| x.to_string()).collect(),
                lines: Vec::new(),
            });
        } else if let Some(last) = out.last_mut() {
            last.lines.push(line.to_string());
        } else {
            session.push(line.to_string());
        }
    }
    (session, out)
}

/// The peer's audio stream as we will use it: address, the one codec we answer with (8 = A-law, 0 = µ-law),
/// telephone-event, SRTP and direction.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioOffer {
    pub host: String,
    pub port: u16,
    pub rtcp_port: u16,
    pub pt: u8,
    pub dtmf_pt: Option<u8>,
    pub secure: bool,
    /// The peer's `a=crypto:` body (secure only).
    pub crypto: Option<String>,
    pub direction: String,
    pub index: usize,
}

fn rtpmap_pt(lines: &[String], codec: &str) -> Option<u8> {
    lines.iter().find_map(|l| {
        let r = l.strip_prefix("a=rtpmap:")?;
        let (pt, enc) = r.split_once(' ')?;
        enc.to_ascii_uppercase()
            .starts_with(codec)
            .then(|| pt.trim().parse().ok())
            .flatten()
    })
}

/// Parse the first audio section. Picks the first of the offered payloads that is G.711 (static 8/0 or an
/// rtpmap PCMA/PCMU). None = nothing we can talk (the caller answers 488).
pub fn parse_audio_offer(sdp: &str) -> Option<AudioOffer> {
    let (session, secs) = sections(sdp);
    let (index, sec) = secs.iter().enumerate().find(|(_, s)| s.kind == "audio")?;
    if sec.port == 0 || (sec.proto != "RTP/AVP" && sec.proto != "RTP/SAVP") {
        return None;
    }
    let pcma = rtpmap_pt(&sec.lines, "PCMA/8000");
    let pcmu = rtpmap_pt(&sec.lines, "PCMU/8000");
    let pt = sec
        .fmts
        .iter()
        .filter_map(|f| f.parse::<u8>().ok())
        .find(|p| {
            let mapped = sec
                .lines
                .iter()
                .any(|l| l.starts_with(&format!("a=rtpmap:{p} ")));
            (!mapped && (*p == 8 || *p == 0)) || Some(*p) == pcma || Some(*p) == pcmu
        })?;
    // the media layer encodes by static number: a dynamic PCMA/PCMU number is mapped to it
    let pt = if Some(pt) == pcmu || pt == 0 { 0 } else { 8 };
    let dtmf_pt = rtpmap_pt(&sec.lines, "TELEPHONE-EVENT/8000")
        .filter(|p| sec.fmts.iter().any(|f| f == &p.to_string()));
    let lines: Vec<&str> = sec.lines.iter().map(|s| s.as_str()).collect();
    let sess: Vec<&str> = session.iter().map(|s| s.as_str()).collect();
    let host = conn(&lines).or_else(|| conn(&sess))?;
    // (0.0.0.0 is the old way to put a call on hold: accepted, the media layer just won't send)
    host.parse::<Ipv4Addr>().ok()?;
    let secure = sec.proto == "RTP/SAVP";
    let crypto = if secure {
        let c = sec.lines.iter().find_map(|l| {
            let b = l.strip_prefix("a=crypto:")?;
            crate::srtp::parse_crypto(b).map(|_| b.to_string())
        });
        Some(c?)
    } else {
        None
    };
    Some(AudioOffer {
        host,
        port: sec.port,
        rtcp_port: rtcp_port(&lines).unwrap_or(sec.port.saturating_add(1)),
        pt,
        dtmf_pt,
        secure,
        crypto,
        direction: direction_of(&lines)
            .or_else(|| direction_of(&sess))
            .unwrap_or_else(|| "sendrecv".into()),
        index,
    })
}

/// Whether the side that wrote `direction` sends media.
pub fn sends(direction: &str) -> bool {
    !matches!(direction, "recvonly" | "inactive")
}

/// Whether the side that wrote `direction` receives media.
pub fn receives(direction: &str) -> bool {
    !matches!(direction, "sendonly" | "inactive")
}

/// Our video direction in an answer: we send only when we want to and the peer receives; we receive
/// whatever the peer sends. Each side decides about its own camera.
pub fn video_answer_direction(peer: &str, we_send: bool) -> &'static str {
    match (we_send && receives(peer), sends(peer)) {
        (true, true) => "sendrecv",
        (true, false) => "sendonly",
        (false, true) => "recvonly",
        (false, false) => "inactive",
    }
}

/// The direction we answer with: the mirror of the peer's.
pub fn answer_direction(offer: &str) -> &'static str {
    match offer {
        "sendonly" => "recvonly",
        "recvonly" => "sendonly",
        "inactive" => "inactive",
        _ => "sendrecv",
    }
}

/// Our audio section for an answer: exactly the one chosen codec (+ telephone-event when offered).
pub fn audio_answer(
    host: &str,
    port: u16,
    offer: &AudioOffer,
    crypto: Option<&str>,
    direction: &str,
) -> String {
    let proto = if offer.secure { "RTP/SAVP" } else { "RTP/AVP" };
    let mut fmts = offer.pt.to_string();
    if let Some(d) = offer.dtmf_pt {
        fmts.push_str(&format!(" {d}"));
    }
    let mut s = format!("m=audio {port} {proto} {fmts}\r\nc=IN IP4 {host}\r\n");
    s.push_str(&format!(
        "a=rtpmap:{} {}/8000\r\n",
        offer.pt,
        if offer.pt == 0 { "PCMU" } else { "PCMA" }
    ));
    if let Some(d) = offer.dtmf_pt {
        s.push_str(&format!(
            "a=rtpmap:{d} telephone-event/8000\r\na=fmtp:{d} 0-16\r\n"
        ));
    }
    s.push_str("a=ptime:20\r\n");
    s.push_str(&format!("a=rtcp:{}\r\n", port + 1));
    if let Some(c) = crypto {
        s.push_str(&format!("a=crypto:{c}\r\n"));
    }
    s.push_str(&format!("a={direction}\r\n"));
    s
}

/// A complete answer that mirrors the offer section by section (same count and order, as RFC 3264 and the
/// server require): our audio, our video when `video` is given and the peer offered usable H.264, and
/// `port 0` for everything else. `audio_crypto`/`video_crypto` are our SDES lines (secure offers only).
pub fn build_answer(
    offer_sdp: &str,
    host: &str,
    audio_port: u16,
    audio: &AudioOffer,
    audio_crypto: Option<&str>,
    video: Option<(u16, Option<&str>, bool)>,
    session_version: u32,
) -> String {
    let (_, secs) = sections(offer_sdp);
    let peer_video = parse_video(offer_sdp).filter(|v| !v.disabled);
    let mut s = format!(
        "v=0\r\no=- 1 {session_version} IN IP4 {host}\r\ns=-\r\nc=IN IP4 {host}\r\nt=0 0\r\n"
    );
    for (i, sec) in secs.iter().enumerate() {
        if i == audio.index {
            s.push_str(&audio_answer(
                host,
                audio_port,
                audio,
                audio_crypto,
                answer_direction(&audio.direction),
            ));
            continue;
        }
        match (&peer_video, video) {
            (Some(v), Some((vp, crypto, we_send))) if sec.kind == "video" && v.index == i => {
                s.push_str(&video_offer(
                    host,
                    vp,
                    crypto,
                    Some(vp + 1),
                    video_answer_direction(&v.direction, we_send),
                ));
            }
            _ => {
                let fmt = sec.fmts.first().map(|f| f.as_str()).unwrap_or("0");
                s.push_str(&format!("m={} 0 {} {fmt}\r\n", sec.kind, sec.proto));
            }
        }
    }
    s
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

    #[test]
    fn answer_mirrors_offer() {
        let offer = "v=0\r\no=- 1 1 IN IP4 10.0.0.9\r\ns=-\r\nc=IN IP4 10.0.0.9\r\nt=0 0\r\n\
m=audio 7078 RTP/SAVP 0 8 101\r\na=rtpmap:0 PCMU/8000\r\na=rtpmap:8 PCMA/8000\r\na=rtpmap:101 telephone-event/8000\r\n\
a=crypto:1 AES_CM_128_HMAC_SHA1_80 inline:AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwd\r\na=sendrecv\r\n\
m=video 9078 RTP/SAVP 96\r\na=rtpmap:96 H264/90000\r\na=crypto:1 AES_CM_128_HMAC_SHA1_80 inline:AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwd\r\n";
        let a = parse_audio_offer(offer).unwrap();
        assert_eq!(
            (a.pt, a.dtmf_pt, a.secure, a.port),
            (0, Some(101), true, 7078)
        );
        // video declined: the answer still has two m-lines, the second at port 0
        let ans = build_answer(offer, "10.0.0.5", 40000, &a, Some("1 X inline:Y"), None, 1);
        assert!(ans.contains("m=audio 40000 RTP/SAVP 0 101\r\n"));
        assert!(ans.contains("m=video 0 RTP/SAVP 96\r\n"));
        assert_eq!(ans.matches("m=").count(), 2);
        assert!(ans.contains("a=crypto:1 X inline:Y"));
        // video accepted
        let ans = build_answer(
            offer,
            "10.0.0.5",
            40000,
            &a,
            None,
            Some((40002, None, true)),
            1,
        );
        assert!(ans.contains("m=video 40002 RTP/AVP 96"));
    }

    #[test]
    fn plain_offer_and_hold() {
        let offer = "v=0\r\nc=IN IP4 10.0.0.9\r\nm=audio 7078 RTP/AVP 8\r\na=sendonly\r\n";
        let a = parse_audio_offer(offer).unwrap();
        assert_eq!(
            (a.pt, a.secure, a.direction.as_str()),
            (8, false, "sendonly")
        );
        let ans = build_answer(offer, "10.0.0.5", 40000, &a, None, None, 2);
        assert!(ans.contains("a=recvonly"));
        assert!(parse_audio_offer("v=0\r\nc=IN IP4 1.2.3.4\r\nm=audio 5 RTP/AVP 9\r\n").is_none());
    }
}
