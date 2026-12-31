//! Remote voicemail (server doc "远程留言访问", API v1), the same as the Android client: list, play, mark
//! heard, delete, and live updates over WebSocket or SSE. Connection pieces are set separately like on the
//! phone: http/https, host (empty = the SIP server), port (8766), realtime channel and its port (empty =
//! probe HTTP+1, +2, same for WebSocket; +2, +1, same for SSE). The device token is kept with vault.rs.
//!
//! Everything blocking runs on worker threads; the page reads [`Shared`].

use std::io::{BufRead, BufReader, Read, Write};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Item {
    pub id: String,
    pub caller: String,
    pub time: String,
    pub duration: f64,
    pub heard: bool,
    pub reason: String,
}

#[derive(Clone, Debug, Default)]
pub struct Config {
    pub scheme: String,
    pub host: String,
    pub port: String,
    pub realtime: String,
    pub rt_port: String,
    pub token: String,
}

impl Config {
    pub fn base(&self) -> String {
        if self.host.trim().is_empty() {
            return String::new();
        }
        let h = self.host.trim();
        let h = if h.contains(':') && !h.starts_with('[') {
            format!("[{h}]")
        } else {
            h.to_string()
        };
        let port = if self.port.trim().is_empty() {
            "8766"
        } else {
            self.port.trim()
        };
        format!(
            "{}://{h}:{port}",
            if self.scheme == "https" {
                "https"
            } else {
                "http"
            }
        )
    }

    fn rt_candidates(&self) -> Vec<u16> {
        if let Ok(p) = self.rt_port.trim().parse::<u16>() {
            if p > 0 {
                return vec![p];
            }
        }
        let base: u16 = self.port.trim().parse().unwrap_or(8766);
        let sse = self.realtime == "sse";
        let mut v = Vec::new();
        for off in if sse { [2u16, 1, 0] } else { [1, 2, 0] } {
            if let Some(p) = base.checked_add(off) {
                if !v.contains(&p) {
                    v.push(p);
                }
            }
        }
        v
    }
}

#[derive(Default)]
pub struct Shared {
    pub items: Vec<Item>,
    pub unread: u64,
    pub total: u64,
    pub next: Option<String>,
    pub scopes: Vec<String>,
    pub loading: bool,
    pub live: bool,
    pub error: String,
    /// The token was refused: stop until the user enters a new one.
    pub bad_token: bool,
    /// A finished download, ready to play: (id, PCM).
    pub audio: Option<(String, Arc<crate::tones::Pcm>)>,
    /// New voicemails since the page was last opened (for the badge / notice).
    pub fresh: u64,
    pub generation: u64,
}

pub struct Vm {
    pub cfg: Config,
    pub shared: Arc<Mutex<Shared>>,
    stop: Arc<std::sync::atomic::AtomicBool>,
}

fn fail_text(code: u16, body: &str) -> (String, bool) {
    let error = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| {
            v.get("error")
                .and_then(|e| e.as_str())
                .map(|s| s.to_string())
        })
        .unwrap_or_default();
    let t = match error.as_str() {
        "unauthorized" => "令牌无效或已过期，请向管理员重新获取",
        "forbidden" => "令牌没有这个权限",
        "source_ip_denied" => "你的网络地址不被允许，请联系管理员",
        "audio_busy" => "这条留言正在使用，请稍后",
        "audio_unavailable" => "录音缺失或损坏",
        "not_found" => "留言不存在",
        _ if code == 401 => "令牌无效或已过期，请向管理员重新获取",
        _ if code == 429 => "操作太频繁，请稍后再试",
        _ => "",
    };
    let t = if t.is_empty() {
        format!("HTTP {code}")
    } else {
        t.to_string()
    };
    (t, code == 401)
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(8))
        .timeout_read(Duration::from_secs(30))
        .build()
}

fn item(v: &Value) -> Option<Item> {
    let id = v.get("id")?.as_str()?.to_string();
    if id.len() != 32 || !id.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    Some(Item {
        id,
        caller: v
            .get("caller")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string(),
        time: v
            .get("time")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string(),
        duration: v.get("duration").and_then(|x| x.as_f64()).unwrap_or(0.0),
        heard: v.get("heard").and_then(|x| x.as_bool()).unwrap_or(false),
        reason: v
            .get("reason")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string(),
    })
}

impl Vm {
    pub fn new(cfg: Config) -> Vm {
        Vm {
            cfg,
            shared: Default::default(),
            stop: Default::default(),
        }
    }

