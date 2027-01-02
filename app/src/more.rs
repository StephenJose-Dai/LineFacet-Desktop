//! Everything the desktop needed to match the phone: terms and location gate, sign-in only after the
//! server said yes, the bubble guide, the borderless window, sounds (ringtones, waiting tone, key notes,
//! spoken "not connected" prompts), blocking rules, voicemail, recordings, settings sync, online update,
//! the device/location report. Child module of gui (reads App's fields directly).

use super::*;
use crate::device::{Loc, Locator};
use crate::prefs::Prefs;
use crate::theme::{self as th};
use crate::tones::{self, Kind, Player};
use egui::{Align, Color32, Layout, Rect, Vec2};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

/// Raise when assets/terms.txt changes in an important way: everybody is asked again (same rule as Android).
pub const TERMS_VERSION: u32 = 12;
const TERMS: &str = include_str!("../assets/terms.txt");

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Sub {
    None,
    Blocking,
    Voicemail,
    Recordings,
    Terms,
    /// 关于 LineFacet: update, author, this computer, log (from 设置, like the phone)
    About,
}

#[derive(Clone, Debug)]
pub struct Blocked {
    pub at: u64,
    pub call: bool,
    pub peer: String,
    pub why: String,
    pub text: String,
}

pub struct Extra {
    pub prefs: Prefs,
    pub terms_ok: bool,
    /// 授权检查: the last check (filled by a thread), when it started, and whether all was allowed in this run
    pub perms: Arc<Mutex<Option<super::perms::State>>>,
    pub perms_at: Option<Instant>,
    pub perms_ok: bool,
    pub perms_shown: Option<Instant>,
    pub reg_error: String,
    pub device_limit: Option<String>,
    /// Another device of this extension is in a call (its name, "" = unknown): no dialling but emergency.
    pub other_call: Option<String>,
    /// when the server was last asked again about that (every 30 s while it lasts, and after our own call)
    pub other_checked: Option<std::time::Instant>,
    /// The user chose to quit (not just to close the window, which may keep LineFacet online).
    pub quitting: bool,
    /// The peer asked for video at this moment (the engine declines by itself after 25 s).
    pub video_ask: Option<Instant>,
    /// Our video request is with the other side (180): the button withdraws it.
    pub video_waiting: bool,
    /// we send our camera's picture / the other side sends its picture (each side decides for itself)
    pub video_send: bool,
    pub video_recv: bool,
    /// we asked to open video and have no answer yet (a 180 turns it into video_waiting)
    pub video_asking: bool,
    /// registered with the server right now (group entry, emoji and attachments need it)
    pub registered: bool,
    /// asked again after 491 (both sides asked at once): (when, tries)
    pub video_retry: Option<(Instant, u8)>,
    /// Signed out by the server during a call: the text, acted on when the call ends.
    pub signout_after_call: Option<String>,
    /// The ringing call was answered / declined on another device (for the call log).
    pub elsewhere: bool,
    pub ringback: Option<Player>,
    key_player: Option<Player>,
    sms_player: Option<(Player, Instant)>,
    pub failed_prompt: Option<Player>,
    pub failed_until: Option<Instant>,
    pub failed_text: String,
    pub on_hold: bool,
    pub keypad: bool,
    pub dtmf_typed: String,
    pub dtmf_pt: Option<u8>,
    pub recording: bool,
    pub rec_dir: Option<std::path::PathBuf>,
    pub msg_seq: u64,
    pub blocked: Vec<Blocked>,
    pub guide: Option<usize>,
    targets: std::collections::HashMap<&'static str, Rect>,
    attention: bool,
    pub raise: Option<Arc<AtomicBool>>,
    pub sub: Sub,
    pub block_number: String,
    pub block_word: String,
    pub calls_search: String,
    pub sms_search: String,
    pub show_pass: bool,
    // reports
    pub(super) locator: Option<Locator>,
    pub loc: Loc,
    pub sent_location: String,
    device_report: Arc<Mutex<String>>,
    // voicemail
    pub vm: Option<crate::voicemail::Vm>,
    pub vm_token: String,
    pub vm_edit: bool,
    pub vm_clip: Option<(String, crate::tones::Clip)>,
    vm_seen_gen: u64,
    // recordings page
    pub rec_clip: Option<(std::path::PathBuf, crate::tones::Clip)>,
    // settings sync / update
    pub sync_note: String,
    pub update: Arc<Mutex<crate::updater::State>>,
    update_checked: bool,
    auto_login_tried: bool,
    pub started: Instant,
    pub emoji: Option<Rc<crate::emoji::Emoji>>,
}

use std::rc::Rc;

fn blocked_path() -> std::path::PathBuf {
    crate::paths::sub("settings").join("blocked.json")
}

fn load_blocked() -> Vec<Blocked> {
    let v: serde_json::Value = std::fs::read(blocked_path())
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(serde_json::Value::Null);
    v.as_array()
        .map(|a| {
            a.iter()
                .map(|x| Blocked {
                    at: x.get("at").and_then(|v| v.as_u64()).unwrap_or(0),
                    call: x.get("call").and_then(|v| v.as_bool()).unwrap_or(false),
                    peer: x
                        .get("peer")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string(),
                    why: x
                        .get("why")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string(),
                    text: x
                        .get("text")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string(),
                })
                .collect()
        })
        .unwrap_or_default()
}

fn save_blocked(b: &[Blocked]) {
    let arr: Vec<serde_json::Value> = b
        .iter()
        .map(|x| serde_json::json!({"at": x.at, "call": x.call, "peer": x.peer, "why": x.why, "text": x.text}))
        .collect();
    let _ = std::fs::write(blocked_path(), serde_json::Value::Array(arr).to_string());
}

fn terms_file() -> std::path::PathBuf {
    crate::paths::sub("settings").join("terms")
}

fn token_file() -> std::path::PathBuf {
    crate::paths::sub("settings").join("voicemail_token")
}

impl Default for Extra {
    fn default() -> Self {
        let prefs = Prefs::load();
        let terms_ok = std::fs::read_to_string(terms_file())
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .map(|v| v >= TERMS_VERSION)
            .unwrap_or(false);
        let vm_token = crate::vault::open(
            "voicemail-token",
            &std::fs::read_to_string(token_file()).unwrap_or_default(),
        );
        Extra {
            prefs,
            terms_ok,
            perms: Arc::new(Mutex::new(None)),
            perms_at: None,
            perms_ok: false,
            perms_shown: None,
            reg_error: String::new(),
            device_limit: None,
            other_call: None,
            other_checked: None,
            quitting: false,
            video_ask: None,
            video_waiting: false,
            video_send: false,
            video_recv: false,
            video_asking: false,
            registered: false,
            video_retry: None,
            signout_after_call: None,
            elsewhere: false,
            ringback: None,
            key_player: None,
            sms_player: None,
            failed_prompt: None,
            failed_until: None,
            failed_text: String::new(),
            on_hold: false,
            keypad: false,
            dtmf_typed: String::new(),
            dtmf_pt: None,
            recording: false,
            rec_dir: None,
            msg_seq: 0,
            blocked: load_blocked(),
            guide: None,
            targets: Default::default(),
            attention: false,
            raise: None,
            sub: Sub::None,
            block_number: String::new(),
            block_word: String::new(),
            calls_search: String::new(),
            sms_search: String::new(),
            show_pass: false,
            locator: None,
            loc: Loc::Searching,
            sent_location: String::new(),
            device_report: Default::default(),
            vm: None,
            vm_token,
            vm_edit: false,
            vm_clip: None,
            vm_seen_gen: 0,
            rec_clip: None,
            sync_note: String::new(),
            update: Default::default(),
            update_checked: false,
            auto_login_tried: false,
            started: Instant::now(),
            emoji: None,
        }
    }
}

impl Extra {
    pub fn notify_call(&mut self, _from: &str, _video: bool) {
        self.attention = true;
    }

    /// Where a guide bubble may point (pages call this with the rect of the thing).
    pub fn mark(&mut self, id: &'static str, r: Rect) {
        self.targets.insert(id, r);
    }

    /// The reports the server gets with REGISTER (only after the terms are accepted).
    pub fn register_headers(&self) -> Vec<(String, String)> {
        if !self.terms_ok {
            return vec![];
        }
        let mut h = vec![("X-LineFacet-Location".to_string(), self.loc.report())];
        let d = self.device_report.lock().unwrap().clone();
        if !d.is_empty() {
            h.push(("X-LineFacet-Device".to_string(), d));
        }
        h
    }

    pub fn invite_headers(&self) -> Vec<(String, String)> {
        if !self.terms_ok {
            return vec![];
        }
        let mut h = Vec::new();
        let uri = self.loc.uri();
        if !uri.is_empty() {
            h.push(("Geolocation".to_string(), format!("<{uri}>")));
        }
        h.push(("X-LineFacet-Location".to_string(), self.loc.report()));
        h
    }

    /// Start the location and device report once the terms are accepted.
    pub fn start_reports(&mut self) {
        if self.locator.is_none() && self.terms_ok {
            self.locator = Some(Locator::start());
            let slot = self.device_report.clone();
            let inst = self.prefs.instance.clone();
            std::thread::spawn(move || {
                *slot.lock().unwrap() = crate::device::report(&inst);
            });
        }
    }
}

const GUIDE: &[(&str, &str, &str)] = &[
    ("status", "登录成功，欢迎使用", "右上角显示“已注册”就可以打电话、收发短信了。断网或切换网络后会自动重新连接，不用再登录。"),
    ("keypad", "输入数字就能找到人", "按姓名首字母对应的数字键，例如张三是 Z、S，按 97 就会出现，点一下名字直接呼出。也可以直接用电脑键盘输入号码，回车拨打。"),
    ("keypad", "拨打国外号码", "右键点 0 输入 +，再输入国家码和号码，例如日本是 +81。也可以点“国际”选择国家和地区。需要线路已开通国际长途。"),
    ("nav_contacts", "给联系人换上铃声", "每个联系人都可以设置专属来电铃声和等待音，听声音就知道是谁打来的。"),
    ("nav_sms", "短信和通话录音", "同一个号码的短信归在一起，可以一次发给多个人。通话时点“录音”，或在设置里打开自动录音。录音前请告知对方。"),
    ("nav_settings", "自己决定拦截谁", "在“设置 > 骚扰拦截”添加号码、号段或短信关键词。点开通话或短信记录，也能直接加入黑名单。"),
    ("window", "最后一步，不漏接电话", "点右上角的 — 把窗口收起，LineFacet 仍在接听来电；点 × 可以选“关闭窗口”（在托盘继续接听，点托盘图标重新打开）或“退出软件”（退出后收不到来电）。设置会和你手机上的 LineFacet 同步。"),
];

