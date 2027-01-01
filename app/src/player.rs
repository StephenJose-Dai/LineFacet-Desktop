//! In-app video player for video attachments, in the style of WeChat's: the picture over the whole
//! window, a round close button at the top right, at the bottom a play / pause triangle, the time and a
//! progress bar that can be clicked or dragged. The controls hide after 2 s without a click or mouse
//! movement while playing; a click on the picture shows or hides them. When the video ends, the triangle
//! (in the bar or in the middle) plays it again.
//!
//! The picture: the H.264 track read with the `mp4` crate, decoded with openh264 on a background thread.
//! The sound: decoded with symphonia and played with cpal; the picture follows the sound's clock. Other
//! formats (MKV, WebM, AVI, WMV, H.265…) are converted with the system's ffmpeg first; without ffmpeg the
//! system's player opens the file.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use egui::{Color32, Pos2, Rect, Stroke, Vec2};

type Frame = (usize, usize, Vec<u8>);
type SoundClock = Arc<Mutex<Option<(Arc<AtomicUsize>, u32, usize)>>>;

/// The wall clock used when there is no sound (and after the sound has ended).
struct Clock {
    base: Option<Instant>,
    offset: f64,
}

impl Clock {
    fn now(&self) -> f64 {
        self.offset + self.base.map(|b| b.elapsed().as_secs_f64()).unwrap_or(0.0)
    }
}

const HIDE_AFTER: f64 = 2.0;

pub struct Player {
    #[allow(dead_code)]
    pub name: String,
    pub path: PathBuf,
    /// what is decoded: the file itself, or its ffmpeg conversion
    play_path: Arc<Mutex<PathBuf>>,
    converted: Arc<Mutex<Option<PathBuf>>>,
    frame: Arc<Mutex<Option<Frame>>>,
    tex: Option<egui::TextureHandle>,
    size: Vec2,
    /// quarter turns clockwise (phones store portrait videos turned, with a rotation in the track header)
    turns: Arc<AtomicU64>,
    duration: Arc<Mutex<f64>>,
    stop: Arc<AtomicBool>,
    paused: bool,
    ended: Arc<AtomicBool>,
    clock: Arc<Mutex<Clock>>,
    /// decoded sound waiting to be started on this (UI) thread; the clip itself is not Send
    pcm: Arc<Mutex<Option<Arc<crate::tones::Pcm>>>>,
    clip: Option<crate::tones::Clip>,
    /// the sound's position, rate and length (samples), read by the picture thread
    audio: SoundClock,
    output: Option<String>,
    pub error: Arc<Mutex<Option<String>>>,
    /// shown while nothing plays yet (converting the format)
    note: Arc<Mutex<Option<String>>>,
    /// controls: last click / mouse movement, and whether they are shown
    touched: Instant,
    controls: bool,
    /// the progress bar being dragged: the position it shows
    dragging: Option<f64>,
    /// the message it came from, for the right-click / long-press menu
    pub msg: Option<crate::records::Msg>,
}

impl Drop for Player {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(c) = self.converted.lock().unwrap().take() {
            let _ = std::fs::remove_file(c);
        }
    }
}

impl Player {
    /// Whether this looks like a container the player reads without converting.
    pub fn can_play(name: &str) -> bool {
        let n = name.to_lowercase();
        [".mp4", ".m4v", ".mov", ".3gp", ".3g2"]
            .iter()
            .any(|e| n.ends_with(e))
    }

    pub fn start(path: &Path, name: &str, output: Option<String>, ctx: &egui::Context) -> Player {
        let p = Player {
            name: name.to_string(),
            path: path.to_path_buf(),
            play_path: Arc::new(Mutex::new(path.to_path_buf())),
            converted: Arc::new(Mutex::new(None)),
            frame: Arc::new(Mutex::new(None)),
            tex: None,
            size: Vec2::ZERO,
            turns: Arc::new(AtomicU64::new(0)),
            duration: Arc::new(Mutex::new(0.0)),
            stop: Arc::new(AtomicBool::new(false)),
            paused: false,
            ended: Arc::new(AtomicBool::new(false)),
            clock: Arc::new(Mutex::new(Clock {
                base: Some(Instant::now()),
                offset: 0.0,
            })),
            pcm: Arc::new(Mutex::new(None)),
            clip: None,
            audio: Arc::new(Mutex::new(None)),
            output,
            error: Arc::new(Mutex::new(None)),
            note: Arc::new(Mutex::new(None)),
            touched: Instant::now(),
            controls: true,
            dragging: None,
            msg: None,
        };
        p.spawn_sound(ctx.clone(), path.to_path_buf());
        p.spawn_picture(ctx.clone(), 0.0);
        p
    }

