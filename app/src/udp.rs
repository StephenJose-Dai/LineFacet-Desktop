//! Real UDP transport: owns the socket on a worker thread, drives the engine's [`Driver`], and talks to
//! the UI over channels. Uses only std + the engine, so it builds and runs anywhere (also headless).

use std::net::{SocketAddr, UdpSocket};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use linefacet_engine::call::Account;
use linefacet_engine::transport::{Driver, Event, PacketSink};

/// Commands from the UI to the worker.
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub enum Command {
    Dial {
        target: String,
        video: Option<u16>,
    },
    Answer {
        video: Option<u16>,
    },
    Decline,
    /// Refuse the ringing call with a reason the server records (603 + "blacklist", 486 + "busy"…).
    Reject {
        code: u16,
        reason: String,
        note: String,
    },
    Hangup,
    /// `tag` is the message's Call-ID (the same when it is sent again); it comes back in `Event::MessageResult`.
    Sms {
        target: String,
        text: String,
        tag: String,
    },
    /// A JSON request to sip:<user>@server (settings / sync); its answer (status, body) goes to `reply`, not to the
    /// app's events. A worker that stops drops `reply` (= no answer).
    Json {
        user: String,
        ctype: String,
        body: String,
        reply: std::sync::mpsc::Sender<(u16, String)>,
    },
    /// An op for the server's message status service (`{"op":"read","ids":[…]}`); the answer comes back with `tag`.
    Status {
        body: String,
        tag: String,
    },
    SendFile {
        target: String,
        id: String,
        tag: String,
        /// a voice message: `{"id":…,"voice":true}`
        voice: bool,
    },
    /// Live location sharing (`{"v":1,"op":…}`) to an extension; the answer comes back with `tag`.
    Location {
        target: String,
        body: String,
        tag: String,
    },
    /// A group action (`{"op":…}`) to sip:groups@server; the answer comes back as `Event::GroupAnswer` with `tag`.
    Group {
        body: String,
        tag: String,
    },
    AddVideo {
        video: u16,
    },
    /// The user's answer to the peer's video request.
    AnswerVideo(bool),
    /// Withdraw our video request while the other side is asked (CANCEL).
    CancelVideo,
    DropVideo,
    Hold(bool),
    Dtmf(char),
    /// Start a conference: target `1202*1203*…` (extensions only, checked by the caller).
    DialConference {
        target: String,
        video: Option<u16>,
    },
    /// Conference control MESSAGE to the conference id (invite/mute/remove/end body).
    Conference {
        id: String,
        body: String,
    },
    /// Extra INVITE headers (location), the same Android sends.
    InviteHeaders(Vec<(String, String)>),
    /// Extra REGISTER headers (device report, location); sent with the next REGISTER.
    RegisterHeaders(Vec<(String, String)>),
    /// The user's blocking rules (contacts filled in).
    Rules(linefacet_engine::block::Rules),
    /// Register again now (the user pressed retry after a version refusal).
    Register,
    /// Sign out: unregister (so calls stop coming here), then end the worker.
    Quit,
}

/// `X-Device-Info` for the server's minimum-version check: `os` must start with Windows/macOS/Linux and
/// `app` is the release version (written into Cargo.toml by the release workflow). No `;` inside values.
pub fn device_info() -> String {
    let clean = |s: &str| -> String {
        s.chars()
            .filter(|c| *c != ';' && !c.is_control())
            .take(100)
            .collect::<String>()
            .trim()
            .to_string()
    };
    let os = match std::env::consts::OS {
        "windows" => "Windows".to_string(),
        "macos" => "macOS".to_string(),
        "linux" => std::fs::read_to_string("/etc/os-release")
            .ok()
            .and_then(|t| {
                t.lines()
                    .find_map(|l| l.strip_prefix("PRETTY_NAME="))
                    .map(|v| format!("Linux {}", v.trim_matches('"')))
            })
            .unwrap_or_else(|| "Linux".to_string()),
        other => other.to_string(),
    };
    format!(
        "os={}; app={}; model=LineFacet Desktop {}",
        clean(&os),
        env!("CARGO_PKG_VERSION"),
        std::env::consts::ARCH
    )
}

