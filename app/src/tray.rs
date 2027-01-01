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
    Messages,
    Contacts,
    Settings,
    Quit,
}

#[cfg(windows)]
pub const MENU_TITLE: &str = "LineFacet 托盘菜单";

pub struct Tray {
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
        let icon = Self::build(ctx, title, actions.clone(), menu_at.clone());
        Tray {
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
                show_window(MENU_TITLE);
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

/// The card menu of the tray (Windows): LineFacet's own look, capsule buttons. Declared every frame of the
/// main window; it stays hidden until the tray shows it, and hides itself when it loses focus.
#[cfg(windows)]
pub fn menu_viewport(ctx: &egui::Context, tray: &Tray, main_title: String) {
    let actions = tray.actions.clone();
    let at = tray.menu_at.clone();
    let id = egui::ViewportId::from_hash_of("linefacet-tray-menu");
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
            .with_inner_size([236.0, 318.0]),
        move |ctx, _class| {
            let size = egui::vec2(236.0, 318.0);
            // place it with its lower right corner at the click (the tray is usually at the bottom right)
            if let Some((x, y)) = at.lock().unwrap().take() {
                let ppp = ctx.pixels_per_point().max(0.5);
                let pos = egui::pos2(
                    (x as f32 / ppp - size.x).max(0.0),
                    (y as f32 / ppp - size.y).max(0.0),
                );
                ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(pos));
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            }
            let lost = ctx.input(|i| i.viewport().focused == Some(false));
            let mut chosen: Option<Action> = None;
            egui::CentralPanel::default()
                .frame(egui::Frame::none())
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
                            ui.set_width(size.x - 30.0);
                            ui.label(crate::theme::strong("LineFacet", 15.0, crate::theme::INK));
                            ui.add_space(8.0);
                            for (a, text, primary) in [
                                (Action::Show, "打开主界面", true),
                                (Action::Dial, "拨号", false),
                                (Action::Messages, "短信", false),
                                (Action::Contacts, "联系人", false),
                                (Action::Settings, "设置", false),
                            ] {
                                if capsule(ui, &crate::i18n::tr(text), primary).clicked() {
                                    chosen = Some(a);
                                }
                                ui.add_space(6.0);
                            }
                            ui.add_space(2.0);
                            if capsule_color(
                                ui,
                                &crate::i18n::tr("退出 LineFacet"),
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
                actions.lock().unwrap().push(a);
                show_window(&main_title);
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            } else if lost {
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            }
        },
    );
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