    /// The sound: decoded whole (short phone videos), started on the UI thread at the picture's position.
    fn spawn_sound(&self, ctx: egui::Context, path: PathBuf) {
        let (slot, stop) = (self.pcm.clone(), self.stop.clone());
        std::thread::spawn(move || {
            let Some(pcm) = std::fs::read(&path)
                .ok()
                .and_then(|b| crate::tones::decode_any(&b))
            else {
                return;
            };
            if stop.load(Ordering::Relaxed) || pcm.samples.is_empty() {
                return;
            }
            *slot.lock().unwrap() = Some(Arc::new(pcm));
            ctx.request_repaint();
        });
    }

    /// The pictures from `from` seconds on.
    fn spawn_picture(&self, ctx: egui::Context, from: f64) {
        let (note, pcm_slot, play_path, converted) = (
            self.note.clone(),
            self.pcm.clone(),
            self.play_path.clone(),
            self.converted.clone(),
        );
        let (frame, turns, duration, stop, ended, clock, audio, error) = (
            self.frame.clone(),
            self.turns.clone(),
            self.duration.clone(),
            self.stop.clone(),
            self.ended.clone(),
            self.clock.clone(),
            self.audio.clone(),
            self.error.clone(),
        );
        std::thread::spawn(move || {
            let now = || -> f64 {
                if let Some((pos, rate, len)) = audio.lock().unwrap().as_ref() {
                    let p = pos.load(Ordering::Relaxed);
                    if p + 2 < *len {
                        return p as f64 / *rate as f64;
                    }
                }
                clock.lock().unwrap().now()
            };
            let mut show = |t: f64, f: &mut dyn FnMut() -> Frame| {
                // wait for the frame's time; drop it when we are far behind
                loop {
                    if stop.load(Ordering::Relaxed) {
                        return false;
                    }
                    let d = t - now();
                    if d <= 0.0 {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_secs_f64(d.min(0.02)));
                }
                if now() - t < 0.25 {
                    *frame.lock().unwrap() = Some(f());
                    ctx.request_repaint();
                }
                true
            };
            let path = play_path.lock().unwrap().clone();
            if let Err(e) = decode(&path, &stop, &turns, &duration, from, &mut show) {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                if converted.lock().unwrap().is_some() {
                    *error.lock().unwrap() = Some(e);
                } else {
                    // not MP4 + H.264 (MKV, WebM, AVI, WMV, FLV, MPEG, H.265…): convert with ffmpeg, then play
                    *note.lock().unwrap() = Some(crate::i18n::tr("正在转换视频格式，请稍候…"));
                    ctx.request_repaint();
                    match crate::mediaprep::video_ffmpeg(&path) {
                        Some(conv) if !stop.load(Ordering::Relaxed) => {
                            *note.lock().unwrap() = None;
                            *converted.lock().unwrap() = Some(conv.clone());
                            *play_path.lock().unwrap() = conv.clone();
                            if let Some(p) = std::fs::read(&conv)
                                .ok()
                                .and_then(|b| crate::tones::decode_any(&b))
                            {
                                if !p.samples.is_empty() {
                                    *pcm_slot.lock().unwrap() = Some(Arc::new(p));
                                }
                            }
                            {
                                let mut c = clock.lock().unwrap();
                                c.offset = 0.0;
                                if c.base.is_some() {
                                    c.base = Some(Instant::now());
                                }
                            }
                            if let Err(e2) = decode(&conv, &stop, &turns, &duration, 0.0, &mut show)
                            {
                                *error.lock().unwrap() = Some(e2);
                            }
                        }
                        Some(conv) => {
                            let _ = std::fs::remove_file(&conv);
                        }
                        None => {
                            *note.lock().unwrap() = None;
                            *error.lock().unwrap() = Some(e);
                        }
                    }
                }
            }
            if !stop.load(Ordering::Relaxed) {
                ended.store(true, Ordering::Relaxed);
                ctx.request_repaint();
            }
        });
    }