    /// Another handle on the same state and threads (cheap).
    pub fn handle(&self) -> Vm {
        Vm {
            cfg: self.cfg.clone(),
            shared: self.shared.clone(),
            stop: self.stop.clone(),
        }
    }

    fn request(&self, method: &str, path: &str) -> ureq::Request {
        agent()
            .request(method, &format!("{}{path}", self.cfg.base()))
            .set("Authorization", &format!("Bearer {}", self.cfg.token))
    }

    fn run<F: FnOnce(&Vm) -> Result<(), (String, bool)> + Send + 'static>(&self, f: F) {
        let me = Vm {
            cfg: self.cfg.clone(),
            shared: self.shared.clone(),
            stop: self.stop.clone(),
        };
        std::thread::spawn(move || {
            if let Err((t, bad)) = f(&me) {
                let mut s = me.shared.lock().unwrap();
                s.error = t;
                s.loading = false;
                if bad {
                    s.bad_token = true;
                    s.live = false;
                }
            }
        });
    }

    fn call(&self, req: ureq::Request, body: Option<&str>) -> Result<Value, (String, bool)> {
        let r = match body {
            Some(b) => req.set("Content-Type", "application/json").send_string(b),
            None => req.call(),
        };
        match r {
            Ok(resp) => {
                let t = resp.into_string().map_err(|e| (format!("{e}"), false))?;
                serde_json::from_str::<Value>(&t).map_err(|e| (format!("{e}"), false))
            }
            Err(ureq::Error::Status(code, resp)) => {
                Err(fail_text(code, &resp.into_string().unwrap_or_default()))
            }
            Err(_) => Err(("连接失败，请检查地址和网络".into(), false)),
        }
    }

    /// First page (or the next one with `more`).
    pub fn load(&self, more: bool) {
        let cursor = if more {
            self.shared.lock().unwrap().next.clone()
        } else {
            None
        };
        if more && cursor.is_none() {
            return;
        }
        {
            let mut s = self.shared.lock().unwrap();
            s.loading = true;
            s.error.clear();
        }
        self.run(move |vm| {
            if vm.shared.lock().unwrap().scopes.is_empty() {
                let p = vm.call(vm.request("GET", "/v1/voicemail/profile"), None)?;
                let scopes = p
                    .get("scopes")
                    .and_then(|x| x.as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|s| s.as_str().map(|x| x.to_string()))
                            .collect()
                    })
                    .unwrap_or_default();
                vm.shared.lock().unwrap().scopes = scopes;
            }
            let path = match &cursor {
                Some(c) => format!("/v1/voicemail/messages?limit=50&cursor={}", urlenc(c)),
                None => "/v1/voicemail/messages?limit=50".into(),
            };
            let v = match vm.call(vm.request("GET", &path), None) {
                Err((_, false)) if cursor.is_some() => {
                    // the cursor's voicemail was deleted (400): start again from the first page
                    vm.call(vm.request("GET", "/v1/voicemail/messages?limit=50"), None)?
                }
                other => other?,
            };
            let items: Vec<Item> = v
                .get("items")
                .and_then(|x| x.as_array())
                .map(|a| a.iter().filter_map(item).collect())
                .unwrap_or_default();
            let mut s = vm.shared.lock().unwrap();
            if cursor.is_some() {
                for it in items {
                    if !s.items.iter().any(|x| x.id == it.id) {
                        s.items.push(it);
                    }
                }
            } else {
                s.items = items;
            }
            s.unread = v.get("unread").and_then(|x| x.as_u64()).unwrap_or(0);
            s.total = v.get("total").and_then(|x| x.as_u64()).unwrap_or(0);
            s.next = v
                .get("next_cursor")
                .and_then(|x| x.as_str())
                .map(|x| x.to_string());
            s.loading = false;
            s.bad_token = false;
            s.generation += 1;
            Ok(())
        });
    }

    fn refresh_one(&self, id: &str, created: bool) {
        let id = id.to_string();
        self.run(move |vm| {
            match vm.call(
                vm.request("GET", &format!("/v1/voicemail/messages/{id}")),
                None,
            ) {
                Ok(v) => {
                    if let Some(it) = item(&v) {
                        let mut s = vm.shared.lock().unwrap();
                        match s.items.iter_mut().find(|x| x.id == it.id) {
                            Some(x) => *x = it,
                            None => {
                                s.items.insert(0, it);
                                s.total += 1;
                                if created {
                                    s.fresh += 1;
                                }
                            }
                        }
                        s.unread = s.items.iter().filter(|x| !x.heard).count() as u64;
                        s.generation += 1;
                    }
                    Ok(())
                }
                Err((_, false)) => {
                    vm.shared.lock().unwrap().items.retain(|x| x.id != id);
                    Ok(())
                }
                Err(e) => Err(e),
            }
        });
    }

    pub fn mark(&self, id: &str, heard: bool) {
        let id = id.to_string();
        self.run(move |vm| {
            vm.call(
                vm.request("PATCH", &format!("/v1/voicemail/messages/{id}/read")),
                Some(&format!("{{\"heard\":{heard}}}")),
            )?;
            let mut s = vm.shared.lock().unwrap();
            if let Some(x) = s.items.iter_mut().find(|x| x.id == id) {
                x.heard = heard;
            }
            s.unread = s.items.iter().filter(|x| !x.heard).count() as u64;
            s.generation += 1;
            Ok(())
        });
    }

    pub fn delete(&self, id: &str) {
        let id = id.to_string();
        self.run(move |vm| {
            vm.call(
                vm.request("DELETE", &format!("/v1/voicemail/messages/{id}")),
                None,
            )?;
            let _ = std::fs::remove_file(cache(&id));
            let mut s = vm.shared.lock().unwrap();
            s.items.retain(|x| x.id != id);
            s.total = s.total.saturating_sub(1);
            s.generation += 1;
            Ok(())
        });
    }

    /// Download the whole recording to the private cache first (the server allows one audio request at a
    /// time per voicemail), then hand it to the page to play.
    pub fn fetch_audio(&self, id: &str) {
        let id = id.to_string();
        self.run(move |vm| {
            let path = cache(&id);
            let bytes = match std::fs::read(&path) {
                Ok(b) if !b.is_empty() => b,
                _ => {
                    let r = vm
                        .request("GET", &format!("/v1/voicemail/messages/{id}/audio"))
                        .call();
                    let resp = match r {
                        Ok(r) => r,
                        Err(ureq::Error::Status(c, r)) => {
                            return Err(fail_text(c, &r.into_string().unwrap_or_default()))
                        }
                        Err(_) => return Err(("下载失败".into(), false)),
                    };
                    let mut b = Vec::new();
                    resp.into_reader()
                        .take(64 << 20)
                        .read_to_end(&mut b)
                        .map_err(|_| ("下载失败".to_string(), false))?;
                    let tmp = path.with_extension("part");
                    let _ = std::fs::write(&tmp, &b);
                    let _ = std::fs::rename(&tmp, &path);
                    b
                }
            };
            let pcm = crate::tones::wav(&bytes).ok_or(("无法播放这条留言".to_string(), false))?;
            vm.shared.lock().unwrap().audio = Some((id, Arc::new(pcm)));
            Ok(())
        });
    }

    /// Live updates: reconnects with growing pauses (1, 2, 4 … 60 s) until [`Vm::stop`].
    pub fn start_live(&self) {
        self.stop.store(false, std::sync::atomic::Ordering::SeqCst);
        let me = Vm {
            cfg: self.cfg.clone(),
            shared: self.shared.clone(),
            stop: self.stop.clone(),
        };
        std::thread::spawn(move || {
            let mut wait = 1u64;
            let mut cursor: Option<String> = None;
            let mut good_port: Option<u16> = None;
            while !me.stop.load(std::sync::atomic::Ordering::SeqCst) {
                let ports = good_port
                    .map(|p| vec![p])
                    .unwrap_or_else(|| me.cfg.rt_candidates());
                let mut fatal = false;
                for p in ports {
                    let r = if me.cfg.realtime == "sse" || me.cfg.scheme == "https" {
                        // (wss needs TLS on a raw socket; over https the same events come by SSE)
                        me.sse(p, &mut cursor)
                    } else {
                        me.websocket(p, &mut cursor)
                    };
                    match r {
                        Ok(()) => {
                            good_port = Some(p);
                            wait = 1;
                            break;
                        }
                        Err(Live::Fatal(t)) => {
                            let mut s = me.shared.lock().unwrap();
                            s.error = t;
                            s.bad_token = true;
                            fatal = true;
                            break;
                        }
                        Err(Live::Retry) => {}
                    }
                }
                me.shared.lock().unwrap().live = false;
                if fatal {
                    return;
                }
                for _ in 0..wait * 10 {
                    if me.stop.load(std::sync::atomic::Ordering::SeqCst) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                wait = (wait * 2).min(60);
            }
        });
    }

    pub fn stop(&self) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    fn on_event(&self, event: &str, id: &str, sync: bool) {
        if sync {
            self.load(false);
        }
        match event {
            "voicemail.created" | "voicemail_created" => self.refresh_one(id, true),
            "voicemail.state_changed" | "voicemail_state_changed" => self.refresh_one(id, false),
            "voicemail.deleted" | "voicemail_deleted" => {
                let _ = std::fs::remove_file(cache(id));
                let mut s = self.shared.lock().unwrap();
                s.items.retain(|x| x.id != id);
                s.generation += 1;
            }
            _ => {}
        }
    }

    fn sse(&self, port: u16, cursor: &mut Option<String>) -> Result<(), Live> {
        let base = Config {
            port: port.to_string(),
            ..self.cfg.clone()
        }
        .base();
        let mut req = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(8))
            .timeout_read(Duration::from_secs(45)) // keep-alive every 10 s
            .build()
            .get(&format!("{base}/v1/voicemail/events"))
            .set("Authorization", &format!("Bearer {}", self.cfg.token))
            .set("Accept", "text/event-stream");
        if let Some(c) = cursor.as_ref() {
            req = req.set("Last-Event-ID", c);
        }
        let resp = match req.call() {
            Ok(r) => r,
            Err(ureq::Error::Status(401 | 403, _)) => {
                return Err(Live::Fatal("留言令牌无效，请重新设置".into()))
            }
            Err(_) => return Err(Live::Retry),
        };
        self.shared.lock().unwrap().live = true;
        let mut event = String::new();
        let mut data = String::new();
        for line in BufReader::new(resp.into_reader()).lines() {
            if self.stop.load(std::sync::atomic::Ordering::SeqCst) {
                return Ok(());
            }
            let Ok(line) = line else { break };
            if line.is_empty() {
                let v: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
                let id = v.get("message_id").and_then(|x| x.as_str()).unwrap_or("");
                let sync =
                    event == "ready" && v.get("refresh").and_then(|x| x.as_bool()).unwrap_or(false);
                self.on_event(&event, id, sync);
                event.clear();
                data.clear();
            } else if let Some(e) = line.strip_prefix("event:") {
                event = e.trim().to_string();
            } else if let Some(d) = line.strip_prefix("data:") {
                data.push_str(d.trim());
            } else if let Some(i) = line.strip_prefix("id:") {
                *cursor = Some(i.trim().to_string());
            }
        }
        Ok(())
    }

    /// Minimal RFC 6455 client for `ws://` (text frames up to 4 KB, as the server sends).
    fn websocket(&self, port: u16, cursor: &mut Option<String>) -> Result<(), Live> {
        use std::net::{TcpStream, ToSocketAddrs};
        let host = self.cfg.host.trim().to_string();
        let addr = (host.as_str(), port)
            .to_socket_addrs()
            .map_err(|_| Live::Retry)?
            .next()
            .ok_or(Live::Retry)?;
        let mut s =
            TcpStream::connect_timeout(&addr, Duration::from_secs(8)).map_err(|_| Live::Retry)?;
        s.set_read_timeout(Some(Duration::from_secs(45))).ok();
        let mut key = [0u8; 16];
        let _ = getrandom::getrandom(&mut key);
        use base64::Engine;
        let key = base64::engine::general_purpose::STANDARD.encode(key);
        let path = match cursor.as_ref() {
            Some(c) => format!("/v1/voicemail/ws?after={}", urlenc(c)),
            None => "/v1/voicemail/ws".into(),
        };
        let hs = format!(
            "GET {path} HTTP/1.1\r\nHost: {host}:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Protocol: linefacet.voicemail.v1\r\nAuthorization: Bearer {}\r\n\r\n",
            self.cfg.token
        );
        s.write_all(hs.as_bytes()).map_err(|_| Live::Retry)?;
        let mut head = Vec::new();
        let mut b = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") && head.len() < 8192 {
            if s.read(&mut b).map_err(|_| Live::Retry)? == 0 {
                return Err(Live::Retry);
            }
            head.push(b[0]);
        }
        let status = String::from_utf8_lossy(&head);
        if status.starts_with("HTTP/1.1 401") || status.starts_with("HTTP/1.1 403") {
            return Err(Live::Fatal("留言令牌无效，请重新设置".into()));
        }
        if !status.starts_with("HTTP/1.1 101") {
            return Err(Live::Retry);
        }
        self.shared.lock().unwrap().live = true;
        loop {
            if self.stop.load(std::sync::atomic::Ordering::SeqCst) {
                let _ = send_frame(&mut s, 0x8, &[0x03, 0xe8]);
                return Ok(());
            }
            let (op, payload) = match read_frame(&mut s) {
                Some(f) => f,
                None => return Ok(()),
            };
            match op {
                0x1 => {
                    let v: Value = serde_json::from_slice(&payload).unwrap_or(Value::Null);
                    if let Some(c) = v.get("cursor").and_then(|x| x.as_str()) {
                        *cursor = Some(c.to_string());
                    }
                    let ty = v.get("type").and_then(|x| x.as_str()).unwrap_or("");
                    let sync = v
                        .get("sync_required")
                        .and_then(|x| x.as_bool())
                        .unwrap_or(false);
                    match ty {
                        "ready" | "reset" | "sync_required" => {
                            self.on_event("", "", sync || ty != "ready")
                        }
                        "event" => {
                            let id = v
                                .pointer("/data/message_id")
                                .and_then(|x| x.as_str())
                                .unwrap_or("");
                            let ev = v.get("event").and_then(|x| x.as_str()).unwrap_or("");
                            self.on_event(ev, id, false);
                        }
                        _ => {}
                    }
                }
                0x9 => {
                    let _ = send_frame(&mut s, 0xA, &payload);
                }
                0x8 => {
                    let code = payload
                        .get(..2)
                        .map(|c| u16::from_be_bytes([c[0], c[1]]))
                        .unwrap_or(1000);
                    if code == 1008 {
                        return Err(Live::Fatal("留言令牌无效，或你的网络地址不被允许".into()));
                    }
                    if code == 1013 {
                        self.load(false);
                    }
                    return Ok(());
                }
                _ => {}
            }
        }
    }
}