impl App {
    // ------------------------------------------------------------ hooks used by gui.rs

    pub(super) fn worker_setup(&self) -> udp::Setup {
        udp::Setup {
            instance: self.x.prefs.instance.clone(),
            register_headers: self.x.register_headers(),
            invite_headers: self.x.invite_headers(),
            rules: self.rules_with_contacts(),
            wake: None,
        }
    }

    fn rules_with_contacts(&self) -> linefacet_engine::block::Rules {
        let mut r = self.x.prefs.rules.clone();
        r.contacts = self
            .contacts
            .iter()
            .flat_map(|c| c.numbers.iter().map(|n| linefacet_engine::block::key(n)))
            .collect();
        r
    }

    /// Push the blocking rules to the worker (after a change, or when the contacts changed).
    pub(super) fn push_rules(&self) {
        self.send(Command::Rules(self.rules_with_contacts()));
    }

    /// The server accepted the registration: the pages open, the guide may show, sync starts.
    pub(super) fn on_signed_in(&mut self) {
        let v = env!("CARGO_PKG_VERSION");
        if self.x.prefs.guide_version != v {
            self.x.guide = Some(0); // first start and the first start after every update
            self.page = Page::Dial;
        }
        self.start_voicemail();
        if !self.x.update_checked && !self.in_call {
            self.x.update_checked = true;
            crate::updater::check(self.x.update.clone());
        }
    }

    pub(super) fn register_failed(&mut self, code: u16) {
        let text = match code {
            401 | 407 => tr("认证失败，请核对分机号、密码和认证域"),
            403 => tr("服务器拒绝登录，请核对分机号、密码和认证域"),
            404 => tr("服务器上没有这个分机"),
            408 => tr("连不上服务器，请检查地址、端口和网络"),
            503 => tr("服务器暂时不可用"),
            _ => format!("{}{code}", tr("注册失败 ")),
        };
        self.note(text.clone());
        if self.screen == Screen::Ready {
            self.status = format!("{} · {}", tr("重连中"), text);
            return;
        }
        self.x.reg_error = text;
        if matches!(code, 401 | 403 | 404 | 407) {
            // wrong credentials: stop here and let the user correct them
            self.send(Command::Quit);
            self.worker = None;
            self.screen = Screen::Login;
        }
    }

