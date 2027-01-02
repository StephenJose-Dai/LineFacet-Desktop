//! The Android client's look on the desktop: its palette, gradients, rounded white cards, bubble navigation
//! and round call buttons, drawn with egui. Also loads a system CJK font (egui's built-in fonts have no
//! Chinese, which showed every label as boxes) and the shared icons (rendered from the Android vectors).

use egui::epaint::{Mesh, Vertex, WHITE_UV};
use egui::{
    Color32, FontData, FontDefinitions, FontFamily, FontId, Pos2, Rect, Response, RichText,
    Rounding, Sense, Shadow, Stroke, TextureHandle, Ui, Vec2,
};
use std::collections::HashMap;

// ---- palette (same values as MainActivity / CallScreen) ----
pub const INK: Color32 = Color32::from_rgb(0x20, 0x24, 0x45);
pub const SECOND: Color32 = Color32::from_rgb(0x66, 0x6b, 0x8c);
pub const ACCENT: Color32 = Color32::from_rgb(0x63, 0x4a, 0xf1);
pub const LIGHT: Color32 = Color32::from_rgb(0xee, 0xf0, 0xfc);
pub const FIELD: Color32 = Color32::from_rgb(0xf0, 0xf1, 0xfc);
pub const CARD: Color32 = Color32::WHITE;
pub const GREEN: Color32 = Color32::from_rgb(0x19, 0xb9, 0x67);
pub const RED: Color32 = Color32::from_rgb(0xdc, 0x46, 0x5d);
pub const CALL_RED: Color32 = Color32::from_rgb(0xe5, 0x48, 0x4d);
pub const BG_TOP: Color32 = Color32::from_rgb(0xdc, 0xe4, 0xff);
pub const BG_BOTTOM: Color32 = Color32::from_rgb(0xf4, 0xf0, 0xff);
pub const HEAD_L: Color32 = Color32::from_rgb(0x37, 0x6d, 0xe9);
pub const HEAD_R: Color32 = Color32::from_rgb(0x80, 0x51, 0xf6);
pub const PILL_L: Color32 = Color32::from_rgb(0x5b, 0x6e, 0xf5);
pub const PILL_R: Color32 = Color32::from_rgb(0x8a, 0x5c, 0xf6);
pub const NAV_BG: Color32 = Color32::from_rgb(0xf1, 0xf1, 0xfb);
pub const CALL_TOP: Color32 = Color32::from_rgb(0x2d, 0x24, 0x75);
pub const CALL_BOTTOM: Color32 = Color32::from_rgb(0x56, 0x43, 0xd6);
pub const DARK: Color32 = Color32::from_rgb(0x2b, 0x21, 0x63);

pub fn idle() -> Color32 {
    Color32::from_white_alpha(64) // translucent white round button on the call screen
}

pub fn bold() -> FontFamily {
    FontFamily::Name("bold".into())
}
pub fn text(s: impl Into<String>, size: f32, color: Color32) -> RichText {
    RichText::new(s).size(size).color(color)
}
pub fn strong(s: impl Into<String>, size: f32, color: Color32) -> RichText {
    RichText::new(s).family(bold()).size(size).color(color)
}

// ---------------------------------------------------------------- fonts