enum Live {
    Retry,
    Fatal(String),
}

fn read_frame(s: &mut std::net::TcpStream) -> Option<(u8, Vec<u8>)> {
    let mut h = [0u8; 2];
    s.read_exact(&mut h).ok()?;
    let op = h[0] & 0x0f;
    let mut len = (h[1] & 0x7f) as usize;
    if len == 126 {
        let mut e = [0u8; 2];
        s.read_exact(&mut e).ok()?;
        len = u16::from_be_bytes(e) as usize;
    } else if len == 127 {
        return None; // the server never sends frames this large
    }
    if len > 65536 {
        return None;
    }
    let mut mask = [0u8; 4];
    if h[1] & 0x80 != 0 {
        s.read_exact(&mut mask).ok()?;
    }
    let mut p = vec![0u8; len];
    s.read_exact(&mut p).ok()?;
    if h[1] & 0x80 != 0 {
        for (i, b) in p.iter_mut().enumerate() {
            *b ^= mask[i % 4];
        }
    }
    Some((op, p))
}

fn send_frame(s: &mut std::net::TcpStream, op: u8, payload: &[u8]) -> std::io::Result<()> {
    let mut f = vec![0x80 | op];
    let mut mask = [0u8; 4];
    let _ = getrandom::getrandom(&mut mask);
    if payload.len() < 126 {
        f.push(0x80 | payload.len() as u8);
    } else {
        f.push(0x80 | 126);
        f.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    }
    f.extend_from_slice(&mask);
    f.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    s.write_all(&f)
}

