//! The message pages, as on the phone: attachments shown as themselves (a picture, a video, a voice
//! message — no file names), opened with a click (picture full size, video in the system player, voice
//! played here), and a menu on right click or press-and-hold (download, save as, add to stickers, delete);
//! our own attachments kept locally so they show at once; voice messages; the Enter key setting; group
//! messages on the server's protocol (server doc 群组短信, docs/群组短信-客户端实现.md). Voice messages and
//! groups are for SIP extensions only.

use super::*;
use crate::groups::{self, Group};
use crate::theme::{self as th};
use egui::{Align, Align2, Color32, Layout, Pos2, Rect, Vec2};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::Instant;

/// What to do once a file is here.
#[derive(Clone, Debug, PartialEq)]
pub enum Then {
    View,
    Play,
    Open(String),
    /// play inside the app (the file's real name)
    Video(String),
    /// only look at what the file is (background, no note)
    Sniff,
    /// look at what it is, then open it the right way (the file's real name)
    Auto(String),
    SaveAs(String),
    Download(String),
}

pub struct Viewer {
    tex: egui::TextureHandle,
    zoom: f32,
    pan: Vec2,
}

pub struct VoiceRec {
    _stream: cpal::Stream,
    samples: Arc<Mutex<Vec<i16>>>,
    started: Instant,
}

pub enum GroupDialog {
    Create {
        name: String,
        members: String,
    },
    Menu(String),
    /// one member of the group: what we may do with them
    Member(String, String),
    /// (group, op: add / rename / notice / nick, text)
    Text(String, String, String),
    Reads {
        gid: String,
        read: Vec<String>,
        unread: Vec<String>,
    },
}

/// What an answer from sip:groups@server is for.
pub enum GroupThen {
    Create,
    Op {
        gid: String,
        op: String,
    },
    /// `key`: the bubble's tag; `body`: sent again once, same client_id, when no answer came
    Send {
        key: String,
        body: String,
        tries: u8,
    },
    List,
    History(String),
    Reads {
        gid: String,
        seq: u64,
    },
    Quiet,
    /// op=number: is this number one of the server's extensions?
    Number(String),
}

#[derive(Default)]
pub struct ChatX {
    pub sent_slot: Arc<Mutex<Vec<Msg>>>,
    pub fetched: Arc<Mutex<Vec<(String, Then)>>>,
    pub fetching: HashSet<String>,
    pub viewer: Option<Viewer>,
    pub viewer_slot: Arc<Mutex<Option<(usize, usize, Vec<u8>)>>>,
    pub menu: Option<(Msg, Pos2)>,
    pub hold: Option<(String, Instant)>,
    pub voice: Option<VoiceRec>,
    pub playing: Option<(String, crate::tones::Clip)>,
    pub groups: Vec<Group>,
    pub caps: Option<groups::Caps>,
    pub pending: HashMap<String, GroupThen>,
    /// a seq was skipped: (when to fetch it, the last seq we had)
    pub gaps: HashMap<String, (Instant, u64)>,
    pub fetching_history: HashSet<String>,
    pub read_sent: HashMap<String, u64>,
    pub dialog: Option<GroupDialog>,
    pub mentions: Vec<String>,
    pub pick_mention: bool,
    /// 回复: (seq, "who：text") shown above the text box
    pub reply: Option<(u64, String)>,
    pub up_done: Arc<Mutex<Vec<UpDone>>>,
    /// op=number answers: Some(true) extension, Some(false) outside, None the server could not tell
    pub number_kinds: HashMap<String, Option<bool>>,
    pub asking_number: HashSet<String>,
    /// 转发给分机: the attachment and the number being typed
    pub forward: Option<(Msg, String)>,
    pub loaded: bool,
    /// the in-app video player, and the message whose video is being fetched for it
    pub player: Option<crate::player::Player>,
    pub video_msg: Option<Msg>,
    /// the message of the picture in the viewer (right-click / hold there opens its menu)
    pub viewing: Option<Msg>,
    /// emoji panel tab: 0 emoji, 1 favourite stickers
    pub emoji_tab: u8,
    /// last read report check and last resend of unanswered messages (unix seconds); resend at once when due
    pub receipts_at: u64,
    pub outbox_at: u64,
    pub outbox_now: bool,
    /// the server keeps offline messages and reports 未读/已读 (X-LineFacet-Status: 1 in the REGISTER 200)
    pub status_ok: bool,
    /// read reports on their way: tag → message ids (unmarked again when the server does not take them)
    pub read_batches: HashMap<String, Vec<String>>,
    /// a video's length in seconds (from the local file), by file id
    pub durations: HashMap<String, Option<u64>>,
    /// what each attachment turned out to be, from its content (file id → video / audio / image / file)
    pub kinds: HashMap<String, String>,
    pub probing: HashSet<String>,
}

/// What an attachment is from what the message says (server kind, name): used until the file itself has
/// been looked at (`App::kind_of`). Many video and audio formats, not only MP4; a voice message stays voice.
pub fn media_kind(name: &str, kind: &str) -> String {
    if voice_seconds(name).is_some() {
        return "audio".into();
    }
    if kind == "video" || kind == "image" {
        return kind.into();
    }
    match crate::sniff::by_name(name) {
        Some(k) => k.into(),
        None => kind.to_string(),
    }
}

/// Fetch small files in the background to see what they are, when the name cannot tell.
const PROBE_MAX: u64 = 50 << 20;

const VOICE_MAX: u64 = 60;

fn sent_dir() -> PathBuf {
    let d = crate::paths::data_dir().join("sent");
    let _ = std::fs::create_dir_all(&d);
    d
}
fn cache_dir() -> PathBuf {
    let d = crate::paths::data_dir().join("originals");
    let _ = std::fs::create_dir_all(&d);
    d
}
fn valid_id(id: &str) -> bool {
    id.len() == 32 && id.chars().all(|c| c.is_ascii_hexdigit())
}
/// What we sent (so our own bubble shows it without downloading).
pub fn keep_sent(id: &str, bytes: &[u8]) {
    if valid_id(id) {
        let _ = std::fs::write(sent_dir().join(id), bytes);
    }
}
pub fn local_file(id: &str) -> Option<PathBuf> {
    if !valid_id(id) {
        return None;
    }
    [
        sent_dir().join(id),
        cache_dir().join(id),
        stickers_dir().join(id),
    ]
    .into_iter()
    .find(|p| p.metadata().map(|m| m.len() > 0).unwrap_or(false))
}

/// voice-<unix>-<seconds>s.wav (both apps record and play these).
pub fn voice_seconds(name: &str) -> Option<u64> {
    let n = name.strip_prefix("voice-")?;
    let (_, rest) = n.split_once('-')?;
    let (secs, ext) = rest.rsplit_once("s.")?;
    if !["wav", "m4a", "ogg", "opus", "aac", "mp3"].contains(&ext) {
        return None;
    }
    secs.parse().ok()
}

fn wav(samples: &[i16], rate: u32) -> Vec<u8> {
    let len = (samples.len() * 2) as u32;
    let mut o = Vec::with_capacity(44 + len as usize);
    o.extend_from_slice(b"RIFF");
    o.extend_from_slice(&(36 + len).to_le_bytes());
    o.extend_from_slice(b"WAVEfmt ");
    o.extend_from_slice(&16u32.to_le_bytes());
    o.extend_from_slice(&1u16.to_le_bytes());
    o.extend_from_slice(&1u16.to_le_bytes());
    o.extend_from_slice(&rate.to_le_bytes());
    o.extend_from_slice(&(rate * 2).to_le_bytes());
    o.extend_from_slice(&2u16.to_le_bytes());
    o.extend_from_slice(&16u16.to_le_bytes());
    o.extend_from_slice(b"data");
    o.extend_from_slice(&len.to_le_bytes());
    for s in samples {
        o.extend_from_slice(&s.to_le_bytes());
    }
    o
}

pub fn kind_label(name: &str, kind: &str) -> String {
    if voice_seconds(name).is_some() {
        return tr("[语音]");
    }
    match kind {
        "image" => tr("[图片]"),
        "video" => tr("[视频]"),
        "audio" => tr("[音频]"),
        _ => format!("📎 {name}"),
    }
}

impl App {
    fn me(&self) -> String {
        self.user.clone()
    }

    pub(super) fn group_of(&self, peer: &str) -> Option<&Group> {
        let id = peer.strip_prefix(groups::PREFIX)?;
        self.c.groups.iter().find(|g| g.id == id)
    }

    pub(super) fn group_title(&self, peer: &str) -> Option<String> {
        peer.strip_prefix(groups::PREFIX).map(|_| {
            self.group_of(peer)
                .map(|g| g.title())
                .unwrap_or_else(|| tr("群聊"))
        })
    }

