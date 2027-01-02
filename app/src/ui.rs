//! The desktop client's screens, laid out like the Android app: gradient header with the logo and status
//! pill, the six bubble tabs (拨号 通话 短信 联系人 设置 更多) as a side rail, white rounded cards, and a full-window
//! dark call screen with round buttons. Child module of gui, so it reads App's fields directly.

use super::*;
use crate::records::{self, CallRec, Contact, Msg};
use crate::theme::{self as th, Dir, Icons};
use egui::{Align, Color32, Layout, RichText, Vec2};
use std::rc::Rc;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Dial,
    Calls,
    Sms,
    Contacts,
    Settings,
    More,
}

const TABS: [(Page, &str, &str); 6] = [
    (Page::Dial, "ic_nav_dial", "拨号"),
    (Page::Calls, "ic_nav_call", "通话"),
    (Page::Sms, "ic_nav_sms", "短信"),
    (Page::Contacts, "ic_nav_contacts", "联系人"),
    (Page::Settings, "ic_nav_settings", "设置"),
    (Page::More, "ic_nav_more", "更多"),
];

const KEYS: [(&str, &str); 12] = [
    ("1", ""),
    ("2", "ABC"),
    ("3", "DEF"),
    ("4", "GHI"),
    ("5", "JKL"),
    ("6", "MNO"),
    ("7", "PQRS"),
    ("8", "TUV"),
    ("9", "WXYZ"),
    ("*", ""),
    ("0", "+"),
    ("#", ""),
];

pub(super) fn mmss(secs: u64) -> String {
    if secs >= 3600 {
        format!("{}:{:02}:{:02}", secs / 3600, secs % 3600 / 60, secs % 60)
    } else {
        format!("{:02}:{:02}", secs / 60, secs % 60)
    }
}

impl App {
    // ------------------------------------------------------------ helpers shared by the pages

    pub(super) fn name_of(&self, number: &str) -> Option<String> {
        let n = number.trim();
        self.contacts
            .iter()
            .find(|c| c.numbers.iter().any(|x| x.trim() == n))
            .map(|c| c.name.clone())
    }
    pub(super) fn label_of(&self, peer: &str) -> String {
        if let Some(t) = self.group_title(peer) {
            return t;
        }
        if peer.contains('*') {
            let sep = if crate::i18n::mode() == crate::i18n::EN {
                ", "
            } else {
                "、"
            };
            return format!("{} {}", tr("多方会议"), peer.replace('*', sep));
        }
        self.name_of(peer)
            .or_else(|| crate::brands::find(peer).map(|b| b.name.to_string()))
            .unwrap_or_else(|| peer.to_string())
    }

    /// Place a call (or a conference / rejoin), remembering it for the call screen and the call log.
    pub(super) fn place_call(&mut self, target: &str, video: bool) {
        let t = target.trim().to_string();
        if t.is_empty() || self.in_call || self.dialing || self.incoming.is_some() {
            return;
        }
        if self.screen != Screen::Ready {
            self.note(tr("没有连接到服务器"));
            return;
        }
        if !self.may_dial(&t) {
            return;
        }
        self.begin_outgoing(&t, video);
        self.send(Command::Dial {
            target: t,
            video: video.then_some(40002),
        });
    }
    pub(super) fn begin_outgoing(&mut self, target: &str, video: bool) {
        self.call_peer = target.to_string();
        self.dialing = true;
        self.call_incoming = false;
        self.call_video = video;
        self.call_at = records::unix_now();
        self.call_started = None;
        self.muted = false;
        self.show_add = false;
    }

    /// Send what is in the box: to one or several numbers (up to 20, like the phone; each gets its own
    /// message), at most 500 characters.
    fn send_sms_now(&mut self) {
        if self.sms_to.starts_with(crate::groups::PREFIX) {
            // groups: the server's limit (X-LineFacet-Groups text=), checked in send_group_text
            let text = self.sms_text.trim().to_string();
            if !text.is_empty() {
                let peer = self.sms_to.clone();
                self.send_group_text(&peer, &text);
                if !self
                    .messages
                    .last()
                    .map(|m| m.peer == peer && m.text == text && m.me)
                    .unwrap_or(false)
                {
                    return; // not sent (muted, too long…): the text stays
                }
                self.sms_text.clear();
            }
            return;
        }
        let text: String = self.sms_text.trim().chars().take(500).collect();
        let list: Vec<String> = self
            .sms_to
            .split([',', '，', '、', ';', '；'])
            .map(|x| {
                x.chars()
                    .filter(|c| !c.is_whitespace() && *c != '-')
                    .collect::<String>()
            })
            .filter(|x| !x.is_empty())
            .collect();
        if list.is_empty() || text.is_empty() {
            return;
        }
        if list.len() > 20 {
            self.note(tr("一次最多发给 20 人"));
            return;
        }
        for to in &list {
            self.send_text(to, &text);
        }
        records::save_messages(&mut self.messages);
        self.sms_text.clear();
        self.chat_peer = list[0].clone();
        if list.len() == 1 {
            self.sms_to = list[0].clone();
        }
    }

    /// One text message, tracked until the server answers (red and resendable when it fails).
    pub(super) fn send_text(&mut self, to: &str, text: &str) {
        self.x.msg_seq += 1;
        // random: it is the message's Call-ID (kept, so that sending it again uses the same one)
        let tag = crate::groups::client_id();
        let online = self.worker.is_some() && self.x.registered;
        if online {
            self.send(Command::Sms {
                target: to.to_string(),
                text: text.to_string(),
                tag: tag.clone(),
            });
        }
        self.messages.push(Msg {
            peer: to.to_string(),
            me: true,
            at: records::unix_now(),
            text: text.to_string(),
            read: true,
            mid: linefacet_engine::call::message_id(&tag, self.user.trim()),
            cid: tag.clone(),
            tag: if online { tag } else { String::new() },
            // not connected: kept here and sent by itself after login
            state: if online { 1 } else { 3 },
            ..Default::default()
        });
        self.messages_dirty = true;
    }

    /// Round icon button with the shared icons (callable from pages that do not get `icons`).
    fn ib(&self, ui: &mut egui::Ui, icon: &str, tint: Color32, hover: &str) -> egui::Response {
        let icons = self.icons.clone().expect("icons load on the first frame");
        th::icon_button(ui, &icons, icon, tint, th::LIGHT, 34.0).on_hover_text(hover)
    }

    pub(super) fn unread_count(&self) -> usize {
        self.unread()
    }
    pub(super) fn missed_count(&self) -> usize {
        self.missed()
    }
    fn unread(&self) -> usize {
        self.messages.iter().filter(|m| !m.me && !m.read).count()
    }
    fn missed(&self) -> usize {
        self.calls
            .iter()
            .rev()
            .take_while(|c| c.at > self.calls_seen)
            .filter(|c| c.missed())
            .count()
    }

    // ------------------------------------------------------------ frame