    fn position(&self) -> f64 {
        if let Some((pos, rate, len)) = self.audio.lock().unwrap().as_ref() {
            let p = pos.load(Ordering::Relaxed);
            if p + 2 < *len {
                return p as f64 / *rate as f64;
            }
        }
        self.clock.lock().unwrap().now()
    }

    fn set_paused(&mut self, on: bool) {
        self.paused = on;
        let mut c = self.clock.lock().unwrap();
        if on {
            c.offset = c.now();
            c.base = None;
        } else {
            c.base = Some(Instant::now());
        }
        if let Some(clip) = &self.clip {
            clip.paused.store(on, Ordering::Relaxed);
        }
    }

    /// Jump to `t` seconds (also used to play again from the start after the end).
    fn seek(&mut self, ctx: &egui::Context, t: f64) {
        if self.note.lock().unwrap().is_some() {
            return; // still converting
        }
        let dur = *self.duration.lock().unwrap();
        let t = t.clamp(0.0, (dur - 0.05).max(0.0));
        self.stop.store(true, Ordering::Relaxed);
        self.stop = Arc::new(AtomicBool::new(false));
        self.ended = Arc::new(AtomicBool::new(false));
        {
            let mut c = self.clock.lock().unwrap();
            c.offset = t;
            c.base = if self.paused {
                None
            } else {
                Some(Instant::now())
            };
        }
        if let Some(clip) = &self.clip {
            clip.seek(t as f32);
        }
        self.spawn_picture(ctx.clone(), t);
    }

    fn play_pause(&mut self, ctx: &egui::Context) {
        if self.ended.load(Ordering::Relaxed) {
            self.paused = false;
            self.seek(ctx, 0.0);
            if let Some(clip) = &self.clip {
                clip.paused.store(false, Ordering::Relaxed);
            }
        } else {
            let p = !self.paused;
            self.set_paused(p);
        }
        self.touched = Instant::now();
        self.controls = true;
    }