/// System fonts with Chinese glyphs, most preferred first: (path, collection index).
fn cjk_candidates(bold: bool) -> Vec<(std::path::PathBuf, u32)> {
    let mut v: Vec<(std::path::PathBuf, u32)> = Vec::new();
    #[cfg(windows)]
    {
        let dir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into()) + "\\Fonts\\";
        let names: &[&str] = if bold {
            &["msyhbd.ttc", "msyhbd.ttf", "msjhbd.ttc", "simhei.ttf"]
        } else {
            &[
                "msyh.ttc",
                "msyh.ttf",
                "msjh.ttc",
                "Deng.ttf",
                "simhei.ttf",
                "simsun.ttc",
            ]
        };
        v.extend(
            names
                .iter()
                .map(|n| (std::path::PathBuf::from(dir.clone() + n), 0)),
        );
    }
    #[cfg(target_os = "macos")]
    {
        let p: &[&str] = &[
            "/System/Library/Fonts/PingFang.ttc",
            "/System/Library/Fonts/STHeiti Medium.ttc",
            "/Library/Fonts/Arial Unicode.ttf",
        ];
        v.extend(
            p.iter()
                .map(|n| (std::path::PathBuf::from(n), if bold { 2 } else { 0 })),
        );
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        // fontconfig knows the distribution's choice (Noto/Source Han/WenQuanYi/…) and the right index.
        let pattern = if bold {
            "sans-serif:lang=zh-cn:weight=bold"
        } else {
            "sans-serif:lang=zh-cn"
        };
        if let Ok(out) = std::process::Command::new("fc-match")
            .args(["-f", "%{file}\n%{index}", pattern])
            .output()
        {
            let s = String::from_utf8_lossy(&out.stdout).to_string();
            let mut it = s.lines();
            if let (Some(f), idx) = (
                it.next(),
                it.next().and_then(|i| i.trim().parse().ok()).unwrap_or(0),
            ) {
                if !f.is_empty() {
                    v.push((f.into(), idx));
                }
            }
        }
        let w = if bold { "Bold" } else { "Regular" };
        for d in [
            "/usr/share/fonts/opentype/noto",
            "/usr/share/fonts/noto-cjk",
            "/usr/share/fonts/google-noto-cjk",
            "/usr/share/fonts/truetype/noto",
        ] {
            v.push((format!("{d}/NotoSansCJK-{w}.ttc").into(), 2)); // 2 = Simplified Chinese in the collection
        }
        for f in [
            "/usr/share/fonts/truetype/wqy/wqy-microhei.ttc",
            "/usr/share/fonts/wqy-microhei/wqy-microhei.ttc",
            "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc",
            "/usr/share/fonts/truetype/droid/DroidSansFallbackFull.ttf",
        ] {
            v.push((f.into(), 0));
        }
    }
    v
}

fn load_first(bold: bool) -> Option<FontData> {
    for (path, index) in cjk_candidates(bold) {
        if let Ok(bytes) = std::fs::read(&path) {
            let mut fd = FontData::from_owned(bytes);
            fd.index = index;
            return Some(fd);
        }
    }
    None
}

/// Chinese-capable fonts first (also for Latin, so text looks like the phone's), egui's own after them for
/// emoji and anything missing. Without a CJK font on the system we keep egui's fonts and say so in the log.
pub fn install_fonts(ctx: &egui::Context) -> bool {
    let mut fonts = FontDefinitions::default();
    let defaults = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    let regular = load_first(false);
    let found = regular.is_some();
    let bold_font = load_first(true);
    let mut prop = Vec::new();
    if let Some(fd) = regular {
        fonts.font_data.insert("cjk".into(), fd);
        prop.push("cjk".to_string());
    }
    prop.extend(defaults.iter().cloned());
    let mut b = Vec::new();
    if let Some(fd) = bold_font {
        fonts.font_data.insert("cjk-bold".into(), fd);
        b.push("cjk-bold".to_string());
    }
    b.extend(prop.iter().cloned());
    fonts
        .families
        .insert(FontFamily::Proportional, prop.clone());
    if let Some(m) = fonts.families.get_mut(&FontFamily::Monospace) {
        if found {
            m.push("cjk".into()); // monospace keeps its Latin font, falls back to CJK
        }
    }
    fonts.families.insert(bold(), b);
    ctx.set_fonts(fonts);
    found
}

