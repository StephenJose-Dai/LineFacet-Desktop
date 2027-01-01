//! Audio media for a call: full-duplex cpal + G.711 over plain RTP (SRTP is added once secure accounts
//! are wired). Capture is resampled to 8 kHz mono, A-law/µ-law encoded and sent in 20 ms RTP packets;
//! received RTP goes through the engine's bounded jitter buffer, is decoded and resampled to the device
//! rate for playback. All buffers are bounded, so a long call stays flat in memory.
//!
//! Device audio cannot be exercised in CI; this is verified by compilation and on a real machine.

use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use linefacet_engine::g711;
use linefacet_engine::rtp::{JitterBuffer, RtpPacket};
use linefacet_engine::srtp::Srtp;

/// Optional SRTP keys for a stream: (our key, peer key). None = plain RTP.
pub type Keys = Option<([u8; 30], [u8; 30])>;

const RATE: u32 = 8000;
const FRAME: usize = 160; // 20 ms at 8 kHz

/// Names of the available microphones (for the device picker).
pub fn input_names() -> Vec<String> {
    cpal::default_host()
        .input_devices()
        .map(|it| it.filter_map(|d| d.name().ok()).collect())
        .unwrap_or_default()
}
/// Names of the available speakers/outputs (for the device picker).
pub fn output_names() -> Vec<String> {
    cpal::default_host()
        .output_devices()
        .map(|it| it.filter_map(|d| d.name().ok()).collect())
        .unwrap_or_default()
}

pub struct AudioCall {
    stop: Arc<AtomicBool>,
    muted: Arc<AtomicBool>, // send silence instead of the microphone (RTP keeps flowing for NAT)
    recording: Arc<AtomicBool>, // write both directions to record_dir (can start/stop mid-call)
    /// Loudness of our voice and of the other side (0–1000), for the voice bars while the call screen is
    /// folded away.
    pub level_in: Arc<std::sync::atomic::AtomicU32>,
    pub level_out: Arc<std::sync::atomic::AtomicU32>,
    // cpal streams are not Send on every platform, so they are owned here on the GUI thread and
    // dropped (which stops them) when the call ends.
    _streams: Vec<cpal::Stream>,
}

