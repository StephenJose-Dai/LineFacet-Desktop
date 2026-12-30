//! Transport driver: routes the call engine's outbound bytes to a packet sink (the app's UDP socket),
//! surfaces call events to the UI, and runs the re-registration timer. Time is passed in (`now_ms`) and
//! the sink is a trait, so the whole driver is unit-testable without real sockets or clocks. The app
//! wraps it with a `UdpSocket` on a thread; nothing here allocates per packet beyond the message bytes.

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
        message: String,
    },
    /// Below the server's minimum version: show the update prompt; re-registering has stopped.
    UpgradeRequired(Upgrade),
    /// The current or ringing call is a conference.
    Conference(Info),
    /// Member-list JSON for the current conference.
    ConferenceRoster(String),
    /// A conference control was refused.
    ConferenceRefused(String),
}

const REREGISTER_MS: u64 = 90_000; // re-REGISTER well before the 120s expiry

pub struct Driver<S: PacketSink> {
    engine: Engine,
    sink: S,
    reregister_at: Option<u64>,
}

impl<S: PacketSink> Driver<S> {
    pub fn new(account: Account, sink: S) -> Self {
        Driver {
            engine: Engine::new(account),
            sink,
            reregister_at: None,
        }
    }

    pub fn register(&mut self, now_ms: u64) {
        let bytes = self.engine.register();
        self.sink.send(&bytes);
        self.reregister_at = Some(now_ms + REREGISTER_MS);
    }

    /// `X-Device-Info` sent with every REGISTER (`os=…; app=…`).
    pub fn set_device_info(&mut self, info: &str) {
        self.engine.set_device_info(info);
    }

    /// Start a conference: target is `1202*1203*…`.
    pub fn dial_conference(&mut self, target: &str, video: Option<u16>) {
        let bytes = self.engine.invite_conference(target, video);
        self.sink.send(&bytes);
    }

    /// Conference control MESSAGE (body from `conference::{invite,mute,remove,end}_body`).
    pub fn conference_control(&mut self, id: &str, body: &str) {
        if let Some(bytes) = self.engine.conference_control(id, body) {
            self.sink.send(&bytes);
        }
    }

    pub fn dial(&mut self, target: &str, video: Option<u16>) {
        let bytes = self.engine.invite(target, video);
        self.sink.send(&bytes);
    }

    pub fn answer(&mut self, video: Option<u16>) {
        if let Some(bytes) = self.engine.answer(video) {
            self.sink.send(&bytes);
        }
    }

    pub fn decline(&mut self) {
        if let Some(bytes) = self.engine.decline() {
            self.sink.send(&bytes);
        }
    }

    pub fn hangup(&mut self) {
        if let Some(bytes) = self.engine.hangup() {
            self.sink.send(&bytes);
        }
    }

    pub fn sms(&mut self, target: &str, text: &str) {
        let bytes = self.engine.sms(target, text);
        self.sink.send(&bytes);
    }

    /// Send a file message referencing an already-uploaded file id.
    pub fn send_file(&mut self, target: &str, id: &str) {
        let bytes = self.engine.send_file(target, id);
        self.sink.send(&bytes);
    }

    /// Upgrade the current voice call to video (re-INVITE). `video_port` is the local video RTP port.
    pub fn add_video(&mut self, video_port: u16) {
        if let Some(bytes) = self.engine.add_video(video_port) {
            self.sink.send(&bytes);
        }
    }

    /// Downgrade the current video call back to voice (re-INVITE).
    pub fn drop_video(&mut self) {
        if let Some(bytes) = self.engine.drop_video() {
            self.sink.send(&bytes);
        }
    }

    /// Accept a peer's mid-call add-video on this local port (None declines, staying audio).
    pub fn set_accept_video_port(&mut self, port: Option<u16>) {
        self.engine.set_accept_video_port(port);
    }