/// Light theme in the phone's colours.
pub fn install_style(ctx: &egui::Context) {
    let mut style = (*ctx.style()).clone();
    style.text_styles = [
        (egui::TextStyle::Heading, FontId::new(22.0, bold())),
        (egui::TextStyle::Body, FontId::proportional(14.5)),
        (egui::TextStyle::Button, FontId::proportional(14.5)),
        (egui::TextStyle::Small, FontId::proportional(12.0)),
        (egui::TextStyle::Monospace, FontId::monospace(12.5)),
    ]
    .into();
    style.spacing.item_spacing = Vec2::new(8.0, 8.0);
    style.spacing.button_padding = Vec2::new(14.0, 7.0);
    style.spacing.interact_size.y = 30.0;
    let v = &mut style.visuals;
    *v = egui::Visuals::light();
    v.override_text_color = Some(INK);
    v.panel_fill = Color32::TRANSPARENT;
    v.window_fill = CARD;
    v.window_rounding = Rounding::same(16.0);
    v.menu_rounding = Rounding::same(18.0);
    v.window_shadow = Shadow {
        offset: Vec2::new(0.0, 6.0),
        blur: 24.0,
        spread: 0.0,
        color: Color32::from_black_alpha(40),
    };
    v.extreme_bg_color = FIELD; // text edits
    v.faint_bg_color = LIGHT;
    v.selection.bg_fill = Color32::from_rgb(0xd9, 0xd3, 0xff);
    v.selection.stroke = Stroke::new(1.0_f32, ACCENT);
    v.hyperlink_color = ACCENT;
    for w in [
        &mut v.widgets.inactive,
        &mut v.widgets.hovered,
        &mut v.widgets.active,
        &mut v.widgets.open,
    ] {
        w.rounding = Rounding::same(12.0);
        w.bg_stroke = Stroke::NONE;
    }
    v.widgets.noninteractive.rounding = Rounding::same(12.0);
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(0xe6, 0xe7, 0xf5));
    v.widgets.inactive.weak_bg_fill = LIGHT;
    v.widgets.inactive.bg_fill = LIGHT;
    v.widgets.hovered.weak_bg_fill = Color32::from_rgb(0xe3, 0xe5, 0xfb);
    v.widgets.hovered.bg_fill = Color32::from_rgb(0xe3, 0xe5, 0xfb);
    v.widgets.active.weak_bg_fill = Color32::from_rgb(0xd7, 0xd9, 0xfa);
    v.widgets.active.bg_fill = Color32::from_rgb(0xd7, 0xd9, 0xfa);
    v.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, INK);
    v.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, ACCENT);
    v.widgets.active.fg_stroke = Stroke::new(1.0_f32, ACCENT);
    v.widgets.hovered.bg_stroke = Stroke::NONE;
    ctx.set_style(style);
}

// ---------------------------------------------------------------- icons

pub struct Icons(HashMap<&'static str, TextureHandle>);

macro_rules! icon_files {
    ($($n:literal),* $(,)?) => { &[$(($n, include_bytes!(concat!("../assets/icons/", $n, ".png")) as &[u8])),*] };
}
const ICON_FILES: &[(&str, &[u8])] = icon_files!(
    "ic_nav_dial",
    "ic_nav_call",
    "ic_nav_sms",
    "ic_nav_settings",
    "ic_nav_more",
    "ic_nav_contacts",
    "ic_call_answer",
    "ic_call_hangup",
    "ic_call_video",
    "ic_call_camera_off",
    "ic_call_mic",
    "ic_call_mic_off",
    "ic_call_add_person",
    "ic_call_people",
    "ic_call_keypad",
    "ic_call_speaker",
    "ic_call_record",
    "ic_call_hold",
    "logo_96",
    "ic_backspace",
    "ic_message",
    "ic_paperclip",
    "ic_smile",
    "ic_msg_voice",
    "ic_msg_keyboard",
    "ic_msg_smile",
    "ic_msg_plus",
    "ic_msg_send",
    "ic_msg_image",
    "ic_msg_camera",
    "ic_msg_file",
    "ic_msg_location",
    "ic_msg_heart",
    "ic_msg_live",
    "ic_msg_mic",
);
pub const LOGO_256: &[u8] = include_bytes!("../assets/icons/logo_256.png");

fn decode(bytes: &[u8]) -> Option<egui::ColorImage> {
    let img = image::load_from_memory(bytes).ok()?.to_rgba8();
    let size = [img.width() as usize, img.height() as usize];
    Some(egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw()))
}

/// Window icon (taskbar / title bar).
pub fn window_icon() -> Option<egui::IconData> {
    let img = image::load_from_memory(LOGO_256).ok()?.to_rgba8();
    Some(egui::IconData {
        width: img.width(),
        height: img.height(),
        rgba: img.into_raw(),
    })
}

