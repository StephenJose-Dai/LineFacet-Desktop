//! The rest of the phone's features on the computer: contact pictures and institution badges, choosing
//! several records to delete, merging contacts with the same name, folding the call screen away while a
//! call goes on (with voice bars), keeping LineFacet online when the window is closed and starting it with
//! the computer, the daily Bing picture behind calls, storage use and clearing, the log (export, clear),
//! choosing message recipients from the contacts, and the author / device card of the About page.

use super::*;
use crate::theme::{self as th};
use egui::{Align, Align2, Color32, Layout, Pos2, Rect, Vec2};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::Instant;

#[derive(Default)]
pub struct ExtrasX {
    /// the tray icon (closing the window keeps LineFacet running there)
    pub tray: Option<crate::tray::Tray>,
    /// the ✕ question is open: (remember the choice)
    pub close_ask: Option<bool>,
    /// the window is closed to the tray
    pub in_tray: bool,
    pub ip_checked: Option<std::time::Instant>,
    faces: RefCell<HashMap<String, Option<egui::TextureHandle>>>,
    /// Which list is in "choose" mode (0 calls, 1 messages, 2 contacts) and what is chosen.
    pub managing: Option<u8>,
    pub chosen: HashSet<String>,
    pub delete_now: Option<HashSet<String>>,
    /// A new contact whose name is already saved: (the new one, index of the old one).
    pub merge: Option<(Contact, usize)>,
    /// The call screen is folded away; the call goes on.
    pub call_hidden: bool,
    backdrop: Arc<Mutex<Option<(usize, usize, Vec<u8>)>>>,
    backdrop_tex: Option<egui::TextureHandle>,
    backdrop_asked: bool,
    details: Arc<Mutex<Option<crate::device::Details>>>,
    details_asked: bool,
    storage: Option<(Instant, [u64; 4])>,
    qr: Vec<egui::TextureHandle>,
    pub pick_to: bool,
    pub start_hidden_done: bool,
    /// Holding 0 on the keypad already wrote +.
    pub plus_done: bool,
    autostart: Option<bool>,
}

pub(super) fn avatars_dir() -> PathBuf {
    let d = crate::paths::data_dir().join("avatars");
    let _ = std::fs::create_dir_all(&d);
    d
}

pub fn log_file() -> PathBuf {
    let d = crate::paths::data_dir().join("logs");
    let _ = std::fs::create_dir_all(&d);
    d.join("linefacet.log")
}

/// One line for the log file (kept to about 1 MB, the older half dropped).
pub fn log_line(line: &str) {
    use std::io::Write;
    let p = log_file();
    if p.metadata().map(|m| m.len() > 1 << 20).unwrap_or(false) {
        if let Ok(t) = std::fs::read_to_string(&p) {
            let keep: String = t.chars().skip(t.chars().count() / 2).collect();
            let _ = std::fs::write(&p, keep);
        }
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&p)
    {
        let _ = writeln!(
            f,
            "{} {line}",
            crate::records::stamp(crate::records::unix_now())
        );
    }
}

fn dir_size(p: &std::path::Path) -> u64 {
    let Ok(rd) = std::fs::read_dir(p) else {
        return p.metadata().map(|m| m.len()).unwrap_or(0);
    };
    rd.flatten()
        .map(|e| {
            let p = e.path();
            if p.is_dir() {
                dir_size(&p)
            } else {
                e.metadata().map(|m| m.len()).unwrap_or(0)
            }
        })
        .sum()
}

pub fn human(n: u64) -> String {
    if n >= 1 << 30 {
        format!("{:.1} GB", n as f64 / (1u64 << 30) as f64)
    } else if n >= 1 << 20 {
        format!("{:.1} MB", n as f64 / (1u64 << 20) as f64)
    } else {
        format!("{} KB", (n / 1024).max(if n > 0 { 1 } else { 0 }))
    }
}

// ---------------------------------------------------------------- start with the computer

#[cfg(windows)]
fn quiet(c: &mut std::process::Command) -> &mut std::process::Command {
    use std::os::windows::process::CommandExt;
    c.creation_flags(0x0800_0000)
}
#[cfg(not(windows))]
fn quiet(c: &mut std::process::Command) -> &mut std::process::Command {
    c
}

fn autostart_file() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("autostart").join("linefacet.desktop"))
}

pub fn autostart_on() -> bool {
    if cfg!(windows) {
        quiet(std::process::Command::new("reg").args([
            "query",
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
            "/v",
            "LineFacet",
        ]))
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
    } else {
        autostart_file().map(|p| p.is_file()).unwrap_or(false)
    }
}

pub fn set_autostart(on: bool) -> bool {
    let exe = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    if cfg!(windows) {
        let key = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
        let mut c = std::process::Command::new("reg");
        if on {
            c.args([
                "add",
                key,
                "/v",
                "LineFacet",
                "/t",
                "REG_SZ",
                "/d",
                &format!("\"{exe}\" --minimized"),
                "/f",
            ]);
        } else {
            c.args(["delete", key, "/v", "LineFacet", "/f"]);
        }
        quiet(&mut c)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    } else {
        let Some(p) = autostart_file() else {
            return false;
        };
        if on {
            let _ = std::fs::create_dir_all(p.parent().unwrap_or(std::path::Path::new(".")));
            std::fs::write(
                &p,
                format!("[Desktop Entry]\nType=Application\nName=LineFacet\nExec=\"{exe}\" --minimized\nIcon=linefacet\nX-GNOME-Autostart-enabled=true\n"),
            )
            .is_ok()
        } else {
            std::fs::remove_file(&p).is_ok() || !p.exists()
        }
    }
}