struct UdpSink {
    sock: UdpSocket,
}
impl PacketSink for UdpSink {
    fn send(&mut self, data: &[u8]) {
        let _ = self.sock.send(data);
    }
}

/// The address the server can reach us on: the source address the OS picks for the route to the server.
/// (Never 0.0.0.0 — that went into Contact and SDP before and made calls one-way or fail.)
fn route_to(server: SocketAddr, sock: &UdpSocket) -> String {
    match sock.local_addr() {
        Ok(a) if !a.ip().is_unspecified() => a.ip().to_string(),
        _ => UdpSocket::bind("0.0.0.0:0")
            .and_then(|p| {
                p.connect(server)?;
                p.local_addr()
            })
            .map(|a| a.ip().to_string())
            .unwrap_or_else(|_| "127.0.0.1".into()),
    }
}

/// What the worker needs before its first REGISTER.
#[derive(Default, Clone)]
pub struct Setup {
    /// This installation's random id (made at first start; sent as `id=` in `X-Device-Info`).
    pub instance: String,
    pub register_headers: Vec<(String, String)>,
    pub invite_headers: Vec<(String, String)>,
    pub rules: linefacet_engine::block::Rules,
    /// Wakes the window when an event arrives (instead of the window polling several times a second).
    pub wake: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
}

