//! Transport-agnostic registration and call state machine. It consumes inbound SIP bytes and user
//! commands and returns [`Action`]s (bytes to send, state changes, media directives); the app layer
//! owns the UDP socket, timers, audio and video. Keeping this layer pure makes the whole call flow —
//! REGISTER with Digest, INVITE/200/ACK, re-auth on 401/407, BYE and MESSAGE — unit-testable.

use crate::conference::{self, Caps, Info, Upgrade};
use crate::messaging::{self, FileInfo, FileService, FILE_CONTENT_TYPE};
use crate::sdp;
use crate::sip::{branch, token, Challenge, Message};

#[derive(Debug, Clone)]
pub struct Account {
    pub user: String,
    pub pass: String,
    pub domain: String,
    pub server_host: String,
    pub server_port: u16,
    pub local_host: String,
    pub local_port: u16, // local SIP port (for Via/Contact)
    pub secure: bool,    // offer/accept SRTP (SDES); audio and video use the same mode
}

#[derive(Debug, Clone, PartialEq)]
pub struct MediaEndpoint {
    pub host: String,
    pub port: u16,
}

/// A negotiated media stream: where to send, and the SRTP keys (None = plain RTP).
#[derive(Debug, Clone, PartialEq)]
pub struct Stream {
    pub remote: MediaEndpoint,
    pub local_key: Option<[u8; 30]>,
    pub remote_key: Option<[u8; 30]>,
}

#[derive(Debug, PartialEq)]
pub enum Action {
    Send(Vec<u8>),
    Registered,
    RegisterFailed(u16),
    Ringing,
    Connected {
        audio: Stream,
        video: Option<Stream>,
    },
    Incoming {
        from: String,
        video: bool,
    },
    Ended(String),
    Sms {
        from: String,
        text: String,
    },
    File {
        from: String,
        info: FileInfo,
        message: String, // server message id, for de-duplication
    },
    /// REGISTER refused: this version is below the server's minimum. Stop re-registering.
    UpgradeRequired(Upgrade),
    /// INVITE refused with `403 Register First`: register again now (it brings the update prompt if needed).
    RegisterAgain,
    /// The current or ringing call is a server-mixed conference.
    Conference(Info),
    /// Member-list MESSAGE body (JSON, already answered 200). Never an SMS.
    ConferenceRoster(String),
    /// A conference control MESSAGE was refused (text for the user).
    ConferenceRefused(String),
}

// local_audio/local_video/incoming are read by the media layer (socket binding, direction) as it is wired.
#[allow(dead_code)]
struct Dialog {
    call_id: String,
    from_tag: String,
    to_tag: String,
    remote_target: String,
    cseq: u32,
    local_audio: u16,
    local_video: Option<u16>,
    incoming: bool,
    peer_uri: String, // the other side's URI for To/From (the Contact may be a conference id)
    conference: bool, // conference INVITE (we asked for the member list)
}

pub struct Engine {
    acct: Account,
    cseq: u32,
    reg_call_id: String,
    reg_from_tag: String,
    registered: bool,
    // last request we might have to re-send with Digest auth (method, uri, message, is_proxy)
    auth_retry: Option<Message>,
    challenge_tried: bool,
    call: Option<Dialog>,
    pending_invite: Option<Message>, // inbound INVITE awaiting answer/decline
    audio_key: Option<[u8; 30]>,     // our SRTP key for the current call's audio (secure accounts)
    video_key: Option<[u8; 30]>,
    file_service: Option<FileService>, // from the REGISTER 200 OK X-LineFacet-Files header
    accept_video_port: Option<u16>, // local video port to accept a peer's mid-call add-video on (None = decline)
    device_info: String, // X-Device-Info on every REGISTER (os=…; app=… for the minimum-version check)
    conference_caps: Option<Caps>, // from the REGISTER 200 OK X-LineFacet-Conference header
    control_call_id: Option<String>, // the conference control MESSAGE awaiting its answer
}

impl Engine {
    pub fn new(acct: Account) -> Self {
        Engine {
            acct,
            cseq: 0,
            reg_call_id: token(12),
            reg_from_tag: token(6),
            registered: false,
            auth_retry: None,
            challenge_tried: false,
            call: None,
            pending_invite: None,
            audio_key: None,
            video_key: None,
            file_service: None,
            accept_video_port: None,
            device_info: String::new(),
            conference_caps: None,
            control_call_id: None,
        }
    }

