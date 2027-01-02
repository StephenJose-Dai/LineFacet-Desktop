//! Registration, calls and messages: the SIP state machine of the desktop client, written to behave on
//! the wire like the Android client against the Linefacet server.
//!
//! * Client transactions: every request we send (REGISTER, INVITE, MESSAGE, BYE, CANCEL, INFO, re-INVITE)
//!   is tracked by Call-ID + CSeq. A 401/407 is answered once with Digest credentials *for that request*,
//!   UDP retransmission follows RFC 3261 timers (T1 = 500 ms, T2 = 4 s, 32 s timeout), and the result goes
//!   back to the app (a message that never got its 200 is reported as failed, not silently dropped).
//! * Server side: replies copy every Via and Record-Route; one To-tag per call; a 200 to an INVITE is
//!   resent until the ACK comes; CANCEL gets 200 *and* 487 for the INVITE; a second call while busy gets
//!   486; retransmitted requests get the cached answer instead of a second ringing or a duplicate SMS.
//! * SDP answers mirror the offer (same m-lines in the same order, one codec, the offer's RTP/AVP or
//!   RTP/SAVP, unused streams at port 0).
//!
//! Time comes in through [`Engine::tick`]; nothing here touches sockets or clocks, so it is unit-tested.

use std::collections::VecDeque;

use crate::conference::{self, Caps, Info, Upgrade};
use crate::messaging::{self, FileInfo, FileService, FILE_CONTENT_TYPE};
use crate::sdp::{self, AudioOffer};
use crate::sip::{branch, token, Challenge, Message};

const T1: u64 = 500;
const T2: u64 = 4_000;
/// Group messages (server doc 群组短信; docs/群组短信-客户端实现.md).
pub const GROUP_CONTENT_TYPE: &str = "application/vnd.linefacet.group+json";
/// Live location sharing (docs/server/实时位置共享.md): start / update / stop, never a text message.
pub const LOCATION_CONTENT_TYPE: &str = "application/vnd.linefacet.location+json";
/// 未读、已读与离线消息 (server V27.01.011100, docs/server/未读已读与离线消息.md): status notices from the server
/// and our `{"op":"read"|"cancel"|"state",…}` to `sip:messages@server`.
pub const STATUS_CONTENT_TYPE: &str = "application/vnd.linefacet.status+json";

/// The id every side computes for a message: SHA-256(Call-ID + NUL + sender extension), first 32 hex digits.
pub fn message_id(call_id: &str, sender: &str) -> String {
    use sha2::{Digest, Sha256};
    let d = Sha256::digest(format!("{call_id}\0{sender}").as_bytes());
    d.iter().take(16).map(|b| format!("{b:02x}")).collect()
}

/// The state the server gives a message we sent: `X-LineFacet-State` ("" = this server does not report it) and
/// whether a device of the other side reports reads (`X-LineFacet-Receipt: 1`).
fn message_state(msg: &Message) -> (String, bool) {
    (
        msg.header("X-LineFacet-State")
            .map(|h| h.trim().to_ascii_lowercase())
            .unwrap_or_default(),
        msg.header("X-LineFacet-Receipt")
            .map(|h| h.trim() == "1")
            .unwrap_or(false),
    )
}
const TIMEOUT: u64 = 32_000; // 64·T1
/// How long the user has to answer the peer's video request (server doc: no choice in 45 s = declined).
const VIDEO_ASK: u64 = 45_000;
/// How long we wait for the other side after its 180 to our video request (doc: at least 45 s).
const VIDEO_WAIT: u64 = 60_000;
const RING_LIMIT: u64 = 180_000; // an INVITE that only rang this long is given up
const MAX_TX: usize = 64;
const MAX_SEEN: usize = 64;
pub const AUDIO_PORT: u16 = 40000;

#[derive(Debug, Clone)]
pub struct Account {
    pub user: String,
    pub pass: String,
    pub domain: String,
    pub server_host: String,
    pub server_port: u16,
    /// Our address as the server sees the route to it (never 0.0.0.0: it goes into Via, Contact and SDP).
    pub local_host: String,
    pub local_port: u16,
    /// Offer SRTP (SDES) on our own calls. Incoming calls are answered in whichever mode the caller offers.
    pub secure: bool,
}

