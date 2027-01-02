//! The tray icon. Closing the window (✕ → "关闭窗口") keeps LineFacet running here; a click on the icon
//! brings the window back.
//!
//! - Windows: left click shows the window; right click opens LineFacet's own menu (a card with capsule
//!   buttons, drawn like the rest of the app) in a small window next to the icon. The window is hidden with
//!   the system's own call and shown again the same way, because egui stops drawing a hidden window.
//! - Linux: the desktop's indicator (AppIndicator / StatusNotifier) only shows a native menu, so the items are
//!   the same but look like the desktop's menus. The window is minimised instead of hidden.

use std::sync::{Arc, Mutex};

/// What the tray asked the app to do.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    Show,
    Dial,
    Calls,
    Messages,
    Contacts,
    Settings,
    Quit,
}

#[cfg(windows)]
pub const MENU_TITLE: &str = "LineFacet 托盘菜单";

/// What the tray menu shows at the top (written by the main window every frame).
#[derive(Clone, Debug, Default)]
pub struct Info {
    pub extension: String,
    pub ip: String,
    pub online: bool,
    pub status: String,
    pub missed: usize,
    pub unread: usize,
}

pub struct Tray {
    pub info: Arc<Mutex<Info>>,
    _icon: Option<tray_icon::TrayIcon>,
    pub actions: Arc<Mutex<Vec<Action>>>,
    /// where the right click happened (physical pixels); the menu window places itself there
    #[cfg_attr(not(windows), allow(dead_code))]
    pub menu_at: Arc<Mutex<Option<(f64, f64)>>>,
}

fn icon() -> Option<tray_icon::Icon> {
    let png = include_bytes!("../../packaging/linux/icons/32x32/linefacet.png");
    let img = image::load_from_memory(png).ok()?.into_rgba8();
    let (w, h) = img.dimensions();
    tray_icon::Icon::from_rgba(img.into_raw(), w, h).ok()
}

impl Tray {
    /// Put the icon in the tray. `title` is the main window's title (found again by the system on Windows).
    pub fn start(ctx: &egui::Context, title: String) -> Tray {
        let actions: Arc<Mutex<Vec<Action>>> = Arc::default();
        let menu_at: Arc<Mutex<Option<(f64, f64)>>> = Arc::default();
        let info: Arc<Mutex<Info>> = Arc::default();
        let icon = Self::build(ctx, title, actions.clone(), menu_at.clone(), info.clone());
        Tray {
            info,
            _icon: icon,
            actions,
            menu_at,
        }
    }

