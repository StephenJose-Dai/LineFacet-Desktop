//! Only one LineFacet per user. The first one listens on a fixed loopback port derived from the user's
//! data folder; a second start connects to it, asks it to come to the front and exits. Loopback only,
//! and the request must carry a per-user secret, so other users or programs cannot raise or probe it.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

fn port_and_secret() -> (u16, String) {
    let dir = crate::paths::data_dir();
    let mut h: u32 = 2166136261;
    for b in dir.to_string_lossy().bytes() {
        h = (h ^ b as u32).wrapping_mul(16777619);
    }
    let port = 47000 + (h % 2000) as u16;
    let path = crate::paths::sub("settings").join("instance");
    let secret = match std::fs::read_to_string(&path) {
        Ok(s) if s.trim().len() == 32 => s.trim().to_string(),
        _ => {
            let mut b = [0u8; 16];
            let _ = getrandom::getrandom(&mut b);
            let s: String = b.iter().map(|x| format!("{x:02x}")).collect();
            let _ = std::fs::write(&path, &s);
            s
        }
    };
    (port, secret)
}

/// The running instance (keep it alive for the program's lifetime).
pub struct Guard {
    /// Set when another start asked us to show the window.
    pub raise: Arc<AtomicBool>,
}

/// `None` = another LineFacet is already running and has been asked to come to the front: exit now.
pub fn claim() -> Option<Guard> {
    let (port, secret) = port_and_secret();
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    match TcpListener::bind(addr) {
        Ok(listener) => {
            let raise = Arc::new(AtomicBool::new(false));
            let flag = raise.clone();
            std::thread::Builder::new()
                .name("linefacet-instance".into())
                .spawn(move || {
                    for conn in listener.incoming().flatten() {
                        let mut c = conn;
                        let _ = c.set_read_timeout(Some(Duration::from_secs(2)));
                        let mut buf = [0u8; 64];
                        let n = c.read(&mut buf).unwrap_or(0);
                        if buf[..n] == *format!("show {secret}").as_bytes() {
                            flag.store(true, Ordering::SeqCst);
                            let _ = c.write_all(b"ok");
                        }
                    }
                })
                .ok()?;
            Some(Guard { raise })
        }
        Err(_) => {
            // Someone holds the port: if it is us, it answers; otherwise run anyway (port taken by something else).
            if let Ok(mut c) = TcpStream::connect_timeout(&addr, Duration::from_millis(800)) {
                let _ = c.set_read_timeout(Some(Duration::from_secs(2)));
                if c.write_all(format!("show {secret}").as_bytes()).is_ok() {
                    let mut ok = [0u8; 2];
                    if c.read_exact(&mut ok).is_ok() && &ok == b"ok" {
                        return None;
                    }
                }
            }
            Some(Guard {
                raise: Arc::new(AtomicBool::new(false)),
            })
        }
    }
}