impl App {
    // ------------------------------------------------------------ pictures

    fn photo_tex(&self, ctx: &egui::Context, file: &str) -> Option<egui::TextureHandle> {
        if file.is_empty() || file.contains(['/', '\\']) {
            return None;
        }
        let mut faces = self.e.faces.borrow_mut();
        if let Some(t) = faces.get(file) {
            return t.clone();
        }
        let tex = std::fs::read(avatars_dir().join(file))
            .ok()
            .and_then(|b| crate::mediaprep::decode_rgba_max(&b, 256))
            .map(|(w, h, rgba)| {
                ctx.load_texture(
                    format!("face-{file}"),
                    egui::ColorImage::from_rgba_unmultiplied([w, h], &rgba),
                    egui::TextureOptions::LINEAR,
                )
            });
        faces.insert(file.to_string(), tex.clone());
        tex
    }

    fn round_picture(ui: &mut egui::Ui, tex: &egui::TextureHandle, d: f32) {
        ui.add(
            egui::Image::new(egui::load::SizedTexture::new(tex.id(), Vec2::splat(d)))
                .rounding(d / 2.0),
        );
    }

    fn badge(ui: &mut egui::Ui, text: &str, color: u32, d: f32) {
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(d), egui::Sense::hover());
        let c = Color32::from_rgb((color >> 16) as u8, (color >> 8) as u8, color as u8);
        ui.painter().circle_filled(rect.center(), d / 2.0, c);
        ui.painter().text(
            rect.center(),
            Align2::CENTER_CENTER,
            text,
            egui::FontId::proportional(d * 0.42),
            Color32::WHITE,
        );
    }

    /// The picture for a number: the contact's photo, a group, an institution's badge, or the first letter.
    pub(super) fn face(&self, ui: &mut egui::Ui, peer: &str, label: &str, d: f32) {
        if peer.starts_with(crate::groups::PREFIX) {
            th::avatar(ui, "群", d);
            return;
        }
        let n = peer.trim();
        if let Some(c) = self
            .contacts
            .iter()
            .find(|c| c.numbers.iter().any(|x| x.trim() == n))
        {
            if let Some(t) = self.photo_tex(ui.ctx(), &c.photo) {
                Self::round_picture(ui, &t, d);
                return;
            }
        } else if let Some(b) = crate::brands::find(n) {
            Self::badge(ui, b.text, b.color, d);
            return;
        }
        th::avatar(ui, label, d);
    }

    pub(super) fn face_contact(&self, ui: &mut egui::Ui, c: &Contact, d: f32) {
        match self.photo_tex(ui.ctx(), &c.photo) {
            Some(t) => Self::round_picture(ui, &t, d),
            None => th::avatar(ui, if c.name.is_empty() { "?" } else { &c.name }, d),
        }
    }

    /// Choose a picture for a contact: cut to a square from the middle, 256×256, kept in data/avatars.
    pub(super) fn pick_photo(&mut self) -> Option<String> {
        let p = rfd::FileDialog::new()
            .add_filter(&tr("图片"), &["jpg", "jpeg", "png", "webp", "bmp", "gif"])
            .pick_file()?;
        let img = std::fs::read(&p)
            .ok()
            .and_then(|b| image::load_from_memory(&b).ok());
        let Some(img) = img else {
            self.note(tr("无法识别这张图片"));
            return None;
        };
        let side = img.width().min(img.height());
        let square = img
            .crop_imm(
                (img.width() - side) / 2,
                (img.height() - side) / 2,
                side,
                side,
            )
            .thumbnail(256, 256);
        let mut r = [0u8; 8];
        let _ = getrandom::getrandom(&mut r);
        let name = format!(
            "{}.png",
            r.iter().map(|x| format!("{x:02x}")).collect::<String>()
        );
        if square
            .save_with_format(avatars_dir().join(&name), image::ImageFormat::Png)
            .is_err()
        {
            self.note(tr("无法保存头像"));
            return None;
        }
        Some(name)
    }

    // ------------------------------------------------------------ choosing several records

    pub(super) fn manage_button(&mut self, ui: &mut egui::Ui, list: u8) {
        let on = self.e.managing == Some(list);
        if th::soft(
            ui,
            &tr(if on { "完成" } else { "管理" }),
            th::LIGHT,
            th::ACCENT,
        )
        .on_hover_text(tr("选择多条后一起删除"))
        .clicked()
        {
            self.e.managing = if on { None } else { Some(list) };
            self.e.chosen.clear();
        }
    }

    pub(super) fn select_box(&mut self, ui: &mut egui::Ui, key: &str) {
        let mut on = self.e.chosen.contains(key);
        if ui.checkbox(&mut on, "").changed() {
            if on {
                self.e.chosen.insert(key.to_string());
            } else {
                self.e.chosen.remove(key);
            }
        }
    }

    pub(super) fn select_bar(&mut self, ui: &mut egui::Ui, keys: Vec<String>) {
        ui.horizontal(|ui| {
            let all = !keys.is_empty() && keys.iter().all(|k| self.e.chosen.contains(k));
            if th::soft(
                ui,
                &tr(if all { "取消全选" } else { "全选" }),
                th::LIGHT,
                th::ACCENT,
            )
            .clicked()
            {
                if all {
                    self.e.chosen.clear();
                } else {
                    self.e.chosen = keys.iter().cloned().collect();
                }
            }
            let n = self.e.chosen.len();
            ui.label(th::text(
                format!("{}{n}{}", tr("已选 "), tr(" 项")),
                12.5,
                th::SECOND,
            ));
            if n > 0 && th::soft(ui, &tr("删除所选"), th::LIGHT, th::RED).clicked() {
                self.e.delete_now = Some(std::mem::take(&mut self.e.chosen));
            }
        });
        ui.label(th::text(
            tr("只删除这台电脑上的内容，服务端不受影响。删除后无法恢复。"),
            11.5,
            th::SECOND,
        ));
    }

    /// Every frame: merge prompt, folded call bar, first-frame minimise, window close.
    /// Close the window; LineFacet stays online in the tray. Windows hides the window (no taskbar button);
    /// on Linux it is minimised, because the desktop may not show a tray icon at all.
    pub(super) fn to_tray(&mut self, ctx: &egui::Context) {
        self.e.in_tray = true;
        #[cfg(windows)]
        {
            let _ = ctx;
            crate::tray::hide_window(&format!("LineFacet {}", env!("CARGO_PKG_VERSION")));
        }
        #[cfg(not(windows))]
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
        self.note(tr("LineFacet 在托盘里保持在线，来电和短信照常提醒"));
    }

    /// Quit LineFacet completely (signs out first, like 更多 › 退出).
    pub(super) fn quit_app(&mut self, ctx: &egui::Context) {
        self.x.quitting = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    fn show_again(&mut self, ctx: &egui::Context) {
        self.e.in_tray = false;
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    }

    fn tray_action(&mut self, ctx: &egui::Context, a: crate::tray::Action) {
        use crate::tray::Action;
        match a {
            Action::Quit => {
                self.show_again(ctx);
                self.quit_app(ctx);
            }
            other => {
                self.show_again(ctx);
                if self.screen == Screen::Ready {
                    match other {
                        Action::Dial => self.page = Page::Dial,
                        Action::Calls => self.page = Page::Calls,
                        Action::Messages => self.page = Page::Sms,
                        Action::Contacts => self.page = Page::Contacts,
                        Action::Settings => self.page = Page::Settings,
                        _ => {}
                    }
                }
            }
        }
    }

    /// The ✕ question: 退出软件 or 关闭窗口 (stay in the tray), with "remember my choice".
    fn close_dialog(&mut self, ctx: &egui::Context) {
        let Some(mut remember) = self.e.close_ask else {
            return;
        };
        let mut choice: Option<&str> = None;
        let mut open = true;
        // dim the window behind the question
        let screen = ctx.screen_rect();
        egui::Area::new(egui::Id::new("close-ask-dim"))
            .order(egui::Order::Foreground)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let (r, _) = ui.allocate_exact_size(screen.size(), egui::Sense::click());
                ui.painter()
                    .rect_filled(r, 0.0, Color32::from_black_alpha(90));
            });
        egui::Area::new(egui::Id::new("close-ask-card"))
            .order(egui::Order::Foreground)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                egui::Frame::none()
                    .fill(Color32::WHITE)
                    .rounding(20.0)
                    .shadow(egui::epaint::Shadow {
                        offset: egui::vec2(0.0, 8.0),
                        blur: 28.0,
                        spread: 0.0,
                        color: Color32::from_black_alpha(70),
                    })
                    .inner_margin(egui::Margin::same(22.0))
                    .show(ui, |ui| {
                        ui.set_width(320.0);
                        ui.label(th::strong(tr("关闭 LineFacet"), 18.0, th::INK));
                        ui.add_space(6.0);
                        ui.label(th::text(
                            tr("关闭窗口后，LineFacet 仍在托盘里保持在线，来电和短信照常提醒；退出软件后就收不到了。"),
                            13.0,
                            th::SECOND,
                        ));
                        ui.add_space(14.0);
                        let w = ui.available_width();
                        if ui
                            .add_sized([w, 40.0], egui::Button::new(th::text(tr("关闭窗口（托盘保持在线）"), 14.5, Color32::WHITE)).fill(th::ACCENT).rounding(20.0))
                            .clicked()
                        {
                            choice = Some("tray");
                        }
                        ui.add_space(8.0);
                        if ui
                            .add_sized([w, 40.0], egui::Button::new(th::text(tr("退出软件"), 14.5, th::RED)).fill(Color32::from_rgb(0xff, 0xec, 0xee)).rounding(20.0))
                            .clicked()
                        {
                            choice = Some("quit");
                        }
                        ui.add_space(8.0);
                        if ui
                            .add_sized([w, 36.0], egui::Button::new(th::text(tr("取消"), 14.0, th::SECOND)).fill(Color32::from_rgb(0xf1, 0xf2, 0xfa)).rounding(18.0))
                            .clicked()
                        {
                            open = false;
                        }
                        ui.add_space(10.0);
                        ui.checkbox(&mut remember, tr("记住我的选择（可在 设置 › 后台运行 里更改）"));
                    });
            });
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            open = false;
        }
        match choice {
            Some(c) => {
                self.e.close_ask = None;
                if remember {
                    self.x.prefs.close_action = c.into();
                    self.x.prefs.save();
                }
                if c == "quit" {
                    self.quit_app(ctx);
                } else {
                    self.to_tray(ctx);
                }
            }
            None if !open => self.e.close_ask = None,
            None => self.e.close_ask = Some(remember),
        }
    }

    pub(super) fn extras_frame(&mut self, ctx: &egui::Context) {
        // "another device is in a call": register again every 30 s so the banner goes when that call is over
        if self.x.other_call.is_some()
            && !self.in_call
            && self
                .x
                .other_checked
                .map(|t| t.elapsed().as_secs() >= 30)
                .unwrap_or(true)
        {
            self.x.other_checked = Some(std::time::Instant::now());
            self.send(Command::Register);
        }
        if !self.e.start_hidden_done {
            self.e.start_hidden_done = true;
            if std::env::args().any(|a| a == "--minimized") {
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
            }
        }
        let title = format!("LineFacet {}", env!("CARGO_PKG_VERSION"));
        if self.e.tray.is_none() {
            self.e.tray = Some(crate::tray::Tray::start(ctx, title.clone()));
        }
        #[cfg(windows)]
        if let Some(t) = &self.e.tray {
            crate::tray::menu_viewport(ctx, t, title.clone());
        }
        // what the tray menu shows: extension, address, online, missed calls, unread messages
        if let Some(t) = &self.e.tray {
            let (missed, unread) = (self.missed_count(), self.unread_count());
            let mut i = t.info.lock().unwrap();
            i.extension = if self.screen == Screen::Ready {
                self.own()
            } else {
                String::new()
            };
            i.online = self.x.registered && self.screen == Screen::Ready;
            i.status = self.status.clone();
            i.missed = missed;
            i.unread = unread;
            if i.ip.is_empty()
                || self
                    .e
                    .ip_checked
                    .map(|t| t.elapsed().as_secs() > 60)
                    .unwrap_or(true)
            {
                self.e.ip_checked = Some(std::time::Instant::now());
                i.ip = lan_ip(&self.server, self.port.trim().parse().unwrap_or(5060));
            }
        }
        let acts = self.e.tray.as_ref().map(|t| t.take()).unwrap_or_default();
        for a in acts {
            self.tray_action(ctx, a);
        }
        // ✕: ask whether to quit or only close the window (LineFacet stays in the tray), unless remembered
        if ctx.input(|i| i.viewport().close_requested()) && !self.x.quitting {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            match self.x.prefs.close_action.as_str() {
                "quit" => self.quit_app(ctx),
                "tray" => self.to_tray(ctx),
                _ => self.e.close_ask = Some(false),
            }
        }
        self.close_dialog(ctx);
        if !(self.in_call || self.dialing) {
            self.e.call_hidden = false;
        }
        self.merge_dialog(ctx);
        self.recipient_picker(ctx);
        if let Some(img) = self.e.backdrop.lock().unwrap().take() {
            let (w, h, rgba) = img;
            self.e.backdrop_tex = Some(ctx.load_texture(
                "backdrop",
                egui::ColorImage::from_rgba_unmultiplied([w, h], &rgba),
                egui::TextureOptions::LINEAR,
            ));
        }
    }

    fn merge_dialog(&mut self, ctx: &egui::Context) {
        let Some((new, old)) = self.e.merge.clone() else {
            return;
        };
        let mut done = false;
        egui::Window::new(tr("合并联系人"))
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(th::text(
                    format!("{}{}{}", tr("“"), new.name, tr("”已存在，您是否想要合并？")),
                    14.0,
                    th::INK,
                ));
                ui.horizontal(|ui| {
                    if th::primary(ui, &tr("合并"), true, 90.0).clicked() {
                        if let Some(c) = self.contacts.get_mut(old) {
                            for n in &new.numbers {
                                if !c.numbers.contains(n) {
                                    c.numbers.push(n.clone());
                                }
                            }
                            for (a, b) in [
                                (&mut c.company, &new.company),
                                (&mut c.title, &new.title),
                                (&mut c.email, &new.email),
                                (&mut c.address, &new.address),
                                (&mut c.blog, &new.blog),
                                (&mut c.birthday, &new.birthday),
                                (&mut c.note, &new.note),
                                (&mut c.photo, &new.photo),
                            ] {
                                if a.is_empty() {
                                    *a = b.clone();
                                }
                            }
                            self.contact_edit = c.clone();
                        }
                        self.contact_sel = Some(old);
                        done = true;
                    }
                    if th::soft(ui, &tr("不合并，单独保存"), th::LIGHT, th::SECOND).clicked()
                    {
                        self.contacts.push(new.clone());
                        self.contact_sel = Some(self.contacts.len() - 1);
                        self.contact_edit = new.clone();
                        done = true;
                    }
                });
            });
        if done {
            self.save_contacts_synced();
            self.editing = false;
            self.e.merge = None;
        }
    }

    // ------------------------------------------------------------ folded call screen

    /// True when the pages are shown during a call (the call screen folded away).
    pub(super) fn call_folded(&self) -> bool {
        self.e.call_hidden && (self.in_call || self.dialing) && self.incoming.is_none()
    }

    /// The bar above the pages while a call goes on: who, how long, the voice bars, back to the call.
    pub(super) fn call_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("call-bar")
            .show_separator_line(false)
            .frame(egui::Frame::none().inner_margin(egui::Margin::symmetric(16.0, 4.0)))
            .show(ctx, |ui| {
                let r = egui::Frame::none()
                    .fill(th::GREEN)
                    .rounding(18.0)
                    .inner_margin(egui::Margin::symmetric(14.0, 6.0))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            let secs = self
                                .call_started
                                .map(|t| t.elapsed().as_secs())
                                .unwrap_or(0);
                            let who = self.label_of(&self.call_peer.clone());
                            let what = if self.in_call {
                                format!("{} {}", tr("通话中"), super::ui::mmss(secs))
                            } else {
                                tr("呼叫中")
                            };
                            ui.label(th::strong(
                                format!("☎  {who} · {what}"),
                                14.0,
                                Color32::WHITE,
                            ));
                            // voice bars: ours and theirs
                            let (a, b) = self
                                .audio
                                .as_ref()
                                .map(|x| {
                                    (
                                        x.level_in.load(std::sync::atomic::Ordering::Relaxed),
                                        x.level_out.load(std::sync::atomic::Ordering::Relaxed),
                                    )
                                })
                                .unwrap_or((0, 0));
                            let (rect, _) =
                                ui.allocate_exact_size(Vec2::new(90.0, 18.0), egui::Sense::hover());
                            let t = ui.input(|i| i.time) as f32;
                            for i in 0..12 {
                                let lvl = if i < 6 { a } else { b } as f32 / 1000.0;
                                let wobble =
                                    ((t * 9.0 + i as f32 * 1.7).sin() * 0.5 + 0.5) * 0.6 + 0.4;
                                let h = (3.0 + 15.0 * (lvl * 2.5).min(1.0) * wobble).min(18.0);
                                let x = rect.left() + i as f32 * 7.5 + 2.0;
                                let bar = Rect::from_center_size(
                                    Pos2::new(x, rect.center().y),
                                    Vec2::new(4.0, h),
                                );
                                ui.painter().rect_filled(
                                    bar,
                                    2.0,
                                    Color32::from_white_alpha(if i < 6 { 230 } else { 160 }),
                                );
                            }
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.label(th::text(tr("点击返回通话界面"), 12.5, Color32::WHITE));
                            });
                        });
                    })
                    .response
                    .interact(egui::Sense::click());
                if r.clicked() {
                    self.e.call_hidden = false;
                }
            });
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
    }

    /// “收起” on the call screen (top left).
    pub(super) fn fold_button(&mut self, ctx: &egui::Context) {
        if !(self.in_call || self.dialing) || self.incoming.is_some() {
            return;
        }
        egui::Area::new(egui::Id::new("fold-call"))
            .order(egui::Order::Foreground)
            .anchor(Align2::LEFT_TOP, [16.0, 72.0])
            .show(ctx, |ui| {
                if ui
                    .add(
                        egui::Button::new(th::text(tr("‹ 收起"), 14.0, Color32::WHITE))
                            .fill(Color32::from_white_alpha(40))
                            .rounding(16.0),
                    )
                    .on_hover_text(tr("收起通话界面，通话继续"))
                    .clicked()
                {
                    self.e.call_hidden = true;
                }
            });
    }

    // ------------------------------------------------------------ daily picture behind calls

    /// Bing's picture of the day (a different one each call, like the phone), or nothing when turned off.
    pub(super) fn paint_backdrop(&mut self, ui: &egui::Ui, full: Rect) -> bool {
        if self.x.prefs.backdrop != "bing" {
            return false;
        }
        if !self.e.backdrop_asked {
            self.e.backdrop_asked = true;
            let slot = self.e.backdrop.clone();
            let ctx = ui.ctx().clone();
            std::thread::spawn(move || {
                if let Some(img) = bing_picture() {
                    *slot.lock().unwrap() = Some(img);
                    ctx.request_repaint();
                }
            });
        }
        let Some(t) = &self.e.backdrop_tex else {
            return false;
        };
        // cover the screen, keep the proportions
        let s = t.size_vec2();
        let k = (full.width() / s.x).max(full.height() / s.y);
        let shown = Vec2::new(full.width() / (s.x * k), full.height() / (s.y * k));
        let uv = Rect::from_center_size(Pos2::new(0.5, 0.5), shown);
        ui.painter().image(t.id(), full, uv, Color32::WHITE);
        ui.painter()
            .rect_filled(full, 0.0, Color32::from_black_alpha(120));
        true
    }

    /// A new picture for the next call.
    pub(super) fn next_backdrop(&mut self) {
        self.e.backdrop_asked = false;
    }

    // ------------------------------------------------------------ settings cards

    pub(super) fn background_card(&mut self, ui: &mut egui::Ui) {
        th::card(ui, |ui| {
            ui.set_width(ui.available_width());
            th::title(ui, tr("后台运行"));
            ui.label(th::text(tr("点窗口右上角的 × 时"), 12.5, th::INK));
            let mut c = self.x.prefs.close_action.clone();
            ui.horizontal(|ui| {
                ui.radio_value(&mut c, "ask".to_string(), tr("每次询问"));
                ui.radio_value(&mut c, "tray".to_string(), tr("关闭窗口，托盘保持在线"));
                ui.radio_value(&mut c, "quit".to_string(), tr("退出软件"));
            });
            if c != self.x.prefs.close_action {
                self.x.prefs.close_action = c;
                self.x.prefs.save();
            }
            let mut auto = *self.e.autostart.get_or_insert_with(autostart_on);
            if th::toggle(ui, &mut auto, &tr("开机自动启动（启动后最小化）")).changed()
            {
                if !set_autostart(auto) {
                    self.note(tr("无法更改开机启动设置"));
                }
                self.e.autostart = Some(autostart_on());
            }
            ui.add_space(6.0);
            th::title(ui, tr("通话背景"));
            let mut b = self.x.prefs.backdrop.clone();
            ui.horizontal(|ui| {
                ui.radio_value(&mut b, "bing".to_string(), tr("必应每日图片"));
                ui.radio_value(&mut b, "none".to_string(), tr("不使用图片"));
            });
            ui.label(th::text(
                tr("来电和通话时显示必应每日图片，每次更换。每张约 0.5 MB。"),
                11.5,
                th::SECOND,
            ));
            if b != self.x.prefs.backdrop {
                self.x.prefs.backdrop = b;
                self.x.prefs.save();
                self.e.backdrop_tex = None;
                self.e.backdrop_asked = false;
            }
        });
    }

    pub(super) fn storage_card(&mut self, ui: &mut egui::Ui) {
        let fresh = self
            .e
            .storage
            .as_ref()
            .map(|(t, _)| t.elapsed().as_secs() < 10)
            .unwrap_or(false);
        if !fresh {
            let data = crate::paths::data_dir();
            let rec = dir_size(&crate::paths::sub("recordings"));
            let cache = dir_size(&data.join("originals"))
                + dir_size(&data.join("open"))
                + dir_size(&data.join("backdrops"));
            let logs = dir_size(&data.join("logs"));
            let records = [
                "messages.json",
                "calls.json",
                "contacts.json",
                "groups.json",
            ]
            .iter()
            .map(|f| dir_size(&data.join(f)))
            .sum::<u64>()
                + dir_size(&data.join("sent"))
                + dir_size(&data.join("avatars"));
            self.e.storage = Some((Instant::now(), [rec, records, cache, logs]));
        }
        let [rec, records, cache, logs] =
            self.e.storage.as_ref().map(|(_, v)| *v).unwrap_or_default();
        th::card(ui, |ui| {
            ui.set_width(ui.available_width());
            th::title(ui, tr("存储空间"));
            for (k, v) in [
                ("录音", rec),
                ("通话和短信记录", records),
                ("缓存", cache),
                ("日志", logs),
            ] {
                ui.horizontal(|ui| {
                    ui.label(th::text(tr(k), 13.0, th::INK));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(th::text(human(v), 13.0, th::SECOND));
                    });
                });
            }
            if th::soft(ui, &tr("清理缓存和日志"), th::LIGHT, th::ACCENT).clicked() {
                let data = crate::paths::data_dir();
                for d in ["originals", "open", "backdrops", "logs"] {
                    let _ = std::fs::remove_dir_all(data.join(d));
                }
                self.e.storage = None;
                self.e.backdrop_tex = None;
                self.e.backdrop_asked = false;
                self.note(tr("已清理"));
            }
        });
    }

    /// Log buttons: export to a file, clear.
    pub(super) fn log_buttons(&mut self, ui: &mut egui::Ui) {
        if th::soft(ui, &tr("清空"), th::LIGHT, th::SECOND).clicked() {
            self.log.clear();
            let _ = std::fs::remove_file(log_file());
        }
        if th::soft(ui, &tr("导出"), th::LIGHT, th::ACCENT).clicked() {
            if let Some(to) = rfd::FileDialog::new()
                .set_file_name("linefacet-log.txt")
                .save_file()
            {
                let text =
                    std::fs::read_to_string(log_file()).unwrap_or_else(|_| self.log.join("\n"));
                match std::fs::write(&to, text) {
                    Ok(_) => self.note(format!("{}{}", tr("已导出到 "), to.display())),
                    Err(e) => self.note(format!("{}{e}", tr("导出失败："))),
                }
            }
        }
    }

    // ------------------------------------------------------------ recipients from the contacts

    fn recipient_picker(&mut self, ctx: &egui::Context) {
        if !self.e.pick_to {
            return;
        }
        let mut open = true;
        let mut add: Vec<String> = Vec::new();
        egui::Window::new(tr("选择联系人"))
            .id(egui::Id::new("pick-to"))
            .collapsible(false)
            .resizable(false)
            .open(&mut open)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .default_width(320.0)
            .show(ctx, |ui| {
                if self.contacts.is_empty() {
                    ui.label(th::text(tr("还没有联系人"), 13.0, th::SECOND));
                }
                let chosen: Vec<String> = self
                    .sms_to
                    .split([',', '，', ' '])
                    .map(|x| x.trim().to_string())
                    .filter(|x| !x.is_empty())
                    .collect();
                egui::ScrollArea::vertical()
                    .max_height(320.0)
                    .show(ui, |ui| {
                        for c in &self.contacts {
                            for n in &c.numbers {
                                let mut on = chosen.contains(&n.trim().to_string());
                                if ui.checkbox(&mut on, format!("{}  {}", c.name, n)).changed()
                                    && on
                                {
                                    add.push(n.trim().to_string());
                                }
                            }
                        }
                    });
                ui.label(th::text(
                    format!("{}{}{}", tr("一次最多发给 "), 20, tr(" 人")),
                    11.5,
                    th::SECOND,
                ));
            });
        for n in add {
            let mut list: Vec<String> = self
                .sms_to
                .split([',', '，', ' '])
                .map(|x| x.trim().to_string())
                .filter(|x| !x.is_empty())
                .collect();
            if !list.contains(&n) && list.len() < 20 {
                list.push(n);
            }
            self.sms_to = list.join(", ");
        }
        if !open {
            self.e.pick_to = false;
        }
    }

    // ------------------------------------------------------------ About

    pub(super) fn author_card(&mut self, ui: &mut egui::Ui) {
        if self.e.qr.is_empty() {
            for (name, bytes) in [
                ("wechat", &include_bytes!("../assets/qr/qr_wechat.webp")[..]),
                ("douyin", &include_bytes!("../assets/qr/qr_douyin.webp")[..]),
                (
                    "xiaohongshu",
                    &include_bytes!("../assets/qr/qr_xiaohongshu.webp")[..],
                ),
            ] {
                if let Some((w, h, rgba)) = crate::mediaprep::decode_rgba(bytes) {
                    self.e.qr.push(ui.ctx().load_texture(
                        format!("qr-{name}"),
                        egui::ColorImage::from_rgba_unmultiplied([w, h], &rgba),
                        egui::TextureOptions::LINEAR,
                    ));
                }
            }
        }
        th::card(ui, |ui| {
            ui.set_width(ui.available_width());
            th::title(ui, tr("作者平台"));
            for (what, label, url) in [
                (
                    "项目主页",
                    "LineFacet-Desktop",
                    "https://github.com/StephenJose-Dai/LineFacet-Desktop",
                ),
                (
                    "GitHub",
                    "StephenJose-Dai",
                    "https://github.com/StephenJose-Dai",
                ),
                ("个人博客", "daishenghui.club", "https://daishenghui.club"),
                (
                    "网址导航",
                    "dh.daishenghui.club",
                    "https://dh.daishenghui.club",
                ),
            ] {
                // just the name, like the phone: a click opens it (no address shown)
                let _ = label;
                let r = egui::Frame::none()
                    .fill(th::FIELD)
                    .rounding(12.0)
                    .inner_margin(egui::Margin::symmetric(12.0, 9.0))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.label(th::text(tr(what), 13.5, th::INK));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let (c, _) = ui.allocate_exact_size(
                                    egui::vec2(16.0, 16.0),
                                    egui::Sense::hover(),
                                );
                                let (p, st) = (c.center(), egui::Stroke::new(1.8_f32, th::SECOND));
                                ui.painter().line_segment(
                                    [p + egui::vec2(-3.0, -5.0), p + egui::vec2(2.0, 0.0)],
                                    st,
                                );
                                ui.painter().line_segment(
                                    [p + egui::vec2(2.0, 0.0), p + egui::vec2(-3.0, 5.0)],
                                    st,
                                );
                            });
                        });
                    })
                    .response
                    .interact(egui::Sense::click())
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                if r.clicked() {
                    ui.ctx().open_url(egui::OpenUrl::new_tab(url));
                }
                ui.add_space(6.0);
            }
            ui.add_space(6.0);
            th::title(ui, tr("扫码关注"));
            ui.horizontal(|ui| {
                for (i, name) in ["微信公众号", "抖音", "小红书"].iter().enumerate() {
                    if let Some(t) = self.e.qr.get(i) {
                        ui.vertical(|ui| {
                            ui.add(
                                egui::Image::new(egui::load::SizedTexture::new(
                                    t.id(),
                                    Vec2::splat(110.0),
                                ))
                                .rounding(8.0),
                            );
                            ui.label(th::text(tr(name), 12.0, th::SECOND));
                        });
                        ui.add_space(10.0);
                    }
                }
            });
            ui.label(th::text(
                tr("本软件由戴戴的Linux强力驱动\n版权和最终解释权归戴戴的Linux所有"),
                11.5,
                th::SECOND,
            ));
        });
    }

    pub(super) fn device_card(&mut self, ui: &mut egui::Ui) {
        if !self.e.details_asked {
            self.e.details_asked = true;
            let slot = self.e.details.clone();
            let id = self.x.prefs.instance.clone();
            std::thread::spawn(move || *slot.lock().unwrap() = Some(crate::device::details(&id)));
        }
        let d = self.e.details.lock().unwrap();
        match d.as_ref() {
            None => {
                ui.label(th::text(tr("正在读取…"), 12.5, th::SECOND));
            }
            Some(d) => {
                let used = |(u, t): (u64, u64)| {
                    if t == 0 {
                        "-".to_string()
                    } else {
                        format!(
                            "{}{} / {}{} · {}%",
                            tr("已用 "),
                            human(u),
                            tr("共 "),
                            human(t),
                            u * 100 / t
                        )
                    }
                };
                for (k, v) in [
                    ("品牌", d.brand.clone()),
                    ("型号", d.model.clone()),
                    ("处理器", d.cpu.clone()),
                    ("系统", d.os.clone()),
                    ("设备编号", d.id.clone()),
                    ("MAC", d.mac.clone()),
                    ("运行内存 RAM", used(d.ram)),
                    ("存储空间 ROM", used(d.disk)),
                ] {
                    ui.horizontal(|ui| {
                        ui.label(th::text(tr(k), 12.5, th::INK));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.label(th::text(
                                if v.is_empty() { "-".into() } else { v },
                                12.5,
                                th::SECOND,
                            ));
                        });
                    });
                }
            }
        }
    }
}