    /// Draws the player over the whole window. Returns (close, open in the system's player, menu at).
    pub fn ui(&mut self, ctx: &egui::Context) -> (bool, bool, Option<Pos2>) {
        // the sound is ready: start it where the picture is
        let ready = self.pcm.lock().unwrap().take();
        if let Some(pcm) = ready {
            let rate = pcm.rate;
            if let Some(clip) = crate::tones::Clip::start(self.output.as_deref(), pcm) {
                let c = self.clock.lock().unwrap();
                let at = (c.now() * rate as f64) as usize;
                clip.pos.store(at.min(clip.len), Ordering::Relaxed);
                clip.paused.store(c.base.is_none(), Ordering::Relaxed);
                drop(c);
                *self.audio.lock().unwrap() = Some((clip.pos.clone(), clip.rate, clip.len));
                self.clip = Some(clip);
            }
        }
        if let Some((w, h, rgba)) = self.frame.lock().unwrap().take() {
            let img = egui::ColorImage::from_rgba_unmultiplied([w, h], &rgba);
            self.size = Vec2::new(w as f32, h as f32);
            match &mut self.tex {
                Some(t) => t.set(img, egui::TextureOptions::LINEAR),
                None => {
                    self.tex =
                        Some(ctx.load_texture("video-player", img, egui::TextureOptions::LINEAR))
                }
            }
        }
        let ended = self.ended.load(Ordering::Relaxed);
        // a format nothing here can play: the system's player, without asking
        if self.error.lock().unwrap().is_some() {
            return (false, true, None);
        }
        let mut close = ctx.input(|i| i.key_pressed(egui::Key::Escape));
        let mut menu = None;
        if ctx.input(|i| i.pointer.delta() != Vec2::ZERO || i.key_pressed(egui::Key::Space)) {
            self.touched = Instant::now();
            self.controls = true;
        }
        if ctx.input(|i| i.key_pressed(egui::Key::Space)) {
            self.play_pause(ctx);
        }
        let idle = self.touched.elapsed().as_secs_f64() >= HIDE_AFTER;
        if idle && !self.paused && !ended && self.dragging.is_none() && self.tex.is_some() {
            self.controls = false;
        }
        let show = self.controls || self.paused || ended || self.tex.is_none();
        let screen = ctx.screen_rect();
        egui::Area::new(egui::Id::new("video-player"))
            .order(egui::Order::Foreground)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let (rect, r) =
                    ui.allocate_exact_size(screen.size(), egui::Sense::click_and_drag());
                let p = ui.painter().clone();
                p.rect_filled(rect, 0.0, Color32::BLACK);
                // the picture: whole, same shape, over the whole window
                if let Some(t) = &self.tex {
                    let turns = self.turns.load(Ordering::Relaxed) % 4;
                    let s = if turns % 2 == 1 {
                        Vec2::new(self.size.y, self.size.x)
                    } else {
                        self.size
                    };
                    let k = (rect.width() / s.x).min(rect.height() / s.y);
                    let img = Rect::from_center_size(rect.center(), s * k);
                    let mut mesh = egui::Mesh::with_texture(t.id());
                    let uv = [
                        Pos2::new(0.0, 0.0),
                        Pos2::new(1.0, 0.0),
                        Pos2::new(1.0, 1.0),
                        Pos2::new(0.0, 1.0),
                    ];
                    let corners = [
                        img.left_top(),
                        img.right_top(),
                        img.right_bottom(),
                        img.left_bottom(),
                    ];
                    for (i, c) in corners.iter().enumerate() {
                        // turning the picture clockwise: each screen corner takes the texture corner before it
                        mesh.vertices.push(egui::epaint::Vertex {
                            pos: *c,
                            uv: uv[(i + 4 - turns as usize) % 4],
                            color: Color32::WHITE,
                        });
                    }
                    mesh.indices.extend_from_slice(&[0, 1, 2, 0, 2, 3]);
                    p.add(egui::Shape::mesh(mesh));
                } else {
                    let waiting = self.note.lock().unwrap().clone().unwrap_or_default();
                    if waiting.is_empty() {
                        spinner(&p, rect.center(), ui.input(|i| i.time));
                        ctx.request_repaint();
                    } else {
                        p.text(
                            rect.center(),
                            egui::Align2::CENTER_CENTER,
                            waiting,
                            egui::FontId::proportional(15.0),
                            Color32::from_white_alpha(200),
                        );
                    }
                }
                // a big triangle in the middle while paused or at the end
                let big = Rect::from_center_size(rect.center(), Vec2::splat(76.0));
                let mut on_control = false;
                if (self.paused || ended) && self.tex.is_some() {
                    let hover = ui.rect_contains_pointer(big);
                    p.circle_filled(
                        big.center(),
                        38.0,
                        Color32::from_black_alpha(if hover { 150 } else { 110 }),
                    );
                    p.circle_stroke(
                        big.center(),
                        38.0,
                        Stroke::new(2.0_f32, Color32::from_white_alpha(220)),
                    );
                    triangle(&p, big.center() + Vec2::new(4.0, 0.0), 20.0, Color32::WHITE);
                    if hover && r.clicked() {
                        self.play_pause(ctx);
                    }
                    on_control |= hover;
                }
                let mut seek_to = None;
                if show {
                    // close: a round button at the top right
                    let x = Rect::from_center_size(
                        rect.right_top() + Vec2::new(-34.0, 34.0),
                        Vec2::splat(40.0),
                    );
                    let hx = ui.rect_contains_pointer(x);
                    p.circle_filled(
                        x.center(),
                        20.0,
                        Color32::from_black_alpha(if hx { 170 } else { 120 }),
                    );
                    let d = 7.0;
                    let st = Stroke::new(2.2_f32, Color32::WHITE);
                    p.line_segment(
                        [x.center() + Vec2::new(-d, -d), x.center() + Vec2::new(d, d)],
                        st,
                    );
                    p.line_segment(
                        [x.center() + Vec2::new(d, -d), x.center() + Vec2::new(-d, d)],
                        st,
                    );
                    if hx && r.clicked() {
                        close = true;
                    }
                    on_control |= hx;
                    // the bottom: shade, triangle / pause, time, progress, length
                    let shade =
                        Rect::from_min_max(Pos2::new(rect.min.x, rect.max.y - 96.0), rect.max);
                    let mut m = egui::Mesh::default();
                    let (top, bottom) = (Color32::TRANSPARENT, Color32::from_black_alpha(170));
                    for (pt, c) in [
                        (shade.left_top(), top),
                        (shade.right_top(), top),
                        (shade.right_bottom(), bottom),
                        (shade.left_bottom(), bottom),
                    ] {
                        m.colored_vertex(pt, c);
                    }
                    m.add_triangle(0, 1, 2);
                    m.add_triangle(0, 2, 3);
                    p.add(egui::Shape::mesh(m));
                    let y = rect.max.y - 34.0;
                    let pp =
                        Rect::from_center_size(Pos2::new(rect.min.x + 36.0, y), Vec2::splat(36.0));
                    let hp = ui.rect_contains_pointer(pp);
                    if self.paused || ended {
                        triangle(&p, pp.center() + Vec2::new(2.0, 0.0), 11.0, Color32::WHITE);
                    } else {
                        for dx in [-5.0, 5.0] {
                            p.rect_filled(
                                Rect::from_center_size(
                                    pp.center() + Vec2::new(dx, 0.0),
                                    Vec2::new(4.0, 18.0),
                                ),
                                1.5,
                                Color32::WHITE,
                            );
                        }
                    }
                    if hp && r.clicked() {
                        self.play_pause(ctx);
                    }
                    on_control |= hp;
                    let dur = *self.duration.lock().unwrap();
                    let pos = self.dragging.unwrap_or(if ended {
                        dur
                    } else {
                        self.position().min(dur.max(0.0))
                    });
                    let font = egui::FontId::proportional(12.5);
                    let light = Color32::from_white_alpha(230);
                    p.text(
                        Pos2::new(pp.max.x + 8.0, y),
                        egui::Align2::LEFT_CENTER,
                        mmss(pos),
                        font.clone(),
                        light,
                    );
                    p.text(
                        Pos2::new(rect.max.x - 18.0, y),
                        egui::Align2::RIGHT_CENTER,
                        mmss(dur),
                        font,
                        light,
                    );
                    let bar = Rect::from_min_max(
                        Pos2::new(pp.max.x + 58.0, y - 12.0),
                        Pos2::new(rect.max.x - 64.0, y + 12.0),
                    );
                    let track = Rect::from_center_size(bar.center(), Vec2::new(bar.width(), 3.0));
                    p.rect_filled(track, 1.5, Color32::from_white_alpha(70));
                    let f = if dur > 0.0 {
                        (pos / dur).clamp(0.0, 1.0) as f32
                    } else {
                        0.0
                    };
                    p.rect_filled(
                        Rect::from_min_size(
                            track.min,
                            Vec2::new(track.width() * f, track.height()),
                        ),
                        1.5,
                        Color32::WHITE,
                    );
                    let hb = ui.rect_contains_pointer(bar);
                    p.circle_filled(
                        Pos2::new(track.min.x + track.width() * f, track.center().y),
                        if hb || self.dragging.is_some() {
                            7.0
                        } else {
                            5.0
                        },
                        Color32::WHITE,
                    );
                    on_control |= hb;
                    // click or drag on the bar: jump there (on release)
                    let at_pointer = |x: f32| -> f64 {
                        (((x - track.min.x) / track.width().max(1.0)).clamp(0.0, 1.0) as f64) * dur
                    };
                    if let Some(pt) = r.interact_pointer_pos() {
                        if (r.drag_started() && bar.contains(pt))
                            || (self.dragging.is_some() && r.dragged())
                        {
                            self.dragging = Some(at_pointer(pt.x));
                            self.touched = Instant::now();
                        }
                        if r.clicked() && bar.contains(pt) {
                            seek_to = Some(at_pointer(pt.x));
                        }
                    }
                    if r.drag_stopped() {
                        if let Some(t) = self.dragging.take() {
                            seek_to = Some(t);
                        }
                    }
                }
                if let Some(t) = seek_to {
                    if dur_known(&self.duration) {
                        self.seek(ctx, t);
                    }
                }
                if r.secondary_clicked() || r.long_touched() {
                    menu = r.interact_pointer_pos();
                }
                if r.clicked() && !on_control && self.dragging.is_none() {
                    // like WeChat: a tap shows or hides the controls
                    self.controls = !show;
                    self.touched = Instant::now();
                }
                if r.double_clicked() {
                    self.play_pause(ctx);
                }
            });
        if !self.paused && !ended {
            ctx.request_repaint_after(std::time::Duration::from_millis(150));
        }
        (close, false, menu)
    }
}

