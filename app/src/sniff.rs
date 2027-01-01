//! What a file really is — "video", "audio" or "image" (None: something else / cannot tell) — from its
//! content, not its name. Same rules as the phone (Sniff.java): MP4 / MOV / 3GP / M4A by the tracks inside,
//! MKV / WebM, AVI, WMV / WMA, FLV, MPEG-TS / PS, Ogg, RealMedia, raw H.264 / H.265, MP3, AAC, FLAC, WAV,
//! AMR, AIFF, CAF, APE, MIDI, JPEG, PNG, GIF, BMP, WebP, HEIC / AVIF, TIFF.

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

const VIDEO_EXT: &[&str] = &[
    "mp4", "m4v", "mov", "qt", "3gp", "3g2", "3gpp", "mkv", "webm", "avi", "wmv", "asf", "flv",
    "f4v", "ts", "mts", "m2ts", "m2t", "mpg", "mpeg", "mpe", "m1v", "m2v", "vob", "ogv", "rm",
    "rmvb", "divx", "xvid", "dv", "mxf", "h264", "264", "h265", "265", "hevc", "y4m",
];
const AUDIO_EXT: &[&str] = &[
    "mp3", "m4a", "m4b", "aac", "wav", "wave", "ogg", "oga", "opus", "flac", "amr", "awb", "wma",
    "mka", "ape", "aif", "aiff", "aifc", "caf", "mid", "midi", "ac3", "eac3", "dts", "wv", "spx",
    "mp2", "mpa", "au", "snd", "ra", "3ga",
];
const IMAGE_EXT: &[&str] = &[
    "jpg", "jpeg", "jpe", "jfif", "png", "gif", "bmp", "webp", "heic", "heif", "avif", "tif",
    "tiff", "ico",
];

pub fn ext(name: &str) -> String {
    match name.rfind('.') {
        Some(i) => name[i + 1..].to_ascii_lowercase(),
        None => String::new(),
    }
}

/// From the file name alone.
pub fn by_name(name: &str) -> Option<&'static str> {
    let e = ext(name);
    if e.is_empty() {
        None
    } else if VIDEO_EXT.contains(&e.as_str()) {
        Some("video")
    } else if AUDIO_EXT.contains(&e.as_str()) {
        Some("audio")
    } else if IMAGE_EXT.contains(&e.as_str()) {
        Some("image")
    } else {
        None
    }
}

/// Containers that may hold only sound or also a picture: the name alone does not settle these.
pub fn ambiguous(name: &str) -> bool {
    matches!(
        ext(name).as_str(),
        "" | "mp4"
            | "3gp"
            | "3gpp"
            | "3g2"
            | "mkv"
            | "webm"
            | "ogg"
            | "asf"
            | "rm"
            | "ts"
            | "mpg"
            | "mpeg"
            | "bin"
            | "dat"
    )
}

fn find(b: &[u8], s: &[u8], from: usize) -> Option<usize> {
    if s.is_empty() || b.len() < s.len() {
        return None;
    }
    (from..=b.len() - s.len()).find(|&i| &b[i..i + s.len()] == s)
}

/// A Matroska CodecID element (0x86, one-byte size) whose value starts with `s`.
fn find_codec(b: &[u8], s: &[u8]) -> bool {
    let mut i = 0;
    while let Some(p) = find(b, s, i) {
        if p >= 2 && b[p - 2] == 0x86 {
            return true;
        }
        i = p + 1;
    }
    false
}

fn iso_bmff(b: &[u8]) -> bool {
    b.len() >= 12
        && matches!(
            &b[4..8],
            b"ftyp" | b"moov" | b"mdat" | b"wide" | b"free" | b"skip"
        )
}

fn brand_kind(b: &[u8]) -> Option<&'static str> {
    if b.len() < 12 || &b[4..8] != b"ftyp" {
        return None;
    }
    match &b[8..12] {
        b"M4A " | b"M4B " | b"M4P " | b"F4A " => Some("audio"),
        b"heic" | b"heix" | b"heim" | b"heis" | b"mif1" | b"msf1" | b"avif" | b"avis" => {
            Some("image")
        }
        _ => None,
    }
}

/// `hdlr` boxes: a 'vide' handler = video, only 'soun' = audio.
fn handlers(b: &[u8]) -> Option<&'static str> {
    let mut sound = false;
    let mut i = 0;
    while let Some(p) = find(b, b"hdlr", i) {
        if p + 16 <= b.len() {
            match &b[p + 12..p + 16] {
                b"vide" => return Some("video"),
                b"soun" => sound = true,
                _ => {}
            }
        }
        i = p + 4;
    }
    sound.then_some("audio")
}