    /// Every frame: finished uploads and downloads, the picture viewer, the attachment menu, the voice
    /// player, the group dialogs.
    pub(super) fn chat_frame(&mut self, ctx: &egui::Context) {
        if !self.c.loaded {
            self.c.loaded = true;
            self.c.groups = groups::load();
        }
        let sent: Vec<Msg> = std::mem::take(&mut *self.c.sent_slot.lock().unwrap());
        if !sent.is_empty() {
            self.messages.extend(sent);
            self.messages_dirty = true;
        }
        self.uploads_done();
        self.group_upkeep();
        if !self.c.gaps.is_empty() {
            ctx.request_repaint_after(std::time::Duration::from_millis(500));
        }
        let done: Vec<(String, Then)> = std::mem::take(&mut *self.c.fetched.lock().unwrap());
        for (id, then) in done {
            self.c.fetching.remove(&id);
            self.then(ctx, &id, then);
        }
        if let Some((w, h, rgba)) = self.c.viewer_slot.lock().unwrap().take() {
            let img = egui::ColorImage::from_rgba_unmultiplied([w, h], &rgba);
            let tex = ctx.load_texture("viewer", img, egui::TextureOptions::LINEAR);
            self.c.viewer = Some(Viewer {
                tex,
                zoom: 1.0,
                pan: Vec2::ZERO,
            });
        }
        if self
            .c
            .playing
            .as_ref()
            .map(|(_, c)| c.finished())
            .unwrap_or(false)
        {
            self.c.playing = None;
        }
        if self.c.playing.is_some() || self.c.voice.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
        }
        if let Some(v) = &self.c.voice {
            if v.started.elapsed().as_secs() >= VOICE_MAX {
                self.finish_voice(true);
            }
        }
        self.viewer_ui(ctx);
        self.player_ui(ctx);
        self.attachment_menu(ctx);
        self.group_dialog(ctx);
        self.mention_picker(ctx);
        self.forward_dialog(ctx);
    }

    // ------------------------------------------------------------ files

    /// The original of a file message: here already, or downloaded once into the cache.
    pub(super) fn fetch(&mut self, ctx: &egui::Context, id: &str, then: Then) {
        if local_file(id).is_some() {
            self.then(ctx, id, then);
            return;
        }
        let quiet = matches!(then, Then::Sniff);
        let Some(base) = self.file_base.clone() else {
            if !quiet {
                self.note(tr("当前账户暂不支持文件短信"));
            }
            return;
        };
        if !self.c.fetching.insert(id.to_string()) {
            return;
        }
        if !quiet {
            self.note(tr("正在加载…"));
        }
        let (user, pass, id2) = (self.user.clone(), self.pass.clone(), id.to_string());
        let slot = self.c.fetched.clone();
        let log = self.file_log.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let mut c = FileClient::new(base, user, pass);
            c.login();
            match c.download(&id2) {
                Ok(b) => {
                    let _ = std::fs::write(cache_dir().join(&id2), &b);
                    slot.lock().unwrap().push((id2, then));
                }
                Err(e) => {
                    log.lock().unwrap().push(format!("{}{e}", tr("下载失败：")));
                    slot.lock().unwrap().push((id2, Then::Open(String::new())));
                }
            }
            ctx.request_repaint();
        });
    }

    /// What the attachment is: from its content once it is here (remembered), else from the message; when the
    /// name cannot settle it, a small file is fetched in the background and the bubble changes by itself.
    pub(super) fn kind_of(&mut self, id: &str, name: &str, kind: &str, size: u64) -> String {
        if voice_seconds(name).is_some() {
            return "audio".into();
        }
        if let Some(k) = self.c.kinds.get(id) {
            return k.clone();
        }
        if let Some(p) = local_file(id) {
            let k = crate::sniff::file(&p).unwrap_or("file").to_string();
            self.c.kinds.insert(id.to_string(), k.clone());
            return k;
        }
        let meta = media_kind(name, kind);
        let unsure = meta != "video"
            && meta != "image"
            && (crate::sniff::by_name(name).is_none() || crate::sniff::ambiguous(name));
        if unsure
            && valid_id(id)
            && size > 0
            && size <= PROBE_MAX
            && self.c.probing.insert(id.to_string())
        {
            if let Some(ctx) = self.ctx.clone() {
                self.fetch(&ctx, id, Then::Sniff);
            }
        }
        meta
    }

    /// The same without looking at anything new (for lists drawn while `self` is borrowed).
    pub(super) fn kind_known(&self, id: &str, name: &str, kind: &str) -> String {
        if voice_seconds(name).is_some() {
            return "audio".into();
        }
        self.c
            .kinds
            .get(id)
            .cloned()
            .unwrap_or_else(|| media_kind(name, kind))
    }

    fn then(&mut self, ctx: &egui::Context, id: &str, then: Then) {
        let Some(path) = local_file(id) else {
            return;
        };
        let sniffed = crate::sniff::file(&path).unwrap_or("file").to_string();
        self.c.kinds.insert(id.to_string(), sniffed.clone());
        // an audio message that is really a video: play the picture too
        let then = match then {
            Then::Play if sniffed == "video" => Then::Video(
                self.messages
                    .iter()
                    .find_map(|m| m.file.as_ref().filter(|f| f.0 == id).map(|f| f.1.clone()))
                    .filter(|n| !n.is_empty())
                    .unwrap_or_else(|| format!("{id}.mp4")),
            ),
            Then::Auto(name) => match sniffed.as_str() {
                "video" => Then::Video(name),
                "image" => Then::View,
                "audio" => Then::Play,
                _ => Then::Open(name),
            },
            other => other,
        };
        match then {
            Then::Sniff | Then::Auto(_) => {}
            Then::View => {
                let slot = self.c.viewer_slot.clone();
                let ctx = ctx.clone();
                std::thread::spawn(move || {
                    if let Some(img) = std::fs::read(&path)
                        .ok()
                        .and_then(|b| crate::mediaprep::decode_rgba_max(&b, 4096))
                    {
                        *slot.lock().unwrap() = Some(img);
                        ctx.request_repaint();
                    }
                });
            }
            Then::Play => {
                let pcm = std::fs::read(&path)
                    .ok()
                    .and_then(|b| crate::tones::decode_any(&b));
                match pcm
                    .and_then(|p| crate::tones::Clip::start(self.audio_out.as_deref(), Arc::new(p)))
                {
                    Some(clip) => self.c.playing = Some((id.to_string(), clip)),
                    None => self.note(tr("这段声音的格式软件内暂不能播放")),
                }
            }
            Then::Open(name) => {
                if name.is_empty() {
                    return; // the download failed (already in the log)
                }
                // a copy with its real name and extension, so the system opens it with the right app
                let dir = crate::paths::data_dir().join("open");
                let _ = std::fs::create_dir_all(&dir);
                let to = dir.join(safe_name(&name));
                if std::fs::copy(&path, &to).is_ok() {
                    super::ui::open_folder(ctx, &to);
                }
            }
            Then::Video(name) => {
                if name.is_empty() {
                    return;
                }
                let dir = crate::paths::data_dir().join("open");
                let _ = std::fs::create_dir_all(&dir);
                let to = dir.join(safe_name(&name));
                if std::fs::copy(&path, &to).is_err() {
                    return;
                }
                if sniffed == "video"
                    || crate::player::Player::can_play(&name)
                    || crate::sniff::by_name(&name) == Some("video")
                {
                    let mut p =
                        crate::player::Player::start(&to, &name, self.audio_out.clone(), ctx);
                    p.msg = self.c.video_msg.take();
                    self.c.playing = None;
                    self.c.player = Some(p);
                } else {
                    super::ui::open_folder(ctx, &to);
                }
            }
            Then::Download(name) => {
                let to = crate::paths::downloads().join(safe_name(&name));
                match std::fs::copy(&path, &to) {
                    Ok(_) => self.note(format!("{}{}", tr("已下载到 "), to.display())),
                    Err(e) => self.note(format!("{}{e}", tr("保存失败："))),
                }
            }
            Then::SaveAs(name) => {
                if let Some(to) = rfd::FileDialog::new()
                    .set_file_name(safe_name(&name))
                    .save_file()
                {
                    match std::fs::copy(&path, &to) {
                        Ok(_) => self.note(format!("{}{}", tr("已保存到 "), to.display())),
                        Err(e) => self.note(format!("{}{e}", tr("保存失败："))),
                    }
                }
            }
        }
    }

    /// Thumbnail for a picture: from our own copy when we have it, otherwise the server's preview.
    pub(super) fn thumb(&mut self, id: &str) -> Option<egui::TextureHandle> {
        if let Some(t) = self.previews.get(id) {
            return Some(t.clone());
        }
        if let Some(p) = local_file(id) {
            if self.preview_requested.insert(id.to_string()) {
                let slot = self.preview_slot.clone();
                let id2 = id.to_string();
                std::thread::spawn(move || {
                    // a picture, or the first picture of a video
                    if let Some(img) = std::fs::read(&p)
                        .ok()
                        .and_then(|b| crate::mediaprep::decode_rgba_max(&b, 480))
                        .or_else(|| crate::player::first_frame(&p, 480))
                    {
                        slot.lock().unwrap().push((id2, img));
                    }
                });
            }
            return None;
        }
        self.request_preview(id);
        None
    }

    /// The attachment of a message, as itself. Returns true when something was drawn.
    pub(super) fn attachment(&mut self, ui: &mut egui::Ui, m: &Msg) -> bool {
        let Some((id, name, kind, size)) = m.file.clone() else {
            return false;
        };
        let kind = self.kind_of(&id, &name, &kind, size);
        let key = format!("{}{}", id, m.at);
        let fg = if m.me { Color32::WHITE } else { th::INK };
        let resp = if let Some(secs) =
            voice_seconds(&name).or(if kind == "audio" { Some(0) } else { None })
        {
            let playing = self
                .c
                .playing
                .as_ref()
                .map(|(p, _)| *p == id)
                .unwrap_or(false);
            let label = if secs > 0 {
                format!("{}  {secs}″", if playing { "■" } else { "▶" })
            } else {
                format!("{}  {name}", if playing { "■" } else { "▶" })
            };
            let w = if secs > 0 {
                90.0 + (secs.min(40) as f32) * 4.0
            } else {
                200.0
            };
            let r = ui.add_sized(
                [w, 34.0],
                egui::Button::new(th::text(label, 14.0, fg))
                    .frame(false)
                    .sense(egui::Sense::click_and_drag()),
            );
            if r.clicked() {
                if playing {
                    self.c.playing = None;
                } else {
                    self.fetch(ui.ctx(), &id, Then::Play);
                }
            }
            r
        } else if kind == "image" || kind == "video" {
            let r = match self.thumb(&id) {
                Some(t) => {
                    let s = t.size_vec2();
                    let k = (220.0 / s.x.max(s.y)).min(1.0);
                    ui.add(
                        egui::Image::new(egui::load::SizedTexture::new(t.id(), s * k))
                            .rounding(10.0)
                            .sense(egui::Sense::click_and_drag()),
                    )
                }
                None => {
                    let (rect, r) = ui.allocate_exact_size(
                        Vec2::new(160.0, 110.0),
                        egui::Sense::click_and_drag(),
                    );
                    let fill = if kind == "video" {
                        Color32::from_rgb(0x2b, 0x2d, 0x3a)
                    } else {
                        Color32::from_black_alpha(25)
                    };
                    ui.painter().rect_filled(rect, 10.0, fill);
                    r
                }
            };
            if kind == "video" {
                // like WeChat: a ring with a triangle, the length at the bottom right
                let c = r.rect.center();
                let p = ui.painter();
                p.circle_filled(c, 22.0, Color32::from_black_alpha(90));
                p.circle_stroke(c, 22.0, egui::Stroke::new(2.0_f32, Color32::WHITE));
                p.add(egui::Shape::convex_polygon(
                    vec![
                        c + Vec2::new(-6.0, -9.0),
                        c + Vec2::new(10.0, 0.0),
                        c + Vec2::new(-6.0, 9.0),
                    ],
                    Color32::WHITE,
                    egui::Stroke::NONE,
                ));
                let secs =
                    *self.c.durations.entry(id.clone()).or_insert_with(|| {
                        local_file(&id).and_then(|f| crate::player::duration(&f))
                    });
                if let Some(d) = secs {
                    let t = format!("{}:{:02}", d / 60, d % 60);
                    let at = r.rect.right_bottom() - Vec2::new(8.0, 6.0);
                    p.text(
                        at + Vec2::new(1.0, 1.0),
                        Align2::RIGHT_BOTTOM,
                        &t,
                        egui::FontId::proportional(12.0),
                        Color32::from_black_alpha(160),
                    );
                    p.text(
                        at,
                        Align2::RIGHT_BOTTOM,
                        &t,
                        egui::FontId::proportional(12.0),
                        Color32::WHITE,
                    );
                }
            }
            if r.clicked() {
                if kind == "video" {
                    self.c.video_msg = Some(m.clone());
                    self.fetch(ui.ctx(), &id, Then::Video(file_name(&name, &kind, &id)));
                } else {
                    self.c.viewing = Some(m.clone());
                    self.fetch(ui.ctx(), &id, Then::View);
                }
            }
            r.on_hover_text(tr(if kind == "video" {
                "点一下播放，右键或长按有更多操作"
            } else {
                "点一下查看，右键或长按有更多操作"
            }))
        } else {
            let text = format!(
                "📎  {}  ·  {}",
                if name.is_empty() {
                    tr("文件")
                } else {
                    name.clone()
                },
                human(size)
            );
            let r = ui.add(
                egui::Button::new(th::text(text, 13.5, fg))
                    .frame(false)
                    .sense(egui::Sense::click_and_drag()),
            );
            if r.clicked() {
                // whatever it is (video, sound, picture in any format), open it the right way
                self.c.video_msg = Some(m.clone());
                self.c.viewing = Some(m.clone());
                self.fetch(ui.ctx(), &id, Then::Auto(file_name(&name, &kind, &id)));
            }
            r.on_hover_text(tr("点一下打开，右键或长按有更多操作"))
        };
        // right click, or hold the button down for half a second: the menu
        if resp.secondary_clicked() {
            self.c.menu = Some((
                m.clone(),
                resp.interact_pointer_pos().unwrap_or(resp.rect.center()),
            ));
        }
        if resp.is_pointer_button_down_on() {
            match &self.c.hold {
                Some((k, t)) if *k == key => {
                    if t.elapsed().as_millis() >= 550 {
                        self.c.menu = Some((m.clone(), resp.rect.center()));
                        self.c.hold =
                            Some((key, Instant::now() + std::time::Duration::from_secs(3600)));
                    }
                }
                _ => self.c.hold = Some((key, Instant::now())),
            }
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(100));
        } else if self
            .c
            .hold
            .as_ref()
            .map(|(k, _)| *k == key)
            .unwrap_or(false)
        {
            self.c.hold = None;
        }
        true
    }

    fn attachment_menu(&mut self, ctx: &egui::Context) {
        let Some((m, at)) = self.c.menu.clone() else {
            return;
        };
        let Some((id, name, kind, size)) = m.file.clone() else {
            self.c.menu = None;
            return;
        };
        let kind = self.kind_of(&id, &name, &kind, size);
        let mut close = false;
        let area = egui::Area::new(egui::Id::new("attach-menu"))
            .order(egui::Order::Tooltip)
            .fixed_pos(at)
            .constrain(true)
            .show(ctx, |ui| {
                th::menu_card(ui, |ui| {
                    if m.peer.starts_with(groups::PREFIX) && self.group_msg_menu(ui, &m) {
                        close = true;
                    }
                    if ui.button(tr("下载")).clicked() {
                        self.fetch(ctx, &id, Then::Download(file_name(&name, &kind, &id)));
                        close = true;
                    }
                    if ui.button(tr("另存为…")).clicked() {
                        self.fetch(ctx, &id, Then::SaveAs(file_name(&name, &kind, &id)));
                        close = true;
                    }
                    if kind == "image"
                        && !self.favorites.iter().any(|f| f.id == id)
                        && ui.button(tr("收藏为表情")).clicked()
                    {
                        let info = FileInfo {
                            id: id.clone(),
                            name: name.clone(),
                            kind: kind.clone(),
                            size,
                            ..Default::default()
                        };
                        self.favorite(&info);
                        close = true;
                    }
                    if !matches!(kind.as_str(), "image" | "video")
                        && voice_seconds(&name).is_none()
                        && ui.button(tr("打开")).clicked()
                    {
                        self.c.video_msg = Some(m.clone());
                        self.c.viewing = Some(m.clone());
                        self.fetch(ctx, &id, Then::Auto(file_name(&name, &kind, &id)));
                        close = true;
                    }
                    if valid_id(&id) && m.state == 0 && ui.button(tr("转发给分机…")).clicked()
                    {
                        self.c.forward = Some((m.clone(), String::new()));
                        close = true;
                    }
                    ui.add_space(4.0);
                    if th::danger_button(ui, &tr("删除")).clicked() {
                        self.messages
                            .retain(|x| !(x.at == m.at && x.file == m.file && x.peer == m.peer));
                        self.messages_dirty = true;
                        close = true;
                    }
                });
            });
        let clicked_out = ctx.input(|i| i.pointer.any_pressed())
            && !area
                .response
                .rect
                .contains(ctx.input(|i| i.pointer.interact_pos().unwrap_or(Pos2::ZERO)));
        if close || clicked_out || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            if close || self.c.hold.is_none() {
                self.c.menu = None;
            }
        }
    }

    fn player_ui(&mut self, ctx: &egui::Context) {
        let Some(p) = self.c.player.as_mut() else {
            return;
        };
        let (close, system, menu) = p.ui(ctx);
        if let (Some(at), Some(m)) = (menu, p.msg.clone()) {
            self.c.menu = Some((m, at));
        }
        if system {
            let path = p.path.clone();
            super::ui::open_folder(ctx, &path);
        }
        if close || system {
            self.c.player = None;
        }
    }

    fn viewer_ui(&mut self, ctx: &egui::Context) {
        let Some(v) = self.c.viewer.as_mut() else {
            return;
        };
        let screen = ctx.screen_rect();
        let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape)) && self.c.menu.is_none();
        let mut menu_at = None;
        let viewing = self.c.viewing.clone();
        egui::Area::new(egui::Id::new("viewer"))
            .order(egui::Order::Foreground)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let (rect, r) =
                    ui.allocate_exact_size(screen.size(), egui::Sense::click_and_drag());
                ui.painter()
                    .rect_filled(rect, 0.0, Color32::from_black_alpha(235));
                let s = v.tex.size_vec2();
                let fit = (rect.width() / s.x).min(rect.height() / s.y).min(1.0);
                if r.hovered() {
                    let scroll = ui.input(|i| i.smooth_scroll_delta.y);
                    if scroll != 0.0 {
                        v.zoom = (v.zoom * (1.0 + scroll / 300.0)).clamp(1.0, 8.0);
                    }
                }
                if r.dragged() && !r.long_touched() {
                    v.pan += r.drag_delta();
                }
                // right click, or hold the picture: the same menu as on the message
                if r.secondary_clicked() || r.long_touched() {
                    if let Some(m) = viewing.clone() {
                        menu_at = Some((m, r.interact_pointer_pos().unwrap_or(rect.center())));
                    }
                }
                if r.double_clicked() {
                    v.zoom = if v.zoom > 1.5 { 1.0 } else { 2.5 };
                    v.pan = Vec2::ZERO;
                } else if r.clicked() {
                    close = true;
                }
                let size = s * fit * v.zoom;
                let img = Rect::from_center_size(rect.center() + v.pan, size);
                ui.painter().image(
                    v.tex.id(),
                    img,
                    Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                    Color32::WHITE,
                );
                ui.painter().text(
                    rect.center_bottom() - Vec2::new(0.0, 24.0),
                    Align2::CENTER_CENTER,
                    tr("滚轮缩放 · 拖动移动 · 双击放大 · 右键或长按有更多操作 · 点一下或按 Esc 关闭"),
                    egui::FontId::proportional(13.0),
                    Color32::from_white_alpha(170),
                );
            });
        if let Some(m) = menu_at {
            self.c.menu = Some(m);
        } else if close && self.c.menu.is_none() {
            self.c.viewer = None;
            self.c.viewing = None;
        }
    }

    // ------------------------------------------------------------ sending attachments

    /// Everything a background thread needs to upload and send a file to `target` (a number or a group).
    pub(super) fn uploader(&mut self, target: &str) -> Option<Uploader> {
        let base = self.file_base.clone()?;
        self.x.msg_seq += 1;
        Some(Uploader {
            base,
            user: self.user.clone(),
            pass: self.pass.clone(),
            sent: self.c.sent_slot.clone(),
            done: self.c.up_done.clone(),
            me: self.me(),
            target: target.to_string(),
        })
    }

    /// Upload in the background, keep a local copy, show it and send it.
    pub(super) fn upload_and_send(
        &mut self,
        target: String,
        name: String,
        bytes: Vec<u8>,
        kind: &str,
    ) {
        let Some(up) = self.uploader(&target) else {
            self.note(tr("当前账户暂不支持文件短信"));
            return;
        };
        let kind = kind.to_string();
        std::thread::spawn(move || up.run(&name, &bytes, &kind));
    }

    // ------------------------------------------------------------ voice messages

    pub(super) fn start_voice(&mut self) {
        if self.in_call {
            self.note(tr("通话中不能录制语音"));
            return;
        }
        let samples: Arc<Mutex<Vec<i16>>> = Arc::new(Mutex::new(Vec::new()));
        let s2 = samples.clone();
        let max = (crate::media::VOICE_RATE as u64 * VOICE_MAX) as usize;
        match crate::media::capture(self.audio_in.as_deref(), move |chunk| {
            let mut v = s2.lock().unwrap();
            if v.len() < max {
                v.extend(chunk);
            }
        }) {
            Some(stream) => {
                self.c.playing = None;
                self.c.voice = Some(VoiceRec {
                    _stream: stream,
                    samples,
                    started: Instant::now(),
                });
            }
            None => self.note(tr("麦克风无法使用")),
        }
    }

    pub(super) fn finish_voice(&mut self, send: bool) {
        let Some(v) = self.c.voice.take() else {
            return;
        };
        drop(v._stream);
        if !send {
            return;
        }
        let samples = v.samples.lock().unwrap().clone();
        let rate = crate::media::VOICE_RATE;
        if samples.len() < rate as usize {
            self.note(tr("说话时间太短"));
            return;
        }
        let secs = ((samples.len() as f32 / rate as f32).round() as u64).max(1);
        let name = format!("voice-{}-{secs}s.wav", records::unix_now());
        let target = self.sms_to.clone();
        self.upload_and_send(target, name, wav(&samples, rate), "audio");
    }

    /// The recording bar (instead of the text box while recording).
    pub(super) fn voice_bar(&mut self, ui: &mut egui::Ui) -> bool {
        let Some(v) = &self.c.voice else {
            return false;
        };
        let s = v.started.elapsed().as_secs();
        ui.horizontal(|ui| {
            if th::soft(ui, &tr("取消"), th::LIGHT, th::SECOND).clicked() {
                self.finish_voice(false);
            }
            ui.add_space(12.0);
            ui.label(th::strong(
                format!("● {}  {}:{:02} / 1:00", tr("正在录音"), s / 60, s % 60),
                15.0,
                th::RED,
            ));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if th::primary(ui, &tr("发送"), true, 80.0).clicked() {
                    self.finish_voice(true);
                }
            });
        });
        true
    }

    // ------------------------------------------------------------ Enter key

    /// Whether Enter sends (setting “回车键发送消息”): then Shift+Enter makes a new line; otherwise Enter makes
    /// a new line and Ctrl+Enter sends. Consumed before the text box sees it.
    pub(super) fn enter_sends_now(&mut self, ui: &egui::Ui, id: egui::Id) -> bool {
        if !ui.memory(|m| m.has_focus(id)) {
            return false;
        }
        if self.x.prefs.enter_sends {
            ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Enter))
        } else {
            ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Enter))
        }
    }

    // ------------------------------------------------------------ groups (server doc 群组短信)

    fn save_groups(&self) {
        groups::save(&self.c.groups);
    }

    /// `create=admin`: only the server's administrators make groups.
    pub(super) fn may_create_group(&self) -> bool {
        groups::extension(&self.me())
            && self.x.registered
            && self.c.caps.as_ref().map(|c| c.create_all).unwrap_or(false)
    }

    /// `X-LineFacet-Groups` from the REGISTER 200: remember it, then catch up (`list`).
    pub(super) fn on_groups_caps(&mut self, h: Option<String>) {
        // groups are for SIP extensions only: an account on an outside number gets no group entry
        self.c.caps = groups::caps(h.as_deref()).filter(|_| groups::extension(&self.me()));
        if self.c.caps.is_some() {
            self.group_sync(None);
        }
    }

    /// Newer information from the server replaces what we have (a smaller rev is older).
    fn put_info(&mut self, info: &serde_json::Value) -> Option<String> {
        let g = Group::from_info(info)?;
        let id = g.id.clone();
        match self.c.groups.iter_mut().find(|x| x.id == id) {
            Some(x) => {
                x.merge(g);
            }
            None => self.c.groups.push(g),
        }
        self.save_groups();
        Some(id)
    }

    fn group_mut(&mut self, gid: &str) -> Option<&mut Group> {
        self.c.groups.iter_mut().find(|g| g.id == gid)
    }

    /// One action to sip:groups@server; the answer comes to `on_group_answer` with `then`.
    fn group_op(&mut self, op: &str, params: serde_json::Value, then: GroupThen) {
        if self.c.caps.is_none() {
            self.note(groups::error_text("Groups Disabled"));
            return;
        }
        self.x.msg_seq += 1;
        let tag = format!("gr{}", self.x.msg_seq);
        let body = groups::request(op, params);
        self.c.pending.insert(tag.clone(), then);
        self.send(Command::Group { body, tag });
    }

    /// Whether `n` is one of the server's extensions (server doc 群组短信 §1, op=number; works without the
    /// file service and with groups off). None until the answer is here (the question goes out once).
    pub(super) fn peer_extension(&mut self, n: &str) -> Option<Option<bool>> {
        if self.c.asking_number.contains(n) {
            return None;
        }
        if let Some(v) = self.c.number_kinds.get(n) {
            return Some(*v);
        }
        if !self.x.registered || n.is_empty() || n.len() > 64 {
            return None;
        }
        self.c.asking_number.insert(n.to_string());
        self.x.msg_seq += 1;
        let tag = format!("gr{}", self.x.msg_seq);
        self.c
            .pending
            .insert(tag.clone(), GroupThen::Number(n.to_string()));
        self.send(Command::Group {
            body: groups::request("number", serde_json::json!({ "number": n })),
            tag,
        });
        None
    }

    /// A change from the group menu (rename, notice, add, remove, leave, transfer, admin, mute, settings,
    /// nick, quiet, dissolve); the server checks who may do it.
    pub(super) fn group_change(&mut self, gid: &str, op: &str, mut params: serde_json::Value) {
        params["group"] = serde_json::json!(gid);
        self.group_op(
            op,
            params,
            GroupThen::Op {
                gid: gid.to_string(),
                op: op.to_string(),
            },
        );
    }

    /// After signing in: every group, page by page; then the messages we do not have yet.
    fn group_sync(&mut self, after: Option<String>) {
        let params = match &after {
            Some(a) => serde_json::json!({ "after": a }),
            None => serde_json::json!({}),
        };
        self.group_op("list", params, GroupThen::List);
    }

    fn group_history(&mut self, gid: &str, after: u64) {
        if self.c.fetching_history.contains(gid) {
            return;
        }
        self.c.fetching_history.insert(gid.to_string());
        self.group_op(
            "history",
            serde_json::json!({"group": gid, "after": after, "limit": 200}),
            GroupThen::History(gid.to_string()),
        );
    }

    /// The answer to one of our actions.
    pub(super) fn on_group_answer(&mut self, tag: &str, code: u16, body: &str) {
        let Some(then) = self.c.pending.remove(tag) else {
            return;
        };
        let res = groups::answer(code, body);
        if let Ok(v) = &res {
            if let Some(info) = v.get("group").filter(|g| g.is_object()) {
                self.put_info(info);
            }
        }
        match then {
            GroupThen::Create => match res {
                Ok(v) => {
                    if let Some(id) = v
                        .get("group")
                        .and_then(|g| g.get("id"))
                        .and_then(|i| i.as_str())
                    {
                        self.open_chat(&format!("{}{id}", groups::PREFIX));
                    }
                }
                Err(e) => self.note(e),
            },
            GroupThen::Op { gid, op } => match res {
                Ok(_) => {
                    if op == "info" {
                        return;
                    }
                    if op == "leave" || op == "dissolve" {
                        if let Some(g) = self.group_mut(&gid) {
                            g.member = op != "leave" && g.member;
                            g.dissolved |= op == "dissolve";
                        }
                        self.save_groups();
                    }
                    self.note(tr("已完成"));
                }
                Err(e) => {
                    self.group_failed(&gid, code, body);
                    self.note(e);
                }
            },
            GroupThen::Send {
                key,
                body: sent,
                tries,
            } => match res {
                Ok(v) => {
                    let seq = v.get("seq").and_then(|x| x.as_u64()).unwrap_or(0);
                    let time = v.get("time").and_then(|x| x.as_u64()).unwrap_or(0);
                    let id = v
                        .get("id")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .to_string();
                    let mut gid = String::new();
                    if let Some(m) = self.messages.iter_mut().rev().find(|m| m.tag == key) {
                        m.state = 0;
                        m.tag.clear();
                        m.note.clear();
                        m.seq = seq;
                        m.mid = id;
                        if time > 1_500_000_000 {
                            m.at = time;
                        }
                        gid = m.peer.trim_start_matches(groups::PREFIX).to_string();
                        self.messages_dirty = true;
                    }
                    if let Some(g) = self.group_mut(&gid) {
                        // our own message is not sent back to this device: it counts as had
                        if seq == g.last_seq + 1 {
                            g.last_seq = seq;
                        }
                    }
                }
                Err(_) if code == 408 && tries == 0 => {
                    // no answer: the same client_id again, the server keeps only one copy
                    self.x.msg_seq += 1;
                    let tag = format!("gr{}", self.x.msg_seq);
                    self.c.pending.insert(
                        tag.clone(),
                        GroupThen::Send {
                            key,
                            body: sent.clone(),
                            tries: 1,
                        },
                    );
                    self.send(Command::Group { body: sent, tag });
                }
                Err(e) => {
                    let gid = sent_group(&sent);
                    self.group_failed(&gid, code, body);
                    if let Some(m) = self.messages.iter_mut().rev().find(|m| m.tag == key) {
                        m.state = 2;
                        m.note = e;
                        self.messages_dirty = true;
                    }
                }
            },
            GroupThen::List => match res {
                Ok(v) => {
                    let list = v
                        .get("groups")
                        .and_then(|g| g.as_array())
                        .cloned()
                        .unwrap_or_default();
                    let mut last = None;
                    for info in &list {
                        if let Some(id) = self.put_info(info) {
                            last = Some(id.clone());
                            let Some(g) = self.c.groups.iter().find(|g| g.id == id).cloned() else {
                                continue;
                            };
                            if g.member && g.seq > g.last_seq {
                                let from = g.last_seq.max(g.first.saturating_sub(1));
                                self.group_history(&id, from);
                            }
                        }
                    }
                    if v.get("more").and_then(|m| m.as_bool()).unwrap_or(false) && last.is_some() {
                        self.group_sync(last);
                    }
                }
                Err(e) => self
                    .file_log
                    .lock()
                    .unwrap()
                    .push(format!("{}{e}", tr("群组同步失败："))),
            },
            GroupThen::History(gid) => {
                self.c.fetching_history.remove(&gid);
                match res {
                    Ok(v) => {
                        let list = v
                            .get("messages")
                            .and_then(|m| m.as_array())
                            .cloned()
                            .unwrap_or_default();
                        let mut top = 0;
                        for m in &list {
                            if let Some(m) = groups::parse_value(m) {
                                top = top.max(m.seq);
                                self.group_in(m, true);
                            }
                        }
                        self.c.gaps.remove(&gid);
                        if v.get("more").and_then(|m| m.as_bool()).unwrap_or(false) && top > 0 {
                            self.group_history(&gid, top);
                        }
                    }
                    Err(e) => {
                        self.group_failed(&gid, code, body);
                        self.file_log
                            .lock()
                            .unwrap()
                            .push(format!("{}{e}", tr("群组消息补取失败：")));
                    }
                }
            }
            GroupThen::Reads { gid, seq } => match res {
                Ok(v) => {
                    let list = |k: &str| -> Vec<String> {
                        v.get(k)
                            .and_then(|a| a.as_array())
                            .map(|a| {
                                a.iter()
                                    .filter_map(|x| x.as_str().map(String::from))
                                    .collect()
                            })
                            .unwrap_or_default()
                    };
                    let _ = seq;
                    self.c.dialog = Some(GroupDialog::Reads {
                        gid,
                        read: list("read"),
                        unread: list("unread"),
                    });
                }
                Err(e) => self.note(e),
            },
            GroupThen::Quiet => {}
            GroupThen::Number(n) => {
                self.c.asking_number.remove(&n);
                let kind = res
                    .ok()
                    .and_then(|v| v.get("extension").and_then(|x| x.as_bool()));
                self.c.number_kinds.insert(n, kind);
            }
        }
    }

    /// 410: dissolved; Not A Member: we are out; 415: the server has no groups any more.
    fn group_failed(&mut self, gid: &str, code: u16, body: &str) {
        let e = serde_json::from_str::<serde_json::Value>(body)
            .ok()
            .and_then(|v| v.get("error").and_then(|x| x.as_str()).map(String::from))
            .unwrap_or_default();
        if code == 415 {
            self.c.caps = None;
        }
        if let Some(g) = self.group_mut(gid) {
            if code == 410 {
                g.dissolved = true;
            }
            if e == "Not A Member" {
                g.member = false;
            }
        }
        self.save_groups();
    }

    /// A group message from the server (from sip:group-<id>@server): answered 200 already.
    pub(super) fn on_group(&mut self, from: String, body: String, _sent: bool, _at: Option<u64>) {
        let Some(m) = groups::parse(&body) else {
            return;
        };
        if !from.is_empty() && from != m.group {
            return; // only the group itself sends its messages
        }
        self.group_in(m, false);
    }

    fn group_msg_at(&self, gid: &str, seq: u64) -> Option<usize> {
        let peer = format!("{}{gid}", groups::PREFIX);
        self.messages
            .iter()
            .rposition(|x| x.peer == peer && x.seq == seq && seq > 0)
    }

    /// Recalled: the content and our copy of the file go, "已撤回" stays.
    fn recall_local(&mut self, gid: &str, seq: u64) {
        let Some(i) = self.group_msg_at(gid, seq) else {
            return;
        };
        let m = &mut self.messages[i];
        if let Some((id, ..)) = m.file.take() {
            if let Some(p) = local_file(&id) {
                let _ = std::fs::remove_file(p);
            }
            self.previews.remove(&id);
        }
        m.recalled = true;
        m.text = tr("[已撤回]");
        m.reply.clear();
        self.messages_dirty = true;
    }

    /// A message of a group: from a member, from another of our devices (from = us), or from `history`.
    fn group_in(&mut self, m: groups::Incoming, old: bool) {
        let me = self.me();
        let gid = m.group.clone();
        if let Some(info) = &m.info {
            self.put_info(info);
        } else if !self.c.groups.iter().any(|g| g.id == gid) {
            // a group we have not heard of: show it at once, ask for its information
            let mut g = Group::from_info(
                &serde_json::json!({"id": gid, "name": m.group_name, "rev": -1, "me": {}}),
            )
            .unwrap_or_default();
            g.rev = -1;
            self.c.groups.push(g);
            self.group_change(&gid, "info", serde_json::json!({}));
        }
        if m.kind == "event" && m.event == "recalled" {
            self.recall_local(&gid, m.event_seq);
        }
        if m.kind == "event" && m.event == "dissolved" {
            if let Some(g) = self.group_mut(&gid) {
                g.dissolved = true;
            }
        }
        if m.kind == "event"
            && ["removed", "left"].contains(&m.event.as_str())
            && m.event_members.contains(&me)
        {
            if let Some(g) = self.group_mut(&gid) {
                g.member = false;
            }
        }
        if self.group_msg_at(&gid, m.seq).is_some() {
            return; // already here (group + seq)
        }
        let g = self
            .c
            .groups
            .iter()
            .find(|g| g.id == gid)
            .cloned()
            .unwrap_or_default();
        if !old && g.last_seq > 0 && m.seq > g.last_seq + 1 {
            // a missing seq: fetch it if it does not come within 3 s
            self.c.gaps.entry(gid.clone()).or_insert((
                Instant::now() + std::time::Duration::from_secs(3),
                g.last_seq,
            ));
        }
        let peer = format!("{}{gid}", groups::PREFIX);
        let mine = m.from == me;
        let (text, reply, who) = {
            // the contact name, else the group nickname, else the name the server sent, else the number
            let label = |n: &str| -> String {
                if n == me {
                    return tr("你");
                }
                self.name_of(n)
                    .or_else(|| Some(g.nick(n)).filter(|x| !x.is_empty()))
                    .or_else(|| Some(m.name.clone()).filter(|x| !x.is_empty() && n == m.from))
                    .unwrap_or_else(|| n.to_string())
            };
            let text = if m.recalled {
                tr("[已撤回]")
            } else {
                match m.kind.as_str() {
                    "text" => m.text.clone(),
                    "file" => {
                        if m.text.is_empty() {
                            m.file
                                .as_ref()
                                .map(|f| {
                                    if m.voice {
                                        tr("[语音]")
                                    } else {
                                        kind_label(&f.1, &f.2)
                                    }
                                })
                                .unwrap_or_default()
                        } else {
                            m.text.clone()
                        }
                    }
                    _ => groups::event_text(&m, label),
                }
            };
            let reply = m
                .reply
                .as_ref()
                .map(|(_, from, name, t)| {
                    let l = label(from);
                    let who = if (l == *from || from.is_empty()) && !name.is_empty() {
                        name.clone()
                    } else {
                        l
                    };
                    format!("{who}：{t}")
                })
                .unwrap_or_default();
            let who = label(&m.from);
            (text, reply, who)
        };
        if m.kind == "event" && text.is_empty() {
            self.save_groups();
            return; // a change this version does not know: only the information counts
        }
        let mention = !mine && m.mentions(&me);
        // fetched later (missed while off): unread unless read on another of our devices
        let read = mine
            || m.recalled
            || m.kind == "event"
            || (old && m.seq <= g.read)
            || (self.page == Page::Sms && self.chat_peer == peer);
        let at = if m.time > 1_500_000_000 && m.time < 4_000_000_000 {
            m.time
        } else {
            records::unix_now()
        };
        self.messages.push(Msg {
            peer: peer.clone(),
            me: mine,
            at,
            text: text.clone(),
            file: if m.recalled { None } else { m.file.clone() },
            read,
            from: m.from.clone(),
            mention,
            event: m.kind == "event",
            mid: m.id.clone(),
            seq: m.seq,
            reply,
            recalled: m.recalled,
            voice: m.voice,
            ..Default::default()
        });
        self.messages_dirty = true;
        if let Some(x) = self.group_mut(&gid) {
            x.last_seq = x.last_seq.max(m.seq);
        }
        self.save_groups();
        let quiet = m.quiet || g.quiet;
        if !mine && !old && (!quiet || mention) {
            self.note(format!(
                "{}{} · {who}: {text}",
                if mention {
                    tr("[有人@我] ")
                } else {
                    String::new()
                },
                g.title()
            ));
            self.sms_arrived(&peer, &text);
        }
    }

    /// Every frame: gaps that did not fill in 3 s are fetched; what we read is told to the server.
    fn group_upkeep(&mut self) {
        let due: Vec<(String, u64)> = self
            .c
            .gaps
            .iter()
            .filter(|(_, (t, _))| Instant::now() >= *t)
            .map(|(g, (_, a))| (g.clone(), *a))
            .collect();
        for (g, after) in due {
            self.c.gaps.remove(&g);
            self.group_history(&g, after);
        }
        if self.page == Page::Sms {
            if let Some(gid) = self
                .chat_peer
                .strip_prefix(groups::PREFIX)
                .map(String::from)
            {
                let peer = self.chat_peer.clone();
                let top = self
                    .messages
                    .iter()
                    .filter(|m| m.peer == peer && !m.me)
                    .map(|m| m.seq)
                    .max()
                    .unwrap_or(0);
                if top > self.c.read_sent.get(&gid).copied().unwrap_or(0) {
                    self.c.read_sent.insert(gid.clone(), top);
                    self.group_op(
                        "read",
                        serde_json::json!({"group": gid, "seq": top}),
                        GroupThen::Quiet,
                    );
                }
            }
        }
    }

    /// Text to a group: shown at once, the server's seq and time filled in from its answer.
    pub(super) fn send_group_text(&mut self, peer: &str, text: &str) {
        let Some(g) = self.group_of(peer).cloned() else {
            return;
        };
        if let Err(e) = self.may_write(&g) {
            self.note(e);
            return;
        }
        let limit = self.c.caps.as_ref().map(|c| c.text).unwrap_or(5000);
        if text.chars().count() > limit {
            self.note(format!("{}{limit}{}", tr("群消息最多 "), tr(" 字")));
            return;
        }
        let picked = std::mem::take(&mut self.c.mentions);
        let all = picked.iter().any(|m| m == "all") && g.is_admin(&self.me());
        let mentions: Vec<String> = picked
            .into_iter()
            .filter(|m| m != "all" && text.contains(m.as_str()))
            .collect();
        let reply = self.c.reply.take();
        let mut params =
            serde_json::json!({"group": g.id, "text": text, "client_id": groups::client_id()});
        if !mentions.is_empty() {
            params["mentions"] = serde_json::json!(mentions);
        }
        if all {
            params["all"] = serde_json::json!(true);
        }
        if let Some((seq, _)) = &reply {
            params["reply"] = serde_json::json!(seq);
        }
        self.x.msg_seq += 1;
        let key = format!("gm{}", self.x.msg_seq);
        self.messages.push(Msg {
            peer: peer.to_string(),
            me: true,
            at: records::unix_now(),
            text: text.to_string(),
            read: true,
            tag: key.clone(),
            state: 1,
            from: self.me(),
            reply: reply.map(|r| r.1).unwrap_or_default(),
            ..Default::default()
        });
        self.messages_dirty = true;
        self.group_send(key, params);
    }

    /// A file (or voice message) already uploaded, to a group.
    fn group_send_file(&mut self, peer: &str, key: &str, id: &str, voice: bool) {
        let gid = peer.trim_start_matches(groups::PREFIX);
        let mut params =
            serde_json::json!({"group": gid, "file": id, "client_id": groups::client_id()});
        if voice {
            params["voice"] = serde_json::json!(true);
        }
        self.group_send(key.to_string(), params);
    }

    fn group_send(&mut self, key: String, params: serde_json::Value) {
        let body = groups::request("send", params);
        self.x.msg_seq += 1;
        let tag = format!("gr{}", self.x.msg_seq);
        self.c.pending.insert(
            tag.clone(),
            GroupThen::Send {
                key,
                body: body.clone(),
                tries: 0,
            },
        );
        self.send(Command::Group { body, tag });
    }

    /// 回复 / 撤回 / 查看已读 for a group message (in its right-click menu). True when one was chosen.
    pub(super) fn group_msg_menu(&mut self, ui: &mut egui::Ui, m: &Msg) -> bool {
        let Some(g) = self.group_of(&m.peer).cloned() else {
            return false;
        };
        let mut chosen = false;
        if g.active()
            && m.seq > 0
            && !m.recalled
            && self.may_write(&g).is_ok()
            && ui.button(tr("回复")).clicked()
        {
            self.reply_to(m);
            chosen = true;
        }
        if self.may_recall(m) && ui.button(tr("撤回")).clicked() {
            self.recall_group_msg(m);
            chosen = true;
        }
        if m.me && m.seq > 0 && g.active() && ui.button(tr("查看已读")).clicked() {
            self.show_reads(m);
            chosen = true;
        }
        if chosen {
            ui.close_menu();
        }
        chosen
    }

    /// server doc 文件短信 §3: a file may be sent on to other extensions by the same id (no upload).
    fn forward_dialog(&mut self, ctx: &egui::Context) {
        let Some((m, mut to)) = self.c.forward.take() else {
            return;
        };
        let mut open = true;
        let mut send = false;
        egui::Window::new(tr("转发给分机"))
            .id(egui::Id::new("forward"))
            .collapsible(false)
            .resizable(false)
            .open(&mut open)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                th::field(ui, &tr("分机号"), &mut to, false, "1202");
                if th::primary(ui, &tr("发送"), groups::extension(to.trim()), 120.0).clicked() {
                    send = true;
                }
            });
        if send {
            let Some((id, name, kind, size)) = m.file.clone() else {
                return;
            };
            let target = to.trim().to_string();
            let key = groups::client_id();
            if let Some(p) = local_file(&id) {
                if let Ok(b) = std::fs::read(p) {
                    keep_sent(&key, &b);
                }
            }
            self.messages.push(Msg {
                peer: target.clone(),
                me: true,
                at: records::unix_now(),
                text: m.text.clone(),
                file: Some((id.clone(), name, kind, size)),
                read: true,
                mid: linefacet_engine::call::message_id(&key, self.user.trim()),
                cid: key.clone(),
                tag: key.clone(),
                state: 1,
                voice: m.voice,
                ..Default::default()
            });
            self.messages_dirty = true;
            self.send(Command::SendFile {
                target,
                id,
                tag: key,
                voice: m.voice,
            });
            self.note(tr("已转发"));
        } else if open {
            self.c.forward = Some((m, to));
        }
    }

    /// Whether we may write in this group now.
    pub(super) fn may_write(&self, g: &Group) -> Result<(), String> {
        if g.dissolved {
            return Err(tr("群组已解散，只能查看"));
        }
        if !g.member {
            return Err(tr("你已不在这个群组中"));
        }
        let why = g.silenced(&self.me(), records::unix_now());
        if why.is_empty() {
            Ok(())
        } else {
            Err(why)
        }
    }

    /// 撤回: our own within the server's minutes; owner and administrators also others'.
    pub(super) fn may_recall(&self, m: &Msg) -> bool {
        let Some(g) = self.group_of(&m.peer) else {
            return false;
        };
        if !g.active() || m.seq == 0 || m.recalled || m.event {
            return false;
        }
        let minutes = self.c.caps.as_ref().map(|c| c.recall).unwrap_or(2);
        if m.me {
            // recall=0: no time limit
            minutes <= 0 || records::unix_now().saturating_sub(m.at) < (minutes as u64) * 60
        } else {
            g.is_admin(&self.me())
        }
    }

    pub(super) fn recall_group_msg(&mut self, m: &Msg) {
        let gid = m.peer.trim_start_matches(groups::PREFIX).to_string();
        let seq = m.seq;
        self.recall_local(&gid, seq);
        self.group_op(
            "recall",
            serde_json::json!({"group": gid, "seq": seq}),
            GroupThen::Op {
                gid: gid.clone(),
                op: "recall".into(),
            },
        );
    }

    pub(super) fn show_reads(&mut self, m: &Msg) {
        let gid = m.peer.trim_start_matches(groups::PREFIX).to_string();
        self.group_op(
            "reads",
            serde_json::json!({"group": gid, "seq": m.seq}),
            GroupThen::Reads { gid, seq: m.seq },
        );
    }

    pub(super) fn reply_to(&mut self, m: &Msg) {
        let who = if m.me {
            tr("我")
        } else {
            self.member_label(&m.peer, &m.from)
        };
        let t: String = m.text.chars().take(40).collect();
        self.c.reply = Some((m.seq, format!("{who}：{t}")));
    }

    /// Contact name, else the group nickname, else the number.
    pub(super) fn member_label(&self, peer: &str, n: &str) -> String {
        self.name_of(n)
            .or_else(|| {
                self.group_of(peer)
                    .map(|g| g.nick(n))
                    .filter(|x| !x.is_empty())
            })
            .unwrap_or_else(|| n.to_string())
    }

    fn create_group(&mut self, name: &str, members: &str) {
        let me = self.me();
        let list = groups::split_numbers(members);
        let bad: Vec<&String> = list.iter().filter(|n| !groups::extension(n)).collect();
        if !bad.is_empty() {
            self.note(format!(
                "{}{}",
                tr("外线号码不能加入群聊："),
                bad.iter()
                    .map(|s| s.as_str())
                    .collect::<Vec<_>>()
                    .join("、")
            ));
            return;
        }
        let others: Vec<String> = list.into_iter().filter(|m| *m != me).collect();
        if others.is_empty() {
            self.note(tr("请至少选择一位群成员"));
            return;
        }
        self.group_op(
            "create",
            serde_json::json!({"name": name.trim(), "members": others}),
            GroupThen::Create,
        );
    }

    /// The group window: create, menu, add, rename, notice, nickname, settings, member actions, reads.
    fn group_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut d) = self.c.dialog.take() else {
            return;
        };
        let mut open = true;
        let mut keep = true;
        let me = self.me();
        let now = records::unix_now();
        let title_of = |gid: &str| -> String {
            self.c
                .groups
                .iter()
                .find(|g| g.id == gid)
                .map(|g| g.title())
                .unwrap_or_else(|| tr("群聊"))
        };
        let title = match &d {
            GroupDialog::Create { .. } => tr("新建群组"),
            GroupDialog::Reads { .. } => tr("消息已读情况"),
            GroupDialog::Menu(id) | GroupDialog::Text(id, ..) | GroupDialog::Member(id, _) => {
                title_of(id)
            }
        };
        let mut ops: Vec<(String, String, serde_json::Value)> = Vec::new();
        let mut create: Option<(String, String)> = None;
        let mut next: Option<GroupDialog> = None;
        let mut forget: Option<String> = None;
        let mut chat: Option<String> = None;
        egui::Window::new(title)
            .id(egui::Id::new("group-dialog"))
            .collapsible(false)
            .resizable(false)
            .open(&mut open)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .default_width(380.0)
            .show(ctx, |ui| match &mut d {
                GroupDialog::Create { name, members } => {
                    th::field(ui, &tr("群名（可不填）"), name, false, "");
                    th::field(ui, &tr("成员分机号，用逗号分开"), members, false, "1202, 1203");
                    let picks: Vec<(String, String)> = self
                        .contacts
                        .iter()
                        .flat_map(|c| {
                            c.numbers
                                .iter()
                                .filter(|n| groups::extension(n.trim()))
                                .map(move |n| (c.name.clone(), n.trim().to_string()))
                        })
                        .collect();
                    if !picks.is_empty() {
                        ui.label(th::text(tr("从联系人选择："), 12.0, th::SECOND));
                        egui::ScrollArea::vertical().max_height(140.0).show(ui, |ui| {
                            for (n, num) in picks {
                                let mut list = groups::split_numbers(members);
                                let mut on = list.contains(&num);
                                if ui.checkbox(&mut on, format!("{n}  {num}")).changed() {
                                    if on {
                                        list.push(num.clone());
                                    } else {
                                        list.retain(|x| *x != num);
                                    }
                                    *members = list.join(", ");
                                }
                            }
                        });
                    }
                    ui.label(th::text(tr("群组只限本服务器的分机，外线号码不能加入。"), 12.0, th::SECOND));
                    ui.label(th::text(tr(ARCHIVE), 12.0, th::SECOND));
                    if th::primary(ui, &tr("创建"), !members.trim().is_empty(), 120.0).clicked() {
                        create = Some((name.clone(), members.clone()));
                        keep = false;
                    }
                }
                GroupDialog::Menu(id) => {
                    let Some(g) = self.c.groups.iter().find(|x| x.id == *id).cloned() else {
                        keep = false;
                        return;
                    };
                    let (own, adm) = (g.active() && g.is_owner(&me), g.active() && g.is_admin(&me));
                    ui.label(th::strong(format!("{}（{}）", tr("群成员"), g.members.len()), 14.0, th::INK));
                    egui::ScrollArea::vertical().max_height(200.0).show(ui, |ui| {
                        for m in &g.members {
                            let mut name = self.name_of(&m.number).unwrap_or_default();
                            if name.is_empty() {
                                name = m.name.clone();
                            }
                            let mut line = if name.is_empty() {
                                m.number.clone()
                            } else {
                                format!("{name}（{}）", m.number)
                            };
                            if g.is_owner(&m.number) {
                                line.push_str(&tr("  · 群主"));
                            } else if g.is_admin(&m.number) {
                                line.push_str(&tr("  · 管理员"));
                            }
                            if g.is_muted(&m.number, now) {
                                line.push_str(&tr("  · 禁言"));
                            }
                            if m.number == me {
                                line.push_str(&tr("  · 我"));
                            }
                            if ui
                                .add(egui::Button::new(th::text(line, 13.5, th::INK)).frame(false))
                                .on_hover_text(tr("点一下查看可做的操作"))
                                .clicked()
                            {
                                next = Some(GroupDialog::Member(g.id.clone(), m.number.clone()));
                            }
                        }
                    });
                    ui.separator();
                    ui.label(th::strong(tr("群公告"), 14.0, th::INK));
                    ui.label(th::text(
                        if g.notice.is_empty() { tr("还没有群公告") } else { g.notice.clone() },
                        13.0,
                        th::SECOND,
                    ));
                    ui.separator();
                    ui.horizontal_wrapped(|ui| {
                        if g.may_invite(&me) && ui.button(tr("添加成员")).clicked() {
                            next = Some(GroupDialog::Text(g.id.clone(), "add".into(), String::new()));
                        }
                        if adm && ui.button(tr("修改群名")).clicked() {
                            next = Some(GroupDialog::Text(g.id.clone(), "rename".into(), g.name.clone()));
                        }
                        if adm && ui.button(tr("编辑群公告")).clicked() {
                            next = Some(GroupDialog::Text(g.id.clone(), "notice".into(), g.notice.clone()));
                        }
                        if g.active() && ui.button(tr("我在本群的昵称")).clicked() {
                            next = Some(GroupDialog::Text(g.id.clone(), "nick".into(), g.nick(&me)));
                        }
                        if g.active()
                            && ui
                                .button(if g.quiet { tr("关闭消息免打扰") } else { tr("消息免打扰") })
                                .clicked()
                        {
                            ops.push((g.id.clone(), "quiet".into(), serde_json::json!({"on": !g.quiet})));
                        }
                        if adm
                            && ui
                                .button(if g.mute_all { tr("解除全员禁言") } else { tr("全员禁言") })
                                .clicked()
                        {
                            let minutes = if g.mute_all { 0 } else { -1 };
                            ops.push((g.id.clone(), "mute".into(), serde_json::json!({"minutes": minutes})));
                        }
                        if g.active() && ui.button(tr("退出群聊")).clicked() {
                            ops.push((g.id.clone(), "leave".into(), serde_json::json!({})));
                            keep = false;
                        }
                        if own && ui.button(tr("解散群组")).clicked() {
                            ops.push((g.id.clone(), "dissolve".into(), serde_json::json!({})));
                            keep = false;
                        }
                        if !g.active() && ui.button(tr("删除这个群聊")).clicked() {
                            forget = Some(g.id.clone());
                            keep = false;
                        }
                    });
                    if adm {
                        ui.separator();
                        ui.label(th::strong(tr("群设置"), 14.0, th::INK));
                        let mut only_admins = g.invite_admins;
                        if ui.checkbox(&mut only_admins, tr("只有群主和管理员可以邀请成员")).changed() {
                            ops.push((
                                g.id.clone(),
                                "settings".into(),
                                serde_json::json!({"invite": if only_admins { "admins" } else { "all" }, "history": g.history}),
                            ));
                        }
                        let mut history = g.history;
                        if ui.checkbox(&mut history, tr("新成员可以看到加入前的消息")).changed() {
                            ops.push((
                                g.id.clone(),
                                "settings".into(),
                                serde_json::json!({"invite": if g.invite_admins { "admins" } else { "all" }, "history": history}),
                            ));
                        }
                    }
                    ui.add_space(6.0);
                    ui.label(th::text(tr(ARCHIVE), 11.5, th::SECOND));
                }
                GroupDialog::Member(id, n) => {
                    let Some(g) = self.c.groups.iter().find(|x| x.id == *id).cloned() else {
                        keep = false;
                        return;
                    };
                    let (own, adm) = (g.active() && g.is_owner(&me), g.active() && g.is_admin(&me));
                    let label = self.member_label(&format!("{}{}", groups::PREFIX, g.id), n);
                    ui.label(th::strong(format!("{label}（{n}）"), 15.0, th::INK));
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        if *n != me && ui.button(tr("发短信")).clicked() {
                            chat = Some(n.clone());
                            keep = false;
                        }
                        if *n == me && g.active() && ui.button(tr("我在本群的昵称")).clicked() {
                            next = Some(GroupDialog::Text(g.id.clone(), "nick".into(), g.nick(&me)));
                        }
                        let they_admin = g.is_admin(n);
                        if own && *n != me && ui.button(if they_admin { tr("取消管理员") } else { tr("设为管理员") }).clicked() {
                            ops.push((g.id.clone(), "admin".into(), serde_json::json!({"member": n, "on": !they_admin})));
                        }
                        if adm && *n != me && (own || !they_admin) {
                            if g.is_muted(n, now) {
                                if ui.button(tr("解除禁言")).clicked() {
                                    ops.push((g.id.clone(), "mute".into(), serde_json::json!({"member": n, "minutes": 0})));
                                }
                            } else {
                                for (l, m) in [(tr("禁言 10 分钟"), 10), (tr("禁言 1 小时"), 60), (tr("禁言 1 天"), 1440), (tr("一直禁言"), -1)] {
                                    if ui.button(l).clicked() {
                                        ops.push((g.id.clone(), "mute".into(), serde_json::json!({"member": n, "minutes": m})));
                                    }
                                }
                            }
                            if ui.button(tr("移出群组")).clicked() {
                                ops.push((g.id.clone(), "remove".into(), serde_json::json!({"members": [n]})));
                                next = Some(GroupDialog::Menu(g.id.clone()));
                            }
                        }
                        if own && *n != me && ui.button(tr("转让群主给 TA")).clicked() {
                            ops.push((g.id.clone(), "transfer".into(), serde_json::json!({"to": n})));
                            next = Some(GroupDialog::Menu(g.id.clone()));
                        }
                    });
                    ui.add_space(6.0);
                    if ui.button(tr("返回")).clicked() {
                        next = Some(GroupDialog::Menu(g.id.clone()));
                    }
                }
                GroupDialog::Text(id, op, text) => {
                    let (label, button) = match op.as_str() {
                        "add" => (tr("分机号，用逗号分开"), tr("添加")),
                        "rename" => (tr("群名"), tr("保存")),
                        "notice" => (tr("群公告（留空为清除）"), tr("发布")),
                        _ => (tr("我在本群的昵称"), tr("保存")),
                    };
                    if op == "notice" {
                        ui.label(th::text(&label, 12.0, th::SECOND));
                        ui.add(egui::TextEdit::multiline(text).desired_rows(4).desired_width(f32::INFINITY));
                    } else {
                        th::field(ui, &label, text, false, "");
                    }
                    ui.horizontal(|ui| {
                        if th::primary(ui, &button, op != "add" || !text.trim().is_empty(), 120.0).clicked() {
                            let params = match op.as_str() {
                                "add" => {
                                    let list = groups::split_numbers(text);
                                    if let Some(b) = list.iter().find(|n| !groups::extension(n)) {
                                        ops.push((String::new(), format!("!{}{b}", tr("外线号码不能加入群聊：")), serde_json::json!({})));
                                        return;
                                    }
                                    serde_json::json!({"members": list})
                                }
                                "notice" => serde_json::json!({"text": text.trim()}),
                                _ => serde_json::json!({"name": text.trim()}),
                            };
                            ops.push((id.clone(), op.clone(), params));
                            next = Some(GroupDialog::Menu(id.clone()));
                        }
                        if ui.button(tr("返回")).clicked() {
                            next = Some(GroupDialog::Menu(id.clone()));
                        }
                    });
                }
                GroupDialog::Reads { gid, read, unread, .. } => {
                    let peer = format!("{}{gid}", groups::PREFIX);
                    ui.label(th::strong(format!("{}（{}）", tr("已读"), read.len()), 14.0, th::INK));
                    for n in read.iter() {
                        ui.label(th::text(format!("  {}", self.member_label(&peer, n)), 13.0, th::INK));
                    }
                    ui.add_space(6.0);
                    ui.label(th::strong(format!("{}（{}）", tr("未读"), unread.len()), 14.0, th::INK));
                    for n in unread.iter() {
                        ui.label(th::text(format!("  {}", self.member_label(&peer, n)), 13.0, th::SECOND));
                    }
                }
            });
        for (gid, op, params) in ops {
            if let Some(msg) = op.strip_prefix('!') {
                self.note(msg.to_string());
                next = None;
                keep = true;
                continue;
            }
            self.group_change(&gid, &op, params);
        }
        if let Some((name, members)) = create {
            self.create_group(&name, &members);
        }
        if let Some(gid) = forget {
            let peer = format!("{}{gid}", groups::PREFIX);
            self.c.groups.retain(|x| x.id != gid);
            self.save_groups();
            self.messages.retain(|m| m.peer != peer);
            self.messages_dirty = true;
            self.chat_peer.clear();
        }
        if let Some(n) = chat {
            self.open_chat(&n);
        }
        if let Some(n) = next {
            self.c.dialog = Some(n);
        } else if open && keep {
            self.c.dialog = Some(d);
        }
    }

    pub(super) fn open_group_create(&mut self) {
        self.open_group_create_with("");
    }

    /// 新建群组, with the extension of the current private chat already in the member list.
    pub(super) fn open_group_create_with(&mut self, member: &str) {
        if !self.may_create_group() {
            self.note(tr("只有管理员可以新建群组"));
            return;
        }
        self.c.dialog = Some(GroupDialog::Create {
            name: String::new(),
            members: member.to_string(),
        });
    }

    pub(super) fn open_group_menu(&mut self, peer: &str) {
        if let Some(id) = peer.strip_prefix(groups::PREFIX) {
            self.c.dialog = Some(GroupDialog::Menu(id.to_string()));
        }
    }

    /// After typing @ in a group: who to mention (owner and administrators may mention everyone).
    fn mention_picker(&mut self, ctx: &egui::Context) {
        if !self.c.pick_mention {
            return;
        }
        let Some(g) = self.group_of(&self.chat_peer.clone()).cloned() else {
            self.c.pick_mention = false;
            return;
        };
        let me = self.me();
        let mut chosen: Option<String> = None;
        let mut open = true;
        egui::Window::new(tr("选择要提醒的人"))
            .id(egui::Id::new("mention"))
            .collapsible(false)
            .resizable(false)
            .open(&mut open)
            .anchor(Align2::CENTER_BOTTOM, [0.0, -160.0])
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .max_height(260.0)
                    .show(ui, |ui| {
                        if g.is_admin(&me) && ui.button(tr("所有人")).clicked() {
                            chosen = Some("all".into());
                        }
                        for m in g.members.iter().filter(|m| m.number != me) {
                            let name = self.member_label(&self.chat_peer, &m.number);
                            let label = if name == m.number {
                                name
                            } else {
                                format!("{name}（{}）", m.number)
                            };
                            if ui.button(label).clicked() {
                                chosen = Some(m.number.clone());
                            }
                        }
                    });
            });
        if let Some(c) = chosen {
            let put = if c == "all" {
                format!("{} ", tr("所有人"))
            } else {
                format!("{c} ")
            };
            self.sms_text.push_str(&put);
            if !self.c.mentions.contains(&c) {
                self.c.mentions.push(c);
            }
            self.c.pick_mention = false;
        } else if !open {
            self.c.pick_mention = false;
        }
    }

    /// Uploads that finished: send the file message (to a number or a group), or mark the bubble failed.
    fn uploads_done(&mut self) {
        let done: Vec<UpDone> = std::mem::take(&mut *self.c.up_done.lock().unwrap());
        for d in done {
            let Some(i) = self.messages.iter().rposition(|m| m.tag == d.tag) else {
                continue;
            };
            match d.result {
                Ok((id, kind, size)) => {
                    let me = self.user.trim().to_string();
                    let m = &mut self.messages[i];
                    if let (Some(local), true) = (local_file(&d.tag), valid_id(&id)) {
                        if local_file(&id).is_none() {
                            let _ = std::fs::copy(&local, sent_dir().join(&id));
                        }
                    }
                    if let Some(f) = m.file.as_mut() {
                        f.0 = id.clone();
                        if !kind.is_empty() {
                            f.2 = kind;
                        }
                        if size > 0 {
                            f.3 = size;
                        }
                    }
                    m.note.clear();
                    if m.cid.is_empty() && !m.peer.starts_with(groups::PREFIX) {
                        // the tag is the file message's Call-ID
                        m.cid = m.tag.clone();
                        m.mid = linefacet_engine::call::message_id(&m.cid, &me);
                    }
                    let (peer, voice, key) = (m.peer.clone(), m.voice, m.tag.clone());
                    self.messages_dirty = true;
                    if peer.starts_with(groups::PREFIX) {
                        self.group_send_file(&peer, &key, &id, voice);
                    } else {
                        self.send(Command::SendFile {
                            target: peer,
                            id,
                            tag: key,
                            voice,
                        });
                    }
                }
                Err(e) => {
                    let m = &mut self.messages[i];
                    m.state = 2;
                    m.note = format!("{}{e}", tr("上传失败："));
                    self.messages_dirty = true;
                }
            }
        }
    }

    /// 重新发送 for an attachment: upload again from our copy when the upload failed, else the message again.
    pub(super) fn resend_attachment(&mut self, m: &Msg) {
        let Some((id, name, kind, _)) = m.file.clone() else {
            return;
        };
        let Some(i) = self.messages.iter().position(|x| x == m) else {
            return;
        };
        let upload_failed = m.note.starts_with(&tr("上传失败："));
        let key = groups::client_id();
        {
            let x = &mut self.messages[i];
            x.state = 1;
            x.tag = key.clone();
            x.note = if upload_failed {
                tr("正在上传")
            } else {
                String::new()
            };
        }
        self.messages_dirty = true;
        if !upload_failed {
            // uploaded already: only the message failed
            self.c.up_done.lock().unwrap().push(UpDone {
                tag: key,
                result: Ok((id, String::new(), 0)),
            });
            return;
        }
        let Some(up) = self.uploader(&m.peer) else {
            self.note(tr("当前账户暂不支持文件短信"));
            return;
        };
        let Some(bytes) = local_file(&id).and_then(|p| std::fs::read(p).ok()) else {
            self.messages[i].state = 2;
            self.messages[i].note = tr("本机已没有这个附件，请重新选择");
            return;
        };
        keep_sent(&key, &bytes);
        std::thread::spawn(move || up.upload(&key, &name, &bytes, &kind));
    }
}