/// Today's (or a recent) Bing picture, not shown last time, cached in data/backdrops; decoded for a texture.
fn bing_picture() -> Option<(usize, usize, Vec<u8>)> {
    let dir = crate::paths::data_dir().join("backdrops");
    let _ = std::fs::create_dir_all(&dir);
    let shown_file = dir.join("shown.txt");
    let shown: Vec<String> = std::fs::read_to_string(&shown_file)
        .unwrap_or_default()
        .lines()
        .map(|s| s.to_string())
        .collect();
    let list = ureq::get("https://www.bing.com/HPImageArchive.aspx?format=js&idx=0&n=8&mkt=zh-CN")
        .timeout(std::time::Duration::from_secs(8))
        .call()
        .ok()
        .and_then(|r| r.into_string().ok())
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok());
    let bases: Vec<String> = list
        .as_ref()
        .and_then(|v| v.get("images")?.as_array().cloned())
        .map(|a| {
            a.iter()
                .filter_map(|i| i.get("urlbase")?.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    // offline: any picture already downloaded
    let cached: Vec<PathBuf> = std::fs::read_dir(&dir)
        .map(|d| {
            d.flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().map(|x| x == "jpg").unwrap_or(false))
                .collect()
        })
        .unwrap_or_default();
    let key = |b: &str| -> String {
        b.rsplit("OHR.")
            .next()
            .unwrap_or(b)
            .split('_')
            .next()
            .unwrap_or(b)
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
            .collect()
    };
    let pick = bases
        .iter()
        .find(|b| !shown.contains(&key(b)))
        .or_else(|| bases.first())
        .cloned();
    let path = match pick {
        Some(base) => {
            let k = key(&base);
            let p = dir.join(format!("{k}.jpg"));
            if !p.is_file() {
                let url = format!("https://www.bing.com{base}_UHD.jpg&w=1920&h=1080&rs=1&c=4");
                let mut bytes = Vec::new();
                let ok = ureq::get(&url)
                    .timeout(std::time::Duration::from_secs(20))
                    .call()
                    .ok()
                    .map(|r| {
                        std::io::Read::read_to_end(
                            &mut std::io::Read::take(r.into_reader(), 8 << 20),
                            &mut bytes,
                        )
                        .is_ok()
                    })
                    .unwrap_or(false);
                if !ok || bytes.len() < 1000 {
                    return None;
                }
                let _ = std::fs::write(&p, &bytes);
            }
            let mut s = shown;
            s.retain(|x| *x != k);
            s.push(k);
            let keep: Vec<String> = s.iter().rev().take(16).rev().cloned().collect();
            let _ = std::fs::write(&shown_file, keep.join("\n"));
            p
        }
        None => cached.first()?.clone(),
    };
    std::fs::read(path)
        .ok()
        .and_then(|b| crate::mediaprep::decode_rgba_max(&b, 1920))
}

#[cfg(test)]
mod tests {
    #[test]
    fn sizes() {
        assert_eq!(super::human(0), "0 KB");
        assert_eq!(super::human(3 << 20), "3.0 MB");
    }
}

/// This computer's address on the way to the server (no packet is sent).
fn lan_ip(server: &str, port: u16) -> String {
    let target = format!(
        "{}:{}",
        if server.is_empty() {
            "223.5.5.5"
        } else {
            server
        },
        if port == 0 { 5060 } else { port }
    );
    std::net::UdpSocket::bind("0.0.0.0:0")
        .and_then(|s| {
            use std::net::ToSocketAddrs;
            let a = target
                .to_socket_addrs()?
                .next()
                .ok_or_else(|| std::io::Error::other("no address"))?;
            s.connect(a)?;
            s.local_addr()
        })
        .map(|a| a.ip().to_string())
        .unwrap_or_default()
}
