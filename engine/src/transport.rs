//! Transport driver: routes the call engine's outbound bytes to a packet sink (the app's UDP socket),
//! surfaces call events to the UI, and runs the timers (re-registration, keep-alive, SIP retransmission).
//! Time is passed in (`now_ms`) and the sink is a trait, so the driver is unit-testable without sockets.

use crate::call::{Account, Action, Engine, Stream};
use crate::conference::{Caps, Info, Upgrade};
use crate::messaging::{FileInfo, FileService};

/// Where outbound SIP bytes go (a UDP socket connected to the server in the app).
pub trait PacketSink {
    fn send(&mut self, data: &[u8]);
}

/// UI-facing events (the engine's [`Action`]s minus the raw sends, which the driver handles).
#[derive(Debug, PartialEq)]
pub enum Event {
    Registered {
        files: Option<FileService>,
        /// Server-mixed conferences offered (None = hide the conference buttons).
        conference: Option<Caps>,
    },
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
    Sms {
        from: String,
        text: String,
        outgoing: bool,
        /// original time of a late delivery (unix seconds)
        at: Option<u64>,
        /// From + Call-ID, for de-duplication across deliveries
        id: String,
        /// the message id named in status notices
        mid: String,
        /// of a copy of our own message: the server's state and receipt flag
        state: String,
        receipt: bool,
    },
    /// Live location (JSON) from an extension.
    Location {
        from: String,
        body: String,
    },
    /// A group message (JSON), see [`crate::call::Action::Group`].
    Group {
        from: String,
        body: String,
        sent: bool,
        at: Option<u64>,
    },
    /// Another device of this extension is (no longer) in a call.
    OtherDeviceCall {
        active: bool,
        device: String,
    },
    /// The ringing call was answered / declined on another device (not missed).
    Elsewhere {
        answered: bool,
        device: String,
    },
    File {
        from: String,
        info: FileInfo,
        message: String,
        mid: String,
        /// a copy of a file we sent from another device: the recipient
        to: Option<String>,
        state: String,
        receipt: bool,
    },
    /// A status notice from the server (read / expired / unsupported / cancelled).
    Status {
        state: String,
        from: String,
        to: String,
        ids: Vec<String>,
    },
    /// Whether this server keeps offline messages and reports 未读/已读.
    MessageStatus(bool),
    /// The final answer to a message we sent (2xx = accepted by the server), with its state.
    MessageResult {
        id: String,
        code: u16,
        state: String,
        receipt: bool,
    },
    GroupAnswer {
        id: String,
        code: u16,
        body: String,
    },
    GroupsCaps(Option<String>),
    /// Below the server's minimum version: show the update prompt; re-registering has stopped.
    UpgradeRequired(Upgrade),
    Conference(Info),
    ConferenceRoster(String),
    ConferenceRefused(String),
    Held(bool),
    ReinviteRefused(u16),
    KeyframeRequest,
    /// The peer asks for video; answer with `answer_video`.
    VideoRequest,
    VideoAskEnded,
    VideoWaiting,
    /// Too many devices signed in to this extension (server text). Re-registering has stopped.
    DeviceLimit(String),
    BlockedCall {
        from: String,
        why: String,
    },
    BlockedSms {
        from: String,
        text: String,
        why: String,
    },
    /// Shared settings changed on the server (version): fetch them.
    SyncHeads {
        settings_rev: Option<u64>,
        sync: Option<String>,
    },
    SyncNotice {
        settings: bool,
        body: String,
    },
    /// Our call failed with this code (see `call::outcome` for the spoken prompt).
    Failed {
        code: u16,
        rang: bool,
    },
}

const RETRY_MS: u64 = 30_000; // registration failed (network, server down): try again
const KEEPALIVE_MS: u64 = 25_000; // keeps the NAT/firewall mapping open, like Android

pub struct Driver<S: PacketSink> {
    engine: Engine,
    sink: S,
    now: u64,
    reregister_at: Option<u64>,
    keepalive_at: u64,
    events: Vec<Event>,
}

impl<S: PacketSink> Driver<S> {
    pub fn new(account: Account, sink: S) -> Self {
        Driver {
            engine: Engine::new(account),
            sink,
            now: 0,
            reregister_at: None,
            keepalive_at: KEEPALIVE_MS,
            events: Vec::new(),
        }
    }

    pub fn sink(&self) -> &S {
        &self.sink
    }

    pub fn is_registered(&self) -> bool {
        self.engine.is_registered()
    }

    pub fn busy(&self) -> bool {
        self.engine.busy()
    }