    /// `X-Device-Info` for REGISTER, e.g. `os=Linux; app=0.6.0`. No semicolons inside values, ≤128 chars each.
    pub fn set_device_info(&mut self, info: &str) {
        self.device_info = info.chars().filter(|c| !c.is_control()).take(400).collect();
    }

    /// Conferences offered by the server (None = hide the conference buttons).
    pub fn conference_caps(&self) -> Option<Caps> {
        self.conference_caps.clone()
    }

    /// Conference control (invite/mute/remove/end) as a MESSAGE to `sip:<id>@domain`, Digest-authenticated
    /// like SMS. None when the id is not valid.
    pub fn conference_control(&mut self, id: &str, body: &str) -> Option<Vec<u8>> {
        if !conference::valid_id(id) {
            return None;
        }
        let uri = format!("sip:{}@{}", id, self.acct.domain);
        let call_id = token(12);
        let mut m = self.base("MESSAGE", &uri, &call_id, &token(6), &format!("<{uri}>"));
        m.with_body(conference::CONTENT_TYPE, body.as_bytes().to_vec());
        self.control_call_id = Some(call_id);
        self.challenge_tried = false;
        let bytes = m.serialize();
        self.auth_retry = Some(m);
        Some(bytes)
    }

    /// Set the local video port to accept a peer's mid-call add-video on (None declines, keeping audio).
    pub fn set_accept_video_port(&mut self, port: Option<u16>) {
        self.accept_video_port = port;
    }

    /// The file service advertised at registration, if file messaging is enabled for this account.
    pub fn file_service(&self) -> Option<FileService> {
        self.file_service.clone()
    }

    /// Build a SIP MESSAGE referencing an already-uploaded file (`Content-Type` + `{"id":…}` body).
    pub fn send_file(&mut self, target_user: &str, id: &str) -> Vec<u8> {
        let uri = format!("sip:{}@{}", target_user, self.acct.domain);
        let mut m = self.base("MESSAGE", &uri, &token(12), &token(6), &format!("<{uri}>"));
        m.with_body(
            FILE_CONTENT_TYPE,
            messaging::file_message_body(id).into_bytes(),
        );
        m.serialize()
    }

    /// Build the SDP body for the current call's offer/answer, generating SRTP keys when the account is
    /// secure and remembering them for the media layer.
    fn make_offer(&mut self, video: Option<u16>) -> Vec<u8> {
        let (ac, vc);
        if self.acct.secure {
            let ak = crate::srtp::new_key();
            self.audio_key = Some(ak);
            ac = Some(crate::srtp::crypto_line(&ak));
            if video.is_some() {
                let vk = crate::srtp::new_key();
                self.video_key = Some(vk);
                vc = Some(crate::srtp::crypto_line(&vk));
            } else {
                self.video_key = None;
                vc = None;
            }
        } else {
            self.audio_key = None;
            self.video_key = None;
            ac = None;
            vc = None;
        }
        sdp::session_offer(
            &self.acct.local_host,
            self.acct.local_port_media(),
            video,
            ac.as_deref(),
            vc.as_deref(),
        )
        .into_bytes()
    }

    /// Re-offer for an in-dialog re-INVITE (add/drop video). Keeps the existing audio SRTP key so audio is
    /// not rekeyed; only (re)generates the video key when adding secure video.
    /// `keep_video_line`: when there is no video, still emit `m=video 0` (instead of omitting the line) so a
    /// re-INVITE that removes/declines video keeps the m-line count the peer expects.
    fn reoffer(&mut self, video: Option<u16>, keep_video_line: bool) -> Vec<u8> {
        let ac = self.audio_key.map(|ak| crate::srtp::crypto_line(&ak));
        let vc = if self.acct.secure && video.is_some() {
            let vk = crate::srtp::new_key();
            self.video_key = Some(vk);
            Some(crate::srtp::crypto_line(&vk))
        } else {
            self.video_key = None;
            None
        };
        let mut sdp = sdp::session_offer(
            &self.acct.local_host,
            self.acct.local_port_media(),
            video,
            ac.as_deref(),
            vc.as_deref(),
        );
        if video.is_none() && keep_video_line {
            sdp.push_str(&format!("m=video 0 RTP/AVP {}\r\n", sdp::PT));
        }
        sdp.into_bytes()
    }