impl Icons {
    pub fn load(ctx: &egui::Context) -> Icons {
        let mut m = HashMap::new();
        for (name, bytes) in ICON_FILES {
            if let Some(img) = decode(bytes) {
                m.insert(
                    *name,
                    ctx.load_texture(*name, img, egui::TextureOptions::LINEAR),
                );
            }
        }
        Icons(m)
    }
    pub fn get(&self, n: &str) -> Option<&TextureHandle> {
        self.0.get(n)
    }
    /// Paint an icon tinted `color`, centred in `rect`.
    pub fn paint(&self, ui: &Ui, n: &str, rect: Rect, color: Color32) {
        if let Some(t) = self.get(n) {
            ui.painter().image(
                t.id(),
                rect,
                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                color,
            );
        }
    }
}

// ---------------------------------------------------------------- gradients

#[derive(Clone, Copy)]
pub enum Dir {
    Horizontal,
    Vertical,
    Diagonal,
}

fn lerp(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgba_premultiplied(
        m(a.r(), b.r()),
        m(a.g(), b.g()),
        m(a.b(), b.b()),
        m(a.a(), b.a()),
    )
}

fn scale(c: Color32, k: f32) -> Color32 {
    let f = |x: u8| (x as f32 * k).round() as u8;
    Color32::from_rgba_premultiplied(f(c.r()), f(c.g()), f(c.b()), f(c.a()))
}

/// Rounded rectangle filled with a two-colour gradient, with a one-pixel feathered (anti-aliased) edge.
pub fn gradient(
    painter: &egui::Painter,
    rect: Rect,
    radius: f32,
    a: Color32,
    b: Color32,
    dir: Dir,
) {
    let r = radius
        .min(rect.width() / 2.0)
        .min(rect.height() / 2.0)
        .max(0.0);
    let at = |p: Pos2| {
        let x = (p.x - rect.min.x) / rect.width().max(1.0);
        let y = (p.y - rect.min.y) / rect.height().max(1.0);
        lerp(
            a,
            b,
            match dir {
                Dir::Horizontal => x,
                Dir::Vertical => y,
                Dir::Diagonal => (x + y) / 2.0,
            },
        )
    };
    // Outline: four corner arcs (or plain corners), with outward normals for the feather ring.
    let mut pts: Vec<(Pos2, Vec2)> = Vec::new();
    let corners = [
        (Pos2::new(rect.max.x - r, rect.min.y + r), -90.0f32),
        (Pos2::new(rect.max.x - r, rect.max.y - r), 0.0),
        (Pos2::new(rect.min.x + r, rect.max.y - r), 90.0),
        (Pos2::new(rect.min.x + r, rect.min.y + r), 180.0),
    ];
    let steps = if r > 0.5 { 10 } else { 1 };
    for (c, start) in corners {
        for i in 0..=steps {
            let ang = (start + 90.0 * i as f32 / steps as f32).to_radians();
            let n = Vec2::new(ang.cos(), ang.sin());
            pts.push((c + n * r, n));
        }
    }
    let feather = 1.0 / painter.ctx().pixels_per_point();
    let mut mesh = Mesh::default();
    let center = rect.center();
    mesh.vertices.push(Vertex {
        pos: center,
        uv: WHITE_UV,
        color: at(center),
    });
    let n = pts.len() as u32;
    for (p, nrm) in &pts {
        let inner = *p - *nrm * (feather / 2.0);
        mesh.vertices.push(Vertex {
            pos: inner,
            uv: WHITE_UV,
            color: at(inner),
        });
    }
    for (p, nrm) in &pts {
        let outer = *p + *nrm * (feather / 2.0);
        mesh.vertices.push(Vertex {
            pos: outer,
            uv: WHITE_UV,
            color: Color32::TRANSPARENT,
        });
    }
    for i in 0..n {
        let j = (i + 1) % n;
        mesh.add_triangle(0, 1 + i, 1 + j);
        mesh.add_triangle(1 + i, 1 + n + i, 1 + n + j);
        mesh.add_triangle(1 + i, 1 + n + j, 1 + j);
    }
    painter.add(egui::Shape::mesh(mesh));
}