    /// Run the engine's actions: send the bytes, keep the events, follow the registration results.
    fn run(&mut self, acts: Vec<Action>) {
        for a in acts {
            let ev = match a {
                Action::Send(bytes) => {
                    self.sink.send(&bytes);
                    continue;
                }
                Action::Registered => {
                    self.reregister_at = Some(self.now + self.engine.refresh_after_ms());
                    Event::Registered {
                        files: self.engine.file_service(),
                        conference: self.engine.conference_caps(),
                    }
                }
                Action::Unregistered => {
                    self.reregister_at = None;
                    Event::Unregistered
                }
                Action::RegisterFailed(c) => {
                    self.reregister_at = Some(self.now + RETRY_MS);
                    Event::RegisterFailed(c)
                }
                Action::UpgradeRequired(u) => {
                    self.reregister_at = None; // no automatic re-login until the user retries
                    Event::UpgradeRequired(u)
                }
                Action::RegisterAgain => {
                    self.reregister_at = Some(self.now);
                    continue;
                }
                Action::Ringing => Event::Ringing,
                Action::Connected { audio, video } => Event::Connected { audio, video },
                Action::Incoming { from, video } => Event::Incoming { from, video },
                Action::Ended(r) => Event::Ended(r),
                Action::Sms {
                    from,
                    text,
                    outgoing,
                    at,
                    id,
                    mid,
                    state,
                    receipt,
                } => Event::Sms {
                    from,
                    text,
                    outgoing,
                    at,
                    id,
                    mid,
                    state,
                    receipt,
                },
                Action::OtherDeviceCall { active, device } => {
                    Event::OtherDeviceCall { active, device }
                }
                Action::Elsewhere { answered, device } => Event::Elsewhere { answered, device },
                Action::Group {
                    from,
                    body,
                    sent,
                    at,
                } => Event::Group {
                    from,
                    body,
                    sent,
                    at,
                },
                Action::Location { from, body } => Event::Location { from, body },
                Action::Failed { code, rang } => Event::Failed { code, rang },
                Action::SyncHeads { settings_rev, sync } => Event::SyncHeads { settings_rev, sync },
                Action::SyncNotice { settings, body } => Event::SyncNotice { settings, body },
                Action::BlockedCall { from, why } => Event::BlockedCall { from, why },
                Action::BlockedSms { from, text, why } => Event::BlockedSms { from, text, why },
                Action::DeviceLimit(t) => {
                    self.reregister_at = None;
                    Event::DeviceLimit(t)
                }
                Action::File {
                    from,
                    info,
                    message,
                    mid,
                    to,
                    state,
                    receipt,
                } => Event::File {
                    from,
                    info,
                    message,
                    mid,
                    to,
                    state,
                    receipt,
                },
                Action::Status {
                    state,
                    from,
                    to,
                    ids,
                } => Event::Status {
                    state,
                    from,
                    to,
                    ids,
                },
                Action::MessageStatus(b) => Event::MessageStatus(b),
                Action::MessageResult {
                    id,
                    code,
                    state,
                    receipt,
                } => Event::MessageResult {
                    id,
                    code,
                    state,
                    receipt,
                },
                Action::GroupAnswer { id, code, body } => Event::GroupAnswer { id, code, body },
                Action::GroupsCaps(c) => Event::GroupsCaps(c),
                Action::Conference(i) => Event::Conference(i),
                Action::ConferenceRoster(b) => Event::ConferenceRoster(b),
                Action::ConferenceRefused(t) => Event::ConferenceRefused(t),
                Action::Held(h) => Event::Held(h),
                Action::ReinviteRefused(c) => Event::ReinviteRefused(c),
                Action::KeyframeRequest => Event::KeyframeRequest,
                Action::VideoRequest => Event::VideoRequest,
                Action::VideoAskEnded => Event::VideoAskEnded,
                Action::VideoWaiting => Event::VideoWaiting,
            };
            self.events.push(ev);
        }
    }