    pub(super) fn ring_for(&self, from: &str) -> String {
        self.contacts
            .iter()
            .find(|c| {
                c.numbers
                    .iter()
                    .any(|n| linefacet_engine::block::key(n) == linefacet_engine::block::key(from))
            })
            .map(|c| c.ring.clone())
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| self.x.prefs.ring.clone())
    }

    fn wait_for(&self, to: &str) -> String {
        self.contacts
            .iter()
            .find(|c| {
                c.numbers
                    .iter()
                    .any(|n| linefacet_engine::block::key(n) == linefacet_engine::block::key(to))
            })
            .map(|c| c.wait.clone())
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| self.x.prefs.wait_tone.clone())
    }

    pub(super) fn start_ringback(&mut self) {
        if self.dialing && self.x.ringback.is_none() {
            let id = self.wait_for(&self.call_peer.clone());
            self.x.ringback = Player::tone(self.audio_out.as_deref(), Kind::Wait, &id, true);
        }
    }

    pub(super) fn sms_arrived(&mut self, _from: &str, _text: &str) {
        if !self.in_call {
            self.x.sms_player = Player::tone(
                self.audio_out.as_deref(),
                Kind::Sms,
                &self.x.prefs.sms_tone.clone(),
                false,
            )
            .map(|p| (p, Instant::now()));
        }
        self.x.attention = true;
    }

    pub(super) fn key_tone(&mut self, c: char) {
        if self.x.prefs.key_tones {
            self.x.key_player = Player::key(self.audio_out.as_deref(), c);
        }
    }

    /// While another device of this extension is in a call only emergency numbers are dialled here (the
    /// server lets those through; they are never blocked in the client).
    pub(super) fn may_dial(&mut self, target: &str) -> bool {
        match self.x.other_call.clone() {
            Some(d) if !is_emergency(target) => {
                let d = if d.is_empty() { tr("其他设备") } else { d };
                self.note(format!(
                    "{}{d}{}",
                    tr("此分机正在 "),
                    tr(" 上通话，本机暂时不能拨打")
                ));
                false
            }
            _ => true,
        }
    }

    /// Accept / decline card for the peer's video request, over the call screen.
    pub(super) fn video_ask_card(&mut self, ctx: &egui::Context) {
        let Some(at) = self.x.video_ask else {
            return;
        };
        if at.elapsed().as_secs() >= 45 || !self.in_call {
            self.x.video_ask = None;
            return;
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(500));
        let left = 45 - at.elapsed().as_secs();
        egui::Area::new(egui::Id::new("video-ask"))
            .order(egui::Order::Foreground)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                egui::Frame::none()
                    .fill(Color32::WHITE)
                    .rounding(18.0)
                    .shadow(egui::epaint::Shadow {
                        offset: egui::vec2(0.0, 6.0),
                        blur: 24.0,
                        spread: 0.0,
                        color: Color32::from_black_alpha(60),
                    })
                    .inner_margin(egui::Margin::same(22.0))
                    .show(ui, |ui| {
                        ui.set_width(300.0);
                        ui.vertical_centered(|ui| {
                            ui.label(th::text(tr("对方请求打开视频"), 18.0, th::INK).strong());
                            ui.add_space(6.0);
                            ui.label(th::text(
                                format!(
                                    "{}（{left}s）",
                                    tr("接受后会打开摄像头，通话继续；不选择视为拒绝")
                                ),
                                14.0,
                                th::SECOND,
                            ));
                            ui.add_space(14.0);
                            ui.horizontal(|ui| {
                                ui.add_space(20.0);
                                if ui
                                    .add_sized(
                                        [110.0, 38.0],
                                        egui::Button::new(th::text(tr("拒绝"), 15.0, th::INK))
                                            .rounding(19.0),
                                    )
                                    .clicked()
                                {
                                    self.x.video_ask = None;
                                    self.send(Command::AnswerVideo(false));
                                }
                                ui.add_space(10.0);
                                if ui
                                    .add_sized(
                                        [110.0, 38.0],
                                        egui::Button::new(th::text(
                                            tr("接受"),
                                            15.0,
                                            Color32::WHITE,
                                        ))
                                        .fill(th::ACCENT)
                                        .rounding(19.0),
                                    )
                                    .clicked()
                                {
                                    self.x.video_ask = None;
                                    self.send(Command::AnswerVideo(true));
                                }
                            });
                        });
                    });
            });
    }

    pub(super) fn other_call_banner(&mut self, ui: &mut egui::Ui) {
        let Some(d) = self.x.other_call.clone() else {
            return;
        };
        let d = if d.is_empty() { tr("其他设备") } else { d };
        egui::Frame::none()
            .fill(Color32::from_rgb(0xff, 0xf1, 0xe6))
            .rounding(10.0)
            .inner_margin(egui::Margin::symmetric(14.0, 9.0))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(th::text(
                    format!(
                        "{}{d}{}",
                        tr("此分机正在 "),
                        tr(" 上通话，本机只能拨打紧急号码，短信照常使用")
                    ),
                    13.0,
                    Color32::from_rgb(0xc0, 0x4a, 0x00),
                ));
            });
        ui.add_space(8.0);
    }

    /// Ask the system for the position again now.
    pub(super) fn relocate(&mut self) {
        if let Some(l) = &self.x.locator {
            l.refresh();
        }
    }

    pub(super) fn more_event(&mut self, e: Event) {
        match e {
            Event::MessageResult {
                id,
                code,
                state,
                receipt,
            } => {
                // a read report (op read): what the server did not take is reported again
                if let Some(ids) = self.c.read_batches.remove(&id) {
                    if code != 200 {
                        for m in self
                            .messages
                            .iter_mut()
                            .filter(|m| !m.me && ids.contains(&m.mid))
                        {
                            m.receipt = false;
                        }
                        self.c.receipts_at = records::unix_now() + 60; // not at once: try again in a minute
                    }
                    return;
                }
                if let Some(m) = self
                    .messages
                    .iter_mut()
                    .rev()
                    .find(|m| m.tag == id && !id.is_empty())
                {
                    // docs/server/未读已读与离线消息.md §3–4: 2xx = the server has it (it keeps offline messages);
                    // no answer / 408 / 5xx = kept here and sent again with the same Call-ID
                    m.tag.clear();
                    if (200..300).contains(&code) {
                        m.state = 0;
                        m.note.clear();
                        if !state.is_empty() && !m.seen {
                            m.seen = state == "read";
                            m.sstate = state;
                            m.srv_receipt = receipt;
                        }
                    } else if matches!(code, 408 | 500 | 502 | 503 | 504) && !m.cid.is_empty() {
                        m.state = 3;
                    } else {
                        m.state = 2;
                        m.note = match code {
                            410 => tr("发送失败：已取消或对方分机已删除"),
                            415 => tr("发送失败：对方的客户端不能接收"),
                            480 => tr("发送失败：对方分机不存在或已停用"),
                            _ => String::new(),
                        };
                        self.note(format!("{}{code}", tr("短信未送达 ")));
                    }
                    self.messages_dirty = true;
                } else if !(200..300).contains(&code) && code != 408 {
                    self.note(format!("{}{code}", tr("短信未送达 ")));
                }
            }
            Event::MessageStatus(ok) => self.c.status_ok = ok,
            Event::Status {
                state,
                from,
                to,
                ids,
            } => {
                // read: ours was read (from = us), or we read it on another device (to = us: read here too, not
                // reported again); expired / unsupported / cancelled: ours was not sent
                let me = self.user.trim().to_string();
                let mut hit = false;
                for m in self.messages.iter_mut().filter(|m| ids.contains(&m.mid)) {
                    match state.as_str() {
                        "read" if m.me && from == me && !m.seen => {
                            m.seen = true;
                            m.sstate = state.clone();
                            hit = true;
                        }
                        "read" if !m.me && to == me && !m.read => {
                            m.read = true;
                            m.receipt = true;
                            hit = true;
                        }
                        "expired" | "unsupported" | "cancelled" if m.me && !m.seen => {
                            m.state = 2;
                            m.sstate = state.clone();
                            m.note = match state.as_str() {
                                "expired" => tr("发送失败：对方分机已删除"),
                                "unsupported" => tr("发送失败：对方的客户端不能接收"),
                                _ => tr("已在另一台设备上取消发送"),
                            };
                            hit = true;
                        }
                        _ => {}
                    }
                }
                if hit {
                    self.messages_dirty = true;
                }
            }
            Event::GroupAnswer { id, code, body } => self.on_group_answer(&id, code, &body),
            Event::GroupsCaps(c) => self.on_groups_caps(c),
            Event::Held(h) => {
                self.x.on_hold = h;
                if let Some(a) = &self.audio {
                    a.set_muted(self.muted || h);
                }
            }
            Event::ReinviteRefused(c) => {
                let was_asking = std::mem::take(&mut self.x.video_asking);
                if was_asking && !self.x.video_waiting && c == 488 && self.video.is_none() {
                    self.note(tr(
                        "对方当前不能视频（对方的网络设置或软件不支持），继续语音通话",
                    ));
                    self.call_video = false;
                    return;
                }
                let asked =
                    std::mem::take(&mut self.x.video_waiting) || self.x.video_retry.is_some();
                if c == 491
                    && self.video.is_none()
                    && self.x.video_retry.map(|r| r.1).unwrap_or(0) < 1
                {
                    // both sides asked at once: once more after 1.5 s (server doc 分机视频通话)
                    self.x.video_retry = Some((Instant::now(), 1));
                } else if c == 487 {
                    self.note(tr("已取消视频请求"));
                } else if asked || matches!(c, 488 | 603) {
                    self.note(tr("对方未同意打开视频，继续语音通话"));
                } else {
                    self.note(format!("{}（SIP {c}）", tr("对方没有接受这次更改")));
                }
                if self.video.is_none() {
                    self.call_video = false;
                }
            }
            Event::VideoRequest => {
                self.x.video_ask = Some(Instant::now());
                self.x.attention = true;
                self.note(tr("对方请求打开视频"));
            }
            Event::VideoAskEnded => {
                if self.x.video_ask.take().is_some() {
                    self.note(tr("视频请求已结束，继续语音通话"));
                }
            }
            Event::VideoWaiting => {
                self.x.video_waiting = true;
                self.note(tr("等待对方同意打开视频…"));
            }
            Event::KeyframeRequest => {
                if let Some(v) = &self.video {
                    v.request_keyframe();
                }
            }
            Event::OtherDeviceCall { active, device } => {
                self.x.other_call = active.then_some(device);
            }
            Event::Elsewhere { .. } => {
                self.x.elsewhere = true;
            }
            Event::DeviceLimit(t) => {
                self.x.registered = false;
                let t = crate::i18n::tr_dyn(&t);
                self.note(t.clone());
                if self.in_call || self.dialing {
                    // the current call goes on; sign out when it ends
                    self.x.signout_after_call = Some(t);
                    return;
                }
                self.x.other_call = None;
                self.x.device_limit = Some(t.clone());
                self.x.reg_error = t;
                self.send(Command::Quit);
                self.worker = None;
                self.screen = Screen::Login;
            }
            Event::BlockedCall { from, why } => {
                self.note(format!(
                    "{}{from}（{}）",
                    tr("已拦截来电 "),
                    crate::i18n::tr_dyn(&why)
                ));
                self.x.blocked.push(Blocked {
                    at: records::unix_now(),
                    call: true,
                    peer: from,
                    why,
                    text: String::new(),
                });
                self.trim_blocked();
            }
            Event::BlockedSms { from, text, why } => {
                self.note(format!(
                    "{}{from}（{}）",
                    tr("已拦截短信 "),
                    crate::i18n::tr_dyn(&why)
                ));
                self.x.blocked.push(Blocked {
                    at: records::unix_now(),
                    call: false,
                    peer: from,
                    why,
                    text,
                });
                self.trim_blocked();
            }
            Event::Failed { code, rang } => {
                let what = linefacet_engine::call::outcome(code, rang);
                if self.dialing || self.in_call {
                    self.x.failed_prompt = Player::say(self.audio_out.as_deref(), what);
                    self.x.failed_until = Some(Instant::now() + Duration::from_secs(6));
                }
            }
            Event::SyncHeads { settings_rev, sync } => {
                self.sync.on_register(settings_rev, sync.as_deref())
            }
            Event::SyncNotice { settings, body } => {
                if settings {
                    self.sync.settings_notice(&body)
                } else {
                    self.sync.sync_notice(&body)
                }
            }
            Event::Unregistered => self.x.registered = false,
            _ => {}
        }
    }

    fn trim_blocked(&mut self) {
        if self.x.blocked.len() > 500 {
            let n = self.x.blocked.len() - 500;
            self.x.blocked.drain(..n);
        }
        save_blocked(&self.x.blocked);
    }

    /// A setting the user changed: keep it, tell the other devices, follow it here.
    pub(super) fn prefs_changed(&mut self) {
        self.x.prefs.touch();
        self.push_settings();
        self.push_rules();
    }

    pub(super) fn apply_prefs_here(&mut self) {
        self.record = self.x.prefs.auto_record;
        self.secure = self.x.prefs.secure;
        if self.lang_pref != self.x.prefs.lang {
            self.lang_pref = self.x.prefs.lang.clone();
            crate::i18n::save_pref(&self.lang_pref);
            crate::i18n::apply_pref(&self.lang_pref);
        }
        self.save_account();
        self.push_rules();
    }

    // ------------------------------------------------------------ every frame

    pub(super) fn frame_extras(&mut self, ctx: &egui::Context) {
        if let Some(r) = &self.x.raise {
            if r.swap(false, Ordering::SeqCst) {
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            }
        }
        if std::mem::take(&mut self.x.attention) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
                egui::UserAttentionType::Critical,
            ));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
        if self.x.emoji.is_none() {
            self.x.emoji = crate::emoji::Emoji::load(ctx).map(Rc::new);
        }
        // sounds that end by themselves
        if self
            .x
            .sms_player
            .as_ref()
            .map(|(_, t)| t.elapsed() > Duration::from_secs(5))
            .unwrap_or(false)
        {
            self.x.sms_player = None;
        }
        if let Some(t) = self.x.failed_until {
            if Instant::now() >= t {
                self.x.failed_until = None;
                self.x.failed_prompt = None;
                self.x.failed_text.clear();
            } else {
                ctx.request_repaint_after(Duration::from_millis(300));
            }
        }
        // location: refresh the report the server gets; like the phone, no use without location
        if let Some(l) = &self.x.locator {
            let now = l.current();
            if now != self.x.loc {
                self.x.loc = now;
            }
        }
        if self.x.terms_ok {
            let report = self.x.loc.report();
            if report != self.x.sent_location && self.worker.is_some() {
                self.x.sent_location = report;
                self.send(Command::RegisterHeaders(self.x.register_headers()));
                self.send(Command::InviteHeaders(self.x.invite_headers()));
                if self.screen == Screen::Ready {
                    self.send(Command::Register); // the server learns the new position at once
                }
            }
            if !self.x.loc.usable()
                && self.screen != Screen::Login
                && !self.in_call
                && !self.dialing
                && self.incoming.is_none()
            {
                self.note(tr("定位已关闭，已下线"));
                self.sign_out();
            }
        }
        // sign in by itself with a remembered password (like the phone after a restart)
        // (do not wait for the location for more than a few seconds: it may take long or never come)
        if !self.x.auto_login_tried
            && self.x.terms_ok
            && self.x.perms_ok
            && (self.x.loc != Loc::Searching || self.x.started.elapsed().as_secs() >= 6)
        {
            self.x.auto_login_tried = true;
            if self.remember
                && !self.pass.is_empty()
                && !self.user.trim().is_empty()
                && self.x.loc.usable()
                && self.screen == Screen::Login
            {
                self.connect();
            }
        }
        // settings, contacts, calls and messages from this extension's other devices
        self.sync_frame();
        // voicemail: new ones show a notice
        if let Some(vm) = self.x.vm.as_ref().map(|v| v.handle()) {
            let (fresh, gen) = {
                let mut s = vm.shared.lock().unwrap();
                (std::mem::take(&mut s.fresh), s.generation)
            };
            if fresh > 0 {
                self.note(format!("{}{fresh}", tr("新语音留言 ")));
                self.x.attention = true;
            }
            if gen != self.x.vm_seen_gen {
                self.x.vm_seen_gen = gen;
                ctx.request_repaint();
            }
            let audio = vm.shared.lock().unwrap().audio.take();
            if let Some((id, pcm)) = audio {
                self.x.vm_clip = crate::tones::Clip::start(self.audio_out.as_deref(), pcm)
                    .map(|c| (id.clone(), c));
                vm.mark(&id, true); // played: heard (the server does not mark it by itself)
            }
            if self
                .x
                .vm_clip
                .as_ref()
                .map(|(_, c)| c.finished())
                .unwrap_or(false)
            {
                self.x.vm_clip = None;
            }
            if self.x.vm_clip.is_some() {
                ctx.request_repaint_after(Duration::from_millis(250));
            }
        }
        self.resize_edges(ctx);
    }

    // ------------------------------------------------------------ borderless window

    /// Drag the header to move, double-click it to maximise; the window edges resize.
    pub(super) fn window_buttons(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
        let size = Vec2::new(40.0, 30.0);
        let draw = |ui: &mut egui::Ui, kind: u8, hover_red: bool| -> egui::Response {
            let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
            let p = ui.painter();
            if resp.hovered() {
                p.rect_filled(
                    rect,
                    8.0,
                    if hover_red {
                        th::CALL_RED
                    } else {
                        Color32::from_white_alpha(40)
                    },
                );
            }
            let c = rect.center();
            let s = egui::Stroke::new(1.6_f32, Color32::WHITE);
            match kind {
                0 => {
                    p.line_segment([c + Vec2::new(-6.0, 0.0), c + Vec2::new(6.0, 0.0)], s);
                }
                1 => {
                    if maximized {
                        p.rect_stroke(
                            Rect::from_center_size(c + Vec2::new(-1.5, 1.5), Vec2::splat(9.0)),
                            1.5,
                            s,
                        );
                        p.line_segment([c + Vec2::new(-1.5, -4.5), c + Vec2::new(6.0, -4.5)], s);
                        p.line_segment([c + Vec2::new(6.0, -4.5), c + Vec2::new(6.0, 3.0)], s);
                    } else {
                        p.rect_stroke(Rect::from_center_size(c, Vec2::splat(11.0)), 1.5, s);
                    }
                }
                _ => {
                    p.line_segment([c + Vec2::new(-5.5, -5.5), c + Vec2::new(5.5, 5.5)], s);
                    p.line_segment([c + Vec2::new(5.5, -5.5), c + Vec2::new(-5.5, 5.5)], s);
                }
            }
            resp
        };
        if draw(ui, 2, true)
            .on_hover_text(tr("退出 LineFacet（退出后收不到来电）"))
            .clicked()
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if draw(ui, 1, false)
            .on_hover_text(tr(if maximized { "还原" } else { "最大化" }))
            .clicked()
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
        }
        let r = draw(ui, 0, false).on_hover_text(tr("收起窗口（仍可接听来电）"));
        if r.clicked() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
        }
        self.x.mark("window", r.rect.union(ui.min_rect()));
    }

    pub(super) fn header_drag(&mut self, ui: &mut egui::Ui, rect: Rect) {
        let resp = ui.interact(
            rect,
            ui.id().with("window-drag"),
            egui::Sense::click_and_drag(),
        );
        if resp.drag_started() {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }
        if resp.double_clicked() {
            let m = ui.ctx().input(|i| i.viewport().maximized.unwrap_or(false));
            ui.ctx()
                .send_viewport_cmd(egui::ViewportCommand::Maximized(!m));
        }
    }

    fn resize_edges(&mut self, ctx: &egui::Context) {
        use egui::viewport::ResizeDirection as D;
        if ctx.input(|i| i.viewport().maximized.unwrap_or(false)) {
            return;
        }
        let screen = ctx.screen_rect();
        let Some(p) = ctx.input(|i| i.pointer.hover_pos()) else {
            return;
        };
        let e = 6.0;
        let (l, r, t, b) = (
            p.x - screen.min.x < e,
            screen.max.x - p.x < e,
            p.y - screen.min.y < e,
            screen.max.y - p.y < e,
        );
        let dir = match (l, r, t, b) {
            (true, _, true, _) => Some((D::NorthWest, egui::CursorIcon::ResizeNorthWest)),
            (_, true, true, _) => Some((D::NorthEast, egui::CursorIcon::ResizeNorthEast)),
            (true, _, _, true) => Some((D::SouthWest, egui::CursorIcon::ResizeSouthWest)),
            (_, true, _, true) => Some((D::SouthEast, egui::CursorIcon::ResizeSouthEast)),
            (true, ..) => Some((D::West, egui::CursorIcon::ResizeWest)),
            (_, true, ..) => Some((D::East, egui::CursorIcon::ResizeEast)),
            (_, _, true, _) => Some((D::North, egui::CursorIcon::ResizeNorth)),
            (_, _, _, true) => Some((D::South, egui::CursorIcon::ResizeSouth)),
            _ => None,
        };
        if let Some((d, icon)) = dir {
            ctx.set_cursor_icon(icon);
            if ctx.input(|i| i.pointer.primary_pressed()) {
                ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(d));
            }
        }
    }

    // ------------------------------------------------------------ guide (speech bubbles over the real UI)

    pub(super) fn guide_overlay(&mut self, ctx: &egui::Context) {
        let Some(step) = self.x.guide else {
            return;
        };
        if self.screen != Screen::Ready || self.in_call || self.incoming.is_some() || self.dialing {
            return;
        }
        let Some((target, title, text)) = GUIDE.get(step).copied() else {
            self.finish_guide();
            return;
        };
        if target == "keypad" || target == "status" {
            self.page = Page::Dial;
        }
        let screen = ctx.screen_rect();
        let hole = self
            .x
            .targets
            .get(target)
            .copied()
            .unwrap_or(Rect::from_center_size(screen.center(), Vec2::ZERO))
            .expand(6.0);
        // a sheet over the window: dims it and keeps clicks away from the pages while the guide is open
        egui::Area::new(egui::Id::new("guide-sheet"))
            .order(egui::Order::Middle)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                ui.allocate_rect(screen, egui::Sense::click_and_drag());
            });
        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Middle,
            egui::Id::new("guide-sheet"),
        ));
        let hole = Rect::from_min_max(hole.min.round(), hole.max.round());
        let dim = Color32::from_rgba_unmultiplied(20, 18, 60, 150);
        for r in [
            Rect::from_min_max(screen.min, egui::pos2(screen.max.x, hole.min.y)),
            Rect::from_min_max(egui::pos2(screen.min.x, hole.max.y), screen.max),
            Rect::from_min_max(
                egui::pos2(screen.min.x, hole.min.y),
                egui::pos2(hole.min.x, hole.max.y),
            ),
            Rect::from_min_max(
                egui::pos2(hole.max.x, hole.min.y),
                egui::pos2(screen.max.x, hole.max.y),
            ),
        ] {
            painter.rect_filled(r, 0.0, dim);
        }
        painter.rect_stroke(hole, 14.0, egui::Stroke::new(2.5_f32, Color32::WHITE));
        // the bubble next to the hole, on the side with room
        let w = 340.0;
        // beside the hole where there is room: right, below, above, left
        let h = 190.0;
        let (x, y) = if screen.max.x - hole.max.x > w + 24.0 {
            (
                hole.max.x + 16.0,
                (hole.center().y - h / 2.0).clamp(screen.min.y + 70.0, screen.max.y - h - 10.0),
            )
        } else if screen.max.y - hole.max.y > h + 20.0 {
            (
                (hole.center().x - w / 2.0).clamp(screen.min.x + 12.0, screen.max.x - w - 12.0),
                hole.max.y + 14.0,
            )
        } else if hole.min.y - screen.min.y > h + 20.0 {
            (
                (hole.center().x - w / 2.0).clamp(screen.min.x + 12.0, screen.max.x - w - 12.0),
                hole.min.y - h - 14.0,
            )
        } else {
            (
                (hole.min.x - w - 16.0).max(screen.min.x + 12.0),
                (hole.center().y - h / 2.0).max(screen.min.y + 70.0),
            )
        };
        let mut next = false;
        let mut back = false;
        let mut skip = false;
        egui::Area::new(egui::Id::new("guide-bubble"))
            .order(egui::Order::Foreground)
            .fixed_pos(egui::pos2(x, y))
            .show(ctx, |ui| {
                egui::Frame::none()
                    .fill(Color32::WHITE)
                    .rounding(18.0)
                    .inner_margin(egui::Margin::same(16.0))
                    .shadow(egui::Shadow {
                        offset: Vec2::new(0.0, 6.0),
                        blur: 24.0,
                        spread: 0.0,
                        color: Color32::from_black_alpha(70),
                    })
                    .show(ui, |ui| {
                        ui.set_width(w - 32.0);
                        ui.label(th::text(
                            format!("{} / {}", step + 1, GUIDE.len()),
                            11.5,
                            th::ACCENT,
                        ));
                        ui.label(th::strong(tr(title), 17.0, th::INK));
                        ui.add_space(2.0);
                        ui.label(th::text(tr(text), 13.5, th::SECOND));
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            if step + 1 < GUIDE.len()
                                && th::soft(ui, &tr("跳过"), th::LIGHT, th::SECOND).clicked()
                            {
                                skip = true;
                            }
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let last = step + 1 == GUIDE.len();
                                if th::primary(
                                    ui,
                                    &tr(if last { "开始使用" } else { "下一步" }),
                                    true,
                                    92.0,
                                )
                                .clicked()
                                {
                                    next = true;
                                }
                                if step > 0
                                    && th::soft(ui, &tr("上一步"), th::LIGHT, th::ACCENT).clicked()
                                {
                                    back = true;
                                }
                            });
                        });
                    });
            });
        // keys too: → / Enter next, ← back, Esc skip
        ctx.input(|i| {
            if i.key_pressed(egui::Key::ArrowRight) || i.key_pressed(egui::Key::Enter) {
                next = true;
            }
            if i.key_pressed(egui::Key::ArrowLeft) {
                back = true;
            }
            if i.key_pressed(egui::Key::Escape) {
                skip = true;
            }
        });
        if skip || (next && step + 1 >= GUIDE.len()) {
            self.finish_guide();
        } else if next {
            self.x.guide = Some(step + 1);
        } else if back {
            self.x.guide = Some(step.saturating_sub(1));
        }
    }

    fn finish_guide(&mut self) {
        self.x.guide = None;
        self.x.prefs.guide_version = env!("CARGO_PKG_VERSION").to_string();
        self.x.prefs.save();
    }

    // ------------------------------------------------------------ terms and location gate

    /// Shown before anything connects: the terms, then location. Returns true while it covers the window.
    pub(super) fn gate(&mut self, ctx: &egui::Context) -> bool {
        if self.open_terms_login {
            self.terms_page(ctx, true);
            return true;
        }
        if !self.x.terms_ok {
            self.terms_page(ctx, false);
            return true;
        }
        self.x.start_reports();
        // location switched off later: back to the check (only before signing in, never in the middle of work)
        if self.screen == Screen::Login && !self.x.loc.usable() {
            self.x.perms_ok = false;
        }
        if !self.x.perms_ok {
            return self.perms_page(ctx);
        }
        false
    }

    /// Checks again in a thread (every 2 s while the page shows); `grant` first switches everything on (同意).
    fn recheck_perms(&mut self, ctx: &egui::Context, grant: bool) {
        self.x.perms_at = Some(Instant::now());
        let (slot, usable, c) = (self.x.perms.clone(), self.x.loc.usable(), ctx.clone());
        std::thread::spawn(move || {
            if grant {
                super::perms::grant_all();
            }
            *slot.lock().unwrap() = Some(super::perms::check(usable));
            c.request_repaint();
        });
    }

    /// 授权检查 (like the phone): every permission with its state; the login page opens when all are allowed.
    fn perms_page(&mut self, ctx: &egui::Context) -> bool {
        use super::perms::{Kind, ALL};
        if self
            .x
            .perms_at
            .map(|t| t.elapsed() > Duration::from_secs(2))
            .unwrap_or(true)
        {
            self.recheck_perms(ctx, false);
        }
        ctx.request_repaint_after(Duration::from_millis(500));
        let state = self.x.perms.lock().unwrap().clone();
        let shown = *self.x.perms_shown.get_or_insert_with(Instant::now);
        let Some(state) = state else {
            // the first check takes a moment: no page flashing up when all is allowed anyway
            if shown.elapsed() > Duration::from_millis(900) {
                egui::CentralPanel::default()
                    .frame(egui::Frame::none())
                    .show(ctx, |ui| {
                        ui.centered_and_justified(|ui| {
                            ui.label(th::text(tr("正在检查授权…"), 14.0, th::SECOND));
                        });
                    });
            }
            return true;
        };
        if state.all() {
            self.x.perms_ok = true;
            return false;
        }
        let mut grant = false;
        egui::CentralPanel::default().frame(egui::Frame::none()).show(ctx, |ui| {
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                th::centered(ui, 560.0, |ui| {
                    ui.add_space(40.0);
                    th::card(ui, |ui| {
                        ui.set_width(ui.available_width());
                        th::title(ui, tr("授权检查"));
                        ui.label(th::text(
                            tr("LineFacet 需要下面这些权限才能正常通话和收发消息。全部授权后才能登录。"),
                            13.0,
                            th::SECOND,
                        ));
                        ui.add_space(10.0);
                        for k in ALL {
                            let ok = state.ok(k);
                            egui::Frame::none()
                                .fill(egui::Color32::WHITE)
                                .stroke(egui::Stroke::new(
                                    1.0_f32,
                                    if ok {
                                        egui::Color32::from_rgb(0xdc, 0xef, 0xe3)
                                    } else {
                                        egui::Color32::from_rgb(0xf6, 0xd3, 0xd4)
                                    },
                                ))
                                .rounding(14.0)
                                .inner_margin(egui::Margin::symmetric(14.0, 10.0))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.horizontal(|ui| {
                                        ui.vertical(|ui| {
                                            ui.label(th::strong(tr(k.name()), 15.0, th::INK));
                                            let why = if !ok && state.machine_off.contains(&k) {
                                                tr("这台电脑关闭了这项权限，需要管理员在系统设置里打开")
                                            } else if !ok && k == Kind::Location && !self.x.loc.usable() {
                                                crate::i18n::tr_dyn(&self.x.loc.text())
                                            } else {
                                                tr(k.why())
                                            };
                                            ui.add(egui::Label::new(th::text(why, 12.0, th::SECOND)).wrap());
                                        });
                                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                            if ok {
                                                ui.label(th::strong(tr("已授权"), 13.0, th::GREEN));
                                            } else {
                                                if th::soft(ui, &tr("去设置"), th::LIGHT, th::ACCENT).clicked() {
                                                    super::perms::open_settings(k);
                                                }
                                                ui.label(th::strong(tr("未授权"), 13.0, th::RED));
                                            }
                                        });
                                    });
                                });
                            ui.add_space(6.0);
                        }
                        let miss: Vec<String> = state.missing().iter().map(|k| tr(k.name())).collect();
                        ui.add_space(4.0);
                        ui.label(th::text(
                            format!(
                                "{}{}{}",
                                tr("还没有授权："),
                                miss.join("、"),
                                tr("。必须全部授权后才能进行下一步；在系统设置里打开后，这里会自动检查。")
                            ),
                            12.5,
                            th::RED,
                        ));
                        ui.add_space(10.0);
                        ui.horizontal(|ui| {
                            if th::soft(ui, &tr("退出"), th::LIGHT, th::ACCENT).clicked() {
                                self.x.quitting = true;
                                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                            }
                            if th::primary(ui, &tr("一键授权"), true, 160.0).clicked() {
                                grant = true;
                            }
                        });
                    });
                });
            });
        });
        if grant {
            if let Some(l) = &self.x.locator {
                l.refresh();
            }
            self.recheck_perms(ctx, true);
        }
        true
    }

    fn terms_page(&mut self, ctx: &egui::Context, reading: bool) {
        egui::CentralPanel::default()
            .frame(egui::Frame::none())
            .show(ctx, |ui| {
                let area = ui.max_rect().shrink2(Vec2::new(40.0, 20.0));
                ui.allocate_new_ui(egui::UiBuilder::new().max_rect(area), |ui| {
                    th::card(ui, |ui| {
                        ui.set_width(ui.available_width());
                        th::title(ui, tr("LineFacet 使用条款与隐私说明"));
                        egui::ScrollArea::vertical()
                            .max_height(area.height() - 140.0)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                for line in TERMS.lines() {
                                    let (bold, l) = if let Some(h) = line.strip_prefix("# ") {
                                        (true, h.to_string())
                                    } else {
                                        (line.contains("**"), line.replace("**", ""))
                                    };
                                    if l.is_empty() {
                                        ui.add_space(6.0);
                                        continue;
                                    }
                                    let t = if bold {
                                        th::strong(l, 14.0, th::INK)
                                    } else {
                                        th::text(l, 14.0, th::INK)
                                    };
                                    ui.add(egui::Label::new(t).wrap());
                                }
                            });
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            if reading {
                                if th::primary(ui, &tr("关闭"), true, 120.0).clicked() {
                                    self.x.sub = Sub::None;
                                    self.open_terms_login = false;
                                }
                                return;
                            }
                            if th::soft(ui, &tr("不同意并退出"), th::LIGHT, th::ACCENT).clicked()
                            {
                                self.x.quitting = true;
                                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                            }
                            if th::primary(ui, &tr("同意并继续"), true, 160.0).clicked() {
                                let _ = std::fs::write(terms_file(), TERMS_VERSION.to_string());
                                self.x.terms_ok = true;
                                self.x.start_reports();
                                // 同意 allows everything; the check page then verifies what Windows really allows
                                self.x.perms_ok = false;
                                self.x.perms_shown = None;
                                *self.x.perms.lock().unwrap() = None;
                                self.recheck_perms(ui.ctx(), true);
                            }
                        });
                    });
                });
            });
    }

    // ------------------------------------------------------------ settings

    pub(super) fn tone_combo(
        ui: &mut egui::Ui,
        label: &str,
        kind: Kind,
        value: &mut String,
        allow_default: bool,
    ) -> bool {
        let mut changed = false;
        ui.horizontal(|ui| {
            if !label.is_empty() {
                ui.label(th::text(label, 13.0, th::INK));
            }
            let shown = if value.is_empty() {
                tr("跟随设置")
            } else {
                crate::i18n::tr_dyn(&tones::label(kind, value))
            };
            egui::ComboBox::from_id_salt(format!("tone-{kind:?}-{label}"))
                .width(200.0)
                .selected_text(shown)
                .show_ui(ui, |ui| {
                    if allow_default
                        && ui
                            .selectable_label(value.is_empty(), tr("跟随设置"))
                            .clicked()
                    {
                        value.clear();
                        changed = true;
                    }
                    if kind != Kind::Wait
                        && ui.selectable_label(value == "silent", tr("无声")).clicked()
                    {
                        *value = "silent".into();
                        changed = true;
                    }
                    for (i, n) in tones::names(kind).iter().enumerate() {
                        let id = format!("builtin:{i}");
                        if ui
                            .selectable_label(*value == id, crate::i18n::tr_dyn(n))
                            .clicked()
                        {
                            *value = id;
                            changed = true;
                        }
                    }
                    // sounds added from files on this computer (they are not synced, like on the phone)
                    let own = tones::imported_list();
                    if !own.is_empty() {
                        ui.separator();
                        ui.label(th::text(tr("我添加的 · 右键删除"), 11.5, th::SECOND));
                    }
                    for (id, name) in own {
                        let r = ui.selectable_label(*value == id, &name);
                        if r.clicked() {
                            *value = id.clone();
                            changed = true;
                        }
                        r.context_menu(|ui| {
                            crate::theme::capsule_menu(ui);
                            if ui.button(tr("删除导入的铃声")).clicked() {
                                if let Some(f) = id.strip_prefix("file:") {
                                    let _ = std::fs::remove_file(tones::imported_dir().join(f));
                                }
                                if *value == id {
                                    *value = "builtin:0".into();
                                    changed = true;
                                }
                                ui.close_menu();
                            }
                        });
                    }
                    ui.separator();
                    if ui.button(tr("从文件添加…")).clicked() {
                        if let Some(p) = rfd::FileDialog::new()
                            .add_filter(&tr("音频"), &["wav", "mp3", "m4a", "aac"])
                            .pick_file()
                        {
                            match tones::import(&p) {
                                Some(id) => {
                                    *value = id;
                                    changed = true;
                                }
                                None => ui.ctx().memory_mut(|m| {
                                    m.data
                                        .insert_temp(egui::Id::new("tone-import-failed"), true)
                                }),
                            }
                        }
                    }
                });
        });
        changed
    }

    pub(super) fn settings_page2(&mut self, ui: &mut egui::Ui) {
        match self.x.sub {
            Sub::Blocking => return self.blocking_page(ui),
            Sub::Voicemail => return self.voicemail_page(ui),
            Sub::Recordings => return self.recordings_page(ui),
            Sub::Terms => {
                let ctx = ui.ctx().clone();
                return self.terms_page(&ctx, true);
            }
            Sub::About => {
                let icons = self.icons.clone().expect("icons");
                return self.about_page(ui, &icons);
            }
            Sub::None => {}
        }
        egui::ScrollArea::vertical().show(ui, |ui| {
            th::centered(ui, 860.0, |ui| {
                th::card(ui, |ui| {
                    ui.set_width(ui.available_width());
                    th::title(ui, tr("账号"));
                    ui.horizontal(|ui| {
                        th::avatar(ui, &self.own(), 44.0);
                        ui.vertical(|ui| {
                            ui.label(th::strong(
                                format!("{} {}", tr("分机"), self.own()),
                                15.0,
                                th::INK,
                            ));
                            ui.label(th::text(
                                format!("{}:{} · {}", self.server, self.port, self.domain),
                                12.5,
                                th::SECOND,
                            ));
                        });
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if th::soft(ui, &tr("退出登录"), th::LIGHT, th::RED).clicked() {
                                self.sign_out();
                            }
                        });
                    });
                    if !self.x.sync_note.is_empty() {
                        ui.label(th::text(&self.x.sync_note, 12.0, th::SECOND));
                    }
                });
                ui.add_space(12.0);
                th::card(ui, |ui| {
                    ui.set_width(ui.available_width());
                    th::title(ui, tr("铃声与提示音"));
                    let p = &mut self.x.prefs;
                    let mut changed = false;
                    let mut preview: Option<(Kind, String)> = None;
                    egui::Grid::new("tones")
                        .num_columns(3)
                        .spacing([12.0, 8.0])
                        .show(ui, |ui| {
                            for (label, kind) in [
                                (tr("来电铃声"), Kind::Ring),
                                (tr("短信提示音"), Kind::Sms),
                                (tr("等待音"), Kind::Wait),
                            ] {
                                let v = match kind {
                                    Kind::Ring => &mut p.ring,
                                    Kind::Sms => &mut p.sms_tone,
                                    Kind::Wait => &mut p.wait_tone,
                                };
                                ui.label(th::text(&label, 13.0, th::INK));
                                if Self::tone_combo(ui, "", kind, v, false) {
                                    changed = true;
                                    preview = Some((kind, v.clone()));
                                }
                                if th::soft(ui, &tr("试听"), th::LIGHT, th::ACCENT).clicked() {
                                    preview = Some((kind, v.clone()));
                                }
                                ui.end_row();
                            }
                        });
                    if th::toggle(ui, &mut p.key_tones, &tr("拨号键音 · 钢琴")).changed() {
                        changed = true;
                    }
                    if let Some((k, id)) = preview {
                        self.preview_ring = Player::tone(self.audio_out.as_deref(), k, &id, false)
                            .map(|r| (r, Instant::now()));
                    }
                    if changed {
                        self.prefs_changed();
                    }
                });
                ui.add_space(12.0);
                self.background_card(ui);
                ui.add_space(12.0);
                th::card(ui, |ui| {
                    ui.set_width(ui.available_width());
                    th::title(ui, tr("短信"));
                    let mut on = self.x.prefs.enter_sends;
                    if th::toggle(
                        ui,
                        &mut on,
                        &tr("回车键发送消息（关闭时回车换行，Ctrl+Enter 发送）"),
                    )
                    .changed()
                    {
                        self.x.prefs.enter_sends = on;
                        self.prefs_changed();
                    }
                });
                ui.add_space(12.0);
                th::card(ui, |ui| {
                    ui.set_width(ui.available_width());
                    th::title(ui, tr("通话"));
                    if th::toggle(ui, &mut self.record, &tr("自动录制每次通话")).changed() {
                        self.x.prefs.auto_record = self.record;
                        self.save_account();
                        self.prefs_changed();
                    }
                    if th::toggle(
                        ui,
                        &mut self.secure,
                        &tr("音视频使用 SRTP 加密（重新登录后生效）"),
                    )
                    .changed()
                    {
                        self.x.prefs.secure = self.secure;
                        self.save_account();
                        self.prefs_changed();
                    }
                    ui.horizontal(|ui| {
                        if th::soft(ui, &tr("通话录音"), th::LIGHT, th::ACCENT).clicked() {
                            self.x.sub = Sub::Recordings;
                        }
                        if th::soft(ui, &tr("骚扰拦截"), th::LIGHT, th::ACCENT).clicked() {
                            self.x.sub = Sub::Blocking;
                        }
                        if th::soft(ui, &tr("语音留言"), th::LIGHT, th::ACCENT).clicked() {
                            self.x.sub = Sub::Voicemail;
                            self.start_voicemail();
                        }
                    });
                });
                ui.add_space(12.0);
                th::card(ui, |ui| {
                    ui.set_width(ui.available_width());
                    th::title(ui, tr("声音设备"));
                    let ins = self.in_devices.clone();
                    let outs = self.out_devices.clone();
                    egui::Grid::new("devices")
                        .num_columns(2)
                        .spacing([12.0, 10.0])
                        .show(ui, |ui| {
                            ui.label(tr("麦克风"));
                            egui::ComboBox::from_id_salt("mic")
                                .width(320.0)
                                .selected_text(self.audio_in.clone().unwrap_or_else(|| tr("默认")))
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(&mut self.audio_in, None, tr("默认"));
                                    for d in &ins {
                                        ui.selectable_value(&mut self.audio_in, Some(d.clone()), d);
                                    }
                                });
                            ui.end_row();
                            ui.label(tr("扬声器"));
                            egui::ComboBox::from_id_salt("spk")
                                .width(320.0)
                                .selected_text(self.audio_out.clone().unwrap_or_else(|| tr("默认")))
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(&mut self.audio_out, None, tr("默认"));
                                    for d in &outs {
                                        ui.selectable_value(
                                            &mut self.audio_out,
                                            Some(d.clone()),
                                            d,
                                        );
                                    }
                                });
                            ui.end_row();
                        });
                    if th::soft(ui, &tr("刷新设备列表"), th::LIGHT, th::ACCENT).clicked() {
                        self.in_devices = crate::media::input_names();
                        self.out_devices = crate::media::output_names();
                    }
                    ui.label(th::text(tr("更改在下一次通话时生效。"), 12.0, th::SECOND));
                });
                ui.add_space(12.0);
                th::card(ui, |ui| {
                    ui.set_width(ui.available_width());
                    th::title(ui, tr("语言 / Language"));
                    ui.horizontal_wrapped(|ui| {
                        for (code, name) in crate::i18n::options() {
                            let label = if code == "auto" {
                                tr(name)
                            } else {
                                name.to_string()
                            };
                            let on = self.lang_pref == code;
                            let clicked = if on {
                                th::primary(ui, &label, true, 0.0).clicked()
                            } else {
                                th::soft(ui, &label, th::LIGHT, th::INK).clicked()
                            };
                            if clicked {
                                self.lang_pref = code.to_string();
                                crate::i18n::save_pref(code);
                                crate::i18n::apply_pref(code);
                                self.x.prefs.lang = code.to_string();
                                self.prefs_changed();
                            }
                        }
                    });
                });
                ui.add_space(12.0);
                self.storage_card(ui);
                ui.add_space(12.0);
                let icons = self.icons.clone().expect("icons");
                if th::entry(
                    ui,
                    &icons,
                    "logo_96",
                    &tr("关于 LineFacet"),
                    &tr("检查更新、运行日志、本机信息"),
                )
                .clicked()
                {
                    self.x.sub = Sub::About;
                }
                ui.add_space(12.0);
                th::card(ui, |ui| {
                    ui.set_width(ui.available_width());
                    th::title(ui, tr("退出软件"));
                    ui.label(th::text(
                        tr("退出后收不到来电和短信，直到再次打开。"),
                        12.5,
                        th::SECOND,
                    ));
                    if th::soft(ui, &tr("退出软件"), th::LIGHT, th::RED).clicked() {
                        self.x.quitting = true;
                        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                });
                ui.add_space(12.0);
            })
        });
    }

    pub(super) fn back_row(&mut self, ui: &mut egui::Ui, title: &str) {
        ui.horizontal(|ui| {
            let back = if self.page == Page::More {
                tr("返回更多")
            } else {
                tr("返回设置")
            };
            if th::soft(ui, &back, th::LIGHT, th::ACCENT).clicked() {
                self.x.sub = Sub::None;
            }
            ui.label(th::strong(title, 18.0, th::INK));
        });
        ui.add_space(8.0);
    }

    fn blocking_page(&mut self, ui: &mut egui::Ui) {
        self.back_row(ui, &tr("骚扰拦截"));
        egui::ScrollArea::vertical().show(ui, |ui| {
            let mut changed = false;
            th::card(ui, |ui| {
                ui.set_width(ui.available_width());
                let r = &mut self.x.prefs.rules;
                changed |= th::toggle(ui, &mut r.on, &tr("开启骚扰拦截")).changed();
                changed |= th::toggle(ui, &mut r.calls, &tr("拦截来电")).changed();
                changed |= th::toggle(ui, &mut r.sms, &tr("拦截短信")).changed();
                changed |= th::toggle(ui, &mut r.hidden, &tr("拒接隐藏号码")).changed();
                changed |= th::toggle(ui, &mut r.strangers, &tr("只接联系人的来电（陌生号码以“忙”拒接）")).changed();
                ui.label(th::text(tr("被拦截的来电以“忙”拒接，服务端开通了留言时可能转到留言。规则会同步到你的其他设备。"), 12.0, th::SECOND));
            });
            ui.add_space(12.0);
            th::card(ui, |ui| {
                ui.set_width(ui.available_width());
                th::title(ui, tr("黑名单号码和号段"));
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.x.block_number).hint_text(th::hint(&tr("号码，或号段如 400*"))).margin(Vec2::new(12.0, 8.0)).desired_width(260.0));
                    if th::primary(ui, &tr("添加"), !self.x.block_number.trim().is_empty(), 80.0).clicked() {
                        let n = self.x.block_number.trim().to_string();
                        if !self.x.prefs.rules.numbers.contains(&n) {
                            self.x.prefs.rules.numbers.push(n);
                            changed = true;
                        }
                        self.x.block_number.clear();
                    }
                });
                let mut remove = None;
                for (i, n) in self.x.prefs.rules.numbers.iter().enumerate() {
                    ui.horizontal(|ui| {
                        ui.label(th::text(n, 14.0, th::INK));
                        if ui.small_button("×").on_hover_text(tr("移除")).clicked() {
                            remove = Some(i);
                        }
                    });
                }
                if let Some(i) = remove {
                    self.x.prefs.rules.numbers.remove(i);
                    changed = true;
                }
            });
            ui.add_space(12.0);
            th::card(ui, |ui| {
                ui.set_width(ui.available_width());
                th::title(ui, tr("短信关键词"));
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.x.block_word).hint_text(th::hint(&tr("例如 贷款"))).margin(Vec2::new(12.0, 8.0)).desired_width(260.0));
                    if th::primary(ui, &tr("添加"), !self.x.block_word.trim().is_empty(), 80.0).clicked() {
                        let w = self.x.block_word.trim().to_string();
                        if !self.x.prefs.rules.words.contains(&w) {
                            self.x.prefs.rules.words.push(w);
                            changed = true;
                        }
                        self.x.block_word.clear();
                    }
                });
                let mut remove = None;
                ui.horizontal_wrapped(|ui| {
                    for (i, w) in self.x.prefs.rules.words.iter().enumerate() {
                        if th::soft(ui, &format!("{w}  ×"), th::LIGHT, th::INK).clicked() {
                            remove = Some(i);
                        }
                    }
                });
                if let Some(i) = remove {
                    self.x.prefs.rules.words.remove(i);
                    changed = true;
                }
                ui.label(th::text(tr("关键词不拦截联系人发来的短信。"), 12.0, th::SECOND));
            });
            ui.add_space(12.0);
            th::card(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    th::title(ui, tr("拦截记录"));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if !self.x.blocked.is_empty() && th::soft(ui, &tr("清空"), th::LIGHT, th::RED).clicked() {
                            self.x.blocked.clear();
                            save_blocked(&self.x.blocked);
                        }
                    });
                });
                if self.x.blocked.is_empty() {
                    ui.label(th::text(tr("还没有拦截记录"), 13.0, th::SECOND));
                }
                let now = records::unix_now();
                for b in self.x.blocked.iter().rev().take(200) {
                    ui.horizontal(|ui| {
                        ui.label(th::strong(if b.call { tr("来电") } else { tr("短信") }, 12.5, th::ACCENT));
                        ui.label(th::text(&b.peer, 13.5, th::INK));
                        ui.label(th::text(crate::i18n::tr_dyn(&b.why), 12.0, th::SECOND));
                        ui.label(th::text(records::when(b.at, now, &tr("昨天")), 12.0, th::SECOND));
                    });
                    if !b.text.is_empty() {
                        ui.label(th::text(&b.text, 12.5, th::SECOND));
                    }
                }
            });
            if changed {
                self.prefs_changed();
            }
        });
    }

    /// Put a number on the blacklist from a call or message (the phone's "加入黑名单").
    pub(super) fn blacklist(&mut self, number: &str) {
        let n = number.trim().to_string();
        if n.is_empty() || self.x.prefs.rules.numbers.contains(&n) {
            return;
        }
        self.x.prefs.rules.numbers.push(n.clone());
        self.x.prefs.rules.on = true;
        self.prefs_changed();
        self.note(format!("{}{n}", tr("已加入黑名单 ")));
    }

    // ------------------------------------------------------------ voicemail

    fn vm_config(&self) -> crate::voicemail::Config {
        let p = &self.x.prefs;
        crate::voicemail::Config {
            scheme: p.vm_scheme.clone(),
            host: if p.vm_host.trim().is_empty() {
                self.server.trim().to_string()
            } else {
                p.vm_host.trim().to_string()
            },
            port: p.vm_port.clone(),
            realtime: p.vm_realtime.clone(),
            rt_port: p.vm_rt_port.clone(),
            token: self.x.vm_token.clone(),
        }
    }

    pub(super) fn start_voicemail(&mut self) {
        let cfg = self.vm_config();
        if cfg.token.is_empty() || cfg.base().is_empty() {
            return;
        }
        if let Some(vm) = &self.x.vm {
            if vm.cfg.base() == cfg.base()
                && vm.cfg.token == cfg.token
                && vm.cfg.realtime == cfg.realtime
                && vm.cfg.rt_port == cfg.rt_port
            {
                return;
            }
            vm.stop();
        }
        let vm = crate::voicemail::Vm::new(cfg);
        vm.load(false);
        vm.start_live();
        self.x.vm = Some(vm);
    }

    pub(super) fn voicemail_page(&mut self, ui: &mut egui::Ui) {
        self.back_row(ui, &tr("语音留言"));
        let configured = !self.x.vm_token.is_empty();
        if !configured || self.x.vm_edit {
            th::card(ui, |ui| {
                ui.set_width(ui.available_width());
                th::title(ui, tr("语音留言设置"));
                let p = &mut self.x.prefs;
                ui.horizontal(|ui| {
                    ui.label(th::text(tr("连接方式（按服务端的设置选）"), 13.0, th::INK));
                    ui.radio_value(&mut p.vm_scheme, "http".to_string(), "HTTP");
                    ui.radio_value(&mut p.vm_scheme, "https".to_string(), "HTTPS");
                });
                ui.columns(2, |c| {
                    th::field(
                        &mut c[0],
                        &tr("服务器地址（留空用 SIP 服务器）"),
                        &mut p.vm_host,
                        false,
                        &tr("192.168.1.10 或域名"),
                    );
                    th::field(&mut c[1], &tr("端口"), &mut p.vm_port, false, "8766");
                });
                ui.horizontal(|ui| {
                    ui.label(th::text(tr("实时通知方式"), 13.0, th::INK));
                    ui.radio_value(&mut p.vm_realtime, "ws".to_string(), "WebSocket");
                    ui.radio_value(&mut p.vm_realtime, "sse".to_string(), "SSE");
                });
                th::field(
                    ui,
                    &tr("实时端口（留空自动探测）"),
                    &mut p.vm_rt_port,
                    false,
                    &tr("留空自动探测"),
                );
                th::field(ui, &tr("设备令牌"), &mut self.x.vm_token, true, "lfvm1.…");
                ui.label(th::text(tr("连接方式和实时方式要和电脑上服务端的设置一致。令牌由管理员在服务端为这个分机生成，加密保存在本机，不会同步到其他设备。"), 12.0, th::SECOND));
                ui.horizontal(|ui| {
                    if th::primary(ui, &tr("保存"), !self.x.vm_token.trim().is_empty(), 96.0)
                        .clicked()
                    {
                        self.x.vm_token = self.x.vm_token.trim().to_string();
                        let _ = std::fs::write(
                            token_file(),
                            crate::vault::seal("voicemail-token", &self.x.vm_token),
                        );
                        self.x.vm_edit = false;
                        self.x.vm = None;
                        self.prefs_changed();
                        self.start_voicemail();
                    }
                    if configured && th::soft(ui, &tr("取消"), th::LIGHT, th::SECOND).clicked() {
                        self.x.vm_edit = false;
                    }
                });
            });
            return;
        }
        let Some(vm) = self.x.vm.as_ref().map(|v| v.handle()) else {
            self.start_voicemail();
            return;
        };
        let (items, unread, total, more, live, error, loading, scopes) = {
            let s = vm.shared.lock().unwrap();
            (
                s.items.clone(),
                s.unread,
                s.total,
                s.next.is_some(),
                s.live,
                s.error.clone(),
                s.loading,
                s.scopes.clone(),
            )
        };
        let mut play = None;
        let mut mark = None;
        let mut delete = None;
        let mut reload = false;
        let mut load_more = false;
        th::card(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(th::strong(
                    format!(
                        "{}{unread}{}{total}{}",
                        tr("未听 "),
                        tr(" 条 · 共 "),
                        tr(" 条")
                    ),
                    15.0,
                    th::INK,
                ));
                ui.label(th::text(
                    if live {
                        tr("● 实时")
                    } else {
                        tr("○ 离线")
                    },
                    12.5,
                    if live { th::GREEN } else { th::SECOND },
                ));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if th::soft(ui, &tr("设置"), th::LIGHT, th::ACCENT).clicked() {
                        self.x.vm_edit = true;
                    }
                    if th::soft(ui, &tr("刷新"), th::LIGHT, th::ACCENT).clicked() {
                        reload = true;
                    }
                });
            });
            if !error.is_empty() {
                ui.label(th::text(crate::i18n::tr_dyn(&error), 12.5, th::RED));
            }
            if loading && items.is_empty() {
                ui.label(th::text(tr("正在加载…"), 13.0, th::SECOND));
            }
            if !loading && items.is_empty() && error.is_empty() {
                ui.label(th::text(tr("没有语音留言"), 13.0, th::SECOND));
                ui.label(th::text(tr("有新留言时会自动出现。"), 12.0, th::SECOND));
            }
        });
        ui.add_space(10.0);
        let can = |s: &str| scopes.iter().any(|x| x == s);
        egui::ScrollArea::vertical().show(ui, |ui| {
            for it in &items {
                th::card(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let who = self.name_of(&it.caller).unwrap_or_else(|| {
                            if it.caller.is_empty() {
                                tr("未知号码")
                            } else {
                                it.caller.clone()
                            }
                        });
                        th::avatar(ui, &who, 38.0);
                        ui.vertical(|ui| {
                            ui.label(th::strong(
                                &who,
                                15.0,
                                if it.heard { th::INK } else { th::ACCENT },
                            ));
                            ui.label(th::text(
                                format!(
                                    "{} · {:.0}{}",
                                    crate::voicemail::short_time(&it.time),
                                    it.duration,
                                    tr(" 秒")
                                ),
                                12.0,
                                th::SECOND,
                            ));
                        });
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if can("delete")
                                && th::soft(ui, &tr("删除"), th::LIGHT, th::RED).clicked()
                            {
                                delete = Some(it.id.clone());
                            }
                            if can("mark")
                                && th::soft(
                                    ui,
                                    &tr(if it.heard {
                                        "标为未听"
                                    } else {
                                        "标为已听"
                                    }),
                                    th::LIGHT,
                                    th::ACCENT,
                                )
                                .clicked()
                            {
                                mark = Some((it.id.clone(), !it.heard));
                            }
                            if !it.caller.is_empty()
                                && th::soft(ui, &tr("回拨"), th::LIGHT, th::GREEN).clicked()
                            {
                                self.place_call(&it.caller.clone(), false);
                            }
                            let playing = self
                                .x
                                .vm_clip
                                .as_ref()
                                .map(|(id, _)| *id == it.id)
                                .unwrap_or(false);
                            if can("play")
                                && !playing
                                && th::primary(ui, &tr("播放"), true, 72.0).clicked()
                            {
                                play = Some(it.id.clone());
                            }
                        });
                    });
                    if let Some((id, clip)) = &self.x.vm_clip {
                        if *id == it.id {
                            Self::clip_bar(ui, clip);
                        }
                    }
                });
                ui.add_space(8.0);
            }
            if more && th::soft(ui, &tr("加载更多"), th::LIGHT, th::ACCENT).clicked() {
                load_more = true;
            }
        });
        if reload {
            vm.load(false);
        }
        if load_more {
            vm.load(true);
        }
        if let Some(id) = play {
            self.x.vm_clip = None;
            vm.fetch_audio(&id);
        }
        if let Some((id, h)) = mark {
            vm.mark(&id, h);
        }
        if let Some(id) = delete {
            vm.delete(&id);
            if self
                .x
                .vm_clip
                .as_ref()
                .map(|(x, _)| *x == id)
                .unwrap_or(false)
            {
                self.x.vm_clip = None;
            }
        }
    }

    /// Play / pause and a draggable position for a recording.
    fn clip_bar(ui: &mut egui::Ui, clip: &crate::tones::Clip) {
        let (pos, len) = clip.seconds();
        ui.horizontal(|ui| {
            let paused = clip.paused.load(Ordering::Relaxed);
            if th::soft(
                ui,
                &tr(if paused { "继续" } else { "暂停" }),
                th::LIGHT,
                th::ACCENT,
            )
            .clicked()
            {
                clip.paused.store(!paused, Ordering::Relaxed);
            }
            let mut p = pos;
            let r = ui.add(egui::Slider::new(&mut p, 0.0..=len.max(0.1)).show_value(false));
            if r.changed() {
                clip.seek(p);
            }
            ui.label(th::text(
                format!(
                    "{} / {}",
                    super::ui::mmss(pos as u64),
                    super::ui::mmss(len as u64)
                ),
                12.0,
                th::SECOND,
            ));
        });
    }

    // ------------------------------------------------------------ recordings

    fn recordings_page(&mut self, ui: &mut egui::Ui) {
        self.back_row(ui, &tr("通话录音"));
        let dir = crate::paths::sub("recordings");
        let audio = |p: &std::path::Path| {
            p.extension()
                .map(|x| x == "wav" || x == "mp3")
                .unwrap_or(false)
        };
        let stem = |p: &std::path::Path| {
            p.file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default()
        };
        let all: Vec<std::path::PathBuf> = std::fs::read_dir(&dir)
            .map(|d| d.flatten().map(|e| e.path()).filter(|p| audio(p)).collect())
            .unwrap_or_default();
        // one entry per call: the mixed file, with the two sides (“-我方”, “-对方”) beside it
        let mut files: Vec<std::path::PathBuf> = all
            .iter()
            .filter(|p| !stem(p).ends_with("-我方") && !stem(p).ends_with("-对方"))
            .cloned()
            .collect();
        files.sort();
        files.reverse();
        let side = |f: &std::path::Path, suffix: &str| -> Option<std::path::PathBuf> {
            let s = format!("{}{suffix}", stem(f));
            all.iter().find(|p| stem(p) == s).cloned()
        };
        th::card(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(th::text(
                    format!("{}{}", tr("录音保存在："), dir.display()),
                    12.5,
                    th::SECOND,
                ));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if th::soft(ui, &tr("打开录音文件夹"), th::LIGHT, th::ACCENT).clicked() {
                        super::ui::open_folder(ui.ctx(), &dir);
                    }
                });
            });
            ui.horizontal(|ui| {
                ui.label(th::text(tr("录音格式"), 13.0, th::INK));
                let mut f = self.x.prefs.record_format.clone();
                egui::ComboBox::from_id_salt("record-format")
                    .selected_text(if f == "mp3" {
                        tr("MP3 · 通用，约 0.24 MB/分钟")
                    } else {
                        tr("WAV · 无损，约 1 MB/分钟")
                    })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(
                            &mut f,
                            "wav".to_string(),
                            tr("WAV · 无损，约 1 MB/分钟"),
                        );
                        ui.selectable_value(
                            &mut f,
                            "mp3".to_string(),
                            tr("MP3 · 通用，约 0.24 MB/分钟"),
                        );
                    });
                if f != self.x.prefs.record_format {
                    self.x.prefs.record_format = f;
                    self.prefs_changed();
                }
            });
            ui.label(th::text(tr("录音以“年月日时分秒-主叫-被叫”命名，双方声音合成一个文件，另存双方各自的声音。录音前请告知对方并遵守当地法律。"), 12.0, th::SECOND));
            if files.is_empty() {
                ui.label(th::text(tr("还没有录音"), 13.0, th::SECOND));
            }
        });
        ui.add_space(10.0);
        let mut play = None;
        let mut delete = None;
        let mut export = None;
        egui::ScrollArea::vertical().show(ui, |ui| {
            for f in &files {
                let name = stem(f);
                let (mine, theirs) = (side(f, "-我方"), side(f, "-对方"));
                th::card(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(th::strong(&name, 14.0, th::INK));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if th::soft(ui, &tr("删除"), th::LIGHT, th::RED).clicked() {
                                delete = Some(vec![Some(f.clone()), mine.clone(), theirs.clone()]);
                            }
                            if th::soft(ui, &tr("导出"), th::LIGHT, th::ACCENT).clicked() {
                                export = Some(f.clone());
                            }
                            if let Some(t) = &theirs {
                                if th::soft(ui, &tr("只听对方声音"), th::LIGHT, th::ACCENT)
                                    .clicked()
                                {
                                    play = Some(t.clone());
                                }
                            }
                            if let Some(m) = &mine {
                                if th::soft(ui, &tr("只听我方声音"), th::LIGHT, th::ACCENT)
                                    .clicked()
                                {
                                    play = Some(m.clone());
                                }
                            }
                            if th::primary(ui, &tr("播放"), true, 72.0).clicked() {
                                play = Some(f.clone());
                            }
                        });
                    });
                    if let Some((p, clip)) = &self.x.rec_clip {
                        if [Some(f.clone()), mine.clone(), theirs.clone()]
                            .contains(&Some(p.clone()))
                        {
                            Self::clip_bar(ui, clip);
                        }
                    }
                });
                ui.add_space(8.0);
            }
        });
        if let Some(f) = play {
            self.x.rec_clip = std::fs::read(&f)
                .ok()
                .and_then(|b| crate::tones::decode_any(&b))
                .and_then(|pcm| crate::tones::Clip::start(self.audio_out.as_deref(), Arc::new(pcm)))
                .map(|c| (f, c));
            if self.x.rec_clip.is_none() {
                self.note(tr("录音播放失败"));
            }
        }
        if let Some(f) = export {
            let name = f
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            if let Some(to) = rfd::FileDialog::new().set_file_name(name).save_file() {
                match std::fs::copy(&f, &to) {
                    Ok(_) => self.note(format!("{}{}", tr("已导出到 "), to.display())),
                    Err(e) => self.note(format!("{}{e}", tr("导出失败："))),
                }
            }
        }
        if let Some(list) = delete {
            self.x.rec_clip = None;
            for f in list.into_iter().flatten() {
                let _ = std::fs::remove_file(f);
            }
        }
        if self.x.rec_clip.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(250));
        }
    }

    // ------------------------------------------------------------ about / update

    pub(super) fn update_card(&mut self, ui: &mut egui::Ui) {
        let state = self.x.update.lock().unwrap().clone();
        use crate::updater::State as U;
        th::card(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                th::title(ui, tr("在线更新"));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if matches!(state, U::Idle | U::Latest | U::Failed(_))
                        && th::soft(ui, &tr("检查更新"), th::LIGHT, th::ACCENT).clicked()
                    {
                        crate::updater::check(self.x.update.clone());
                    }
                });
            });
            match &state {
                U::Idle => {
                    ui.label(th::text(tr("启动后会自动检查新版本。"), 12.5, th::SECOND));
                }
                U::Checking => {
                    ui.label(th::text(tr("正在检查…"), 12.5, th::SECOND));
                }
                U::Latest => {
                    ui.label(th::text(tr("已是最新版本"), 12.5, th::GREEN));
                }
                U::Failed(e) => {
                    ui.label(th::text(crate::i18n::tr_dyn(e), 12.5, th::RED));
                }
                U::Found(r) => {
                    ui.horizontal(|ui| {
                        ui.label(th::strong(
                            format!("{}{}", tr("发现新版本 "), r.version),
                            15.0,
                            th::ACCENT,
                        ));
                        ui.label(th::text(
                            format!(
                                "{} {} · {}",
                                tr("当前"),
                                env!("CARGO_PKG_VERSION"),
                                size_text(r.size)
                            ),
                            12.0,
                            th::SECOND,
                        ));
                    });
                    notes(ui, &r.notes);
                    ui.add_space(6.0);
                    if th::primary(ui, &tr("下载并安装"), !self.in_call, 140.0).clicked() {
                        crate::updater::download(self.x.update.clone(), r.clone());
                    }
                }
                U::Downloading(r, p) => {
                    ui.label(th::strong(
                        format!("{}{}", tr("正在下载 "), r.version),
                        14.0,
                        th::INK,
                    ));
                    notes(ui, &r.notes);
                    ui.add_space(6.0);
                    let total = if p.total > 0 { p.total } else { r.size };
                    let f = if total > 0 {
                        (p.got as f32 / total as f32).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    // a slim rounded bar with the percentage, then size · downloaded · speed · route
                    let (bar, _) = ui.allocate_exact_size(
                        egui::vec2(ui.available_width(), 10.0),
                        egui::Sense::hover(),
                    );
                    ui.painter().rect_filled(bar, 5.0, th::LIGHT);
                    ui.painter().rect_filled(
                        egui::Rect::from_min_size(
                            bar.min,
                            egui::vec2(bar.width() * f, bar.height()),
                        ),
                        5.0,
                        th::ACCENT,
                    );
                    ui.add_space(4.0);
                    let line = match p.phase {
                        "select" => tr("正在挑选最快的下载线路…"),
                        "retry" => format!(
                            "{} · {}{}",
                            tr("换一条线路继续"),
                            tr("已下载 "),
                            size_text(p.got)
                        ),
                        "verify" => tr("正在校验安装包…"),
                        _ => format!(
                            "{:.0}% · {}{} / {} · {}/s · {}{}",
                            f * 100.0,
                            tr("已下载 "),
                            size_text(p.got),
                            size_text(total),
                            size_text(p.speed),
                            tr("线路："),
                            tr(&p.route)
                        ),
                    };
                    ui.horizontal(|ui| {
                        ui.label(th::text(line, 12.5, th::SECOND));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if p.phase != "verify"
                                && th::soft(ui, &tr("取消"), th::LIGHT, th::RED).clicked()
                            {
                                crate::updater::cancel();
                            }
                        });
                    });
                    ui.ctx().request_repaint_after(Duration::from_millis(250));
                }
                U::Ready(r, path) => {
                    ui.label(th::text(
                        format!("{}{}", r.version, tr(" 已下载并校验通过")),
                        12.5,
                        th::GREEN,
                    ));
                    if th::primary(ui, &tr("立即安装"), !self.in_call, 120.0).clicked()
                        && crate::updater::install(path)
                        && cfg!(windows)
                    {
                        self.x.quitting = true;
                        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                }
            }
        });
    }

    pub(super) fn open_terms(&mut self) {
        self.page = Page::Settings;
        self.x.sub = Sub::Terms;
    }
}

