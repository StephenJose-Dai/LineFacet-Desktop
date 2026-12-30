//! egui/eframe GUI: login → register → dialer, with incoming-call and in-call controls and SMS.
//! Repaint is event-driven (a slow timed wake while connected), so idle CPU stays near zero. Audio and
//! video media (cpal / nokhwa / openh264) attach to the same UDP worker; this file is the control UI.

use std::sync::mpsc::{Receiver, Sender};
use std::time::Duration;

use linefacet_engine::call::Account;
use linefacet_engine::transport::Event;

use std::sync::{Arc, Mutex};

use linefacet_engine::call::Stream;
use linefacet_engine::messaging::FileInfo;

use crate::files::FileClient;
use crate::i18n::tr;
use crate::media::{AudioCall, Keys};
use crate::udp::{self, Command};
use crate::video::{FrameSlot, VideoCall};

/// A small built-in emoji palette (rich feature; sent as ordinary Unicode text).
const EMOJI: &[&str] = &[
    "😀", "😄", "😁", "😂", "🤣", "😊", "😍", "😘", "😎", "🤔", "😅", "😭", "😡", "👍", "👎", "👌",
    "🙏", "👏", "💪", "🎉", "❤️", "💔", "🔥", "⭐", "🌙", "☀️", "🌧️", "🍺", "🍔", "🍎", "⚽", "🚗",
    "📞", "💰", "✅", "❌",
];

fn now_stamp() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn keys_of(s: &Stream) -> Keys {
    match (s.local_key, s.remote_key) {
        (Some(l), Some(r)) => Some((l, r)),
        _ => None,
    }
}

#[derive(PartialEq)]
enum Screen {
    Login,
    Registering,
    Ready,
}

struct Incoming {
    from: String,
    video: bool,
}

/// A favorited image that can be re-sent as a sticker. The original bytes are kept under stickers/<id>
/// so it can be re-uploaded if the server copy is gone; the list is persisted to stickers/favorites.json.
#[derive(Clone)]
struct Fav {
    id: String,
    name: String,
    kind: String,
}