    /// Feed an inbound UDP datagram; returns the UI events it produced (auto-sending any replies).
    pub fn on_packet(&mut self, data: &[u8]) -> Vec<Event> {
        let mut events = Vec::new();
        for action in self.engine.on_sip(data) {
            match action {
                Action::Send(bytes) => self.sink.send(&bytes),
                Action::Registered => events.push(Event::Registered {
                    files: self.engine.file_service(),
                    conference: self.engine.conference_caps(),
                }),
                Action::UpgradeRequired(u) => {
                    self.reregister_at = None; // no automatic re-login until the user retries
                    events.push(Event::UpgradeRequired(u))
                }
                Action::RegisterAgain => self.reregister_at = Some(0), // on the next tick
                Action::Conference(i) => events.push(Event::Conference(i)),
                Action::ConferenceRoster(b) => events.push(Event::ConferenceRoster(b)),
                Action::ConferenceRefused(t) => events.push(Event::ConferenceRefused(t)),
                Action::RegisterFailed(c) => events.push(Event::RegisterFailed(c)),
                Action::Ringing => events.push(Event::Ringing),
                Action::Connected { audio, video } => {
                    events.push(Event::Connected { audio, video })
                }
                Action::Incoming { from, video } => events.push(Event::Incoming { from, video }),
                Action::Ended(r) => events.push(Event::Ended(r)),
                Action::Sms { from, text } => events.push(Event::Sms { from, text }),
                Action::File {
                    from,
                    info,
                    message,
                } => events.push(Event::File {
                    from,
                    info,
                    message,
                }),
            }
        }
        events
    }