    #[cfg(windows)]
    fn build(
        ctx: &egui::Context,
        title: String,
        actions: Arc<Mutex<Vec<Action>>>,
        menu_at: Arc<Mutex<Option<(f64, f64)>>>,
        _info: Arc<Mutex<Info>>,
    ) -> Option<tray_icon::TrayIcon> {
        use tray_icon::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
        let t = TrayIconBuilder::new()
            .with_tooltip("LineFacet")
            .with_icon(icon()?)
            .with_menu_on_left_click(false)
            .build()
            .ok()?;
        let ctx = ctx.clone();
        TrayIconEvent::set_event_handler(Some(move |e: TrayIconEvent| match e {
            TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            }
            | TrayIconEvent::DoubleClick {
                button: MouseButton::Left,
                ..
            } => {
                actions.lock().unwrap().push(Action::Show);
                show_window(&title);
                ctx.request_repaint();
            }
            TrayIconEvent::Click {
                button: MouseButton::Right,
                button_state: MouseButtonState::Up,
                position,
                ..
            } => {
                *menu_at.lock().unwrap() = Some((position.x, position.y));
                popup_menu(position.x, position.y);
                ctx.request_repaint_of(egui::ViewportId::from_hash_of("linefacet-tray-menu"));
                ctx.request_repaint();
            }
            _ => {}
        }));
        Some(t)
    }

    #[cfg(target_os = "linux")]
    fn build(
        ctx: &egui::Context,
        _title: String,
        actions: Arc<Mutex<Vec<Action>>>,
        _menu_at: Arc<Mutex<Option<(f64, f64)>>>,
        info: Arc<Mutex<Info>>,
    ) -> Option<tray_icon::TrayIcon> {
        // The indicator needs a GTK main loop of its own; the icon lives on that thread.
        let ctx = ctx.clone();
        let _ = std::thread::Builder::new()
            .name("linefacet-tray".into())
            .spawn(move || {
                use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
                if gtk::init().is_err() {
                    return;
                }
                let items = [
                    (Action::Show, crate::i18n::tr("打开 LineFacet")),
                    (Action::Dial, crate::i18n::tr("拨号")),
                    (Action::Messages, crate::i18n::tr("短信")),
                    (Action::Contacts, crate::i18n::tr("联系人")),
                    (Action::Settings, crate::i18n::tr("设置")),
                ];
                let menu = Menu::new();
                let mut ids = Vec::new();
                // the state at the top (not clickable), refreshed every 2 s: extension · online, IP
                let who = MenuItem::new("LineFacet", false, None);
                let addr = MenuItem::new("", false, None);
                let _ = menu.append(&who);
                let _ = menu.append(&addr);
                let missed = MenuItem::new(crate::i18n::tr("未接来电"), true, None);
                let unread = MenuItem::new(crate::i18n::tr("未读短信"), true, None);
                ids.push((missed.id().clone(), Action::Calls));
                ids.push((unread.id().clone(), Action::Messages));
                let _ = menu.append(&missed);
                let _ = menu.append(&unread);
                let _ = menu.append(&PredefinedMenuItem::separator());
                let refresh = move || {
                    let i = info.lock().unwrap().clone();
                    let state = crate::i18n::tr(if i.online { "在线" } else { "离线" });
                    who.set_text(if i.extension.is_empty() {
                        format!("LineFacet · {state}")
                    } else {
                        format!("{} {} · {state}", crate::i18n::tr("分机"), i.extension)
                    });
                    addr.set_text(if i.ip.is_empty() {
                        String::from("IP —")
                    } else {
                        format!("IP {}", i.ip)
                    });
                    missed.set_text(format!("{}  {}", crate::i18n::tr("未接来电"), i.missed));
                    unread.set_text(format!("{}  {}", crate::i18n::tr("未读短信"), i.unread));
                };
                refresh();
                gtk::glib::timeout_add_local(std::time::Duration::from_secs(2), move || {
                    refresh();
                    gtk::glib::ControlFlow::Continue
                });
                for (a, text) in items {
                    let it = MenuItem::new(text, true, None);
                    ids.push((it.id().clone(), a));
                    let _ = menu.append(&it);
                }
                let _ = menu.append(&PredefinedMenuItem::separator());
                let quit = MenuItem::new(crate::i18n::tr("退出 LineFacet"), true, None);
                ids.push((quit.id().clone(), Action::Quit));
                let _ = menu.append(&quit);
                let Some(ic) = icon() else { return };
                let Ok(_tray) = tray_icon::TrayIconBuilder::new()
                    .with_tooltip("LineFacet")
                    .with_icon(ic)
                    .with_menu(Box::new(menu))
                    .build()
                else {
                    return;
                };
                MenuEvent::set_event_handler(Some(move |e: MenuEvent| {
                    if let Some((_, a)) = ids.iter().find(|(id, _)| *id == e.id) {
                        actions.lock().unwrap().push(*a);
                        ctx.request_repaint();
                    }
                }));
                gtk::main();
            });
        None
    }

    #[cfg(not(any(windows, target_os = "linux")))]
    fn build(
        _ctx: &egui::Context,
        _title: String,
        _actions: Arc<Mutex<Vec<Action>>>,
        _menu_at: Arc<Mutex<Option<(f64, f64)>>>,
        _info: Arc<Mutex<Info>>,
    ) -> Option<tray_icon::TrayIcon> {
        None
    }

    pub fn take(&self) -> Vec<Action> {
        std::mem::take(&mut *self.actions.lock().unwrap())
    }
}

/// Show a window of ours by its title with the system's call (works while egui is not drawing it).
#[cfg(windows)]
pub fn show_window(title: &str) {
    use windows::core::HSTRING;
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowW, SetForegroundWindow, ShowWindow, SW_RESTORE, SW_SHOW,
    };
    let t = HSTRING::from(title);
    unsafe {
        if let Ok(h) = FindWindowW(windows::core::PCWSTR::null(), &t) {
            if !h.0.is_null() {
                let _ = ShowWindow(h, SW_SHOW);
                let _ = ShowWindow(h, SW_RESTORE);
                let _ = SetForegroundWindow(h);
            }
        }
    }
}

