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
use crate::records::{self, CallRec, Contact, Msg};

#[path = "chat.rs"]
mod chat;
#[path = "datasync.rs"]
mod datasync;
#[path = "extras.rs"]
mod extras;
#[path = "location.rs"]
mod location;
#[path = "more.rs"]
mod more;
#[path = "perms.rs"]
mod perms;
#[path = "ui.rs"]
mod ui;
use crate::media::{AudioCall, Keys};
use crate::udp::{self, Command};
use crate::video::{FrameSlot, VideoCall};
use linefacet_engine::conference::{self as conf, Caps, Info, Upgrade};
use ui::Page;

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

/// One member of a server-mixed conference, as the latest member-list MESSAGE reported it.
#[derive(Clone)]
struct ConfMember {
    number: String,
    state: String, // calling ringing joined left removed busy declined noanswer offline failed ("" = not yet known)
    muted: bool,
    video: bool,
}

/// The conference of the current or ringing call. The server sends the full list each time.
#[derive(Clone)]
struct ConfView {
    id: String,
    owner: String,
    room: String,
    members: Vec<ConfMember>,
}

impl ConfView {
    fn from_info(i: &Info) -> Self {
        ConfView {
            id: i.id.clone(),
            owner: i.owner.clone(),
            room: String::new(),
            members: i
                .members
                .iter()
                .map(|n| ConfMember {
                    number: n.clone(),
                    state: String::new(),
                    muted: false,
                    video: false,
                })
                .collect(),
        }
    }
    /// Replace the members from a member-list JSON body; false when it is for another conference.
    fn apply_roster(&mut self, json: &str) -> bool {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(json) else {
            return false;
        };
        if v.get("conference").and_then(|x| x.as_str()) != Some(self.id.as_str()) {
            return false;
        }
        if let Some(o) = v.get("owner").and_then(|x| x.as_str()) {
            self.owner = o.to_string();
        }
        self.room = v
            .get("room")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        self.members = v
            .get("members")
            .and_then(|m| m.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|m| {
                        let n = m.get("number")?.as_str()?.trim().to_string();
                        (!n.is_empty()).then(|| ConfMember {
                            number: n,
                            state: m
                                .get("state")
                                .and_then(|s| s.as_str())
                                .unwrap_or("")
                                .to_string(),
                            muted: m.get("muted").and_then(|b| b.as_bool()).unwrap_or(false),
                            video: m.get("video").and_then(|b| b.as_bool()).unwrap_or(false),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        true
    }
    fn count(&self, states: &[&str]) -> usize {
        self.members
            .iter()
            .filter(|m| states.contains(&m.state.as_str()))
            .count()
    }
}

fn member_state(s: &str) -> String {
    let t = match s {
        "calling" => "正在呼叫",
        "ringing" => "响铃中",
        "joined" => "已加入",
        "left" => "已离开",
        "removed" => "被移出",
        "busy" => "忙线",
        "declined" => "拒绝",
        "noanswer" => "无人接听",
        "offline" => "不在线",
        "failed" => "无法加入",
        _ => return String::new(),
    };
    tr(t)
}

/// Numbers typed as "1203, 1204 1205" (also 、，*;).
fn split_numbers(s: &str) -> Vec<String> {
    s.split(|c: char| matches!(c, ',' | '，' | '、' | ';' | '；' | '*') || c.is_whitespace())
        .map(|x| x.trim().to_string())
        .filter(|x| !x.is_empty())
        .collect()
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
    crate::paths::sub("stickers")
}

/// A server-supplied file name made safe to save: no directories, no reserved characters, not empty.
fn safe_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let clean: String = base
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let clean = clean.trim().trim_matches('.').to_string();
    if clean.is_empty() {
        "file".to_string()
    } else {
        clean.chars().take(120).collect()
    }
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
    /// Server address (IP or domain) and SIP port: two fields, like on the phone.
    server: String,
    port: String,
    secure: bool,
    record: bool,
    remember: bool,
    enter_pressed: bool,
    open_terms_login: bool,
    /// Everything added for parity with the phone (more.rs).
    x: more::Extra,
    /// Attachments, voice messages and groups (chat.rs).
    c: chat::ChatX,
    /// 发送位置 / 共享实时位置 (location.rs).
    loc: location::LocX,
    /// for background work started outside a frame's drawing (kept from the first frame)
    ctx: Option<egui::Context>,
    /// The rest of the phone's features (extras.rs).
    e: extras::ExtrasX,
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
    // server-mixed conferences (extensions only) and the minimum-version refusal
    conf_caps: Option<Caps>,
    conference: Option<ConfView>,
    conf_input: String,
    last_conference: Option<String>, // id of the last conference, for "回到会议" after a dropout
    call_peer: String, // who the current call is with (the dialled number or the caller)
    pending_conf: Option<(std::time::Instant, String, Option<u16>)>, // two-party -> conference: dial after BYE
    upgrade: Option<Upgrade>,
    // the phone-style screens (ui.rs)
    page: Page,
    icons: Option<std::rc::Rc<crate::theme::Icons>>,
    fonts_ok: bool,
    muted: bool,
    dialing: bool, // outgoing call not answered yet (call screen shows "正在呼叫…")
    call_incoming: bool, // for the call log
    call_video: bool,
    call_at: u64,
    call_started: Option<std::time::Instant>,
    calls: Vec<CallRec>,
    calls_seen: u64, // missed-call badge counts calls after this
    messages: Vec<Msg>,
    messages_dirty: bool,
    chat_peer: String,
    new_chat: bool,
    show_emoji: bool,
    contacts: Vec<Contact>,
    contact_sel: Option<usize>,
    contact_edit: Contact,
    contact_search: String,
    editing: bool,
    show_add: bool,
    ringer: Option<crate::tones::Player>,
    preview_ring: Option<(crate::tones::Player, std::time::Instant)>,
    /// settings, contacts, calls and messages of this extension's devices (datasync.rs)
    sync: datasync::Sync,
}

impl Default for App {
    fn default() -> Self {
        // the records of the extension signed in last time (each extension has its own)
        if let Some(s) = records::load_account() {
            records::use_profile(&format!("{}@{}", s.user, s.host));
        }
        let (account, server) = crate::account_from_env()
            .map(|(a, s)| (Some(a), s.to_string()))
            .unwrap_or((None, String::new()));
        let a = account.unwrap_or(Account {
            user: String::new(),
            pass: String::new(),
            domain: "NexusLink".into(),
            server_host: String::new(),
            server_port: 5060,
            local_host: "0.0.0.0".into(),
            local_port: 0,
            secure: false,
        });
        let (host, port) = match server.rsplit_once(':') {
            Some((h, p)) => (h.to_string(), p.to_string()),
            None => (server.clone(), "5060".to_string()),
        };
        App {
            screen: Screen::Login,
            user: a.user,
            pass: a.pass,
            domain: a.domain,
            server: host,
            port,
            secure: a.secure,
            record: false,
            remember: true, // sign in by itself next time (the password is kept encrypted)
            enter_pressed: false,
            open_terms_login: false,
            x: more::Extra::default(),
            c: Default::default(),
            loc: Default::default(),
            ctx: None,
            e: Default::default(),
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
            conf_caps: None,
            conference: None,
            conf_input: String::new(),
            last_conference: None,
            call_peer: String::new(),
            pending_conf: None,
            upgrade: None,
            page: Page::Dial,
            icons: None,
            fonts_ok: true,
            muted: false,
            dialing: false,
            call_incoming: false,
            call_video: false,
            call_at: 0,
            call_started: None,
            calls: records::load_calls(),
            calls_seen: records::unix_now(),
            messages: records::load_messages(),
            messages_dirty: false,
            chat_peer: String::new(),
            new_chat: false,
            show_emoji: false,
            contacts: records::load_contacts(),
            sync: datasync::Sync::new(crate::paths::data_dir()),
            contact_sel: None,
            contact_edit: Contact::default(),
            contact_search: String::new(),
            editing: false,
            show_add: false,
            ringer: None,
            preview_ring: None,
        }
        .with_saved_account()
    }
}

impl App {
    /// The sign-in fields from last time (the password is never stored).
    fn with_saved_account(mut self) -> Self {
        if let Some(a) = records::load_account() {
            if !a.user.is_empty() {
                self.user = a.user;
            }
            if !a.domain.is_empty() {
                self.domain = a.domain;
            }
            if !a.host.is_empty() {
                self.server = a.host;
            }
            if !a.port.is_empty() {
                self.port = a.port;
            }
            self.secure = a.secure;
            self.record = a.record;
            self.remember = a.remember;
            if a.remember {
                self.pass = crate::vault::open("sip-password", &a.pass_sealed);
            }
        }
        self
    }

    fn save_account(&self) {
        records::save_account(&records::Account {
            user: self.user.trim().to_string(),
            domain: self.domain.trim().to_string(),
            host: self.server.trim().to_string(),
            port: self.port.trim().to_string(),
            secure: self.secure,
            record: self.record,
            remember: self.remember,
            pass_sealed: if self.remember {
                crate::vault::seal("sip-password", &self.pass)
            } else {
                String::new()
            },
        });
    }

    fn note(&mut self, s: impl Into<String>) {
        let s = s.into();
        extras::log_line(&s);
        self.log.push(s);
        if self.log.len() > 200 {
            self.log.remove(0);
        }
    }

    fn connect(&mut self) {
        use std::net::ToSocketAddrs;
        // a new sign-in (new Call-ID): forget what the last one was told
        self.x.other_call = None;
        self.x.signout_after_call = None;
        let host = self.server.trim().trim_start_matches("sip:").to_string();
        let Ok(port) = self.port.trim().parse::<u16>() else {
            self.x.reg_error = tr("SIP 端口应为 1–65535 的数字");
            return;
        };
        if host.is_empty() || port == 0 {
            self.x.reg_error = tr("请填写服务器地址和端口");
            return;
        }
        let Some(addr) = (host.as_str(), port)
            .to_socket_addrs()
            .ok()
            .and_then(|mut a| {
                a.find(|x| x.is_ipv4())
                    .or_else(|| (host.as_str(), port).to_socket_addrs().ok()?.next())
            })
        else {
            self.x.reg_error = tr("找不到这个服务器地址，请检查");
            self.note(tr("服务器地址无效"));
            return;
        };
        let account = Account {
            user: self.user.trim().to_string(),
            pass: self.pass.clone(),
            domain: self.domain.trim().to_string(),
            server_host: addr.ip().to_string(),
            server_port: addr.port(),
            local_host: "0.0.0.0".into(), // the worker fills in the address that routes to the server
            local_port: 0,                // any free port, like the phone
            secure: self.secure,
        };
        self.save_account();
        self.use_extension();
        self.send(Command::Quit); // a previous worker signs out first
        self.worker = None;
        self.upgrade = None;
        self.x.reg_error.clear();
        self.x.device_limit = None;
        let mut setup = self.worker_setup();
        if let Some(c) = self.ctx.clone() {
            setup.wake = Some(std::sync::Arc::new(move || c.request_repaint()));
        }
        match udp::spawn(account, addr, setup) {
            Ok(w) => {
                self.sync.set_worker(Some(w.0.clone()));
                self.worker = Some(w);
                self.x.sent_location = self.x.loc.report(); // already in the first REGISTER
                self.screen = Screen::Registering;
                self.status = tr("正在注册…");
                self.note(tr("已发送注册请求"));
            }
            Err(e) => self.note(format!("{}{e}", tr("无法建立 UDP："))),
        }
    }

    fn own(&self) -> String {
        self.user.trim().to_string()
    }

    /// Everything that ends a call locally or remotely: media down, state cleared.
    fn end_call(&mut self, reason: String) {
        self.next_backdrop();
        self.ringer = None;
        self.x.ringback = None;
        self.x.on_hold = false;
        self.x.keypad = false;
        if (self.in_call || self.dialing || self.incoming.is_some()) && !self.call_peer.is_empty() {
            self.calls.push(CallRec {
                peer: self.call_peer.clone(),
                incoming: self.call_incoming,
                video: self.call_video,
                at: if self.call_at > 0 {
                    self.call_at
                } else {
                    records::unix_now()
                },
                secs: self
                    .call_started
                    .map(|t| t.elapsed().as_secs())
                    .unwrap_or(0),
                outcome: reason.clone(),
                conference: self
                    .conference
                    .as_ref()
                    .map(|c| c.id.clone())
                    .unwrap_or_default(),
                elsewhere: std::mem::take(&mut self.x.elsewhere),
            });
            records::save_calls(&mut self.calls);
        }
        self.dialing = false;
        self.call_started = None;
        self.muted = false;
        self.show_add = false;
        self.camera_off = false;
        self.in_call = false;
        self.incoming = None;
        self.audio = None; // drops AudioCall -> stops streams and threads
        if let Some(t) = self.x.signout_after_call.take() {
            // signed out by the server during the call: leave now that it is over
            self.more_event(Event::DeviceLimit(t));
        }
        if let Some(dir) = self.x.rec_dir.take() {
            // one file with both sides, named like the phone's: 年月日时分秒-主叫-被叫
            let (caller, callee) = if self.call_incoming {
                (self.call_peer.clone(), self.own())
            } else {
                (self.own(), self.call_peer.clone())
            };
            let safe = |s: &str| {
                s.chars()
                    .map(|c| {
                        if c.is_ascii_alphanumeric() || c == '+' {
                            c
                        } else {
                            '_'
                        }
                    })
                    .collect::<String>()
            };
            let name = format!(
                "{}-{}-{}",
                records::stamp(self.call_at.max(1)),
                safe(&caller),
                safe(&callee)
            );
            let format = self.x.prefs.record_format.clone();
            crate::media::finish_recording(dir, crate::paths::sub("recordings").join(name), format);
        }
        self.x.recording = false;
        self.video = None;
        self.x.video_send = false;
        self.x.video_recv = false;
        self.remote_tex = None;
        self.local_tex = None;
        self.audio_remote = None;
        self.video_remote = None;
        *self.remote_slot.lock().unwrap() = None;
        *self.local_slot.lock().unwrap() = None;
        if let Some(c) = self.conference.take() {
            self.last_conference = Some(c.id);
        }
        self.status = reason.clone();
        self.note(format!("{}{reason}", tr("通话结束：")));
    }

    fn hang_up(&mut self) {
        self.send(Command::Hangup);
        self.end_call(tr("本端挂断"));
    }

    /// Extensions from the input box, without our own; reports the reason when unusable.
    fn wanted(&mut self, exclude: &[String]) -> Option<Vec<String>> {
        let typed: Vec<String> = split_numbers(&self.conf_input)
            .into_iter()
            .filter(|n| !exclude.contains(n))
            .collect();
        match conf::extensions(&typed, &self.own()) {
            Ok(v) => Some(v),
            Err(why) => {
                self.note(tr(why));
                None
            }
        }
    }

    /// Admin limit (including the organiser); None = unlimited.
    fn room_left(&self, present: usize) -> Option<usize> {
        self.conf_caps
            .as_ref()
            .and_then(|c| c.max)
            .map(|m| (m as usize).saturating_sub(present))
    }

    fn start_conference(&mut self, video: bool) {
        let Some(list) = self.wanted(&[]) else {
            return;
        };
        if let Some(left) = self.room_left(1) {
            if list.len() > left {
                self.note(format!(
                    "{}{}{}",
                    tr("会议最多 "),
                    left + 1,
                    tr(" 人（含自己）")
                ));
                return;
            }
        }
        let target = list.join("*");
        if !self.may_dial(&target) {
            return;
        }
        self.begin_outgoing(&target, video);
        self.conf_input.clear();
        self.send(Command::DialConference {
            target,
            video: video.then_some(40002),
        });
    }

    /// 加人: invite into the conference, or turn a two-party extension call into one. The server cannot
    /// convert a call by itself: BYE first, then about a second later INVITE peer*new.
    fn add_people(&mut self) {
        if let Some(c) = self.conference.clone() {
            let present: Vec<String> = c
                .members
                .iter()
                .filter(|m| matches!(m.state.as_str(), "joined" | "calling" | "ringing" | ""))
                .map(|m| m.number.clone())
                .collect();
            let Some(list) = self.wanted(&present) else {
                return;
            };
            if let Some(left) = self.room_left(present.len().max(1)) {
                if list.len() > left {
                    self.note(tr("会议人数已满"));
                    return;
                }
            }
            self.conf_input.clear();
            self.send(Command::Conference {
                id: c.id,
                body: conf::invite_body(&list),
            });
            self.note(tr("正在邀请…"));
            return;
        }
        let peer = self.call_peer.clone();
        if !conf::is_extension(&peer) {
            self.note(tr("外线通话不能转为会议"));
            return;
        }
        let Some(list) = self.wanted(std::slice::from_ref(&peer)) else {
            return;
        };
        if let Some(left) = self.room_left(2) {
            if list.len() > left {
                self.note(tr("会议人数已满"));
                return;
            }
        }
        let video = self.video.is_some().then_some(40002);
        let target = std::iter::once(peer)
            .chain(list)
            .collect::<Vec<_>>()
            .join("*");
        self.conf_input.clear();
        self.send(Command::Hangup);
        self.end_call(tr("已转为会议"));
        self.call_peer = target.clone();
        self.pending_conf = Some((
            std::time::Instant::now() + std::time::Duration::from_millis(1500),
            target,
            video,
        ));
    }

    fn conference_control(&mut self, body: String) {
        if let Some(c) = &self.conference {
            let id = c.id.clone();
            self.send(Command::Conference { id, body });
        }
    }

    fn send(&self, cmd: Command) {
        if let Some((tx, _)) = &self.worker {
            let _ = tx.send(cmd);
        }
    }

    /// Rich controls (emoji, stickers, file send) are shown only when the server has file SMS on AND
    /// `/v1/numbers/{peer}` reported files:true for exactly the current recipient.
    /// Our account is a SIP extension (short number), not an outside line.
    pub(super) fn own_extension(&self) -> bool {
        crate::groups::extension(&self.user)
    }

    /// Both ends are SIP extensions: emoji, attachments, voice messages and groups. With an outside number
    /// there is only plain text.
    /// (server docs 群组短信 §1, 文件短信 §1): only between SIP extensions, only while registered; until the
    /// server has said the other number is an extension, everything stays hidden.
    pub(super) fn extension_chat(&mut self) -> bool {
        if !self.own_extension() || !self.x.registered || self.sms_to.is_empty() {
            return false;
        }
        if self.sms_to.starts_with(crate::groups::PREFIX) {
            return true;
        }
        let peer = self.sms_to.trim().to_string();
        match self.peer_extension(&peer) {
            Some(Some(yes)) => yes,
            // the server could not answer op=number: the file service's answer (files:true), if any
            Some(None) => self.file_base.is_some() && self.rich_enabled(),
            None => false,
        }
    }

    fn rich_enabled(&self) -> bool {
        self.own_extension()
            && self.x.registered
            && self.file_base.is_some()
            && matches!(&*self.peer_ok.lock().unwrap(), Some((n, true)) if *n == self.sms_to)
    }

    /// When the recipient changes, ask the server whether it accepts files (off the UI thread).
    fn check_peer(&mut self) {
        if self.file_base.is_none()
            || self.sms_to.is_empty()
            || self.sms_to.starts_with(crate::groups::PREFIX)
            || self.sms_to == self.checked_peer
        {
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
        self.send_picked(false);
    }
    /// The composer's picture button: only pictures and videos in the file dialog.
    fn send_media_dialog(&mut self) {
        self.send_picked(true);
    }
    fn send_picked(&mut self, media: bool) {
        let peer = self.sms_to.clone();
        let Some(up) = self.uploader(&peer) else {
            return;
        };
        let mut dialog = rfd::FileDialog::new();
        if media {
            dialog = dialog.add_filter(
                tr("图片和视频"),
                &[
                    "jpg", "jpeg", "png", "gif", "webp", "bmp", "heic", "mp4", "mov", "m4v", "3gp",
                    "webm", "mkv",
                ],
            );
        }
        let Some(path) = dialog.pick_file() else {
            return;
        };
        let log = self.file_log.clone();
        std::thread::spawn(move || {
            let mut name = path
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "file".into());
            let read_original = || match std::fs::read(&path) {
                Ok(b) => Some(b),
                Err(e) => {
                    log.lock()
                        .unwrap()
                        .push(format!("{}{e}", tr("读取文件失败：")));
                    None
                }
            };
            // Shrink pictures (JPEG) and, when the system ffmpeg is available, videos too; otherwise as-is.
            // what it really is, from the content (a video with an unusual or missing extension is still a video)
            let what = crate::sniff::file(&path)
                .or(crate::sniff::by_name(&name))
                .unwrap_or("file");
            let (bytes, kind) = if what == "image" && crate::mediaprep::is_image(&name) {
                match crate::mediaprep::image_jpeg(&path) {
                    Some(jpg) => {
                        name = crate::mediaprep::with_ext(&name, "jpg");
                        (Some(jpg), "image")
                    }
                    None => (read_original(), "image"),
                }
            } else if what == "image" {
                (read_original(), "image")
            } else if what == "video" {
                let small = crate::mediaprep::video_ffmpeg(&path).and_then(|out| {
                    let d = std::fs::read(&out).ok();
                    let _ = std::fs::remove_file(&out);
                    d
                });
                match small {
                    Some(b) => {
                        name = crate::mediaprep::with_ext(&name, "mp4");
                        (Some(b), "video")
                    }
                    None => (read_original(), "video"),
                }
            } else {
                (
                    read_original(),
                    if what == "audio" { "audio" } else { "file" },
                )
            };
            if let Some(b) = bytes {
                up.run(&name, &b, kind);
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
                    log.lock()
                        .unwrap()
                        .push(format!("{}{name}", tr("已收藏表情 ")));
                }
                Err(e) => log
                    .lock()
                    .unwrap()
                    .push(format!("{}{e}", tr("收藏下载失败："))),
            }
        });
    }

    fn remove_favorite(&mut self, id: &str) {
        self.favorites.retain(|f| f.id != id);
        save_favorites(&self.favorites);
        let _ = std::fs::remove_file(stickers_dir().join(id));
    }

    /// Send a favorited sticker: reuse the server copy if it still exists, else re-upload the stored bytes.
    fn send_sticker(&mut self, id: String, name: String) {
        let peer = self.sms_to.clone();
        if peer.is_empty() {
            return;
        }
        let Some(up) = self.uploader(&peer) else {
            return;
        };
        let log = self.file_log.clone();
        std::thread::spawn(move || {
            let bytes = std::fs::read(stickers_dir().join(&id)).unwrap_or_default();
            let mut c = up.client();
            // server doc 文件短信 §3: only a file still in its original state is sent again by id; a
            // compacted one is uploaded again from our copy (when there is none, it still goes by id)
            match c.info(&id).filter(|i| {
                i.state != "gone"
                    && (i.state.is_empty() || i.state == "original" || bytes.is_empty())
            }) {
                Some(info) => {
                    if !bytes.is_empty() {
                        chat::keep_sent(&id, &bytes);
                    }
                    up.announce((id.clone(), name.clone(), "image".into(), info.size));
                }
                None if bytes.is_empty() => log.lock().unwrap().push(tr("该表情已失效")),
                None => up.run(&name, &bytes, "image"),
            }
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
                Event::Registered { files, conference } => {
                    self.x.registered = true;
                    self.c.outbox_now = true; // messages the server never answered go at once
                    self.conf_caps = conference;
                    self.upgrade = None;
                    self.x.reg_error.clear();
                    if self.screen != Screen::Ready {
                        self.screen = Screen::Ready;
                        self.on_signed_in();
                    }
                    self.status = tr("已注册");
                    self.note(tr("注册成功"));
                    // Discover the file service; its base URL uses the SIP server host.
                    let host = self.server.trim().to_string();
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
                    self.x.registered = false;
                    self.register_failed(c);
                }
                Event::Ringing => {
                    self.status = tr("对方振铃…");
                    self.note(tr("对方振铃"));
                    self.start_ringback();
                }
                Event::Connected { audio, video } => {
                    let was_asking = std::mem::take(&mut self.x.video_asking);
                    if !self.x.video_waiting && was_asking && video.is_none() {
                        // no 180 came: the other side was never asked (old app, or it cannot do video now)
                        self.note(tr("对方的软件没有弹出视频请求（对方的版本较旧或当前不能视频），继续语音通话"));
                    }
                    if std::mem::take(&mut self.x.video_waiting) {
                        match &video {
                            None => self.note(tr("对方未同意打开视频，继续语音通话")), // m=video 0
                            // declined (recvonly): the other side sees us, we do not see it
                            Some(v) if !v.recv => {
                                self.note(tr("对方没有打开视频：对方能看到你，你看不到对方"))
                            }
                            Some(_) => {}
                        }
                    }
                    self.in_call = true;
                    self.dialing = false;
                    self.ringer = None;
                    self.x.ringback = None;
                    self.incoming = None;
                    self.call_started
                        .get_or_insert_with(std::time::Instant::now);
                    if video.is_some() {
                        self.call_video = true;
                    }
                    let secure = audio.local_key.is_some();
                    self.status = format!(
                        "{}{}:{}{}{}",
                        tr("已接通 · 音频 "),
                        audio.remote.host,
                        audio.remote.port,
                        if secure {
                            tr("(加密)")
                        } else {
                            String::new()
                        },
                        video
                            .as_ref()
                            .map(|v| format!(
                                "{}{}:{}",
                                tr(" · 视频 "),
                                v.remote.host,
                                v.remote.port
                            ))
                            .unwrap_or_default()
                    );
                    self.note(self.status.clone());
                    // every call can be recorded (automatically, or with the call screen's button)
                    let dir = self.x.rec_dir.get_or_insert_with(|| {
                        crate::paths::sub("recordings").join(format!(".call-{}", now_stamp()))
                    });
                    let rec_dir = Some(dir.to_string_lossy().to_string());
                    // Only (re)start audio when the endpoint changed; a mid-call re-INVITE keeps audio running
                    // (restarting would fail to rebind the local port and would blip the call).
                    let audio_remote = format!("{}:{}", audio.remote.host, audio.remote.port)
                        .parse()
                        .ok();
                    if self.audio.is_none() || self.audio_remote != audio_remote {
                        self.audio = None;
                        if let Some(remote) = audio_remote {
                            match AudioCall::start(
                                40000,
                                remote,
                                audio.pt,
                                keys_of(&audio),
                                rec_dir,
                                self.audio_in.clone(),
                                self.audio_out.clone(),
                            ) {
                                Ok(a) => {
                                    a.set_recording(self.record || self.x.recording);
                                    self.x.recording = self.record || self.x.recording;
                                    self.audio = Some(a);
                                }
                                Err(e) => self.note(format!("{}{e}", tr("音频启动失败："))),
                            }
                        }
                        self.audio_remote = audio_remote;
                    }
                    if let Some(a) = &self.audio {
                        a.set_muted(self.muted || !audio.send);
                    }
                    self.x.dtmf_pt = audio.dtmf_pt;
                    match &video {
                        Some(v) => {
                            let vep = format!("{}:{}", v.remote.host, v.remote.port).parse().ok();
                            let was_recv = self.x.video_recv;
                            self.x.video_send = v.send;
                            self.x.video_recv = v.recv;
                            if !v.recv {
                                // the other side closed (or never opened) its camera: no stale picture
                                *self.remote_slot.lock().unwrap() = None;
                                self.remote_tex = None;
                            } else if !was_recv {
                                if let Some(vc) = &self.video {
                                    vc.request_keyframe();
                                }
                            }
                            if self.video.is_none() || self.video_remote != vep {
                                self.video = None;
                                if let Some(ep) = vep {
                                    match VideoCall::start(
                                        40002,
                                        ep,
                                        self.remote_slot.clone(),
                                        self.local_slot.clone(),
                                        keys_of(v),
                                        v.send,
                                    ) {
                                        Ok(vc) => {
                                            self.camera_off = !v.send;
                                            self.video = Some(vc);
                                        }
                                        Err(e) => self.note(format!("{}{e}", tr("视频启动失败："))),
                                    }
                                }
                                self.video_remote = vep;
                            } else if let Some(vc) = &self.video {
                                // our camera follows whether we send: closed → its light goes off
                                vc.set_camera_off(!v.send);
                                self.camera_off = !v.send;
                            }
                            if !v.send {
                                *self.local_slot.lock().unwrap() = None;
                            }
                        }
                        None => {
                            // nobody sends a picture any more: back to the voice screen
                            self.video = None;
                            self.video_remote = None;
                            self.x.video_send = false;
                            self.x.video_recv = false;
                            *self.remote_slot.lock().unwrap() = None;
                            self.remote_tex = None;
                        }
                    }
                }
                Event::UpgradeRequired(u) => {
                    self.status = tr_upgrade(&u);
                    self.note(self.status.clone());
                    self.upgrade = Some(u);
                }
                Event::Conference(i) => {
                    let keep = self.conference.as_ref().filter(|c| c.id == i.id).cloned();
                    self.conference = Some(keep.unwrap_or_else(|| ConfView::from_info(&i)));
                }
                Event::ConferenceRoster(json) => {
                    if let Some(c) = self.conference.as_mut() {
                        c.apply_roster(&json);
                    }
                }
                Event::ConferenceRefused(t) => self.note(crate::i18n::tr_dyn(&t)),
                Event::Incoming { from, video } => {
                    if self.in_devices.is_empty()
                        && crate::media::input_names().is_empty()
                        && std::env::var_os("LINEFACET_ALLOW_NO_MIC").is_none()
                    {
                        // no microphone: tell the server why (doc 远程留言访问 §10), do not ring
                        self.send(Command::Reject {
                            code: 480,
                            reason: "Temporarily Unavailable".into(),
                            note: "permission".into(),
                        });
                        self.note(format!("{}{from}", tr("没有麦克风，已拒接来电 ")));
                        continue;
                    }
                    self.call_peer = from.clone();
                    self.call_incoming = true;
                    self.call_video = video;
                    self.call_at = records::unix_now();
                    self.call_started = None;
                    self.muted = false;
                    if self.ringer.is_none() {
                        let ring = self.ring_for(&from);
                        self.ringer = crate::tones::Player::tone(
                            self.audio_out.as_deref(),
                            crate::tones::Kind::Ring,
                            &ring,
                            true,
                        );
                    }
                    self.x.notify_call(&from, video);
                    self.note(format!(
                        "{}{from}{}",
                        tr("来电："),
                        if video {
                            tr("（视频）")
                        } else {
                            String::new()
                        }
                    ));
                    self.incoming = Some(Incoming { from, video });
                }
                Event::Ended(r) => {
                    self.x.other_checked = None;
                    self.x.video_waiting = false;
                    self.x.video_retry = None;
                    self.x.video_ask = None;
                    let r = crate::i18n::tr_dyn(&r);
                    if self.x.failed_prompt.is_some() && (self.dialing || self.in_call) {
                        // keep the call screen with the reason while the prompt speaks
                        self.x.failed_text = r.clone();
                    }
                    self.end_call(r);
                }
                Event::Sms {
                    from,
                    text,
                    outgoing,
                    at,
                    id,
                    mid,
                    state,
                    receipt,
                } => {
                    // every device gets each message; a late or repeated delivery keeps its From + Call-ID
                    if !self.seen_msgs.insert(id) {
                        continue;
                    }
                    let front = self
                        .ctx
                        .as_ref()
                        .map(|c| self.foreground(c))
                        .unwrap_or(true);
                    let read =
                        outgoing || (front && self.page == Page::Sms && self.chat_peer == from);
                    if !outgoing {
                        // a copy of what another of our devices sent: shown as sent, no notice or tone
                        self.note(format!("{}{from}: {text}", tr("短信 ")));
                        self.sms_arrived(&from, &text);
                    }
                    let at = at.unwrap_or_else(records::unix_now);
                    // shown in the order they were sent (X-LineFacet-Time), not the order they arrived
                    let pos = self
                        .messages
                        .iter()
                        .rposition(|m| m.at <= at)
                        .map(|i| i + 1)
                        .unwrap_or(0);
                    self.messages.insert(
                        pos,
                        Msg {
                            peer: from,
                            me: outgoing,
                            at,
                            text,
                            file: None,
                            read,
                            mid,
                            seen: state == "read",
                            sstate: state,
                            srv_receipt: receipt,
                            ..Default::default()
                        },
                    );
                    self.messages_dirty = true;
                }
                Event::File {
                    from,
                    info,
                    message,
                    mid,
                    to,
                    state,
                    receipt,
                } => {
                    // a copy of a file we sent from another device: ours, to `to`
                    let (from, me) = match to {
                        Some(t) => (t, true),
                        None => (from, false),
                    };
                    if self.seen_msgs.insert(message) {
                        // dedup on the server message id (the server resends on reconnect)
                        if !me {
                            self.note(format!(
                                "{}{from}: {} ({}, {} {})",
                                tr("收到文件 "),
                                info.name,
                                info.kind,
                                info.size,
                                tr("字节")
                            ));
                        }
                        let front = self
                            .ctx
                            .as_ref()
                            .map(|c| self.foreground(c))
                            .unwrap_or(true);
                        let read =
                            me || (front && self.page == Page::Sms && self.chat_peer == from);
                        let at = if info.time > 1_500_000_000 && info.time < 4_000_000_000 {
                            info.time
                        } else {
                            records::unix_now()
                        };
                        // a voice message keeps its length in the (never shown) name, like our own
                        let name = match (info.voice, info.duration) {
                            (true, Some(d)) => {
                                let ext = info
                                    .name
                                    .rsplit('.')
                                    .next()
                                    .filter(|e| e.len() <= 4)
                                    .unwrap_or("m4a");
                                format!("voice-{at}-{}s.{ext}", d.max(1))
                            }
                            _ => info.name.clone(),
                        };
                        self.messages.push(Msg {
                            peer: from.clone(),
                            me,
                            at,
                            text: String::new(),
                            file: Some((info.id.clone(), name, info.kind.clone(), info.size)),
                            read,
                            mid,
                            voice: info.voice,
                            seen: state == "read",
                            sstate: state,
                            srv_receipt: receipt,
                            ..Default::default()
                        });
                        self.messages_dirty = true;
                        if !me {
                            self.received.push((from, info));
                        }
                        if self.received.len() > 50 {
                            self.received.remove(0);
                        }
                    }
                }
                Event::Group {
                    from,
                    body,
                    sent,
                    at,
                } => self.on_group(from, body, sent, at),
                other => {
                    if let Some(e) = self.location_event(other) {
                        self.more_event(e)
                    }
                }
            }
        }
    }
}

impl eframe::App for App {
    /// Transparent: the main window paints its own background; the tray menu's rounded corners stay see-through.
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 0.0]
    }