fn urlenc(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

fn cache(id: &str) -> std::path::PathBuf {
    let safe: String = id.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    crate::paths::sub("voicemail").join(format!("{safe}.wav"))
}

/// "2026-12-27T15:58:03+08:00" → "12-27 15:58".
pub fn short_time(t: &str) -> String {
    if t.len() >= 16 {
        format!("{} {}", &t[5..10], &t[11..16])
    } else {
        t.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_and_items() {
        let c = Config {
            scheme: "http".into(),
            host: "192.168.1.10".into(),
            port: "".into(),
            realtime: "ws".into(),
            ..Default::default()
        };
        assert_eq!(c.base(), "http://192.168.1.10:8766");
        assert_eq!(c.rt_candidates(), [8767, 8768, 8766]);
        let s = Config {
            realtime: "sse".into(),
            rt_port: "9000".into(),
            ..c.clone()
        };
        assert_eq!(s.rt_candidates(), [9000]);
        let v: Value = serde_json::from_str(r#"{"id":"4f0c2a9d5be84d0f9a7c1e2b3d4f5a6b","caller":"13800138000","time":"2026-12-27T15:58:03+08:00","duration":12.4,"heard":false}"#).unwrap();
        let it = item(&v).unwrap();
        assert_eq!((it.caller.as_str(), it.duration), ("13800138000", 12.4));
        assert!(item(&serde_json::json!({"id": "../x"})).is_none());
        assert_eq!(short_time(&it.time), "12-27 15:58");
        assert!(fail_text(401, r#"{"error":"unauthorized"}"#).1);
    }
}