fn dur_known(d: &Mutex<f64>) -> bool {
    *d.lock().unwrap() > 0.0
}

fn triangle(p: &egui::Painter, c: Pos2, r: f32, color: Color32) {
    p.add(egui::Shape::convex_polygon(
        vec![
            c + Vec2::new(-r * 0.75, -r),
            c + Vec2::new(r, 0.0),
            c + Vec2::new(-r * 0.75, r),
        ],
        color,
        Stroke::NONE,
    ));
}

fn spinner(p: &egui::Painter, c: Pos2, t: f64) {
    for i in 0..8 {
        let a = (i as f64 / 8.0 + t * 0.9).fract() * std::f64::consts::TAU;
        let alpha = 60 + (i * 24) as u8;
        p.circle_filled(
            c + Vec2::new(a.cos() as f32, a.sin() as f32) * 18.0,
            3.2,
            Color32::from_white_alpha(alpha),
        );
    }
}

/// The first picture of a video, upright and at most `max` pixels wide or high (the bubble's thumbnail).
pub fn first_frame(path: &Path, max: u32) -> Option<Frame> {
    let (stop, turns, dur) = (AtomicBool::new(false), AtomicU64::new(0), Mutex::new(0.0));
    let mut got = None;
    let _ = decode(path, &stop, &turns, &dur, 0.0, &mut |_, f| {
        got = Some(f());
        false
    });
    let Some((w, h, rgba)) = got else {
        // other formats: one picture from the system's ffmpeg, when there is one
        let out = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-i"])
            .arg(path)
            .args(["-frames:v", "1", "-f", "image2pipe", "-vcodec", "png", "-"])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;
        let img = image::load_from_memory(&out.stdout).ok()?;
        let img = if img.width().max(img.height()) > max {
            img.thumbnail(max, max)
        } else {
            img
        };
        let rgba = img.to_rgba8();
        return Some((
            rgba.width() as usize,
            rgba.height() as usize,
            rgba.into_raw(),
        ));
    };
    let img = image::RgbaImage::from_raw(w as u32, h as u32, rgba)?;
    let img = match turns.load(Ordering::Relaxed) % 4 {
        1 => image::imageops::rotate90(&img),
        2 => image::imageops::rotate180(&img),
        3 => image::imageops::rotate270(&img),
        _ => img,
    };
    let img = image::DynamicImage::ImageRgba8(img);
    let img = if img.width().max(img.height()) > max {
        img.thumbnail(max, max)
    } else {
        img
    };
    let rgba = img.to_rgba8();
    Some((
        rgba.width() as usize,
        rgba.height() as usize,
        rgba.into_raw(),
    ))
}