    /// In-dialog re-INVITE that re-offers media within the current call.
    fn reinvite(&mut self, video: Option<u16>, keep_video_line: bool) -> Option<Vec<u8>> {
        let (call_id, from_tag, to_tag, remote_target) = {
            let d = self.call.as_ref()?;
            if d.to_tag.is_empty() {
                return None; // not yet established
            }
            (
                d.call_id.clone(),
                d.from_tag.clone(),
                d.to_tag.clone(),
                d.remote_target.clone(),
            )
        };
        let body = self.reoffer(video, keep_video_line);
        let mut m = self.base(
            "INVITE",
            &remote_target,
            &call_id,
            &from_tag,
            &format!("<{remote_target}>;tag={to_tag}"),
        );
        m.with_body("application/sdp", body);
        self.challenge_tried = false;
        if let Some(d) = self.call.as_mut() {
            d.cseq = self.cseq;
            d.local_video = video;
        }
        let bytes = m.serialize();
        self.auth_retry = Some(m);
        Some(bytes)
    }

    /// Upgrade a voice call to video mid-call (re-INVITE). `video_port` is the local video RTP port.
    pub fn add_video(&mut self, video_port: u16) -> Option<Vec<u8>> {
        let d = self.call.as_ref()?;
        if d.to_tag.is_empty() || d.local_video.is_some() {
            return None;
        }
        self.reinvite(Some(video_port), false)
    }

    /// Downgrade a video call back to voice mid-call (re-INVITE with video removed).
    pub fn drop_video(&mut self) -> Option<Vec<u8>> {
        let d = self.call.as_ref()?;
        if d.to_tag.is_empty() || d.local_video.is_none() {
            return None;
        }
        self.reinvite(None, true)
    }

    fn aor(&self) -> String {
        format!("sip:{}@{}", self.acct.user, self.acct.domain)
    }
    fn contact(&self) -> String {
        format!(
            "<sip:{}@{}:{}>",
            self.acct.user, self.acct.local_host, self.acct.local_port
        )
    }
    fn via(&self) -> String {
        format!(
            "SIP/2.0/UDP {}:{};branch={};rport",
            self.acct.local_host,
            self.acct.local_port,
            branch()
        )
    }

    fn base(
        &mut self,
        method: &str,
        uri: &str,
        call_id: &str,
        from_tag: &str,
        to: &str,
    ) -> Message {
        self.cseq += 1;
        let mut m = Message::request(method, uri);
        m.set("Via", &self.via())
            .set("Max-Forwards", "70")
            .set("From", &format!("<{}>;tag={}", self.aor(), from_tag))
            .set("To", to)
            .set("Call-ID", call_id)
            .set("CSeq", &format!("{} {}", self.cseq, method))
            .set("Contact", &self.contact())
            .set("User-Agent", "LineFacet-Desktop");
        m
    }

    /// Build a REGISTER (call again after a 401 is handled automatically in `on_sip`).
    pub fn register(&mut self) -> Vec<u8> {
        self.challenge_tried = false;
        let aor = self.aor();
        let mut m = self.base(
            "REGISTER",
            &format!("sip:{}", self.acct.domain),
            &self.reg_call_id.clone(),
            &self.reg_from_tag.clone(),
            &format!("<{aor}>"),
        );
        m.set("Expires", "120");
        if !self.device_info.is_empty() {
            m.set("X-Device-Info", &self.device_info.clone());
        }
        let bytes = m.serialize();
        self.auth_retry = Some(m);
        bytes
    }

    /// Place an outbound call; `video` is the local video RTP port when calling with video.
    /// With conferences on, an extension call (incl. a fixed room like 9001, or a rejoin to meet-…) asks for
    /// the member list too; outside numbers never do.
    pub fn invite(&mut self, target_user: &str, video: Option<u16>) -> Vec<u8> {
        let ask = self.conference_caps.is_some()
            && (conference::is_extension(target_user) || target_user.starts_with("meet-"));
        self.invite_with(target_user, video, ask)
    }

    /// Start a conference: one INVITE to `1202*1203*…` (the server calls everyone and mixes).
    pub fn invite_conference(&mut self, target: &str, video: Option<u16>) -> Vec<u8> {
        self.invite_with(target, video, true)
    }

    fn invite_with(&mut self, target_user: &str, video: Option<u16>, conference: bool) -> Vec<u8> {
        let uri = format!("sip:{}@{}", target_user, self.acct.domain);
        let call_id = token(12);
        let from_tag = token(6);
        let body = self.make_offer(video);
        let mut m = self.base("INVITE", &uri, &call_id, &from_tag, &format!("<{uri}>"));
        if conference {
            m.set("X-LineFacet-Conference", "1");
        }
        m.with_body("application/sdp", body);
        self.challenge_tried = false;
        self.call = Some(Dialog {
            call_id,
            from_tag,
            to_tag: String::new(),
            remote_target: uri.clone(),
            cseq: self.cseq,
            local_audio: self.acct.local_port_media(),
            local_video: video,
            incoming: false,
            peer_uri: uri,
            conference,
        });
        let bytes = m.serialize();
        self.auth_retry = Some(m);
        bytes
    }