#[cfg(windows)]
const MENU_W: f32 = 260.0;
#[cfg(windows)]
const MENU_H: f32 = 452.0;

/// Put the menu window with its lower right corner at the click (inside the work area), show it and give it
/// the focus, so that one click on an item works and a click anywhere else closes it.
#[cfg(windows)]
fn popup_menu(x: f64, y: f64) {
    use windows::core::HSTRING;
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowW, SetForegroundWindow, SetWindowPos, ShowWindow, HWND_TOPMOST, SWP_SHOWWINDOW,
        SW_SHOW,
    };
    let t = HSTRING::from(MENU_TITLE);
    unsafe {
        if let Ok(h) = FindWindowW(windows::core::PCWSTR::null(), &t) {
            if h.0.is_null() {
                return;
            }
            let dpi = GetDpiForWindow(h).max(96) as f64 / 96.0;
            let (w, hh) = ((MENU_W as f64 * dpi) as i32, (MENU_H as f64 * dpi) as i32);
            let px = (x as i32 - w).max(0);
            let py = (y as i32 - hh).max(0);
            let _ = SetWindowPos(h, HWND_TOPMOST, px, py, w, hh, SWP_SHOWWINDOW);
            let _ = ShowWindow(h, SW_SHOW);
            let _ = SetForegroundWindow(h);
        }
    }
}

/// Whether the menu window is still the one in front (a click elsewhere takes that away).
#[cfg(windows)]
fn menu_in_front() -> bool {
    use windows::core::HSTRING;
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, GetForegroundWindow};
    let t = HSTRING::from(MENU_TITLE);
    unsafe {
        match FindWindowW(windows::core::PCWSTR::null(), &t) {
            Ok(h) if !h.0.is_null() => GetForegroundWindow() == h,
            _ => false,
        }
    }
}

/// Hide a window of ours by its title (the taskbar button goes too).
#[cfg(windows)]
pub fn hide_window(title: &str) {
    use windows::core::HSTRING;
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, ShowWindow, SW_HIDE};
    let t = HSTRING::from(title);
    unsafe {
        if let Ok(h) = FindWindowW(windows::core::PCWSTR::null(), &t) {
            if !h.0.is_null() {
                let _ = ShowWindow(h, SW_HIDE);
            }
        }
    }
}

