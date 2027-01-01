//! The app's sounds — the very files the Android client ships (`res/raw/*.nlrec`): 19 ringtones, 14 message
//! tones, 8 waiting tones (heard while the other side rings), the dial-key notes and the spoken "not
//! connected" prompts. NLREC4 = mono 16-bit PCM in AES-256-GCM blocks; the built-in key is the same as on
//! Android (it stops the sounds being played or swapped outside the app, nothing more).
//!
//! [`Player`] plays one sound on an output device, once or looping; dropping it stops the sound.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use sha2::{Digest, Sha256};

const KEY: &str = "bb9b9409b32eb1ca5bc6f211f3623562bac79246d905e0854d250b93e9e309ee";

pub const RING_NAMES: &[&str] = &[
    "钢琴序曲",
    "经典电话",
    "水晶铃声",
    "清风",
    "数字节拍",
    "Linefacet 经典 1",
    "Linefacet 经典 2",
    "Linefacet 经典 3",
    "Linefacet 经典 4",
    "Linefacet 经典 5",
    "Linefacet 经典 6",
    "木琴跳跃",
    "八音盒",
    "吉他拨弦",
    "竖琴流水",
    "电子脉冲",
    "晨光",
    "竹韵",
    "复古双铃",
];
const RING_FILES: &[&str] = &[
    "ring_piano",
    "ring_classic",
    "ring_crystal",
    "ring_breeze",
    "ring_digital",
    "ring_legacy_1",
    "ring_legacy_2",
    "ring_legacy_3",
    "ring_legacy_4",
    "ring_legacy_5",
    "ring_legacy_6",
    "ring_xylophone",
    "ring_musicbox",
    "ring_guitar",
    "ring_harp",
    "ring_pulse",
    "ring_morning",
    "ring_bamboo",
    "ring_twinbell",
];
pub const SMS_NAMES: &[&str] = &[
    "水滴",
    "清脆玻璃",
    "钢琴双音",
    "轻柔提示",
    "单音叮",
    "Linefacet 经典提示",
    "气泡",
    "木琴",
    "风铃",
    "轻敲",
    "上扬",
    "拨弦",
    "电子短音",
    "小铃铛",
];
const SMS_FILES: &[&str] = &[
    "sms_drop",
    "sms_glass",
    "sms_piano",
    "sms_soft",
    "sms_ping",
    "sms_legacy",
    "sms_bubble",
    "sms_xylophone",
    "sms_chime",
    "sms_knock",
    "sms_rise",
    "sms_pluck",
    "sms_beep",
    "sms_bell",
];
pub const WAIT_NAMES: &[&str] = &[
    "标准等待音（嘟—嘟—）",
    "钢琴序曲",
    "八音盒",
    "吉他拨弦",
    "竖琴流水",
    "清风",
    "晨光",
    "竹韵",
];
const WAIT_FILES: &[&str] = &[
    "wait_standard",
    "ring_piano",
    "ring_musicbox",
    "ring_guitar",
    "ring_harp",
    "ring_breeze",
    "ring_morning",
    "ring_bamboo",
];

macro_rules! files {
    ($($n:literal),* $(,)?) => { &[$(($n, include_bytes!(concat!("../assets/tones/", $n, ".nlrec")) as &[u8])),*] };
}
static FILES: &[(&str, &[u8])] = files!(
    "ring_piano",
    "ring_classic",
    "ring_crystal",
    "ring_breeze",
    "ring_digital",
    "ring_legacy_1",
    "ring_legacy_2",
    "ring_legacy_3",
    "ring_legacy_4",
    "ring_legacy_5",
    "ring_legacy_6",
    "ring_xylophone",
    "ring_musicbox",
    "ring_guitar",
    "ring_harp",
    "ring_pulse",
    "ring_morning",
    "ring_bamboo",
    "ring_twinbell",
    "sms_drop",
    "sms_glass",
    "sms_piano",
    "sms_soft",
    "sms_ping",
    "sms_legacy",
    "sms_bubble",
    "sms_xylophone",
    "sms_chime",
    "sms_knock",
    "sms_rise",
    "sms_pluck",
    "sms_beep",
    "sms_bell",
    "wait_standard",
    "key_0",
    "key_1",
    "key_2",
    "key_3",
    "key_4",
    "key_5",
    "key_6",
    "key_7",
    "key_8",
    "key_9",
    "key_10",
    "key_11",
    "say_busy",
    "say_declined",
    "say_noanswer",
    "say_offline",
    "say_invalid",
    "say_denied",
    "say_line",
);

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Ring,
    Sms,
    Wait,
}