    /// Events produced since the last call (by commands, packets and timers).
    pub fn take_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }

    pub fn register(&mut self, now_ms: u64) {
        self.now = self.now.max(now_ms);
        let a = self.engine.register();
        self.reregister_at = Some(self.now + RETRY_MS); // until the answer reschedules it
        self.run(a);
    }

    /// Sign out: remove the binding so the server stops routing calls here.
    pub fn unregister(&mut self) {
        let a = self.engine.unregister();
        self.reregister_at = None;
        self.run(a);
    }

    pub fn set_device_info(&mut self, info: &str) {
        self.engine.set_device_info(info);
    }

    pub fn set_register_headers(&mut self, headers: Vec<(String, String)>) {
        self.engine.set_register_headers(headers);
    }

    pub fn set_rules(&mut self, rules: crate::block::Rules) {
        self.engine.set_rules(rules);
    }

    pub fn set_instance(&mut self, uuid: &str) {
        self.engine.set_instance(uuid);
    }

    pub fn set_invite_headers(&mut self, headers: Vec<(String, String)>) {
        self.engine.set_invite_headers(headers);
    }

    /// The user's answer to the peer's video request.
    pub fn answer_video(&mut self, accept: bool) {
        let acts = self.engine.answer_video(accept);
        self.run(acts);
    }

    pub fn cancel_video(&mut self) {
        let acts = self.engine.cancel_video();
        self.run(acts);
    }

    pub fn set_accept_video_port(&mut self, port: Option<u16>) {
        self.engine.set_accept_video_port(port);
    }

    pub fn dial(&mut self, target: &str, video: Option<u16>) {
        let a = self.engine.invite(target, video);
        self.run(a);
    }

    pub fn dial_conference(&mut self, target: &str, video: Option<u16>) {
        let a = self.engine.invite_conference(target, video);
        self.run(a);
    }

    pub fn conference_control(&mut self, id: &str, body: &str) {
        let a = self.engine.conference_control(id, body);
        self.run(a);
    }

    pub fn answer(&mut self, video: Option<u16>) {
        let a = self.engine.answer(video);
        self.run(a);
    }

    pub fn decline(&mut self) {
        let a = self.engine.decline();
        self.run(a);
    }

    /// Refuse the ringing call with a reason the server records (e.g. 603 + "blacklist").
    pub fn reject(&mut self, code: u16, reason: &str, note: &str) {
        let a = self.engine.reject(code, reason, note);
        self.run(a);
    }

    pub fn hangup(&mut self) {
        let a = self.engine.hangup();
        self.run(a);
    }

    /// Returns the message id reported back in [`Event::MessageResult`].
    pub fn sms(&mut self, target: &str, text: &str) -> String {
        let (id, a) = self.engine.sms(target, text);
        self.run(a);
        id
    }

    /// A JSON request to sip:<user>@server; the answer comes back in [`Event::GroupAnswer`] with this id.
    pub fn json_request(&mut self, user: &str, ctype: &str, body: &str) -> String {
        let (id, a) = self.engine.json_request(user, ctype, body);
        self.run(a);
        id
    }

    /// A group action to sip:groups@server; the answer comes back in [`Event::GroupAnswer`] with this id.
    pub fn group_request(&mut self, body: &str) -> String {
        let (id, a) = self.engine.group_request(body);
        self.run(a);
        id
    }

    /// A text with this Call-ID (sent again with the same one).
    pub fn sms_cid(&mut self, target: &str, text: &str, cid: &str) -> String {
        let (id, a) = self.engine.sms_cid(target, text, cid);
        self.run(a);
        id
    }

    pub fn send_file_cid(&mut self, target: &str, id: &str, voice: bool, cid: &str) -> String {
        let (i, a) = self.engine.send_file_cid(target, id, voice, cid);
        self.run(a);
        i
    }

    /// An op for the server's message status service (`{"op":"read","ids":[…]}`).
    pub fn send_status(&mut self, body: &str) -> String {
        let (id, a) = self.engine.send_status(body);
        self.run(a);
        id
    }

    /// Live location sharing; the answer comes back in [`Event::MessageResult`] with this id.
    pub fn send_location(&mut self, target: &str, body: &str) -> String {
        let (id, a) = self.engine.send_location(target, body);
        self.run(a);
        id
    }

    pub fn send_file(&mut self, target: &str, id: &str, voice: bool) -> String {
        let (mid, a) = self.engine.send_file(target, id, voice);
        self.run(a);
        mid
    }

    pub fn add_video(&mut self, video_port: u16) {
        let a = self.engine.add_video(video_port);
        self.run(a);
    }

    pub fn drop_video(&mut self) {
        let a = self.engine.drop_video();
        self.run(a);
    }

    pub fn hold(&mut self, on: bool) {
        let a = self.engine.hold(on);
        self.run(a);
    }

    pub fn dtmf(&mut self, digit: char) {
        let a = self.engine.dtmf(digit);
        self.run(a);
    }

    /// Feed an inbound UDP datagram; returns every pending event (auto-sending any replies).
    pub fn on_packet(&mut self, data: &[u8]) -> Vec<Event> {
        let a = self.engine.on_sip(data);
        self.run(a);
        self.take_events()
    }

    /// Call periodically (every ~100–200 ms): retransmissions, re-registration, keep-alive.
    pub fn tick(&mut self, now_ms: u64) -> Vec<Event> {
        self.now = self.now.max(now_ms);
        let a = self.engine.tick(self.now);
        self.run(a);
        if let Some(at) = self.reregister_at {
            if self.now >= at {
                self.register(self.now);
            }
        }
        if self.now >= self.keepalive_at {
            self.keepalive_at = self.now + KEEPALIVE_MS;
            if self.engine.is_registered() {
                self.sink.send(b"\r\n\r\n");
            }
        }
        self.take_events()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sip::Message;

    #[derive(Default)]
    struct Collect {
        sent: Vec<Vec<u8>>,
    }
    impl PacketSink for Collect {
        fn send(&mut self, data: &[u8]) {
            self.sent.push(data.to_vec());
        }
    }

    fn account() -> Account {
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

    fn last(d: &Driver<Collect>) -> Message {
        Message::parse(d.sink.sent.last().unwrap()).unwrap()
    }

    /// The server's answer to `req` (headers echoed, To-tag added).
    fn answer_to(req: &Message, line: &str, extra: &str, body: &str) -> Vec<u8> {
        let mut s = format!("SIP/2.0 {line}\r\n");
        for h in ["Via", "From", "Call-ID", "CSeq"] {
            s.push_str(&format!("{h}: {}\r\n", req.header(h).unwrap()));
        }
        let to = req.header("To").unwrap();
        let to = if to.contains("tag=") || line.starts_with("100") {
            to.to_string()
        } else {
            format!("{to};tag=srv")
        };
        s.push_str(&format!(
            "To: {to}\r\n{extra}Content-Length: {}\r\n\r\n{body}",
            body.len()
        ));
        s.into_bytes()
    }

    const SDP: &str = "v=0\r\no=- 0 0 IN IP4 1.2.3.4\r\ns=-\r\nc=IN IP4 1.2.3.4\r\nt=0 0\r\nm=audio 5000 RTP/AVP 8 0\r\n";
    const SDP_CT: &str = "Content-Type: application/sdp\r\n";

    fn registered(conf: bool) -> Driver<Collect> {
        let mut d = Driver::new(account(), Collect::default());
        d.set_device_info("os=Linux; app=0.9.0");
        d.register(0);
        let r = last(&d);
        assert_eq!(r.header("X-Device-Info"), Some("os=Linux; app=0.9.0"));
        let extra = if conf {
            "X-LineFacet-Conference: video=1;max=20\r\n"
        } else {
            ""
        };
        let ev = d.on_packet(&answer_to(&r, "200 OK", extra, ""));
        assert!(matches!(ev[0], Event::Registered { .. }));
        d
    }

    fn connected_call(d: &mut Driver<Collect>, target: &str) -> Message {
        d.dial(target, None);
        let inv = last(d);
        let ev = d.on_packet(&answer_to(
            &inv,
            "200 OK",
            &format!("Contact: <sip:{target}@1.2.3.4:5060>\r\n{SDP_CT}"),
            SDP,
        ));
        assert!(ev.iter().any(|e| matches!(e, Event::Connected { .. })));
        inv
    }

    #[test]
    fn register_refresh_and_keepalive() {
        let mut d = registered(false);
        let n = d.sink.sent.len();
        d.tick(1000);
        assert_eq!(d.sink.sent.len(), n);
        d.tick(26_000);
        assert_eq!(d.sink.sent.last().unwrap(), b"\r\n\r\n");
        let n = d.sink.sent.len();
        d.tick(91_000); // 3/4 of the 120 s granted
        assert!(d.sink.sent[n..].iter().any(|p| p.starts_with(b"REGISTER ")));
    }

    #[test]
    fn failed_registration_is_retried() {
        let mut d = Driver::new(account(), Collect::default());
        d.register(0);
        let r = last(&d);
        assert_eq!(
            d.on_packet(&answer_to(&r, "503 Service Unavailable", "", "")),
            vec![Event::RegisterFailed(503)]
        );
        d.tick(31_000);
        assert_eq!(last(&d).method(), Some("REGISTER"));
    }

    #[test]
    fn mid_call_video_upgrade_and_downgrade() {
        let mut d = registered(false);
        connected_call(&mut d, "13800138000");
        d.add_video(40002);
        let re = last(&d);
        assert_eq!(re.method(), Some("INVITE"));
        assert!(String::from_utf8_lossy(&re.body).contains("m=video 40002"));
        let ans = format!("{SDP}m=video 6000 RTP/AVP 96\r\na=rtpmap:96 H264/90000\r\n");
        let ev = d.on_packet(&answer_to(&re, "200 OK", SDP_CT, &ans));
        assert_eq!(last(&d).method(), Some("ACK"));
        assert!(ev
            .iter()
            .any(|e| matches!(e, Event::Connected { video: Some(_), .. })));
        d.drop_video();
        let re = last(&d);
        // the other side still shows its picture: we close only our camera (recvonly)
        assert!(String::from_utf8_lossy(&re.body).contains("a=recvonly"));
        // a refused re-INVITE keeps the call
        let ev = d.on_packet(&answer_to(&re, "488 Not Acceptable Here", "", ""));
        assert_eq!(ev, vec![Event::ReinviteRefused(488)]);
        assert!(d.busy());
    }

    #[test]
    fn phone_video_request_asks_the_user() {
        // the exact re-INVITE body the Android client sends when a voice call asks for video
        let mut d = registered(false);
        d.set_accept_video_port(Some(40002));
        let inv = connected_call(&mut d, "1202");
        let call_id = inv.header("Call-ID").unwrap();
        let body = "v=0\r\no=NexusLink o1 2 IN IP4 10.0.0.9\r\ns=NexusLink call\r\nc=IN IP4 10.0.0.9\r\nt=0 0\r\nm=audio 40000 RTP/AVP 0\r\na=rtpmap:0 PCMU/8000\r\na=ptime:20\r\na=sendrecv\r\na=rtcp:40001\r\nm=video 40002 RTP/AVP 96\r\nc=IN IP4 10.0.0.9\r\nb=AS:1500\r\na=rtpmap:96 H264/90000\r\na=fmtp:96 profile-level-id=42e01f;packetization-mode=1\r\na=rtcp-fb:96 nack pli\r\na=rtcp-fb:96 ccm fir\r\na=rtcp:40003\r\na=sendrecv\r\n";
        let reinv = format!("INVITE sip:1001@192.168.1.20:5080 SIP/2.0\r\nVia: SIP/2.0/UDP s;branch=z9hG4bKp\r\nFrom: <sip:1202@NexusLink>;tag=srv\r\nTo: {}\r\nCall-ID: {call_id}\r\nCSeq: 9 INVITE\r\n{SDP_CT}\r\n{body}", inv.header("From").unwrap());
        let ev = d.on_packet(reinv.as_bytes());
        assert!(ev.contains(&Event::VideoRequest), "{ev:?}");
        assert_eq!(last(&d).status(), Some(180));
    }

    #[test]
    fn inbound_reinvite_does_not_ring_again_and_accepts_video() {
        let mut d = registered(false);
        d.set_accept_video_port(Some(40002));
        let inv = connected_call(&mut d, "1202");
        let call_id = inv.header("Call-ID").unwrap();
        let reinv = format!("INVITE sip:1001@192.168.1.20:5080 SIP/2.0\r\nVia: SIP/2.0/UDP s;branch=z9hG4bKr\r\nFrom: <sip:1202@NexusLink>;tag=srv\r\nTo: {}\r\nCall-ID: {call_id}\r\nCSeq: 9 INVITE\r\n{SDP_CT}\r\n{SDP}m=video 6000 RTP/AVP 96\r\nc=IN IP4 1.2.3.4\r\na=rtpmap:96 H264/90000\r\na=sendrecv\r\n", inv.header("From").unwrap());
        let ev = d.on_packet(reinv.as_bytes());
        assert!(!ev.iter().any(|e| matches!(e, Event::Incoming { .. })));
        // the user is asked first; the re-INVITE gets 180 Ringing (also for its retransmission)
        assert!(ev.contains(&Event::VideoRequest));
        assert_eq!(last(&d).status(), Some(180));
        d.on_packet(reinv.as_bytes());
        assert_eq!(last(&d).status(), Some(180));
        d.answer_video(true);
        assert!(d
            .take_events()
            .iter()
            .any(|e| matches!(e, Event::Connected { video: Some(_), .. })));
        let ok = last(&d);
        assert_eq!(ok.status(), Some(200));
        assert!(String::from_utf8_lossy(&ok.body).contains("m=video 40002"));
    }

    #[test]
    fn declined_video_request_keeps_voice() {
        let mut d = registered(false);
        d.set_accept_video_port(Some(40002));
        let inv = connected_call(&mut d, "1202");
        let call_id = inv.header("Call-ID").unwrap();
        let reinv = format!("INVITE sip:1001@192.168.1.20:5080 SIP/2.0\r\nVia: SIP/2.0/UDP s;branch=z9hG4bKr\r\nFrom: <sip:1202@NexusLink>;tag=srv\r\nTo: {}\r\nCall-ID: {call_id}\r\nCSeq: 9 INVITE\r\n{SDP_CT}\r\n{SDP}m=video 6000 RTP/AVP 96\r\nc=IN IP4 1.2.3.4\r\na=rtpmap:96 H264/90000\r\na=sendrecv\r\n", inv.header("From").unwrap());
        d.on_packet(reinv.as_bytes());
        d.answer_video(false);
        let ok = last(&d);
        assert_eq!(ok.status(), Some(200));
        // declined: our camera stays closed, but the asking side's picture still reaches us
        let body = String::from_utf8_lossy(&ok.body).to_string();
        assert!(body.contains("m=video 40002") && body.contains("a=recvonly"));
        let ev = d.take_events();
        assert!(ev
            .iter()
            .any(|e| matches!(e, Event::Connected { video: Some(v), .. } if !v.send && v.recv)));
        // the peer closes its video later (recvonly): nobody sends, the video section goes
        let close = reinv
            .replace("CSeq: 9 INVITE", "CSeq: 10 INVITE")
            .replace("a=sendrecv\r\n", "a=recvonly\r\n");
        let _ = d.on_packet(close.as_bytes());
        assert!(String::from_utf8_lossy(&last(&d).body).contains("m=video 0 "));
    }

    #[test]
    fn each_side_decides_about_its_own_camera() {
        // we ask for video, the other side declines (answers recvonly): it sees us, we do not see it
        let mut d = registered(false);
        connected_call(&mut d, "1202");
        d.add_video(40002);
        let re = last(&d);
        let ans =
            format!("{SDP}m=video 6000 RTP/AVP 96\r\na=rtpmap:96 H264/90000\r\na=recvonly\r\n");
        let ev = d.on_packet(&answer_to(&re, "200 OK", SDP_CT, &ans));
        assert!(ev
            .iter()
            .any(|e| matches!(e, Event::Connected { video: Some(v), .. } if v.send && !v.recv)));

        // accepted, then the other side closes its video: we keep sending, we no longer see it
        let mut d = registered(false);
        d.set_accept_video_port(Some(40002));
        let inv = connected_call(&mut d, "1202");
        let call_id = inv.header("Call-ID").unwrap();
        let from = inv.header("From").unwrap();
        let reinv = format!("INVITE sip:1001@192.168.1.20:5080 SIP/2.0\r\nVia: SIP/2.0/UDP s;branch=z9hG4bKr\r\nFrom: <sip:1202@NexusLink>;tag=srv\r\nTo: {from}\r\nCall-ID: {call_id}\r\nCSeq: 9 INVITE\r\n{SDP_CT}\r\n{SDP}m=video 6000 RTP/AVP 96\r\nc=IN IP4 1.2.3.4\r\na=rtpmap:96 H264/90000\r\na=sendrecv\r\n");
        d.on_packet(reinv.as_bytes());
        d.answer_video(true);
        let _ = d.take_events();
        let close = reinv
            .replace("CSeq: 9 INVITE", "CSeq: 10 INVITE")
            .replace("a=sendrecv\r\n", "a=recvonly\r\n");
        let ev = d.on_packet(close.as_bytes());
        assert!(!ev.contains(&Event::VideoRequest));
        assert!(String::from_utf8_lossy(&last(&d).body).contains("a=sendonly"));
        assert!(ev
            .iter()
            .any(|e| matches!(e, Event::Connected { video: Some(v), .. } if v.send && !v.recv)));
        // it opens its video again: no question (our camera is on), both see each other
        let open = reinv.replace("CSeq: 9 INVITE", "CSeq: 11 INVITE");
        let ev = d.on_packet(open.as_bytes());
        assert!(!ev.contains(&Event::VideoRequest));
        assert!(ev
            .iter()
            .any(|e| matches!(e, Event::Connected { video: Some(v), .. } if v.send && v.recv)));
        // we close ours while it still shows its picture: recvonly, we keep seeing it
        d.drop_video();
        let re = last(&d);
        let body = String::from_utf8_lossy(&re.body).to_string();
        assert!(
            body.contains("m=video 40002") && body.contains("a=recvonly"),
            "{}",
            re.start_line.clone() + &body
        );
        let ans =
            format!("{SDP}m=video 6000 RTP/AVP 96\r\na=rtpmap:96 H264/90000\r\na=sendonly\r\n");
        let ev = d.on_packet(&answer_to(&re, "200 OK", SDP_CT, &ans));
        assert!(ev
            .iter()
            .any(|e| matches!(e, Event::Connected { video: Some(v), .. } if !v.send && v.recv)));
    }

    #[test]
    fn peer_withdraws_video_request() {
        let mut d = registered(false);
        d.set_accept_video_port(Some(40002));
        let inv = connected_call(&mut d, "1202");
        let call_id = inv.header("Call-ID").unwrap();
        let from = inv.header("From").unwrap();
        let reinv = format!("INVITE sip:1001@192.168.1.20:5080 SIP/2.0\r\nVia: SIP/2.0/UDP s;branch=z9hG4bKr\r\nFrom: <sip:1202@NexusLink>;tag=srv\r\nTo: {from}\r\nCall-ID: {call_id}\r\nCSeq: 9 INVITE\r\n{SDP_CT}\r\n{SDP}m=video 6000 RTP/AVP 96\r\nc=IN IP4 1.2.3.4\r\na=rtpmap:96 H264/90000\r\na=sendrecv\r\n");
        d.on_packet(reinv.as_bytes());
        let cancel = format!("CANCEL sip:1001@192.168.1.20:5080 SIP/2.0\r\nVia: SIP/2.0/UDP s;branch=z9hG4bKr\r\nFrom: <sip:1202@NexusLink>;tag=srv\r\nTo: {from}\r\nCall-ID: {call_id}\r\nCSeq: 9 CANCEL\r\nContent-Length: 0\r\n\r\n");
        let ev = d.on_packet(cancel.as_bytes());
        assert!(ev.contains(&Event::VideoAskEnded));
        assert_eq!(last(&d).status(), Some(487));
        assert!(d.busy());
    }

    #[test]
    fn our_video_request_waits_and_can_be_withdrawn() {
        let mut d = registered(false);
        connected_call(&mut d, "1202");
        d.add_video(40002);
        let re = last(&d);
        let ev = d.on_packet(&answer_to(&re, "180 Ringing", "", ""));
        assert_eq!(ev, vec![Event::VideoWaiting]);
        d.cancel_video();
        let c = last(&d);
        assert_eq!(c.method(), Some("CANCEL"));
        let ev = d.on_packet(&answer_to(&re, "487 Request Terminated", "", ""));
        assert_eq!(ev, vec![Event::ReinviteRefused(487)]);
        assert!(d.busy());
    }

    #[test]
    fn conference_flow() {
        let mut d = registered(true);
        d.dial_conference("1202*1203", None);
        let inv = last(&d);
        assert!(inv
            .start_line
            .starts_with("INVITE sip:1202*1203@NexusLink SIP/2.0"));
        assert_eq!(inv.header("X-LineFacet-Conference"), Some("1"));
        let extra = format!("Contact: <sip:meet-1a2b3c4d@1.2.3.4:5060;transport=udp>\r\nX-LineFacet-Conference: id=meet-1a2b3c4d;owner=1001;members=1001,1202,1203\r\n{SDP_CT}");
        let ev = d.on_packet(&answer_to(&inv, "200 OK", &extra, SDP));
        assert!(ev.contains(&Event::Conference(Info {
            id: "meet-1a2b3c4d".into(),
            owner: "1001".into(),
            members: vec!["1001".into(), "1202".into(), "1203".into()]
        })));
        let roster = "{\"v\":1,\"conference\":\"meet-1a2b3c4d\",\"owner\":\"1001\",\"members\":[]}";
        let msg = format!("MESSAGE sip:1001@1.2.3.4 SIP/2.0\r\nVia: SIP/2.0/UDP s;branch=z9hG4bKm\r\nFrom: <sip:meet-1a2b3c4d@NexusLink>;tag=m\r\nTo: <sip:1001@NexusLink>\r\nCall-ID: r1\r\nCSeq: 1 MESSAGE\r\nContent-Type: application/vnd.linefacet.conference+json\r\n\r\n{roster}");
        assert_eq!(
            d.on_packet(msg.as_bytes()),
            vec![Event::ConferenceRoster(roster.into())]
        );
        assert_eq!(last(&d).status(), Some(200));
        d.conference_control("meet-1a2b3c4d", &crate::conference::remove_body("1203"));
        let ctl = last(&d);
        assert!(ctl
            .start_line
            .starts_with("MESSAGE sip:meet-1a2b3c4d@NexusLink SIP/2.0"));
        assert_eq!(ctl.body, br#"{"action":"remove","numbers":["1203"]}"#);
        assert_eq!(
            d.on_packet(&answer_to(&ctl, "403 Owner Only", "", "")),
            vec![Event::ConferenceRefused("只有主持人可以操作".into())]
        );
        d.hangup();
        let bye = last(&d);
        assert_eq!(
            bye.start_line,
            "BYE sip:meet-1a2b3c4d@1.2.3.4:5060;transport=udp SIP/2.0"
        );
        assert_eq!(bye.header("To"), Some("<sip:1202*1203@NexusLink>;tag=srv"));
    }

    #[test]
    fn conference_refusals_and_plain_488() {
        let mut d = registered(true);
        d.dial("1202", None);
        let inv = last(&d);
        assert_eq!(inv.header("X-LineFacet-Conference"), Some("1"));
        assert_eq!(
            d.on_packet(&answer_to(&inv, "404 Conference Ended", "", "")),
            vec![
                Event::Failed {
                    code: 404,
                    rang: false
                },
                Event::Ended("会议已结束（SIP 404）".into())
            ]
        );
        d.dial("1203", None);
        let inv = last(&d);
        let ev = d.on_packet(&answer_to(
            &inv,
            "488 Not Acceptable Here",
            "Warning: 304 server \"SRTP required\"\r\n",
            "",
        ));
        assert_eq!(
            ev[1..],
            vec![Event::Ended(
                "媒体设置不被接受：SRTP required（SIP 488）".into()
            )]
        );
        d.dial("13800138000", None); // outside number: never asks
        assert!(last(&d).header("X-LineFacet-Conference").is_none());
    }

    #[test]
    fn minimum_version_and_register_first() {
        let mut d = Driver::new(account(), Collect::default());
        d.register(0);
        let r = last(&d);
        let ev = d.on_packet(&answer_to(
            &r,
            "403 \u{7248}\u{672c}\u{592a}\u{4f4e}",
            "X-LineFacet-Upgrade: required;platform=desktop;minimum=0.7.0;current=0.6.0\r\n",
            "",
        ));
        match &ev[..] {
            [Event::UpgradeRequired(u)] => assert_eq!(u.minimum, "0.7.0"),
            other => panic!("{other:?}"),
        }
        let n = d.sink.sent.len();
        d.tick(600_000);
        assert_eq!(d.sink.sent.len(), n, "must not re-register by itself");
        let mut d = registered(true);
        d.dial("1202", None);
        let inv = last(&d);
        d.on_packet(&answer_to(&inv, "403 Register First", "", ""));
        d.tick(1);
        assert_eq!(last(&d).method(), Some("REGISTER"));
    }

    #[test]
    fn answered_incoming_call_starts_media() {
        let mut d = registered(false);
        let inv = b"INVITE sip:1001@192.168.1.20:5080 SIP/2.0\r\nVia: SIP/2.0/UDP 192.168.1.9:5060;branch=z9hG4bKx\r\nFrom: <sip:1202@NexusLink>;tag=t2\r\nTo: <sip:1001@NexusLink>\r\nCall-ID: c1\r\nCSeq: 1 INVITE\r\nContact: <sip:1202@192.168.1.9:5060>\r\nContent-Type: application/sdp\r\n\r\nv=0\r\nc=IN IP4 192.168.1.9\r\nm=audio 30000 RTP/AVP 8\r\n";
        assert_eq!(
            d.on_packet(inv),
            vec![Event::Incoming {
                from: "1202".into(),
                video: false
            }]
        );
        d.answer(None);
        let ev = d.take_events();
        assert!(matches!(&ev[0], Event::Connected { audio, .. } if audio.remote.port == 30000));
        assert_eq!(last(&d).status(), Some(200));
    }

    #[test]
    fn sms_result_and_unregister() {
        let mut d = registered(false);
        let id = d.sms("1202", "hi");
        let m = last(&d);
        assert_eq!(
            d.on_packet(&answer_to(&m, "200 OK", "", "")),
            vec![Event::MessageResult {
                id,
                code: 200,
                state: String::new(),
                receipt: false
            }]
        );
        d.unregister();
        let u = last(&d);
        assert_eq!(u.header("Expires"), Some("0"));
        assert_eq!(
            d.on_packet(&answer_to(&u, "200 OK", "", "")),
            vec![Event::Unregistered]
        );
        let n = d.sink.sent.len();
        d.tick(500_000);
        assert!(d.sink.sent[n..].iter().all(|p| !p.starts_with(b"REGISTER")));
    }
}