fn mmss(s: f64) -> String {
    let s = s.max(0.0) as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

/// Reads the H.264 track and hands each decoded picture (with its time in seconds) to `show`, which
/// returns false to stop.
fn decode(
    path: &Path,
    stop: &AtomicBool,
    turns: &AtomicU64,
    duration: &Mutex<f64>,
    from: f64,
    show: &mut dyn FnMut(f64, &mut dyn FnMut() -> Frame) -> bool,
) -> Result<(), String> {
    let f = std::fs::File::open(path)
        .map_err(|e| format!("{}{e}", crate::i18n::tr("无法打开视频：")))?;
    let size = f.metadata().map(|m| m.len()).unwrap_or(0);
    let mut r = mp4::Mp4Reader::read_header(std::io::BufReader::new(f), size)
        .map_err(|_| crate::i18n::tr("这个视频的格式暂不支持在软件内播放，可以用系统播放器打开"))?;
    let mut other = None;
    let mut found = None;
    for (id, t) in r.tracks() {
        match t.media_type() {
            Ok(mp4::MediaType::H264) => found = Some(*id),
            Ok(mp4::MediaType::H265) => other = Some("H.265"),
            Ok(mp4::MediaType::VP9) => other = Some("VP9"),
            _ => {}
        }
    }
    let Some(id) = found else {
        return Err(match other {
            Some(c) => format!(
                "{c}{}",
                crate::i18n::tr(" 编码的视频暂不支持在软件内播放，可以用系统播放器打开")
            ),
            None => crate::i18n::tr("这个文件里没有可以播放的画面，可以用系统播放器打开"),
        });
    };
    let t = &r.tracks()[&id];
    let m = &t.trak.tkhd.matrix;
    let q = if m.a == 0 && m.b > 0 && m.c < 0 {
        1
    } else if m.a < 0 && m.d < 0 {
        2
    } else if m.a == 0 && m.b < 0 && m.c > 0 {
        3
    } else {
        0
    };
    turns.store(q, Ordering::Relaxed);
    let n = t.sample_count();
    let total = t.duration().as_secs_f64();
    *duration.lock().unwrap() = total;
    let step = if n > 0 { total / n as f64 } else { 1.0 / 30.0 };
    let mut head = Vec::new();
    for ps in [
        t.sequence_parameter_set().ok(),
        t.picture_parameter_set().ok(),
    ]
    .into_iter()
    .flatten()
    {
        head.extend_from_slice(&[0, 0, 0, 1]);
        head.extend_from_slice(ps);
    }
    // no flush after each unit: phone videos use B-frames, whose pictures come out later and in order
    let mut dec = openh264::decoder::Decoder::with_api_config(
        openh264::OpenH264API::from_source(),
        openh264::decoder::DecoderConfig::new()
            .flush_after_decode(openh264::decoder::Flush::NoFlush),
    )
    .map_err(|e| format!("{}{e}", crate::i18n::tr("视频解码器无法启动：")))?;
    // seeking: start at the last keyframe before `from`; pictures before `from` are decoded but not shown
    let first = if from > 0.0 && n > 0 {
        let want = ((from / step) as u32 + 1).min(n);
        match &t.trak.mdia.minf.stbl.stss {
            Some(ss) => ss
                .entries
                .iter()
                .copied()
                .filter(|&k| k <= want)
                .max()
                .unwrap_or(1),
            None => want,
        }
    } else {
        1
    };
    let mut shown = (first - 1) as u64;
    let mut annexb = Vec::new();
    for i in first..=n {
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        let Ok(Some(s)) = r.read_sample(id, i) else {
            continue;
        };
        annexb.clear();
        if s.is_sync || i == 1 {
            annexb.extend_from_slice(&head);
        }
        let b: &[u8] = &s.bytes;
        let mut o = 0;
        while o + 4 <= b.len() {
            let l = u32::from_be_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]) as usize;
            o += 4;
            if l == 0 || o + l > b.len() {
                break;
            }
            annexb.extend_from_slice(&[0, 0, 0, 1]);
            annexb.extend_from_slice(&b[o..o + l]);
            o += l;
        }
        if let Ok(Some(yuv)) = dec.decode(&annexb) {
            let at = shown as f64 * step;
            shown += 1;
            if at + step / 2.0 >= from && !show(at, &mut || rgba(&yuv)) {
                return Ok(());
            }
        }
    }
    if let Ok(rest) = dec.flush_remaining() {
        for yuv in rest {
            let at = shown as f64 * step;
            shown += 1;
            if at + step / 2.0 >= from && !show(at, &mut || rgba(&yuv)) {
                return Ok(());
            }
        }
    }
    if shown == (first - 1) as u64 && n > 0 {
        // e.g. H.264 4:4:4 or 10-bit, which the decoder here does not do
        return Err(crate::i18n::tr(
            "这个视频的编码暂不支持在软件内播放，可以用系统播放器打开",
        ));
    }
    Ok(())
}