impl Account {
    /// Media (RTP) base port. Kept distinct from the SIP port.
    pub fn local_port_media(&self) -> u16 {
        AUDIO_PORT
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct MediaEndpoint {
    pub host: String,
    pub port: u16,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Stream {
    pub remote: MediaEndpoint,
    pub local_key: Option<[u8; 30]>,
    pub remote_key: Option<[u8; 30]>,
    /// Audio codec: 8 = A-law, 0 = µ-law (96 for video).
    pub pt: u8,
    /// telephone-event payload (audio only).
    pub dtmf_pt: Option<u8>,
    /// False while the call is on hold (either side): keep receiving, send nothing. For video: false while
    /// our camera is off (we did not open it, closed it, or declined the other side's request).
    pub send: bool,
    /// Video: the other side sends its picture (it opened its camera). Always true for audio.
    pub recv: bool,
}

#[derive(Debug, PartialEq)]
pub enum Action {
    Send(Vec<u8>),
    Registered,
    Unregistered,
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
    /// A text message. `outgoing`: a copy of a message this extension sent from another of its devices
    /// (`from` is then the recipient). `at`: the original time of a message delivered late
    /// (`X-LineFacet-Time`). `id`: From + Call-ID, the same on every device, for de-duplication.
    Sms {
        from: String,
        text: String,
        outgoing: bool,
        at: Option<u64>,
        id: String,
        /// the message id (SHA-256 of Call-ID and sender), named in status notices
        mid: String,
        /// of a copy of our own message: the server's state and receipt flag ("" = not reported)
        state: String,
        receipt: bool,
    },
    File {
        from: String,
        info: FileInfo,
        message: String, // server message id, for de-duplication
        /// the message id named in status notices (the server's `message`; for our own copies from the Call-ID)
        mid: String,
        /// a copy of a file we sent from another device: the recipient
        to: Option<String>,
        state: String,
        receipt: bool,
    },
    /// The server signed this device out or refused it (403 `X-LineFacet-Devices`, or a session MESSAGE):
    /// stop renewing, show the text, sign in again only when the user asks.
    DeviceLimit(String),
    /// A group message from sip:group-<id>@server (docs/群组短信-客户端实现.md), already answered 200. `sent`: a copy of one we sent from
    /// another of our devices. `at`: X-LineFacet-Time.
    Group {
        from: String,
        body: String,
        sent: bool,
        at: Option<u64>,
    },
    /// A status notice from the server (read / expired / unsupported / cancelled), already answered 200.
    /// `from` sent the messages, `to` received them.
    Status {
        state: String,
        from: String,
        to: String,
        ids: Vec<String>,
    },
    /// The REGISTER 200 says whether this server keeps offline messages and reports 未读/已读 (`X-LineFacet-Status: 1`).
    MessageStatus(bool),
    /// A live location update (JSON) from an extension, already answered 200.
    Location {
        from: String,
        body: String,
    },
    /// Another device of this extension is in a call (`device` "" = unknown) or no longer is. While active,
    /// calls are dialled only to emergency numbers; messages keep working.
    OtherDeviceCall {
        active: bool,
        device: String,
    },
    /// The ringing call was answered (`answered`) or declined on another device: not a missed call.
    /// Followed by `Ended` with the text.
    Elsewhere {
        answered: bool,
        device: String,
    },
    /// Our call was not connected: the code and whether the other side had rung (for the spoken prompt,
    /// like Android's `outcome()`). Followed by `Ended` with the text.
    Failed {
        code: u16,
        rang: bool,
    },
    /// Every REGISTER 200: the server's settings version (`X-LineFacet-Settings: rev=N`) and the heads of
    /// contacts/calls/messages (`X-LineFacet-Sync: contacts=12;calls=340;messages=1288`); None = not offered.
    /// docs/server/设置同步.md, 联系人通话记录短信同步.md.
    SyncHeads {
        settings_rev: Option<u64>,
        sync: Option<String>,
    },
    /// A result from sip:settings@ (`settings`) or a change notice from sip:sync@, already answered 200.
    SyncNotice {
        settings: bool,
        body: String,
    },
    /// A call refused by the user's rules (603 + blacklist, without ringing).
    BlockedCall {
        from: String,
        why: String,
    },
    /// A message put aside by the user's rules (answered 200, not shown as a new message).
    BlockedSms {
        from: String,
        text: String,
        why: String,
    },
    /// Final answer to a message we sent (id from [`Engine::sms`] / [`Engine::send_file`]); 2xx = delivered
    /// to the server. 408 = no answer at all.
    MessageResult {
        id: String,
        code: u16,
        /// `X-LineFacet-State` / `X-LineFacet-Receipt` of the answer ("" / false when absent)
        state: String,
        receipt: bool,
    },
    /// Answer to a group action sent to `sip:groups@server` (server doc 群组短信): status and JSON body.
    /// 408 with an empty body = no answer.
    GroupAnswer {
        id: String,
        code: u16,
        body: String,
    },
    /// `X-LineFacet-Groups` from the REGISTER 200 (`v=1;text=5000;recall=2;create=all`); None = no groups.
    GroupsCaps(Option<String>),
    UpgradeRequired(Upgrade),
    RegisterAgain,
    Conference(Info),
    ConferenceRoster(String),
    ConferenceRefused(String),
    /// Our hold / resume was accepted (true = on hold).
    Held(bool),
    /// A re-INVITE of ours (video, hold) was refused; the call goes on as before.
    ReinviteRefused(u16),
    /// The peer or server asked for a new video keyframe (SIP INFO picture_fast_update).
    KeyframeRequest,
    /// The peer asks to turn the call into a video call; answer with `answer_video` (declined after 25 s).
    VideoRequest,
    /// The peer's video request is over without an answer from us: withdrawn (CANCEL → 487) or 45 s passed.
    VideoAskEnded,
    /// Our video request reached the other side (180): "等待对方同意".
    VideoWaiting,
}

#[derive(Debug, Clone, PartialEq)]
enum Purpose {
    Register { expires: u32 },
    Invite,
    ReInvite(Change),
    Message(String),
    GroupOp(String),
    Control,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Change {
    AddVideo,
    DropVideo,
    Hold(bool),
}

struct ClientTx {
    msg: Message,
    bytes: Vec<u8>,
    call_id: String,
    method: String,
    cseq: u32,
    authed: bool,
    provisional: bool,
    next_at: u64,
    interval: u64,
    deadline: u64,
    purpose: Purpose,
    cancel_pending: bool,
}

struct Dialog {
    call_id: String,
    local_hdr: String,  // From of our requests (with our tag)
    remote_hdr: String, // To of our requests (with their tag once known)
    remote_tag: String,
    remote_target: String,
    route: Vec<String>,
    local_video: Option<u16>,
    conference: bool,
    confirmed: bool,
    /// The ACK we sent for the 2xx (resent when the 2xx is retransmitted).
    ack: Option<Vec<u8>>,
    has_video_line: bool,
    held: bool,
    audio: Option<Stream>,
    sdp_version: u32,
    rang: bool,
    /// We send our camera's picture. Each side decides only about its own camera: the other side's
    /// picture reaches us only when it agreed (accepted our request or opened its video itself).
    video_send: bool,
    /// The other side sends its picture (from its last SDP).
    remote_video_send: bool,
}

struct Pending {
    req: Message,
    tag: String,
    ringing: Vec<u8>,
    offer: AudioOffer,
    since: u64,
}

/// Our 200 to an INVITE, resent until the ACK arrives.
struct UasOk {
    call_id: String,
    cseq: u32,
    bytes: Vec<u8>,
    next_at: u64,
    interval: u64,
    deadline: u64,
    initial: bool,
}

pub struct Engine {
    acct: Account,
    now: u64,
    cseq: u32,
    reg_call_id: String,
    reg_from_tag: String,
    registered: bool,
    reg_expires: u32,
    txs: Vec<ClientTx>,
    call: Option<Dialog>,
    pending: Option<Pending>,
    uas_ok: Option<UasOk>,
    /// Requests already answered: (Call-ID, CSeq) → our answer, resent on retransmission.
    seen: VecDeque<(String, String, Vec<u8>)>,
    /// Outgoing calls we hung up before they were answered (a late 2xx gets ACK + BYE).
    abandoned: VecDeque<String>,
    audio_key: Option<[u8; 30]>,
    video_key: Option<[u8; 30]>,
    file_service: Option<FileService>,
    accept_video_port: Option<u16>,
    /// the Call-ID of the next text / file message (a message sent again keeps its Call-ID)
    next_cid: Option<String>,
    /// A peer's add-video re-INVITE waiting for the user's answer, with its 180 Ringing and deadline.
    video_ask: Option<(Message, Vec<u8>, u64)>,
    device_info: String,
    invite_headers: Vec<(String, String)>,
    register_headers: Vec<(String, String)>,
    instance: String,
    conference_caps: Option<Caps>,
    rules: crate::block::Rules,
    in_call_n: u64,
}

impl Engine {
    pub fn new(acct: Account) -> Self {
        Engine {
            acct,
            now: 0,
            cseq: 0,
            reg_call_id: token(12),
            reg_from_tag: token(6),
            registered: false,
            reg_expires: 120,
            txs: Vec::new(),
            call: None,
            pending: None,
            uas_ok: None,
            seen: VecDeque::new(),
            abandoned: VecDeque::new(),
            audio_key: None,
            video_key: None,
            file_service: None,
            accept_video_port: None,
            next_cid: None,
            video_ask: None,
            device_info: String::new(),
            invite_headers: Vec::new(),
            register_headers: Vec::new(),
            instance: String::new(),
            conference_caps: None,
            rules: Default::default(),
            in_call_n: 0,
        }
    }

    // ---------------------------------------------------------------- settings / state

    /// `X-Device-Info` for REGISTER, e.g. `os=Linux; app=0.9.0`.
    pub fn set_device_info(&mut self, info: &str) {
        self.device_info = info.chars().filter(|c| !c.is_control()).take(600).collect();
    }

    /// Extra headers for new INVITEs (Geolocation, X-LineFacet-Location — the same ones Android sends).
    pub fn set_invite_headers(&mut self, headers: Vec<(String, String)>) {
        self.invite_headers = headers
            .into_iter()
            .filter(|(k, v)| !k.is_empty() && !v.chars().any(|c| c.is_control()) && v.len() <= 300)
            .collect();
    }

    /// Extra REGISTER headers (X-LineFacet-Device, X-LineFacet-Location), as Android sends them.
    pub fn set_register_headers(&mut self, headers: Vec<(String, String)>) {
        self.register_headers = headers
            .into_iter()
            .filter(|(k, v)| !k.is_empty() && !v.chars().any(|c| c.is_control()) && v.len() <= 700)
            .collect();
    }

    /// This installation's random id (made at first start, never IMEI/MAC): sent as `id=` in
    /// `X-Device-Info`, so the server tells the devices of one extension apart (server doc 多设备登录 §2).
    pub fn set_instance(&mut self, uuid: &str) {
        let id: String = uuid
            .chars()
            .filter(|c| c.is_ascii_hexdigit())
            .collect::<String>()
            .to_ascii_lowercase();
        if id.len() >= 16 {
            self.instance = id;
        }
    }

    /// The user's blocking rules (with the contact numbers filled in).
    pub fn set_rules(&mut self, rules: crate::block::Rules) {
        self.rules = rules;
    }

    pub fn conference_caps(&self) -> Option<Caps> {
        self.conference_caps.clone()
    }

    pub fn set_accept_video_port(&mut self, port: Option<u16>) {
        self.accept_video_port = port;
    }

    pub fn file_service(&self) -> Option<FileService> {
        self.file_service.clone()
    }

    pub fn is_registered(&self) -> bool {
        self.registered
    }

    /// Something is going on (a call, a ringing call or an outgoing call).
    pub fn busy(&self) -> bool {
        self.call.is_some() || self.pending.is_some()
    }

    /// When to refresh the registration: well before the expiry the server granted.
    pub fn refresh_after_ms(&self) -> u64 {
        (self.reg_expires.clamp(30, 3600) as u64 * 1000) * 3 / 4
    }

    // ---------------------------------------------------------------- building blocks

    fn aor(&self) -> String {
        format!("sip:{}@{}", self.acct.user, self.acct.domain)
    }
    fn contact(&self) -> String {
        format!(
            "<sip:{}@{}:{};transport=udp>",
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

    fn request(&mut self, method: &str, uri: &str, call_id: &str, from: &str, to: &str) -> Message {
        self.cseq += 1;
        let mut m = Message::request(method, uri);
        m.set("Via", &self.via())
            .set("Max-Forwards", "70")
            .set("From", from)
            .set("To", to)
            .set("Call-ID", call_id)
            .set("CSeq", &format!("{} {}", self.cseq, method))
            .set("Contact", &self.contact())
            .set(
                "User-Agent",
                &format!("LineFacet-Desktop/{}", env!("CARGO_PKG_VERSION")),
            );
        m
    }

    /// Start a client transaction: remember it for auth/retransmission and return the bytes to send.
    fn start(&mut self, msg: Message, purpose: Purpose) -> Vec<Action> {
        let bytes = msg.serialize();
        let call_id = msg.header("Call-ID").unwrap_or("").to_string();
        let (cseq, method) = cseq_of(&msg);
        if self.txs.len() >= MAX_TX {
            self.txs.remove(0);
        }
        self.txs.push(ClientTx {
            msg,
            bytes: bytes.clone(),
            call_id,
            method,
            cseq,
            authed: false,
            provisional: false,
            next_at: self.now + T1,
            interval: T1,
            deadline: self.now + TIMEOUT,
            purpose,
            cancel_pending: false,
        });
        vec![Action::Send(bytes)]
    }

    /// Our offer. A new call is encrypted when the account says so; a re-offer keeps the call's mode and keys.
    fn new_offer(&mut self, video: Option<u16>, keep_video_line: bool, direction: &str) -> Vec<u8> {
        self.new_offer_dirs(video, keep_video_line, direction, direction)
    }

    /// Our offer with its own direction for the video section (`recvonly` while our camera is off).
    fn new_offer_dirs(
        &mut self,
        video: Option<u16>,
        keep_video_line: bool,
        direction: &str,
        video_direction: &str,
    ) -> Vec<u8> {
        let secure = match self.call.as_ref() {
            Some(d) if d.confirmed => self.audio_key.is_some(),
            _ => self.acct.secure,
        };
        if secure && self.audio_key.is_none() {
            self.audio_key = Some(crate::srtp::new_key());
        }
        if !secure {
            self.audio_key = None;
        }
        self.video_key = if secure && video.is_some() {
            self.video_key.or_else(|| Some(crate::srtp::new_key()))
        } else {
            None
        };
        let ac = self.audio_key.map(|k| crate::srtp::crypto_line(&k));
        let vc = self.video_key.map(|k| crate::srtp::crypto_line(&k));
        let version = self.call.as_mut().map(|d| {
            d.sdp_version += 1;
            d.sdp_version
        });
        let host = self.acct.local_host.clone();
        let mut s = format!(
            "v=0\r\no=- 1 {} IN IP4 {host}\r\ns=-\r\nc=IN IP4 {host}\r\nt=0 0\r\n",
            version.unwrap_or(1)
        );
        s.push_str(&sdp::audio_offer(
            &host,
            AUDIO_PORT,
            ac.as_deref(),
            Some(AUDIO_PORT + 1),
            direction,
        ));
        match video {
            Some(vp) => s.push_str(&sdp::video_offer(
                &host,
                vp,
                vc.as_deref(),
                Some(vp + 1),
                video_direction,
            )),
            None if keep_video_line => {
                let proto = if secure { "RTP/SAVP" } else { "RTP/AVP" };
                s.push_str(&format!("m=video 0 {proto} {}\r\n", sdp::PT));
            }
            None => {}
        }
        s.into_bytes()
    }

    /// Request inside the current dialog (BYE, INFO, re-INVITE).
    fn in_dialog(&mut self, method: &str) -> Option<Message> {
        let (target, route, from, to, call_id) = {
            let d = self.call.as_ref().filter(|d| d.confirmed)?;
            (
                d.remote_target.clone(),
                d.route.clone(),
                d.local_hdr.clone(),
                d.remote_hdr.clone(),
                d.call_id.clone(),
            )
        };
        let mut m = self.request(method, &target, &call_id, &from, &to);
        for r in route.iter().rev() {
            m.headers.insert(1, ("Route".into(), r.clone()));
        }
        Some(m)
    }

    /// A response to `req`: every Via, From, To (with `tag` when given and missing), Call-ID, CSeq.
    fn reply(&self, req: &Message, code: u16, reason: &str, tag: Option<&str>) -> Message {
        let mut m = Message {
            start_line: format!("SIP/2.0 {code} {reason}"),
            headers: Vec::new(),
            body: Vec::new(),
        };
        for v in req.header_all("Via") {
            m.set("Via", &v);
        }
        if let Some(v) = req.header("From") {
            m.set("From", v);
        }
        if let Some(v) = req.header("To") {
            match tag {
                Some(t) if !v.contains("tag=") => m.set("To", &format!("{v};tag={t}")),
                _ => m.set("To", v),
            };
        }
        for h in ["Call-ID", "CSeq"] {
            if let Some(v) = req.header(h) {
                m.set(h, v);
            }
        }
        m
    }

    fn reply_bytes(&mut self, req: &Message, code: u16, reason: &str) -> Vec<u8> {
        let bytes = self.reply(req, code, reason, Some(&token(6))).serialize();
        self.remember(req, &bytes);
        bytes
    }

    fn remember(&mut self, req: &Message, bytes: &[u8]) {
        if self.seen.len() >= MAX_SEEN {
            self.seen.pop_front();
        }
        self.seen.push_back((
            req.header("Call-ID").unwrap_or("").to_string(),
            req.header("CSeq").unwrap_or("").to_string(),
            bytes.to_vec(),
        ));
    }

    fn stream_from(offer: &AudioOffer, local_key: Option<[u8; 30]>, held: bool) -> Stream {
        Stream {
            remote: MediaEndpoint {
                host: offer.host.clone(),
                port: offer.port,
            },
            local_key: offer.secure.then_some(local_key).flatten(),
            remote_key: offer.crypto.as_deref().and_then(crate::srtp::parse_crypto),
            pt: offer.pt,
            dtmf_pt: offer.dtmf_pt,
            send: !held
                && !matches!(offer.direction.as_str(), "sendonly" | "inactive")
                && offer.host != "0.0.0.0",
            recv: true,
        }
    }

    /// The video stream from the other side's SDP (offer or answer). None when nobody sends a picture.
    fn video_from(&self, sdp_text: &str, local_video: Option<u16>) -> Option<Stream> {
        local_video?;
        let v = sdp::parse_video(sdp_text).filter(|v| !v.disabled)?;
        let we_send = self.call.as_ref().map(|d| d.video_send).unwrap_or(false);
        let send = we_send && sdp::receives(&v.direction);
        let recv = sdp::sends(&v.direction);
        if !send && !recv {
            return None;
        }
        Some(Stream {
            remote: MediaEndpoint {
                host: v.host,
                port: v.port,
            },
            local_key: v.secure.then_some(self.video_key).flatten(),
            remote_key: v.crypto.as_deref().and_then(crate::srtp::parse_crypto),
            pt: sdp::PT,
            dtmf_pt: None,
            send,
            recv,
        })
    }

    // ---------------------------------------------------------------- registration

    pub fn register(&mut self) -> Vec<Action> {
        self.register_with(120)
    }

    /// Remove our binding (sign out, quit): the server stops sending calls to this address at once.
    pub fn unregister(&mut self) -> Vec<Action> {
        self.registered = false;
        self.register_with(0)
    }

    fn register_with(&mut self, expires: u32) -> Vec<Action> {
        // only one REGISTER in flight
        self.txs
            .retain(|t| !matches!(t.purpose, Purpose::Register { .. }));
        let aor = self.aor();
        let (cid, tag) = (self.reg_call_id.clone(), self.reg_from_tag.clone());
        let mut m = self.request(
            "REGISTER",
            &format!("sip:{}", self.acct.domain),
            &cid,
            &format!("<{aor}>;tag={tag}"),
            &format!("<{aor}>"),
        );
        m.set("Expires", &expires.to_string());
        // the same Call-ID for every renewal of this sign-in (the server tells renewals from new sign-ins)
        let mut info = self.device_info.clone();
        if !self.instance.is_empty() {
            info = if info.is_empty() {
                format!("id={}", self.instance)
            } else {
                format!("id={}; {info}", self.instance)
            };
        }
        if !info.is_empty() {
            m.set("X-Device-Info", &info);
        }
        // copies of the messages this extension sends from its other devices (§6)
        m.set("X-LineFacet-Sent", "1");
        // server-managed groups (server doc 群组短信 §1); the 200 says what the server allows
        m.set("X-LineFacet-Groups", "1");
        m.set("X-LineFacet-Status", "1"); // 未读/已读 and offline messages, on every renewal too
        m.set("X-LineFacet-Settings", "1"); // settings of this extension's devices
        m.set("X-LineFacet-Sync", "1"); // contacts, calls and messages of this extension's devices
        for (k, v) in self.register_headers.clone() {
            m.set(&k, &v);
        }
        self.start(m, Purpose::Register { expires })
    }

    // ---------------------------------------------------------------- outgoing calls

    /// Place a call; `video` is the local video RTP port. Like Android, an extension (or a meet-… room) call
    /// asks for the member list when the server offers conferences.
    pub fn invite(&mut self, target_user: &str, video: Option<u16>) -> Vec<Action> {
        let ask = self.conference_caps.is_some()
            && (conference::is_extension(target_user) || target_user.starts_with("meet-"));
        self.invite_with(target_user, video, ask)
    }

    /// Start a conference: one INVITE to `1202*1203*…` (the server calls everyone and mixes).
    pub fn invite_conference(&mut self, target: &str, video: Option<u16>) -> Vec<Action> {
        self.invite_with(target, video, true)
    }

    fn invite_with(
        &mut self,
        target_user: &str,
        video: Option<u16>,
        conference: bool,
    ) -> Vec<Action> {
        if self.busy() {
            return vec![Action::Ended("请先结束当前通话".into())];
        }
        let uri = format!("sip:{}@{}", target_user, self.acct.domain);
        let call_id = token(12);
        let local_hdr = format!("<{}>;tag={}", self.aor(), token(6));
        self.audio_key = None;
        self.call = Some(Dialog {
            call_id: call_id.clone(),
            local_hdr: local_hdr.clone(),
            remote_hdr: format!("<{uri}>"),
            remote_tag: String::new(),
            remote_target: uri.clone(),
            route: Vec::new(),
            local_video: video,
            conference,
            confirmed: false,
            ack: None,
            has_video_line: video.is_some(),
            held: false,
            audio: None,
            sdp_version: 0,
            rang: false,
            video_send: video.is_some(),
            remote_video_send: false,
        });
        let body = self.new_offer(video, false, "sendrecv");
        let mut m = self.request("INVITE", &uri, &call_id, &local_hdr, &format!("<{uri}>"));
        for (k, v) in self.invite_headers.clone() {
            m.set(&k, &v);
        }
        if conference {
            m.set("X-LineFacet-Conference", "1");
        }
        m.with_body("application/sdp", body);
        self.start(m, Purpose::Invite)
    }

    /// Hang up whatever is going on: BYE an answered call, CANCEL a ringing outgoing one, decline a ringing
    /// incoming one.
    pub fn hangup(&mut self) -> Vec<Action> {
        if self.pending.is_some() {
            return self.decline();
        }
        let Some(d) = self.call.take() else {
            return vec![];
        };
        self.uas_ok = None;
        if d.confirmed {
            let call_id = d.call_id.clone();
            self.call = Some(d);
            let m = self.in_dialog("BYE");
            self.call = None;
            self.txs
                .retain(|t| t.call_id != call_id || t.method == "BYE");
            return m.map(|m| self.start(m, Purpose::Other)).unwrap_or_default();
        }
        // Not answered yet: CANCEL once the server has said something (RFC 3261 §9.1); a 2xx that still
        // arrives gets ACK + BYE.
        if self.abandoned.len() >= 16 {
            self.abandoned.pop_front();
        }
        self.abandoned.push_back(d.call_id.clone());
        let Some(i) = self
            .txs
            .iter()
            .position(|t| t.call_id == d.call_id && t.method == "INVITE")
        else {
            return vec![];
        };
        if self.txs[i].provisional {
            self.cancel_for(i)
        } else {
            self.txs[i].cancel_pending = true;
            vec![]
        }
    }

    fn cancel_for(&mut self, i: usize) -> Vec<Action> {
        let inv = self.txs[i].msg.clone();
        let uri = inv
            .start_line
            .split_whitespace()
            .nth(1)
            .unwrap_or("")
            .to_string();
        let mut m = Message::request("CANCEL", &uri);
        if let Some(v) = inv.header("Via") {
            m.set("Via", v);
        }
        m.set("Max-Forwards", "70");
        for h in ["From", "To", "Call-ID"] {
            if let Some(v) = inv.header(h) {
                m.set(h, v);
            }
        }
        for r in inv.header_all("Route") {
            m.set("Route", &r);
        }
        m.set("CSeq", &format!("{} CANCEL", self.txs[i].cseq));
        self.start(m, Purpose::Other)
    }

    // ---------------------------------------------------------------- incoming calls

    /// Answer the ringing call. `video` = our local video port when accepting the caller's video (our camera
    /// opens). Answered with voice only, the caller's picture still reaches us (on the accept port): the
    /// caller chose to show it, we did not agree to show ours.
    pub fn answer(&mut self, video: Option<u16>) -> Vec<Action> {
        let Some(p) = self.pending.take() else {
            return vec![];
        };
        let offer_text = String::from_utf8_lossy(&p.req.body).to_string();
        let peer_video = sdp::parse_video(&offer_text).filter(|v| !v.disabled);
        let send_video = video.is_some() && peer_video.is_some();
        let caller_sends = peer_video
            .as_ref()
            .map(|v| sdp::sends(&v.direction))
            .unwrap_or(false);
        let video = video
            .or(self.accept_video_port.filter(|_| caller_sends))
            .filter(|_| peer_video.is_some());
        self.audio_key = p.offer.secure.then(crate::srtp::new_key);
        self.video_key = match (&peer_video, video) {
            (Some(v), Some(_)) if v.secure => Some(crate::srtp::new_key()),
            _ => None,
        };
        let ac = self
            .audio_key
            .map(|k| crypto_like(&k, p.offer.crypto.as_deref()));
        let vc = self
            .video_key
            .map(|k| crypto_like(&k, peer_video.as_ref().and_then(|v| v.crypto.as_deref())));
        let host = self.acct.local_host.clone();
        let body = sdp::build_answer(
            &offer_text,
            &host,
            AUDIO_PORT,
            &p.offer,
            ac.as_deref(),
            video.map(|vp| (vp, vc.as_deref(), send_video)),
            1,
        );
        let mut m = self.reply(&p.req, 200, "OK", Some(&p.tag));
        for r in p.req.header_all("Record-Route") {
            m.set("Record-Route", &r);
        }
        m.set("Contact", &self.contact());
        let conference = p.req.header("X-LineFacet-Conference").is_some();
        if conference {
            m.set("X-LineFacet-Conference", "1");
        }
        m.with_body("application/sdp", body.into_bytes());
        let bytes = m.serialize();
        let (cseq, _) = cseq_of(&p.req);
        let call_id = p.req.header("Call-ID").unwrap_or("").to_string();
        let to = p.req.header("To").unwrap_or("").to_string();
        let audio = Self::stream_from(&p.offer, self.audio_key, false);
        let remote_target = p
            .req
            .header("Contact")
            .map(uri_in)
            .filter(|u| !u.is_empty())
            .unwrap_or_else(|| uri_in(p.req.header("From").unwrap_or("")));
        self.call = Some(Dialog {
            call_id: call_id.clone(),
            local_hdr: if to.contains("tag=") {
                to
            } else {
                format!("{to};tag={}", p.tag)
            },
            remote_hdr: p.req.header("From").unwrap_or("").to_string(),
            remote_tag: param(p.req.header("From").unwrap_or(""), "tag").unwrap_or_default(),
            remote_target,
            route: p.req.header_all("Record-Route"),
            local_video: video,
            conference,
            confirmed: true,
            ack: None,
            has_video_line: sdp::sections(&offer_text)
                .1
                .iter()
                .any(|s| s.kind == "video"),
            held: false,
            audio: Some(audio.clone()),
            sdp_version: 1,
            rang: true,
            video_send: send_video,
            remote_video_send: caller_sends,
        });
        self.uas_ok = Some(UasOk {
            call_id,
            cseq,
            bytes: bytes.clone(),
            next_at: self.now + T1,
            interval: T1,
            deadline: self.now + TIMEOUT,
            initial: true,
        });
        let video_stream = self.video_from(&offer_text, video);
        vec![
            Action::Send(bytes),
            Action::Connected {
                audio,
                video: video_stream,
            },
        ]
    }

    /// Decline the ringing call (603, "rejected" for the server's missed-call note).
    pub fn decline(&mut self) -> Vec<Action> {
        self.reject(603, "Decline", "rejected")
    }

    /// Refuse the ringing call with any code (486 busy, 603 decline / blacklist…).
    pub fn reject(&mut self, code: u16, reason: &str, note: &str) -> Vec<Action> {
        let Some(p) = self.pending.take() else {
            return vec![];
        };
        let mut m = self.reply(&p.req, code, reason, Some(&p.tag));
        if !note.is_empty() {
            m.set("X-LineFacet-Reason", note);
        }
        let bytes = m.serialize();
        self.remember(&p.req, &bytes);
        vec![Action::Send(bytes)]
    }

    // ---------------------------------------------------------------- in-call changes

    /// Upgrade the current voice call to video (re-INVITE). `video_port` is the local video RTP port.
    pub fn add_video(&mut self, video_port: u16) -> Vec<Action> {
        self.reinvite(Some(video_port), Change::AddVideo)
    }

    /// Withdraw our video request while the other side is still being asked (CANCEL; the re-INVITE then
    /// ends with 487 and the call stays voice-only).
    pub fn cancel_video(&mut self) -> Vec<Action> {
        let Some(i) = self
            .txs
            .iter()
            .position(|t| matches!(t.purpose, Purpose::ReInvite(Change::AddVideo)))
        else {
            return vec![];
        };
        if self.txs[i].provisional {
            self.cancel_for(i)
        } else {
            self.txs[i].cancel_pending = true;
            vec![]
        }
    }

    /// Back to voice (re-INVITE with `m=video 0`).
    pub fn drop_video(&mut self) -> Vec<Action> {
        if self.call.as_ref().and_then(|d| d.local_video).is_none() {
            return vec![];
        }
        self.reinvite(None, Change::DropVideo)
    }

    /// Put the call on hold (`a=inactive`) or resume it.
    pub fn hold(&mut self, on: bool) -> Vec<Action> {
        let video = self.call.as_ref().and_then(|d| d.local_video);
        self.reinvite(video, Change::Hold(on))
    }

    fn reinvite(&mut self, video: Option<u16>, change: Change) -> Vec<Action> {
        let Some(d) = self.call.as_ref().filter(|d| d.confirmed) else {
            return vec![];
        };
        if self
            .txs
            .iter()
            .any(|t| t.call_id == d.call_id && t.method == "INVITE")
        {
            return vec![]; // one re-INVITE at a time
        }
        let keep_line = d.has_video_line || video.is_some();
        let held = match change {
            Change::Hold(h) => h,
            _ => d.held,
        };
        let remote_sends = d.remote_video_send;
        // closing our video while the other side still shows its picture: keep receiving it (recvonly);
        // when nobody sends any more, the video section goes (port 0)
        let video = match change {
            Change::DropVideo if remote_sends => d.local_video,
            Change::DropVideo => None,
            _ => video,
        };
        let sending = match change {
            Change::AddVideo => true,
            Change::DropVideo => false,
            _ => d.video_send,
        };
        let vdir = if held {
            "inactive"
        } else if sending {
            "sendrecv"
        } else {
            "recvonly"
        };
        let body = self.new_offer_dirs(
            video,
            keep_line,
            if held { "inactive" } else { "sendrecv" },
            vdir,
        );
        let Some(mut m) = self.in_dialog("INVITE") else {
            return vec![];
        };
        m.with_body("application/sdp", body);
        if let Some(d) = self.call.as_mut() {
            if video.is_some() {
                d.has_video_line = true;
            }
            if change == Change::AddVideo {
                d.local_video = video;
            }
            d.video_send = sending;
        }
        self.start(m, Purpose::ReInvite(change))
    }

    /// One DTMF digit as SIP INFO (`application/dtmf-relay`), like Android.
    pub fn dtmf(&mut self, digit: char) -> Vec<Action> {
        if !"0123456789*#".contains(digit) {
            return vec![];
        }
        let Some(mut m) = self.in_dialog("INFO") else {
            return vec![];
        };
        m.with_body(
            "application/dtmf-relay",
            format!("Signal={digit}\r\nDuration=160\r\n").into_bytes(),
        );
        self.start(m, Purpose::Other)
    }

    // ---------------------------------------------------------------- messages

    /// Text message; returns its id (the Call-ID) for the later [`Action::MessageResult`].
    pub fn sms(&mut self, target_user: &str, text: &str) -> (String, Vec<Action>) {
        self.message(
            target_user,
            "text/plain;charset=UTF-8",
            text.as_bytes().to_vec(),
        )
    }

    /// A group action (`{"op":…}` JSON) to `sip:groups@server`; the answer comes back as
    /// [`Action::GroupAnswer`] with this id.
    pub fn group_request(&mut self, body: &str) -> (String, Vec<Action>) {
        self.json_request("groups", GROUP_CONTENT_TYPE, body)
    }

    /// A JSON request to `sip:<user>@server` (groups, settings, sync…); the answer (its body too) comes back as
    /// [`Action::GroupAnswer`] with this id.
    pub fn json_request(&mut self, user: &str, ctype: &str, body: &str) -> (String, Vec<Action>) {
        let uri = format!("sip:{}@{}", user, self.acct.domain);
        let call_id = token(12);
        let from = format!("<{}>;tag={}", self.aor(), token(6));
        let mut m = self.request("MESSAGE", &uri, &call_id, &from, &format!("<{uri}>"));
        m.remove("Contact");
        m.with_body(ctype, body.as_bytes().to_vec());
        let acts = self.start(m, Purpose::GroupOp(call_id.clone()));
        (call_id, acts)
    }

    /// File message referencing an already uploaded file id; `voice` marks a voice message.
    pub fn send_file(&mut self, target_user: &str, id: &str, voice: bool) -> (String, Vec<Action>) {
        let body = if voice {
            messaging::voice_message_body(id)
        } else {
            messaging::file_message_body(id)
        };
        self.message(target_user, FILE_CONTENT_TYPE, body.into_bytes())
    }

    /// One live location update (`{"v":1,"op":…}` JSON) to an extension; the answer comes back as
    /// [`Action::MessageResult`] with this id.
    pub fn send_location(&mut self, target_user: &str, body: &str) -> (String, Vec<Action>) {
        self.message(target_user, LOCATION_CONTENT_TYPE, body.as_bytes().to_vec())
    }

    /// A text with this Call-ID (the app keeps it with the message; sending it again uses the same one).
    pub fn sms_cid(&mut self, target_user: &str, text: &str, cid: &str) -> (String, Vec<Action>) {
        self.next_cid = Some(cid.to_string());
        self.sms(target_user, text)
    }

    /// A file message with this Call-ID.
    pub fn send_file_cid(
        &mut self,
        target_user: &str,
        id: &str,
        voice: bool,
        cid: &str,
    ) -> (String, Vec<Action>) {
        self.next_cid = Some(cid.to_string());
        self.send_file(target_user, id, voice)
    }

    /// An op (`{"op":"read","ids":[…]}` …) to the server's message status service; the answer comes back as
    /// [`Action::MessageResult`] with this id.
    pub fn send_status(&mut self, body: &str) -> (String, Vec<Action>) {
        self.message("messages", STATUS_CONTENT_TYPE, body.as_bytes().to_vec())
    }

    fn message(&mut self, target: &str, ctype: &str, body: Vec<u8>) -> (String, Vec<Action>) {
        let uri = format!("sip:{}@{}", target, self.acct.domain);
        let call_id = self
            .next_cid
            .take()
            .filter(|c| (8..=128).contains(&c.len()) && c.chars().all(|x| x.is_ascii_graphic()))
            .unwrap_or_else(|| token(12));
        let from = format!("<{}>;tag={}", self.aor(), token(6));
        let mut m = self.request("MESSAGE", &uri, &call_id, &from, &format!("<{uri}>"));
        m.remove("Contact");
        if ctype.starts_with("text/") || ctype == FILE_CONTENT_TYPE {
            m.set("X-LineFacet-Status", "1");
        }
        m.with_body(ctype, body);
        let acts = self.start(m, Purpose::Message(call_id.clone()));
        (call_id, acts)
    }

    /// Conference control (invite/mute/remove/end) as MESSAGE to `sip:<id>@domain`.
    pub fn conference_control(&mut self, id: &str, body: &str) -> Vec<Action> {
        if !conference::valid_id(id) {
            return vec![];
        }
        let uri = format!("sip:{}@{}", id, self.acct.domain);
        let from = format!("<{}>;tag={}", self.aor(), token(6));
        let mut m = self.request("MESSAGE", &uri, &token(12), &from, &format!("<{uri}>"));
        m.remove("Contact");
        m.with_body(conference::CONTENT_TYPE, body.as_bytes().to_vec());
        self.start(m, Purpose::Control)
    }

    // ---------------------------------------------------------------- timers

    /// Advance time: UDP retransmissions, timeouts, the unanswered-200 guard.
    pub fn tick(&mut self, now: u64) -> Vec<Action> {
        self.now = now;
        let mut acts = Vec::new();
        if self.video_ask.as_ref().map(|a| now >= a.2).unwrap_or(false) {
            acts.extend(self.answer_video(false)); // nobody answered in 45 s: declined, the call stays voice-only
            acts.push(Action::VideoAskEnded);
        }
        let mut i = 0;
        while i < self.txs.len() {
            let t = &mut self.txs[i];
            if now >= t.deadline {
                let t = self.txs.remove(i);
                acts.extend(self.timed_out(t));
                continue;
            }
            let retransmit = if t.method == "INVITE" {
                !t.provisional
            } else {
                true
            };
            if retransmit && now >= t.next_at {
                acts.push(Action::Send(t.bytes.clone()));
                t.interval = if t.method == "INVITE" {
                    t.interval * 2
                } else {
                    (t.interval * 2).min(T2)
                };
                t.next_at = now + t.interval;
            }
            i += 1;
        }
        if let Some(u) = self.uas_ok.as_mut() {
            if now >= u.deadline {
                let initial = u.initial;
                self.uas_ok = None;
                if initial {
                    // The caller never confirmed our answer: end it cleanly instead of leaving a ghost call.
                    acts.extend(self.hangup());
                    acts.push(Action::Ended("对方没有确认接听".into()));
                }
            } else if now >= u.next_at {
                acts.push(Action::Send(u.bytes.clone()));
                u.interval = (u.interval * 2).min(T2);
                u.next_at = now + u.interval;
            }
        }
        if let Some(p) = &self.pending {
            if now.saturating_sub(p.since) > RING_LIMIT {
                acts.extend(self.reject(480, "Temporarily Unavailable", "noanswer"));
                acts.push(Action::Ended("来电已超时".into()));
            }
        }
        acts
    }

    fn timed_out(&mut self, t: ClientTx) -> Vec<Action> {
        match t.purpose {
            Purpose::Register { expires } if expires > 0 => {
                self.registered = false;
                vec![Action::RegisterFailed(408)]
            }
            Purpose::Register { .. } => vec![Action::Unregistered],
            Purpose::Message(id) => vec![Action::MessageResult {
                id,
                code: 408,
                state: String::new(),
                receipt: false,
            }],
            Purpose::GroupOp(id) => vec![Action::GroupAnswer {
                id,
                code: 408,
                body: String::new(),
            }],
            Purpose::Invite => {
                if self
                    .call
                    .as_ref()
                    .map(|d| d.call_id == t.call_id && !d.confirmed)
                    == Some(true)
                {
                    self.call = None;
                    vec![Action::Ended("服务器没有响应".into())]
                } else {
                    vec![]
                }
            }
            Purpose::ReInvite(_) => vec![Action::ReinviteRefused(408)],
            Purpose::Control => vec![Action::ConferenceRefused("会议操作没有响应".into())],
            Purpose::Other => vec![],
        }
    }

    // ---------------------------------------------------------------- inbound

    pub fn on_sip(&mut self, data: &[u8]) -> Vec<Action> {
        if data.iter().all(|b| b.is_ascii_whitespace()) {
            return vec![]; // keep-alive
        }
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
        let code = msg.status().unwrap_or(0);
        let call_id = msg.header("Call-ID").unwrap_or("").to_string();
        let (cseq, method) = cseq_of(msg);
        let Some(i) = self
            .txs
            .iter()
            .position(|t| t.call_id == call_id && t.method == method && t.cseq == cseq)
        else {
            return self.stray_response(msg, code, &method);
        };
        if code < 200 {
            let t = &mut self.txs[i];
            let asking_video = matches!(t.purpose, Purpose::ReInvite(Change::AddVideo));
            if !t.provisional {
                t.provisional = true;
                if t.method == "INVITE" {
                    // server doc 分机视频通话: after 180 the other side is asked; wait at least 45 s
                    t.deadline = self.now + if asking_video { VIDEO_WAIT } else { RING_LIMIT };
                }
            }
            if t.cancel_pending {
                t.cancel_pending = false;
                return self.cancel_for(i);
            }
            let ours = matches!(t.purpose, Purpose::Invite)
                && self.call.as_ref().map(|d| d.call_id == call_id) == Some(true);
            if ours && (180..200).contains(&code) {
                if let Some(d) = self.call.as_mut() {
                    d.rang = true;
                }
            }
            return if ours && (180..200).contains(&code) {
                vec![Action::Ringing]
            } else if asking_video && (180..200).contains(&code) {
                vec![Action::VideoWaiting]
            } else {
                vec![]
            };
        }
        // Digest challenge: answer it once, for this very request.
        if (code == 401 || code == 407) && !self.txs[i].authed {
            if let Some(ch) = msg
                .header(if code == 407 {
                    "Proxy-Authenticate"
                } else {
                    "WWW-Authenticate"
                })
                .or_else(|| msg.header("WWW-Authenticate"))
                .and_then(Challenge::parse)
            {
                let mut acts = Vec::new();
                if method == "INVITE" {
                    acts.extend(non2xx_ack(&self.txs[i].msg, msg));
                }
                let mut m = self.txs[i].msg.clone();
                let uri = m
                    .start_line
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("")
                    .to_string();
                let auth = ch.authorize(
                    &self.acct.user,
                    &self.acct.pass,
                    &method,
                    &uri,
                    &token(6),
                    1,
                );
                self.cseq += 1;
                m.remove("Via")
                    .remove("CSeq")
                    .remove("Authorization")
                    .remove("Proxy-Authorization");
                m.headers.insert(0, ("Via".into(), self.via()));
                m.set("CSeq", &format!("{} {}", self.cseq, method));
                m.set(
                    if code == 407 {
                        "Proxy-Authorization"
                    } else {
                        "Authorization"
                    },
                    &auth,
                );
                let bytes = m.serialize();
                let t = &mut self.txs[i];
                t.msg = m;
                t.bytes = bytes.clone();
                t.cseq = self.cseq;
                t.authed = true;
                t.provisional = false;
                t.interval = T1;
                t.next_at = self.now + T1;
                t.deadline = self.now + TIMEOUT;
                acts.push(Action::Send(bytes));
                return acts;
            }
        }
        let t = self.txs.remove(i);
        match t.purpose.clone() {
            Purpose::Register { expires } => self.register_result(msg, code, expires),
            Purpose::Invite => self.invite_result(msg, code, &t),
            Purpose::ReInvite(change) => self.reinvite_result(msg, code, &t, change),
            Purpose::Message(id) => {
                let (state, receipt) = message_state(msg);
                vec![Action::MessageResult {
                    id,
                    code,
                    state,
                    receipt,
                }]
            }
            Purpose::GroupOp(id) => vec![Action::GroupAnswer {
                id,
                code,
                body: String::from_utf8_lossy(&msg.body).to_string(),
            }],
            Purpose::Control => {
                if code < 300 {
                    vec![] // the result shows in the next member list
                } else {
                    vec![Action::ConferenceRefused(
                        conference::failure(code, &reason_of(msg), "")
                            .unwrap_or_else(|| format!("会议操作失败（SIP {code}）")),
                    )]
                }
            }
            Purpose::Other => vec![],
        }
    }

    /// A response no open transaction wants: mostly a retransmitted 2xx to an INVITE.
    fn stray_response(&mut self, msg: &Message, code: u16, method: &str) -> Vec<Action> {
        if method != "INVITE" || !(200..300).contains(&code) {
            return vec![];
        }
        let call_id = msg.header("Call-ID").unwrap_or("");
        if let Some(d) = self.call.as_ref().filter(|d| d.call_id == call_id) {
            return d
                .ack
                .clone()
                .map(|a| vec![Action::Send(a)])
                .unwrap_or_default();
        }
        if self.abandoned.iter().any(|c| c == call_id) {
            return self.ack_and_bye(msg);
        }
        vec![]
    }

    /// A 2xx for a call we already gave up: confirm it and end it at once.
    fn ack_and_bye(&mut self, resp: &Message) -> Vec<Action> {
        let target = resp
            .header("Contact")
            .map(uri_in)
            .filter(|u| !u.is_empty())
            .unwrap_or_else(|| uri_in(resp.header("To").unwrap_or("")));
        let route: Vec<String> = resp.header_all("Record-Route").into_iter().rev().collect();
        let (cseq, _) = cseq_of(resp);
        let from = resp.header("From").unwrap_or("").to_string();
        let to = resp.header("To").unwrap_or("").to_string();
        let call_id = resp.header("Call-ID").unwrap_or("").to_string();
        let mut ack = Message::request("ACK", &target);
        ack.set("Via", &self.via());
        for r in &route {
            ack.set("Route", r);
        }
        ack.set("Max-Forwards", "70")
            .set("From", &from)
            .set("To", &to)
            .set("Call-ID", &call_id)
            .set("CSeq", &format!("{cseq} ACK"));
        let mut acts = vec![Action::Send(ack.serialize())];
        let mut bye = self.request("BYE", &target, &call_id, &from, &to);
        for r in route.iter().rev() {
            bye.headers.insert(1, ("Route".into(), r.clone()));
        }
        acts.extend(self.start(bye, Purpose::Other));
        acts
    }

    fn register_result(&mut self, msg: &Message, code: u16, expires: u32) -> Vec<Action> {
        if expires == 0 {
            return vec![Action::Unregistered];
        }
        if (200..300).contains(&code) {
            self.registered = true;
            self.reg_expires =
                granted_expiry(msg, &self.acct.local_host, self.acct.local_port).unwrap_or(expires);
            self.file_service = msg.header("X-LineFacet-Files").and_then(FileService::parse);
            self.conference_caps = conference::parse_caps(msg.header("X-LineFacet-Conference"));
            let mut acts = vec![Action::Registered];
            // every registration answer tells whether another device is in a call (no header = none)
            let (active, device) = in_call(msg.header("X-LineFacet-Devices"));
            acts.push(Action::OtherDeviceCall { active, device });
            acts.push(Action::GroupsCaps(
                msg.header("X-LineFacet-Groups")
                    .map(|h| h.trim().to_string()),
            ));
            acts.push(Action::MessageStatus(
                msg.header("X-LineFacet-Status")
                    .map(|h| h.trim() == "1")
                    .unwrap_or(false),
            ));
            acts.push(Action::SyncHeads {
                settings_rev: msg.header("X-LineFacet-Settings").and_then(|h| {
                    h.split(';')
                        .find_map(|p| p.trim().strip_prefix("rev=")?.trim().parse().ok())
                }),
                sync: msg
                    .header("X-LineFacet-Sync")
                    .map(|h| h.trim().to_string())
                    .filter(|h| h.contains('=')),
            });
            return acts;
        }
        self.registered = false;
        if code == 403 {
            if let Some(u) = conference::parse_upgrade(msg.header("X-LineFacet-Upgrade")) {
                return vec![Action::UpgradeRequired(u)];
            }
            if let Some(t) = device_limit(msg) {
                return vec![Action::DeviceLimit(t)];
            }
        }
        vec![Action::RegisterFailed(code)]
    }

    fn invite_result(&mut self, msg: &Message, code: u16, t: &ClientTx) -> Vec<Action> {
        let ours = self.call.as_ref().map(|d| d.call_id == t.call_id) == Some(true);
        if (200..300).contains(&code) {
            if !ours {
                return self.ack_and_bye(msg);
            }
            let body = String::from_utf8_lossy(&msg.body).to_string();
            let d = self.call.as_mut().unwrap();
            d.remote_hdr = msg.header("To").unwrap_or("").to_string();
            d.remote_tag = param(&d.remote_hdr, "tag").unwrap_or_default();
            if let Some(c) = msg.header("Contact").map(uri_in).filter(|u| !u.is_empty()) {
                d.remote_target = c;
            }
            d.route = msg.header_all("Record-Route").into_iter().rev().collect();
            d.confirmed = true;
            let ack = self.ack_for(t.cseq);
            if let Some(d) = self.call.as_mut() {
                d.ack = Some(ack.clone());
            }
            let mut acts = vec![Action::Send(ack)];
            match sdp::parse_audio_offer(&body) {
                Some(answer) => {
                    let audio = Self::stream_from(&answer, self.audio_key, false);
                    let local_video = self.call.as_ref().and_then(|d| d.local_video);
                    if let Some(d) = self.call.as_mut() {
                        d.remote_video_send = sdp::parse_video(&body)
                            .filter(|v| !v.disabled)
                            .map(|v| sdp::sends(&v.direction))
                            .unwrap_or(false);
                    }
                    let video = self.video_from(&body, local_video);
                    if video.is_none() {
                        if let Some(d) = self.call.as_mut() {
                            d.local_video = None;
                        }
                    }
                    if let Some(d) = self.call.as_mut() {
                        d.audio = Some(audio.clone());
                    }
                    acts.push(Action::Connected { audio, video });
                }
                None => {
                    // An answer we cannot use: end it properly rather than sit in a silent call.
                    acts.extend(self.hangup());
                    acts.push(Action::Ended("对方的媒体设置不兼容".into()));
                    return acts;
                }
            }
            if let Some(info) = conference::parse_info(msg.header("X-LineFacet-Conference")) {
                acts.push(Action::Conference(info));
            }
            return acts;
        }
        let mut acts: Vec<Action> = non2xx_ack(&t.msg, msg).into_iter().collect();
        if !ours {
            return acts; // cancelled by us: 487 is expected and needs no message
        }
        let (asked, rang) = self
            .call
            .take()
            .map(|d| (d.conference, d.rang))
            .unwrap_or((false, false));
        let reason = reason_of(msg);
        if code == 487 {
            acts.push(Action::Ended("已取消".into()));
            return acts;
        }
        if code == 403 && reason.to_ascii_lowercase().contains("register first") {
            acts.push(Action::RegisterAgain);
        }
        if code == 486 {
            let (active, device) = in_call(msg.header("X-LineFacet-Devices"));
            if active {
                // our own extension is busy on another device — not the callee
                let name = if device.is_empty() {
                    "其他设备".to_string()
                } else {
                    device.clone()
                };
                acts.push(Action::OtherDeviceCall { active, device });
                acts.push(Action::Ended(format!(
                    "此分机正在 {name} 上通话，本机暂时不能拨打"
                )));
                return acts;
            }
        }
        acts.push(Action::Failed { code, rang });
        let warning = msg.header("Warning").unwrap_or("");
        let conf = conference::failure(code, &reason, warning)
            .filter(|_| asked || reason.to_ascii_lowercase().contains("conference"));
        acts.push(Action::Ended(match conf {
            // a 488 to a plain extension call is a media problem, not a conference one
            Some(_) if code == 488 && !reason.to_ascii_lowercase().contains("conference") => {
                media_refusal(warning)
            }
            Some(t) => format!("{t}（SIP {code}）"),
            None if code == 488 => media_refusal(warning),
            None => match call_failure(code) {
                Some(t) => format!("{t}（SIP {code}）"),
                None => format!("呼叫失败 {code}"),
            },
        }));
        acts
    }

    fn ack_for(&self, cseq: u32) -> Vec<u8> {
        let d = self.call.as_ref().unwrap();
        let mut m = Message::request("ACK", &d.remote_target);
        m.set("Via", &self.via());
        for r in &d.route {
            m.set("Route", r);
        }
        m.set("Max-Forwards", "70")
            .set("From", &d.local_hdr)
            .set("To", &d.remote_hdr)
            .set("Call-ID", &d.call_id)
            .set("CSeq", &format!("{cseq} ACK"));
        m.serialize()
    }

    fn reinvite_result(
        &mut self,
        msg: &Message,
        code: u16,
        t: &ClientTx,
        change: Change,
    ) -> Vec<Action> {
        if self.call.as_ref().map(|d| d.call_id == t.call_id) != Some(true) {
            return non2xx_ack(&t.msg, msg).into_iter().collect();
        }
        if !(200..300).contains(&code) {
            let mut acts: Vec<Action> = non2xx_ack(&t.msg, msg).into_iter().collect();
            if code == 481 || code == 408 {
                self.call = None;
                acts.push(Action::Ended("通话已断开".into()));
                return acts;
            }
            if let Some(d) = self.call.as_mut() {
                match change {
                    // refused: our camera stays closed; the other side's picture (if any) keeps coming
                    Change::AddVideo => {
                        d.video_send = false;
                        if !d.remote_video_send {
                            d.local_video = None;
                            self.video_key = None;
                        }
                    }
                    Change::DropVideo => d.video_send = true,
                    _ => {}
                }
            }
            acts.push(Action::ReinviteRefused(code));
            return acts;
        }
        let ack = self.ack_for(t.cseq);
        let mut acts = vec![Action::Send(ack)];
        let body = String::from_utf8_lossy(&msg.body).to_string();
        let Some(answer) = sdp::parse_audio_offer(&body) else {
            return acts;
        };
        let held = match change {
            Change::Hold(h) => h,
            _ => self.call.as_ref().map(|d| d.held).unwrap_or(false),
        };
        let remote_was = self
            .call
            .as_ref()
            .map(|d| d.remote_video_send)
            .unwrap_or(false);
        let want_video = match change {
            Change::DropVideo if !remote_was => None,
            _ => self.call.as_ref().and_then(|d| d.local_video),
        };
        let remote_sends = sdp::parse_video(&body)
            .filter(|v| !v.disabled)
            .map(|v| sdp::sends(&v.direction))
            .unwrap_or(false);
        if let Some(d) = self.call.as_mut() {
            d.remote_video_send = remote_sends && want_video.is_some();
        }
        let video = self.video_from(&body, want_video);
        let audio = Self::stream_from(&answer, self.audio_key, held);
        if let Some(d) = self.call.as_mut() {
            d.held = held;
            d.local_video = video.as_ref().and(want_video);
            d.audio = Some(audio.clone());
        }
        acts.push(Action::Connected { audio, video });
        if let Change::Hold(h) = change {
            acts.push(Action::Held(h));
        }
        acts
    }

    fn on_request(&mut self, msg: &Message) -> Vec<Action> {
        let method = msg.method().unwrap_or("").to_string();
        let call_id = msg.header("Call-ID").unwrap_or("").to_string();
        let cseq_text = msg.header("CSeq").unwrap_or("").to_string();
        if method != "ACK" {
            if let Some((_, _, bytes)) = self
                .seen
                .iter()
                .find(|(c, s, _)| *c == call_id && *s == cseq_text)
            {
                return vec![Action::Send(bytes.clone())];
            }
        }
        match method.as_str() {
            "INVITE" => self.on_invite(msg, &call_id),
            "ACK" => {
                if self
                    .uas_ok
                    .as_ref()
                    .map(|u| u.call_id == call_id && cseq_of(msg).0 == u.cseq)
                    == Some(true)
                {
                    self.uas_ok = None;
                }
                vec![]
            }
            "BYE" => {
                let ours = self.call.as_ref().map(|d| d.call_id == call_id) == Some(true);
                if !ours {
                    return vec![Action::Send(self.reply_bytes(
                        msg,
                        481,
                        "Call/Transaction Does Not Exist",
                    ))];
                }
                self.call = None;
                self.uas_ok = None;
                self.txs.retain(|t| t.call_id != call_id);
                let ok = self.reply_bytes(msg, 200, "OK");
                let mut acts = vec![Action::Send(ok)];
                // answered at the same moment on two devices: the later one gets ACK, then this BYE
                match elsewhere(msg) {
                    Some((answered, device)) => {
                        acts.push(Action::Ended(elsewhere_text(answered, &device)));
                        acts.insert(1, Action::Elsewhere { answered, device });
                    }
                    None => acts.push(Action::Ended("对方挂断".into())),
                }
                acts
            }
            "CANCEL" => {
                // the peer withdraws its video request: 200 for the CANCEL, 487 for the held re-INVITE
                let ask_matches = self
                    .video_ask
                    .as_ref()
                    .map(|(ask, _, _)| {
                        ask.header("Call-ID") == Some(call_id.as_str())
                            && cseq_of(ask).0 == cseq_of(msg).0
                    })
                    .unwrap_or(false);
                if ask_matches {
                    let (ask, _, _) = self.video_ask.take().expect("checked");
                    return vec![
                        Action::Send(self.reply_bytes(msg, 200, "OK")),
                        Action::Send(self.reply_bytes(&ask, 487, "Request Terminated")),
                        Action::VideoAskEnded,
                    ];
                }
                let p = self
                    .pending
                    .as_ref()
                    .filter(|p| p.req.header("Call-ID") == Some(call_id.as_str()));
                let Some(p) = p else {
                    let code = if self.call.as_ref().map(|d| d.call_id == call_id) == Some(true) {
                        200
                    } else {
                        481
                    };
                    let reason = if code == 200 {
                        "OK"
                    } else {
                        "Call/Transaction Does Not Exist"
                    };
                    return vec![Action::Send(self.reply_bytes(msg, code, reason))];
                };
                let tag = p.tag.clone();
                let ok = self.reply(msg, 200, "OK", Some(&tag)).serialize();
                self.remember(msg, &ok);
                let mut acts = vec![Action::Send(ok)];
                acts.extend(self.reject(487, "Request Terminated", ""));
                // answered or declined on another device of this extension (RFC 3326 Reason)
                match elsewhere(msg) {
                    Some((answered, device)) => {
                        acts.push(Action::Elsewhere {
                            answered,
                            device: device.clone(),
                        });
                        acts.push(Action::Ended(elsewhere_text(answered, &device)));
                    }
                    None => acts.push(Action::Ended("对方取消".into())),
                }
                acts
            }
            "MESSAGE" => self.on_message(msg),
            "INFO" => {
                let body = String::from_utf8_lossy(&msg.body).to_ascii_lowercase();
                let ok = self.reply_bytes(msg, 200, "OK");
                let mut acts = vec![Action::Send(ok)];
                if body.contains("picture_fast_update") {
                    acts.push(Action::KeyframeRequest);
                }
                acts
            }
            "OPTIONS" | "NOTIFY" | "UPDATE" => vec![Action::Send(self.reply_bytes(msg, 200, "OK"))],
            _ => vec![Action::Send(self.reply_bytes(msg, 501, "Not Implemented"))],
        }
    }

    fn on_invite(&mut self, msg: &Message, call_id: &str) -> Vec<Action> {
        let (cseq, _) = cseq_of(msg);
        // a retransmission of the INVITE that is ringing or that we just answered
        if let Some(p) = self.pending.as_ref() {
            if p.req.header("Call-ID") == Some(call_id) && cseq_of(&p.req).0 == cseq {
                return vec![Action::Send(p.ringing.clone())];
            }
        }
        if let Some(u) = self.uas_ok.as_ref() {
            if u.call_id == call_id && u.cseq == cseq {
                return vec![Action::Send(u.bytes.clone())];
            }
        }
        let in_dialog = self
            .call
            .as_ref()
            .map(|d| d.confirmed && d.call_id == call_id)
            .unwrap_or(false);
        if in_dialog {
            if let Some((ask, trying, _)) = self.video_ask.as_ref() {
                if ask.header("Call-ID") == Some(call_id) && cseq_of(ask).0 == cseq {
                    return vec![Action::Send(trying.clone())]; // retransmission while the user decides
                }
                return vec![Action::Send(self.reply_bytes(msg, 491, "Request Pending"))];
            }
            return self.on_reinvite(msg);
        }
        if self.busy() {
            let mut m = self.reply(msg, 486, "Busy Here", Some(&token(6)));
            m.set("X-LineFacet-Reason", "busy");
            let bytes = m.serialize();
            self.remember(msg, &bytes);
            return vec![Action::Send(bytes)];
        }
        let body = String::from_utf8_lossy(&msg.body).to_string();
        let sdp_ok = msg
            .header("Content-Type")
            .map(|c| c.to_ascii_lowercase().starts_with("application/sdp"))
            .unwrap_or(false);
        let Some(offer) = sdp_ok.then(|| sdp::parse_audio_offer(&body)).flatten() else {
            return vec![Action::Send(self.reply_bytes(
                msg,
                488,
                "Not Acceptable Here",
            ))];
        };
        let from = display_from(msg.header("From").unwrap_or(""));
        let why = self.rules.call(&from);
        if !why.is_empty() {
            // refused before ringing, with the reason for the server's missed-call message
            let mut m = self.reply(msg, 603, "Decline", Some(&token(6)));
            m.set("X-LineFacet-Reason", "blacklist");
            let bytes = m.serialize();
            self.remember(msg, &bytes);
            return vec![
                Action::Send(bytes),
                Action::BlockedCall {
                    from,
                    why: why.into(),
                },
            ];
        }
        let tag = token(6);
        let ringing = self.reply(msg, 180, "Ringing", Some(&tag));
        let mut ringing_msg = ringing;
        ringing_msg.set("Contact", &self.contact());
        let ringing = ringing_msg.serialize();
        let video = sdp::parse_video(&body)
            .map(|v| !v.disabled)
            .unwrap_or(false);
        self.pending = Some(Pending {
            req: msg.clone(),
            tag,
            ringing: ringing.clone(),
            offer,
            since: self.now,
        });
        let mut acts = vec![Action::Send(ringing), Action::Incoming { from, video }];
        if let Some(info) = conference::parse_info(msg.header("X-LineFacet-Conference")) {
            acts.push(Action::Conference(info));
        }
        acts
    }

    /// Whether a peer's video request waits for the user.
    pub fn video_requested(&self) -> bool {
        self.video_ask.is_some()
    }

    /// The user's answer to the other side's video request. Accept: our camera opens too (sendrecv).
    /// Decline: our camera stays closed, but the other side's picture still comes (we answer recvonly):
    /// it chose to show itself, we did not agree to show ourselves.
    pub fn answer_video(&mut self, accept: bool) -> Vec<Action> {
        let Some((msg, _, _)) = self.video_ask.take() else {
            return vec![];
        };
        if let Some(d) = self.call.as_mut() {
            d.video_send = accept;
        }
        self.on_reinvite_now(&msg)
    }

    /// The peer changes the call (hold, video on/off, new address): answer it mirrored, keep our keys. A
    /// request to add video waits for the user (180 Ringing now, the answer when they choose, at most 45 s).
    fn on_reinvite(&mut self, msg: &Message) -> Vec<Action> {
        let body = String::from_utf8_lossy(&msg.body).to_string();
        // The other side opens its camera while ours is closed: ask whether we open ours too. Its picture
        // does not depend on the answer; changes that do not ask for our camera are answered at once.
        let opens = sdp::parse_video(&body)
            .filter(|v| !v.disabled)
            .map(|v| sdp::sends(&v.direction) && sdp::receives(&v.direction))
            .unwrap_or(false);
        let asks_video = opens
            && self
                .call
                .as_ref()
                .map(|d| !d.remote_video_send && !d.video_send)
                .unwrap_or(false)
            && self.accept_video_port.is_some();
        if asks_video {
            let trying = self.reply(msg, 180, "Ringing", None).serialize(); // not cached: the answer follows
            self.video_ask = Some((msg.clone(), trying.clone(), self.now + VIDEO_ASK));
            return vec![Action::Send(trying), Action::VideoRequest];
        }
        self.on_reinvite_now(msg)
    }

    fn on_reinvite_now(&mut self, msg: &Message) -> Vec<Action> {
        let body = String::from_utf8_lossy(&msg.body).to_string();
        if body.trim().is_empty() {
            // offer-less re-INVITE: offer our current media in the 200 (rare; servers use it for refresh)
            let video = self.call.as_ref().and_then(|d| d.local_video);
            let keep = self
                .call
                .as_ref()
                .map(|d| d.has_video_line)
                .unwrap_or(false);
            let held = self.call.as_ref().map(|d| d.held).unwrap_or(false);
            let sending = self.call.as_ref().map(|d| d.video_send).unwrap_or(false);
            let vdir = match (held, sending) {
                (true, _) => "inactive",
                (false, true) => "sendrecv",
                (false, false) => "recvonly",
            };
            let offer = self.new_offer_dirs(
                video,
                keep,
                if held { "inactive" } else { "sendrecv" },
                vdir,
            );
            return self.reinvite_ok(msg, offer, vec![]);
        }
        let Some(offer) = sdp::parse_audio_offer(&body) else {
            return vec![Action::Send(self.reply_bytes(
                msg,
                488,
                "Not Acceptable Here",
            ))];
        };
        let peer_video = sdp::parse_video(&body).filter(|v| !v.disabled);
        let local_video = self.call.as_ref().and_then(|d| d.local_video);
        let peer_sends = peer_video
            .as_ref()
            .map(|v| sdp::sends(&v.direction))
            .unwrap_or(false);
        let we_send =
            peer_video.is_some() && self.call.as_ref().map(|d| d.video_send).unwrap_or(false);
        let keep = match &peer_video {
            None => None,
            // nobody would send a picture: the video section goes
            Some(_) if !peer_sends && !we_send => None,
            Some(_) if local_video.is_some() => local_video,
            Some(_) => self.accept_video_port,
        };
        if let Some(d) = self.call.as_mut() {
            d.remote_video_send = peer_sends && keep.is_some();
            if keep.is_none() {
                d.video_send = false;
            }
        }
        if offer.secure && self.audio_key.is_none() {
            self.audio_key = Some(crate::srtp::new_key());
        }
        if keep.is_some() && local_video.is_none() {
            self.video_key = peer_video
                .as_ref()
                .filter(|v| v.secure)
                .map(|_| crate::srtp::new_key());
        }
        if keep.is_none() {
            self.video_key = None;
        }
        let held = self.call.as_ref().map(|d| d.held).unwrap_or(false);
        let ac = self
            .audio_key
            .filter(|_| offer.secure)
            .map(|k| crypto_like(&k, offer.crypto.as_deref()));
        let vc = self
            .video_key
            .map(|k| crypto_like(&k, peer_video.as_ref().and_then(|v| v.crypto.as_deref())));
        let version = self.call.as_mut().map(|d| {
            d.sdp_version += 1;
            d.sdp_version
        });
        let host = self.acct.local_host.clone();
        let mut answer_offer = offer.clone();
        if held {
            answer_offer.direction = "sendonly".into(); // we stay on hold: answer inactive
        }
        let answer = sdp::build_answer(
            &body,
            &host,
            AUDIO_PORT,
            &answer_offer,
            ac.as_deref(),
            keep.map(|vp| (vp, vc.as_deref(), we_send && !held)),
            version.unwrap_or(2),
        );
        let audio = Self::stream_from(&offer, self.audio_key, held);
        let video = self.video_from(&body, keep);
        if let Some(d) = self.call.as_mut() {
            d.local_video = video.as_ref().and(keep);
            if peer_video.is_some() {
                d.has_video_line = true;
            }
            d.audio = Some(audio.clone());
        }
        self.reinvite_ok(
            msg,
            answer.into_bytes(),
            vec![Action::Connected { audio, video }],
        )
    }

    fn reinvite_ok(&mut self, msg: &Message, body: Vec<u8>, mut after: Vec<Action>) -> Vec<Action> {
        let mut m = self.reply(msg, 200, "OK", None);
        m.set("Contact", &self.contact());
        m.with_body("application/sdp", body);
        let bytes = m.serialize();
        self.uas_ok = Some(UasOk {
            call_id: msg.header("Call-ID").unwrap_or("").to_string(),
            cseq: cseq_of(msg).0,
            bytes: bytes.clone(),
            next_at: self.now + T1,
            interval: T1,
            deadline: self.now + TIMEOUT,
            initial: false,
        });
        let mut acts = vec![Action::Send(bytes)];
        acts.append(&mut after);
        acts
    }

    fn on_message(&mut self, msg: &Message) -> Vec<Action> {
        let from = display_from(msg.header("From").unwrap_or(""));
        let ctype = msg
            .header("Content-Type")
            .unwrap_or("")
            .to_ascii_lowercase();
        let ok = Action::Send(self.reply_bytes(msg, 200, "OK"));
        let body = String::from_utf8_lossy(&msg.body).to_string();
        if ctype.starts_with(conference::CONTENT_TYPE) {
            // member list: answered 200 first, then shown as members — never as a text message
            return vec![ok, Action::ConferenceRoster(body)];
        }
        if ctype.starts_with(LOCATION_CONTENT_TYPE) {
            return vec![ok, Action::Location { from, body }];
        }
        if ctype.starts_with(STATUS_CONTENT_TYPE) {
            // 未读/已读 from the server: 200, silent, never a text message
            let v: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
            let text = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
            let ids: Vec<String> = v
                .get("ids")
                .and_then(|r| r.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str())
                        .filter(|x| x.len() == 32 && x.chars().all(|c| c.is_ascii_hexdigit()))
                        .map(|x| x.to_ascii_lowercase())
                        .collect()
                })
                .unwrap_or_default();
            let state = text("state");
            return if ids.is_empty() || state.is_empty() {
                vec![ok]
            } else {
                vec![
                    ok,
                    Action::Status {
                        state,
                        from: text("from"),
                        to: text("to"),
                        ids,
                    },
                ]
            };
        }
        if ctype.starts_with(GROUP_CONTENT_TYPE) {
            let sent = msg
                .header("X-LineFacet-Sent")
                .map(|h| h.contains("to="))
                .unwrap_or(false);
            let at = msg
                .header("X-LineFacet-Time")
                .and_then(|t| t.trim().parse::<u64>().ok());
            return vec![
                ok,
                Action::Group {
                    from,
                    body,
                    sent,
                    at,
                },
            ];
        }
        if ctype.starts_with("application/vnd.linefacet.session+json") {
            // about this sign-in, from the server: answered 200 first, never shown as a message (§4)
            return match session_event(&body) {
                Some(Session::SignedOut(text)) => {
                    self.registered = false;
                    vec![ok, Action::DeviceLimit(text)]
                }
                Some(Session::InCall { active, device, n }) => {
                    if n != 0 && n < self.in_call_n {
                        return vec![ok]; // older than what we already know
                    }
                    self.in_call_n = n;
                    vec![ok, Action::OtherDeviceCall { active, device }]
                }
                None => vec![ok],
            };
        }
        if ctype.starts_with("application/vnd.linefacet.settings+json")
            || ctype.starts_with("application/vnd.linefacet.sync+json")
        {
            // never a text message
            return vec![
                ok,
                Action::SyncNotice {
                    settings: ctype.contains("settings"),
                    body,
                },
            ];
        }
        // a copy of our own message sent from another device: `X-LineFacet-Sent: to=1203` (§6)
        let sent_to = msg.header("X-LineFacet-Sent").and_then(|h| {
            h.split(';')
                .find_map(|p| p.trim().strip_prefix("to=").map(|t| t.trim().to_string()))
        });
        let outgoing = sent_to.is_some();
        let call_id = msg.header("Call-ID").unwrap_or("").to_string();
        // the message id (docs/server/未读已读与离线消息.md §2); our own copies also carry the server's state
        let (state, receipt) = if outgoing {
            message_state(msg)
        } else {
            (String::new(), false)
        };
        if ctype.starts_with(FILE_CONTENT_TYPE) {
            return match messaging::parse_incoming(&body) {
                Some((info, message)) => {
                    let mid = if outgoing {
                        message_id(&call_id, &self.acct.user)
                    } else {
                        message.to_ascii_lowercase()
                    };
                    vec![
                        ok,
                        Action::File {
                            from,
                            info,
                            message,
                            mid,
                            to: sent_to.filter(|t| !t.is_empty()),
                            state,
                            receipt,
                        },
                    ]
                }
                None => vec![ok],
            };
        }
        if !ctype.is_empty() && !ctype.starts_with("text/") {
            return vec![ok]; // other machine-to-machine content (settings…) is not a text message
        }
        let mid = message_id(&call_id, if outgoing { &self.acct.user } else { &from });
        let id = format!("{}|{}", from, msg.header("Call-ID").unwrap_or(""));
        let at = msg
            .header("X-LineFacet-Time")
            .and_then(|t| t.trim().parse::<u64>().ok())
            .filter(|t| *t > 1_500_000_000 && *t < 4_000_000_000);
        let peer = match sent_to {
            Some(t) if !t.is_empty() => t,
            _ => from,
        };
        let why_block = if outgoing {
            String::new()
        } else {
            self.rules.text(&peer, &body)
        };
        if !why_block.is_empty() {
            return vec![
                ok,
                Action::BlockedSms {
                    from: peer,
                    text: body,
                    why: why_block,
                },
            ];
        }
        vec![
            ok,
            Action::Sms {
                from: peer,
                text: body,
                outgoing,
                at,
                id,
                mid,
                state,
                receipt,
            },
        ]
    }
}

// -------------------------------------------------------------------- helpers

fn cseq_of(m: &Message) -> (u32, String) {
    let c = m.header("CSeq").unwrap_or("");
    let mut it = c.split_whitespace();
    let n = it.next().and_then(|x| x.parse().ok()).unwrap_or(0);
    (n, it.next().unwrap_or("").to_ascii_uppercase())
}

/// ACK for a 3xx–6xx INVITE answer: same Request-URI, top Via and CSeq number as the INVITE.
fn non2xx_ack(inv: &Message, resp: &Message) -> Option<Action> {
    let (num, _) = cseq_of(inv);
    let mut m = Message::request("ACK", inv.start_line.split_whitespace().nth(1)?);
    m.set("Via", inv.header("Via")?).set("Max-Forwards", "70");
    for r in inv.header_all("Route") {
        m.set("Route", &r);
    }
    m.set("From", inv.header("From")?)
        .set("To", resp.header("To").or_else(|| inv.header("To"))?)
        .set("Call-ID", inv.header("Call-ID")?)
        .set("CSeq", &format!("{num} ACK"));
    Some(Action::Send(m.serialize()))
}

/// Our SDES line using the peer's crypto tag (`a=crypto:<tag> …` must match the offer's tag).
fn crypto_like(key: &[u8; 30], peer: Option<&str>) -> String {
    let line = crate::srtp::crypto_line(key);
    match peer.and_then(|p| p.split_whitespace().next()) {
        Some(tag) => format!("{tag}{}", &line[line.find(' ').unwrap_or(0)..]),
        None => line,
    }
}

/// Parameters of `X-LineFacet-Devices` after its first word: `refused;reason=limit;limit=2;type=android`.
fn device_params(h: &str) -> (String, std::collections::HashMap<String, String>) {
    let mut it = h.split(';');
    let first = it.next().unwrap_or("").trim().to_ascii_lowercase();
    let mut map = std::collections::HashMap::new();
    for p in it {
        if let Some((k, v)) = p.split_once('=') {
            map.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    (first, map)
}

/// A device name the server sends: UTF-8 percent-encoded, spaces left as they are.
fn device_name(v: &str) -> String {
    conference::decode(v.trim().trim_matches('"'))
        .chars()
        .filter(|c| !c.is_control())
        .take(80)
        .collect::<String>()
        .trim()
        .to_string()
}

fn type_name(t: &str) -> &'static str {
    match t.to_ascii_lowercase().as_str() {
        "android" => "Android",
        "ios" | "ipados" => "iPhone / iPad",
        "mac" | "macos" => "Mac",
        "windows" => "Windows",
        "linux" => "Linux",
        _ => "其他 SIP 软件",
    }
}

/// `403` + `X-LineFacet-Devices` (§3): replaced, signed-out, refused (limit / type). Never retried by itself.
fn device_limit(msg: &Message) -> Option<String> {
    let (first, p) = device_params(msg.header("X-LineFacet-Devices")?);
    Some(match first.as_str() {
        "replaced" => "此分机已在其他设备登录，本机已退出".to_string(),
        "signed-out" => "管理员已让本机退出登录".to_string(),
        "refused" if p.get("reason").map(|r| r == "type").unwrap_or(false) => {
            let t = p.get("type").map(|t| type_name(t)).unwrap_or("这种设备");
            format!("这个分机不允许在 {t} 上登录，请联系管理员")
        }
        "refused" => {
            let limit: String = p
                .get("limit")
                .map(|l| l.chars().filter(|c| c.is_ascii_digit()).collect())
                .unwrap_or_default();
            match (p.get("type"), limit.is_empty()) {
                (Some(t), false) => format!(
                    "这个分机最多同时在 {limit} 台 {} 设备上登录，请先在其他设备上退出",
                    type_name(t)
                ),
                (None, false) => {
                    format!("这个分机最多同时登录 {limit} 台设备，请先在其他设备上退出")
                }
                _ => "这个分机同时登录的设备已满，请先在其他设备上退出".to_string(),
            }
        }
        _ => "这个分机不能在本机登录，请联系管理员".to_string(),
    })
}

/// `X-LineFacet-Devices: in-call;device=HUAWEI%20Mate%2060` → (true, "HUAWEI Mate 60"); absent → (false, "").
fn in_call(h: Option<&str>) -> (bool, String) {
    match h.map(device_params) {
        Some((first, p)) if first == "in-call" => (
            true,
            p.get("device").map(|d| device_name(d)).unwrap_or_default(),
        ),
        _ => (false, String::new()),
    }
}

/// CANCEL / BYE `Reason: SIP;cause=200` (answered) or `cause=603` (declined) on another device, with
/// `X-LineFacet-Device` naming it.
fn elsewhere(msg: &Message) -> Option<(bool, String)> {
    let r = msg.header("Reason")?.replace(' ', "").to_ascii_lowercase();
    let answered = r.contains("cause=200") || r.contains("completedelsewhere");
    let declined = r.contains("cause=603") || r.contains("declinedelsewhere");
    if !answered && !declined {
        return None;
    }
    Some((
        answered,
        msg.header("X-LineFacet-Device")
            .map(device_name)
            .unwrap_or_default(),
    ))
}

fn elsewhere_text(answered: bool, device: &str) -> String {
    let d = if device.is_empty() {
        "其他设备"
    } else {
        device
    };
    format!("已在 {d} {}", if answered { "接听" } else { "拒接" })
}

enum Session {
    SignedOut(String),
    InCall {
        active: bool,
        device: String,
        n: u64,
    },
}

/// `application/vnd.linefacet.session+json` (§4). Unknown events are ignored.
fn session_event(body: &str) -> Option<Session> {
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    match v.get("event")?.as_str()? {
        "signed-out" => {
            let by = v
                .get("by")
                .and_then(|x| x.as_str())
                .map(device_name)
                .unwrap_or_default();
            Some(Session::SignedOut(
                match v.get("reason").and_then(|x| x.as_str()) {
                    Some("replaced") if !by.is_empty() => {
                        format!("此分机已在 {by} 登录，本机已退出")
                    }
                    Some("replaced") => "此分机已在其他设备登录，本机已退出".to_string(),
                    _ => "管理员已让本机退出登录".to_string(),
                },
            ))
        }
        "in-call" => Some(Session::InCall {
            active: v.get("active").and_then(|x| x.as_bool()).unwrap_or(false),
            device: v
                .get("device")
                .and_then(|x| x.as_str())
                .map(device_name)
                .unwrap_or_default(),
            n: v.get("n").and_then(|x| x.as_u64()).unwrap_or(0),
        }),
        _ => None,
    }
}

/// The Android client's texts for a call that was not connected (`CALL_FAILURES`).
fn call_failure(code: u16) -> Option<&'static str> {
    Some(match code {
        401 | 407 => "分机认证失败",
        403 => "服务器不允许这次呼叫",
        404 | 604 => "号码不存在",
        408 => "对方无应答",
        480 => "对方未注册、不在线或暂时无法接听",
        484 => "号码不完整",
        486 | 600 => "对方正忙",
        488 => "服务器不接受这次通话的语音设置",
        503 => "服务器或线路暂时不可用",
        603 => "对方已拒接",
        _ => return None,
    })
}

/// The spoken prompt (Android's `outcome()`): busy, declined, noanswer, offline, invalid, denied or line.
pub fn outcome(code: u16, rang: bool) -> &'static str {
    match code {
        408 | 480 | 487 if rang => "noanswer",
        408 | 480 | 487 => "offline",
        486 | 600 => "busy",
        603 => "declined",
        404 | 410 | 484 | 604 => "invalid",
        403 => "denied",
        _ => "line",
    }
}

fn media_refusal(warning: &str) -> String {
    let text = warning
        .split_once('"')
        .map(|(_, rest)| rest.trim_end_matches('"').trim().to_string())
        .unwrap_or_default();
    if text.is_empty() {
        "对方不支持这次通话的媒体设置（SIP 488）".into()
    } else {
        format!("媒体设置不被接受：{text}（SIP 488）")
    }
}

/// The expiry the server granted: our Contact's `expires=` or the Expires header.
fn granted_expiry(msg: &Message, host: &str, port: u16) -> Option<u32> {
    let mine = format!("{host}:{port}");
    for c in msg.header_all("Contact") {
        if c.contains(&mine) {
            if let Some(e) = param(&c, "expires").and_then(|e| e.parse().ok()) {
                return Some(e);
            }
        }
    }
    msg.header("Expires").and_then(|e| e.trim().parse().ok())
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
    // parameters after the URI (outside <…>)
    let tail = match header.rfind('>') {
        Some(i) => &header[i + 1..],
        None => header,
    };
    for p in tail.split(';').skip(1) {
        if let Some((k, v)) = p.split_once('=') {
            if k.trim().eq_ignore_ascii_case(name) {
                return Some(v.trim().to_string());
            }
        }
    }
    None
}

fn uri_in(header: &str) -> String {
    if let (Some(a), Some(b)) = (header.find('<'), header.find('>')) {
        if a < b {
            return header[a + 1..b].to_string();
        }
    }
    let s = header.find("sip:").unwrap_or(0);
    let e = header[s..]
        .find([';', ' '])
        .map(|x| s + x)
        .unwrap_or(header.len());
    header[s..e].to_string()
}

fn display_from(header: &str) -> String {
    let u = uri_in(header);
    u.trim_start_matches("sips:")
        .trim_start_matches("sip:")
        .split('@')
        .next()
        .unwrap_or("")
        .to_string()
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

    fn sent(acts: &[Action]) -> Vec<Message> {
        acts.iter()
            .filter_map(|a| match a {
                Action::Send(b) => Message::parse(b).ok(),
                _ => None,
            })
            .collect()
    }

    fn respond(req: &Message, line: &str, extra: &str, body: &str) -> Vec<u8> {
        let mut s = format!("SIP/2.0 {line}\r\n");
        for h in ["Via", "From", "To", "Call-ID", "CSeq"] {
            s.push_str(&format!("{h}: {}\r\n", req.header(h).unwrap()));
        }
        s.push_str(extra);
        s.push_str(&format!("Content-Length: {}\r\n\r\n{body}", body.len()));
        s.into_bytes()
    }

    const CHALLENGE: &str =
        "WWW-Authenticate: Digest realm=\"NexusLink\", nonce=\"abc\", qop=\"auth\"\r\n";

    #[test]
    fn register_digest_and_expiry() {
        let mut e = Engine::new(acct());
        let r = sent(&e.register()).remove(0);
        assert_eq!(r.method(), Some("REGISTER"));
        assert!(r.header("Contact").unwrap().contains("192.168.1.20:5080"));
        let acts = e.on_sip(&respond(&r, "401 Unauthorized", CHALLENGE, ""));
        let a = sent(&acts).remove(0);
        assert!(a.header("Authorization").unwrap().contains("response=\""));
        assert_eq!(a.header("CSeq"), Some("2 REGISTER"));
        let ok = respond(
            &a,
            "200 OK",
            "Contact: <sip:1001@192.168.1.20:5080>;expires=60\r\n",
            "",
        );
        assert_eq!(
            e.on_sip(&ok),
            vec![
                Action::Registered,
                Action::OtherDeviceCall {
                    active: false,
                    device: String::new()
                },
                Action::GroupsCaps(None),
                Action::MessageStatus(false),
                Action::SyncHeads {
                    settings_rev: None,
                    sync: None
                }
            ]
        );
        assert_eq!(e.refresh_after_ms(), 45_000);
        // unregister
        let u = sent(&e.unregister()).remove(0);
        assert_eq!(u.header("Expires"), Some("0"));
        assert_eq!(u.header("Call-ID"), r.header("Call-ID"));
        assert_eq!(
            e.on_sip(&respond(&u, "200 OK", "", "")),
            vec![Action::Unregistered]
        );
    }

    #[test]
    fn message_is_authenticated_and_reported() {
        let mut e = Engine::new(acct());
        let (id, acts) = e.sms("1002", "你好");
        let m = sent(&acts).remove(0);
        assert_eq!(m.body, "你好".as_bytes());
        let acts = e.on_sip(&respond(
            &m,
            "407 Proxy Authentication Required",
            "Proxy-Authenticate: Digest realm=\"NexusLink\", nonce=\"n\"\r\n",
            "",
        ));
        let m2 = sent(&acts).remove(0);
        assert!(m2.header("Proxy-Authorization").is_some());
        assert_eq!(m2.body, "你好".as_bytes());
        assert_eq!(
            e.on_sip(&respond(&m2, "202 Accepted", "", "")),
            vec![Action::MessageResult {
                id,
                code: 202,
                state: String::new(),
                receipt: false
            }]
        );
    }

    #[test]
    fn message_retransmits_then_times_out() {
        let mut e = Engine::new(acct());
        let (id, _) = e.sms("1002", "x");
        assert_eq!(sent(&e.tick(600)).len(), 1);
        assert!(e.tick(700).is_empty());
        assert_eq!(sent(&e.tick(1700)).len(), 1);
        assert_eq!(
            e.tick(40_000),
            vec![Action::MessageResult {
                id,
                code: 408,
                state: String::new(),
                receipt: false
            }]
        );
    }

    fn offer(video: bool, secure: bool) -> String {
        let proto = if secure { "RTP/SAVP" } else { "RTP/AVP" };
        let crypto = if secure {
            "a=crypto:2 AES_CM_128_HMAC_SHA1_80 inline:AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwd\r\n"
        } else {
            ""
        };
        let mut s = format!("v=0\r\no=- 1 1 IN IP4 192.168.1.9\r\ns=-\r\nc=IN IP4 192.168.1.9\r\nt=0 0\r\nm=audio 30000 {proto} 0 8 101\r\na=rtpmap:0 PCMU/8000\r\na=rtpmap:8 PCMA/8000\r\na=rtpmap:101 telephone-event/8000\r\n{crypto}a=sendrecv\r\n");
        if video {
            s.push_str(&format!("m=video 30002 {proto} 96\r\na=rtpmap:96 H264/90000\r\na=fmtp:96 profile-level-id=42e01f;packetization-mode=1\r\n{crypto}"));
        }
        s
    }

    fn incoming(call_id: &str, body: &str) -> Vec<u8> {
        format!("INVITE sip:1001@192.168.1.20:5080 SIP/2.0\r\nVia: SIP/2.0/UDP 192.168.1.9:5060;branch=z9hG4bKs1\r\nVia: SIP/2.0/UDP 10.0.0.7:5070;branch=z9hG4bKphone\r\nRecord-Route: <sip:192.168.1.9;lr>\r\nFrom: <sip:1202@NexusLink>;tag=caller\r\nTo: <sip:1001@NexusLink>\r\nCall-ID: {call_id}\r\nCSeq: 7 INVITE\r\nContact: <sip:1202@192.168.1.9:5060>\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\n\r\n{body}", body.len()).into_bytes()
    }

    #[test]
    fn answer_mirrors_offer_and_waits_for_ack() {
        let mut e = Engine::new(acct());
        let acts = e.on_sip(&incoming("in1", &offer(true, true)));
        let ring = sent(&acts).remove(0);
        assert_eq!(ring.header_all("Via").len(), 2, "every Via is copied");
        let tag = param(ring.header("To").unwrap(), "tag").unwrap();
        assert!(matches!(acts[1], Action::Incoming { video: true, .. }));
        // the retransmitted INVITE rings no second time
        assert_eq!(
            sent(&e.on_sip(&incoming("in1", &offer(true, true))))[0].status(),
            Some(180)
        );
        // answer audio only
        let acts = e.answer(None);
        let ok = sent(&acts).remove(0);
        assert_eq!(ok.status(), Some(200));
        assert_eq!(
            param(ok.header("To").unwrap(), "tag").unwrap(),
            tag,
            "same To-tag as the 180"
        );
        assert_eq!(ok.header_all("Via").len(), 2);
        assert_eq!(ok.header("Record-Route"), Some("<sip:192.168.1.9;lr>"));
        let body = String::from_utf8_lossy(&ok.body).to_string();
        assert!(body.contains("c=IN IP4 192.168.1.20"));
        assert!(body.contains("m=audio 40000 RTP/SAVP 0 101"), "{body}");
        assert!(body.contains("a=crypto:2 AES_CM_128_HMAC_SHA1_80"));
        assert!(body.contains("m=video 0 RTP/SAVP 96"));
        let Action::Connected { audio, video } = &acts[1] else {
            panic!()
        };
        assert_eq!(
            (audio.pt, audio.remote.port, video.is_none()),
            (0, 30000, true)
        );
        assert!(audio.local_key.is_some() && audio.remote_key.is_some());
        // 200 is resent until the ACK
        assert_eq!(sent(&e.tick(600))[0].status(), Some(200));
        let ack = b"ACK sip:1001@192.168.1.20:5080 SIP/2.0\r\nCall-ID: in1\r\nCSeq: 7 ACK\r\nFrom: <sip:1202@NexusLink>;tag=caller\r\n\r\n";
        e.on_sip(ack);
        assert!(e.tick(5000).is_empty());
        // our BYE goes to the Contact through the Record-Route
        let bye = sent(&e.hangup()).remove(0);
        assert_eq!(bye.start_line, "BYE sip:1202@192.168.1.9:5060 SIP/2.0");
        assert_eq!(bye.header("Route"), Some("<sip:192.168.1.9;lr>"));
        assert!(bye.header("From").unwrap().contains(&format!("tag={tag}")));
        assert!(bye.header("To").unwrap().contains("tag=caller"));
    }

    #[test]
    fn cancel_gets_487_and_busy_gets_486() {
        let mut e = Engine::new(acct());
        e.on_sip(&incoming("in2", &offer(false, false)));
        // a second call while this one rings
        let busy = sent(&e.on_sip(&incoming("in3", &offer(false, false)))).remove(0);
        assert_eq!(busy.status(), Some(486));
        let cancel = b"CANCEL sip:1001@192.168.1.20:5080 SIP/2.0\r\nVia: SIP/2.0/UDP 192.168.1.9:5060;branch=z9hG4bKs1\r\nFrom: <sip:1202@NexusLink>;tag=caller\r\nTo: <sip:1001@NexusLink>\r\nCall-ID: in2\r\nCSeq: 7 CANCEL\r\n\r\n";
        let acts = e.on_sip(cancel);
        let out = sent(&acts);
        assert_eq!(out[0].status(), Some(200));
        assert_eq!(out[1].status(), Some(487));
        assert_eq!(out[1].header("CSeq"), Some("7 INVITE"));
        assert_eq!(acts.last(), Some(&Action::Ended("对方取消".into())));
        assert!(!e.busy(), "a new call can ring again");
        assert!(matches!(
            e.on_sip(&incoming("in4", &offer(false, false)))[1],
            Action::Incoming { .. }
        ));
    }

    #[test]
    fn outgoing_call_auth_ack_and_connect() {
        let mut e = Engine::new(acct());
        let inv = sent(&e.invite("1002", None)).remove(0);
        assert!(String::from_utf8_lossy(&inv.body).contains("c=IN IP4 192.168.1.20"));
        // 401: ACK it, retry with credentials
        let acts = e.on_sip(&respond(&inv, "401 Unauthorized", CHALLENGE, ""));
        let out = sent(&acts);
        assert_eq!(out[0].method(), Some("ACK"));
        assert_eq!(out[1].method(), Some("INVITE"));
        let inv2 = out[1].clone();
        assert!(inv2.header("Authorization").is_some());
        assert_eq!(
            e.on_sip(&respond(&inv2, "180 Ringing", "", "")),
            vec![Action::Ringing]
        );
        let ans =
            "v=0\r\nc=IN IP4 192.168.1.9\r\nm=audio 31000 RTP/AVP 8\r\na=rtpmap:8 PCMA/8000\r\n";
        let ok = respond(
            &inv2,
            "200 OK",
            "Contact: <sip:1002@192.168.1.9:5060>\r\nContent-Type: application/sdp\r\n",
            ans,
        )
        .into_iter()
        .collect::<Vec<u8>>();
        let ok = String::from_utf8(ok).unwrap().replace(
            "To: <sip:1002@NexusLink>",
            "To: <sip:1002@NexusLink>;tag=srv",
        );
        let acts = e.on_sip(ok.as_bytes());
        let ack = sent(&acts).remove(0);
        assert_eq!(ack.method(), Some("ACK"));
        assert!(ack.header("To").unwrap().contains("tag=srv"));
        assert!(matches!(&acts[1], Action::Connected { audio, .. } if audio.remote.port == 31000));
        // a retransmitted 200 is ACKed again, without a second Connected
        assert_eq!(e.on_sip(ok.as_bytes()).len(), 1);
    }

    #[test]
    fn hangup_before_answer_cancels_after_provisional() {
        let mut e = Engine::new(acct());
        let inv = sent(&e.invite("1002", None)).remove(0);
        assert!(
            e.hangup().is_empty(),
            "no CANCEL before the server answered at all"
        );
        let acts = e.on_sip(&respond(&inv, "100 Trying", "", ""));
        let c = sent(&acts).remove(0);
        assert_eq!(c.method(), Some("CANCEL"));
        assert_eq!(c.header("Via"), inv.header("Via"));
        // the 487 is ACKed quietly
        let acts = e.on_sip(&respond(&inv, "487 Request Terminated", "", ""));
        assert_eq!(sent(&acts)[0].method(), Some("ACK"));
        assert!(!acts.iter().any(|a| matches!(a, Action::Ended(_))));
    }

    #[test]
    fn late_2xx_after_cancel_is_acked_and_byed() {
        let mut e = Engine::new(acct());
        let inv = sent(&e.invite("1002", None)).remove(0);
        e.on_sip(&respond(&inv, "180 Ringing", "", ""));
        e.hangup();
        let ok = String::from_utf8(respond(
            &inv,
            "200 OK",
            "Contact: <sip:1002@192.168.1.9>\r\n",
            "v=0\r\n",
        ))
        .unwrap()
        .replace(
            "To: <sip:1002@NexusLink>",
            "To: <sip:1002@NexusLink>;tag=late",
        );
        let methods: Vec<_> = sent(&e.on_sip(ok.as_bytes()))
            .iter()
            .map(|m| m.method().unwrap().to_string())
            .collect();
        assert_eq!(methods, ["ACK", "BYE"]);
    }

    #[test]
    fn stray_bye_does_not_end_the_call() {
        let mut e = Engine::new(acct());
        e.on_sip(&incoming("in5", &offer(false, false)));
        e.answer(None);
        let bye = b"BYE sip:1001@x SIP/2.0\r\nVia: SIP/2.0/UDP s;branch=z9hG4bKb\r\nFrom: <sip:1202@N>;tag=o\r\nTo: <sip:1001@N>;tag=p\r\nCall-ID: other\r\nCSeq: 2 BYE\r\n\r\n";
        assert_eq!(sent(&e.on_sip(bye))[0].status(), Some(481));
        assert!(e.busy());
    }

    #[test]
    fn sync_headers_and_notices() {
        let mut e = Engine::new(acct());
        let acts = e.register();
        let Action::Send(b) = &acts[0] else { panic!() };
        let m = Message::parse(b).unwrap();
        assert_eq!(m.header("X-LineFacet-Settings"), Some("1"));
        assert_eq!(m.header("X-LineFacet-Sync"), Some("1"));
        let ok = format!("SIP/2.0 200 OK\r\nVia: {}\r\nFrom: {}\r\nTo: {};tag=s\r\nCall-ID: {}\r\nCSeq: {}\r\nContact: <sip:1001@127.0.0.1:5060>;expires=60\r\nX-LineFacet-Settings: rev=12\r\nX-LineFacet-Sync: contacts=12;calls=340;messages=1288\r\nContent-Length: 0\r\n\r\n",
            m.header("Via").unwrap(), m.header("From").unwrap(), m.header("To").unwrap(), m.header("Call-ID").unwrap(), m.header("CSeq").unwrap());
        let acts = e.on_sip(ok.as_bytes());
        assert!(
            acts.contains(&Action::SyncHeads {
                settings_rev: Some(12),
                sync: Some("contacts=12;calls=340;messages=1288".into())
            }),
            "{acts:?}"
        );
        // a change notice is answered and never becomes a text message
        let n = "MESSAGE sip:1001@x SIP/2.0\r\nVia: SIP/2.0/UDP s;branch=z9hG4bKs\r\nFrom: <sip:sync@NexusLink>;tag=t\r\nTo: <sip:1001@NexusLink>\r\nCall-ID: s1\r\nCSeq: 1 MESSAGE\r\nContent-Type: application/vnd.linefacet.sync+json\r\n\r\n{\"v\":1,\"event\":\"changed\",\"heads\":{\"contacts\":14}}";
        let acts = e.on_sip(n.as_bytes());
        assert!(
            matches!(&acts[0], Action::Send(b) if Message::parse(b).unwrap().status() == Some(200))
        );
        assert!(
            matches!(&acts[1], Action::SyncNotice { settings: false, body } if body.contains("changed"))
        );
        assert_eq!(acts.len(), 2);
        let (_, acts) = e.json_request("sync", "application/vnd.linefacet.sync+json", "{}");
        let Action::Send(b) = &acts[0] else { panic!() };
        assert!(Message::parse(b).unwrap().start_line.contains("sip:sync@"));
    }

    #[test]
    fn message_status_protocol() {
        // the server document's example
        assert_eq!(
            message_id("abc123", "1201"),
            "936e7826613cd02a2b273a6f05362aae"
        );
        let mut e = Engine::new(acct());
        // our text carries the Status header and the Call-ID we chose; a resend uses the same one
        let (id, acts) = e.sms_cid("1202", "你好", "CID-12345678");
        assert_eq!(id, "CID-12345678");
        let Action::Send(b) = &acts[0] else { panic!() };
        let m = Message::parse(b).unwrap();
        assert_eq!(m.header("X-LineFacet-Status"), Some("1"));
        assert_eq!(m.header("Call-ID"), Some("CID-12345678"));
        // the 202 with the server's state
        let ans = format!("SIP/2.0 202 Accepted\r\nVia: {}\r\nFrom: {}\r\nTo: {};tag=s\r\nCall-ID: CID-12345678\r\nCSeq: {}\r\nX-LineFacet-State: waiting\r\nX-LineFacet-Receipt: 1\r\nContent-Length: 0\r\n\r\n",
            m.header("Via").unwrap(), m.header("From").unwrap(), m.header("To").unwrap(), m.header("CSeq").unwrap());
        assert_eq!(
            e.on_sip(ans.as_bytes()),
            vec![Action::MessageResult {
                id: "CID-12345678".into(),
                code: 202,
                state: "waiting".into(),
                receipt: true
            }]
        );
        // a status notice: 200, silent
        let n = "MESSAGE sip:1001@x SIP/2.0\r\nVia: SIP/2.0/UDP s;branch=z9hG4bKn\r\nFrom: <sip:messages@NexusLink>;tag=t\r\nTo: <sip:1001@NexusLink>\r\nCall-ID: n1\r\nCSeq: 1 MESSAGE\r\nContent-Type: application/vnd.linefacet.status+json\r\n\r\n{\"v\":1,\"state\":\"read\",\"from\":\"1001\",\"to\":\"1202\",\"ids\":[\"936E7826613CD02A2B273A6F05362AAE\",\"x\"],\"at\":1}";
        let acts = e.on_sip(n.as_bytes());
        assert!(
            matches!(&acts[0], Action::Send(b) if Message::parse(b).unwrap().status() == Some(200))
        );
        assert_eq!(
            acts[1],
            Action::Status {
                state: "read".into(),
                from: "1001".into(),
                to: "1202".into(),
                ids: vec!["936e7826613cd02a2b273a6f05362aae".into()]
            }
        );
        // the read report goes to sip:messages@server
        let (_, acts) = e.send_status(r#"{"op":"read","ids":[]}"#);
        let Action::Send(b) = &acts[0] else { panic!() };
        let m = Message::parse(b).unwrap();
        assert!(m.start_line.contains("sip:messages@"));
        assert_eq!(m.header("X-LineFacet-Status"), None);
        // a copy of a file we sent from another device: ours, with the id from the Call-ID
        let f = "MESSAGE sip:1001@x SIP/2.0\r\nVia: SIP/2.0/UDP s;branch=z9hG4bKf\r\nFrom: <sip:1001@NexusLink>;tag=t\r\nTo: <sip:1001@NexusLink>\r\nCall-ID: F1\r\nCSeq: 1 MESSAGE\r\nX-LineFacet-Sent: to=1203\r\nX-LineFacet-State: read\r\nX-LineFacet-Receipt: 1\r\nContent-Type: application/vnd.linefacet.file+json\r\n\r\n{\"id\":\"0123456789abcdef0123456789abcdef\",\"name\":\"a.jpg\",\"kind\":\"image\",\"message\":\"M1\"}";
        let acts = e.on_sip(f.as_bytes());
        assert!(
            matches!(&acts[1], Action::File { to: Some(t), mid, state, receipt: true, .. } if t == "1203" && *mid == message_id("F1", "1001") && state == "read"),
            "{acts:?}"
        );
    }

    #[test]
    fn duplicate_message_is_not_shown_twice() {
        let mut e = Engine::new(acct());
        let mut msg = b"MESSAGE sip:1001@NexusLink SIP/2.0\r\nVia: SIP/2.0/UDP s;branch=z9hG4bKm\r\nFrom: <sip:1002@NexusLink>;tag=t\r\nTo: <sip:1001@NexusLink>\r\nCall-ID: m1\r\nCSeq: 1 MESSAGE\r\nContent-Type: text/plain\r\n\r\n".to_vec();
        msg.extend_from_slice("你好".as_bytes());
        let acts = e.on_sip(&msg);
        assert_eq!(
            acts[1],
            Action::Sms {
                from: "1002".into(),
                text: "你好".into(),
                outgoing: false,
                at: None,
                id: "1002|m1".into(),
                mid: message_id("m1", "1002"),
                state: String::new(),
                receipt: false
            }
        );
        let again = e.on_sip(&msg);
        assert_eq!(again.len(), 1);
        assert!(matches!(again[0], Action::Send(_)));
    }

    #[test]
    fn hold_and_dtmf() {
        let mut e = Engine::new(acct());
        e.on_sip(&incoming("in6", &offer(false, false)));
        e.answer(None);
        let info = sent(&e.dtmf('5')).remove(0);
        assert_eq!(info.method(), Some("INFO"));
        assert_eq!(info.body, b"Signal=5\r\nDuration=160\r\n");
        e.on_sip(&respond(&info, "200 OK", "", ""));
        let re = sent(&e.hold(true)).remove(0);
        assert!(String::from_utf8_lossy(&re.body).contains("a=inactive"));
        let ans = "v=0\r\nc=IN IP4 192.168.1.9\r\nm=audio 30000 RTP/AVP 0\r\na=inactive\r\n";
        let acts = e.on_sip(&respond(
            &re,
            "200 OK",
            "Content-Type: application/sdp\r\n",
            ans,
        ));
        assert_eq!(sent(&acts)[0].method(), Some("ACK"));
        assert!(matches!(&acts[1], Action::Connected { audio, .. } if !audio.send));
        assert_eq!(acts[2], Action::Held(true));
    }

    #[test]
    fn live_location_messages() {
        // docs/server/实时位置共享.md: answered 200, never a text message; ours go out with the same type
        let mut e = Engine::new(acct());
        let body = r#"{"v":1,"op":"update","session":"ab12","lat":22.5,"lon":113.9,"acc":8,"time":1798761600}"#;
        let m = format!("MESSAGE sip:1001@x SIP/2.0\r\nVia: SIP/2.0/UDP s;branch=z9hG4bKl\r\nFrom: <sip:1202@NexusLink>;tag=t\r\nTo: <sip:1001@NexusLink>\r\nCall-ID: l1\r\nCSeq: 1 MESSAGE\r\nContent-Type: application/vnd.linefacet.location+json\r\n\r\n{body}");
        let acts = e.on_sip(m.as_bytes());
        assert_eq!(sent(&acts)[0].status(), Some(200));
        assert_eq!(
            acts[1],
            Action::Location {
                from: "1202".into(),
                body: body.into()
            }
        );
        assert_eq!(acts.len(), 2);
        let (_, acts) = e.send_location("1202", r#"{"v":1,"op":"stop","session":"ab12"}"#);
        let out = sent(&acts).remove(0);
        assert_eq!(out.header("Content-Type"), Some(LOCATION_CONTENT_TYPE));
        assert!(out.start_line.starts_with("MESSAGE sip:1202@NexusLink"));
    }

    #[test]
    fn group_messages() {
        // server doc 群组短信: messages come from sip:group-<id>@server, actions go to sip:groups@server
        let mut e = Engine::new(acct());
        let body = r#"{"v":1,"group":"group-1a2b3c4d5e6f","seq":3,"id":"m3","from":"1202","time":1798645017,"kind":"text","text":"hi"}"#;
        let m = format!("MESSAGE sip:1001@x SIP/2.0\r\nVia: SIP/2.0/UDP s;branch=z9hG4bKg\r\nFrom: <sip:group-1a2b3c4d5e6f@NexusLink>;tag=t\r\nTo: <sip:1001@NexusLink>\r\nCall-ID: g1\r\nCSeq: 1 MESSAGE\r\nContent-Type: application/vnd.linefacet.group+json\r\n\r\n{body}");
        let acts = e.on_sip(m.as_bytes());
        assert_eq!(sent(&acts)[0].status(), Some(200));
        assert_eq!(
            acts[1],
            Action::Group {
                from: "group-1a2b3c4d5e6f".into(),
                body: body.into(),
                sent: false,
                at: None
            }
        );
        let (id, acts) = e.group_request(r#"{"op":"list"}"#);
        let out = sent(&acts).remove(0);
        assert_eq!(out.header("Content-Type"), Some(GROUP_CONTENT_TYPE));
        assert!(out.start_line.starts_with("MESSAGE sip:groups@NexusLink"));
        let reply = format!("SIP/2.0 200 OK\r\nVia: {}\r\nFrom: {}\r\nTo: {};tag=s\r\nCall-ID: {}\r\nCSeq: {}\r\nContent-Type: application/vnd.linefacet.group+json\r\n\r\n{{\"ok\":true,\"groups\":[]}}", out.header("Via").unwrap(), out.header("From").unwrap(), out.header("To").unwrap(), out.header("Call-ID").unwrap(), out.header("CSeq").unwrap());
        assert_eq!(
            e.on_sip(reply.as_bytes()),
            vec![Action::GroupAnswer {
                id,
                code: 200,
                body: r#"{"ok":true,"groups":[]}"#.into()
            }]
        );
        let r = sent(&e.register()).remove(0);
        assert_eq!(r.header("X-LineFacet-Groups"), Some("1"));
        let (_, acts) = e.send_file("1202", "0123456789abcdef0123456789abcdef", true);
        assert_eq!(
            sent(&acts)[0].body,
            br#"{"id":"0123456789abcdef0123456789abcdef","voice":true}"#
        );
    }

    #[test]
    fn multi_device_rules() {
        let mut e = Engine::new(acct());
        e.set_instance("6F1C2A9E-0000-4000-8000-0123456789AB");
        e.set_device_info("os=Windows 11; app=0.9.0");
        let r = sent(&e.register()).remove(0);
        assert!(r
            .header("X-Device-Info")
            .unwrap()
            .starts_with("id=6f1c2a9e000040008000"));
        assert!(r
            .header("X-Device-Info")
            .unwrap()
            .ends_with("; os=Windows 11; app=0.9.0"));
        assert_eq!(r.header("X-LineFacet-Sent"), Some("1"));
        assert!(!r.header("Contact").unwrap().contains("instance"));
        // renewals keep the Call-ID
        let r2 = sent(&e.register()).remove(0);
        assert_eq!(r2.header("Call-ID"), r.header("Call-ID"));
        // refusals
        for (h, want) in [
            ("replaced", "已在其他设备登录"),
            ("signed-out", "管理员已让本机退出"),
            ("refused;reason=limit;limit=2;type=android", "2 台 Android"),
            ("refused;reason=limit;limit=3", "最多同时登录 3 台设备"),
            (
                "refused;reason=type;type=ios",
                "不允许在 iPhone / iPad 上登录",
            ),
        ] {
            let r = sent(&e.register()).remove(0);
            let resp = respond(
                &r,
                "403 Forbidden",
                &format!("X-LineFacet-Devices: {h}\r\n"),
                "",
            );
            assert!(
                matches!(&e.on_sip(&resp)[0], Action::DeviceLimit(t) if t.contains(want)),
                "{h}"
            );
        }
        // registration answer tells who is in a call
        let r = sent(&e.register()).remove(0);
        let ok = respond(
            &r,
            "200 OK",
            "X-LineFacet-Devices: in-call;device=HUAWEI%20Mate%2060\r\n",
            "",
        );
        assert_eq!(
            e.on_sip(&ok)[1],
            Action::OtherDeviceCall {
                active: true,
                device: "HUAWEI Mate 60".into()
            }
        );
        // answered / declined on the phone: no missed call, the device is named
        e.on_sip(&incoming("in7", &offer(false, false)));
        let cancel = b"CANCEL sip:1001@x SIP/2.0\r\nVia: SIP/2.0/UDP 192.168.1.9:5060;branch=z9hG4bKs1\r\nFrom: <sip:1202@NexusLink>;tag=caller\r\nTo: <sip:1001@NexusLink>\r\nCall-ID: in7\r\nCSeq: 7 CANCEL\r\nReason: SIP;cause=200;text=\"Call completed elsewhere\"\r\nX-LineFacet-Device: %E4%B9%A6%E6%88%BF Android 14\r\n\r\n";
        let acts = e.on_sip(cancel);
        assert!(acts.contains(&Action::Elsewhere {
            answered: true,
            device: "书房 Android 14".into()
        }));
        assert_eq!(
            acts.last(),
            Some(&Action::Ended("已在 书房 Android 14 接听".into()))
        );
        e.on_sip(&incoming("in8", &offer(false, false)));
        let cancel = b"CANCEL sip:1001@x SIP/2.0\r\nVia: SIP/2.0/UDP 192.168.1.9:5060;branch=z9hG4bKs1\r\nFrom: <sip:1202@NexusLink>;tag=caller\r\nTo: <sip:1001@NexusLink>\r\nCall-ID: in8\r\nCSeq: 7 CANCEL\r\nReason: SIP;cause=603;text=\"Declined elsewhere\"\r\n\r\n";
        assert_eq!(
            e.on_sip(cancel).last(),
            Some(&Action::Ended("已在 其他设备 拒接".into()))
        );
        // session messages
        let sess = |body: &str, cid: &str| {
            format!("MESSAGE sip:1001@x SIP/2.0\r\nVia: SIP/2.0/UDP s;branch=z9hG4bK{cid}\r\nFrom: <sip:session@NexusLink>;tag=t\r\nTo: <sip:1001@NexusLink>\r\nCall-ID: {cid}\r\nCSeq: 1 MESSAGE\r\nContent-Type: application/vnd.linefacet.session+json\r\n\r\n{body}")
        };
        let acts = e.on_sip(sess(r#"{"v":1,"event":"in-call","active":true,"device":"HUAWEI Mate 60 Android 14","n":5}"#, "s1").as_bytes());
        assert_eq!(sent(&acts)[0].status(), Some(200));
        assert_eq!(
            acts[1],
            Action::OtherDeviceCall {
                active: true,
                device: "HUAWEI Mate 60 Android 14".into()
            }
        );
        assert_eq!(
            e.on_sip(sess(r#"{"v":1,"event":"in-call","active":false,"n":4}"#, "s2").as_bytes())
                .len(),
            1,
            "older n ignored"
        );
        let acts = e.on_sip(sess(r#"{"v":1,"event":"signed-out","reason":"replaced","by":"HUAWEI Mate 60 Android 14"}"#, "s3").as_bytes());
        assert_eq!(
            acts[1],
            Action::DeviceLimit("此分机已在 HUAWEI Mate 60 Android 14 登录，本机已退出".into())
        );
        assert_eq!(
            e.on_sip(sess(r#"{"v":1,"event":"future"}"#, "s4").as_bytes())
                .len(),
            1
        );
        // our own extension busy elsewhere
        let inv = sent(&e.invite("1203", None)).remove(0);
        let busy = respond(
            &inv,
            "486 In Call On Another Device",
            "X-LineFacet-Devices: in-call;device=HUAWEI%20Mate%2060\r\n",
            "",
        );
        assert_eq!(
            e.on_sip(&busy).last(),
            Some(&Action::Ended(
                "此分机正在 HUAWEI Mate 60 上通话，本机暂时不能拨打".into()
            ))
        );
        // late delivery and copies of what the phone sent
        let late = "MESSAGE sip:1001@x SIP/2.0\r\nVia: SIP/2.0/UDP s;branch=z9hG4bKl\r\nFrom: <sip:1201@NexusLink>;tag=t\r\nTo: <sip:1001@NexusLink>\r\nCall-ID: L1\r\nCSeq: 1 MESSAGE\r\nX-LineFacet-Time: 1798645017\r\nContent-Type: text/plain\r\n\r\nhi";
        assert_eq!(
            e.on_sip(late.as_bytes())[1],
            Action::Sms {
                from: "1201".into(),
                text: "hi".into(),
                outgoing: false,
                at: Some(1798645017),
                id: "1201|L1".into(),
                mid: message_id("L1", "1201"),
                state: String::new(),
                receipt: false
            }
        );
        let copy = "MESSAGE sip:1001@x SIP/2.0\r\nVia: SIP/2.0/UDP s;branch=z9hG4bKc\r\nFrom: <sip:1001@NexusLink>;tag=t\r\nTo: <sip:1001@NexusLink>\r\nCall-ID: cp1\r\nCSeq: 1 MESSAGE\r\nX-LineFacet-Sent: to=1203\r\nX-LineFacet-Time: 1798645017\r\nContent-Type: text/plain\r\n\r\nhi";
        assert!(
            matches!(&e.on_sip(copy.as_bytes())[1], Action::Sms { from, outgoing: true, .. } if from == "1203")
        );
    }

    #[test]
    fn blacklist_refuses_without_ringing() {
        let mut e = Engine::new(acct());
        e.set_rules(crate::block::Rules {
            on: true,
            calls: true,
            sms: true,
            numbers: vec!["1202".into()],
            ..Default::default()
        });
        let acts = e.on_sip(&incoming("bl1", &offer(false, false)));
        let r = sent(&acts).remove(0);
        assert_eq!(r.status(), Some(603));
        assert_eq!(r.header("X-LineFacet-Reason"), Some("blacklist"));
        assert!(matches!(&acts[1], Action::BlockedCall { why, .. } if why == "黑名单"));
        assert!(!e.busy());
    }
}