    pub fn sms(&mut self, target_user: &str, text: &str) -> Vec<u8> {
        let uri = format!("sip:{}@{}", target_user, self.acct.domain);
        let mut m = self.base("MESSAGE", &uri, &token(12), &token(6), &format!("<{uri}>"));
        m.with_body("text/plain", text.as_bytes().to_vec());
        m.serialize()
    }

    pub fn hangup(&mut self) -> Option<Vec<u8>> {
        let d = self.call.take()?;
        if d.to_tag.is_empty() {
            // Not answered yet: CANCEL the INVITE (same Via branch, CSeq number, To without tag).
            let inv = self.auth_retry.as_ref().filter(|m| {
                m.method() == Some("INVITE") && m.header("Call-ID") == Some(d.call_id.as_str())
            })?;
            let num = inv.header("CSeq")?.split_whitespace().next()?.to_string();
            let mut m = Message::request("CANCEL", inv.start_line.split_whitespace().nth(1)?);
            for h in ["Via", "From", "To", "Call-ID"] {
                m.set(h, inv.header(h)?);
            }
            m.set("Max-Forwards", "70")
                .set("CSeq", &format!("{num} CANCEL"));
            return Some(m.serialize());
        }
        self.cseq += 1;
        let mut m = Message::request("BYE", &d.remote_target);
        m.set("Via", &self.via())
            .set("Max-Forwards", "70")
            .set("From", &format!("<{}>;tag={}", self.aor(), d.from_tag))
            .set("To", &format!("<{}>;tag={}", d.peer_uri, d.to_tag))
            .set("Call-ID", &d.call_id)
            .set("CSeq", &format!("{} BYE", self.cseq));
        Some(m.serialize())
    }

    /// Answer the pending inbound call (200 OK + SDP). `video` is the local video RTP port, if accepting video.
    pub fn answer(&mut self, video: Option<u16>) -> Option<Vec<u8>> {
        let req = self.pending_invite.take()?;
        let our_tag = token(6);
        let mut m = self.reply(&req, 200, "OK");
        if let Some(h) = m
            .headers
            .iter_mut()
            .find(|(k, _)| k.eq_ignore_ascii_case("To"))
        {
            if !h.1.contains("tag=") {
                h.1.push_str(&format!(";tag={our_tag}"));
            }
        }
        m.set("Contact", &self.contact());
        // A conference invitation: ask for the member list in our 200.
        let conference = req.header("X-LineFacet-Conference").is_some();
        if conference {
            m.set("X-LineFacet-Conference", "1");
        }
        let body = self.make_offer(video);
        m.with_body("application/sdp", body);
        let remote_target = req
            .header("Contact")
            .map(|c| c.trim_matches(['<', '>']).to_string())
            .unwrap_or_else(|| uri_in(req.header("From").unwrap_or("")));
        self.call = Some(Dialog {
            call_id: req.header("Call-ID").unwrap_or("").to_string(),
            from_tag: our_tag,
            to_tag: param(req.header("From").unwrap_or(""), "tag").unwrap_or_default(),
            remote_target,
            cseq: 0,
            local_audio: self.acct.local_port_media(),
            local_video: video,
            incoming: true,
            peer_uri: uri_in(req.header("From").unwrap_or("")),
            conference,
        });
        Some(m.serialize())
    }

    /// Decline the pending inbound call (603).
    pub fn decline(&mut self) -> Option<Vec<u8>> {
        let req = self.pending_invite.take()?;
        Some(self.reply(&req, 603, "Decline").serialize())
    }

    fn reply(&self, req: &Message, code: u16, reason: &str) -> Message {
        let mut m = Message {
            start_line: format!("SIP/2.0 {code} {reason}"),
            headers: Vec::new(),
            body: Vec::new(),
        };
        for h in ["Via", "From", "To", "Call-ID", "CSeq"] {
            if let Some(v) = req.header(h) {
                m.set(h, v);
            }
        }
        m
    }

    pub fn on_sip(&mut self, data: &[u8]) -> Vec<Action> {
        let Ok(msg) = Message::parse(data) else {
            return vec![];
        };
        if msg.is_response() {
            self.on_response(&msg)
        } else {
            self.on_request(&msg)
        }
    }