    /// Call periodically; re-registers when the timer elapses.
    pub fn tick(&mut self, now_ms: u64) {
        if let Some(at) = self.reregister_at {
            if now_ms >= at {
                self.register(now_ms);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn register_then_reregister_on_timer() {
        let mut d = Driver::new(account(), Collect::default());
        d.register(0);
        // 401 challenge -> driver auto-sends an authed REGISTER
        let ev = d.on_packet(b"SIP/2.0 401 Unauthorized\r\nCSeq: 1 REGISTER\r\nWWW-Authenticate: Digest realm=\"NexusLink\", nonce=\"n\", qop=\"auth\"\r\n\r\n");
        assert!(ev.is_empty());
        let ev = d.on_packet(b"SIP/2.0 200 OK\r\nCSeq: 2 REGISTER\r\n\r\n");
        assert_eq!(
            ev,
            vec![Event::Registered {
                files: None,
                conference: None
            }]
        );
        // before the timer: no new REGISTER; after it: a fresh one
        let before = d.sink.sent.len();
        d.tick(1000);
        assert_eq!(d.sink.sent.len(), before);
        d.tick(REREGISTER_MS + 1);
        assert_eq!(d.sink.sent.len(), before + 1);
    }

    /// Establish an outbound audio call, then verify add_video/drop_video send in-dialog re-INVITEs with the
    /// right video section, and that an incoming in-dialog re-INVITE renegotiates instead of ringing again.
    #[test]
    fn mid_call_video_upgrade_and_downgrade() {
        let mut d = Driver::new(account(), Collect::default());
        d.register(0);
        d.on_packet(b"SIP/2.0 200 OK\r\nCSeq: 1 REGISTER\r\n\r\n");
        d.dial("1002", None);
        // 200 OK establishes the call (To tag + Contact + minimal audio SDP).
        let ok = b"SIP/2.0 200 OK\r\nFrom: <sip:1001@NexusLink>;tag=x\r\nTo: <sip:1002@NexusLink>;tag=T2\r\nContact: <sip:1002@1.2.3.4:5060>\r\nCall-ID: c\r\nCSeq: 2 INVITE\r\nContent-Type: application/sdp\r\n\r\nv=0\r\no=- 0 0 IN IP4 1.2.3.4\r\ns=-\r\nc=IN IP4 1.2.3.4\r\nt=0 0\r\nm=audio 5000 RTP/AVP 8 0\r\n";
        let ev = d.on_packet(ok);
        assert!(ev
            .iter()
            .any(|e| matches!(e, Event::Connected { video: None, .. })));

        // add_video -> re-INVITE offering m=video on our port
        let before = d.sink.sent.len();
        d.add_video(40002);
        assert_eq!(d.sink.sent.len(), before + 1);
        let reinv = String::from_utf8_lossy(d.sink.sent.last().unwrap()).to_string();
        assert!(reinv.starts_with("INVITE"));
        assert!(reinv.contains("m=video 40002"));

        // drop_video -> re-INVITE offering m=video 0
        let before = d.sink.sent.len();
        d.drop_video();
        assert_eq!(d.sink.sent.len(), before + 1);
        let reinv = String::from_utf8_lossy(d.sink.sent.last().unwrap()).to_string();
        assert!(reinv.contains("m=video 0"));
    }

    #[test]
    fn inbound_reinvite_does_not_ring_again() {
        let mut d = Driver::new(account(), Collect::default());
        d.register(0);
        d.on_packet(b"SIP/2.0 200 OK\r\nCSeq: 1 REGISTER\r\n\r\n");
        d.dial("1002", None);
        let ok = b"SIP/2.0 200 OK\r\nFrom: <sip:1001@NexusLink>;tag=x\r\nTo: <sip:1002@NexusLink>;tag=T2\r\nContact: <sip:1002@1.2.3.4:5060>\r\nCall-ID: c\r\nCSeq: 2 INVITE\r\nContent-Type: application/sdp\r\n\r\nv=0\r\no=- 0 0 IN IP4 1.2.3.4\r\ns=-\r\nc=IN IP4 1.2.3.4\r\nt=0 0\r\nm=audio 5000 RTP/AVP 8 0\r\n";
        d.on_packet(ok);
        // Find the Call-ID the engine generated for this call (the peer's re-INVITE reuses it).
        let invite = d
            .sink
            .sent
            .iter()
            .map(|b| String::from_utf8_lossy(b).to_string())
            .find(|s| s.starts_with("INVITE"))
            .unwrap();
        let call_id = invite
            .lines()
            .find_map(|l| l.strip_prefix("Call-ID: "))
            .unwrap()
            .trim()
            .to_string();
        // An in-dialog re-INVITE (same Call-ID) must be answered 200 and renegotiated, not re-rung.
        let reinv = format!("INVITE sip:1001@NexusLink SIP/2.0\r\nVia: SIP/2.0/UDP s;branch=z9hG4bKr\r\nFrom: <sip:1002@NexusLink>;tag=T2\r\nTo: <sip:1001@NexusLink>;tag=x\r\nCall-ID: {call_id}\r\nCSeq: 9 INVITE\r\nContent-Type: application/sdp\r\n\r\nv=0\r\no=- 0 0 IN IP4 1.2.3.4\r\ns=-\r\nc=IN IP4 1.2.3.4\r\nt=0 0\r\nm=audio 5000 RTP/AVP 8 0\r\n");
        let ev = d.on_packet(reinv.as_bytes());
        assert!(!ev.iter().any(|e| matches!(e, Event::Incoming { .. })));
        assert!(ev.iter().any(|e| matches!(e, Event::Connected { .. })));
        let reply = String::from_utf8_lossy(d.sink.sent.last().unwrap()).to_string();
        assert!(reply.contains("200 OK"));
    }

    #[test]
    fn accepts_peer_added_video() {
        let mut d = Driver::new(account(), Collect::default());
        d.set_accept_video_port(Some(40002));
        d.register(0);
        d.on_packet(b"SIP/2.0 200 OK\r\nCSeq: 1 REGISTER\r\n\r\n");
        d.dial("1002", None);
        let ok = b"SIP/2.0 200 OK\r\nFrom: <sip:1001@NexusLink>;tag=x\r\nTo: <sip:1002@NexusLink>;tag=T2\r\nContact: <sip:1002@1.2.3.4:5060>\r\nCall-ID: c\r\nCSeq: 2 INVITE\r\nContent-Type: application/sdp\r\n\r\nv=0\r\no=- 0 0 IN IP4 1.2.3.4\r\ns=-\r\nc=IN IP4 1.2.3.4\r\nt=0 0\r\nm=audio 5000 RTP/AVP 8 0\r\n";
        d.on_packet(ok);
        let call_id = d
            .sink
            .sent
            .iter()
            .map(|b| String::from_utf8_lossy(b).to_string())
            .find(|s| s.starts_with("INVITE"))
            .unwrap()
            .lines()
            .find_map(|l| l.strip_prefix("Call-ID: "))
            .unwrap()
            .trim()
            .to_string();
        // Peer adds video mid-call; we accept on our port and report video.
        let reinv = format!("INVITE sip:1001@NexusLink SIP/2.0\r\nVia: SIP/2.0/UDP s;branch=z9hG4bKr\r\nFrom: <sip:1002@NexusLink>;tag=T2\r\nTo: <sip:1001@NexusLink>;tag=x\r\nCall-ID: {call_id}\r\nCSeq: 9 INVITE\r\nContent-Type: application/sdp\r\n\r\nv=0\r\no=- 0 0 IN IP4 1.2.3.4\r\ns=-\r\nc=IN IP4 1.2.3.4\r\nt=0 0\r\nm=audio 5000 RTP/AVP 8 0\r\nm=video 6000 RTP/AVP 96\r\nc=IN IP4 1.2.3.4\r\na=rtpmap:96 H264/90000\r\na=sendrecv\r\n");
        let ev = d.on_packet(reinv.as_bytes());
        assert!(ev
            .iter()
            .any(|e| matches!(e, Event::Connected { video: Some(_), .. })));
        let reply = String::from_utf8_lossy(d.sink.sent.last().unwrap()).to_string();
        assert!(reply.contains("200 OK"));
        assert!(reply.contains("m=video 40002"));
    }

    fn sent(d: &Driver<Collect>) -> String {
        String::from_utf8_lossy(d.sink.sent.last().unwrap()).to_string()
    }
    fn call_id_of(wire: &str) -> String {
        wire.lines()
            .find_map(|l| l.strip_prefix("Call-ID: "))
            .unwrap()
            .trim()
            .to_string()
    }
    const SDP: &str = "Content-Type: application/sdp\r\n\r\nv=0\r\no=- 0 0 IN IP4 1.2.3.4\r\ns=-\r\nc=IN IP4 1.2.3.4\r\nt=0 0\r\nm=audio 5000 RTP/AVP 8 0\r\n";

    fn registered_with_conferences() -> Driver<Collect> {
        let mut d = Driver::new(account(), Collect::default());
        d.set_device_info("os=Linux; app=0.6.0");
        d.register(0);
        assert!(sent(&d).contains("X-Device-Info: os=Linux; app=0.6.0"));
        let ev = d.on_packet(
            b"SIP/2.0 200 OK\r\nCSeq: 1 REGISTER\r\nX-LineFacet-Conference: video=1;max=20\r\n\r\n",
        );
        assert_eq!(
            ev,
            vec![Event::Registered {
                files: None,
                conference: Some(Caps {
                    video: true,
                    max: Some(20)
                })
            }]
        );
        d
    }

    /// Conference per the server document: INVITE 1202*1203 with the member-list header, 200 carries the
    /// id and Contact=meet-…, members arrive as MESSAGE (not SMS), controls go to the id, refusals surface.
    #[test]
    fn conference_flow() {
        let mut d = registered_with_conferences();
        d.dial_conference("1202*1203", None);
        let inv = sent(&d);
        assert!(inv.starts_with("INVITE sip:1202*1203@NexusLink SIP/2.0"));
        assert!(inv.contains("X-LineFacet-Conference: 1"));
        let ok = format!("SIP/2.0 200 OK\r\nFrom: <sip:1001@NexusLink>;tag=x\r\nTo: <sip:1202*1203@NexusLink>;tag=M\r\nContact: <sip:meet-1a2b3c4d@1.2.3.4:5060;transport=udp>\r\nX-LineFacet-Conference: id=meet-1a2b3c4d;owner=1001;members=1001,1202,1203\r\nCall-ID: {}\r\nCSeq: 2 INVITE\r\n{SDP}", call_id_of(&inv));
        let ev = d.on_packet(ok.as_bytes());
        assert!(ev.iter().any(|e| matches!(e, Event::Connected { .. })));
        assert!(ev.contains(&Event::Conference(Info {
            id: "meet-1a2b3c4d".into(),
            owner: "1001".into(),
            members: vec!["1001".into(), "1202".into(), "1203".into()]
        })));
        // Member list MESSAGE: answered 200, surfaced as a roster, never as an SMS.
        let roster = "{\"v\":1,\"conference\":\"meet-1a2b3c4d\",\"owner\":\"1001\",\"members\":[]}";
        let msg = format!("MESSAGE sip:1001@1.2.3.4 SIP/2.0\r\nVia: SIP/2.0/UDP s;branch=z9hG4bKm\r\nFrom: <sip:meet-1a2b3c4d@NexusLink>;tag=m\r\nTo: <sip:1001@NexusLink>\r\nCall-ID: r1\r\nCSeq: 1 MESSAGE\r\nContent-Type: application/vnd.linefacet.conference+json\r\n\r\n{roster}");
        let ev = d.on_packet(msg.as_bytes());
        assert_eq!(ev, vec![Event::ConferenceRoster(roster.into())]);
        assert!(sent(&d).starts_with("SIP/2.0 200 OK"));
        // Control MESSAGE to the conference id; a refusal is reported.
        d.conference_control("meet-1a2b3c4d", &crate::conference::remove_body("1203"));
        let ctl = sent(&d);
        assert!(ctl.starts_with("MESSAGE sip:meet-1a2b3c4d@NexusLink SIP/2.0"));
        assert!(ctl.contains("Content-Type: application/vnd.linefacet.conference+json"));
        assert!(ctl.ends_with(r#"{"action":"remove","numbers":["1203"]}"#));
        let refused = format!(
            "SIP/2.0 403 Owner Only\r\nCall-ID: {}\r\nCSeq: 9 MESSAGE\r\n\r\n",
            call_id_of(&ctl)
        );
        assert_eq!(
            d.on_packet(refused.as_bytes()),
            vec![Event::ConferenceRefused("只有主持人可以操作".into())]
        );
        // Leaving: BYE goes to the conference Contact, with the original To.
        d.hangup();
        let bye = sent(&d);
        assert!(bye.starts_with("BYE sip:meet-1a2b3c4d@1.2.3.4:5060;transport=udp SIP/2.0"));
        assert!(bye.contains("To: <sip:1202*1203@NexusLink>;tag=M"));
    }

    #[test]
    fn conference_refusals_and_extension_calls() {
        let mut d = registered_with_conferences();
        d.dial("1202", None); // extension: asks for the member list (fixed rooms show members too)
        assert!(sent(&d).contains("X-LineFacet-Conference: 1"));
        let inv = sent(&d);
        let ended = format!(
            "SIP/2.0 404 Conference Ended\r\nCall-ID: {}\r\nCSeq: 2 INVITE\r\n\r\n",
            call_id_of(&inv)
        );
        assert_eq!(
            d.on_packet(ended.as_bytes()),
            vec![Event::Ended("会议已结束（SIP 404）".into())]
        );
        d.dial("13800138000", None); // outside number: never asks
        assert!(!sent(&d).contains("X-LineFacet-Conference"));
    }

    #[test]
    fn conference_invitation_is_answered_with_member_list_header() {
        let mut d = registered_with_conferences();
        let ev = d.on_packet(b"INVITE sip:1001@NexusLink SIP/2.0\r\nVia: SIP/2.0/UDP s;branch=z9hG4bKx\r\nFrom: <sip:1201@NexusLink>;tag=t2\r\nTo: <sip:1001@NexusLink>\r\nCall-ID: c9\r\nCSeq: 1 INVITE\r\nX-LineFacet-Conference: id=meet-9;owner=1201;members=1201,1001\r\n\r\n");
        assert!(ev.contains(&Event::Incoming {
            from: "1201".into(),
            video: false
        }));
        assert!(ev
            .iter()
            .any(|e| matches!(e, Event::Conference(i) if i.id == "meet-9")));
        d.answer(None);
        let ok = sent(&d);
        assert!(ok.starts_with("SIP/2.0 200 OK"));
        assert!(ok.contains("X-LineFacet-Conference: 1"));
    }

    /// Below the minimum version: an update prompt, no automatic re-login; `403 Register First` re-registers.
    #[test]
    fn minimum_version() {
        let mut d = Driver::new(account(), Collect::default());
        d.register(0);
        let ev = d.on_packet(b"SIP/2.0 403 \xe7\x89\x88\xe6\x9c\xac\xe5\xa4\xaa\xe4\xbd\x8e\r\nCSeq: 1 REGISTER\r\nX-LineFacet-Upgrade: required;platform=desktop;minimum=0.7.0;current=0.6.0\r\n\r\n");
        match &ev[..] {
            [Event::UpgradeRequired(u)] => assert_eq!(u.minimum, "0.7.0"),
            other => panic!("{other:?}"),
        }
        let n = d.sink.sent.len();
        d.tick(10 * REREGISTER_MS);
        assert_eq!(d.sink.sent.len(), n, "must not re-register by itself");
        // A plain 403 is still a normal refusal.
        d.register(0);
        assert_eq!(
            d.on_packet(b"SIP/2.0 403 Forbidden\r\nCSeq: 3 REGISTER\r\n\r\n"),
            vec![Event::RegisterFailed(403)]
        );
        // Taken offline: a call is refused with Register First -> REGISTER again on the next tick.
        let mut d = registered_with_conferences();
        d.dial("1202", None);
        let inv = sent(&d);
        let refused = format!(
            "SIP/2.0 403 Register First\r\nCall-ID: {}\r\nCSeq: 2 INVITE\r\n\r\n",
            call_id_of(&inv)
        );
        d.on_packet(refused.as_bytes());
        d.tick(1);
        assert!(sent(&d).starts_with("REGISTER "));
    }

    /// Hanging up before the answer sends CANCEL (same branch); the 487 is ACKed and ends the call.
    #[test]
    fn cancel_before_answer_and_ack_failures() {
        let mut d = registered_with_conferences();
        d.dial("1202", None);
        let inv = sent(&d);
        let branch = |w: &str| {
            w.lines()
                .find_map(|l| l.strip_prefix("Via: "))
                .unwrap()
                .to_string()
        };
        d.hangup();
        let cancel = sent(&d);
        assert!(cancel.starts_with("CANCEL sip:1202@NexusLink SIP/2.0"));
        assert_eq!(branch(&cancel), branch(&inv));
        assert!(cancel.contains(" CANCEL\r\n"));
        let t487 = format!("SIP/2.0 487 Request Terminated\r\nTo: <sip:1202@NexusLink>;tag=z\r\nCall-ID: {}\r\nCSeq: 2 INVITE\r\n\r\n", call_id_of(&inv));
        assert_eq!(
            d.on_packet(t487.as_bytes()),
            vec![Event::Ended("已取消".into())]
        );
        let ack = sent(&d);
        assert!(ack.starts_with("ACK sip:1202@NexusLink SIP/2.0"));
        assert!(ack.contains("To: <sip:1202@NexusLink>;tag=z"));
        assert_eq!(branch(&ack), branch(&inv));
    }

    #[test]
    fn inbound_call_surfaces_event() {
        let mut d = Driver::new(account(), Collect::default());
        let ev = d.on_packet(b"INVITE sip:1001@NexusLink SIP/2.0\r\nVia: SIP/2.0/UDP s;branch=z9hG4bKx\r\nFrom: <sip:1002@NexusLink>;tag=t2\r\nTo: <sip:1001@NexusLink>\r\nCall-ID: c1\r\nCSeq: 1 INVITE\r\n\r\n");
        assert_eq!(
            ev,
            vec![Event::Incoming {
                from: "1002".into(),
                video: false
            }]
        );
        assert_eq!(d.sink.sent.len(), 1); // 180 Ringing sent
    }
}