/// The group of a `send` body (for marking it dissolved or left on failure).
fn sent_group(body: &str) -> String {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v.get("group").and_then(|g| g.as_str()).map(String::from))
        .unwrap_or_default()
}

pub const ARCHIVE: &str = "群组消息和成员变动都会保存在服务器上（服务端存档）。";

/// An upload that finished: (server id, kind, size) or why not.
pub struct UpDone {
    pub tag: String,
    pub result: Result<(String, String, u64), String>,
}

/// Uploads in the background (that is also the server's audit copy). The message shows first, with our own
/// copy as its preview and "正在上传" (server doc 文件短信 §4); when the upload is done the app sends the file
/// message, to one number or to a group.
pub struct Uploader {
    base: String,
    user: String,
    pass: String,
    sent: Arc<Mutex<Vec<Msg>>>,
    done: Arc<Mutex<Vec<UpDone>>>,
    me: String,
    target: String,
}

impl Uploader {
    pub fn client(&self) -> FileClient {
        let mut c = FileClient::new(self.base.clone(), self.user.clone(), self.pass.clone());
        c.login();
        c
    }

    /// Show the attachment at once (our copy as preview), then upload it.
    pub fn run(&self, name: &str, bytes: &[u8], kind: &str) {
        let voice = voice_seconds(name).is_some();
        let tag = self.show(name, bytes, kind, voice);
        self.upload(&tag, name, bytes, kind);
    }