    fn on_response(&mut self, msg: &Message) -> Vec<Action> {
        let cseq = msg.header("CSeq").unwrap_or("");
        let method = cseq.split_whitespace().nth(1).unwrap_or("");
        let code = msg.status().unwrap_or(0);
        // Digest re-auth for the request we just sent.
        if (code == 401 || code == 407) && !self.challenge_tried {
            if let Some(mut retry) = self.auth_retry.take() {
                let hdr = msg
                    .header("WWW-Authenticate")
                    .or_else(|| msg.header("Proxy-Authenticate"));
                if let Some(ch) = hdr.and_then(Challenge::parse) {
                    self.challenge_tried = true;
                    let uri = retry
                        .start_line
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("")
                        .to_string();
                    let m = retry.method().unwrap_or("").to_string();
                    let auth =
                        ch.authorize(&self.acct.user, &self.acct.pass, &m, &uri, &token(6), 1);
                    // new transaction: bump CSeq and Via branch, keep Call-ID/From-tag
                    self.cseq += 1;
                    retry.headers.retain(|(k, _)| {
                        !k.eq_ignore_ascii_case("CSeq") && !k.eq_ignore_ascii_case("Via")
                    });
                    retry
                        .set("Via", &self.via())
                        .set("CSeq", &format!("{} {}", self.cseq, m));
                    let field = if code == 407 {
                        "Proxy-Authorization"
                    } else {
                        "Authorization"
                    };
                    retry.set(field, &auth);
                    let bytes = retry.serialize();
                    self.auth_retry = Some(retry);
                    return vec![Action::Send(bytes)];
                }
            }
        }
        match method {
            "REGISTER" => {
                if (200..300).contains(&code) {
                    self.registered = true;
                    self.file_service =
                        msg.header("X-LineFacet-Files").and_then(FileService::parse);
                    self.conference_caps =
                        conference::parse_caps(msg.header("X-LineFacet-Conference"));
                    vec![Action::Registered]
                } else if let Some(u) = (code == 403)
                    .then(|| conference::parse_upgrade(msg.header("X-LineFacet-Upgrade")))
                    .flatten()
                {
                    // Below the minimum version: not a password problem, and not to be retried by itself.
                    self.registered = false;
                    vec![Action::UpgradeRequired(u)]
                } else if code >= 400 {
                    vec![Action::RegisterFailed(code)]
                } else {
                    vec![]
                }
            }
            "INVITE" => {
                if (180..200).contains(&code) {
                    vec![Action::Ringing]
                } else if (200..300).contains(&code) {
                    let mut acts = vec![];
                    let to_tag = param(msg.header("To").unwrap_or(""), "tag").unwrap_or_default();
                    if let Some(d) = self.call.as_mut() {
                        d.to_tag = to_tag;
                        if let Some(c) = msg.header("Contact") {
                            d.remote_target = c.trim_matches(['<', '>']).to_string();
                        }
                    }
                    acts.push(self.ack_action(msg));
                    acts.push(self.connected_from_sdp(&msg.body));
                    if let Some(info) = conference::parse_info(msg.header("X-LineFacet-Conference"))
                    {
                        acts.push(Action::Conference(info));
                    }
                    acts
                } else if code >= 300 {
                    let asked = self.call.take().map(|d| d.conference).unwrap_or(false);
                    let reason = reason_of(msg);
                    // A final non-2xx answer is ACKed inside the INVITE transaction, or the server resends it.
                    let mut acts: Vec<Action> = self.non2xx_ack(msg).into_iter().collect();
                    if code == 487 {
                        acts.push(Action::Ended("已取消".into()));
                        return acts;
                    }
                    if code == 403 && reason.to_ascii_lowercase().contains("register first") {
                        acts.push(Action::RegisterAgain);
                    }
                    let why =
                        conference::failure(code, &reason, msg.header("Warning").unwrap_or(""))
                            .filter(|_| {
                                asked || reason.to_ascii_lowercase().contains("conference")
                            });
                    acts.push(Action::Ended(match why {
                        Some(t) => format!("{t}（SIP {code}）"),
                        None => format!("呼叫失败 {code}"),
                    }));
                    acts
                } else {
                    vec![]
                }
            }
            "MESSAGE" => {
                let ours = self.control_call_id.is_some()
                    && msg.header("Call-ID") == self.control_call_id.as_deref();
                if !ours || code < 200 {
                    return vec![];
                }
                self.control_call_id = None;
                if code < 300 {
                    return vec![]; // 202: the result shows in the next member list
                }
                let text = conference::failure(code, &reason_of(msg), "")
                    .unwrap_or_else(|| format!("会议操作失败（SIP {code}）"));
                vec![Action::ConferenceRefused(text)]
            }
            _ => vec![],
        }
    }