/// Whole-window background: the phone's soft blue→lavender wash.
pub fn paint_background(ctx: &egui::Context) {
    let rect = ctx.screen_rect();
    let p = ctx.layer_painter(egui::LayerId::background());
    gradient(&p, rect, 0.0, BG_TOP, BG_BOTTOM, Dir::Diagonal);
}

// ---------------------------------------------------------------- widgets

/// White rounded card with a soft shadow, like the phone's panels.
pub fn card<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    egui::Frame::none()
        .fill(CARD)
        .rounding(Rounding::same(18.0))
        .inner_margin(egui::Margin::same(18.0))
        .shadow(Shadow {
            offset: Vec2::new(0.0, 4.0),
            blur: 18.0,
            spread: 0.0,
            color: Color32::from_rgba_unmultiplied(70, 60, 160, 26),
        })
        .show(ui, add)
        .inner
}

/// Section title inside a card.
pub fn title(ui: &mut Ui, s: impl Into<String>) {
    ui.label(strong(s, 16.0, INK));
}

fn button_frame(
    ui: &mut Ui,
    label: &str,
    min_w: f32,
    h: f32,
    size: f32,
    enabled: bool,
) -> (Rect, Response, std::sync::Arc<egui::Galley>) {
    let galley =
        ui.painter()
            .layout_no_wrap(label.to_string(), FontId::new(size, bold()), Color32::WHITE);
    let w = (galley.size().x + 36.0).max(min_w);
    let (rect, resp) = ui.allocate_exact_size(
        Vec2::new(w, h),
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    let resp = if enabled {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    };
    (rect, resp, galley)
}

/// Main action: the phone's blue→violet gradient pill with white bold text.
pub fn primary(ui: &mut Ui, label: &str, enabled: bool, min_w: f32) -> Response {
    let (rect, resp, galley) = button_frame(ui, label, min_w, 40.0, 15.0, enabled);
    if ui.is_rect_visible(rect) {
        let (a, b) = if !enabled {
            (
                Color32::from_rgb(0xb8, 0xbc, 0xd8),
                Color32::from_rgb(0xc4, 0xc2, 0xdc),
            )
        } else if resp.is_pointer_button_down_on() {
            (scale(PILL_L, 0.9), scale(PILL_R, 0.9))
        } else if resp.hovered() {
            (
                lerp(PILL_L, Color32::WHITE, 0.1),
                lerp(PILL_R, Color32::WHITE, 0.1),
            )
        } else {
            (PILL_L, PILL_R)
        };
        if enabled {
            ui.painter().add(
                Shadow {
                    offset: Vec2::new(0.0, 4.0),
                    blur: 12.0,
                    spread: 0.0,
                    color: Color32::from_rgba_unmultiplied(99, 74, 241, 60),
                }
                .as_shape(rect, Rounding::same(20.0)),
            );
        }
        gradient(ui.painter(), rect, 20.0, a, b, Dir::Horizontal);
        ui.painter()
            .galley(rect.center() - galley.size() / 2.0, galley, Color32::WHITE);
    }
    resp
}

/// Secondary action: soft lavender pill with accent text; `fg`/`bg` let it be green or red too.
pub fn soft(ui: &mut Ui, label: &str, bg: Color32, fg: Color32) -> Response {
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), FontId::new(14.0, bold()), fg);
    let (rect, resp) =
        ui.allocate_exact_size(Vec2::new(galley.size().x + 28.0, 34.0), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    if ui.is_rect_visible(rect) {
        let fill = if resp.is_pointer_button_down_on() {
            scale(bg, 0.93)
        } else if resp.hovered() {
            lerp(bg, Color32::BLACK, 0.04)
        } else {
            bg
        };
        ui.painter().rect_filled(rect, Rounding::same(17.0), fill);
        ui.painter()
            .galley(rect.center() - galley.size() / 2.0, galley, fg);
    }
    resp
}