impl AudioCall {
    /// Start audio to `remote`, binding the local RTP port. `payload_type` 8 = A-law, 0 = µ-law.
    pub fn start(
        local_port: u16,
        remote: SocketAddr,
        payload_type: u8,
        keys: Keys,
        record_dir: Option<String>,
        input_name: Option<String>,
        output_name: Option<String>,
    ) -> std::io::Result<AudioCall> {
        if let Some(d) = &record_dir {
            let _ = std::fs::create_dir_all(d);
        }
        let wav_spec = hound::WavSpec {
            channels: 1,
            sample_rate: RATE,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let sock = UdpSocket::bind(format!("0.0.0.0:{local_port}"))
            .or_else(|_| UdpSocket::bind("0.0.0.0:0"))?;
        sock.connect(remote)?;
        sock.set_read_timeout(Some(Duration::from_millis(100)))?;
        let stop = Arc::new(AtomicBool::new(false));
        let muted = Arc::new(AtomicBool::new(false));
        let recording = Arc::new(AtomicBool::new(false));

        // Shared playback queue (8 kHz samples), fed by the receiver, drained by the output stream.
        let playback: Arc<Mutex<std::collections::VecDeque<i16>>> =
            Arc::new(Mutex::new(std::collections::VecDeque::new()));
        // Shared capture queue (8 kHz samples), fed by the input stream, drained by the sender pacer.
        let capture: Arc<Mutex<std::collections::VecDeque<i16>>> =
            Arc::new(Mutex::new(std::collections::VecDeque::new()));

        let host = cpal::default_host();
        // Use the chosen device by name when given, otherwise the system default.
        let input = match &input_name {
            Some(n) => host
                .input_devices()
                .ok()
                .and_then(|mut it| it.find(|d| d.name().map(|dn| &dn == n).unwrap_or(false)))
                .or_else(|| host.default_input_device()),
            None => host.default_input_device(),
        };
        let output = match &output_name {
            Some(n) => host
                .output_devices()
                .ok()
                .and_then(|mut it| it.find(|d| d.name().map(|dn| &dn == n).unwrap_or(false)))
                .or_else(|| host.default_output_device()),
            None => host.default_output_device(),
        };

        // Keep the streams alive for the call; stop() drops the AudioCall which drops them.
        let mut streams: Vec<cpal::Stream> = Vec::new();
        let level_in = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let level_out = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let peak =
            |v: &[i16]| v.iter().map(|x| x.unsigned_abs() as u32).max().unwrap_or(0) * 1000 / 32768;

        if let Some(dev) = output {
            if let Ok(cfg) = dev.default_output_config() {
                let dev_rate = cfg.sample_rate().0;
                let ch = cfg.channels() as usize;
                let pb = playback.clone();
                let lo = level_out.clone();
                let s = build_output(&dev, &cfg, move |out_len| {
                    let out = pull_playback(&pb, out_len, dev_rate, ch);
                    let p = out.iter().fold(0f32, |m, v| m.max(v.abs()));
                    lo.store((p * 1000.0) as u32, Ordering::Relaxed);
                    out
                });
                if let Ok(s) = s {
                    let _ = s.play();
                    streams.push(s);
                }
            }
        }
        if let Some(dev) = input {
            if let Ok(cfg) = dev.default_input_config() {
                let cap = capture.clone();
                let li = level_in.clone();
                let s = build_input(&dev, &cfg, move |mono8k| {
                    li.store(peak(&mono8k), Ordering::Relaxed);
                    let mut q = cap.lock().unwrap();
                    for s in mono8k {
                        q.push_back(s);
                    }
                    while q.len() > RATE as usize {
                        q.pop_front();
                    } // cap ~1s
                });
                if let Ok(s) = s {
                    let _ = s.play();
                    streams.push(s);
                }
            }
        }

        // Sender pacer: every 20 ms take 160 samples, encode, send one RTP packet.
        {
            let sock = sock.try_clone()?;
            let stop = stop.clone();
            let capture = capture.clone();
            let seq = Arc::new(AtomicU32::new(0));
            let ts = Arc::new(AtomicU32::new(0));
            let ssrc = 0x4C46_0001;
            let mut tx = keys.map(|(local, _)| Srtp::new(&local).unwrap());
            let mut rec: Option<hound::WavWriter<std::io::BufWriter<std::fs::File>>> = None;
            let rec_path = record_dir.as_ref().map(|d| format!("{d}/send.wav"));
            let recording = recording.clone();
            let muted = muted.clone();
            thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let frame: Vec<i16> = {
                        let mut q = capture.lock().unwrap();
                        if muted.load(Ordering::Relaxed) {
                            q.clear(); // drop what the mic captured meanwhile
                            vec![0i16; FRAME]
                        } else if q.len() >= FRAME {
                            (0..FRAME).map(|_| q.pop_front().unwrap()).collect()
                        } else {
                            vec![0i16; FRAME] // comfort silence keeps RTP/NAT alive
                        }
                    };
                    if recording.load(Ordering::Relaxed) {
                        if rec.is_none() {
                            rec = rec_path
                                .as_ref()
                                .and_then(|p| hound::WavWriter::create(p, wav_spec).ok());
                        }
                        if let Some(w) = rec.as_mut() {
                            for &sample in &frame {
                                let _ = w.write_sample(sample);
                            }
                        }
                    }
                    let payload = g711::encode(&frame, payload_type);
                    let s = seq.fetch_add(1, Ordering::Relaxed) as u16;
                    let t = ts.fetch_add(FRAME as u32, Ordering::Relaxed);
                    let pkt = RtpPacket::new(payload_type, s, t, ssrc, payload).encode();
                    let wire = match tx.as_mut() {
                        Some(ctx) => ctx.protect(&pkt),
                        None => pkt,
                    };
                    let _ = sock.send(&wire);
                    thread::sleep(Duration::from_millis(20));
                }
                if let Some(w) = rec.take() {
                    let _ = w.finalize();
                }
            });
        }

        // Receiver: RTP -> jitter buffer -> decode -> playback queue.
        {
            let stop = stop.clone();
            let playback = playback.clone();
            let mut rx = keys.map(|(_, remote)| Srtp::new(&remote).unwrap());
            let mut rec: Option<hound::WavWriter<std::io::BufWriter<std::fs::File>>> = None;
            let rec_path = record_dir.as_ref().map(|d| format!("{d}/recv.wav"));
            let recording = recording.clone();
            thread::spawn(move || {
                let mut jitter = JitterBuffer::new(50); // bounded ~1s
                let mut buf = [0u8; 2048];
                while !stop.load(Ordering::Relaxed) {
                    if let Ok(n) = sock.recv(&mut buf) {
                        let plain = match rx.as_mut() {
                            Some(ctx) => match ctx.unprotect(&buf[..n]) {
                                Some(p) => p,
                                None => continue,
                            },
                            None => buf[..n].to_vec(),
                        };
                        if let Some(p) = RtpPacket::parse(&plain) {
                            jitter.push(p.seq, p.payload);
                            while let Some(pl) = jitter.pop() {
                                let pcm = g711::decode(&pl, payload_type);
                                if recording.load(Ordering::Relaxed) {
                                    if rec.is_none() {
                                        rec = rec_path.as_ref().and_then(|p| {
                                            hound::WavWriter::create(p, wav_spec).ok()
                                        });
                                    }
                                    if let Some(w) = rec.as_mut() {
                                        for &s in &pcm {
                                            let _ = w.write_sample(s);
                                        }
                                    }
                                }
                                let mut q = playback.lock().unwrap();
                                for s in pcm {
                                    q.push_back(s);
                                }
                                while q.len() > RATE as usize {
                                    q.pop_front();
                                }
                            }
                        }
                    }
                }
                if let Some(w) = rec.take() {
                    let _ = w.finalize();
                }
            });
        }

        Ok(AudioCall {
            stop,
            muted,
            recording,
            level_in,
            level_out,
            _streams: streams,
        })
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    /// Start / stop writing the call to its recording folder (both directions).
    pub fn set_recording(&self, on: bool) {
        self.recording.store(on, Ordering::Relaxed);
    }

    /// Microphone off/on for this call; the peer hears silence while muted.
    pub fn set_muted(&self, on: bool) {
        self.muted.store(on, Ordering::Relaxed);
    }
}