    /// ACK for a 3xx–6xx INVITE answer: same request URI, Via branch and CSeq number as the INVITE,
    /// To from the answer (with its tag).
    fn non2xx_ack(&self, resp: &Message) -> Option<Action> {
        let inv = self.auth_retry.as_ref().filter(|m| {
            m.method() == Some("INVITE") && m.header("Call-ID") == resp.header("Call-ID")
        })?;
        let num = inv.header("CSeq")?.split_whitespace().next()?.to_string();
        let mut m = Message::request("ACK", inv.start_line.split_whitespace().nth(1)?);
        m.set("Via", inv.header("Via")?)
            .set("Max-Forwards", "70")
            .set("From", inv.header("From")?)
            .set("To", resp.header("To").or_else(|| inv.header("To"))?)
            .set("Call-ID", inv.header("Call-ID")?)
            .set("CSeq", &format!("{num} ACK"));
        Some(Action::Send(m.serialize()))
    }

    fn ack_action(&mut self, resp: &Message) -> Action {
        let d = self.call.as_ref().unwrap();
        let mut m = Message::request("ACK", &d.remote_target);
        m.set("Via", &self.via())
            .set("Max-Forwards", "70")
            .set("From", &format!("<{}>;tag={}", self.aor(), d.from_tag))
            .set("To", resp.header("To").unwrap_or(""))
            .set("Call-ID", &d.call_id)
            .set("CSeq", &format!("{} ACK", d.cseq));
        Action::Send(m.serialize())
    }

    fn connected_from_sdp(&self, body: &[u8]) -> Action {
        let sdp = String::from_utf8_lossy(body);
        let endpoint = parse_audio(&sdp).unwrap_or(MediaEndpoint {
            host: self.acct.server_host.clone(),
            port: 0,
        });
        let audio = Stream {
            remote: endpoint,
            local_key: self.audio_key,
            remote_key: audio_crypto(&sdp).and_then(|l| crate::srtp::parse_crypto(&l)),
        };
        let video = sdp::parse_video(&sdp).and_then(|v| {
            if v.disabled {
                None
            } else {
                Some(Stream {
                    remote: MediaEndpoint {
                        host: v.host,
                        port: v.port,
                    },
                    local_key: self.video_key,
                    remote_key: v.crypto.and_then(|l| crate::srtp::parse_crypto(&l)),
                })
            }
        });
        Action::Connected { audio, video }
    }

    /// Answer an in-dialog re-INVITE: reply 200 OK keeping our current media, and re-emit Connected so the
    /// media layer follows the new state (e.g. the peer dropped video). Accepting a peer-added video stream
    /// here would need a freshly bound local video port, which the app owns, so that case stays audio for now.
    fn handle_reinvite(&mut self, msg: &Message) -> Vec<Action> {
        // Mirror the peer's offer: keep video only if the peer still offers active video AND we already have
        // a local video port. (Accepting a peer-ADDED video would need a freshly bound port the app owns, so
        // that case stays audio for now; a dropped video section stops our video.)
        let peer_video = sdp::parse_video(&String::from_utf8_lossy(&msg.body))
            .map(|v| !v.disabled)
            .unwrap_or(false);
        let local_video = self.call.as_ref().and_then(|d| d.local_video);
        // Keep our video if we already had it; accept a newly added one on the accept port; otherwise stay audio.
        let keep = if !peer_video {
            None
        } else if local_video.is_some() {
            local_video
        } else {
            self.accept_video_port
        };
        if let Some(d) = self.call.as_mut() {
            d.local_video = keep;
        }
        let body = self.reoffer(keep, true);
        let our_tag = self
            .call
            .as_ref()
            .map(|d| d.from_tag.clone())
            .unwrap_or_default();
        let mut m = self.reply(msg, 200, "OK");
        if let Some(h) = m
            .headers
            .iter_mut()
            .find(|(k, _)| k.eq_ignore_ascii_case("To"))
        {
            if !h.1.contains("tag=") {
                h.1.push_str(&format!(";tag={our_tag}"));
            }
        }
        m.set("Contact", &self.contact());
        m.with_body("application/sdp", body);
        let mut acts = vec![Action::Send(m.serialize())];
        let mut connected = self.connected_from_sdp(&msg.body);
        if keep.is_none() {
            if let Action::Connected { video, .. } = &mut connected {
                *video = None;
            }
        }
        acts.push(connected);
        acts
    }