/// Round call-screen button: icon in a circle, label underneath (white text on the dark call background).
pub fn round(
    ui: &mut Ui,
    icons: &Icons,
    icon: &str,
    label: &str,
    d: f32,
    fill: Color32,
    tint: Color32,
    fg: Color32,
) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(d.max(76.0), d + 24.0), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    if ui.is_rect_visible(rect) {
        let c = Pos2::new(rect.center().x, rect.min.y + d / 2.0);
        let f = if resp.is_pointer_button_down_on() {
            scale(fill, 0.85)
        } else if resp.hovered() {
            lerp(fill, Color32::WHITE, 0.12)
        } else {
            fill
        };
        ui.painter().circle_filled(c, d / 2.0, f);
        let s = d * 0.46;
        icons.paint(ui, icon, Rect::from_center_size(c, Vec2::splat(s)), tint);
        ui.painter().text(
            Pos2::new(c.x, rect.max.y - 9.0),
            egui::Align2::CENTER_CENTER,
            label,
            FontId::proportional(12.5),
            fg,
        );
    }
    resp
}

/// Navigation bubble: gradient pill with white icon+label when selected, plain grey otherwise.
pub fn nav_item(
    ui: &mut Ui,
    icons: &Icons,
    icon: &str,
    label: &str,
    selected: bool,
    badge: usize,
) -> Response {
    let (rect, resp) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 62.0), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    if ui.is_rect_visible(rect) {
        let r = rect.shrink2(Vec2::new(6.0, 2.0));
        let fg = if selected {
            Color32::WHITE
        } else if resp.hovered() {
            ACCENT
        } else {
            SECOND
        };
        if selected {
            ui.painter().add(
                Shadow {
                    offset: Vec2::new(0.0, 3.0),
                    blur: 10.0,
                    spread: 0.0,
                    color: Color32::from_rgba_unmultiplied(99, 74, 241, 70),
                }
                .as_shape(r, Rounding::same(20.0)),
            );
            gradient(ui.painter(), r, 20.0, PILL_L, PILL_R, Dir::Diagonal);
        } else if resp.hovered() {
            ui.painter()
                .rect_filled(r, Rounding::same(20.0), Color32::from_rgb(0xe6, 0xe7, 0xfa));
        }
        let ic = Rect::from_center_size(Pos2::new(r.center().x, r.min.y + 21.0), Vec2::splat(22.0));
        icons.paint(ui, icon, ic, fg);
        ui.painter().text(
            Pos2::new(r.center().x, r.max.y - 12.0),
            egui::Align2::CENTER_CENTER,
            label,
            FontId::new(
                12.5,
                if selected {
                    bold()
                } else {
                    FontFamily::Proportional
                },
            ),
            fg,
        );
        if badge > 0 {
            let c = Pos2::new(ic.max.x + 4.0, ic.min.y + 2.0);
            ui.painter().circle_filled(c, 8.0, CALL_RED);
            ui.painter().text(
                c,
                egui::Align2::CENTER_CENTER,
                if badge > 99 {
                    "99+".to_string()
                } else {
                    badge.to_string()
                },
                FontId::proportional(10.0),
                Color32::WHITE,
            );
        }
    }
    resp
}

pub const HINT: Color32 = Color32::from_rgb(0xa9, 0xad, 0xc8);

/// Placeholder text in the hint colour (the global text colour would make it look like a real value).
pub fn hint(s: &str) -> RichText {
    RichText::new(s).color(HINT)
}

/// Labelled single-line field in the phone's capsule style.
pub fn field(
    ui: &mut Ui,
    label: &str,
    value: &mut String,
    password: bool,
    placeholder: &str,
) -> Response {
    ui.label(text(label, 12.5, SECOND));
    ui.add(
        egui::TextEdit::singleline(value)
            .password(password)
            .hint_text(hint(placeholder))
            .margin(Vec2::new(12.0, 9.0))
            .desired_width(f32::INFINITY),
    )
}

