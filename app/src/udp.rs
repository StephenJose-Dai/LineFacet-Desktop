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
    Dial { target: String, video: Option<u16> },
    Answer { video: Option<u16> },
    Decline,
    Hangup,
    Sms { target: String, text: String },
    SendFile { target: String, id: String },
    AddVideo { video: u16 },
    DropVideo,
    Quit,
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
        d.register(now());
        let mut buf = [0u8; 2048];
        loop {
            while let Ok(cmd) = crx.try_recv() {
                match cmd {
                    Command::Dial { target, video } => d.dial(&target, video),
                    Command::Answer { video } => d.answer(video),
                    Command::Decline => d.decline(),
                    Command::Hangup => d.hangup(),
                    Command::Sms { target, text } => d.sms(&target, &text),
                    Command::SendFile { target, id } => d.send_file(&target, &id),
                    Command::AddVideo { video } => d.add_video(video),
                    Command::DropVideo => d.drop_video(),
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