    /// Quitting: sign out first, so calls stop coming to this computer at once (not after the binding expires).
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if self.worker.is_some() {
            self.send(Command::Quit);
            std::thread::sleep(Duration::from_millis(700));
        }
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.ctx.is_none() {
            self.ctx = Some(ctx.clone());
        }
        self.drain_events();
        if let Some((at, target, video)) = self.pending_conf.clone() {
            let now = std::time::Instant::now();
            if now >= at {
                self.pending_conf = None;
                self.begin_outgoing(&target, video.is_some());
                self.send(Command::DialConference { target, video });
            } else {
                ctx.request_repaint_after(at - now);
            }
        }
        update_tex(ctx, &self.remote_slot, &mut self.remote_tex, "remote");
        update_tex(ctx, &self.local_slot, &mut self.local_tex, "local");
        self.drain_previews(ctx);
        self.check_peer();
        // surface status lines from background file threads
        let lines: Vec<String> = std::mem::take(&mut *self.file_log.lock().unwrap());
        for l in lines {
            self.note(l);
        }

        if self.messages_dirty {
            self.messages_dirty = false;
            records::save_messages(&mut self.messages);
        }
        if self
            .preview_ring
            .as_ref()
            .map(|(_, t)| t.elapsed() > Duration::from_secs(4))
            .unwrap_or(false)
        {
            self.preview_ring = None;
        } else if self.preview_ring.is_some() {
            ctx.request_repaint_after(Duration::from_millis(300));
        }
        self.frame_extras(ctx);
        self.ui(ctx);
        self.guide_overlay(ctx);
        self.video_ask_card(ctx);
        if let Some((at, 1)) = self.x.video_retry {
            if !self.in_call || self.video.is_some() {
                self.x.video_retry = None;
            } else if at.elapsed().as_millis() >= 1500 {
                self.x.video_retry = Some((at, 2));
                self.send(Command::AddVideo { video: 40002 });
            } else {
                ctx.request_repaint_after(std::time::Duration::from_millis(200));
            }
        }
        self.chat_frame(ctx);
        self.receipts_and_retries();
        self.location_frame(ctx);
        self.extras_frame(ctx);