impl Drop for AudioCall {
    fn drop(&mut self) {
        self.stop();
    }
}

/// After the call: mix `send.wav` and `recv.wav` of `dir` into one file `out` (both sides, like the
/// phone's recordings) and remove the parts. Runs on a worker thread; waits for the writers to close.
/// Both directions mixed into one file, plus each side on its own (“-我方”, “-对方”), like the phone:
/// `base` is the path without extension; `format` is wav or mp3 (MP3 falls back to WAV if encoding fails).
pub fn finish_recording(dir: std::path::PathBuf, base: std::path::PathBuf, format: String) {
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(400));
        let read = |name: &str| -> Vec<i16> {
            hound::WavReader::open(dir.join(name))
                .map(|r| r.into_samples::<i16>().filter_map(Result::ok).collect())
                .unwrap_or_default()
        };
        let (a, b) = (read("send.wav"), read("recv.wav"));
        if a.is_empty() && b.is_empty() {
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        let mixed: Vec<i16> = (0..a.len().max(b.len()))
            .map(|i| {
                let v =
                    a.get(i).copied().unwrap_or(0) as i32 + b.get(i).copied().unwrap_or(0) as i32;
                v.clamp(i16::MIN as i32, i16::MAX as i32) as i16
            })
            .collect();
        let write = |suffix: &str, s: &[i16]| -> bool {
            let name = base
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            let stem = base.with_file_name(format!("{name}{suffix}"));
            if format == "mp3" {
                if let Some(m) = crate::mp3::encode(s, RATE, 32) {
                    return std::fs::write(stem.with_extension("mp3"), m).is_ok();
                }
            }
            write_wav(&stem.with_extension("wav"), s)
        };
        let ok = write("", &mixed) & write("-我方", &a) & write("-对方", &b);
        if ok {
            let _ = std::fs::remove_dir_all(&dir);
        }
    });
}

pub fn write_wav(path: &std::path::Path, s: &[i16]) -> bool {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: RATE,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    match hound::WavWriter::create(path, spec) {
        Ok(mut w) => {
            for v in s {
                let _ = w.write_sample(*v);
            }
            w.finalize().is_ok()
        }
        Err(_) => false,
    }
}

/// Linear resample a mono signal from `from` Hz to `to` Hz.
fn resample(input: &[i16], from: u32, to: u32) -> Vec<i16> {
    if from == to || input.is_empty() {
        return input.to_vec();
    }
    let out_len = (input.len() as u64 * to as u64 / from as u64) as usize;
    let mut out = Vec::with_capacity(out_len);
    for i in 0..out_len {
        let src = i as f64 * from as f64 / to as f64;
        let j = src as usize;
        let frac = src - j as f64;
        let a = input[j.min(input.len() - 1)] as f64;
        let b = input[(j + 1).min(input.len() - 1)] as f64;
        out.push((a + (b - a) * frac) as i16);
    }
    out
}