/// Spawn the transport worker. `account.local_port` 0 = any free port (the default). Returns a command
/// sender and an event receiver; dropping the sender also signs out and ends the worker.
pub fn spawn(
    mut account: Account,
    server: SocketAddr,
    setup: Setup,
) -> std::io::Result<(Sender<Command>, Receiver<Event>)> {
    let bind: SocketAddr = format!("0.0.0.0:{}", account.local_port).parse().unwrap();
    let sock = UdpSocket::bind(bind).or_else(|_| UdpSocket::bind("0.0.0.0:0"))?;
    sock.connect(server)?;
    sock.set_read_timeout(Some(Duration::from_millis(100)))?;
    account.local_host = route_to(server, &sock);
    account.local_port = sock.local_addr()?.port();
    let sink = UdpSink {
        sock: sock.try_clone()?,
    };

    let (ctx, crx) = channel::<Command>();
    let (etx, erx) = channel::<Event>();
    thread::spawn(move || {
        let start = Instant::now();
        let now = || start.elapsed().as_millis() as u64;
        let mut d = Driver::new(account, sink);
        d.set_accept_video_port(Some(40002)); // accept a peer's mid-call add-video on our fixed video port
        d.set_device_info(&device_info());
        d.set_instance(&setup.instance);
        d.set_register_headers(setup.register_headers);
        d.set_invite_headers(setup.invite_headers);
        d.set_rules(setup.rules);
        d.register(now());
        // app tags of the messages in flight, by SIP id
        let mut tags: std::collections::HashMap<String, String> = Default::default();
        let mut replies: std::collections::HashMap<String, std::sync::mpsc::Sender<(u16, String)>> =
            Default::default();
        let mut buf = vec![0u8; 65535]; // a conference member list can be large
        let wake = setup.wake.clone();
        type Replies = std::collections::HashMap<String, std::sync::mpsc::Sender<(u16, String)>>;
        let deliver = |events: Vec<Event>,
                       tags: &mut std::collections::HashMap<String, String>,
                       replies: &mut Replies| {
            if !events.is_empty() {
                if let Some(w) = &wake {
                    w();
                }
            }
            for e in events {
                let e = match e {
                    Event::MessageResult {
                        id,
                        code,
                        state,
                        receipt,
                    } => match tags.remove(&id) {
                        Some(tag) => Event::MessageResult {
                            id: tag,
                            code,
                            state,
                            receipt,
                        },
                        None => continue,
                    },
                    Event::GroupAnswer { id, code, body } if replies.contains_key(&id) => {
                        if let Some(r) = replies.remove(&id) {
                            let _ = r.send((code, body));
                        }
                        continue;
                    }
                    Event::GroupAnswer { id, code, body } => match tags.remove(&id) {
                        Some(tag) => Event::GroupAnswer {
                            id: tag,
                            code,
                            body,
                        },
                        None => continue,
                    },
                    other => other,
                };
                if etx.send(e).is_err() {
                    return false;
                }
            }
            true
        };
        let mut quitting: Option<u64> = None;
        loop {
            loop {
                let cmd = match crx.try_recv() {
                    Ok(c) => c,
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    // The app dropped the worker (re-login, back to the login screen): sign out and end.
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => Command::Quit,
                };
                match cmd {
                    Command::Dial { target, video } => d.dial(&target, video),
                    Command::Answer { video } => d.answer(video),
                    Command::Decline => d.decline(),
                    Command::Reject { code, reason, note } => d.reject(code, &reason, &note),
                    Command::Hangup => d.hangup(),
                    // the app's tag is also the message's id (X-LineFacet-Message), named by read receipts
                    Command::Sms { target, text, tag } => {
                        let id = if tag.len() >= 8 {
                            d.sms_cid(&target, &text, &tag)
                        } else {
                            d.sms(&target, &text)
                        };
                        tags.insert(id, tag);
                    }
                    Command::Json {
                        user,
                        ctype,
                        body,
                        reply,
                    } => {
                        let id = d.json_request(&user, &ctype, &body);
                        replies.insert(id, reply);
                    }
                    Command::Status { body, tag } => {
                        let id = d.send_status(&body);
                        tags.insert(id, tag);
                    }
                    Command::SendFile {
                        target,
                        id,
                        tag,
                        voice,
                    } => {
                        let mid = if tag.len() >= 8 {
                            d.send_file_cid(&target, &id, voice, &tag)
                        } else {
                            d.send_file(&target, &id, voice)
                        };
                        tags.insert(mid, tag);
                    }
                    Command::Location { target, body, tag } => {
                        let mid = d.send_location(&target, &body);
                        tags.insert(mid, tag);
                    }
                    Command::Group { body, tag } => {
                        let mid = d.group_request(&body);
                        tags.insert(mid, tag);
                    }
                    Command::AddVideo { video } => d.add_video(video),
                    Command::AnswerVideo(yes) => d.answer_video(yes),
                    Command::DropVideo => d.drop_video(),
                    Command::CancelVideo => d.cancel_video(),
                    Command::Hold(on) => d.hold(on),
                    Command::Dtmf(c) => d.dtmf(c),
                    Command::DialConference { target, video } => d.dial_conference(&target, video),
                    Command::Conference { id, body } => d.conference_control(&id, &body),
                    Command::InviteHeaders(h) => d.set_invite_headers(h),
                    Command::RegisterHeaders(h) => d.set_register_headers(h),
                    Command::Rules(r) => d.set_rules(r),
                    Command::Register => d.register(now()),
                    Command::Quit => {
                        if quitting.is_none() {
                            d.hangup();
                            d.unregister();
                            quitting = Some(now() + 1500);
                        }
                    }
                }
                if tags.len() > 512 {
                    tags.clear();
                }
                let ev = d.take_events();
                if !deliver(ev, &mut tags, &mut replies) && quitting.is_none() {
                    d.hangup();
                    d.unregister();
                    quitting = Some(now() + 1500);
                }
                if quitting.is_some() {
                    break;
                }
            }
            match sock.recv(&mut buf) {
                Ok(n) => {
                    let ev = d.on_packet(&buf[..n]);
                    if quitting.is_some() {
                        if ev.iter().any(|e| matches!(e, Event::Unregistered)) {
                            return;
                        }
                    } else if !deliver(ev, &mut tags, &mut replies) {
                        quitting = Some(now() + 1500);
                    }
                }
                Err(ref e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut => {}
                Err(_) => {}
            }
            let ev = d.tick(now());
            match quitting {
                Some(at) if now() >= at || ev.iter().any(|e| matches!(e, Event::Unregistered)) => {
                    return
                }
                Some(_) => {}
                None => {
                    deliver(ev, &mut tags, &mut replies);
                }
            }
        }
    });
    Ok((ctx, erx))
}
