//! Real UDP transport: owns the socket on a worker thread, drives the engine's [`Driver`], and talks to
//! the UI over channels. Uses only std + the engine, so it builds and runs anywhere (also headless).

use std::net::{SocketAddr, UdpSocket};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use linefacet_engine::call::Account;
use linefacet_engine::transport::{Driver, Event, PacketSink};

/// Commands from the UI to the worker.
pub enum Command {
    Dial {
        target: String,
        video: Option<u16>,
    },
    Answer {
        video: Option<u16>,
    },
    Decline,
    Hangup,
    Sms {
        target: String,
        text: String,
    },
    SendFile {
        target: String,
        id: String,
    },
    AddVideo {
        video: u16,
    },
    DropVideo,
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
    /// Register again now (the user pressed retry after a version refusal).
    Register,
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

/// Spawn the transport worker. Returns a command sender and an event receiver.
pub fn spawn(
    account: Account,
    server: SocketAddr,
) -> std::io::Result<(Sender<Command>, Receiver<Event>)> {
    let bind: SocketAddr = format!("0.0.0.0:{}", account.local_port).parse().unwrap();
    let sock = UdpSocket::bind(bind).or_else(|_| UdpSocket::bind("0.0.0.0:0"))?;
    sock.connect(server)?;
    sock.set_read_timeout(Some(Duration::from_millis(200)))?;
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
        d.register(now());
        // Large enough for a conference member list (tens of members) in one datagram.
        let mut buf = vec![0u8; 65535];
        loop {
            loop {
                let cmd = match crx.try_recv() {
                    Ok(c) => c,
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    // The app dropped the worker (re-login, back to the login screen): end the thread and free
                    // the SIP port instead of spinning on a dead channel.
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => return,
                };
                match cmd {
                    Command::Dial { target, video } => d.dial(&target, video),
                    Command::Answer { video } => d.answer(video),
                    Command::Decline => d.decline(),
                    Command::Hangup => d.hangup(),
                    Command::Sms { target, text } => d.sms(&target, &text),
                    Command::SendFile { target, id } => d.send_file(&target, &id),
                    Command::AddVideo { video } => d.add_video(video),
                    Command::DropVideo => d.drop_video(),
                    Command::DialConference { target, video } => d.dial_conference(&target, video),
                    Command::Conference { id, body } => d.conference_control(&id, &body),
                    Command::Register => d.register(now()),
                    Command::Quit => return,
                }
            }
            match sock.recv(&mut buf) {
                Ok(n) => {
                    for e in d.on_packet(&buf[..n]) {
                        if etx.send(e).is_err() {
                            return;
                        }
                    }
                }
                Err(ref e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut => {}
                Err(_) => {}
            }
            d.tick(now());
        }
    });
    Ok((ctx, erx))
}