fn rgba(yuv: &openh264::decoder::DecodedYUV) -> Frame {
    use openh264::formats::YUVSource;
    let (w, h) = yuv.dimensions();
    let mut out = vec![0u8; w * h * 4];
    yuv.write_rgba8(&mut out);
    (w, h, out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn containers() {
        assert!(Player::can_play("VID_20261231.MP4"));
        assert!(Player::can_play("a.mov"));
        assert!(!Player::can_play("a.webm"));
        assert_eq!(mmss(75.4), "1:15");
    }

    /// LF_TEST_MP4=/path/to/phone.mp4 cargo test: decodes every picture and the sound of a real file.
    #[test]
    fn decodes_a_real_file() {
        let Ok(p) = std::env::var("LF_TEST_MP4") else {
            return;
        };
        let (stop, turns, dur) = (AtomicBool::new(false), AtomicU64::new(9), Mutex::new(0.0));
        let mut n = 0;
        let mut size = (0, 0);
        decode(Path::new(&p), &stop, &turns, &dur, 0.0, &mut |_, f| {
            let (w, h, rgba) = f();
            assert_eq!(rgba.len(), w * h * 4);
            size = (w, h);
            n += 1;
            true
        })
        .unwrap();
        eprintln!(
            "frames {n} size {size:?} turns {} duration {}",
            turns.load(Ordering::Relaxed),
            dur.lock().unwrap()
        );
        assert!(n > 10);
        let pcm = crate::tones::decode_any(&std::fs::read(&p).unwrap()).expect("sound");
        assert!(pcm.samples.len() > 1000);
    }
}
