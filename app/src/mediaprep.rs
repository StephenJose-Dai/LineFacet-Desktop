//! Pre-send processing for attachments. Pictures are scaled so the long side is at most `IMG_LONG`
//! and re-encoded as JPEG to save space; everything else is sent unchanged. (Desktop video is sent
//! as-is: a pure-Rust transcode would need heavy system codecs; the mobile client transcodes video.)

use std::path::Path;

pub const IMG_LONG: u32 = 1600;
pub const IMG_QUALITY: u8 = 85;

/// True for file names that look like still images we can re-encode.
pub fn is_image(name: &str) -> bool {
    matches!(
        ext(name).as_str(),
        "jpg" | "jpeg" | "png" | "gif" | "bmp" | "webp"
    )
}

pub fn is_video(name: &str) -> bool {
    matches!(
        ext(name).as_str(),
        "mp4" | "mov" | "mkv" | "webm" | "avi" | "3gp" | "m4v"
    )
}

fn ext(name: &str) -> String {
    name.rsplit('.').next().unwrap_or("").to_ascii_lowercase()
}

/// Replace a file name's extension (keeps the base name).
pub fn with_ext(name: &str, new_ext: &str) -> String {
    match name.rfind('.') {
        Some(i) => format!("{}.{}", &name[..i], new_ext),
        None => format!("{name}.{new_ext}"),
    }
}

/// Scale + re-encode an image file to JPEG. Returns None to send the original unchanged
/// (decode failed, or the picture is already small).
pub fn image_jpeg(path: &Path) -> Option<Vec<u8>> {
    let img = image::ImageReader::open(path)
        .ok()?
        .with_guessed_format()
        .ok()?
        .decode()
        .ok()?;
    let (w, h) = (img.width(), img.height());
    let scaled = if w.max(h) > IMG_LONG {
        let s = IMG_LONG as f32 / w.max(h) as f32;
        img.resize(
            ((w as f32 * s).round() as u32).max(1),
            ((h as f32 * s).round() as u32).max(1),
            image::imageops::FilterType::Lanczos3,
        )
    } else {
        img
    };
    let rgb = scaled.to_rgb8();
    let mut out = Vec::new();
    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, IMG_QUALITY);
    enc.encode(
        rgb.as_raw(),
        rgb.width(),
        rgb.height(),
        image::ExtendedColorType::Rgb8,
    )
    .ok()?;
    Some(out)
}

/// Transcode a video to a smaller H.264/AAC MP4 using the system `ffmpeg`, if it is installed. Returns the
/// output path on success, or None to send the original unchanged (ffmpeg missing or it failed). A pure-Rust
/// transcode would need heavy bundled codecs, so this uses the user's own ffmpeg when available.
pub fn video_ffmpeg(path: &Path) -> Option<std::path::PathBuf> {
    use std::process::{Command, Stdio};
    // ffmpeg must be on PATH
    let probe = Command::new("ffmpeg")
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    if !matches!(probe, Ok(s) if s.success()) {
        return None;
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let out = std::env::temp_dir().join(format!("linefacet_vid_{nanos}.mp4"));
    let status = Command::new("ffmpeg")
        .args(["-y", "-i"])
        .arg(path)
        .args([
            "-vf",
            "scale=1280:1280:force_original_aspect_ratio=decrease:force_divisible_by=2",
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-crf",
            "28",
            "-c:a",
            "aac",
            "-b:a",
            "96k",
            "-movflags",
            "+faststart",
        ])
        .arg(&out)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let ok = matches!(status, Ok(s) if s.success())
        && std::fs::metadata(&out)
            .map(|m| m.len() > 0)
            .unwrap_or(false);
    if ok {
        Some(out)
    } else {
        let _ = std::fs::remove_file(&out);
        None
    }
}

/// Decode arbitrary image bytes (e.g. a preview) to (width, height, rgba) for an egui texture.
/// Decoded and shrunk so the longer side is at most `max` pixels (thumbnails, the picture viewer).
pub fn decode_rgba_max(bytes: &[u8], max: u32) -> Option<(usize, usize, Vec<u8>)> {
    let img = image::load_from_memory(bytes).ok()?;
    let img = if img.width().max(img.height()) > max {
        img.thumbnail(max, max)
    } else {
        img
    };
    let rgba = img.to_rgba8();
    let (w, h) = (rgba.width() as usize, rgba.height() as usize);
    Some((w, h, rgba.into_raw()))
}

pub fn decode_rgba(bytes: &[u8]) -> Option<(usize, usize, Vec<u8>)> {
    let img = image::load_from_memory(bytes).ok()?;
    let rgba = img.to_rgba8();
    let (w, h) = (rgba.width() as usize, rgba.height() as usize);
    Some((w, h, rgba.into_raw()))
}