/// Emergency numbers (dialled even while another device is in a call).
pub fn is_emergency(n: &str) -> bool {
    let d: String = n.chars().filter(|c| c.is_ascii_digit()).collect();
    matches!(
        d.as_str(),
        "110"
            | "112"
            | "119"
            | "120"
            | "122"
            | "12395"
            | "95110"
            | "911"
            | "999"
            | "000"
            | "08"
            | "118"
            | "995"
            | "996"
            | "997"
            | "998"
    )
}

/// 12.3 MB / 860 KB.
fn size_text(b: u64) -> String {
    if b >= 1 << 30 {
        format!("{:.2} GB", b as f64 / (1u64 << 30) as f64)
    } else if b >= 1 << 20 {
        format!("{:.1} MB", b as f64 / (1u64 << 20) as f64)
    } else {
        format!("{} KB", b.div_ceil(1024))
    }
}

/// The release notes (Markdown-ish lines), in a soft box that scrolls when long.
fn notes(ui: &mut egui::Ui, text: &str) {
    if text.trim().is_empty() {
        return;
    }
    egui::Frame::none()
        .fill(th::LIGHT)
        .rounding(12.0)
        .inner_margin(egui::Margin::same(12.0))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(th::strong(tr("更新内容"), 13.0, th::INK));
            egui::ScrollArea::vertical()
                .id_salt("update-notes")
                .max_height(180.0)
                .show(ui, |ui| {
                    for l in text.lines() {
                        let t = l.trim();
                        if t.is_empty() {
                            ui.add_space(3.0);
                        } else if let Some(h) = t
                            .strip_prefix("## ")
                            .or_else(|| t.strip_prefix("# "))
                            .or_else(|| t.strip_prefix("### "))
                        {
                            ui.label(th::strong(h, 13.0, th::INK));
                        } else if let Some(i) =
                            t.strip_prefix("- ").or_else(|| t.strip_prefix("* "))
                        {
                            ui.label(th::text(
                                format!("•  {}", i.replace("**", "")),
                                12.5,
                                th::SECOND,
                            ));
                        } else {
                            ui.label(th::text(t.replace("**", ""), 12.5, th::SECOND));
                        }
                    }
                });
        });
}
