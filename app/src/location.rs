//! 位置 (like WeChat, same as the phone): send where I am as a message, or share my live position with an
//! extension.
//!
//! A sent location is a plain text message that any phone or old client can read:
//! `[位置] 名称\n地址\nhttps://apis.map.qq.com/uri/v1/marker?marker=coord:纬度,经度;title:…;addr:…&coord_type=1&referer=LineFacet`
//! (Tencent Maps; older messages carry an AMap link, still read) — LineFacet shows it as a card with a small map.
//! Names and addresses come from the Tencent location service; its key is put in at build time (GitHub secret). Live sharing is SIP MESSAGE application/vnd.linefacet.location+json
//! (docs/server/实时位置共享.md); nothing of it is stored.

use super::*;
use crate::theme::{self as th};
use egui::{Align2, Color32, Pos2, Rect, Vec2};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Instant;

// ---------------------------------------------------------------- message text

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Place {
    pub lat: f64,
    pub lon: f64,
    pub name: String,
    pub address: String,
}

fn enc(s: &str) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            o.push(b as char);
        } else {
            o.push_str(&format!("%{b:02X}"));
        }
    }
    o
}
fn dec(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(if b[i] == b'+' { b' ' } else { b[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

pub fn coords(lat: f64, lon: f64) -> String {
    format!("{lat:.5}, {lon:.5}")
}

pub fn text(p: &Place) -> String {
    let name = if p.name.is_empty() {
        tr("我的位置")
    } else {
        p.name.clone()
    };
    let addr = if p.address.is_empty() {
        coords(p.lat, p.lon)
    } else {
        p.address.clone()
    };
    format!(
        "[位置] {name}\n{addr}\nhttps://apis.map.qq.com/uri/v1/marker?marker=coord:{:.6},{:.6};title:{};addr:{}&coord_type=1&referer=LineFacet",
        p.lat,
        p.lon,
        enc(&name),
        enc(&addr)
    )
}

const TENCENT: &str = "https://apis.map.qq.com/uri/v1/marker?marker=coord:";
const AMAP: &str = "https://uri.amap.com/marker?position=";

/// A location message, or None for any other text.
pub fn parse(text: &str) -> Option<Place> {
    if !text.starts_with("[位置]") {
        return None;
    }
    let (at, lat, lon, rest) = if let Some(at) = text.find(TENCENT) {
        let rest = &text[at + TENCENT.len()..];
        let end = rest
            .find(|c: char| c == ';' || c == '&' || c.is_whitespace())
            .unwrap_or(rest.len());
        let (lat, lon) = rest[..end].split_once(',')?;
        (at, lat.parse().ok()?, lon.parse().ok()?, rest)
    } else {
        let at = text.find(AMAP)?;
        let rest = &text[at + AMAP.len()..];
        let end = rest
            .find(|c: char| c == '&' || c.is_whitespace())
            .unwrap_or(rest.len());
        let (lon, lat) = rest[..end].split_once(',')?;
        (at, lat.parse().ok()?, lon.parse().ok()?, rest)
    };
    let (lat, lon): (f64, f64) = (lat, lon);
    if lat.abs() > 90.0 || lon.abs() > 180.0 || !lat.is_finite() || !lon.is_finite() {
        return None;
    }
    let mut lines = text[..at].lines();
    let mut name = lines
        .next()
        .unwrap_or("")
        .trim_start_matches("[位置]")
        .trim()
        .to_string();
    let address = lines.next().unwrap_or("").trim().to_string();
    if name.is_empty() {
        let first = rest.split_whitespace().next().unwrap_or("");
        if let Some(n) = first
            .split(['&', ';'])
            .find_map(|kv| kv.strip_prefix("name=").or(kv.strip_prefix("title:")))
        {
            name = dec(n);
        }
    }
    Some(Place {
        lat,
        lon,
        name,
        address,
    })
}

pub fn link(p: &Place) -> String {
    let t = text(p);
    t.rsplit('\n').next().unwrap_or("").to_string()
}

// ---------------------------------------------------------------- the map

/// WGS-84 → GCJ-02 (what Tencent Maps uses inside China).
pub fn gcj(lat: f64, lon: f64) -> (f64, f64) {
    if !(72.004..=137.8347).contains(&lon) || !(0.8293..=55.8271).contains(&lat) {
        return (lat, lon);
    }
    use std::f64::consts::PI;
    let (a, ee) = (6378245.0, 0.006_693_421_622_965_943);
    let (x, y) = (lon - 105.0, lat - 35.0);
    let mut dlat = -100.0 + 2.0 * x + 3.0 * y + 0.2 * y * y + 0.1 * x * y + 0.2 * x.abs().sqrt();
    dlat += (20.0 * (6.0 * x * PI).sin() + 20.0 * (2.0 * x * PI).sin()) * 2.0 / 3.0;
    dlat += (20.0 * (y * PI).sin() + 40.0 * (y / 3.0 * PI).sin()) * 2.0 / 3.0;
    dlat += (160.0 * (y / 12.0 * PI).sin() + 320.0 * (y * PI / 30.0).sin()) * 2.0 / 3.0;
    let mut dlon = 300.0 + x + 2.0 * y + 0.1 * x * x + 0.1 * x * y + 0.1 * x.abs().sqrt();
    dlon += (20.0 * (6.0 * x * PI).sin() + 20.0 * (2.0 * x * PI).sin()) * 2.0 / 3.0;
    dlon += (20.0 * (x * PI).sin() + 40.0 * (x / 3.0 * PI).sin()) * 2.0 / 3.0;
    dlon += (150.0 * (x / 12.0 * PI).sin() + 300.0 * (x / 30.0 * PI).sin()) * 2.0 / 3.0;
    let rad = lat / 180.0 * PI;
    let magic = 1.0 - ee * rad.sin() * rad.sin();
    let sq = magic.sqrt();
    dlat = (dlat * 180.0) / ((a * (1.0 - ee)) / (magic * sq) * PI);
    dlon = (dlon * 180.0) / (a / sq * rad.cos() * PI);
    (lat + dlat, lon + dlon)
}

/// Web Mercator pixels at `z` (256 px tiles) of a WGS-84 position.
pub fn world(lat: f64, lon: f64, z: f64) -> (f64, f64) {
    let (lat, lon) = gcj(lat, lon);
    let s = 256.0 * 2f64.powf(z);
    let sin = lat.clamp(-85.0511, 85.0511).to_radians().sin();
    (
        (lon + 180.0) / 360.0 * s,
        (0.5 - ((1.0 + sin) / (1.0 - sin)).ln() / (4.0 * std::f64::consts::PI)) * s,
    )
}
pub fn unworld(x: f64, y: f64, z: f64) -> (f64, f64) {
    let s = 256.0 * 2f64.powf(z);
    let lon = x / s * 360.0 - 180.0;
    let lat = (std::f64::consts::PI * (1.0 - 2.0 * y / s))
        .sinh()
        .atan()
        .to_degrees();
    let (glat, glon) = gcj(lat, lon);
    (lat - (glat - lat), lon - (glon - lon))
}

#[derive(Clone, Debug)]
pub struct View {
    pub cx: f64,
    pub cy: f64,
    pub z: f64,
}
impl View {
    pub fn at(lat: f64, lon: f64, z: f64) -> View {
        let (cx, cy) = world(lat, lon, z);
        View { cx, cy, z }
    }
    pub fn center(&self) -> (f64, f64) {
        unworld(self.cx, self.cy, self.z)
    }
    fn zoom_by(&mut self, dz: f64) {
        let nz = (self.z + dz).clamp(3.0, 18.0);
        let f = 2f64.powf(nz - self.z);
        self.cx *= f;
        self.cy *= f;
        self.z = nz;
    }
    /// Everything in `size`; `single`: the zoom for one point.
    pub fn fit(pts: &[(f64, f64)], size: Vec2, single: f64) -> Option<View> {
        match pts {
            [] => None,
            [p] => Some(View::at(p.0, p.1, single)),
            _ => {
                let mut z = 18.0;
                while z >= 3.0 {
                    let ws: Vec<(f64, f64)> = pts.iter().map(|p| world(p.0, p.1, z)).collect();
                    let (x0, x1) = ws
                        .iter()
                        .fold((f64::MAX, f64::MIN), |a, w| (a.0.min(w.0), a.1.max(w.0)));
                    let (y0, y1) = ws
                        .iter()
                        .fold((f64::MAX, f64::MIN), |a, w| (a.0.min(w.1), a.1.max(w.1)));
                    if x1 - x0 < size.x as f64 * 0.7 && y1 - y0 < size.y as f64 * 0.55 {
                        return Some(View {
                            cx: (x0 + x1) / 2.0,
                            cy: (y0 + y1) / 2.0,
                            z,
                        });
                    }
                    z -= 1.0;
                }
                Some(View::at(pts[0].0, pts[0].1, 3.0))
            }
        }
    }
}

type Key = (u8, u32, u32);

#[derive(Default)]
pub struct Tiles {
    tex: HashMap<Key, egui::TextureHandle>,
    loading: HashSet<Key>,
    failed: HashMap<Key, Instant>,
    slot: Arc<Mutex<Vec<(Key, Option<egui::ColorImage>)>>>,
}

impl Tiles {
    fn take(&mut self, ctx: &egui::Context) {
        let done: Vec<_> = std::mem::take(&mut *self.slot.lock().unwrap());
        for (k, img) in done {
            self.loading.remove(&k);
            match img {
                Some(i) => {
                    let t = ctx.load_texture(format!("tile{k:?}"), i, egui::TextureOptions::LINEAR);
                    self.tex.insert(k, t);
                }
                None => {
                    self.failed.insert(k, Instant::now());
                }
            }
        }
        if self.tex.len() > 120 {
            self.tex.clear(); // simple bound on memory; visible tiles load again
        }
    }
    fn get(&mut self, ctx: &egui::Context, k: Key) -> Option<egui::TextureId> {
        if let Some(t) = self.tex.get(&k) {
            return Some(t.id());
        }
        if self.loading.len() >= 8 || self.loading.contains(&k) {
            return None;
        }
        if self
            .failed
            .get(&k)
            .map(|t| t.elapsed().as_secs() < 15)
            .unwrap_or(false)
        {
            return None;
        }
        self.loading.insert(k);
        let (slot, ctx) = (self.slot.clone(), ctx.clone());
        std::thread::spawn(move || {
            // Tencent Maps tiles (GCJ-02, rows counted from the bottom)
            let url = format!(
                "https://rt{}.map.gtimg.com/tile?z={}&x={}&y={}&type=vector&styleid=3",
                (k.1 + k.2) & 3,
                k.0,
                k.1,
                (1i64 << k.0) - 1 - k.2 as i64
            );
            let img = ureq::get(&url)
                .timeout(std::time::Duration::from_secs(8))
                .call()
                .ok()
                .and_then(|r| {
                    let mut b = Vec::new();
                    std::io::Read::read_to_end(&mut r.into_reader(), &mut b).ok()?;
                    let i = image::load_from_memory(&b).ok()?.to_rgba8();
                    Some(egui::ColorImage::from_rgba_unmultiplied(
                        [i.width() as usize, i.height() as usize],
                        i.as_raw(),
                    ))
                });
            slot.lock().unwrap().push((k, img));
            ctx.request_repaint();
        });
        None
    }
}

pub struct Pin {
    pub lat: f64,
    pub lon: f64,
    pub color: Color32,
    pub label: String,
    /// "me": the blue dot with its accuracy circle instead of a pin
    pub me: Option<f64>,
}

/// Draws the map into `rect`. `interactive`: drag to move, wheel / double click to zoom.
pub fn map(
    ui: &mut egui::Ui,
    tiles: &mut Tiles,
    view: &mut View,
    rect: Rect,
    pins: &[Pin],
    interactive: bool,
    center_pin: bool,
) -> egui::Response {
    let sense = if interactive {
        egui::Sense::click_and_drag()
    } else {
        egui::Sense::click()
    };
    let r = ui.allocate_rect(rect, sense);
    let mut moved = false;
    if interactive {
        if r.dragged() {
            let d = r.drag_delta();
            view.cx -= d.x as f64;
            view.cy -= d.y as f64;
            moved = d != Vec2::ZERO;
        }
        if r.hovered() {
            let s = ui.input(|i| i.smooth_scroll_delta.y);
            if s != 0.0 {
                view.zoom_by(s as f64 / 120.0);
                moved = true;
            }
        }
        if r.double_clicked() {
            view.zoom_by(1.0);
            moved = true;
        }
    }
    let ctx = ui.ctx().clone();
    tiles.take(&ctx);
    let p = ui.painter_at(rect);
    p.rect_filled(rect, 0.0, Color32::from_rgb(0xf2, 0xef, 0xe9));
    let iz = view.z.round() as i32;
    let f = 2f64.powf(iz as f64 - view.z);
    let ts = (256.0 / f) as f32;
    let (ox, oy) = (view.cx * f, view.cy * f);
    let n = 1i64 << iz;
    let (w, h) = (rect.width() as f64, rect.height() as f64);
    let tx0 = ((ox - w / 2.0 * f) / 256.0).floor() as i64;
    let tx1 = ((ox + w / 2.0 * f) / 256.0).floor() as i64;
    let ty0 = ((oy - h / 2.0 * f) / 256.0).floor() as i64;
    let ty1 = ((oy + h / 2.0 * f) / 256.0).floor() as i64;
    for ty in ty0..=ty1 {
        if ty < 0 || ty >= n {
            continue;
        }
        for tx in tx0..=tx1 {
            let x = tx.rem_euclid(n);
            let sx = rect.center().x + ((tx * 256) as f64 - ox) as f32 / f as f32;
            let sy = rect.center().y + ((ty * 256) as f64 - oy) as f32 / f as f32;
            if let Some(t) = tiles.get(&ctx, (iz as u8, x as u32, ty as u32)) {
                p.image(
                    t,
                    Rect::from_min_size(Pos2::new(sx, sy), Vec2::splat(ts)),
                    Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                    Color32::WHITE,
                );
            }
        }
    }
    let screen = |lat: f64, lon: f64| {
        let (x, y) = world(lat, lon, view.z);
        Pos2::new(
            rect.center().x + (x - view.cx) as f32,
            rect.center().y + (y - view.cy) as f32,
        )
    };
    for pin in pins {
        let at = screen(pin.lat, pin.lon);
        if let Some(acc) = pin.me {
            let mpp = 156543.03392 * pin.lat.to_radians().cos() / 2f64.powf(view.z);
            let rad = ((acc / mpp) as f32).clamp(0.0, rect.width().max(rect.height()));
            p.circle_filled(
                at,
                rad,
                Color32::from_rgba_unmultiplied(0x4a, 0x8c, 0xf7, 0x30),
            );
            p.circle_filled(at, 9.0, Color32::WHITE);
            p.circle_filled(at, 6.5, Color32::from_rgb(0x3b, 0x82, 0xf6));
        } else {
            draw_pin(&p, at, pin.color);
        }
        if !pin.label.is_empty() {
            let g = p.layout_no_wrap(
                pin.label.clone(),
                egui::FontId::proportional(12.0),
                Color32::WHITE,
            );
            let b =
                Rect::from_center_size(at - Vec2::new(0.0, 52.0), g.size() + Vec2::new(16.0, 8.0));
            p.rect_filled(
                b,
                11.0,
                Color32::from_rgba_unmultiplied(0x20, 0x24, 0x45, 235),
            );
            p.galley(b.center() - g.size() / 2.0, g, Color32::WHITE);
        }
    }
    if center_pin {
        draw_pin(&p, rect.center(), Color32::from_rgb(0x19, 0xb9, 0x67));
    }
    p.text(
        rect.right_bottom() - Vec2::new(6.0, 4.0),
        Align2::RIGHT_BOTTOM,
        "© 高德地图",
        egui::FontId::proportional(9.5),
        Color32::from_black_alpha(150),
    );
    let mut r = r;
    if moved {
        r.mark_changed();
    }
    r
}

fn draw_pin(p: &egui::Painter, at: Pos2, color: Color32) {
    p.add(egui::Shape::ellipse_filled(
        at,
        Vec2::new(6.0, 2.0),
        Color32::from_black_alpha(50),
    ));
    let head = at - Vec2::new(0.0, 27.0);
    p.add(egui::Shape::convex_polygon(
        vec![
            at,
            head + Vec2::new(-10.5, 6.0),
            head + Vec2::new(10.5, 6.0),
        ],
        color,
        egui::Stroke::NONE,
    ));
    p.circle_filled(head, 13.0, color);
    p.circle_filled(head, 5.0, Color32::WHITE);
}

// ---------------------------------------------------------------- reverse geocoding

/// The Tencent location service key (and its signing secret, if the key has 签名校验 on). Never in the source:
/// the release build gets them from GitHub Actions secrets (TENCENT_MAP_KEY / TENCENT_MAP_SK) as the
/// environment variables LF_TENCENT_KEY / LF_TENCENT_SK.
pub fn key() -> (String, String) {
    (
        option_env!("LF_TENCENT_KEY")
            .unwrap_or("")
            .trim()
            .to_string(),
        option_env!("LF_TENCENT_SK")
            .unwrap_or("")
            .trim()
            .to_string(),
    )
}
pub fn has_key() -> bool {
    !key().0.is_empty()
}

/// The request of Tencent's reverse geocoder: parameters sorted by name; with a secret, `sig` is
/// md5(path + "?" + the raw sorted parameters + SK) as the Tencent WebService documentation describes.
pub fn geocoder_url(lat: f64, lon: f64, key: &str, sk: &str) -> String {
    let (glat, glon) = gcj(lat, lon);
    let params = [
        ("get_poi", "1".to_string()),
        ("key", key.to_string()),
        ("location", format!("{glat:.6},{glon:.6}")),
        (
            "poi_options",
            "address_format=short;radius=300;policy=2;orderby=_distance".to_string(),
        ),
    ];
    let raw = params
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&");
    let mut url = format!(
        "https://apis.map.qq.com/ws/geocoder/v1?{}",
        params
            .iter()
            .map(|(k, v)| format!("{k}={}", enc(v)))
            .collect::<Vec<_>>()
            .join("&")
    );
    if !sk.is_empty() {
        use md5::{Digest, Md5};
        let d = Md5::digest(format!("/ws/geocoder/v1?{raw}{sk}").as_bytes());
        url.push_str("&sig=");
        url.push_str(&d.iter().map(|b| format!("{b:02x}")).collect::<String>());
    }
    url
}

/// Name and address out of Tencent's answer: the nearest place within 100 m, else Tencent's recommended
/// description, else a landmark; Err carries Tencent's message (wrong key, quota used up…).
pub fn from_tencent(v: &serde_json::Value) -> Result<(String, String), String> {
    if v["status"].as_i64() != Some(0) {
        return Err(format!(
            "{} {}",
            v["status"],
            v["message"].as_str().unwrap_or("")
        ));
    }
    let r = &v["result"];
    let s = |x: &serde_json::Value| x.as_str().unwrap_or("").trim().to_string();
    let address = s(&r["address"]);
    if let Some(p) = r["pois"].as_array().and_then(|a| a.first()) {
        if p["_distance"].as_f64().unwrap_or(1e9) <= 100.0 && !s(&p["title"]).is_empty() {
            let a = s(&p["address"]);
            return Ok((s(&p["title"]), if a.is_empty() { address } else { a }));
        }
    }
    let name = [
        &r["formatted_addresses"]["recommend"],
        &r["address_reference"]["landmark_l2"]["title"],
        &r["address_reference"]["street"]["title"],
        &r["address_reference"]["town"]["title"],
    ]
    .iter()
    .map(|x| s(x))
    .find(|x| !x.is_empty())
    .unwrap_or_else(|| address.clone());
    Ok((name, address))
}

/// Name and address of a position, from the Tencent location service; empty without a key or an answer.
fn lookup(lat: f64, lon: f64) -> (String, String) {
    let (key, sk) = key();
    if key.is_empty() {
        return (String::new(), String::new());
    }
    let v = ureq::get(&geocoder_url(lat, lon, &key, &sk))
        .timeout(std::time::Duration::from_secs(6))
        .call()
        .ok()
        .and_then(|r| r.into_string().ok())
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok());
    match v.as_ref().map(from_tencent) {
        Some(Ok(r)) => r,
        Some(Err(e)) => {
            super::extras::log_line(&format!("腾讯位置服务：{e}"));
            (String::new(), String::new())
        }
        None => (String::new(), String::new()),
    }
}

// ---------------------------------------------------------------- state

pub struct Pick {
    pub target: String,
    view: Option<View>,
    place: Place,
    seq: u64,
    found: Arc<Mutex<Option<(u64, String, String)>>>,
    since_move: Option<Instant>,
    here: Option<crate::device::Fix>,
    searching: bool,
}

pub struct Live {
    pub peer: String,
    session: String,
    started: bool,
    last: Option<Instant>,
    view: Option<View>,
    fitted: bool,
    /// the app tags of our updates in flight (their answers tell whether the server forwards them)
    tags: HashSet<String>,
}

#[derive(Default)]
pub struct LocX {
    tiles: Tiles,
    pub pick: Option<Pick>,
    pub live: Option<Live>,
    /// who shares their position with us: (lat, lon, acc, last update)
    pub live_in: HashMap<String, (f64, f64, f64, Instant)>,
    offered: HashSet<String>,
    offer: Option<String>,
    status: Option<(String, bool)>,
    seq: u64,
    /// the small menu of the composer's 位置 button: (conversation, where)
    pub menu_at: Option<(String, Pos2)>,
    /// the sharing screen is put away; sharing goes on
    pub hidden: bool,
}

fn session_id() -> String {
    let mut b = [0u8; 8];
    let _ = getrandom::getrandom(&mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
}

impl App {
    /// The 位置 button of the composer.
    pub(super) fn location_menu(&mut self, target: &str, at: Pos2) {
        self.loc.menu_at = Some((target.to_string(), at));
    }

    pub(super) fn open_place(&mut self, ctx: &egui::Context, p: &Place) {
        ctx.open_url(egui::OpenUrl::new_tab(link(p)));
    }

    /// The card inside a message: name, address, a small map; click opens Tencent Maps.
    pub(super) fn place_card(&mut self, ui: &mut egui::Ui, p: &Place) -> egui::Response {
        let w = 250.0;
        let frame = egui::Frame::none()
            .fill(Color32::WHITE)
            .rounding(14.0)
            .show(ui, |ui| {
                ui.set_width(w);
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.add_space(10.0);
                    ui.add(
                        egui::Label::new(th::strong(
                            if p.name.is_empty() {
                                tr("位置")
                            } else {
                                p.name.clone()
                            },
                            14.5,
                            th::INK,
                        ))
                        .truncate(),
                    );
                });
                ui.horizontal(|ui| {
                    ui.add_space(10.0);
                    ui.add(
                        egui::Label::new(th::text(
                            if p.address.is_empty() {
                                coords(p.lat, p.lon)
                            } else {
                                p.address.clone()
                            },
                            11.5,
                            th::SECOND,
                        ))
                        .truncate(),
                    );
                });
                ui.add_space(6.0);
                let (rect, _) = ui.allocate_exact_size(Vec2::new(w, 116.0), egui::Sense::hover());
                let mut v = View::at(p.lat, p.lon, 16.0);
                let pin = [Pin {
                    lat: p.lat,
                    lon: p.lon,
                    color: Color32::from_rgb(0xe8, 0x45, 0x3c),
                    label: String::new(),
                    me: None,
                }];
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                map(
                    &mut child,
                    &mut self.loc.tiles,
                    &mut v,
                    rect,
                    &pin,
                    false,
                    false,
                );
            });
        frame
            .response
            .interact(egui::Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(tr("点一下在高德地图中打开"))
    }

    /// Over a conversation: somebody shares their position, or we do (the screen put away).
    pub(super) fn live_banner(&mut self, ui: &mut egui::Ui, peer: &str) {
        let mine = self
            .loc
            .live
            .as_ref()
            .map(|l| l.peer == peer)
            .unwrap_or(false);
        let theirs = self.loc.live_in.contains_key(peer);
        if !mine && !theirs {
            return;
        }
        let text = match (mine, theirs) {
            (true, true) => tr("你们正在共享实时位置，点此查看"),
            (true, false) => tr("你正在共享实时位置，点此查看"),
            _ => tr("对方正在共享实时位置，点此加入"),
        };
        let r = egui::Frame::none()
            .fill(Color32::from_rgb(0xe8, 0xf7, 0xee))
            .rounding(16.0)
            .inner_margin(egui::Margin::symmetric(12.0, 6.0))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(th::text(
                    format!("📍 {text}"),
                    12.5,
                    Color32::from_rgb(0x0f, 0x7a, 0x43),
                ));
            })
            .response
            .interact(egui::Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        if r.clicked() {
            if mine {
                self.loc.hidden = false;
            } else {
                self.start_live(peer);
            }
        }
    }

    fn incoming_live(&mut self, from: String, body: &str) {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(body) else {
            return;
        };
        match v["op"].as_str() {
            Some("stop") => {
                self.loc.live_in.remove(&from);
            }
            Some("start") | Some("update") => {
                let (Some(lat), Some(lon)) = (v["lat"].as_f64(), v["lon"].as_f64()) else {
                    return;
                };
                if lat.abs() > 90.0 || lon.abs() > 180.0 {
                    return;
                }
                let acc = v["acc"].as_f64().unwrap_or(0.0).clamp(0.0, 100000.0);
                let new = !self.loc.live_in.contains_key(&from);
                self.loc
                    .live_in
                    .insert(from.clone(), (lat, lon, acc, Instant::now()));
                let mine = self
                    .loc
                    .live
                    .as_ref()
                    .map(|l| l.peer == from)
                    .unwrap_or(false);
                if new && !mine && self.loc.offered.insert(from.clone()) {
                    self.loc.offer = Some(from);
                }
            }
            _ => {}
        }
    }

    /// Events for this module; returns the event when it is someone else's.
    pub(super) fn location_event(&mut self, e: Event) -> Option<Event> {
        match e {
            Event::Location { from, body } => {
                self.incoming_live(from, &body);
                None
            }
            Event::MessageResult { id, code, .. } if id.starts_with("live-") => {
                if let Some(l) = self.loc.live.as_mut() {
                    l.tags.remove(&id);
                }
                let text = match code {
                    200..=299 => None,
                    405 | 415 | 501 => Some(tr("服务端暂不支持实时位置共享，请联系服务端开启")),
                    404 | 480 => Some(tr("对方当前不在线，位置暂时发不过去")),
                    c => Some(format!("{}{c}）", tr("位置发送失败（"))),
                };
                self.loc.status = text.map(|t| (t, true));
                None
            }
            other => Some(other),
        }
    }

    fn live_send(
        &mut self,
        peer: &str,
        op: &str,
        fix: Option<&crate::device::Fix>,
        session: &str,
    ) -> String {
        let mut body = serde_json::json!({"v": 1, "op": op, "session": session, "time": crate::records::unix_now()});
        if let Some(f) = fix {
            body["lat"] = serde_json::json!((f.lat * 1e6).round() / 1e6);
            body["lon"] = serde_json::json!((f.lon * 1e6).round() / 1e6);
            body["acc"] = serde_json::json!((f.acc * 10.0).round() / 10.0);
        }
        self.loc.seq += 1;
        let tag = format!("live-{}", self.loc.seq);
        self.send(Command::Location {
            target: peer.to_string(),
            body: body.to_string(),
            tag: tag.clone(),
        });
        tag
    }

    fn my_fix(&self) -> Option<crate::device::Fix> {
        match self.x.locator.as_ref().map(|l| l.current()) {
            Some(crate::device::Loc::On(f)) => Some(f),
            _ => None,
        }
    }

    pub(super) fn start_pick(&mut self, target: &str) {
        self.relocate();
        self.loc.pick = Some(Pick {
            target: target.to_string(),
            view: None,
            place: Place::default(),
            seq: 0,
            found: Arc::new(Mutex::new(None)),
            since_move: None,
            here: None,
            searching: true,
        });
    }

    pub(super) fn start_live(&mut self, peer: &str) {
        if let Some(l) = &self.loc.live {
            if l.peer != peer {
                self.note(format!("{}{}", tr("已经在和 "), l.peer));
            }
            return;
        }
        self.relocate();
        self.loc.offered.insert(peer.to_string());
        self.loc.status = None;
        self.loc.hidden = false;
        self.loc.live = Some(Live {
            peer: peer.to_string(),
            session: session_id(),
            started: false,
            last: None,
            view: None,
            fitted: false,
            tags: HashSet::new(),
        });
    }

    fn stop_live(&mut self) {
        if let Some(l) = self.loc.live.take() {
            if l.started {
                self.live_send(&l.peer, "stop", None, &l.session);
            }
            self.note(tr("已结束位置共享"));
        }
    }

    /// Every frame: the location pop-ups, the pick dialog, the sharing screen.
    pub(super) fn location_frame(&mut self, ctx: &egui::Context) {
        self.loc.live_in.retain(|_, v| v.3.elapsed().as_secs() < 60);
        self.location_small_menu(ctx);
        self.offer_dialog(ctx);
        self.pick_ui(ctx);
        self.live_ui(ctx);
    }

    fn location_small_menu(&mut self, ctx: &egui::Context) {
        let Some((target, at)) = self.loc.menu_at.clone() else {
            return;
        };
        let group = target.starts_with(crate::groups::PREFIX);
        let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let area = egui::Area::new(egui::Id::new("location-menu"))
            .order(egui::Order::Tooltip)
            .pivot(Align2::LEFT_BOTTOM)
            .fixed_pos(at)
            .constrain(true)
            .show(ctx, |ui| {
                th::menu_card(ui, |ui| {
                    if ui.button(tr("发送位置")).clicked() {
                        self.start_pick(&target);
                        close = true;
                    }
                    if !group && ui.button(tr("共享实时位置")).clicked() {
                        self.start_live(&target);
                        close = true;
                    }
                });
            });
        let out = ctx.input(|i| i.pointer.any_pressed())
            && !area
                .response
                .rect
                .contains(ctx.input(|i| i.pointer.interact_pos().unwrap_or(Pos2::ZERO)));
        if close || out {
            self.loc.menu_at = None;
        }
    }

    fn offer_dialog(&mut self, ctx: &egui::Context) {
        let Some(peer) = self.loc.offer.clone() else {
            return;
        };
        if !self.loc.live_in.contains_key(&peer) {
            self.loc.offer = None;
            return;
        }
        let name = self.label_of(&peer);
        let mut done = None;
        egui::Area::new(egui::Id::new("live-offer"))
            .order(egui::Order::Foreground)
            .anchor(Align2::CENTER_TOP, Vec2::new(0.0, 60.0))
            .show(ctx, |ui| {
                th::menu_card(ui, |ui| {
                    ui.set_width(300.0);
                    ui.label(th::strong(
                        format!("{name}{}", tr(" 正在和你共享实时位置")),
                        15.0,
                        th::INK,
                    ));
                    ui.add_space(4.0);
                    if ui
                        .add(
                            egui::Button::new(th::text(
                                tr("查看并共享我的位置"),
                                14.5,
                                Color32::WHITE,
                            ))
                            .fill(th::ACCENT),
                        )
                        .clicked()
                    {
                        done = Some(true);
                    }
                    if ui.button(tr("忽略")).clicked() {
                        done = Some(false);
                    }
                });
            });
        if let Some(yes) = done {
            self.loc.offer = None;
            if yes {
                self.start_live(&peer);
            }
        }
    }

    fn pick_ui(&mut self, ctx: &egui::Context) {
        if self.loc.pick.is_none() {
            return;
        }
        let fix = self.my_fix();
        let loc_state = self.x.locator.as_ref().map(|l| l.current());
        let pick = self.loc.pick.as_mut().unwrap();
        if pick.here.is_none() {
            if let Some(f) = fix {
                pick.view = Some(View::at(f.lat, f.lon, 17.0));
                pick.here = Some(f);
                pick.searching = false;
                pick.since_move = Some(Instant::now() - std::time::Duration::from_secs(5));
            } else if !matches!(loc_state, Some(crate::device::Loc::Searching) | None)
                && pick.view.is_none()
            {
                pick.searching = false;
                pick.view = Some(View::at(39.9087, 116.3975, 11.0));
                pick.since_move = Some(Instant::now());
            }
        }
        if let Some((n, name, addr)) = pick.found.lock().unwrap().take() {
            if n == pick.seq {
                pick.place.name = name;
                pick.place.address = addr;
            }
        }
        if pick
            .since_move
            .map(|t| t.elapsed().as_millis() > 600)
            .unwrap_or(false)
        {
            pick.since_move = None;
            if let Some(v) = &pick.view {
                let (lat, lon) = v.center();
                pick.seq += 1;
                pick.place = Place {
                    lat,
                    lon,
                    name: String::new(),
                    address: String::new(),
                };
                let (slot, n, c) = (pick.found.clone(), pick.seq, ctx.clone());
                std::thread::spawn(move || {
                    let (a, b) = lookup(lat, lon);
                    *slot.lock().unwrap() = Some((n, a, b));
                    c.request_repaint();
                });
            }
        }
        if pick.since_move.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(200));
        }
        let screen = ctx.screen_rect();
        let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let mut send = None;
        let tiles = &mut self.loc.tiles;
        egui::Area::new(egui::Id::new("pick-place"))
            .order(egui::Order::Foreground)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let (rect, _) = ui.allocate_exact_size(screen.size(), egui::Sense::hover());
                ui.painter()
                    .rect_filled(rect, 0.0, Color32::from_black_alpha(120));
                let card = Rect::from_center_size(
                    rect.center(),
                    Vec2::new(
                        (rect.width() - 60.0).min(720.0),
                        (rect.height() - 60.0).min(620.0),
                    ),
                );
                ui.painter().rect_filled(card, 20.0, Color32::WHITE);
                let mut c = ui.new_child(egui::UiBuilder::new().max_rect(card.shrink(16.0)));
                c.horizontal(|ui| {
                    ui.label(th::strong(tr("发送位置"), 17.0, th::INK));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add(
                                egui::Button::new(th::text(tr("关闭"), 13.5, th::SECOND))
                                    .fill(th::LIGHT)
                                    .rounding(14.0),
                            )
                            .on_hover_text(tr("Esc 关闭"))
                            .clicked()
                        {
                            close = true;
                        }
                    });
                });
                c.add_space(6.0);
                let map_rect = Rect::from_min_size(
                    c.cursor().min,
                    Vec2::new(c.available_width(), c.available_height() - 110.0),
                );
                if let Some(v) = pick.view.as_mut() {
                    let mut pins = Vec::new();
                    if let Some(h) = &pick.here {
                        pins.push(Pin {
                            lat: h.lat,
                            lon: h.lon,
                            color: th::ACCENT,
                            label: String::new(),
                            me: Some(h.acc),
                        });
                    }
                    let mut mc = c.new_child(egui::UiBuilder::new().max_rect(map_rect));
                    let r = map(&mut mc, tiles, v, map_rect, &pins, true, true);
                    if r.changed() {
                        pick.since_move = Some(Instant::now());
                    }
                } else {
                    c.painter()
                        .rect_filled(map_rect, 12.0, Color32::from_rgb(0xf2, 0xef, 0xe9));
                    c.painter().text(
                        map_rect.center(),
                        Align2::CENTER_CENTER,
                        tr("正在定位…"),
                        egui::FontId::proportional(15.0),
                        th::SECOND,
                    );
                }
                c.advance_cursor_after_rect(map_rect);
                c.add_space(10.0);
                let title = if pick.searching {
                    tr("正在定位…")
                } else if pick.here.is_none() && pick.place.lat == 0.0 {
                    tr("无法确定电脑的位置，可以拖动地图选一个位置")
                } else if pick.place.name.is_empty() && !has_key() {
                    tr("这个版本没有配置腾讯位置服务，只能显示经纬度")
                } else if pick.place.name.is_empty() {
                    tr("地图上选定的位置")
                } else {
                    pick.place.name.clone()
                };
                c.add(egui::Label::new(th::strong(title, 15.5, th::INK)).truncate());
                let addr = if pick.place.address.is_empty() && pick.place.lat != 0.0 {
                    coords(pick.place.lat, pick.place.lon)
                } else {
                    pick.place.address.clone()
                };
                c.add(egui::Label::new(th::text(addr, 12.0, th::SECOND)).truncate());
                c.add_space(6.0);
                c.horizontal(|ui| {
                    if let Some(h) = pick.here.clone().filter(|_| {
                        th::soft(ui, &tr("回到我的位置"), th::LIGHT, th::ACCENT).clicked()
                    }) {
                        pick.view = Some(View::at(h.lat, h.lon, 17.0));
                        pick.since_move = Some(Instant::now());
                    }
                    ui.label(th::text(tr("拖动地图移动位置，滚轮缩放"), 12.0, th::SECOND));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if th::primary(
                            ui,
                            &tr("发送"),
                            pick.view.is_some() && pick.place.lat != 0.0,
                            96.0,
                        )
                        .clicked()
                        {
                            send = Some((pick.target.clone(), pick.place.clone()));
                        }
                    });
                });
            });
        if let Some((target, place)) = send {
            self.loc.pick = None;
            let t = text(&place);
            if target.starts_with(crate::groups::PREFIX) {
                self.send_group_text(&target, &t);
            } else {
                self.send_text(&target, &t);
                records::save_messages(&mut self.messages);
            }
        } else if close {
            self.loc.pick = None;
        }
    }

    fn live_ui(&mut self, ctx: &egui::Context) {
        let Some(live) = self.loc.live.as_ref() else {
            return;
        };
        let peer = live.peer.clone();
        let fix = self.my_fix();
        // mine goes out every 5 s
        if let Some(f) = &fix {
            let due = live
                .last
                .map(|t| t.elapsed().as_secs() >= 5)
                .unwrap_or(true);
            if due {
                let (op, session) = (
                    if live.started { "update" } else { "start" },
                    live.session.clone(),
                );
                let tag = self.live_send(&peer, op, Some(f), &session);
                let l = self.loc.live.as_mut().unwrap();
                l.started = true;
                l.last = Some(Instant::now());
                l.tags.insert(tag);
                if let Some(lc) = &self.x.locator {
                    lc.refresh();
                }
            }
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(500));
        if self.loc.hidden {
            return;
        }
        let them = self.loc.live_in.get(&peer).copied();
        let name = self.label_of(&peer);
        let status = self.loc.status.clone();
        let loc_note = match &self.x.loc {
            crate::device::Loc::Searching | crate::device::Loc::On(_) => None,
            other => Some(other.text()),
        };
        let screen = ctx.screen_rect();
        let mut end = false;
        let mut hide = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let tiles = &mut self.loc.tiles;
        let live = self.loc.live.as_mut().unwrap();
        egui::Area::new(egui::Id::new("live-share"))
            .order(egui::Order::Foreground)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let (rect, _) = ui.allocate_exact_size(screen.size(), egui::Sense::hover());
                let mut pins = Vec::new();
                if let Some(f) = &fix {
                    pins.push(Pin {
                        lat: f.lat,
                        lon: f.lon,
                        color: th::ACCENT,
                        label: tr("我"),
                        me: Some(f.acc),
                    });
                }
                if let Some((lat, lon, _, _)) = them {
                    pins.push(Pin {
                        lat,
                        lon,
                        color: th::ACCENT,
                        label: name.clone(),
                        me: None,
                    });
                }
                let pts: Vec<(f64, f64)> = pins.iter().map(|p| (p.lat, p.lon)).collect();
                if live.view.is_none() || (!live.fitted && pts.len() > 1) {
                    if let Some(v) = View::fit(&pts, rect.size(), 17.0) {
                        live.fitted = pts.len() > 1;
                        live.view = Some(v);
                    }
                }
                match live.view.as_mut() {
                    Some(v) => {
                        map(ui, tiles, v, rect, &pins, true, false);
                    }
                    None => {
                        ui.painter()
                            .rect_filled(rect, 0.0, Color32::from_rgb(0xf2, 0xef, 0xe9));
                        let t = if loc_note.is_some() {
                            tr("无法确定电脑的位置，位置暂时发不出去")
                        } else {
                            tr("正在定位…")
                        };
                        ui.painter().text(
                            rect.center(),
                            Align2::CENTER_CENTER,
                            t,
                            egui::FontId::proportional(16.0),
                            th::SECOND,
                        );
                    }
                }
                // the head card and the capsule buttons
                let head = Rect::from_center_size(
                    rect.center_top() + Vec2::new(0.0, 48.0),
                    Vec2::new((rect.width() - 40.0).min(520.0), 60.0),
                );
                ui.painter()
                    .rect_filled(head, 22.0, Color32::from_white_alpha(245));
                ui.painter().text(
                    head.center() - Vec2::new(0.0, 10.0),
                    Align2::CENTER_CENTER,
                    format!("{}{name}{}", tr("与 "), tr(" 共享实时位置")),
                    egui::FontId::new(15.5, th::bold()),
                    th::INK,
                );
                let (line, red) = match &status {
                    Some((t, red)) => (t.clone(), *red),
                    None if fix.is_none() => match &loc_note {
                        Some(t) => (t.clone(), true),
                        None => (tr("正在定位…"), false),
                    },
                    None if them.is_some() => (tr("对方正在共享 · 我的位置每 5 秒更新"), false),
                    None => (tr("我的位置每 5 秒更新 · 等待对方加入"), false),
                };
                ui.painter().text(
                    head.center() + Vec2::new(0.0, 12.0),
                    Align2::CENTER_CENTER,
                    line,
                    egui::FontId::proportional(12.0),
                    if red { th::RED } else { th::SECOND },
                );
                let bar = Rect::from_center_size(
                    rect.center_bottom() - Vec2::new(0.0, 46.0),
                    Vec2::new((rect.width() - 40.0).min(420.0), 48.0),
                );
                let mut b = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(bar)
                        .layout(egui::Layout::left_to_right(egui::Align::Center)),
                );
                let w = (bar.width() - 24.0) / 3.0;
                if b.add_sized(
                    [w, 44.0],
                    egui::Button::new(th::text(tr("看全部"), 14.5, th::ACCENT))
                        .fill(Color32::WHITE)
                        .rounding(22.0),
                )
                .clicked()
                {
                    live.view = View::fit(&pts, rect.size(), 17.0);
                }
                if b.add_sized(
                    [w, 44.0],
                    egui::Button::new(th::text(tr("收起"), 14.5, th::INK))
                        .fill(Color32::WHITE)
                        .rounding(22.0),
                )
                .on_hover_text(tr("继续在后台共享，从会话顶部回来"))
                .clicked()
                {
                    hide = true;
                }
                if b.add_sized(
                    [w, 44.0],
                    egui::Button::new(th::text(tr("结束共享"), 14.5, Color32::WHITE))
                        .fill(th::RED)
                        .rounding(22.0),
                )
                .clicked()
                {
                    end = true;
                }
            });
        if end {
            self.stop_live();
        } else if hide {
            self.loc.hidden = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn message_round_trip() {
        let p = Place {
            lat: 22.512345,
            lon: 113.94321,
            name: "深圳湾公园 A&B".into(),
            address: "广东省深圳市南山区".into(),
        };
        let t = text(&p);
        assert!(t.starts_with("[位置] 深圳湾公园 A&B\n广东省深圳市南山区\nhttps://apis.map.qq.com/uri/v1/marker?marker=coord:22.512345,113.943210;title:"));
        assert!(t.ends_with("&coord_type=1&referer=LineFacet"));
        let q = parse(&t).unwrap();
        assert_eq!(
            (q.name.as_str(), q.address.as_str()),
            ("深圳湾公园 A&B", "广东省深圳市南山区")
        );
        assert!((q.lat - p.lat).abs() < 1e-6 && (q.lon - p.lon).abs() < 1e-6);
        assert!(parse("你好").is_none());
        assert!(parse("[位置] x\ny\nhttps://uri.amap.com/marker?position=200,10").is_none());
        // the phone's text parses too
        let a = parse("[位置] 我的位置\n22.51234, 113.94321\nhttps://uri.amap.com/marker?position=113.943210,22.512340&name=%E6%88%91&coordinate=wgs84&callnative=0").unwrap();
        assert_eq!(a.name, "我的位置");
        // the phone's new (Tencent) text
        let b = parse("[位置] \n广东省深圳市\nhttps://apis.map.qq.com/uri/v1/marker?marker=coord:22.512340,113.943210;title:%E6%88%91;addr:x&coord_type=1&referer=LineFacet").unwrap();
        assert_eq!((b.name.as_str(), b.lat, b.lon), ("我", 22.51234, 113.94321));
    }
    #[test]
    fn tencent_geocoder() {
        let u = geocoder_url(39.9087, 116.3975, "ABC-KEY", "");
        assert!(u.starts_with(
            "https://apis.map.qq.com/ws/geocoder/v1?get_poi=1&key=ABC-KEY&location=39.910"
        ));
        assert!(!u.contains("sig="));
        // signed: md5 over the raw sorted parameters plus the secret
        let s = geocoder_url(39.9087, 116.3975, "ABC-KEY", "SECRET");
        let sig = s.rsplit("sig=").next().unwrap();
        assert_eq!(sig.len(), 32);
        let v: serde_json::Value = serde_json::from_str(r#"{"status":0,"result":{"address":"北京市东城区东长安街","formatted_addresses":{"recommend":"天安门广场"},"pois":[{"title":"天安门","address":"北京市东城区长安街","_distance":40}]}}"#).unwrap();
        assert_eq!(
            from_tencent(&v).unwrap(),
            ("天安门".to_string(), "北京市东城区长安街".to_string())
        );
        let far: serde_json::Value = serde_json::from_str(r#"{"status":0,"result":{"address":"北京市东城区东长安街","formatted_addresses":{"recommend":"天安门广场"},"pois":[{"title":"天安门","_distance":400}]}}"#).unwrap();
        assert_eq!(from_tencent(&far).unwrap().0, "天安门广场");
        let bad: serde_json::Value =
            serde_json::from_str(r#"{"status":311,"message":"key格式错误"}"#).unwrap();
        assert!(from_tencent(&bad).unwrap_err().contains("key格式错误"));
    }
    #[test]
    fn map_math() {
        // Beijing: GCJ shifts a few hundred metres; outside China nothing changes
        let (la, lo) = gcj(39.9087, 116.3975);
        assert!(
            (la - 39.9087).abs() > 0.0005
                && (la - 39.9087).abs() < 0.01
                && (lo - 116.3975).abs() < 0.01
        );
        assert_eq!(gcj(48.85, 2.35), (48.85, 2.35));
        let (x, y) = world(39.9087, 116.3975, 15.0);
        let (a, b) = unworld(x, y, 15.0);
        assert!((a - 39.9087).abs() < 1e-5 && (b - 116.3975).abs() < 1e-5);
        let v = View::fit(
            &[(22.5, 113.9), (22.6, 114.0)],
            Vec2::new(800.0, 600.0),
            17.0,
        )
        .unwrap();
        assert!(v.z >= 10.0 && v.z <= 14.0);
    }
}