/// From the first bytes of a file (64 KB or more is best).
pub fn bytes(b: &[u8]) -> Option<&'static str> {
    let n = b.len();
    if n < 4 {
        return None;
    }
    let at = |i: usize, s: &[u8]| i + s.len() <= n && &b[i..i + s.len()] == s;
    let u = |i: usize| b.get(i).copied().unwrap_or(0);
    if u(0) == 0xFF && u(1) == 0xD8 && u(2) == 0xFF {
        return Some("image");
    }
    if at(0, b"\x89PNG") || at(0, b"GIF8") || at(0, b"II*\0") || at(0, b"MM\0*") {
        return Some("image");
    }
    if at(0, b"BM") && n > 14 && b[6..10] == [0, 0, 0, 0] {
        return Some("image");
    }
    if iso_bmff(b) {
        let brand = brand_kind(b);
        if brand == Some("image") {
            return brand;
        }
        return handlers(b).or(brand).or(Some("video"));
    }
    if at(0, b"RIFF") && n >= 12 {
        return match &b[8..12] {
            b"AVI " | b"CDXA" => Some("video"),
            b"WAVE" => Some("audio"),
            b"WEBP" => Some("image"),
            _ => None,
        };
    }
    if at(0, &[0x1A, 0x45, 0xDF, 0xA3]) {
        if find_codec(b, b"V_") {
            return Some("video");
        }
        if find_codec(b, b"A_") {
            return Some("audio");
        }
        return Some("video");
    }
    if at(0, &[0x30, 0x26, 0xB2, 0x75, 0x8E, 0x66, 0xCF, 0x11]) {
        let video = [
            0xC0, 0xEF, 0x19, 0xBC, 0x4D, 0x5B, 0xCF, 0x11, 0xA8, 0xFD, 0x00, 0x80, 0x5F, 0x5C,
            0x44, 0x2B,
        ];
        return Some(if find(b, &video, 0).is_some() {
            "video"
        } else {
            "audio"
        });
    }
    if at(0, b"FLV") && n > 4 {
        return Some(if u(4) & 1 != 0 { "video" } else { "audio" });
    }
    if at(0, b".RMF") {
        return Some(if find(b, b"VIDO", 0).is_some() {
            "video"
        } else {
            "audio"
        });
    }
    if at(0, b".ra\xfd") {
        return Some("audio");
    }
    if at(0, b"OggS") {
        return Some(
            if find(b, b"theora", 0).is_some() || find(b, b"\x01video", 0).is_some() {
                "video"
            } else {
                "audio"
            },
        );
    }
    if n >= 378 && u(0) == 0x47 && u(188) == 0x47 && u(376) == 0x47 {
        return Some("video");
    }
    if n >= 197 && u(4) == 0x47 && u(196) == 0x47 {
        return Some("video");
    }
    if u(0) == 0 && u(1) == 0 && u(2) == 1 && (u(3) == 0xBA || u(3) == 0xB3) {
        return Some("video");
    }
    if u(0) == 0 && u(1) == 0 && (u(2) == 1 || (u(2) == 0 && u(3) == 1)) {
        let nal = u(if u(2) == 1 { 3 } else { 4 });
        if matches!(nal & 0x1F, 7 | 9) || matches!((nal >> 1) & 0x3F, 32 | 35) {
            return Some("video");
        }
    }
    if at(0, b"DVD") || at(0, b"YUV4MPEG2") {
        return Some("video");
    }
    for m in [
        &b"ID3"[..],
        b"fLaC",
        b"#!AMR",
        b"MThd",
        b"caff",
        b"MAC ",
        b"wvpk",
        b".snd",
        b"#!SILK",
    ] {
        if at(0, m) {
            return Some("audio");
        }
    }
    if at(0, b"FORM") && (at(8, b"AIFF") || at(8, b"AIFC")) {
        return Some("audio");
    }
    if u(0) == 0x0B && u(1) == 0x77 {
        return Some("audio");
    }
    if (u(0) == 0xFF && u(1) & 0xE0 == 0xE0 && u(1) & 0x06 != 0)
        || (u(0) == 0xFF && u(1) & 0xF6 == 0xF0)
    {
        return Some("audio");
    }
    None
}

/// The whole file: the head, and for MP4-family files the track list wherever it is.
pub fn file(path: &Path) -> Option<&'static str> {
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let mut head = vec![0u8; len.min(1 << 20) as usize];
    f.read_exact(&mut head).ok()?;
    if iso_bmff(&head) {
        let brand = brand_kind(&head);
        if brand == Some("image") {
            return brand;
        }
        return iso_tracks(&mut f, len).or(brand).or(Some("video"));
    }
    bytes(&head)
}