fn stickers_dir() -> std::path::PathBuf {
    std::path::PathBuf::from("stickers")
}
fn load_favorites() -> Vec<Fav> {
    let txt = std::fs::read_to_string(stickers_dir().join("favorites.json")).unwrap_or_default();
    let v: serde_json::Value = serde_json::from_str(&txt).unwrap_or(serde_json::Value::Null);
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|o| {
                    Some(Fav {
                        id: o.get("id")?.as_str()?.to_string(),
                        name: o
                            .get("name")
                            .and_then(|x| x.as_str())
                            .unwrap_or("sticker.jpg")
                            .to_string(),
                        kind: o
                            .get("kind")
                            .and_then(|x| x.as_str())
                            .unwrap_or("image")
                            .to_string(),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}
fn save_favorites(favs: &[Fav]) {
    let _ = std::fs::create_dir_all(stickers_dir());
    let arr: Vec<serde_json::Value> = favs
        .iter()
        .map(|f| serde_json::json!({"id": f.id, "name": f.name, "kind": f.kind}))
        .collect();
    let _ = std::fs::write(
        stickers_dir().join("favorites.json"),
        serde_json::Value::Array(arr).to_string(),
    );
}

struct App {
    screen: Screen,
    // login fields
    user: String,
    pass: String,
    domain: String,
    server: String,
    local_port: String,
    secure: bool,
    record: bool,
    // runtime
    worker: Option<(Sender<Command>, Receiver<Event>)>,
    log: Vec<String>,
    dial: String,
    sms_to: String,
    sms_text: String,
    incoming: Option<Incoming>,
    in_call: bool,
    status: String,
    audio: Option<AudioCall>,
    video: Option<VideoCall>,
    remote_slot: FrameSlot,
    local_slot: FrameSlot,
    remote_tex: Option<egui::TextureHandle>,
    local_tex: Option<egui::TextureHandle>,
    // file messaging
    file_base: Option<String>, // scheme://host:port when the server enables file SMS
    peer_ok: Arc<Mutex<Option<(String, bool)>>>, // cached /v1/numbers result for the current peer
    checked_peer: String,
    file_log: Arc<Mutex<Vec<String>>>, // status lines pushed from background file threads
    received: Vec<(String, FileInfo)>, // received attachments (from, info)
    seen_msgs: std::collections::HashSet<String>,
    // favorites / stickers + inline image previews
    favorites: Vec<Fav>,
    previews: std::collections::HashMap<String, egui::TextureHandle>, // id -> thumbnail
    preview_requested: std::collections::HashSet<String>,
    preview_slot: Arc<Mutex<Vec<(String, (usize, usize, Vec<u8>))>>>, // decoded previews from bg threads
    // current media endpoints, so a mid-call re-INVITE only restarts a stream when it actually changed
    audio_remote: Option<std::net::SocketAddr>,
    video_remote: Option<std::net::SocketAddr>,
    // audio device selection (None = system default)
    audio_in: Option<String>,
    audio_out: Option<String>,
    in_devices: Vec<String>,
    out_devices: Vec<String>,
    camera_off: bool, // local camera paused during a video call (still receiving the peer)
    lang_pref: String, // "auto" | "simp" | "trad" | "en"
}

impl Default for App {
    fn default() -> Self {
        let (account, server) = crate::account_from_env()
            .map(|(a, s)| (Some(a), s.to_string()))
            .unwrap_or((None, "192.168.1.9:5060".to_string()));
        let a = account.unwrap_or(Account {
            user: String::new(),
            pass: String::new(),
            domain: "NexusLink".into(),
            server_host: String::new(),
            server_port: 5060,
            local_host: "0.0.0.0".into(),
            local_port: 5080,
            secure: false,
        });
        App {
            screen: Screen::Login,
            user: a.user,
            pass: a.pass,
            domain: a.domain,
            server,
            local_port: a.local_port.to_string(),
            secure: a.secure,
            record: false,
            worker: None,
            log: Vec::new(),
            dial: String::new(),
            sms_to: String::new(),
            sms_text: String::new(),
            incoming: None,
            in_call: false,
            status: String::new(),
            audio: None,
            video: None,
            remote_slot: Arc::new(Mutex::new(None)),
            local_slot: Arc::new(Mutex::new(None)),
            remote_tex: None,
            local_tex: None,
            file_base: None,
            peer_ok: Arc::new(Mutex::new(None)),
            checked_peer: String::new(),
            file_log: Arc::new(Mutex::new(Vec::new())),
            received: Vec::new(),
            seen_msgs: std::collections::HashSet::new(),
            favorites: load_favorites(),
            previews: std::collections::HashMap::new(),
            preview_requested: std::collections::HashSet::new(),
            preview_slot: Arc::new(Mutex::new(Vec::new())),
            audio_remote: None,
            video_remote: None,
            audio_in: None,
            audio_out: None,
            in_devices: crate::media::input_names(),
            out_devices: crate::media::output_names(),
            camera_off: false,
            lang_pref: crate::i18n::load_pref(),
        }
    }
}

impl App {
    fn note(&mut self, s: impl Into<String>) {
        self.log.push(s.into());
        if self.log.len() > 200 {
            self.log.remove(0);
        }
    }

    fn connect(&mut self) {
        use std::net::ToSocketAddrs;
        let Some(addr) = self
            .server
            .to_socket_addrs()
            .ok()
            .and_then(|mut a| a.next())
        else {
            self.note(tr("服务器地址无效"));
            return;
        };
        let account = Account {
            user: self.user.trim().to_string(),
            pass: self.pass.clone(),
            domain: self.domain.trim().to_string(),
            server_host: addr.ip().to_string(),
            server_port: addr.port(),
            local_host: "0.0.0.0".into(),
            local_port: self.local_port.trim().parse().unwrap_or(5080),
            secure: self.secure,
        };
        match udp::spawn(account, addr) {
            Ok(w) => {
                self.worker = Some(w);
                self.screen = Screen::Registering;
                self.status = tr("正在注册…").into();
                self.note(tr("已发送注册请求"));
            }
            Err(e) => self.note(format!("{}{e}", tr("无法建立 UDP："))),
        }
    }

    fn send(&self, cmd: Command) {
        if let Some((tx, _)) = &self.worker {
            let _ = tx.send(cmd);
        }
    }

    /// Rich controls (emoji, stickers, file send) are shown only when the server has file SMS on AND
    /// `/v1/numbers/{peer}` reported files:true for exactly the current recipient.
    fn rich_enabled(&self) -> bool {
        self.file_base.is_some()
            && matches!(&*self.peer_ok.lock().unwrap(), Some((n, true)) if *n == self.sms_to)
    }

    /// When the recipient changes, ask the server whether it accepts files (off the UI thread).
    fn check_peer(&mut self) {
        if self.file_base.is_none() || self.sms_to.is_empty() || self.sms_to == self.checked_peer {
            return;
        }
        self.checked_peer = self.sms_to.clone();
        *self.peer_ok.lock().unwrap() = None;
        let base = self.file_base.clone().unwrap();
        let (user, pass, peer) = (self.user.clone(), self.pass.clone(), self.sms_to.clone());
        let slot = self.peer_ok.clone();
        std::thread::spawn(move || {
            let mut c = FileClient::new(base, user, pass);
            c.login();
            let ok = c.number_allows_files(&peer);
            *slot.lock().unwrap() = Some((peer, ok));
        });
    }

    /// Pick a file, upload it (that is also the server audit copy), then send the SIP file message.
    fn send_file_dialog(&mut self) {
        let peer = self.sms_to.clone();
        let Some(base) = self.file_base.clone() else {
            return;
        };
        let Some(path) = rfd::FileDialog::new().pick_file() else {
            return;
        };
        let (user, pass) = (self.user.clone(), self.pass.clone());
        let tx = self.worker.as_ref().map(|(t, _)| t.clone());
        let log = self.file_log.clone();
        std::thread::spawn(move || {
            let mut name = path
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "file".into());
            // Shrink pictures (JPEG) and, when the system ffmpeg is available, videos too; otherwise send as-is.
            let read_original = |log: &std::sync::Arc<std::sync::Mutex<Vec<String>>>| match std::fs::read(&path) {
                Ok(b) => Some(b),
                Err(e) => {
                    log.lock().unwrap().push(format!("{}{e}", tr("读取文件失败：")));
                    None
                }
            };
            let bytes = if crate::mediaprep::is_image(&name) {
                match crate::mediaprep::image_jpeg(&path) {
                    Some(jpg) => {
                        name = crate::mediaprep::with_ext(&name, "jpg");
                        jpg
                    }
                    None => match read_original(&log) {
                        Some(b) => b,
                        None => return,
                    },
                }
            } else if crate::mediaprep::is_video(&name) {
                match crate::mediaprep::video_ffmpeg(&path) {
                    Some(out) => {
                        let data = std::fs::read(&out).ok();
                        let _ = std::fs::remove_file(&out);
                        match data {
                            Some(b) => {
                                name = crate::mediaprep::with_ext(&name, "mp4");
                                b
                            }
                            None => match read_original(&log) {
                                Some(b) => b,
                                None => return,
                            },
                        }
                    }
                    None => match read_original(&log) {
                        Some(b) => b,
                        None => return,
                    },
                }
            } else {
                match read_original(&log) {
                    Some(b) => b,
                    None => return,
                }
            };
            let mut c = FileClient::new(base, user, pass);
            c.login();
            match c.upload(&name, &bytes) {
                Ok(info) => {
                    if let Some(tx) = tx {
                        let _ = tx.send(Command::SendFile {
                            target: peer.clone(),
                            id: info.id,
                        });
                    }
                    log.lock()
                        .unwrap()
                        .push(format!("{}{name}{}{peer}", tr("已发送文件 "), tr(" 给 ")));
                }
                Err(e) => log.lock().unwrap().push(format!("{}{e}", tr("上传失败："))),
            }
        });
    }

    /// Download a received file to ./downloads (original fetched from the server on demand).
    fn download_file(&self, id: String, name: String) {
        let Some(base) = self.file_base.clone() else {
            return;
        };
        let (user, pass) = (self.user.clone(), self.pass.clone());
        let log = self.file_log.clone();
        std::thread::spawn(move || {
            let mut c = FileClient::new(base, user, pass);
            c.login();
            match c.download(&id) {
                Ok(b) => {
                    let _ = std::fs::create_dir_all("downloads");
                    let p = format!("downloads/{name}");
                    match std::fs::write(&p, &b) {
                        Ok(_) => log.lock().unwrap().push(format!("{}{p}", tr("已下载到 "))),
                        Err(e) => log.lock().unwrap().push(format!("{}{e}", tr("保存失败："))),
                    }
                }
                Err(e) => log.lock().unwrap().push(format!("{}{e}", tr("下载失败："))),
            }
        });
    }

    /// Favorite a received image: keep its info and a copy of the original bytes locally.
    fn favorite(&mut self, info: &FileInfo) {
        if info.kind != "image" || self.favorites.iter().any(|f| f.id == info.id) {
            return;
        }
        self.favorites.push(Fav {
            id: info.id.clone(),
            name: info.name.clone(),
            kind: info.kind.clone(),
        });
        save_favorites(&self.favorites);
        let Some(base) = self.file_base.clone() else {
            return;
        };
        let (user, pass, id, name) = (
            self.user.clone(),
            self.pass.clone(),
            info.id.clone(),
            info.name.clone(),
        );
        let log = self.file_log.clone();
        std::thread::spawn(move || {
            let mut c = FileClient::new(base, user, pass);
            c.login();
            match c.download(&id) {
                Ok(b) => {
                    let _ = std::fs::create_dir_all(stickers_dir());
                    let _ = std::fs::write(stickers_dir().join(&id), &b);
                    log.lock().unwrap().push(format!("{}{name}", tr("已收藏表情 ")));
                }
                Err(e) => log.lock().unwrap().push(format!("{}{e}", tr("收藏下载失败："))),
            }
        });
    }

    fn remove_favorite(&mut self, id: &str) {
        self.favorites.retain(|f| f.id != id);
        save_favorites(&self.favorites);
        let _ = std::fs::remove_file(stickers_dir().join(id));
    }

    /// Send a favorited sticker: reuse the server copy if it still exists, else re-upload the stored bytes.
    fn send_sticker(&self, id: String, name: String) {
        let peer = self.sms_to.clone();
        let Some(base) = self.file_base.clone() else {
            return;
        };
        if peer.is_empty() {
            return;
        }
        let (user, pass) = (self.user.clone(), self.pass.clone());
        let tx = self.worker.as_ref().map(|(t, _)| t.clone());
        let log = self.file_log.clone();
        std::thread::spawn(move || {
            let mut c = FileClient::new(base, user, pass);
            c.login();
            let send_id = match c.info(&id) {
                Some(_) => id.clone(),
                None => {
                    let bytes = std::fs::read(stickers_dir().join(&id)).unwrap_or_default();
                    if bytes.is_empty() {
                        log.lock().unwrap().push(tr("该表情已失效").into());
                        return;
                    }
                    match c.upload(&name, &bytes) {
                        Ok(i) => i.id,
                        Err(e) => {
                            log.lock().unwrap().push(format!("{}{e}", tr("表情发送失败：")));
                            return;
                        }
                    }
                }
            };
            if let Some(tx) = tx {
                let _ = tx.send(Command::SendFile {
                    target: peer.clone(),
                    id: send_id,
                });
            }
            log.lock().unwrap().push(format!("{}{peer}", tr("已发送表情给 ")));
        });
    }

    /// Fetch a thumbnail for an image id once, off the UI thread; drain_previews turns it into a texture.
    fn request_preview(&mut self, id: &str) {
        if self.preview_requested.contains(id) {
            return;
        }
        let Some(base) = self.file_base.clone() else {
            return;
        };
        self.preview_requested.insert(id.to_string());
        let (user, pass, id2) = (self.user.clone(), self.pass.clone(), id.to_string());
        let slot = self.preview_slot.clone();
        std::thread::spawn(move || {
            let mut c = FileClient::new(base, user, pass);
            c.login();
            if let Ok(bytes) = c.preview(&id2) {
                if let Some(rgba) = crate::mediaprep::decode_rgba(&bytes) {
                    slot.lock().unwrap().push((id2, rgba));
                }
            }
        });
    }
    fn drain_previews(&mut self, ctx: &egui::Context) {
        let ready: Vec<(String, (usize, usize, Vec<u8>))> =
            std::mem::take(&mut *self.preview_slot.lock().unwrap());
        for (id, (w, h, rgba)) in ready {
            let img = egui::ColorImage::from_rgba_unmultiplied([w, h], &rgba);
            let tex = ctx.load_texture(format!("vm_prev_{id}"), img, egui::TextureOptions::LINEAR);
            self.previews.insert(id, tex);
        }
    }

    fn drain_events(&mut self) {
        let mut events = Vec::new();
        if let Some((_, rx)) = &self.worker {
            while let Ok(e) = rx.try_recv() {
                events.push(e);
            }
        }
        for e in events {
            match e {
                Event::Registered { files } => {
                    self.screen = Screen::Ready;
                    self.status = tr("已注册").into();
                    self.note(tr("注册成功"));
                    // Discover the file service; its base URL uses the SIP server host.
                    let host = self.server.split(':').next().unwrap_or("").to_string();
                    self.file_base = files.map(|f| f.base_url(&host));
                    self.checked_peer.clear();
                    *self.peer_ok.lock().unwrap() = None;
                    self.note(if self.file_base.is_some() {
                        tr("文件短信已开启")
                    } else {
                        tr("服务端未开启文件短信")
                    });
                }
                Event::RegisterFailed(c) => {
                    self.status = format!("{}{c}", tr("注册失败 "));
                    self.note(format!("{}{c}", tr("注册失败 ")));
                }
                Event::Ringing => {
                    self.status = tr("对方振铃…").into();
                    self.note(tr("对方振铃"));
                }
                Event::Connected { audio, video } => {
                    self.in_call = true;
                    let secure = audio.local_key.is_some();
                    self.status = format!(
                        "{}{}:{}{}{}",
                        tr("已接通 · 音频 "),
                        audio.remote.host,
                        audio.remote.port,
                        if secure { tr("(加密)") } else { String::new() },
                        video
                            .as_ref()
                            .map(|v| format!("{}{}:{}", tr(" · 视频 "), v.remote.host, v.remote.port))
                            .unwrap_or_default()
                    );
                    self.note(self.status.clone());
                    let rec_dir = if self.record {
                        Some(format!("recordings/{}", now_stamp()))
                    } else {
                        None
                    };
                    // Only (re)start audio when the endpoint changed; a mid-call re-INVITE keeps audio running
                    // (restarting would fail to rebind the local port and would blip the call).
                    let audio_remote = format!("{}:{}", audio.remote.host, audio.remote.port).parse().ok();
                    if self.audio.is_none() || self.audio_remote != audio_remote {
                        self.audio = None;
                        if let Some(remote) = audio_remote {
                            match AudioCall::start(40000, remote, 8, keys_of(&audio), rec_dir, self.audio_in.clone(), self.audio_out.clone()) {
                                Ok(a) => self.audio = Some(a),
                                Err(e) => self.note(format!("{}{e}", tr("音频启动失败："))),
                            }
                        }
                        self.audio_remote = audio_remote;
                    }
                    match &video {
                        Some(v) => {
                            let vep = format!("{}:{}", v.remote.host, v.remote.port).parse().ok();
                            if self.video.is_none() || self.video_remote != vep {
                                self.video = None;
                                if let Some(ep) = vep {
                                    match VideoCall::start(
                                        40002,
                                        ep,
                                        self.remote_slot.clone(),
                                        self.local_slot.clone(),
                                        keys_of(v),
                                    ) {
                                        Ok(vc) => {
                                            self.camera_off = false;
                                            self.video = Some(vc);
                                        }
                                        Err(e) => self.note(format!("{}{e}", tr("视频启动失败："))),
                                    }
                                }
                                self.video_remote = vep;
                            }
                        }
                        None => {
                            // peer dropped video (or we did): stop the local video stream
                            self.video = None;
                            self.video_remote = None;
                        }
                    }
                }
                Event::Incoming { from, video } => {
                    self.note(format!(
                        "{}{from}{}",
                        tr("来电："),
                        if video { tr("（视频）") } else { String::new() }
                    ));
                    self.incoming = Some(Incoming { from, video });
                }
                Event::Ended(r) => {
                    let r = crate::i18n::tr_dyn(&r);
                    self.in_call = false;
                    self.incoming = None;
                    self.audio = None; // drops AudioCall -> stops streams and threads
                    self.video = None;
                    self.audio_remote = None;
                    self.video_remote = None;
                    *self.remote_slot.lock().unwrap() = None;
                    *self.local_slot.lock().unwrap() = None;
                    self.status = r.clone();
                    self.note(format!("{}{r}", tr("通话结束：")));
                }
                Event::Sms { from, text } => self.note(format!("{}{from}: {text}", tr("短信 "))),
                Event::File {
                    from,
                    info,
                    message,
                } => {
                    if self.seen_msgs.insert(message) {
                        // dedup on the server message id (the server resends on reconnect)
                        self.note(format!(
                            "{}{from}: {} ({}, {} {})",
                            tr("收到文件 "),
                            info.name,
                            info.kind,
                            info.size,
                            tr("字节")
                        ));
                        self.received.push((from, info));
                        if self.received.len() > 50 {
                            self.received.remove(0);
                        }
                    }
                }
            }
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.drain_events();
        update_tex(ctx, &self.remote_slot, &mut self.remote_tex, "remote");
        update_tex(ctx, &self.local_slot, &mut self.local_tex, "local");
        self.drain_previews(ctx);
        self.check_peer();
        // surface status lines from background file threads
        let lines: Vec<String> = std::mem::take(&mut *self.file_log.lock().unwrap());
        for l in lines {
            self.note(l);
        }

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.heading(tr("LineFacet 桌面软电话"));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    // Language: Follow system / 简体中文 / 繁體中文 / English. Native names stay native;
                    // only the "follow system" label follows the current UI language.
                    let opts = crate::i18n::options();
                    let cur = opts
                        .iter()
                        .find(|(c, _)| *c == self.lang_pref)
                        .map(|(c, n)| if *c == "auto" { tr(n) } else { n.to_string() })
                        .unwrap_or_else(|| tr("跟随系统"));
                    egui::ComboBox::from_id_source("lang")
                        .selected_text(cur)
                        .show_ui(ui, |ui| {
                            for (code, name) in opts {
                                let label = if code == "auto" { tr(name) } else { name.to_string() };
                                if ui
                                    .selectable_label(self.lang_pref == code, label)
                                    .clicked()
                                {
                                    self.lang_pref = code.to_string();
                                    crate::i18n::save_pref(code);
                                    crate::i18n::apply_pref(code);
                                }
                            }
                        });
                });
            });
            ui.separator();
            if self.screen == Screen::Login {
                egui::Grid::new("login").num_columns(2).show(ui, |ui| {
                    ui.label(tr("分机号"));
                    ui.text_edit_singleline(&mut self.user);
                    ui.end_row();
                    ui.label(tr("密码"));
                    ui.add(egui::TextEdit::singleline(&mut self.pass).password(true));
                    ui.end_row();
                    ui.label(tr("认证域"));
                    ui.text_edit_singleline(&mut self.domain);
                    ui.end_row();
                    ui.label(tr("服务器 host:port"));
                    ui.text_edit_singleline(&mut self.server);
                    ui.end_row();
                    ui.label(tr("本地端口"));
                    ui.text_edit_singleline(&mut self.local_port);
                    ui.end_row();
                    ui.label(tr("加密 (SRTP)"));
                    ui.checkbox(&mut self.secure, tr("音视频使用 SRTP"));
                    ui.end_row();
                    ui.label(tr("录音"));
                    ui.checkbox(&mut self.record, tr("通话录音到 recordings/"));
                    ui.end_row();
                });
                if ui.button(tr("连接并注册")).clicked() {
                    self.connect();
                }
            } else {
                ui.label(&self.status);
                ui.separator();

                if let Some(inc) = &self.incoming {
                    let (from, video) = (inc.from.clone(), inc.video);
                    ui.group(|ui| {
                        ui.label(format!(
                            "{}{from}{}",
                            tr("来电："),
                            if video { tr("（视频）") } else { String::new() }
                        ));
                        ui.horizontal(|ui| {
                            if ui.button(tr("接听")).clicked() {
                                self.send(Command::Answer { video: None });
                                self.incoming = None;
                            }
                            if video && ui.button(tr("视频接听")).clicked() {
                                self.send(Command::Answer { video: Some(40002) });
                                self.incoming = None;
                            }
                            if ui.button(tr("拒接")).clicked() {
                                self.send(Command::Decline);
                                self.incoming = None;
                            }
                        });
                    });
                }

                if self.in_call {
                    if let Some(t) = &self.remote_tex {
                        ui.add(
                            egui::Image::new(egui::load::SizedTexture::from_handle(t))
                                .max_height(360.0),
                        );
                    }
                    if let Some(t) = &self.local_tex {
                        ui.label(tr("本机预览"));
                        ui.add(
                            egui::Image::new(egui::load::SizedTexture::from_handle(t))
                                .max_height(120.0),
                        );
                    }
                    ui.horizontal(|ui| {
                        // Mid-call video upgrade / downgrade (re-INVITE).
                        if self.video.is_none() {
                            if ui.button(tr("🎥 切换到视频")).clicked() {
                                self.send(Command::AddVideo { video: 40002 });
                            }
                        } else {
                            // Turn the local camera off/on (stays in the video call, still receives the peer).
                            let label = if self.camera_off { tr("📷 开启摄像头") } else { tr("🚫 关闭摄像头") };
                            if ui.button(label).clicked() {
                                self.camera_off = !self.camera_off;
                                if let Some(v) = &self.video {
                                    v.set_camera_off(self.camera_off);
                                }
                            }
                            if ui.button(tr("🔈 切回语音")).clicked() {
                                self.send(Command::DropVideo);
                            }
                        }
                        if ui.button(tr("挂断")).clicked() {
                            self.send(Command::Hangup);
                        }
                    });
                } else {
                    // Audio device pickers (apply to the next call). Empty selection = system default.
                    let ins = self.in_devices.clone();
                    let outs = self.out_devices.clone();
                    if !ins.is_empty() || !outs.is_empty() {
                        ui.horizontal(|ui| {
                            egui::ComboBox::from_label(tr("麦克风"))
                                .selected_text(self.audio_in.clone().unwrap_or_else(|| tr("默认").into()))
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(&mut self.audio_in, None, tr("默认"));
                                    for d in &ins {
                                        ui.selectable_value(&mut self.audio_in, Some(d.clone()), d);
                                    }
                                });
                            egui::ComboBox::from_label(tr("扬声器"))
                                .selected_text(self.audio_out.clone().unwrap_or_else(|| tr("默认").into()))
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(&mut self.audio_out, None, tr("默认"));
                                    for d in &outs {
                                        ui.selectable_value(&mut self.audio_out, Some(d.clone()), d);
                                    }
                                });
                            if ui.button("🔄").on_hover_text(tr("刷新设备列表")).clicked() {
                                self.in_devices = crate::media::input_names();
                                self.out_devices = crate::media::output_names();
                            }
                        });
                    }
                    ui.horizontal(|ui| {
                        ui.label(tr("拨号"));
                        ui.text_edit_singleline(&mut self.dial);
                    });
                    ui.horizontal(|ui| {
                        if ui.button(tr("📞 呼叫")).clicked() && !self.dial.is_empty() {
                            self.send(Command::Dial {
                                target: self.dial.clone(),
                                video: None,
                            });
                        }
                        if ui.button(tr("🎥 视频呼叫")).clicked() && !self.dial.is_empty() {
                            self.send(Command::Dial {
                                target: self.dial.clone(),
                                video: Some(40002),
                            });
                        }
                    });
                }

                ui.separator();
                ui.label(tr("短信"));
                ui.horizontal(|ui| {
                    ui.label(tr("发给"));
                    ui.text_edit_singleline(&mut self.sms_to);
                });
                ui.text_edit_multiline(&mut self.sms_text);
                if ui.button(tr("发送短信")).clicked() && !self.sms_to.is_empty() {
                    self.send(Command::Sms {
                        target: self.sms_to.clone(),
                        text: self.sms_text.clone(),
                    });
                    self.sms_text.clear();
                }

                // Rich controls — only for extension peers that accept files (spec §1).
                let rich = self.rich_enabled();
                if rich {
                    ui.horizontal_wrapped(|ui| {
                        for e in EMOJI {
                            if ui.button(*e).clicked() {
                                self.sms_text.push_str(e);
                            }
                        }
                    });
                    if ui.button(tr("📎 发送图片/录音/视频/文件")).clicked() {
                        self.send_file_dialog();
                    }
                    ui.small(tr("文件会上传到服务端并保存，供审计调阅。"));
                    // Favorited image stickers: click to send, right-click to remove.
                    let favs: Vec<Fav> = self.favorites.clone();
                    if !favs.is_empty() {
                        ui.label(tr("表情（收藏的图片）"));
                        let mut remove: Option<String> = None;
                        ui.horizontal_wrapped(|ui| {
                            for f in &favs {
                                let tex = self.previews.get(&f.id).cloned();
                                let resp = match tex {
                                    Some(t) => ui.add(
                                        egui::ImageButton::new(egui::Image::new(
                                            egui::load::SizedTexture::new(
                                                t.id(),
                                                egui::vec2(48.0, 48.0),
                                            ),
                                        ))
                                        .frame(true),
                                    ),
                                    None => {
                                        self.request_preview(&f.id);
                                        ui.button("🖼")
                                    }
                                };
                                if resp.clicked() {
                                    self.send_sticker(f.id.clone(), f.name.clone());
                                }
                                if resp.secondary_clicked() {
                                    remove = Some(f.id.clone());
                                }
                            }
                        });
                        if let Some(id) = remove {
                            self.remove_favorite(&id);
                        }
                    }
                } else if !self.sms_to.is_empty() {
                    ui.small(tr("对方为外线或服务号码，仅支持文字短信。"));
                }

                if !self.received.is_empty() {
                    ui.separator();
                    ui.label(tr("收到的文件"));
                    let recv: Vec<(String, FileInfo)> =
                        self.received.iter().rev().take(8).cloned().collect();
                    for (from, info) in recv {
                        let is_image = info.kind == "image";
                        let tex = if is_image {
                            let t = self.previews.get(&info.id).cloned();
                            if t.is_none() {
                                self.request_preview(&info.id);
                            }
                            t
                        } else {
                            None
                        };
                        ui.horizontal(|ui| {
                            if let Some(t) = &tex {
                                ui.add(egui::Image::new(egui::load::SizedTexture::new(
                                    t.id(),
                                    egui::vec2(72.0, 72.0),
                                )));
                            }
                            ui.vertical(|ui| {
                                ui.label(format!("{from}: {} ({})", info.name, info.kind));
                                ui.horizontal(|ui| {
                                    if ui.button(tr("下载")).clicked() {
                                        self.download_file(info.id.clone(), info.name.clone());
                                    }
                                    if is_image
                                        && !self.favorites.iter().any(|f| f.id == info.id)
                                        && ui.button(tr("收藏为表情")).clicked()
                                    {
                                        self.favorite(&info);
                                    }
                                });
                            });
                        });
                    }
                }
            }

            ui.separator();
            ui.label(tr("日志"));
            egui::ScrollArea::vertical()
                .max_height(180.0)
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    for line in &self.log {
                        ui.label(line);
                    }
                });
        });

        // Event-driven wake: poll the worker a few times a second while connected (keeps idle CPU low).
        if self.worker.is_some() {
            ctx.request_repaint_after(Duration::from_millis(150));
        }
    }
}

/// Upload the latest RGB frame from a slot into an egui texture (reusing the handle across frames).
fn update_tex(
    ctx: &egui::Context,
    slot: &FrameSlot,
    tex: &mut Option<egui::TextureHandle>,
    name: &str,
) {
    let frame = slot.lock().unwrap().clone();
    if let Some((w, h, rgb)) = frame {
        if rgb.len() == w * h * 3 {
            let img = egui::ColorImage::from_rgb([w, h], &rgb);
            match tex {
                Some(t) => t.set(img, egui::TextureOptions::LINEAR),
                None => *tex = Some(ctx.load_texture(name, img, egui::TextureOptions::LINEAR)),
            }
        }
    }
}

pub fn run() {
    crate::i18n::init();
    let options = eframe::NativeOptions::default();
    let _ = eframe::run_native(
        "LineFacet",
        options,
        Box::new(|_cc| Ok(Box::new(App::default()))),
    );
}