        // The worker wakes the window when something arrives; a slow tick is kept for timers only.
        if self.worker.is_some() {
            ctx.request_repaint_after(Duration::from_millis(if self.ctx.is_some() {
                1000
            } else {
                150
            }));
        }
    }
}

/// Upload the latest RGB frame from a slot into an egui texture (reusing the handle across frames).
/// The refusal text plus the minimum version, for the status line.
fn tr_upgrade(u: &Upgrade) -> String {
    let msg = crate::i18n::tr_dyn(&u.message);
    if u.minimum.is_empty() {
        msg
    } else {
        format!("{msg}（{}{}）", tr("最低版本："), u.minimum)
    }
}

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
    // one LineFacet per user: a second start brings the running one to the front instead
    let Some(guard) = crate::instance::claim() else {
        return;
    };
    crate::i18n::init();
    // The version is the workspace version, which the release workflow sets from its input before building.
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(format!("LineFacet {}", env!("CARGO_PKG_VERSION")))
        .with_app_id("linefacet")
        .with_inner_size([1120.0, 740.0])
        .with_min_inner_size([860.0, 600.0])
        // like the server's window: no system frame, the gradient header is the title bar
        .with_decorations(false);
    if let Some(icon) = crate::theme::window_icon() {
        viewport = viewport.with_icon(std::sync::Arc::new(icon));
    }
    let options = eframe::NativeOptions {
        viewport,
        // Windows on ARM: wgpu/D3D12 (see app/Cargo.toml); elsewhere the default OpenGL renderer.
        #[cfg(all(windows, target_arch = "aarch64"))]
        renderer: eframe::Renderer::Wgpu,
        ..Default::default()
    };
    let _ = eframe::run_native(
        "LineFacet",
        options,
        Box::new(|cc| {
            let fonts_ok = crate::theme::install_fonts(&cc.egui_ctx);
            crate::theme::install_style(&cc.egui_ctx);
            let mut app = App::default();
            app.fonts_ok = fonts_ok;
            app.x.raise = Some(guard.raise.clone());
            if !fonts_ok {
                app.note("No CJK font found / 没有找到中文字体");
            }
            Ok(Box::new(app))
        }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roster_replaces_members_for_the_same_conference_only() {
        let mut c = ConfView::from_info(&Info {
            id: "meet-1".into(),
            owner: "1201".into(),
            members: vec!["1201".into(), "1202".into()],
        });
        assert_eq!(c.count(&["joined", ""]), 2);
        assert!(!c.apply_roster(r#"{"conference":"meet-2","members":[]}"#));
        assert!(c.apply_roster(r#"{"v":1,"conference":"meet-1","room":"9001","owner":"1202","x":1,
            "members":[{"number":"1201","state":"left"},{"number":"1202","state":"joined","muted":true,"video":true},{"state":"joined"}]}"#));
        assert_eq!(
            (c.owner.as_str(), c.room.as_str(), c.members.len()),
            ("1202", "9001", 2)
        );
        assert!(c.members[1].muted && c.members[1].video);
        assert_eq!(c.count(&["joined"]), 1);
        assert!(!c.apply_roster("not json"));
    }

    #[test]
    fn numbers_typed_in_any_separator() {
        assert_eq!(
            split_numbers(" 1203, 1204，1205、1206*1207 "),
            ["1203", "1204", "1205", "1206", "1207"]
        );
    }
}

#[cfg(test)]
mod path_tests {
    #[test]
    fn server_file_names_cannot_leave_the_downloads_folder() {
        assert_eq!(super::safe_name("../../etc/passwd"), "passwd");
        assert_eq!(super::safe_name("..\\..\\x.exe"), "x.exe");
        assert_eq!(super::safe_name("a:b?.jpg"), "a_b_.jpg");
        assert_eq!(super::safe_name(".."), "file");
        assert_eq!(super::safe_name("照片 1.jpg"), "照片 1.jpg");
    }
}