/// The card menu of the tray (Windows): LineFacet's own look, capsule buttons, and at the top which
/// extension this is, the address, whether it is online, missed calls and unread messages. Declared every
/// frame of the main window; the tray shows it (Win32), it closes on a click anywhere else.
#[cfg(windows)]
pub fn menu_viewport(ctx: &egui::Context, tray: &Tray, main_title: String) {
    let actions = tray.actions.clone();
    let info = tray.info.clone();
    let id = egui::ViewportId::from_hash_of("linefacet-tray-menu");
    let root = ctx.clone();
    ctx.show_viewport_deferred(
        id,
        egui::ViewportBuilder::default()
            .with_title(MENU_TITLE)
            .with_decorations(false)
            .with_transparent(true)
            .with_resizable(false)
            .with_always_on_top()
            .with_taskbar(false)
            .with_visible(false)
            .with_inner_size([MENU_W, MENU_H]),
        move |ctx, _class| {
            let shown = ctx.input(|i| i.viewport().focused == Some(true)) || menu_in_front();
            let i = info.lock().unwrap().clone();
            let mut chosen: Option<Action> = None;
            let th = |t: &str| crate::i18n::tr(t);
            egui::CentralPanel::default()
                .frame(egui::Frame::none().fill(egui::Color32::TRANSPARENT))
                .show(ctx, |ui| {
                    egui::Frame::none()
                        .fill(egui::Color32::WHITE)
                        .rounding(18.0)
                        .stroke(egui::Stroke::new(
                            1.0,
                            egui::Color32::from_rgb(0xe4, 0xe6, 0xf2),
                        ))
                        .inner_margin(egui::Margin::same(14.0))
                        .show(ui, |ui| {
                            ui.set_width(MENU_W - 30.0);
                            // who and where: extension, state, address
                            ui.horizontal(|ui| {
                                ui.label(crate::theme::strong(
                                    if i.extension.is_empty() {
                                        "LineFacet".to_string()
                                    } else {
                                        format!("{} {}", th("分机"), i.extension)
                                    },
                                    15.5,
                                    crate::theme::INK,
                                ));
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        let (c, t) = if i.online {
                                            (crate::theme::GREEN, th("在线"))
                                        } else {
                                            (crate::theme::RED, th("离线"))
                                        };
                                        egui::Frame::none()
                                            .fill(c.gamma_multiply(0.14))
                                            .rounding(10.0)
                                            .inner_margin(egui::Margin::symmetric(8.0, 2.0))
                                            .show(ui, |ui| {
                                                ui.label(crate::theme::text(t, 12.0, c));
                                            });
                                    },
                                );
                            });
                            if !i.ip.is_empty() {
                                ui.label(crate::theme::text(
                                    format!("IP {}", i.ip),
                                    12.0,
                                    crate::theme::SECOND,
                                ));
                            }
                            if !i.status.is_empty() && !i.online {
                                ui.label(crate::theme::text(&i.status, 11.5, crate::theme::SECOND));
                            }
                            ui.add_space(6.0);
                            // missed calls and unread messages: tap to open them
                            ui.columns(2, |c| {
                                if stat(&mut c[0], &th("未接来电"), i.missed).clicked() {
                                    chosen = Some(Action::Calls);
                                }
                                if stat(&mut c[1], &th("未读短信"), i.unread).clicked() {
                                    chosen = Some(Action::Messages);
                                }
                            });
                            ui.add_space(8.0);
                            for (a, text, primary) in [
                                (Action::Show, "打开主界面", true),
                                (Action::Dial, "拨号", false),
                                (Action::Messages, "短信", false),
                                (Action::Contacts, "联系人", false),
                                (Action::Settings, "设置", false),
                            ] {
                                if capsule(ui, &th(text), primary).clicked() {
                                    chosen = Some(a);
                                }
                                ui.add_space(6.0);
                            }
                            ui.add_space(2.0);
                            if capsule_color(
                                ui,
                                &th("退出 LineFacet"),
                                crate::theme::RED,
                                egui::Color32::from_rgb(0xff, 0xec, 0xee),
                            )
                            .clicked()
                            {
                                chosen = Some(Action::Quit);
                            }
                        });
                });
            if let Some(a) = chosen {
                // one click: the main window comes back at once and is told to draw (it may be hidden)
                actions.lock().unwrap().push(a);
                hide_window(MENU_TITLE);
                show_window(&main_title);
                root.request_repaint_of(egui::ViewportId::ROOT);
            } else if !shown {
                hide_window(MENU_TITLE);
            } else {
                ctx.request_repaint_after(std::time::Duration::from_millis(150));
                // notice a click elsewhere
            }
        },
    );
}

#[cfg(windows)]
fn stat(ui: &mut egui::Ui, label: &str, n: usize) -> egui::Response {
    let red = n > 0;
    egui::Frame::none()
        .fill(if red {
            egui::Color32::from_rgb(0xff, 0xef, 0xf1)
        } else {
            egui::Color32::from_rgb(0xf3, 0xf4, 0xfa)
        })
        .rounding(14.0)
        .inner_margin(egui::Margin::symmetric(10.0, 8.0))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.vertical_centered(|ui| {
                ui.label(crate::theme::strong(
                    n.to_string(),
                    18.0,
                    if red {
                        crate::theme::RED
                    } else {
                        crate::theme::INK
                    },
                ));
                ui.label(crate::theme::text(label, 11.5, crate::theme::SECOND));
            });
        })
        .response
        .interact(egui::Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}

#[cfg(windows)]
fn capsule(ui: &mut egui::Ui, text: &str, primary: bool) -> egui::Response {
    if primary {
        capsule_color(ui, text, egui::Color32::WHITE, crate::theme::ACCENT)
    } else {
        capsule_color(
            ui,
            text,
            crate::theme::INK,
            egui::Color32::from_rgb(0xf1, 0xf2, 0xfa),
        )
    }
}

#[cfg(windows)]
fn capsule_color(
    ui: &mut egui::Ui,
    text: &str,
    fg: egui::Color32,
    bg: egui::Color32,
) -> egui::Response {
    ui.add_sized(
        [ui.available_width(), 36.0],
        egui::Button::new(crate::theme::text(text, 14.0, fg))
            .fill(bg)
            .rounding(18.0),
    )
}