/// Pull `out_len` interleaved device samples (f32) from the 8 kHz playback queue.
fn pull_playback(
    pb: &Arc<Mutex<std::collections::VecDeque<i16>>>,
    out_len: usize,
    dev_rate: u32,
    ch: usize,
) -> Vec<f32> {
    let frames = out_len / ch.max(1);
    let need8k = (frames as u64 * RATE as u64 / dev_rate as u64) as usize + 1;
    let src: Vec<i16> = {
        let mut q = pb.lock().unwrap();
        (0..need8k.min(q.len()))
            .map(|_| q.pop_front().unwrap())
            .collect()
    };
    let up = resample(&src, RATE, dev_rate);
    let mut out = vec![0f32; out_len];
    for f in 0..frames {
        let v = up.get(f).copied().unwrap_or(0) as f32 / 32768.0;
        for c in 0..ch {
            out[f * ch + c] = v;
        }
    }
    out
}

/// Microphone capture as 8 kHz mono samples (voice messages). None when there is no usable microphone.
pub fn capture<F>(input: Option<&str>, sink: F) -> Option<cpal::Stream>
where
    F: FnMut(Vec<i16>) + Send + 'static,
{
    let host = cpal::default_host();
    let dev = input
        .and_then(|n| {
            host.input_devices()
                .ok()?
                .find(|d| d.name().map(|x| x == n).unwrap_or(false))
        })
        .or_else(|| host.default_input_device())?;
    let cfg = dev.default_input_config().ok()?;
    let s = build_input(&dev, &cfg, sink).ok()?;
    s.play().ok()?;
    Some(s)
}

pub const VOICE_RATE: u32 = RATE;

/// An output stream fed by `fill(len) -> samples` (interleaved f32), for tones.rs.
pub fn output_stream<F>(
    dev: &cpal::Device,
    cfg: &cpal::SupportedStreamConfig,
    fill: F,
) -> Result<cpal::Stream, cpal::BuildStreamError>
where
    F: FnMut(usize) -> Vec<f32> + Send + 'static,
{
    build_output(dev, cfg, fill)
}

fn build_output<F>(
    dev: &cpal::Device,
    cfg: &cpal::SupportedStreamConfig,
    mut fill: F,
) -> Result<cpal::Stream, cpal::BuildStreamError>
where
    F: FnMut(usize) -> Vec<f32> + Send + 'static,
{
    let err = |e| eprintln!("{}{e}", crate::i18n::tr("输出音频错误："));
    let conf: cpal::StreamConfig = cfg.config();
    match cfg.sample_format() {
        cpal::SampleFormat::F32 => dev.build_output_stream(
            &conf,
            move |data: &mut [f32], _| {
                let s = fill(data.len());
                data.copy_from_slice(&s[..data.len().min(s.len())]);
            },
            err,
            None,
        ),
        cpal::SampleFormat::I16 => dev.build_output_stream(
            &conf,
            move |data: &mut [i16], _| {
                let s = fill(data.len());
                for (d, v) in data.iter_mut().zip(s) {
                    *d = (v * 32767.0) as i16;
                }
            },
            err,
            None,
        ),
        _ => Err(cpal::BuildStreamError::StreamConfigNotSupported),
    }
}

fn build_input<F>(
    dev: &cpal::Device,
    cfg: &cpal::SupportedStreamConfig,
    mut sink: F,
) -> Result<cpal::Stream, cpal::BuildStreamError>
where
    F: FnMut(Vec<i16>) + Send + 'static,
{
    let err = |e| eprintln!("{}{e}", crate::i18n::tr("输入音频错误："));
    let dev_rate = cfg.sample_rate().0;
    let ch = cfg.channels() as usize;
    let conf: cpal::StreamConfig = cfg.config();
    let to8k = move |mono: Vec<i16>| resample(&mono, dev_rate, RATE);
    match cfg.sample_format() {
        cpal::SampleFormat::F32 => dev.build_input_stream(
            &conf,
            move |data: &[f32], _| {
                let mono: Vec<i16> = data.chunks(ch).map(|f| (f[0] * 32767.0) as i16).collect();
                sink(to8k(mono));
            },
            err,
            None,
        ),
        cpal::SampleFormat::I16 => dev.build_input_stream(
            &conf,
            move |data: &[i16], _| {
                let mono: Vec<i16> = data.chunks(ch).map(|f| f[0]).collect();
                sink(to8k(mono));
            },
            err,
            None,
        ),
        _ => Err(cpal::BuildStreamError::StreamConfigNotSupported),
    }
}