    fn show(&self, name: &str, bytes: &[u8], kind: &str, voice: bool) -> String {
        let tag = groups::client_id();
        keep_sent(&tag, bytes);
        self.sent.lock().unwrap().push(Msg {
            peer: self.target.clone(),
            me: true,
            at: records::unix_now(),
            text: if voice {
                tr("[语音]")
            } else {
                kind_label(name, kind)
            },
            file: Some((
                tag.clone(),
                name.to_string(),
                kind.to_string(),
                bytes.len() as u64,
            )),
            read: true,
            tag: tag.clone(),
            state: 1,
            note: tr("正在上传"),
            from: self.me.clone(),
            voice,
            ..Default::default()
        });
        tag
    }

    pub fn upload(&self, tag: &str, name: &str, bytes: &[u8], _kind: &str) {
        let mut c = self.client();
        let result = c
            .upload(name, bytes)
            .map(|info| (info.id, info.kind, bytes.len() as u64))
            .map_err(|e| e.to_string());
        self.done.lock().unwrap().push(UpDone {
            tag: tag.to_string(),
            result,
        });
    }

    /// A file already on the server (a favorite sticker still in its original state): show and send by id.
    pub fn announce(&self, file: (String, String, String, u64)) {
        let tag = groups::client_id();
        if let Some(p) = local_file(&file.0) {
            if let Ok(b) = std::fs::read(p) {
                keep_sent(&tag, &b);
            }
        }
        self.sent.lock().unwrap().push(Msg {
            peer: self.target.clone(),
            me: true,
            at: records::unix_now(),
            text: kind_label(&file.1, &file.2),
            file: Some((tag.clone(), file.1.clone(), file.2.clone(), file.3)),
            read: true,
            tag: tag.clone(),
            state: 1,
            from: self.me.clone(),
            ..Default::default()
        });
        self.done.lock().unwrap().push(UpDone {
            tag,
            result: Ok((file.0, file.2, file.3)),
        });
    }
}