    fn on_request(&mut self, msg: &Message) -> Vec<Action> {
        let method = msg.method().unwrap_or("");
        match method {
            "INVITE" => {
                // In-dialog re-INVITE (same Call-ID as the established call): renegotiate media in place,
                // don't ring again as if it were a fresh call.
                let in_dialog = self
                    .call
                    .as_ref()
                    .map(|d| {
                        !d.to_tag.is_empty() && Some(d.call_id.as_str()) == msg.header("Call-ID")
                    })
                    .unwrap_or(false);
                if in_dialog {
                    return self.handle_reinvite(msg);
                }
                self.pending_invite = Some(msg.clone());
                let from = display_from(msg.header("From").unwrap_or(""));
                let video = sdp::parse_video(&String::from_utf8_lossy(&msg.body))
                    .map(|v| !v.disabled)
                    .unwrap_or(false);
                let mut acts = vec![Action::Send(self.reply(msg, 180, "Ringing").serialize())];
                acts.push(Action::Incoming { from, video });
                // "1201 邀请您参加会议": the invitation carries the conference id, owner and members.
                if let Some(info) = conference::parse_info(msg.header("X-LineFacet-Conference")) {
                    acts.push(Action::Conference(info));
                }
                acts
            }
            "BYE" => {
                self.call = None;
                vec![
                    Action::Send(self.reply(msg, 200, "OK").serialize()),
                    Action::Ended("对方挂断".into()),
                ]
            }
            "CANCEL" => {
                self.pending_invite = None;
                vec![
                    Action::Send(self.reply(msg, 200, "OK").serialize()),
                    Action::Ended("对方取消".into()),
                ]
            }
            "MESSAGE" => {
                let from = display_from(msg.header("From").unwrap_or(""));
                let ctype = msg
                    .header("Content-Type")
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let ok = Action::Send(self.reply(msg, 200, "OK").serialize()); // reply 200 at once
                if ctype.starts_with(conference::CONTENT_TYPE) {
                    // Member list: answered 200 first, then shown as members — never as a text message.
                    let body = String::from_utf8_lossy(&msg.body).to_string();
                    return vec![ok, Action::ConferenceRoster(body)];
                }
                if ctype.starts_with(FILE_CONTENT_TYPE) {
                    match messaging::parse_incoming(&String::from_utf8_lossy(&msg.body)) {
                        Some((info, message)) => vec![
                            ok,
                            Action::File {
                                from,
                                info,
                                message,
                            },
                        ],
                        None => vec![ok],
                    }
                } else {
                    let text = String::from_utf8_lossy(&msg.body).to_string();
                    vec![ok, Action::Sms { from, text }]
                }
            }
            "OPTIONS" => vec![Action::Send(self.reply(msg, 200, "OK").serialize())],
            _ => vec![],
        }
    }
}

impl Account {
    /// Media (RTP) base port. Kept distinct from the SIP port; the app may override per call.
    pub fn local_port_media(&self) -> u16 {
        40000
    }
}

/// Reason phrase of a response status line ("SIP/2.0 403 Extensions Only" → "Extensions Only").
fn reason_of(msg: &Message) -> String {
    msg.start_line
        .splitn(3, ' ')
        .nth(2)
        .unwrap_or("")
        .to_string()
}

fn param(header: &str, name: &str) -> Option<String> {
    for p in header.split(';').skip(1) {
        if let Some((k, v)) = p.split_once('=') {
            if k.trim() == name {
                return Some(v.trim().to_string());
            }
        }
    }
    None
}

fn uri_in(header: &str) -> String {
    let s = header.find("sip:").unwrap_or(0);
    let e = header[s..]
        .find(['>', ';', ' '])
        .map(|x| s + x)
        .unwrap_or(header.len());
    header[s..e].to_string()
}

fn display_from(header: &str) -> String {
    // sip:1001@domain out of "Display" <sip:1001@domain>;tag=...
    let start = header.find("sip:").unwrap_or(0);
    let end = header[start..]
        .find(['>', ';', ' '])
        .map(|e| start + e)
        .unwrap_or(header.len());
    header[start..end]
        .trim_start_matches("sip:")
        .split('@')
        .next()
        .unwrap_or("")
        .to_string()
}

/// The `a=crypto:` line body inside the first audio media section, if any.
fn audio_crypto(sdp: &str) -> Option<String> {
    let mut in_audio = false;
    for line in sdp.lines() {
        let l = line.trim();
        if let Some(m) = l.strip_prefix("m=") {
            in_audio = m.starts_with("audio");
        } else if in_audio {
            if let Some(c) = l.strip_prefix("a=crypto:") {
                return Some(c.to_string());
            }
        }
    }
    None
}

