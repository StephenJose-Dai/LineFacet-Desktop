//! MP3 encoding with the bundled Shine encoder (native/shine, the same one the phone app uses), for call
//! recordings in MP3.

use std::os::raw::{c_int, c_uchar};

#[repr(C)]
struct Wave {
    channels: c_int,
    samplerate: c_int,
}

#[repr(C)]
struct Mpeg {
    mode: c_int,
    bitrate: c_int,
    emphasis: c_int,
    copyright: c_int,
    original: c_int,
    quality: c_int,
}

#[repr(C)]
struct Config {
    wave: Wave,
    mpeg: Mpeg,
}

#[repr(C)]
struct Shine {
    _private: [u8; 0],
}

extern "C" {
    fn shine_set_config_mpeg_defaults(mpeg: *mut Mpeg);
    fn shine_check_config(samplerate: c_int, bitrate: c_int) -> c_int;
    fn shine_initialise(config: *const Config) -> *mut Shine;
    fn shine_samples_per_pass(s: *mut Shine) -> c_int;
    fn shine_encode_buffer_interleaved(
        s: *mut Shine,
        data: *const i16,
        written: *mut c_int,
    ) -> *mut c_uchar;
    fn shine_flush(s: *mut Shine, written: *mut c_int) -> *mut c_uchar;
    fn shine_close(s: *mut Shine);
}

const MONO: c_int = 3;

/// Mono 16-bit samples at `rate` Hz to an MP3 file (`kbps`, e.g. 32 for speech). None when the encoder
/// refuses the rate or bitrate.
pub fn encode(samples: &[i16], rate: u32, kbps: u32) -> Option<Vec<u8>> {
    unsafe {
        if shine_check_config(rate as c_int, kbps as c_int) < 0 {
            return None;
        }
        let mut cfg = Config {
            wave: Wave {
                channels: 1,
                samplerate: rate as c_int,
            },
            mpeg: Mpeg {
                mode: MONO,
                bitrate: 0,
                emphasis: 0,
                copyright: 0,
                original: 0,
                quality: 0,
            },
        };
        shine_set_config_mpeg_defaults(&mut cfg.mpeg);
        cfg.mpeg.mode = MONO;
        cfg.mpeg.bitrate = kbps as c_int;
        let s = shine_initialise(&cfg);
        if s.is_null() {
            return None;
        }
        let n = shine_samples_per_pass(s).max(1) as usize;
        let mut out = Vec::new();
        let mut frame = vec![0i16; n];
        for chunk in samples.chunks(n) {
            frame[..chunk.len()].copy_from_slice(chunk);
            frame[chunk.len()..].fill(0);
            let mut w: c_int = 0;
            let p = shine_encode_buffer_interleaved(s, frame.as_ptr(), &mut w);
            if !p.is_null() && w > 0 {
                out.extend_from_slice(std::slice::from_raw_parts(p, w as usize));
            }
        }
        let mut w: c_int = 0;
        let p = shine_flush(s, &mut w);
        if !p.is_null() && w > 0 {
            out.extend_from_slice(std::slice::from_raw_parts(p, w as usize));
        }
        shine_close(s);
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn makes_frames() {
        let tone: Vec<i16> = (0..8000)
            .map(|i| ((i as f32 * 0.3).sin() * 8000.0) as i16)
            .collect();
        let mp3 = super::encode(&tone, 8000, 32).unwrap();
        assert!(mp3.len() > 1000);
        assert_eq!(mp3[0], 0xff, "MPEG frame sync");
        assert!(super::encode(&tone, 12345, 32).is_none());
    }
}