fn human(n: u64) -> String {
    if n >= 1 << 20 {
        format!("{:.1} MB", n as f64 / (1 << 20) as f64)
    } else {
        format!("{} KB", (n / 1024).max(1))
    }
}

fn file_name(name: &str, kind: &str, id: &str) -> String {
    if !name.is_empty() {
        return name.to_string();
    }
    let ext = match kind {
        "image" => "jpg",
        "video" => "mp4",
        "audio" => "m4a",
        _ => "bin",
    };
    format!("{}.{ext}", &id[..8.min(id.len())])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voice_names_and_wav() {
        assert_eq!(voice_seconds("voice-1798645017-12s.wav"), Some(12));
        assert_eq!(voice_seconds("voice-1-3s.m4a"), Some(3));
        assert_eq!(voice_seconds("a.wav"), None);
        let w = wav(&[0, 1000, -1000], 8000);
        let p = crate::tones::wav(&w).unwrap();
        assert_eq!((p.rate, p.samples.len()), (8000, 3));
    }
}

impl App {
    /// LineFacet is in front: not minimised and not in the tray (reads are reported only then).
    pub(super) fn foreground(&self, ctx: &egui::Context) -> bool {
        !self.e.in_tray && !ctx.input(|i| i.viewport().minimized.unwrap_or(false))
    }