fn parse_audio(sdp: &str) -> Option<MediaEndpoint> {
    let mut host = None;
    for line in sdp.lines() {
        let l = line.trim();
        if let Some(h) = l.strip_prefix("c=IN IP4 ") {
            host.get_or_insert(h.trim().to_string());
        }
        if let Some(m) = l.strip_prefix("m=audio ") {
            let port: u16 = m.split_whitespace().next()?.parse().ok()?;
            // a media-level c= after the m=audio line wins
            let mhost = sdp
                .lines()
                .skip_while(|x| !x.trim().starts_with("m=audio"))
                .find_map(|x| {
                    x.trim()
                        .strip_prefix("c=IN IP4 ")
                        .map(|h| h.trim().to_string())
                });
            return Some(MediaEndpoint {
                host: mhost.or(host)?,
                port,
            });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn acct() -> Account {
        Account {
            user: "1001".into(),
            pass: "secret".into(),
            domain: "NexusLink".into(),
            server_host: "192.168.1.9".into(),
            server_port: 5060,
            local_host: "192.168.1.20".into(),
            local_port: 5080,
            secure: false,
        }
    }

    #[test]
    fn register_digest_flow() {
        let mut e = Engine::new(acct());
        let reg = e.register();
        let r = Message::parse(&reg).unwrap();
        assert_eq!(r.method(), Some("REGISTER"));
        assert!(r.header("Authorization").is_none());
        // server challenges
        let chal = b"SIP/2.0 401 Unauthorized\r\nCSeq: 1 REGISTER\r\nWWW-Authenticate: Digest realm=\"NexusLink\", nonce=\"abc123\", qop=\"auth\"\r\n\r\n";
        let acts = e.on_sip(chal);
        let Action::Send(bytes) = &acts[0] else {
            panic!("expected resend");
        };
        let authed = Message::parse(bytes).unwrap();
        let a = authed.header("Authorization").expect("auth header");
        assert!(a.contains("response=\""));
        assert!(a.contains("realm=\"NexusLink\""));
        assert!(authed.header("CSeq").unwrap().starts_with("2 REGISTER"));
        // server accepts
        let ok = b"SIP/2.0 200 OK\r\nCSeq: 2 REGISTER\r\n\r\n";
        assert_eq!(e.on_sip(ok), vec![Action::Registered]);
    }

    #[test]
    fn invite_offers_audio_and_video() {
        let mut e = Engine::new(acct());
        let inv = e.invite("1002", Some(40002));
        let m = Message::parse(&inv).unwrap();
        assert_eq!(m.method(), Some("INVITE"));
        let body = String::from_utf8_lossy(&m.body);
        assert!(body.contains("m=audio 40000 RTP/AVP 8 0 101"));
        assert!(body.contains("m=video 40002 RTP/AVP 96"));
        assert!(body.contains("profile-level-id=42e01f"));
    }

    #[test]
    fn inbound_invite_rings_then_connects_answer() {
        let mut e = Engine::new(acct());
        let invite = b"INVITE sip:1001@NexusLink SIP/2.0\r\nVia: SIP/2.0/UDP s;branch=z9hG4bKx\r\nFrom: <sip:1002@NexusLink>;tag=t2\r\nTo: <sip:1001@NexusLink>\r\nCall-ID: c1\r\nCSeq: 1 INVITE\r\nContent-Type: application/sdp\r\n\r\nv=0\r\nm=audio 7000 RTP/AVP 8\r\nc=IN IP4 192.168.1.30\r\na=rtpmap:8 PCMA/8000\r\n";
        let acts = e.on_sip(invite);
        assert!(matches!(&acts[0], Action::Send(_))); // 180 Ringing
        assert_eq!(
            acts[1],
            Action::Incoming {
                from: "1002".into(),
                video: false
            }
        );
    }

    #[test]
    fn inbound_message_is_sms() {
        let mut e = Engine::new(acct());
        let mut msg = b"MESSAGE sip:1001@NexusLink SIP/2.0\r\nFrom: <sip:1002@NexusLink>;tag=t\r\nTo: <sip:1001@NexusLink>\r\nCall-ID: m1\r\nCSeq: 1 MESSAGE\r\nContent-Type: text/plain\r\n\r\n".to_vec();
        msg.extend_from_slice("你好".as_bytes());
        let acts = e.on_sip(&msg);
        assert!(matches!(&acts[0], Action::Send(_)));
        assert_eq!(
            acts[1],
            Action::Sms {
                from: "1002".into(),
                text: "你好".into()
            }
        );
    }
}