/// The phone's switch: a pill track that turns blue-violet when on, with a white knob; label on the left.
pub fn toggle(ui: &mut Ui, on: &mut bool, label: &str) -> Response {
    let galley = ui.painter().layout(
        label.to_string(),
        FontId::proportional(14.5),
        INK,
        ui.available_width() - 60.0,
    );
    let h = galley.size().y.max(26.0);
    let (rect, mut resp) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), h + 6.0), Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    if ui.is_rect_visible(rect) {
        ui.painter().galley(
            Pos2::new(rect.min.x, rect.center().y - galley.size().y / 2.0),
            galley,
            INK,
        );
        let t = ui.ctx().animate_bool(resp.id, *on);
        let track = Rect::from_min_size(
            Pos2::new(rect.max.x - 46.0, rect.center().y - 13.0),
            Vec2::new(46.0, 26.0),
        );
        if t > 0.01 {
            gradient(
                ui.painter(),
                track,
                13.0,
                lerp(Color32::from_rgb(0xd5, 0xd8, 0xee), PILL_L, t),
                lerp(Color32::from_rgb(0xd5, 0xd8, 0xee), PILL_R, t),
                Dir::Horizontal,
            );
        } else {
            ui.painter()
                .rect_filled(track, 13.0, Color32::from_rgb(0xd5, 0xd8, 0xee));
        }
        let x = track.min.x + 13.0 + t * 20.0;
        ui.painter().circle_filled(
            Pos2::new(x, track.center().y + 1.0),
            10.5,
            Color32::from_black_alpha(30),
        );
        ui.painter()
            .circle_filled(Pos2::new(x, track.center().y), 10.0, Color32::WHITE);
    }
    resp
}

/// Avatar circle with the first character of a name (the phone's contact avatars).
pub fn avatar(ui: &mut Ui, name: &str, d: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(d), Sense::hover());
    let palette = [
        (0x5b, 0x6e, 0xf5),
        (0x8a, 0x5c, 0xf6),
        (0x19, 0xb9, 0x67),
        (0xf0, 0x8c, 0x2e),
        (0x2f, 0xa4, 0xe7),
        (0xe5, 0x48, 0x8d),
    ];
    let h = name
        .chars()
        .fold(0u32, |a, c| a.wrapping_mul(31).wrapping_add(c as u32)) as usize
        % palette.len();
    let (r, g, b) = palette[h];
    let base = Color32::from_rgb(r, g, b);
    gradient(
        ui.painter(),
        rect,
        d / 2.0,
        lerp(base, Color32::WHITE, 0.15),
        base,
        Dir::Diagonal,
    );
    let first: String = name
        .chars()
        .next()
        .map(|c| c.to_uppercase().collect())
        .unwrap_or_default();
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        first,
        FontId::new(d * 0.42, bold()),
        Color32::WHITE,
    );
}

/// Small round icon button (call back, video, message…): tinted icon on a soft disc.
pub fn icon_button(
    ui: &mut Ui,
    icons: &Icons,
    icon: &str,
    tint: Color32,
    bg: Color32,
    d: f32,
) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(d), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    if ui.is_rect_visible(rect) {
        let fill = if resp.is_pointer_button_down_on() {
            scale(bg, 0.92)
        } else if resp.hovered() {
            lerp(bg, tint, 0.12)
        } else {
            bg
        };
        ui.painter().circle_filled(rect.center(), d / 2.0, fill);
        icons.paint(
            ui,
            icon,
            Rect::from_center_size(rect.center(), Vec2::splat(d * 0.5)),
            tint,
        );
    }
    resp
}

/// Red count badge (unread / missed).
pub fn badge(ui: &mut Ui, n: usize) {
    let s = if n > 99 {
        "99+".to_string()
    } else {
        n.to_string()
    };
    let galley = ui
        .painter()
        .layout_no_wrap(s, FontId::new(11.0, bold()), Color32::WHITE);
    let w = (galley.size().x + 10.0).max(18.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, 18.0), Sense::hover());
    ui.painter().rect_filled(rect, 9.0, CALL_RED);
    ui.painter()
        .galley(rect.center() - galley.size() / 2.0, galley, Color32::WHITE);
}

/// Inside a right-click / long-press menu: every entry a capsule (WeChat style). Call first in the menu.
pub fn capsule_menu(ui: &mut Ui) {
    let s = ui.style_mut();
    s.spacing.button_padding = Vec2::new(16.0, 8.0);
    s.spacing.item_spacing.y = 6.0;
    s.visuals.button_frame = true;
    let soft = Color32::from_rgb(0xf1, 0xf2, 0xfa);
    let over = Color32::from_rgb(0xe8, 0xe5, 0xff);
    for (w, fill) in [
        (&mut s.visuals.widgets.inactive, soft),
        (&mut s.visuals.widgets.hovered, over),
        (&mut s.visuals.widgets.active, over),
        (&mut s.visuals.widgets.open, over),
    ] {
        w.rounding = Rounding::same(18.0);
        w.weak_bg_fill = fill;
        w.bg_fill = fill;
        w.bg_stroke = egui::Stroke::NONE;
        w.expansion = 0.0;
    }
    ui.set_min_width(176.0);
}

