//! Colour emoji (Noto Emoji images, Apache-2.0, packed into assets/emoji/atlas.png): the picker shows them,
//! and messages draw any of these emoji as the yellow pictures instead of the font's grey outlines.
//! Messages still carry ordinary Unicode, so the phone shows its own emoji for the same text.

use egui::{Rect, Vec2};

const ATLAS: &[u8] = include_bytes!("../assets/emoji/atlas.png");
const LIST: &str = include_str!("../assets/emoji/emoji.txt");
const COLS: usize = 12;
const CELL: f32 = 64.0;

pub struct Emoji {
    tex: egui::TextureHandle,
    pub list: Vec<String>,
    size: Vec2,
}

impl Emoji {
    pub fn load(ctx: &egui::Context) -> Option<Emoji> {
        let img = image::load_from_memory(ATLAS).ok()?.to_rgba8();
        let (w, h) = img.dimensions();
        let ci = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], img.as_raw());
        let tex = ctx.load_texture("emoji-atlas", ci, egui::TextureOptions::LINEAR);
        Some(Emoji {
            tex,
            list: LIST
                .lines()
                .filter(|l| !l.is_empty())
                .map(|l| l.to_string())
                .collect(),
            size: Vec2::new(w as f32, h as f32),
        })
    }

    fn uv(&self, i: usize) -> Rect {
        let (c, r) = ((i % COLS) as f32, (i / COLS) as f32);
        Rect::from_min_size(
            egui::pos2(c * CELL / self.size.x, r * CELL / self.size.y),
            Vec2::new(CELL / self.size.x, CELL / self.size.y),
        )
    }

    pub fn image(&self, i: usize, px: f32) -> egui::Image<'static> {
        egui::Image::new(egui::load::SizedTexture::new(
            self.tex.id(),
            Vec2::splat(px),
        ))
        .uv(self.uv(i))
    }

    fn index(&self, s: &str) -> Option<usize> {
        let base: String = s.chars().filter(|c| *c != '\u{fe0f}').collect();
        self.list.iter().position(|e| *e == base)
    }

    /// The picker: one click inserts that emoji into `into`.
    pub fn picker(&self, ui: &mut egui::Ui, into: &mut String) {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::splat(4.0);
            for (i, e) in self.list.iter().enumerate() {
                if ui
                    .add(egui::ImageButton::new(self.image(i, 28.0)).frame(false))
                    .clicked()
                {
                    into.push_str(e);
                }
            }
        });
    }

    /// Text with our emoji drawn as pictures; everything else as normal text, wrapping like a label.
    pub fn text(&self, ui: &mut egui::Ui, text: &str, size: f32, color: egui::Color32) {
        let segs = self.split(text);
        if segs.iter().all(|s| matches!(s, Seg::Text(_))) {
            ui.label(crate::theme::text(text, size, color));
            return;
        }
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(0.0, 2.0);
            for s in segs {
                match s {
                    Seg::Text(t) => {
                        for (n, line) in t.split('\n').enumerate() {
                            if n > 0 {
                                ui.end_row();
                            }
                            if !line.is_empty() {
                                ui.label(crate::theme::text(line, size, color));
                            }
                        }
                    }
                    Seg::Emoji(i) => {
                        ui.add(self.image(i, size * 1.35));
                    }
                }
            }
        });
    }

    /// How many of `text`'s characters are drawn as pictures (they are a little wider than the glyphs).
    pub fn count(&self, text: &str) -> usize {
        self.split(text)
            .iter()
            .filter(|s| matches!(s, Seg::Emoji(_)))
            .count()
    }

    fn split(&self, text: &str) -> Vec<Seg> {
        let mut out = Vec::new();
        let mut cur = String::new();
        let chars: Vec<char> = text.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            let one = chars[i].to_string();
            let with_vs = if chars.get(i + 1) == Some(&'\u{fe0f}') {
                2
            } else {
                1
            };
            if let Some(n) = self.index(&one) {
                if !cur.is_empty() {
                    out.push(Seg::Text(std::mem::take(&mut cur)));
                }
                out.push(Seg::Emoji(n));
                i += with_vs;
                continue;
            }
            cur.push(chars[i]);
            i += 1;
        }
        if !cur.is_empty() {
            out.push(Seg::Text(cur));
        }
        out
    }
}

#[derive(Debug, PartialEq)]
enum Seg {
    Text(String),
    Emoji(usize),
}

#[cfg(test)]
mod tests {
    #[test]
    fn list_matches_atlas() {
        let n = super::LIST.lines().filter(|l| !l.is_empty()).count();
        let img = image::load_from_memory(super::ATLAS).unwrap();
        assert!(n <= (img.width() as usize / 64) * (img.height() as usize / 64));
        assert!(n >= 100);
    }
}