/// The choice as stored in the settings: `builtin:<n>` or `silent` (same ids as Android).
pub fn names(kind: Kind) -> &'static [&'static str] {
    match kind {
        Kind::Ring => RING_NAMES,
        Kind::Sms => SMS_NAMES,
        Kind::Wait => WAIT_NAMES,
    }
}

pub fn label(kind: Kind, id: &str) -> String {
    if id == "silent" {
        return "无声".into();
    }
    if let Some(f) = id.strip_prefix("file:") {
        return imported_name(f);
    }
    id.strip_prefix("builtin:")
        .and_then(|n| n.parse::<usize>().ok())
        .and_then(|n| names(kind).get(n))
        .map(|s| s.to_string())
        .unwrap_or_else(|| names(kind)[0].to_string())
}

fn file_for(kind: Kind, id: &str) -> Option<&'static str> {
    if id == "silent" {
        return None;
    }
    let n = id
        .strip_prefix("builtin:")
        .and_then(|n| n.parse::<usize>().ok())
        .unwrap_or(0);
    let list = match kind {
        Kind::Ring => RING_FILES,
        Kind::Sms => SMS_FILES,
        Kind::Wait => WAIT_FILES,
    };
    Some(list.get(n).copied().unwrap_or(list[0]))
}

/// A decoded sound: mono samples and their rate.
pub struct Pcm {
    pub rate: u32,
    pub samples: Vec<i16>,
}

/// NLREC4: `"NLREC4" | 8 random | rate u32 | 1 u16 | 2 u16 | sha256(label\0name)` then blocks
/// `size u32 | AES-GCM(PCM)` with nonce = random8 || index, closed by a size-0 tag block.
pub fn decode(name: &str, b: &[u8]) -> Option<Pcm> {
    if b.len() < 74 || &b[..6] != b"NLREC4" {
        return None;
    }
    let h = &b[..54];
    let rate = u32::from_be_bytes(h[14..18].try_into().ok()?);
    if u16::from_be_bytes([h[18], h[19]]) != 1 || u16::from_be_bytes([h[20], h[21]]) != 2 {
        return None;
    }
    let binding = Sha256::digest(format!("Linefacet-prompt-v1\0{name}").as_bytes());
    if h[22..54] != binding[..] {
        return None;
    }
    let mut key = [0u8; 32];
    for (i, k) in key.iter_mut().enumerate() {
        *k = u8::from_str_radix(&KEY[2 * i..2 * i + 2], 16).ok()?;
    }
    let gcm = Aes256Gcm::new(&key.into());
    let (mut pos, mut count, mut pcm) = (54usize, 0u32, Vec::new());
    loop {
        let size = u32::from_be_bytes(b.get(pos..pos + 4)?.try_into().ok()?) as usize;
        pos += 4;
        let mut nonce = [0u8; 12];
        nonce[..8].copy_from_slice(&h[6..14]);
        nonce[8..].copy_from_slice(&count.to_be_bytes());
        let kind = if size == 0 { b'F' } else { b'D' };
        let mut aad = h.to_vec();
        aad.extend_from_slice(name.as_bytes());
        aad.push(0);
        aad.extend_from_slice(&count.to_be_bytes());
        aad.push(kind);
        let len = if size == 0 { 16 } else { size };
        let part = gcm
            .decrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: b.get(pos..pos + len)?,
                    aad: &aad,
                },
            )
            .ok()?;
        pos += len;
        if size == 0 {
            break;
        }
        pcm.extend(
            part.chunks_exact(2)
                .map(|c| i16::from_le_bytes([c[0], c[1]])),
        );
        count += 1;
    }
    Some(Pcm { rate, samples: pcm })
}