/// The card a custom pop-up menu sits in (white, round, soft shadow).
pub fn menu_card<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    egui::Frame::none()
        .fill(Color32::WHITE)
        .rounding(18.0)
        .shadow(Shadow {
            offset: Vec2::new(0.0, 6.0),
            blur: 22.0,
            spread: 0.0,
            color: Color32::from_black_alpha(40),
        })
        .inner_margin(egui::Margin::same(10.0))
        .show(ui, |ui| {
            capsule_menu(ui);
            ui.with_layout(egui::Layout::top_down_justified(egui::Align::Min), add)
                .inner
        })
        .inner
}

/// A capsule entry in red (删除 and the like).
pub fn danger_button(ui: &mut Ui, label: &str) -> Response {
    ui.add(egui::Button::new(text(label, 14.5, RED)).fill(Color32::from_rgb(0xfd, 0xee, 0xf0)))
}

/// Just the icon, no disc behind it (the composer's tool row): darker when pointed at.
pub fn plain_icon(ui: &mut Ui, icons: &Icons, icon: &str, d: f32) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(d), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    if ui.is_rect_visible(rect) {
        let c = if resp.hovered() { INK } else { SECOND };
        icons.paint(
            ui,
            icon,
            Rect::from_center_size(rect.center(), Vec2::splat(d * 0.72)),
            c,
        );
    }
    resp
}

/// Content centred at most `max` wide (a maximised window otherwise looks empty with everything stretched).
pub fn centered<R>(ui: &mut Ui, max: f32, add: impl FnOnce(&mut Ui) -> R) -> R {
    let avail = ui.available_width();
    let w = avail.min(max);
    let pad = ((avail - w) / 2.0).max(0.0);
    ui.horizontal_top(|ui| {
        ui.add_space(pad);
        ui.vertical(|ui| {
            ui.set_width(w);
            add(ui)
        })
        .inner
    })
    .inner
}

/// A list entry like the phone's: icon disc, title, one grey line, chevron; the whole card is clickable.
pub fn entry(ui: &mut Ui, icons: &Icons, icon: &str, title: &str, sub: &str) -> Response {
    let r = egui::Frame::none()
        .fill(CARD)
        .rounding(Rounding::same(18.0))
        .inner_margin(egui::Margin::symmetric(18.0, 14.0))
        .shadow(Shadow {
            offset: Vec2::new(0.0, 4.0),
            blur: 18.0,
            spread: 0.0,
            color: Color32::from_rgba_unmultiplied(70, 60, 160, 20),
        })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (disc, _) = ui.allocate_exact_size(Vec2::splat(40.0), Sense::hover());
                ui.painter().circle_filled(disc.center(), 20.0, LIGHT);
                let (sz, tint) = if icon.starts_with("logo") {
                    (28.0, Color32::WHITE)
                } else {
                    (22.0, ACCENT)
                };
                icons.paint(
                    ui,
                    icon,
                    Rect::from_center_size(disc.center(), Vec2::splat(sz)),
                    tint,
                );
                ui.add_space(6.0);
                ui.vertical(|ui| {
                    ui.label(strong(title, 15.0, INK));
                    if !sub.is_empty() {
                        ui.label(text(sub, 12.5, SECOND));
                    }
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let (c, _) = ui.allocate_exact_size(Vec2::splat(20.0), Sense::hover());
                    let p = c.center();
                    let st = egui::Stroke::new(2.0_f32, SECOND);
                    ui.painter()
                        .line_segment([p + Vec2::new(-3.0, -6.0), p + Vec2::new(3.0, 0.0)], st);
                    ui.painter()
                        .line_segment([p + Vec2::new(3.0, 0.0), p + Vec2::new(-3.0, 6.0)], st);
                });
            });
        })
        .response;
    r.interact(Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}