    pub(super) fn ui(&mut self, ctx: &egui::Context) {
        let icons = self
            .icons
            .get_or_insert_with(|| Rc::new(Icons::load(ctx)))
            .clone();
        th::paint_background(ctx);
        // full screen is for video calls: leave it when the call is over
        if !self.in_call && ctx.input(|i| i.viewport().fullscreen.unwrap_or(false)) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
        }
        self.header(ctx, &icons);
        if self.gate(ctx) {
            return;
        }
        // the pages open only once the server has accepted the registration
        if self.screen != Screen::Ready {
            self.login_page(ctx, &icons);
            return;
        }
        if (self.incoming.is_some()
            || self.in_call
            || self.dialing
            || self.x.failed_until.is_some())
            && !self.call_folded()
        {
            self.call_screen(ctx, &icons);
            self.fold_button(ctx);
            return;
        }
        if self.call_folded() {
            self.call_bar(ctx);
        }
        egui::TopBottomPanel::bottom("status")
            .show_separator_line(false)
            .frame(egui::Frame::none().inner_margin(egui::Margin::symmetric(20.0, 6.0)))
            .show(ctx, |ui| {
                ui.label(th::text(&self.status, 12.0, th::SECOND));
            });
        egui::SidePanel::left("nav")
            .show_separator_line(false)
            .exact_width(104.0)
            .resizable(false)
            .frame(egui::Frame::none().inner_margin(egui::Margin {
                left: 14.0,
                right: 0.0,
                top: 14.0,
                bottom: 8.0,
            }))
            .show(ctx, |ui| {
                egui::Frame::none()
                    .fill(th::NAV_BG)
                    .rounding(26.0)
                    .inner_margin(egui::Margin::same(6.0))
                    .shadow(egui::Shadow {
                        offset: Vec2::new(0.0, 3.0),
                        blur: 14.0,
                        spread: 0.0,
                        color: Color32::from_rgba_unmultiplied(70, 60, 160, 22),
                    })
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 4.0;
                        for (page, icon, label) in TABS {
                            let badge = match page {
                                Page::Sms => self.unread(),
                                Page::Calls => self.missed(),
                                _ => 0,
                            };
                            let r = th::nav_item(
                                ui,
                                &icons,
                                icon,
                                &tr(label),
                                self.page == page,
                                badge,
                            );
                            self.x.mark(
                                match page {
                                    Page::Dial => "nav_dial",
                                    Page::Calls => "nav_calls",
                                    Page::Sms => "nav_sms",
                                    Page::Contacts => "nav_contacts",
                                    Page::Settings => "nav_settings",
                                    Page::More => "nav_more",
                                },
                                r.rect,
                            );
                            if r.clicked() {
                                if page == Page::Settings {
                                    self.x.sub = more::Sub::None;
                                }
                                self.page = page;
                                if page == Page::Calls {
                                    self.calls_seen = records::unix_now();
                                }
                            }
                        }
                    });
            });
        egui::CentralPanel::default()
            .frame(egui::Frame::none().inner_margin(egui::Margin {
                left: 14.0,
                right: 18.0,
                top: 14.0,
                bottom: 4.0,
            }))
            .show(ctx, |ui| {
                if let Some(u) = self.upgrade.clone() {
                    self.upgrade_card(ui, ctx, &u);
                    ui.add_space(10.0);
                }
                match self.page {
                    Page::Dial => self.dial_page(ui, &icons),
                    Page::Calls => self.calls_page(ui),
                    Page::Sms => self.sms_page(ui),
                    Page::Contacts => self.contacts_page(ui),
                    Page::Settings => self.settings_page2(ui),
                    Page::More => self.more_page(ui, &icons),
                }
            });
    }

    fn header(&mut self, ctx: &egui::Context, icons: &Icons) {
        egui::TopBottomPanel::top("head")
            .show_separator_line(false)
            .exact_height(60.0)
            .frame(egui::Frame::none())
            .show(ctx, |ui| {
                let r = ui.max_rect();
                th::gradient(
                    ui.painter(),
                    r,
                    0.0,
                    th::HEAD_L,
                    th::HEAD_R,
                    Dir::Horizontal,
                );
                // no system title bar: the header moves the window
                self.header_drag(ui, r);
                ui.allocate_new_ui(
                    egui::UiBuilder::new().max_rect(r.shrink2(Vec2::new(18.0, 0.0))),
                    |ui| {
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            if let Some(t) = icons.get("logo_96") {
                                ui.add(egui::Image::new(egui::load::SizedTexture::new(
                                    t.id(),
                                    Vec2::splat(34.0),
                                )));
                            }
                            ui.label(th::strong("LineFacet", 23.0, Color32::WHITE));
                            ui.label(th::text(
                                format!("v{}", env!("CARGO_PKG_VERSION")),
                                12.0,
                                Color32::from_white_alpha(190),
                            ));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                self.window_buttons(ui);
                                ui.add_space(10.0);
                                self.language_combo(ui);
                                ui.add_space(6.0);
                                let (label, dot) = if self.upgrade.is_some() {
                                    (tr("需要更新"), Color32::from_rgb(0xff, 0xc8, 0x57))
                                } else {
                                    match self.screen {
                                        Screen::Ready => (
                                            format!("{} · {}", tr("已注册"), self.own()),
                                            Color32::from_rgb(0x6c, 0xf0, 0xa8),
                                        ),
                                        Screen::Registering => {
                                            (tr("注册中"), Color32::from_rgb(0xff, 0xe0, 0x8a))
                                        }
                                        Screen::Login => {
                                            (tr("未注册"), Color32::from_white_alpha(170))
                                        }
                                    }
                                };
                                let galley = ui.painter().layout_no_wrap(
                                    label,
                                    egui::FontId::new(13.0, th::bold()),
                                    Color32::WHITE,
                                );
                                let (rect, _) = ui.allocate_exact_size(
                                    Vec2::new(galley.size().x + 38.0, 32.0),
                                    egui::Sense::hover(),
                                );
                                self.x.mark("status", rect);
                                ui.painter()
                                    .rect_filled(rect, 16.0, Color32::from_white_alpha(46));
                                ui.painter().circle_filled(
                                    egui::pos2(rect.min.x + 15.0, rect.center().y),
                                    4.5,
                                    dot,
                                );
                                ui.painter().galley(
                                    egui::pos2(
                                        rect.min.x + 26.0,
                                        rect.center().y - galley.size().y / 2.0,
                                    ),
                                    galley,
                                    Color32::WHITE,
                                );
                            });
                        });
                    },
                );
            });
    }

    fn language_combo(&mut self, ui: &mut egui::Ui) {
        let opts = crate::i18n::options();
        let cur = opts
            .iter()
            .find(|(c, _)| *c == self.lang_pref)
            .map(|(c, n)| if *c == "auto" { tr(n) } else { n.to_string() })
            .unwrap_or_else(|| tr("跟随系统"));
        egui::ComboBox::from_id_salt("lang")
            .selected_text(cur)
            .width(110.0)
            .show_ui(ui, |ui| {
                for (code, name) in opts {
                    let label = if code == "auto" {
                        tr(name)
                    } else {
                        name.to_string()
                    };
                    if ui.selectable_label(self.lang_pref == code, label).clicked() {
                        self.lang_pref = code.to_string();
                        crate::i18n::save_pref(code);
                        crate::i18n::apply_pref(code);
                    }
                }
            });
    }

    fn upgrade_card(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, u: &Upgrade) {
        th::card(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(th::strong(tr("需要更新"), 17.0, th::RED));
            ui.label(tr_upgrade(u));
            ui.label(th::text(
                format!("{}{}", tr("当前版本："), env!("CARGO_PKG_VERSION")),
                13.0,
                th::SECOND,
            ));
            ui.label(th::text(
                tr("账号和密码已保留，更新后重新打开即可登录。"),
                12.5,
                th::SECOND,
            ));
            ui.horizontal(|ui| {
                if !u.url.is_empty() && th::primary(ui, &tr("去更新"), true, 0.0).clicked() {
                    ctx.open_url(egui::OpenUrl::new_tab(&u.url));
                }
                if th::soft(ui, &tr("重试"), th::LIGHT, th::ACCENT).clicked() {
                    self.upgrade = None;
                    self.status = tr("正在注册…");
                    self.send(Command::Register);
                }
                if th::soft(ui, &tr("返回登录"), th::LIGHT, th::SECOND).clicked() {
                    self.sign_out();
                }
            });
        });
    }

    pub(super) fn sign_out(&mut self) {
        self.send(Command::Quit);
        self.worker = None;
        self.upgrade = None;
        self.conf_caps = None;
        self.screen = Screen::Login;
        self.status = tr("未注册");
    }

    // ------------------------------------------------------------ login

    fn login_page(&mut self, ctx: &egui::Context, icons: &Icons) {
        let busy = self.screen == Screen::Registering;
        egui::CentralPanel::default().show(ctx, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(22.0);
                    ui.allocate_ui(Vec2::new(460.0f32.min(ui.available_width()), 0.0), |ui| {
                        th::card(ui, |ui| {
                            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                                ui.set_width(ui.available_width());
                                ui.vertical_centered(|ui| {
                                    if let Some(t) = icons.get("logo_96") {
                                        ui.add(egui::Image::new(egui::load::SizedTexture::new(
                                            t.id(),
                                            Vec2::splat(64.0),
                                        )));
                                    }
                                    ui.label(th::strong("LineFacet", 26.0, th::INK));
                                    ui.label(th::text(
                                        tr("登录 SIP 账户后即可使用"),
                                        13.0,
                                        th::SECOND,
                                    ));
                                });
                                ui.add_space(8.0);
                                ui.add_enabled_ui(!busy, |ui| {
                                    // address and port apart, like on the phone
                                    ui.columns(2, |c| {
                                        th::field(
                                            &mut c[0],
                                            &tr("服务器地址"),
                                            &mut self.server,
                                            false,
                                            &tr("例如 192.168.1.100"),
                                        );
                                        th::field(
                                            &mut c[1],
                                            &tr("SIP 端口"),
                                            &mut self.port,
                                            false,
                                            "5060",
                                        );
                                    });
                                    ui.columns(2, |c| {
                                        th::field(
                                            &mut c[0],
                                            &tr("分机号"),
                                            &mut self.user,
                                            false,
                                            &tr("例如 1001"),
                                        );
                                        th::field(
                                            &mut c[1],
                                            &tr("认证域"),
                                            &mut self.domain,
                                            false,
                                            "NexusLink",
                                        );
                                    });
                                    let shown = self.x.show_pass;
                                    ui.horizontal(|ui| {
                                        ui.label(th::text(tr("密码"), 12.5, th::SECOND));
                                        ui.with_layout(
                                            Layout::right_to_left(Align::Center),
                                            |ui| {
                                                if ui
                                                    .link(th::text(
                                                        tr(if shown { "隐藏" } else { "显示" }),
                                                        12.0,
                                                        th::ACCENT,
                                                    ))
                                                    .clicked()
                                                {
                                                    self.x.show_pass = !shown;
                                                }
                                            },
                                        );
                                    });
                                    let r = ui.add(
                                        egui::TextEdit::singleline(&mut self.pass)
                                            .password(!shown)
                                            .margin(Vec2::new(12.0, 9.0))
                                            .desired_width(f32::INFINITY),
                                    );
                                    self.enter_pressed = r.lost_focus()
                                        && ui.input(|i| i.key_pressed(egui::Key::Enter));
                                    ui.add_space(2.0);
                                    if th::toggle(
                                        ui,
                                        &mut self.remember,
                                        &tr("记住密码（加密保存，下次打开自动登录）"),
                                    )
                                    .changed()
                                        && !self.remember
                                    {
                                        self.save_account();
                                    }
                                    th::toggle(
                                        ui,
                                        &mut self.secure,
                                        &tr("音视频使用 SRTP 加密 · 传输协议 UDP"),
                                    );
                                });
                                ui.add_space(8.0);
                                let w = ui.available_width();
                                if busy {
                                    th::primary(ui, &tr("正在注册…"), false, w);
                                    ui.vertical_centered(|ui| {
                                        ui.label(th::text(
                                            tr("注册成功后才会进入软件"),
                                            12.0,
                                            th::SECOND,
                                        ));
                                        if th::soft(ui, &tr("取消"), th::LIGHT, th::SECOND)
                                            .clicked()
                                        {
                                            self.sign_out();
                                        }
                                    });
                                    ui.ctx().request_repaint_after(Duration::from_millis(200));
                                } else {
                                    let ready = !self.user.trim().is_empty()
                                        && !self.server.trim().is_empty()
                                        && !self.port.trim().is_empty();
                                    if th::primary(ui, &tr("连接并注册"), ready, w).clicked()
                                        || (self.enter_pressed && ready)
                                    {
                                        self.connect();
                                    }
                                }
                                if !self.x.reg_error.is_empty() {
                                    ui.add_space(4.0);
                                    ui.vertical_centered(|ui| {
                                        ui.label(th::text(&self.x.reg_error, 13.0, th::RED))
                                    });
                                }
                                ui.add_space(4.0);
                                ui.vertical_centered(|ui| {
                                    if ui
                                        .link(th::text(tr("使用条款与隐私说明"), 12.0, th::ACCENT))
                                        .clicked()
                                    {
                                        self.open_terms_login = true;
                                    }
                                });
                            });
                        });
                    });
                    if let Some(u) = self.upgrade.clone() {
                        ui.add_space(12.0);
                        ui.allocate_ui(Vec2::new(460.0f32.min(ui.available_width()), 0.0), |ui| {
                            self.upgrade_card(ui, ctx, &u)
                        });
                    }
                });
            });
        });
    }

    // ------------------------------------------------------------ 拨号

    fn dial_page(&mut self, ui: &mut egui::Ui, icons: &Icons) {
        self.other_call_banner(ui);
        ui.horizontal_top(|ui| {
            let left = 380.0f32.min(ui.available_width());
            let keypad = ui.allocate_ui_with_layout(
                Vec2::new(left, ui.available_height()),
                Layout::top_down(Align::Min),
                |ui| {
                    th::card(ui, |ui| {
                        ui.set_width(ui.available_width());
                        let edit = egui::TextEdit::singleline(&mut self.dial)
                            .font(egui::FontId::new(30.0, th::bold()))
                            .hint_text(th::text(
                                tr("输入号码"),
                                22.0,
                                Color32::from_rgb(0xb4, 0xb7, 0xd0),
                            ))
                            .horizontal_align(Align::Center)
                            .frame(false)
                            .desired_width(f32::INFINITY);
                        let r = ui.add(edit);
                        if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                            let d = self.dial.clone();
                            self.place_call(&d, false);
                        }
                        let name = self.name_of(&self.dial).unwrap_or_default();
                        ui.vertical_centered(|ui| {
                            ui.label(th::text(
                                if name.is_empty() {
                                    " ".to_string()
                                } else {
                                    name
                                },
                                13.0,
                                th::SECOND,
                            ))
                        });
                        ui.add_space(6.0);
                        let key_w = (ui.available_width() - 16.0) / 3.0;
                        for row in KEYS.chunks(3) {
                            ui.horizontal(|ui| {
                                for (digit, letters) in row {
                                    let (rect, resp) = ui.allocate_exact_size(
                                        Vec2::new(key_w, 54.0),
                                        egui::Sense::click(),
                                    );
                                    let fill = if resp.is_pointer_button_down_on() {
                                        Color32::from_rgb(0xdc, 0xdf, 0xfa)
                                    } else if resp.hovered() {
                                        Color32::from_rgb(0xe8, 0xea, 0xfc)
                                    } else {
                                        th::FIELD
                                    };
                                    ui.painter().rect_filled(rect, 20.0, fill);
                                    ui.painter().text(
                                        rect.center()
                                            - Vec2::new(
                                                0.0,
                                                if letters.is_empty() { 0.0 } else { 6.0 },
                                            ),
                                        egui::Align2::CENTER_CENTER,
                                        *digit,
                                        egui::FontId::new(22.0, th::bold()),
                                        th::INK,
                                    );
                                    if !letters.is_empty() {
                                        ui.painter().text(
                                            rect.center() + Vec2::new(0.0, 14.0),
                                            egui::Align2::CENTER_CENTER,
                                            *letters,
                                            egui::FontId::proportional(10.0),
                                            th::SECOND,
                                        );
                                    }
                                    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                                    // hold 0 (or right-click it) for +, like the phone
                                    if *digit == "0" && resp.is_pointer_button_down_on() {
                                        let held = ui.input(|i| {
                                            i.pointer
                                                .press_start_time()
                                                .map(|t| i.time - t)
                                                .unwrap_or(0.0)
                                        });
                                        if held > 0.6 && !self.e.plus_done {
                                            self.e.plus_done = true;
                                            self.dial.push('+');
                                        }
                                        ui.ctx().request_repaint_after(Duration::from_millis(100));
                                    }
                                    if resp.clicked() {
                                        if *digit == "0" && std::mem::take(&mut self.e.plus_done) {
                                            // the hold already wrote +
                                        } else {
                                            self.dial.push_str(digit);
                                            self.key_tone(digit.chars().next().unwrap_or('0'));
                                        }
                                    }
                                    if *digit == "0" && resp.secondary_clicked() {
                                        self.dial.push('+');
                                    }
                                }
                            });
                        }
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            let w = ui.available_width();
                            ui.add_space((w - 3.0 * 76.0 - 16.0).max(0.0) / 2.0);
                            let d = self.dial.clone();
                            if th::round(
                                ui,
                                icons,
                                "ic_call_video",
                                &tr("视频"),
                                54.0,
                                th::LIGHT,
                                th::ACCENT,
                                th::SECOND,
                            )
                            .clicked()
                            {
                                self.place_call(&d, true);
                            }
                            if th::round(
                                ui,
                                icons,
                                "ic_call_answer",
                                &tr("呼叫"),
                                62.0,
                                th::GREEN,
                                Color32::WHITE,
                                th::SECOND,
                            )
                            .clicked()
                            {
                                self.place_call(&d, false);
                            }
                            let (rect, resp) =
                                ui.allocate_exact_size(Vec2::new(76.0, 78.0), egui::Sense::click());
                            let c = egui::pos2(rect.center().x, rect.min.y + 27.0);
                            ui.painter().circle_filled(
                                c,
                                27.0,
                                if resp.hovered() {
                                    Color32::from_rgb(0xe3, 0xe5, 0xfb)
                                } else {
                                    th::LIGHT
                                },
                            );
                            icons.paint(
                                ui,
                                "ic_backspace",
                                egui::Rect::from_center_size(c, Vec2::splat(24.0)),
                                th::SECOND,
                            );
                            ui.painter().text(
                                egui::pos2(c.x, rect.max.y - 9.0),
                                egui::Align2::CENTER_CENTER,
                                tr("删除"),
                                egui::FontId::proportional(12.5),
                                th::SECOND,
                            );
                            if resp.on_hover_text(tr("删除一位，右键清空")).clicked() {
                                self.dial.pop();
                            } else if ui.input(|i| i.pointer.secondary_clicked())
                                && rect.contains(
                                    ui.input(|i| i.pointer.interact_pos().unwrap_or_default()),
                                )
                            {
                                self.dial.clear();
                            }
                        });
                        ui.horizontal(|ui| {
                            ui.label(th::text(
                                tr("长按或右键 0 输入 +，回车直接呼叫"),
                                11.5,
                                th::SECOND,
                            ));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                egui::ComboBox::from_id_salt("country")
                                    .width(110.0)
                                    .selected_text(tr("国际"))
                                    .show_ui(ui, |ui| {
                                        for (code, name) in crate::countries::ALL {
                                            if ui
                                                .selectable_label(
                                                    false,
                                                    format!(
                                                        "+{code}  {}",
                                                        crate::i18n::tr_dyn(name)
                                                    ),
                                                )
                                                .clicked()
                                            {
                                                let rest =
                                                    self.dial.trim_start_matches('+').to_string();
                                                self.dial = format!("+{code}{rest}");
                                            }
                                        }
                                    })
                                    .response
                                    .on_hover_text(tr("拨打国外号码：选择国家和地区"));
                            });
                        });
                    });
                },
            );
            self.x.mark("keypad", keypad.response.rect);
            ui.add_space(14.0);
            ui.vertical(|ui| {
                let typed = self.dial.trim().to_string();
                // like the phone: a typed number can be saved or texted straight away
                if !typed.is_empty() {
                    th::card(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal_wrapped(|ui| {
                            let known = self.name_of(&typed).is_some();
                            if !known
                                && th::soft(ui, &tr("＋ 新建联系人"), th::LIGHT, th::ACCENT)
                                    .clicked()
                            {
                                self.page = Page::Contacts;
                                self.contact_sel = None;
                                self.contact_edit = Contact {
                                    numbers: vec![typed.clone()],
                                    ..Default::default()
                                };
                                self.editing = true;
                            }
                            if !known && !self.contacts.is_empty() {
                                egui::ComboBox::from_id_salt("add-to-contact")
                                    .selected_text(tr("添加到联系人"))
                                    .width(130.0)
                                    .show_ui(ui, |ui| {
                                        let mut pick = None;
                                        for (i, c) in self.contacts.iter().enumerate() {
                                            if ui.selectable_label(false, &c.name).clicked() {
                                                pick = Some(i);
                                            }
                                        }
                                        if let Some(i) = pick {
                                            if let Some(c) = self.contacts.get_mut(i) {
                                                c.numbers.push(typed.clone());
                                            }
                                            self.save_contacts_synced();
                                            self.note(tr("已保存"));
                                        }
                                    });
                            }
                            if th::soft(ui, &tr("发送短信"), th::LIGHT, th::ACCENT).clicked() {
                                self.open_chat(&typed);
                            }
                        });
                    });
                    ui.add_space(12.0);
                }
                if typed.len() >= 2 {
                    let hits = crate::pinyin::find(&self.contacts, &typed);
                    if !hits.is_empty() {
                        th::card(ui, |ui| {
                            ui.set_width(ui.available_width());
                            th::title(ui, tr("匹配的联系人"));
                            for (name, number) in hits.iter().take(6) {
                                ui.horizontal(|ui| {
                                    self.face(ui, number, name, 30.0);
                                    ui.label(th::strong(name, 14.0, th::INK));
                                    ui.label(th::text(number, 13.0, th::SECOND));
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        if self
                                            .ib(ui, "ic_call_answer", th::GREEN, &tr("呼叫"))
                                            .clicked()
                                        {
                                            self.place_call(number, false);
                                        }
                                    });
                                });
                            }
                        });
                        ui.add_space(12.0);
                    }
                }
                if self.conf_caps.is_some() {
                    self.conference_card(ui);
                    ui.add_space(12.0);
                }
                self.recent_card(ui);
            });
        });
    }

    fn conference_card(&mut self, ui: &mut egui::Ui) {
        let caps = self.conf_caps.clone().unwrap_or(Caps {
            video: false,
            max: None,
        });
        th::card(ui, |ui| {
            ui.set_width(ui.available_width());
            th::title(ui, tr("多方会议"));
            ui.label(th::text(
                tr("只能邀请本服务器的分机，外线号码不能参加。"),
                12.5,
                th::SECOND,
            ));
            ui.add(
                egui::TextEdit::singleline(&mut self.conf_input)
                    .hint_text(th::hint(&tr("分机号，用逗号隔开")))
                    .margin(Vec2::new(12.0, 9.0))
                    .desired_width(f32::INFINITY),
            );
            ui.horizontal(|ui| {
                if th::primary(ui, &tr("语音会议"), true, 0.0).clicked() {
                    self.start_conference(false);
                }
                if caps.video && th::soft(ui, &tr("视频会议"), th::LIGHT, th::ACCENT).clicked()
                {
                    self.start_conference(true);
                }
                if let Some(id) = self.last_conference.clone() {
                    if th::soft(ui, &tr("回到会议"), th::LIGHT, th::GREEN)
                        .on_hover_text(&id)
                        .clicked()
                    {
                        self.place_call(&id, false);
                    }
                }
            });
            if let Some(m) = caps.max {
                ui.label(th::text(
                    format!("{}{}{}", tr("会议最多 "), m, tr(" 人（含自己）")),
                    12.0,
                    th::SECOND,
                ));
            }
        });
    }

    fn recent_card(&mut self, ui: &mut egui::Ui) {
        th::card(ui, |ui| {
            ui.set_width(ui.available_width());
            th::title(ui, tr("最近通话"));
            let recent: Vec<CallRec> = self.calls.iter().rev().take(6).cloned().collect();
            if recent.is_empty() {
                ui.label(th::text(tr("还没有通话记录"), 13.0, th::SECOND));
            }
            for c in recent {
                self.call_row(ui, &c, false);
            }
        });
    }

    fn call_row(&mut self, ui: &mut egui::Ui, c: &CallRec, full: bool) {
        let now = records::unix_now();
        ui.horizontal(|ui| {
            let label = self.label_of(&c.peer);
            self.face(ui, &c.peer, &label, 38.0);
            ui.vertical(|ui| {
                ui.label(th::strong(
                    &label,
                    14.5,
                    if c.missed() { th::RED } else { th::INK },
                ));
                let mut sub = vec![tr(if c.incoming { "呼入" } else { "呼出" })];
                if c.video {
                    sub.push(tr("视频"));
                }
                sub.push(records::when(c.at, now, &tr("昨天")));
                sub.push(if c.secs > 0 {
                    mmss(c.secs)
                } else if c.missed() {
                    tr("未接")
                } else {
                    tr("未接通")
                });
                if full && label != c.peer && !c.peer.contains('*') {
                    sub.insert(0, c.peer.clone());
                }
                ui.label(th::text(sub.join(" · "), 12.0, th::SECOND));
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if !c.peer.contains('*') {
                    if self
                        .ib(ui, "ic_call_answer", th::GREEN, &tr("回拨"))
                        .clicked()
                    {
                        self.place_call(&c.peer, false);
                    }
                    if full {
                        if self
                            .ib(ui, "ic_call_video", th::ACCENT, &tr("视频通话"))
                            .clicked()
                        {
                            self.place_call(&c.peer, true);
                        }
                        if self
                            .ib(ui, "ic_message", th::ACCENT, &tr("发短信"))
                            .clicked()
                        {
                            self.open_chat(&c.peer);
                        }
                    }
                }
                if !c.conference.is_empty()
                    && self.conf_caps.is_some()
                    && th::soft(ui, &tr("回到会议"), th::LIGHT, th::GREEN).clicked()
                {
                    let id = c.conference.clone();
                    self.place_call(&id, false);
                }
            });
        });
    }

    // ------------------------------------------------------------ 通话 (call log)

    fn calls_page(&mut self, ui: &mut egui::Ui) {
        th::card(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                th::title(ui, tr("通话记录"));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if !self.calls.is_empty()
                        && th::soft(ui, &tr("清空"), th::LIGHT, th::RED).clicked()
                    {
                        self.calls.clear();
                        records::save_calls(&mut self.calls);
                    }
                    self.manage_button(ui, 0);
                });
            });
            if self.calls.is_empty() {
                ui.add_space(30.0);
                ui.vertical_centered(|ui| {
                    ui.label(th::text(tr("还没有通话记录"), 14.0, th::SECOND))
                });
                ui.add_space(30.0);
                return;
            }
            ui.add(
                egui::TextEdit::singleline(&mut self.x.calls_search)
                    .hint_text(th::hint(&tr("搜索姓名或号码")))
                    .margin(Vec2::new(12.0, 8.0))
                    .desired_width(f32::INFINITY),
            );
            ui.label(th::text(
                tr("右键一条记录可删除或加入黑名单"),
                11.5,
                th::SECOND,
            ));
            let q = self.x.calls_search.trim().to_lowercase();
            let mut remove: Option<(u64, String)> = None;
            let mut block: Option<String> = None;
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    let all: Vec<CallRec> = self
                        .calls
                        .iter()
                        .rev()
                        .filter(|c| {
                            q.is_empty()
                                || c.peer.to_lowercase().contains(&q)
                                || self
                                    .name_of(&c.peer)
                                    .map(|n| n.to_lowercase().contains(&q))
                                    .unwrap_or(false)
                        })
                        .cloned()
                        .collect();
                    if self.e.managing == Some(0) {
                        let keys: Vec<String> =
                            all.iter().map(|c| format!("{}|{}", c.at, c.peer)).collect();
                        self.select_bar(ui, keys);
                    }
                    for c in all {
                        let key = format!("{}|{}", c.at, c.peer);
                        let r = if self.e.managing == Some(0) {
                            ui.horizontal(|ui| {
                                self.select_box(ui, &key);
                                ui.vertical(|ui| self.call_row(ui, &c, true));
                            })
                            .response
                        } else {
                            ui.scope(|ui| self.call_row(ui, &c, true)).response
                        };
                        r.context_menu(|ui| {
                            th::capsule_menu(ui);
                            if ui.button(tr("删除这条记录")).clicked() {
                                remove = Some((c.at, c.peer.clone()));
                                ui.close_menu();
                            }
                            if !c.peer.contains('*') && ui.button(tr("加入黑名单")).clicked() {
                                block = Some(c.peer.clone());
                                ui.close_menu();
                            }
                        });
                        ui.add_space(2.0);
                    }
                });
            if let Some((at, peer)) = remove {
                self.calls.retain(|c| !(c.at == at && c.peer == peer));
                records::save_calls(&mut self.calls);
            }
            if let Some(keys) = self
                .e
                .delete_now
                .take()
                .filter(|_| self.e.managing == Some(0))
            {
                self.calls
                    .retain(|c| !keys.contains(&format!("{}|{}", c.at, c.peer)));
                records::save_calls(&mut self.calls);
                self.e.managing = None;
            }
            if let Some(n) = block {
                self.blacklist(&n);
            }
        });
    }

    // ------------------------------------------------------------ 短信

    pub(super) fn open_chat(&mut self, peer: &str) {
        self.page = Page::Sms;
        self.chat_peer = peer.to_string();
        self.sms_to = peer.to_string();
        self.new_chat = false;
    }

    fn sms_page(&mut self, ui: &mut egui::Ui) {
        // conversations, newest first
        let mut peers: Vec<(String, u64)> = Vec::new(); // (filtered by the search box below)
        for m in self.messages.iter().rev() {
            if !peers.iter().any(|(p, _)| *p == m.peer) {
                peers.push((m.peer.clone(), m.at));
            }
        }
        let h = ui.available_height();
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(Vec2::new(270.0, h), Layout::top_down(Align::Min), |ui| {
                th::card(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.set_min_height(h - 40.0);
                    ui.horizontal(|ui| {
                        th::title(ui, tr("短信"));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if th::soft(ui, &tr("＋ 新短信"), th::LIGHT, th::ACCENT).clicked() {
                                self.new_chat = true;
                                self.chat_peer.clear();
                                self.sms_to.clear();
                            }
                            self.manage_button(ui, 1);
                            if self.may_create_group()
                                && th::soft(ui, &tr("新建群组"), th::LIGHT, th::ACCENT)
                                    .on_hover_text(tr("只限本服务器的分机"))
                                    .clicked()
                            {
                                self.open_group_create();
                            }
                        });
                    });
                    if peers.is_empty() {
                        ui.label(th::text(tr("还没有短信"), 13.0, th::SECOND));
                    }
                    ui.add(
                        egui::TextEdit::singleline(&mut self.x.sms_search)
                            .hint_text(th::hint(&tr("搜索号码、姓名或内容")))
                            .margin(Vec2::new(10.0, 6.0))
                            .desired_width(f32::INFINITY),
                    );
                    let q = self.x.sms_search.trim().to_lowercase();
                    if !q.is_empty() {
                        peers.retain(|(p, _)| {
                            p.to_lowercase().contains(&q)
                                || self
                                    .name_of(p)
                                    .map(|n| n.to_lowercase().contains(&q))
                                    .unwrap_or(false)
                                || self
                                    .messages
                                    .iter()
                                    .any(|m| m.peer == *p && m.text.to_lowercase().contains(&q))
                        });
                    }
                    let mut forget: Option<String> = None;
                    if self.e.managing == Some(1) {
                        self.select_bar(ui, peers.iter().map(|(p, _)| p.clone()).collect());
                    }
                    if let Some(keys) = self
                        .e
                        .delete_now
                        .take()
                        .filter(|_| self.e.managing == Some(1))
                    {
                        self.messages.retain(|m| !keys.contains(&m.peer));
                        self.messages_dirty = true;
                        if keys.contains(&self.chat_peer) {
                            self.chat_peer.clear();
                        }
                        self.e.managing = None;
                    }
                    egui::ScrollArea::vertical()
                        .id_salt("peers")
                        .show(ui, |ui| {
                            let now = records::unix_now();
                            for (p, at) in &peers {
                                if self.e.managing == Some(1) {
                                    ui.horizontal(|ui| {
                                        self.select_box(ui, p);
                                        ui.label(th::strong(self.label_of(p), 13.5, th::INK));
                                    });
                                    continue;
                                }
                                let unread = self
                                    .messages
                                    .iter()
                                    .filter(|m| m.peer == *p && !m.me && !m.read)
                                    .count();
                                let last = self
                                    .messages
                                    .iter()
                                    .rev()
                                    .find(|m| m.peer == *p)
                                    .map(|m| {
                                        let t = m
                                            .file
                                            .as_ref()
                                            .map(|f| {
                                                chat::kind_label(
                                                    &f.1,
                                                    &self.kind_known(&f.0, &f.1, &f.2),
                                                )
                                            })
                                            .unwrap_or_else(|| match location::parse(&m.text) {
                                                Some(pl) => format!("{}{}", tr("[位置] "), pl.name),
                                                None => m.text.clone(),
                                            });
                                        if p.starts_with(crate::groups::PREFIX) && !m.me && !m.event
                                        {
                                            let who =
                                                self.name_of(&m.from).unwrap_or(m.from.clone());
                                            format!(
                                                "{}{who}: {t}",
                                                if m.mention {
                                                    tr("[有人@我] ")
                                                } else {
                                                    String::new()
                                                }
                                            )
                                        } else {
                                            t
                                        }
                                    })
                                    .unwrap_or_default();
                                let selected = self.chat_peer == *p;
                                let label = self.label_of(p);
                                let resp = egui::Frame::none()
                                    .fill(if selected {
                                        th::LIGHT
                                    } else {
                                        Color32::TRANSPARENT
                                    })
                                    .rounding(14.0)
                                    .inner_margin(egui::Margin::same(8.0))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.horizontal(|ui| {
                                            let is_group = p.starts_with(crate::groups::PREFIX);
                                            let _ = is_group;
                                            self.face(ui, p, &label, 36.0);
                                            ui.vertical(|ui| {
                                                ui.horizontal(|ui| {
                                                    let muted = self
                                                        .group_of(p)
                                                        .map(|g| g.quiet)
                                                        .unwrap_or(false);
                                                    ui.label(th::strong(
                                                        if muted {
                                                            format!("{label} 🔕")
                                                        } else {
                                                            label.clone()
                                                        },
                                                        14.0,
                                                        th::INK,
                                                    ));
                                                    ui.with_layout(
                                                        Layout::right_to_left(Align::Center),
                                                        |ui| {
                                                            ui.label(th::text(
                                                                records::when(
                                                                    *at,
                                                                    now,
                                                                    &tr("昨天"),
                                                                ),
                                                                11.0,
                                                                th::SECOND,
                                                            ));
                                                            if unread > 0 {
                                                                th::badge(ui, unread);
                                                            }
                                                        },
                                                    );
                                                });
                                                let short: String = last.chars().take(22).collect();
                                                ui.label(th::text(short, 12.0, th::SECOND));
                                            });
                                        });
                                    })
                                    .response
                                    .interact(egui::Sense::click());
                                if resp.clicked() {
                                    let p = p.clone();
                                    self.open_chat(&p);
                                }
                                resp.context_menu(|ui| {
                                    th::capsule_menu(ui);
                                    if ui.button(tr("删除这个会话")).clicked() {
                                        forget = Some(p.clone());
                                        ui.close_menu();
                                    }
                                });
                            }
                        });
                    if let Some(p) = forget {
                        self.messages.retain(|m| m.peer != p);
                        self.messages_dirty = true;
                        if self.chat_peer == p {
                            self.chat_peer.clear();
                        }
                    }
                });
            });
            ui.add_space(12.0);
            ui.vertical(|ui| {
                th::card(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.set_min_height(h - 40.0);
                    self.chat_view(ui, h - 40.0);
                });
            });
        });
    }

    fn chat_view(&mut self, ui: &mut egui::Ui, h: f32) {
        if self.chat_peer.is_empty() {
            if self.new_chat {
                th::title(ui, tr("新短信"));
                th::field(
                    ui,
                    &tr("发给"),
                    &mut self.sms_to,
                    false,
                    &tr("号码或分机，多个用逗号分开"),
                );
                if th::soft(ui, &tr("从联系人中选择"), th::LIGHT, th::ACCENT).clicked() {
                    self.e.pick_to = true;
                }
            } else {
                ui.add_space(h / 3.0);
                ui.vertical_centered(|ui| {
                    ui.label(th::text(
                        tr("选择一个会话，或点“＋ 新短信”"),
                        14.0,
                        th::SECOND,
                    ))
                });
                return;
            }
        } else {
            let peer = self.chat_peer.clone();
            // read only while LineFacet is really in front (not minimised, not in the tray)
            if self.foreground(ui.ctx()) {
                for m in self
                    .messages
                    .iter_mut()
                    .filter(|m| m.peer == peer && !m.read)
                {
                    m.read = true;
                    self.messages_dirty = true;
                }
            }
            let group = self.group_of(&peer).cloned();
            ui.horizontal(|ui| {
                let label = self.label_of(&peer);
                self.face(ui, &peer, &label, 36.0);
                ui.vertical(|ui| {
                    ui.label(th::strong(&label, 15.0, th::INK));
                    if let Some(g) = &group {
                        let mut sub = format!("{} {}", g.members.len(), tr("人"));
                        if g.quiet {
                            sub.push_str(&tr(" · 免打扰"));
                        }
                        ui.label(th::text(sub, 12.0, th::SECOND));
                    } else if label != peer {
                        ui.label(th::text(&peer, 12.0, th::SECOND));
                    }
                });
                // the group entry only when both ends are SIP extensions (server doc 群组短信 §1)
                let group_entry = group.is_none()
                    && self.may_create_group()
                    && matches!(self.peer_extension(&peer), Some(Some(true)));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if group.is_some() {
                        if th::soft(ui, &tr("群设置"), th::LIGHT, th::ACCENT).clicked() {
                            self.open_group_menu(&peer);
                        }
                    } else if peer != "missed-calls" {
                        if group_entry
                            && th::soft(ui, &tr("发起群聊"), th::LIGHT, th::ACCENT)
                                .on_hover_text(tr("和对方一起建一个群组"))
                                .clicked()
                        {
                            self.open_group_create_with(&peer);
                        }
                        if self
                            .ib(ui, "ic_call_answer", th::GREEN, &tr("呼叫"))
                            .clicked()
                        {
                            self.place_call(&peer, false);
                        }
                        if th::soft(ui, &tr("加入黑名单"), th::LIGHT, th::SECOND).clicked() {
                            self.blacklist(&peer);
                        }
                    }
                });
            });
            ui.separator();
            if let Some(g) = group.as_ref().filter(|g| !g.notice.is_empty()) {
                let r = egui::Frame::none()
                    .fill(Color32::from_rgb(0xff, 0xf4, 0xe0))
                    .rounding(8.0)
                    .inner_margin(egui::Margin::symmetric(10.0, 6.0))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        let one: String = g.notice.replace('\n', " ").chars().take(80).collect();
                        ui.label(th::text(
                            format!("{}{one}", tr("公告：")),
                            12.5,
                            Color32::from_rgb(0x7a, 0x4a, 0x00),
                        ));
                    })
                    .response
                    .interact(egui::Sense::click());
                if r.clicked() {
                    self.open_group_menu(&peer);
                }
            }
            if !peer.starts_with(crate::groups::PREFIX) {
                self.live_banner(ui, &peer);
            }
            let msgs: Vec<Msg> = self
                .messages
                .iter()
                .filter(|m| m.peer == peer)
                .cloned()
                .collect();
            let now = records::unix_now();
            egui::ScrollArea::vertical()
                .id_salt("chat")
                .max_height((h - 250.0 - if self.show_emoji { 196.0 } else { 0.0 }).max(120.0))
                .stick_to_bottom(true)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    for m in msgs {
                        self.bubble(ui, &m, now);
                    }
                });
        }
        // the server's missed-call notices cannot be answered
        if self.chat_peer == "missed-calls" {
            ui.label(th::text(
                tr("这是服务端发来的未接来电通知，不能回复。"),
                12.0,
                th::SECOND,
            ));
            return;
        }
        // composer
        if let Some(g) = self.group_of(&self.chat_peer.clone()).cloned() {
            if let Err(why) = self.may_write(&g) {
                ui.label(th::text(why, 13.0, th::SECOND));
                return;
            }
            if let Some((_, quote)) = self.c.reply.clone() {
                ui.horizontal(|ui| {
                    ui.label(th::text(
                        format!("{}{quote}", tr("回复 ")),
                        12.5,
                        th::SECOND,
                    ));
                    if ui.small_button("×").on_hover_text(tr("取消回复")).clicked() {
                        self.c.reply = None;
                    }
                });
            }
        }
        let is_group = self.sms_to.starts_with(crate::groups::PREFIX);
        // emoji between SIP extensions; attachments, stickers and voice also need the server's file service
        let ext = self.extension_chat();
        let rich = ext
            && if is_group {
                self.file_base.is_some()
            } else {
                self.rich_enabled()
            };
        // the emoji / sticker panel opens above the box (WeChat PC): tabs 😊 and ♡
        if ext && self.show_emoji {
            self.emoji_panel(ui, rich);
        } else if !self.sms_to.is_empty()
            && !is_group
            && (!self.own_extension()
                || self.c.number_kinds.get(self.sms_to.trim()) == Some(&Some(false)))
        {
            ui.label(th::text(
                if self.own_extension() {
                    tr("对方为外线或服务号码，只能发文字短信（没有表情、附件和语音）。")
                } else {
                    tr("本机不是 SIP 分机，只能发文字短信。")
                },
                12.0,
                th::SECOND,
            ));
        }
        let n = self.sms_text.chars().count();
        if n > 70 && !is_group {
            ui.label(th::text(
                format!("{n}/500 · {}{}{}", tr("按 "), n.div_ceil(67), tr(" 条计费")),
                11.5,
                if n > 500 { th::RED } else { th::SECOND },
            ));
        }
        if self.voice_bar(ui) {
            return;
        }
        // WeChat PC: a thin line, the tool row (表情 收藏 文件 图片 位置 语音 … 语音通话 视频通话 at the right),
        // the text without a frame, and 发送(S) at the bottom right
        let icons = self.icons.clone().expect("icons load on the first frame");
        let can_send = !self.sms_to.trim().is_empty() && !self.sms_text.trim().is_empty();
        let mut send_now = false;
        let (line, _) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), egui::Sense::hover());
        ui.painter()
            .rect_filled(line, 0.0, Color32::from_rgb(0xe6, 0xe7, 0xef));
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            if ext {
                let on = self.show_emoji && self.c.emoji_tab == 0;
                if th::plain_icon(ui, &icons, "ic_msg_smile", 28.0)
                    .on_hover_text(tr("表情"))
                    .clicked()
                {
                    self.c.emoji_tab = 0;
                    self.show_emoji = !on;
                }
                if rich {
                    let on = self.show_emoji && self.c.emoji_tab == 1;
                    if th::plain_icon(ui, &icons, "ic_msg_heart", 28.0)
                        .on_hover_text(tr("收藏的表情"))
                        .clicked()
                    {
                        self.c.emoji_tab = 1;
                        self.show_emoji = !on;
                    }
                    if th::plain_icon(ui, &icons, "ic_msg_file", 28.0)
                        .on_hover_text(tr("发送文件"))
                        .clicked()
                    {
                        self.send_file_dialog();
                    }
                    if th::plain_icon(ui, &icons, "ic_msg_image", 28.0)
                        .on_hover_text(tr("发送图片或视频"))
                        .clicked()
                    {
                        self.send_media_dialog();
                    }
                }
                let r =
                    th::plain_icon(ui, &icons, "ic_msg_location", 28.0).on_hover_text(tr("位置"));
                if r.clicked() {
                    let to = self.sms_to.clone();
                    self.location_menu(&to, r.rect.left_top());
                }
                if rich
                    && th::plain_icon(ui, &icons, "ic_msg_mic", 28.0)
                        .on_hover_text(tr("录一段语音消息（最长 60 秒）"))
                        .clicked()
                    && self.c.voice.is_none()
                {
                    self.start_voice();
                }
            }
            if !is_group && !self.sms_to.trim().is_empty() {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add_space(6.0);
                    let to = self.sms_to.trim().to_string();
                    if ext
                        && th::plain_icon(ui, &icons, "ic_call_video", 28.0)
                            .on_hover_text(tr("视频通话"))
                            .clicked()
                    {
                        self.place_call(&to, true);
                    }
                    if th::plain_icon(ui, &icons, "ic_nav_call", 28.0)
                        .on_hover_text(tr("语音通话"))
                        .clicked()
                    {
                        self.place_call(&to, false);
                    }
                });
            }
        });
        let id = ui.make_persistent_id("sms-text");
        // Enter sends or makes a new line, as set (Shift+Enter / Ctrl+Enter do the other); Alt+S sends
        send_now |= self.enter_sends_now(ui, id);
        send_now |= can_send && ui.input(|i| i.modifiers.alt && i.key_pressed(egui::Key::S));
        let before = self.sms_text.chars().count();
        let r = ui.add(
            egui::TextEdit::multiline(&mut self.sms_text)
                .id(id)
                .frame(false)
                .desired_rows(4)
                .desired_width(f32::INFINITY)
                .hint_text(th::hint(&tr("请输入您要发送的消息")))
                .margin(Vec2::new(4.0, 4.0)),
        );
        // typing @ in a group opens the member list
        if is_group
            && r.changed()
            && self.sms_text.chars().count() == before + 1
            && self.sms_text.ends_with('@')
        {
            self.c.pick_mention = true;
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.add_space(4.0);
            let fg = if can_send {
                Color32::from_rgb(0x07, 0xc1, 0x60)
            } else {
                Color32::from_rgb(0xb4, 0xb6, 0xc2)
            };
            let b = ui
                .add(
                    egui::Button::new(th::text(tr("发送(S)"), 14.0, fg))
                        .fill(Color32::from_rgb(0xee, 0xef, 0xf3))
                        .stroke(egui::Stroke::NONE)
                        .rounding(6.0)
                        .min_size(Vec2::new(92.0, 32.0)),
                )
                .on_hover_text(if self.x.prefs.enter_sends {
                    tr("回车发送，Shift+Enter 换行")
                } else {
                    tr("Ctrl+Enter 发送")
                });
            if b.clicked() && can_send {
                send_now = true;
            }
        });
        if send_now {
            self.send_sms_now();
        }
    }

    /// 😊 emoji and ♡ favourite stickers, as tabs above the composer.
    fn emoji_panel(&mut self, ui: &mut egui::Ui, rich: bool) {
        egui::Frame::none()
            .fill(Color32::WHITE)
            .rounding(14.0)
            .stroke(egui::Stroke::new(
                1.0_f32,
                Color32::from_rgb(0xe3, 0xe5, 0xf2),
            ))
            .inner_margin(egui::Margin::same(8.0))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                if self.c.emoji_tab == 1 && rich {
                    let favs: Vec<Fav> = self.favorites.clone();
                    if favs.is_empty() {
                        ui.label(th::text(
                            tr("还没有收藏的表情：在图片上右键，选“收藏为表情”"),
                            12.5,
                            th::SECOND,
                        ));
                    } else {
                        let mut remove = None;
                        egui::ScrollArea::vertical()
                            .id_salt("favs")
                            .max_height(140.0)
                            .show(ui, |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    for f in &favs {
                                        let resp = match self.previews.get(&f.id).cloned() {
                                            Some(t) => ui.add(
                                                egui::ImageButton::new(egui::Image::new(
                                                    egui::load::SizedTexture::new(
                                                        t.id(),
                                                        Vec2::splat(56.0),
                                                    ),
                                                ))
                                                .frame(false)
                                                .rounding(10.0),
                                            ),
                                            None => {
                                                self.request_preview(&f.id);
                                                ui.add_sized(
                                                    [56.0, 56.0],
                                                    egui::Button::new("🖼").frame(false),
                                                )
                                            }
                                        };
                                        if resp.clicked() {
                                            self.send_sticker(f.id.clone(), f.name.clone());
                                        }
                                        resp.context_menu(|ui| {
                                            th::capsule_menu(ui);
                                            if th::danger_button(ui, &tr("移除")).clicked() {
                                                remove = Some(f.id.clone());
                                                ui.close_menu();
                                            }
                                        });
                                    }
                                });
                            });
                        if let Some(id) = remove {
                            self.remove_favorite(&id);
                        }
                    }
                } else {
                    match self.x.emoji.clone() {
                        Some(em) => {
                            egui::ScrollArea::vertical()
                                .id_salt("emoji")
                                .max_height(140.0)
                                .show(ui, |ui| {
                                    em.picker(ui, &mut self.sms_text);
                                });
                        }
                        None => {
                            ui.horizontal_wrapped(|ui| {
                                for e in EMOJI {
                                    if ui
                                        .add(
                                            egui::Button::new(RichText::new(*e).size(18.0))
                                                .frame(false),
                                        )
                                        .clicked()
                                    {
                                        self.sms_text.push_str(e);
                                    }
                                }
                            });
                        }
                    }
                }
                // the tabs, at the bottom like WeChat
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let icons = self.icons.clone().expect("icons");
                    for (i, icon, tip) in [
                        (0u8, "ic_msg_smile", tr("表情")),
                        (1u8, "ic_msg_heart", tr("收藏的表情")),
                    ] {
                        if i == 1 && !rich {
                            continue;
                        }
                        let (rect, r) =
                            ui.allocate_exact_size(Vec2::new(44.0, 30.0), egui::Sense::click());
                        if self.c.emoji_tab == i {
                            ui.painter().rect_filled(rect, 15.0, th::LIGHT);
                        }
                        icons.paint(
                            ui,
                            icon,
                            egui::Rect::from_center_size(rect.center(), Vec2::splat(20.0)),
                            if self.c.emoji_tab == i {
                                th::ACCENT
                            } else {
                                th::SECOND
                            },
                        );
                        if r.on_hover_text(tip).clicked() {
                            self.c.emoji_tab = i;
                        }
                    }
                });
            });
    }

    fn bubble(&mut self, ui: &mut egui::Ui, m: &Msg, now: u64) {
        // a change in a group (member added, renamed…) or a recalled message: a grey line in the middle
        if m.event || m.recalled {
            let line = if m.recalled {
                let who = if m.me {
                    tr("你")
                } else {
                    self.member_label(&m.peer, &m.from)
                };
                format!("{who}{}", tr(" 撤回了一条消息"))
            } else {
                crate::i18n::tr_dyn(&m.text)
            };
            ui.vertical_centered(|ui| {
                egui::Frame::none()
                    .fill(Color32::from_black_alpha(14))
                    .rounding(10.0)
                    .inner_margin(egui::Margin::symmetric(10.0, 4.0))
                    .show(ui, |ui| {
                        ui.label(th::text(
                            format!("{line}  ·  {}", records::when(m.at, now, &tr("昨天"))),
                            11.5,
                            th::SECOND,
                        ));
                    });
            });
            ui.add_space(4.0);
            return;
        }
        let group = m.peer.starts_with(crate::groups::PREFIX);
        // top-down with right/left cross alignment: the bubble is only as wide as its text
        let layout = if m.me {
            Layout::top_down(Align::Max)
        } else {
            Layout::top_down(Align::Min)
        };
        ui.with_layout(layout, |ui| {
            if group && !m.me {
                let who = self.member_label(&m.peer, &m.from);
                ui.label(th::text(who, 11.5, th::SECOND));
            }
            if !m.reply.is_empty() {
                let q: String = m.reply.chars().take(60).collect();
                ui.label(th::text(format!("「{q}」"), 11.5, th::SECOND));
            }
            let max = ui.available_width() * 0.7;
            let (fill, fg) = if m.me {
                (th::PILL_L, Color32::WHITE)
            } else {
                (th::FIELD, th::INK)
            };
            let media_k = m.file.as_ref().map(|f| self.kind_of(&f.0, &f.1, &f.2, f.3));
            let is_media = matches!(media_k.as_deref(), Some("image") | Some("video"));
            let place = if m.file.is_none() && !m.recalled && m.reply.is_empty() {
                location::parse(&m.text)
            } else {
                None
            };
            if let Some(p) = place {
                // a sent location: a card with a small map instead of the text and the link
                let r = self.place_card(ui, &p);
                if r.clicked() {
                    self.open_place(ui.ctx(), &p);
                }
                let (peer, at, me) = (m.peer.clone(), m.at, m.me);
                r.context_menu(|ui| {
                    th::capsule_menu(ui);
                    if ui.button(tr("在地图中打开")).clicked() {
                        self.open_place(ui.ctx(), &p);
                        ui.close_menu();
                    }
                    if ui.button(tr("复制坐标")).clicked() {
                        ui.ctx().copy_text(location::coords(p.lat, p.lon));
                        ui.close_menu();
                    }
                    if th::danger_button(ui, &tr("删除")).clicked() {
                        self.messages.retain(|x| {
                            !(x.peer == peer
                                && x.at == at
                                && x.me == me
                                && location::parse(&x.text).is_some())
                        });
                        self.messages_dirty = true;
                        ui.close_menu();
                    }
                });
                ui.label(th::text(
                    records::when(m.at, now, &tr("昨天")),
                    10.5,
                    th::SECOND,
                ));
            } else if is_media {
                // pictures and videos as themselves, no bubble and no file name
                self.attachment(ui, m);
                ui.label(th::text(
                    records::when(m.at, now, &tr("昨天")),
                    10.5,
                    th::SECOND,
                ));
            } else {
                let voice = m.file.as_ref().and_then(|f| {
                    chat::voice_seconds(&f.1).or(if f.2 == "audio" { Some(0) } else { None })
                });
                let probe = ui.painter().layout(
                    match &m.file {
                        Some(f) => format!("📎  {}  ·  0000 KB", f.1),
                        None => m.text.clone(),
                    },
                    egui::FontId::proportional(14.0),
                    fg,
                    max,
                );
                let pictures = self.x.emoji.as_ref().map(|e| e.count(&m.text)).unwrap_or(0) as f32;
                let inner_w = match voice {
                    Some(secs) if secs > 0 => 90.0 + (secs.min(40) as f32) * 4.0,
                    Some(_) => 200.0,
                    None => (probe.size().x + pictures * 8.0).max(40.0).min(max),
                };
                let frame = egui::Frame::none()
                    .fill(if m.mention {
                        Color32::from_rgb(0xff, 0xf1, 0xd6)
                    } else {
                        fill
                    })
                    .rounding(egui::Rounding {
                        nw: 16.0,
                        ne: 16.0,
                        sw: if m.me { 16.0 } else { 4.0 },
                        se: if m.me { 4.0 } else { 16.0 },
                    })
                    .inner_margin(egui::Margin::symmetric(12.0, 8.0))
                    .show(ui, |ui| {
                        ui.set_width(inner_w);
                        ui.vertical(|ui| {
                            if !self.attachment(ui, m) {
                                match self.x.emoji.clone() {
                                    Some(em) => em.text(
                                        ui,
                                        &m.text,
                                        14.0,
                                        if m.mention { th::INK } else { fg },
                                    ),
                                    None => {
                                        ui.label(th::text(&m.text, 14.0, fg));
                                    }
                                }
                            }
                            ui.label(th::text(
                                records::when(m.at, now, &tr("昨天")),
                                10.5,
                                if m.me {
                                    Color32::from_white_alpha(190)
                                } else {
                                    th::SECOND
                                },
                            ));
                        });
                    });
                // right click on a text: copy, delete, save the sender
                if m.file.is_none() {
                    frame
                        .response
                        .interact(egui::Sense::click())
                        .context_menu(|ui| {
                            th::capsule_menu(ui);
                            if group {
                                self.group_msg_menu(ui, m);
                            }
                            if ui.button(tr("复制内容")).clicked() {
                                ui.ctx().copy_text(m.text.clone());
                                ui.close_menu();
                            }
                            let sender = if group {
                                m.from.clone()
                            } else {
                                m.peer.clone()
                            };
                            if !m.me
                                && self.name_of(&sender).is_none()
                                && ui.button(tr("添加到联系人")).clicked()
                            {
                                self.page = Page::Contacts;
                                self.contact_sel = None;
                                self.contact_edit = Contact {
                                    numbers: vec![sender.clone()],
                                    ..Default::default()
                                };
                                self.editing = true;
                                ui.close_menu();
                            }
                            if ui.button(tr("删除")).clicked() {
                                if let Some(i) = self.messages.iter().position(|x| x == m) {
                                    self.messages.remove(i);
                                    self.messages_dirty = true;
                                }
                                ui.close_menu();
                            }
                        });
                }
            }
            if m.me && m.state == 1 {
                ui.label(th::text(
                    if m.note.is_empty() {
                        tr("发送中…")
                    } else {
                        format!("{}…", m.note)
                    },
                    11.0,
                    th::SECOND,
                ));
            }
            // 未读 / 已读 as the server reports them (docs/server/未读已读与离线消息.md); 已发送 without a receipt
            if m.me && m.state == 3 {
                ui.label(th::text(
                    tr("暂时连不上服务端，恢复后自动发送"),
                    11.0,
                    th::SECOND,
                ));
            } else if m.me && m.state == 0 && !group && !m.recalled && !m.sstate.is_empty() {
                let read = m.seen || m.sstate == "read";
                ui.label(th::text(
                    if read {
                        tr("已读")
                    } else if m.srv_receipt {
                        tr("未读")
                    } else {
                        tr("已发送")
                    },
                    11.0,
                    if read || !m.srv_receipt {
                        th::SECOND
                    } else {
                        th::ACCENT
                    },
                ));
            }
            if m.me && m.state == 2 && m.file.is_some() {
                let why = if m.note.is_empty() {
                    tr("未送达")
                } else {
                    m.note.clone()
                };
                if th::soft(
                    ui,
                    &format!("{why} · {}", tr("点击重新发送")),
                    th::LIGHT,
                    th::RED,
                )
                .clicked()
                {
                    self.resend_attachment(m);
                }
            } else if m.me && m.state == 2 && group {
                let why = if m.note.is_empty() {
                    tr("未送达")
                } else {
                    m.note.clone()
                };
                if th::soft(
                    ui,
                    &format!("{why} · {}", tr("点击重新发送")),
                    th::LIGHT,
                    th::RED,
                )
                .clicked()
                {
                    let (to, text) = (m.peer.clone(), m.text.clone());
                    if let Some(i) = self.messages.iter().position(|x| x == m) {
                        self.messages.remove(i);
                        self.messages_dirty = true;
                    }
                    self.send_group_text(&to, &text);
                }
            } else if m.me
                && m.state == 2
                && m.file.is_none()
                && th::soft(
                    ui,
                    &format!(
                        "{} · {}",
                        if m.note.is_empty() {
                            tr("未送达")
                        } else {
                            m.note.clone()
                        },
                        tr("点击重新发送")
                    ),
                    th::LIGHT,
                    th::RED,
                )
                .clicked()
            {
                let (to, text) = (m.peer.clone(), m.text.clone());
                if let Some(i) = self.messages.iter().position(|x| x == m) {
                    self.messages.remove(i);
                }
                self.send_text(&to, &text);
            } else if m.me && m.state == 2 {
                ui.label(th::text(tr("未送达"), 11.0, th::RED));
            }
        });
        ui.add_space(4.0);
    }

    // ------------------------------------------------------------ 联系人

    fn contacts_page(&mut self, ui: &mut egui::Ui) {
        let h = ui.available_height();
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(Vec2::new(270.0, h), Layout::top_down(Align::Min), |ui| {
                th::card(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.set_min_height(h - 40.0);
                    ui.horizontal(|ui| {
                        th::title(ui, tr("联系人"));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            self.manage_button(ui, 2);
                            if th::soft(ui, &tr("＋ 新建"), th::LIGHT, th::ACCENT).clicked() {
                                self.contact_sel = None;
                                self.contact_edit = Contact {
                                    numbers: vec![String::new()],
                                    ..Default::default()
                                };
                                self.editing = true;
                            }
                        });
                    });
                    ui.add(
                        egui::TextEdit::singleline(&mut self.contact_search)
                            .hint_text(th::hint(&tr("搜索姓名或号码")))
                            .margin(Vec2::new(12.0, 8.0))
                            .desired_width(f32::INFINITY),
                    );
                    let q = self.contact_search.trim().to_lowercase();
                    let mut order: Vec<usize> = (0..self.contacts.len())
                        .filter(|&i| {
                            let c = &self.contacts[i];
                            q.is_empty()
                                || c.name.to_lowercase().contains(&q)
                                || c.numbers.iter().any(|n| n.contains(&q))
                                || c.company.to_lowercase().contains(&q)
                        })
                        .collect();
                    order.sort_by(|&a, &b| self.contacts[a].name.cmp(&self.contacts[b].name));
                    if self.contacts.is_empty() {
                        ui.label(th::text(tr("还没有联系人，请新建"), 13.0, th::SECOND));
                    }
                    if self.e.managing == Some(2) {
                        self.select_bar(ui, order.iter().map(|i| i.to_string()).collect());
                    }
                    if let Some(keys) = self
                        .e
                        .delete_now
                        .take()
                        .filter(|_| self.e.managing == Some(2))
                    {
                        let mut i = 0usize;
                        self.contacts.retain(|_| {
                            i += 1;
                            !keys.contains(&(i - 1).to_string())
                        });
                        self.save_contacts_synced();
                        self.contact_sel = None;
                        self.editing = false;
                        self.e.managing = None;
                        return;
                    }
                    egui::ScrollArea::vertical()
                        .id_salt("contacts")
                        .show(ui, |ui| {
                            for i in order {
                                let c = self.contacts[i].clone();
                                if self.e.managing == Some(2) {
                                    ui.horizontal(|ui| {
                                        self.select_box(ui, &i.to_string());
                                        ui.label(th::strong(&c.name, 13.5, th::INK));
                                    });
                                    continue;
                                }
                                let selected = self.contact_sel == Some(i);
                                let resp = egui::Frame::none()
                                    .fill(if selected {
                                        th::LIGHT
                                    } else {
                                        Color32::TRANSPARENT
                                    })
                                    .rounding(14.0)
                                    .inner_margin(egui::Margin::same(8.0))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        ui.horizontal(|ui| {
                                            self.face_contact(ui, &c, 36.0);
                                            ui.vertical(|ui| {
                                                ui.label(th::strong(&c.name, 14.0, th::INK));
                                                ui.label(th::text(
                                                    c.numbers.first().cloned().unwrap_or_default(),
                                                    12.0,
                                                    th::SECOND,
                                                ));
                                            });
                                        });
                                    })
                                    .response
                                    .interact(egui::Sense::click());
                                if resp.clicked() {
                                    self.contact_sel = Some(i);
                                    self.contact_edit = c.clone();
                                    self.editing = false;
                                }
                            }
                        });
                });
            });
            ui.add_space(12.0);
            ui.vertical(|ui| {
                th::card(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.set_min_height(h - 40.0);
                    self.contact_detail(ui);
                });
            });
        });
    }

    fn contact_detail(&mut self, ui: &mut egui::Ui) {
        if self.contact_sel.is_none() && !self.editing {
            ui.add_space(80.0);
            ui.vertical_centered(|ui| {
                ui.label(th::text(tr("选择联系人，或点“＋ 新建”"), 14.0, th::SECOND))
            });
            return;
        }
        if !self.editing {
            let c = self.contact_edit.clone();
            ui.vertical_centered(|ui| {
                self.face_contact(ui, &c, 72.0);
                ui.label(th::strong(&c.name, 22.0, th::INK));
                if !c.company.is_empty() {
                    ui.label(th::text(&c.company, 13.0, th::SECOND));
                }
            });
            ui.add_space(8.0);
            for n in c.numbers.iter().filter(|n| !n.trim().is_empty()) {
                egui::Frame::none()
                    .fill(th::FIELD)
                    .rounding(14.0)
                    .inner_margin(egui::Margin::symmetric(14.0, 8.0))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.label(th::strong(n, 16.0, th::INK));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if self
                                    .ib(ui, "ic_message", th::ACCENT, &tr("发短信"))
                                    .clicked()
                                {
                                    self.open_chat(n);
                                }
                                if self
                                    .ib(ui, "ic_call_video", th::ACCENT, &tr("视频通话"))
                                    .clicked()
                                {
                                    self.place_call(n, true);
                                }
                                if self
                                    .ib(ui, "ic_call_answer", th::GREEN, &tr("呼叫"))
                                    .clicked()
                                {
                                    self.place_call(n, false);
                                }
                            });
                        });
                    });
            }
            let rows = [
                (tr("职位"), c.title.clone()),
                (tr("邮箱"), c.email.clone()),
                (tr("住址"), c.address.clone()),
                (tr("博客"), c.blog.clone()),
                (tr("生日"), c.birthday.clone()),
                (tr("备注"), c.note.clone()),
                (
                    tr("来电铃声"),
                    if c.ring.is_empty() {
                        String::new()
                    } else {
                        crate::i18n::tr_dyn(&crate::tones::label(crate::tones::Kind::Ring, &c.ring))
                    },
                ),
                (
                    tr("等待音"),
                    if c.wait.is_empty() {
                        String::new()
                    } else {
                        crate::i18n::tr_dyn(&crate::tones::label(crate::tones::Kind::Wait, &c.wait))
                    },
                ),
            ];
            for (k, v) in rows.iter().filter(|(_, v)| !v.is_empty()) {
                ui.horizontal(|ui| {
                    ui.label(th::text(k, 12.5, th::SECOND));
                    ui.label(th::text(v, 13.5, th::INK));
                });
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if th::soft(ui, &tr("编辑"), th::LIGHT, th::ACCENT).clicked() {
                    self.editing = true;
                }
                if th::soft(ui, &tr("删除"), th::LIGHT, th::RED).clicked() {
                    if let Some(i) = self.contact_sel.take() {
                        if i < self.contacts.len() {
                            self.contacts.remove(i);
                            self.save_contacts_synced();
                        }
                    }
                }
            });
            return;
        }
        th::title(
            ui,
            if self.contact_sel.is_some() {
                tr("编辑联系人")
            } else {
                tr("新建联系人")
            },
        );
        let mut e = self.contact_edit.clone();
        ui.horizontal(|ui| {
            self.face_contact(ui, &e, 56.0);
            ui.vertical(|ui| {
                if th::soft(
                    ui,
                    &tr(if e.photo.is_empty() {
                        "设置头像"
                    } else {
                        "更换头像"
                    }),
                    th::LIGHT,
                    th::ACCENT,
                )
                .clicked()
                {
                    if let Some(f) = self.pick_photo() {
                        e.photo = f;
                    }
                }
                if !e.photo.is_empty()
                    && th::soft(ui, &tr("移除头像"), th::LIGHT, th::SECOND).clicked()
                {
                    e.photo.clear();
                }
            });
        });
        th::field(ui, &tr("姓名"), &mut e.name, false, "");
        ui.label(th::text(tr("号码"), 12.5, th::SECOND));
        let mut remove = None;
        for (i, n) in e.numbers.iter_mut().enumerate() {
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(n)
                        .hint_text(th::hint(&tr("手机号码或分机")))
                        .margin(Vec2::new(12.0, 8.0))
                        .desired_width(ui.available_width() - 44.0),
                );
                if ui.button("×").on_hover_text(tr("移除这个号码")).clicked() {
                    remove = Some(i);
                }
            });
        }
        if let Some(i) = remove {
            e.numbers.remove(i);
        }
        if th::soft(ui, &tr("＋ 添加号码"), th::LIGHT, th::ACCENT).clicked() {
            e.numbers.push(String::new());
        }
        ui.columns(2, |c| {
            th::field(&mut c[0], &tr("公司"), &mut e.company, false, "");
            th::field(&mut c[1], &tr("职位"), &mut e.title, false, "");
        });
        ui.columns(2, |c| {
            th::field(&mut c[0], &tr("邮箱"), &mut e.email, false, "");
            th::field(
                &mut c[1],
                &tr("生日"),
                &mut e.birthday,
                false,
                &tr("例如 1990-01-31"),
            );
        });
        th::field(ui, &tr("住址"), &mut e.address, false, "");
        th::field(ui, &tr("博客"), &mut e.blog, false, "");
        th::field(ui, &tr("备注"), &mut e.note, false, "");
        ui.columns(2, |c| {
            Self::tone_combo(
                &mut c[0],
                &tr("来电铃声"),
                crate::tones::Kind::Ring,
                &mut e.ring,
                true,
            );
            Self::tone_combo(
                &mut c[1],
                &tr("等待音"),
                crate::tones::Kind::Wait,
                &mut e.wait,
                true,
            );
        });
        self.contact_edit = e;
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let ok = !self.contact_edit.name.trim().is_empty()
                && self
                    .contact_edit
                    .numbers
                    .iter()
                    .any(|n| !n.trim().is_empty());
            if th::primary(ui, &tr("保存"), ok, 96.0).clicked() {
                let mut c = self.contact_edit.clone();
                c.name = c.name.trim().to_string();
                c.numbers = c
                    .numbers
                    .iter()
                    .map(|n| n.trim().to_string())
                    .filter(|n| !n.is_empty())
                    .collect();
                // a new contact with the same name as one already saved: offer to merge (like the phone)
                let same = if self.contact_sel.is_none() {
                    self.contacts.iter().position(|x| x.name == c.name)
                } else {
                    None
                };
                if let Some(j) = same {
                    self.e.merge = Some((c.clone(), j));
                } else {
                    match self.contact_sel {
                        Some(i) if i < self.contacts.len() => self.contacts[i] = c.clone(),
                        _ => {
                            self.contacts.push(c.clone());
                            self.contact_sel = Some(self.contacts.len() - 1);
                        }
                    }
                    self.contact_edit = c;
                    self.save_contacts_synced();
                    self.editing = false;
                }
            }
            if th::soft(ui, &tr("取消"), th::LIGHT, th::SECOND).clicked() {
                self.editing = false;
                if let Some(i) = self.contact_sel {
                    if let Some(c) = self.contacts.get(i) {
                        self.contact_edit = c.clone();
                    }
                }
            }
        });
    }

    // ------------------------------------------------------------ 设置

    // ------------------------------------------------------------ 更多

    /// 更多: the same entries as the phone (语音留言 …), as a centred list.
    fn more_page(&mut self, ui: &mut egui::Ui, icons: &Icons) {
        if self.x.sub == more::Sub::Voicemail {
            return self.voicemail_page(ui);
        }
        egui::ScrollArea::vertical().show(ui, |ui| {
            th::centered(ui, 860.0, |ui| {
                if th::entry(
                    ui,
                    icons,
                    "ic_call_record",
                    &tr("语音留言"),
                    &tr("查看、播放、管理服务器上的语音留言"),
                )
                .clicked()
                {
                    self.x.sub = more::Sub::Voicemail;
                    self.start_voicemail();
                }
            });
        });
    }

    /// 关于 LineFacet (设置 › 关于, like the phone): two columns when the window is wide.
    pub(super) fn about_page(&mut self, ui: &mut egui::Ui, icons: &Icons) {
        self.back_row(ui, &tr("关于 LineFacet"));
        egui::ScrollArea::vertical().show(ui, |ui| {
            th::centered(ui, 1240.0, |ui| {
                let wide = ui.available_width() >= 980.0;
                if wide {
                    ui.columns(2, |c| {
                        self.about_card(&mut c[0], icons);
                        c[0].add_space(12.0);
                        self.update_card(&mut c[0]);
                        c[0].add_space(12.0);
                        self.this_computer_card(&mut c[0]);
                        self.author_card(&mut c[1]);
                        c[1].add_space(12.0);
                        self.log_card(&mut c[1]);
                    });
                } else {
                    self.about_card(ui, icons);
                    ui.add_space(12.0);
                    self.update_card(ui);
                    ui.add_space(12.0);
                    self.author_card(ui);
                    ui.add_space(12.0);
                    self.this_computer_card(ui);
                    ui.add_space(12.0);
                    self.log_card(ui);
                }
            });
        });
    }

    fn about_card(&mut self, ui: &mut egui::Ui, icons: &Icons) {
        th::card(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                if let Some(t) = icons.get("logo_96") {
                    ui.add(egui::Image::new(egui::load::SizedTexture::new(
                        t.id(),
                        Vec2::splat(56.0),
                    )));
                }
                ui.vertical(|ui| {
                    ui.label(th::strong(tr("关于 LineFacet"), 18.0, th::INK));
                    ui.label(th::text(
                        format!(
                            "{}{} · {} {}",
                            tr("版本 "),
                            env!("CARGO_PKG_VERSION"),
                            std::env::consts::OS,
                            std::env::consts::ARCH
                        ),
                        12.5,
                        th::SECOND,
                    ));
                    ui.label(th::text(
                        tr("本软件由戴戴的Linux强力驱动"),
                        12.5,
                        th::SECOND,
                    ));
                });
            });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if th::soft(ui, &tr("打开下载文件夹"), th::LIGHT, th::ACCENT).clicked() {
                    open_folder(ui.ctx(), &crate::paths::downloads());
                }
                if th::soft(ui, &tr("打开数据文件夹"), th::LIGHT, th::ACCENT).clicked() {
                    open_folder(ui.ctx(), &crate::paths::data_dir());
                }
            });
            if !self.fonts_ok {
                ui.label(th::text(
                    tr("没有找到中文字体，中文可能显示为方块。请安装 Noto Sans CJK 或文泉驿字体。"),
                    12.5,
                    th::RED,
                ));
            }
        });
    }

    fn this_computer_card(&mut self, ui: &mut egui::Ui) {
        th::card(ui, |ui| {
            ui.set_width(ui.available_width());
            th::title(ui, tr("本机信息"));
            self.device_card(ui);
            ui.horizontal(|ui| {
                ui.label(th::text(tr("位置"), 12.5, th::INK));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    // not allowed / switched off: straight to the system's location settings
                    if matches!(
                        self.x.loc,
                        crate::device::Loc::Denied | crate::device::Loc::Off
                    ) && th::soft(ui, &tr("打开定位设置"), th::LIGHT, th::ACCENT).clicked()
                    {
                        crate::device::open_settings();
                    }
                    if !matches!(self.x.loc, crate::device::Loc::Searching)
                        && !matches!(self.x.loc, crate::device::Loc::On(_))
                        && th::soft(ui, &tr("重新定位"), th::LIGHT, th::ACCENT).clicked()
                    {
                        self.x.loc = crate::device::Loc::Searching;
                        self.relocate();
                    }
                    ui.label(th::text(
                        crate::i18n::tr_dyn(&self.x.loc.text()),
                        12.5,
                        th::SECOND,
                    ));
                });
            });
            ui.horizontal(|ui| {
                if th::soft(ui, &tr("使用条款与隐私说明"), th::LIGHT, th::ACCENT).clicked()
                {
                    self.open_terms();
                }
            });
        });
    }

    fn log_card(&mut self, ui: &mut egui::Ui) {
        th::card(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                th::title(ui, tr("运行日志"));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    self.log_buttons(ui);
                    if th::soft(ui, &tr("复制"), th::LIGHT, th::ACCENT).clicked() {
                        ui.ctx().copy_text(self.log.join("\n"));
                        self.status = tr("已复制");
                    }
                });
            });
            egui::Frame::none()
                .fill(th::FIELD)
                .rounding(12.0)
                .inner_margin(egui::Margin::same(10.0))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    egui::ScrollArea::vertical()
                        .max_height(360.0)
                        .stick_to_bottom(true)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            for line in &self.log {
                                ui.label(RichText::new(line).monospace().size(12.0).color(th::INK));
                            }
                        });
                });
        });
    }

    // ------------------------------------------------------------ call screen

    fn call_screen(&mut self, ctx: &egui::Context, icons: &Icons) {
        if self.in_call || self.incoming.is_some() || self.dialing {
            ctx.request_repaint_after(Duration::from_millis(500)); // the clock
        }
        egui::CentralPanel::default().frame(egui::Frame::none()).show(ctx, |ui| {
            let full = ui.max_rect();
            if !self.paint_backdrop(ui, full) {
                th::gradient(ui.painter(), full, 0.0, th::CALL_TOP, th::CALL_BOTTOM, Dir::Vertical);
            }
            let white = Color32::WHITE;
            let soft_white = Color32::from_white_alpha(200);
            let incoming = self.incoming.as_ref().map(|i| (i.from.clone(), i.video));
            let peer = incoming.as_ref().map(|(f, _)| f.clone()).unwrap_or_else(|| self.call_peer.clone());
            let conf = self.conference.clone();
            let name = match &conf {
                Some(c) if !c.room.is_empty() => format!("{} {}", tr("会议室"), c.room),
                Some(_) => tr("多方会议"),
                None => self.label_of(&peer),
            };
            let line = if let Some((from, video)) = &incoming {
                if conf.is_some() {
                    format!("{} {}", self.label_of(from), tr("邀请您参加会议"))
                } else if *video {
                    tr("视频来电")
                } else {
                    tr("来电")
                }
            } else if self.in_call {
                let secs = self.call_started.map(|t| t.elapsed().as_secs()).unwrap_or(0);
                let mut s = mmss(secs);
                if let Some(c) = &conf {
                    s = format!("{s} · {} {}", c.count(&["joined", ""]), tr("人在会议中"));
                }
                if self.muted {
                    s = format!("{s} · {}", tr("已静音"));
                }
                s
            } else if self.x.failed_until.is_some() && !self.dialing {
                if self.x.failed_text.is_empty() { tr("未接通") } else { self.x.failed_text.clone() }
            } else if self.x.ringback.is_some() {
                tr("对方振铃…")
            } else {
                tr("正在呼叫…")
            };
            let line = if self.x.on_hold && self.in_call { format!("{line} · {}", tr("已保持")) } else { line };
            let line = if self.x.recording && self.in_call { format!("{line} · {}", tr("录音中")) } else { line };
            // video shows while either side sends a picture; each side decides only about its own camera
            let video_on = self.in_call && (self.video.is_some() || self.remote_tex.is_some());
            let remote_pic = self.remote_tex.clone().filter(|_| self.x.video_recv);
            if video_on {
                // the picture over the whole window, same shape: filled (edges cut off) unless that would
                // cut off more than a quarter of it; double click switches between filled and whole
                ui.painter().rect_filled(full, 0.0, Color32::from_rgb(0x0b, 0x0d, 0x18));
                let fit_id = egui::Id::new("call-video-whole");
                let whole_wanted: Option<bool> = ctx.data(|d| d.get_temp(fit_id));
                match &remote_pic {
                    Some(t) => {
                        let s = t.size_vec2();
                        let cover = (full.width() / s.x).max(full.height() / s.y);
                        let fit = (full.width() / s.x).min(full.height() / s.y);
                        let whole = conf.is_some() || whole_wanted.unwrap_or(fit / cover < 0.75);
                        if whole {
                            let img = egui::Rect::from_center_size(full.center(), s * fit);
                            ui.painter().image(t.id(), img, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
                        } else {
                            let shown = Vec2::new(full.width() / (s.x * cover), full.height() / (s.y * cover));
                            let uv = egui::Rect::from_center_size(egui::pos2(0.5, 0.5), shown);
                            ui.painter().image(t.id(), full, uv, Color32::WHITE);
                        }
                    }
                    None => {
                        ui.painter().text(
                            full.center(),
                            egui::Align2::CENTER_CENTER,
                            if self.x.video_recv { tr("正在等待对方画面…") } else { tr("对方没有打开视频") },
                            egui::FontId::proportional(16.0),
                            soft_white,
                        );
                    }
                }
                let dbl = ui.interact(full, egui::Id::new("call-video-area"), egui::Sense::click());
                if let Some(t) = remote_pic.as_ref().filter(|_| dbl.double_clicked()) {
                    let s = t.size_vec2();
                    let cover = (full.width() / s.x).max(full.height() / s.y);
                    let fit = (full.width() / s.x).min(full.height() / s.y);
                    let now_whole = whole_wanted.unwrap_or(fit / cover < 0.75);
                    ctx.data_mut(|d| d.insert_temp(fit_id, !now_whole));
                }
                // shades so the name and the buttons stay readable over any picture
                th::gradient(ui.painter(), egui::Rect::from_min_max(full.min, egui::pos2(full.max.x, full.min.y + 110.0)), 0.0, Color32::from_black_alpha(120), Color32::TRANSPARENT, Dir::Vertical);
                th::gradient(ui.painter(), egui::Rect::from_min_max(egui::pos2(full.min.x, full.max.y - 170.0), full.max), 0.0, Color32::TRANSPARENT, Color32::from_black_alpha(150), Dir::Vertical);
                if conf.is_none() && self.x.video_send {
                    if let Some(l) = &self.local_tex {
                        let ls = l.size_vec2();
                        let lk = 200.0 / ls.x.max(1.0);
                        let r = egui::Rect::from_min_size(egui::pos2(full.max.x - ls.x * lk - 18.0, full.min.y + 18.0), ls * lk);
                        ui.painter().image(l.id(), r, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
                        ui.painter().rect_stroke(r, 10.0, egui::Stroke::new(2.0_f32, Color32::from_white_alpha(180)));
                    }
                }
            }
            if video_on {
                // the window itself full screen (F11 or this button; Esc leaves)
                let fs = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
                let b = egui::Rect::from_min_size(full.min + Vec2::new(18.0, 18.0), Vec2::new(86.0, 32.0));
                let r = ui.put(b, egui::Button::new(th::text(if fs { tr("退出全屏") } else { tr("全屏") }, 13.0, white)).fill(Color32::from_black_alpha(90)).rounding(16.0));
                let key = ctx.input(|i| i.key_pressed(egui::Key::F11));
                let esc = fs && ctx.input(|i| i.key_pressed(egui::Key::Escape));
                if r.on_hover_text(tr("F11 切换全屏，双击画面切换铺满 / 完整")).clicked() || key || esc {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(!fs));
                }
            }
            let mut inner = full.shrink2(Vec2::new(28.0, 22.0));
            // members on the right during a conference
            if conf.is_some() && self.in_call && inner.width() > 760.0 {
                let side = egui::Rect::from_min_max(egui::pos2(inner.max.x - 300.0, inner.min.y), inner.max);
                inner.max.x -= 316.0;
                ui.allocate_new_ui(egui::UiBuilder::new().max_rect(side), |ui| self.members_panel(ui));
            }
            ui.allocate_new_ui(egui::UiBuilder::new().max_rect(inner), |ui| {
                ui.vertical_centered(|ui| {
                    if video_on {
                        ui.label(th::strong(&name, 20.0, white));
                        ui.label(th::text(&line, 13.0, soft_white));
                    } else {
                        ui.add_space((ui.available_height() * 0.12).min(80.0));
                        self.face(ui, &peer, &name, 112.0);
                        ui.add_space(10.0);
                        ui.label(th::strong(&name, 30.0, white));
                        if name != peer && !peer.contains('*') {
                            ui.label(th::text(&peer, 15.0, soft_white));
                        }
                        ui.add_space(4.0);
                        ui.label(th::text(&line, 16.0, soft_white));
                        if conf.is_some() && self.in_call && full.width() <= 760.0 + 56.0 {
                            ui.add_space(10.0);
                            ui.allocate_ui_with_layout(Vec2::new(360.0, 260.0), Layout::top_down(Align::Min), |ui| self.members_panel(ui));
                        }
                    }
                });
                // in-call keypad (DTMF, like the phone's 拨号键)
                if self.x.keypad && self.in_call {
                    let pad = egui::Rect::from_center_size(egui::pos2(inner.center().x, inner.max.y - 270.0), Vec2::new(300.0, 250.0));
                    ui.allocate_new_ui(egui::UiBuilder::new().max_rect(pad), |ui| {
                        ui.vertical_centered(|ui| {
                            ui.label(th::strong(if self.x.dtmf_typed.is_empty() { " ".to_string() } else { self.x.dtmf_typed.clone() }, 22.0, white));
                            for row in KEYS.chunks(3) {
                                ui.horizontal(|ui| {
                                    for (digit, _) in row {
                                        let b = egui::Button::new(th::strong(*digit, 20.0, white))
                                            .fill(Color32::from_white_alpha(36))
                                            .rounding(22.0)
                                            .min_size(Vec2::new(92.0, 44.0));
                                        if ui.add(b).clicked() {
                                            let c = digit.chars().next().unwrap_or('0');
                                            self.send(Command::Dtmf(c));
                                            self.key_tone(c);
                                            self.x.dtmf_typed.push(c);
                                        }
                                    }
                                });
                            }
                        });
                    });
                }
                // bottom controls
                let bottom = egui::Rect::from_min_max(egui::pos2(inner.min.x, inner.max.y - (if self.show_add { 150.0 } else { 100.0 })), inner.max);
                ui.allocate_new_ui(egui::UiBuilder::new().max_rect(bottom), |ui| {
                    if self.show_add && self.in_call {
                        ui.vertical_centered(|ui| {
                            ui.horizontal(|ui| {
                                ui.add_space(((ui.available_width() - 420.0) / 2.0).max(0.0));
                                ui.add(egui::TextEdit::singleline(&mut self.conf_input).hint_text(th::hint(&tr("分机号，用逗号隔开"))).margin(Vec2::new(12.0, 8.0)).desired_width(300.0));
                                let label = if self.conference.is_some() { tr("邀请") } else { tr("转为会议") };
                                if th::primary(ui, &label, true, 100.0).on_hover_text(if self.conference.is_some() { String::new() } else { tr("会先结束当前通话，约 1 秒后重新呼叫对方和新成员进入会议。") }).clicked() {
                                    self.add_people();
                                    self.show_add = false;
                                }
                            });
                        });
                        ui.add_space(6.0);
                    }
                    ui.horizontal(|ui| {
                        let mut buttons: Vec<(&str, String, Color32, Color32, u8)> = Vec::new(); // icon, label, fill, tint, action
                        if incoming.is_some() {
                            buttons.push(("ic_call_hangup", tr("拒接"), th::CALL_RED, white, 1));
                            if incoming.as_ref().map(|i| i.1).unwrap_or(false) {
                                buttons.push(("ic_call_video", tr("视频接听"), th::GREEN, white, 3));
                            }
                            buttons.push(("ic_call_answer", tr("接听"), th::GREEN, white, 2));
                        } else if self.in_call {
                            buttons.push((if self.muted { "ic_call_mic_off" } else { "ic_call_mic" }, tr(if self.muted { "取消静音" } else { "静音" }), if self.muted { white } else { th::idle() }, if self.muted { th::DARK } else { white }, 4));
                            // our own camera: open it (asks the other side to open its own too) or close it;
                            // closing ours does not stop the other side's picture
                            if self.x.video_waiting {
                                buttons.push(("ic_call_video", tr("取消请求"), white, th::DARK, 30));
                            } else if self.video.is_some() && self.x.video_send {
                                buttons.push(("ic_call_camera_off", tr("关闭视频"), th::idle(), white, 7));
                            } else if conf::is_extension(&self.call_peer) || self.conference.is_some() {
                                // not for outside numbers (server doc 分机视频通话)
                                buttons.push(("ic_call_video", tr("视频"), th::idle(), white, 5));
                            }
                            let can_add = self.conf_caps.is_some() && (self.conference.is_some() || conf::is_extension(&self.call_peer));
                            if can_add {
                                buttons.push(("ic_call_add_person", tr("加人"), if self.show_add { white } else { th::idle() }, if self.show_add { th::DARK } else { white }, 8));
                            }
                            if self.conference.as_ref().map(|c| c.owner == self.own()).unwrap_or(false) {
                                buttons.push(("ic_call_people", tr("结束会议"), th::idle(), white, 9));
                            }
                            buttons.push(("ic_call_keypad", tr("键盘"), if self.x.keypad { white } else { th::idle() }, if self.x.keypad { th::DARK } else { white }, 11));
                            buttons.push(("ic_call_hold", tr(if self.x.on_hold { "取消保持" } else { "保持" }), if self.x.on_hold { white } else { th::idle() }, if self.x.on_hold { th::DARK } else { white }, 10));
                            buttons.push(("ic_call_record", tr(if self.x.recording { "停止录音" } else { "录音" }), if self.x.recording { white } else { th::idle() }, if self.x.recording { th::RED } else { white }, 12));
                            buttons.push(("ic_call_hangup", tr("挂断"), th::CALL_RED, white, 1));
                        } else if self.x.failed_until.is_some() && !self.dialing {
                            buttons.push(("ic_call_hangup", tr("挂断"), th::CALL_RED, white, 13));
                        } else {
                            buttons.push(("ic_call_hangup", tr("取消"), th::CALL_RED, white, 1));
                        }
                        let total = buttons.len() as f32 * 92.0;
                        ui.add_space(((ui.available_width() - total) / 2.0).max(0.0));
                        for (icon, label, fill, tint, act) in buttons {
                            let d = if act <= 3 { 66.0 } else { 58.0 };
                            if th::round(ui, icons, icon, &label, d, fill, tint, white).clicked() {
                                self.call_action(act);
                            }
                            ui.add_space(16.0);
                        }
                    });
                });
            });
        });
    }

    fn call_action(&mut self, act: u8) {
        match act {
            1 => {
                if self.incoming.is_some() {
                    self.send(Command::Decline);
                    self.end_call(tr("已拒接"));
                } else {
                    self.hang_up();
                }
            }
            2 | 3 => {
                self.ringer = None;
                self.send(Command::Answer {
                    video: (act == 3).then_some(40002),
                });
                self.call_video = act == 3;
                self.incoming = None;
                self.in_call = true;
                self.call_started
                    .get_or_insert_with(std::time::Instant::now);
            }
            4 => {
                self.muted = !self.muted;
                if let Some(a) = &self.audio {
                    a.set_muted(self.muted || self.x.on_hold);
                }
            }
            5 => {
                self.x.video_retry = None;
                self.x.video_asking = true;
                self.send(Command::AddVideo { video: 40002 });
            }
            30 => self.send(Command::CancelVideo),
            6 => {
                self.camera_off = !self.camera_off;
                if let Some(v) = &self.video {
                    v.set_camera_off(self.camera_off);
                }
            }
            7 => self.send(Command::DropVideo),
            8 => self.show_add = !self.show_add,
            9 => self.conference_control(conf::end_body()),
            10 => {
                let on = !self.x.on_hold;
                self.send(Command::Hold(on));
            }
            11 => {
                self.x.keypad = !self.x.keypad;
                self.x.dtmf_typed.clear();
            }
            12 => {
                self.x.recording = !self.x.recording;
                if let Some(a) = &self.audio {
                    a.set_recording(self.x.recording);
                }
            }
            13 => {
                self.x.failed_until = None;
                self.x.failed_prompt = None;
                self.x.failed_text.clear();
            }
            _ => {}
        }
    }

    /// Conference members on the call screen (translucent card), with the owner's controls.
    fn members_panel(&mut self, ui: &mut egui::Ui) {
        let Some(c) = self.conference.clone() else {
            return;
        };
        let own = self.own();
        let host = c.owner == own;
        egui::Frame::none()
            .fill(Color32::from_white_alpha(30))
            .rounding(18.0)
            .inner_margin(egui::Margin::same(14.0))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(th::strong(
                    format!("{} · {}", tr("会议成员"), c.members.len()),
                    15.0,
                    Color32::WHITE,
                ));
                egui::ScrollArea::vertical()
                    .max_height(ui.available_height().max(120.0))
                    .show(ui, |ui| {
                        for m in &c.members {
                            ui.horizontal(|ui| {
                                self.face(ui, &m.number, &self.label_of(&m.number), 30.0);
                                ui.vertical(|ui| {
                                    let mut title = self.label_of(&m.number);
                                    if m.number == own {
                                        title.push_str(&format!(" · {}", tr("我")));
                                    }
                                    if m.number == c.owner {
                                        title.push_str(&format!(" · {}", tr("主持人")));
                                    }
                                    ui.label(th::text(title, 13.5, Color32::WHITE));
                                    let mut sub = member_state(&m.state);
                                    if m.muted {
                                        sub = format!("{sub} · {}", tr("已静音"));
                                    }
                                    if m.video {
                                        sub = format!("{sub} · 🎥");
                                    }
                                    ui.label(th::text(
                                        sub.trim_start_matches(" · ").to_string(),
                                        11.5,
                                        Color32::from_white_alpha(190),
                                    ));
                                });
                                if m.number == own {
                                    return;
                                }
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    let w = Color32::from_white_alpha(60);
                                    if host && m.state == "joined" {
                                        if th::soft(ui, &tr("移出"), w, Color32::WHITE).clicked()
                                        {
                                            self.conference_control(conf::remove_body(&m.number));
                                        }
                                        if th::soft(
                                            ui,
                                            &tr(if m.muted { "取消静音" } else { "静音" }),
                                            w,
                                            Color32::WHITE,
                                        )
                                        .clicked()
                                        {
                                            self.conference_control(conf::mute_body(
                                                &m.number, !m.muted,
                                            ));
                                        }
                                    }
                                    if !matches!(
                                        m.state.as_str(),
                                        "joined" | "calling" | "ringing" | ""
                                    ) && th::soft(ui, &tr("再次呼叫"), w, Color32::WHITE)
                                        .clicked()
                                    {
                                        self.conference_control(conf::invite_body(
                                            std::slice::from_ref(&m.number),
                                        ));
                                    }
                                });
                            });
                        }
                    });
            });
    }
}

/// Open a folder in the system file manager.
pub(super) fn open_folder(ctx: &egui::Context, p: &std::path::Path) {
    let url = if cfg!(windows) {
        format!("file:///{}", p.display().to_string().replace('\\', "/"))
    } else {
        format!("file://{}", p.display())
    };
    ctx.open_url(egui::OpenUrl::same_tab(url));
}