/// Decoded sounds, kept after first use (the larger ringtones are a few hundred KB of PCM).
fn sound(name: &str) -> Option<Arc<Pcm>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Arc<Pcm>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    if let Some(p) = cache.lock().unwrap().get(name) {
        return Some(p.clone());
    }
    let (_, bytes) = FILES.iter().find(|(n, _)| *n == name)?;
    let p = Arc::new(decode(name, bytes)?);
    cache.lock().unwrap().insert(name.to_string(), p.clone());
    Some(p)
}

/// One sound playing on an output device. Dropping it stops the sound.
pub struct Player {
    _stream: cpal::Stream,
}

impl Player {
    fn start(output: Option<&str>, pcm: Arc<Pcm>, looped: bool, volume: f32) -> Option<Player> {
        let host = cpal::default_host();
        let dev = output
            .and_then(|n| {
                host.output_devices()
                    .ok()?
                    .find(|d| d.name().map(|x| x == n).unwrap_or(false))
            })
            .or_else(|| host.default_output_device())?;
        let cfg = dev.default_output_config().ok()?;
        let rate = cfg.sample_rate().0 as f64;
        let ch = (cfg.channels() as usize).max(1);
        let step = pcm.rate as f64 / rate;
        let mut t = 0f64;
        let n = pcm.samples.len();
        let stream = crate::media::output_stream(&dev, &cfg, move |len| {
            let mut out = vec![0f32; len];
            for f in 0..len / ch {
                let mut i = t as usize;
                if i + 1 >= n {
                    if !looped || n < 2 {
                        break;
                    }
                    t -= (n - 1) as f64;
                    i = t as usize;
                }
                let frac = (t - i as f64) as f32;
                let v = (pcm.samples[i] as f32 * (1.0 - frac) + pcm.samples[i + 1] as f32 * frac)
                    / 32768.0
                    * volume;
                for c in 0..ch {
                    out[f * ch + c] = v;
                }
                t += step;
            }
            out
        })
        .ok()?;
        stream.play().ok()?;
        Some(Player { _stream: stream })
    }

    /// The chosen ringtone / message tone / waiting tone. None for "silent" or without a sound device.
    pub fn tone(output: Option<&str>, kind: Kind, id: &str, looped: bool) -> Option<Player> {
        if let Some(f) = id.strip_prefix("file:") {
            if let Some(p) = imported(f) {
                return Self::start(output, p, looped, 0.9);
            }
            // the file is gone: fall back to the first built-in sound
            return Self::start(output, sound(file_for(kind, "builtin:0")?)?, looped, 0.9);
        }
        Self::start(output, sound(file_for(kind, id)?)?, looped, 0.9)
    }

    /// Dial key note: 0–9, `*` (10) and `#` (11), like Android's piano keys.
    pub fn key(output: Option<&str>, key: char) -> Option<Player> {
        let n = match key {
            '0'..='9' => key as usize - '0' as usize,
            '*' => 10,
            '#' => 11,
            _ => return None,
        };
        Self::start(output, sound(&format!("key_{n}"))?, false, 0.6)
    }

