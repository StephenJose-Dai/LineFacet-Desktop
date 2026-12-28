//! Transport driver: routes the call engine's outbound bytes to a packet sink (the app's UDP socket),
//! surfaces call events to the UI, and runs the re-registration timer. Time is passed in (`now_ms`) and
//! the sink is a trait, so the whole driver is unit-testable without real sockets or clocks. The app
//! wraps it with a `UdpSocket` on a thread; nothing here allocates per packet beyond the message bytes.

use crate::call::{Account, Action, Engine, Stream};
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
                }),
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
        assert_eq!(ev, vec![Event::Registered { files: None }]);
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
        assert!(ev.iter().any(|e| matches!(e, Event::Connected { video: None, .. })));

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
        assert!(ev.iter().any(|e| matches!(e, Event::Connected { video: Some(_), .. })));
        let reply = String::from_utf8_lossy(d.sink.sent.last().unwrap()).to_string();
        assert!(reply.contains("200 OK"));
        assert!(reply.contains("m=video 40002"));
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