    /// Every few seconds (docs/server/未读已读与离线消息.md): tell the server what has been read here
    /// (at most 500 ids a time; what it did not take goes again), and send again messages the server never
    /// answered, with their own Call-ID: at once after signing in, then every minute.
    pub(super) fn receipts_and_retries(&mut self) {
        let now = records::unix_now();
        if self.worker.is_none() || !self.x.registered {
            self.c.outbox_now = true;
            return;
        }
        if self.c.receipts_at + 2 <= now {
            self.c.receipts_at = now;
            if self.c.status_ok && self.c.read_batches.is_empty() {
                let ids: Vec<String> = self
                    .messages
                    .iter_mut()
                    .filter(|m| {
                        !m.me
                            && m.read
                            && !m.receipt
                            && m.mid.len() == 32
                            && !m.peer.starts_with(crate::groups::PREFIX)
                    })
                    .take(500)
                    .map(|m| {
                        m.receipt = true;
                        m.mid.clone()
                    })
                    .collect();
                if !ids.is_empty() {
                    self.messages_dirty = true;
                    let tag = format!("read:{}", crate::groups::client_id());
                    self.c.read_batches.insert(tag.clone(), ids.clone());
                    self.send(Command::Status {
                        body: serde_json::json!({"op": "read", "ids": ids}).to_string(),
                        tag,
                    });
                }
            }
        }
        if self.c.outbox_now || self.c.outbox_at + 60 <= now {
            self.c.outbox_now = false;
            self.c.outbox_at = now;
            let mut out = Vec::new();
            for m in self
                .messages
                .iter_mut()
                .filter(|m| m.me && m.state == 3 && !m.cid.is_empty() && m.tag.is_empty())
            {
                m.tag = m.cid.clone();
                out.push((
                    m.peer.clone(),
                    m.text.clone(),
                    m.file.clone(),
                    m.voice,
                    m.cid.clone(),
                ));
            }
            for (peer, text, file, voice, cid) in out {
                match file {
                    Some((id, ..)) => self.send(Command::SendFile {
                        target: peer,
                        id,
                        tag: cid,
                        voice,
                    }),
                    None => self.send(Command::Sms {
                        target: peer,
                        text,
                        tag: cid,
                    }),
                }
            }
        }
    }
}