    /// The spoken prompt for a call that was not connected (`call::outcome`).
    pub fn say(output: Option<&str>, what: &str) -> Option<Player> {
        let name = match what {
            "busy" | "declined" | "noanswer" | "offline" | "invalid" | "denied" => {
                format!("say_{what}")
            }
            _ => "say_line".into(),
        };
        Self::start(output, sound(&name)?, false, 1.0)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_builtin_sound_opens() {
        for (name, bytes) in super::FILES {
            let p = super::decode(name, bytes).unwrap_or_else(|| panic!("{name}"));
            assert!(p.rate >= 8000 && p.samples.len() > 800, "{name}");
        }
        // a swapped file does not open under another name
        assert!(super::decode("ring_piano", super::FILES[1].1).is_none());
        assert_eq!(super::label(super::Kind::Ring, "builtin:12"), "八音盒");
        assert_eq!(super::label(super::Kind::Sms, "silent"), "无声");
    }
}

/// A recording being played with pause and seek (voicemail, call recordings). Dropping it stops.
pub struct Clip {
    _stream: cpal::Stream,
    pub pos: Arc<std::sync::atomic::AtomicUsize>,
    pub paused: Arc<std::sync::atomic::AtomicBool>,
    pub len: usize,
    pub rate: u32,
}

impl Clip {
    pub fn start(output: Option<&str>, pcm: Arc<Pcm>) -> Option<Clip> {
        use std::sync::atomic::Ordering;
        let host = cpal::default_host();
        let dev = output
            .and_then(|n| {
                host.output_devices()
                    .ok()?
                    .find(|d| d.name().map(|x| x == n).unwrap_or(false))
            })
            .or_else(|| host.default_output_device())?;
        let cfg = dev.default_output_config().ok()?;
        let rate = cfg.sample_rate().0 as f64;
        let ch = (cfg.channels() as usize).max(1);
        let step = pcm.rate as f64 / rate;
        let pos = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let paused = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (p2, z2, src) = (pos.clone(), paused.clone(), pcm.clone());
        let mut frac = 0f64;
        let stream = crate::media::output_stream(&dev, &cfg, move |len| {
            let mut out = vec![0f32; len];
            if z2.load(Ordering::Relaxed) {
                return out;
            }
            let mut i = p2.load(Ordering::Relaxed);
            for f in 0..len / ch {
                if i + 1 >= src.samples.len() {
                    break;
                }
                let v = src.samples[i] as f32 / 32768.0;
                for c in 0..ch {
                    out[f * ch + c] = v;
                }
                frac += step;
                while frac >= 1.0 {
                    frac -= 1.0;
                    i += 1;
                }
            }
            p2.store(i, Ordering::Relaxed);
            out
        })
        .ok()?;
        stream.play().ok()?;
        Some(Clip {
            _stream: stream,
            pos,
            paused,
            len: pcm.samples.len(),
            rate: pcm.rate.max(1),
        })
    }

    pub fn seconds(&self) -> (f32, f32) {
        let p = self.pos.load(std::sync::atomic::Ordering::Relaxed);
        (
            p as f32 / self.rate as f32,
            self.len as f32 / self.rate as f32,
        )
    }

    pub fn seek(&self, secs: f32) {
        let i = ((secs.max(0.0) * self.rate as f32) as usize).min(self.len.saturating_sub(1));
        self.pos.store(i, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn finished(&self) -> bool {
        self.pos.load(std::sync::atomic::Ordering::Relaxed) + 2 >= self.len
    }
}

/// 16-bit PCM WAV (mono, or the first channel of stereo) for [`Clip`].
pub fn wav(bytes: &[u8]) -> Option<Pcm> {
    if bytes.len() < 44 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return None;
    }
    let (mut pos, mut rate, mut ch, mut bits) = (12usize, 8000u32, 1usize, 16u16);
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().ok()?) as usize;
        let body = pos + 8;
        if id == b"fmt " && size >= 16 {
            ch = u16::from_le_bytes([bytes[body + 2], bytes[body + 3]]).max(1) as usize;
            rate = u32::from_le_bytes(bytes[body + 4..body + 8].try_into().ok()?);
            bits = u16::from_le_bytes([bytes[body + 14], bytes[body + 15]]);
        } else if id == b"data" {
            if bits != 16 {
                return None;
            }
            let end = (body + size).min(bytes.len());
            let samples = bytes[body..end]
                .chunks_exact(2 * ch)
                .map(|c| i16::from_le_bytes([c[0], c[1]]))
                .collect();
            return Some(Pcm { rate, samples });
        }
        pos = body + size + (size & 1);
    }
    None
}