fn iso_tracks(f: &mut std::fs::File, len: u64) -> Option<&'static str> {
    let mut pos = 0u64;
    for _ in 0..64 {
        if pos + 8 > len {
            return None;
        }
        f.seek(SeekFrom::Start(pos)).ok()?;
        let mut h = [0u8; 8];
        f.read_exact(&mut h).ok()?;
        let mut size = u32::from_be_bytes([h[0], h[1], h[2], h[3]]) as u64;
        let mut header = 8;
        if size == 1 {
            let mut l = [0u8; 8];
            f.read_exact(&mut l).ok()?;
            size = u64::from_be_bytes(l);
            header = 16;
        } else if size == 0 {
            size = len - pos;
        }
        if size < header {
            return None;
        }
        if &h[4..8] == b"moov" {
            let mut moov = vec![0u8; size.min(32 << 20) as usize];
            f.seek(SeekFrom::Start(pos)).ok()?;
            f.read_exact(&mut moov).ok()?;
            return handlers(&moov);
        }
        pos += size;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bx(kind: &[u8], body: &[u8]) -> Vec<u8> {
        let mut v = ((8 + body.len()) as u32).to_be_bytes().to_vec();
        v.extend_from_slice(kind);
        v.extend_from_slice(body);
        v
    }
    fn mp4(handlers: &[&[u8]], brand: &[u8], moov_last: bool) -> Vec<u8> {
        let mut traks = Vec::new();
        for h in handlers {
            let mut hd = vec![0u8; 8];
            hd.extend_from_slice(h);
            hd.extend_from_slice(&[0u8; 12]);
            traks.extend(bx(b"trak", &bx(b"mdia", &bx(b"hdlr", &hd))));
        }
        let mut ft = brand.to_vec();
        ft.extend_from_slice(&[0; 4]);
        ft.extend_from_slice(brand);
        let (ftyp, moov, mdat) = (
            bx(b"ftyp", &ft),
            bx(b"moov", &traks),
            bx(b"mdat", &[0u8; 2000]),
        );
        if moov_last {
            [ftyp, mdat, moov].concat()
        } else {
            [ftyp, moov, mdat].concat()
        }
    }

    #[test]
    fn content_decides_not_the_name() {
        let dir = std::env::temp_dir().join(format!("lf-sniff-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let cases: Vec<(&str, Vec<u8>, Option<&str>)> = vec![
            (
                "phone.m4a",
                mp4(&[b"vide", b"soun"], b"isom", true),
                Some("video"),
            ),
            ("voice.mp4", mp4(&[b"soun"], b"isom", false), Some("audio")),
            ("song.mp4", mp4(&[], b"M4A ", false), Some("audio")),
            ("photo.mp4", mp4(&[], b"heic", false), Some("image")),
            (
                "clip.dat",
                [
                    &b"\x1a\x45\xdf\xa3"[..],
                    &[0; 20],
                    b"\x86\x8fV_MPEG4/ISO/AVC",
                    &[0; 50],
                ]
                .concat(),
                Some("video"),
            ),
            (
                "music.webm",
                [
                    &b"\x1a\x45\xdf\xa3"[..],
                    &[0; 20],
                    b"\x86\x86A_OPUS",
                    &[0; 50],
                ]
                .concat(),
                Some("audio"),
            ),
            (
                "a.bin",
                [&b"RIFF\0\0\0\0AVI LIST"[..], &[0; 40]].concat(),
                Some("video"),
            ),
            (
                "b.bin",
                [&b"RIFF\0\0\0\0WAVEfmt "[..], &[0; 40]].concat(),
                Some("audio"),
            ),
            (
                "c.bin",
                [&b"FLV\x01\x05"[..], &[0; 40]].concat(),
                Some("video"),
            ),
            (
                "d.bin",
                [&b"FLV\x01\x04"[..], &[0; 40]].concat(),
                Some("audio"),
            ),
            (
                "e.ogg",
                [&b"OggS"[..], &[0; 24], b"\x80theora", &[0; 40]].concat(),
                Some("video"),
            ),
            (
                "f.ogg",
                [&b"OggS"[..], &[0; 24], b"\x01vorbis", &[0; 40]].concat(),
                Some("audio"),
            ),
            ("g", [&b"ID3\x04"[..], &[0; 40]].concat(), Some("audio")),
            (
                "h.txt",
                [&b"\xff\xd8\xff\xe0"[..], &[0; 40]].concat(),
                Some("image"),
            ),
            (
                "i.ts",
                [[0x47u8].as_slice(), &[0; 187]].concat().repeat(3),
                Some("video"),
            ),
            ("k.txt", b"hello, this is text".to_vec(), None),
        ];
        for (n, b, want) in cases {
            let p = dir.join(n);
            std::fs::write(&p, &b).unwrap();
            assert_eq!(file(&p), want, "{n}");
        }
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(by_name("a.MKV"), Some("video"));
        assert_eq!(by_name("a.flac"), Some("audio"));
        assert!(ambiguous("x.mp4") && !ambiguous("x.avi"));
    }

    /// LF_SNIFF_DIR=/dir cargo test: every file named v* must be video, a* audio, i* image.
    #[test]
    fn real_files() {
        let Ok(d) = std::env::var("LF_SNIFF_DIR") else {
            return;
        };
        for e in std::fs::read_dir(d).unwrap().flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            let want = match n.chars().next() {
                Some('v') => "video",
                Some('a') => "audio",
                Some('i') => "image",
                _ => continue,
            };
            assert_eq!(file(&e.path()), Some(want), "{n}");
        }
    }
}