/// Any audio file we may meet: WAV (ours), MP3 (recordings), M4A/AAC (phone voice and audio messages,
/// imported ringtones). Mixed down to mono 16-bit at the file's own rate.
pub fn decode_any(bytes: &[u8]) -> Option<Pcm> {
    if let Some(p) = wav(bytes) {
        return Some(p);
    }
    use symphonia::core::audio::SampleBuffer;
    use symphonia::core::codecs::DecoderOptions;
    use symphonia::core::formats::FormatOptions;
    use symphonia::core::io::MediaSourceStream;
    use symphonia::core::meta::MetadataOptions;
    use symphonia::core::probe::Hint;
    let cursor = std::io::Cursor::new(bytes.to_vec());
    let mss = MediaSourceStream::new(Box::new(cursor), Default::default());
    let probed = symphonia::default::get_probe()
        .format(
            &Hint::new(),
            mss,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .ok()?;
    let mut format = probed.format;
    // a video file has its picture track first: take the first track there is a decoder for
    let (track, mut dec) = format.tracks().iter().find_map(|t| {
        symphonia::default::get_codecs()
            .make(&t.codec_params, &DecoderOptions::default())
            .ok()
            .map(|d| (t.clone(), d))
    })?;
    let mut rate = track.codec_params.sample_rate.unwrap_or(8000);
    let mut out: Vec<i16> = Vec::new();
    while let Ok(packet) = format.next_packet() {
        if packet.track_id() != track.id {
            continue;
        }
        let Ok(decoded) = dec.decode(&packet) else {
            continue;
        };
        let spec = *decoded.spec();
        rate = spec.rate;
        let ch = spec.channels.count().max(1);
        let mut buf = SampleBuffer::<i16>::new(decoded.capacity() as u64, spec);
        buf.copy_interleaved_ref(decoded);
        for frame in buf.samples().chunks(ch) {
            let sum: i32 = frame.iter().map(|v| *v as i32).sum();
            out.push((sum / ch as i32) as i16);
        }
        if out.len() > rate as usize * 60 * 30 {
            break; // half an hour is enough for anything played here
        }
    }
    if out.is_empty() {
        None
    } else {
        Some(Pcm { rate, samples: out })
    }
}

// ---------------------------------------------------------------- imported sounds (this device only)

pub fn imported_dir() -> std::path::PathBuf {
    let d = crate::paths::data_dir().join("tones");
    let _ = std::fs::create_dir_all(&d);
    d
}

/// Sounds the user added from files, as (id, name). They stay on this device (like on the phone).
pub fn imported_list() -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = std::fs::read_dir(imported_dir())
        .map(|d| {
            d.flatten()
                .filter_map(|e| e.file_name().to_str().map(|s| s.to_string()))
                .map(|f| (format!("file:{f}"), imported_name(&f)))
                .collect()
        })
        .unwrap_or_default();
    v.sort_by(|a, b| a.1.cmp(&b.1));
    v
}

fn imported_name(file: &str) -> String {
    // "<8 hex>-<original name>"
    file.split_once('-')
        .map(|(_, n)| n)
        .unwrap_or(file)
        .to_string()
}

fn imported(file: &str) -> Option<Arc<Pcm>> {
    if file.contains(['/', '\\']) || file.starts_with('.') {
        return None;
    }
    let b = std::fs::read(imported_dir().join(file)).ok()?;
    decode_any(&b).map(Arc::new)
}

/// Copy an audio file into the imported sounds; returns its id, or None when it cannot be played.
pub fn import(path: &std::path::Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    decode_any(&bytes)?;
    let name: String = path
        .file_name()?
        .to_string_lossy()
        .chars()
        .filter(|c| !c.is_control() && !"/\\:*?\"<>|".contains(*c))
        .collect();
    let mut r = [0u8; 4];
    let _ = getrandom::getrandom(&mut r);
    let file = format!(
        "{}-{name}",
        r.iter().map(|x| format!("{x:02x}")).collect::<String>()
    );
    std::fs::write(imported_dir().join(&file), bytes).ok()?;
    Some(format!("file:{file}"))
}
