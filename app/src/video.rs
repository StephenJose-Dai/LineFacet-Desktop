//! Video media for a call: nokhwa camera capture -> openh264 Constrained Baseline encode -> H.264 RTP
//! (engine::h264) to the peer, and inbound H.264 RTP -> decode -> RGB into a shared slot the GUI draws.
//! A local-preview slot mirrors the camera. Plain RTP for now (SRTP matches the audio path when wired).
//! Buffers are single-frame slots, so memory stays flat. Verified by compilation; camera/codec need a
//! real machine.

use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use linefacet_engine::h264::{self, Depacketizer};
use linefacet_engine::srtp::Srtp;

use crate::media::Keys;

/// A decoded RGB frame slot shared with the GUI: (width, height, rgb8 bytes).
pub type FrameSlot = Arc<Mutex<Option<(usize, usize, Vec<u8>)>>>;

pub struct VideoCall {
    stop: Arc<AtomicBool>,
    camera_off: Arc<AtomicBool>,
    force_key: Arc<AtomicBool>,
}

impl VideoCall {
    pub fn start(
        local_port: u16,
        remote: SocketAddr,
        remote_frame: FrameSlot,
        local_frame: FrameSlot,
        keys: Keys,
        camera_on: bool,
    ) -> std::io::Result<VideoCall> {
        let sock = UdpSocket::bind(format!("0.0.0.0:{local_port}"))
            .or_else(|_| UdpSocket::bind("0.0.0.0:0"))?;
        sock.connect(remote)?;
        sock.set_read_timeout(Some(Duration::from_millis(100)))?;
        let stop = Arc::new(AtomicBool::new(false));
        // the camera opens only while we send our picture (we may only receive the other side's)
        let camera_off = Arc::new(AtomicBool::new(!camera_on));
        let tx = keys.map(|(local, _)| Srtp::new(&local).unwrap());
        let rx = keys.map(|(_, remote)| Srtp::new(&remote).unwrap());
        // Keyframe request from the peer (RTCP PLI/FIR) -> force an IDR before the next encode.
        let force_key = Arc::new(AtomicBool::new(true)); // send a keyframe right at the start

        // RTCP: own port (RTP port + 1), pointing at the peer's RTP port + 1.
        let rtcp = UdpSocket::bind(format!("0.0.0.0:{}", local_port + 1))
            .or_else(|_| UdpSocket::bind("0.0.0.0:0"))?;
        let rtcp_remote = SocketAddr::new(remote.ip(), remote.port() + 1);
        rtcp.connect(rtcp_remote).ok();
        rtcp.set_read_timeout(Some(Duration::from_millis(200))).ok();

        // Encoder + camera thread.
        {
            let sock = sock.try_clone()?;
            let stop = stop.clone();
            let fk = force_key.clone();
            let coff = camera_off.clone();
            thread::spawn(move || {
                if let Err(e) = capture_encode_loop(sock, &stop, local_frame, tx, fk, coff) {
                    eprintln!("{}{e}", crate::i18n::tr("视频采集/编码停止："));
                }
            });
        }
        // Decoder thread (asks the peer for a keyframe via RTCP PLI on loss).
        {
            let stop = stop.clone();
            let rtcp = rtcp.try_clone()?;
            let pli_tx = keys.map(|(local, _)| Srtp::new(&local).unwrap());
            thread::spawn(move || {
                if let Err(e) = recv_decode_loop(sock, &stop, remote_frame, rx, rtcp, pli_tx) {
                    eprintln!("{}{e}", crate::i18n::tr("视频解码停止："));
                }
            });
        }
        // RTCP receive thread: a PLI/FIR from the peer forces our encoder to send a keyframe.
        {
            let stop = stop.clone();
            let fk = force_key.clone();
            let mut rtcp_rx = keys.map(|(_, remote)| Srtp::new(&remote).unwrap());
            thread::spawn(move || {
                let mut buf = [0u8; 1500];
                while !stop.load(Ordering::Relaxed) {
                    if let Ok(n) = rtcp.recv(&mut buf) {
                        let pkt = match rtcp_rx.as_mut() {
                            Some(c) => match c.unprotect_rtcp(&buf[..n]) {
                                Some(p) => p,
                                None => continue,
                            },
                            None => buf[..n].to_vec(),
                        };
                        if is_keyframe_request(&pkt) {
                            fk.store(true, Ordering::Relaxed);
                        }
                    }
                }
            });
        }
        Ok(VideoCall {
            stop,
            camera_off,
            force_key,
        })
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    /// Send a keyframe next (the server or peer asked with SIP INFO picture_fast_update).
    pub fn request_keyframe(&self) {
        self.force_key.store(true, Ordering::Relaxed);
    }

    /// Turn the local camera off (stop capturing/sending; still receive the peer) or back on.
    pub fn set_camera_off(&self, off: bool) {
        self.camera_off.store(off, Ordering::Relaxed);
    }
}

impl Drop for VideoCall {
    fn drop(&mut self) {
        self.stop();
    }
}

fn capture_encode_loop(
    sock: UdpSocket,
    stop: &AtomicBool,
    local: FrameSlot,
    mut tx: Option<Srtp>,
    force_key: Arc<AtomicBool>,
    camera_off: Arc<AtomicBool>,
) -> Result<(), String> {
    use nokhwa::pixel_format::RgbFormat;
    use nokhwa::utils::{CameraIndex, RequestedFormat, RequestedFormatType};
    use nokhwa::Camera;
    use openh264::encoder::Encoder;
    use openh264::formats::{RgbSliceU8, YUVBuffer};

    let format = RequestedFormat::new::<RgbFormat>(RequestedFormatType::AbsoluteHighestFrameRate);
    let mut cam = Camera::new(CameraIndex::Index(0), format).map_err(|e| e.to_string())?;
    let mut enc = Encoder::new().map_err(|e| e.to_string())?;

    let mut seq: u16 = 0;
    let mut ts: u32 = 0;
    let ssrc = 0x4C46_0002;
    let mut streaming = false; // opened below only while the camera is on
    while !stop.load(Ordering::Relaxed) {
        // Camera off: stop the camera stream (so its light goes off) and send nothing; the peer still reaches us.
        if camera_off.load(Ordering::Relaxed) {
            if streaming {
                let _ = cam.stop_stream();
                streaming = false;
                if let Ok(mut slot) = local.lock() {
                    *slot = None;
                }
            }
            thread::sleep(Duration::from_millis(100));
            continue;
        } else if !streaming {
            cam.open_stream().map_err(|e| e.to_string())?;
            streaming = true;
            force_key.store(true, Ordering::Relaxed); // fresh keyframe so the peer recovers
        }
        let frame = match cam.frame() {
            Ok(f) => f,
            Err(_) => continue,
        };
        let img = match frame.decode_image::<RgbFormat>() {
            Ok(i) => i,
            Err(_) => continue,
        };
        let (w, h) = (img.width() as usize, img.height() as usize);
        let rgb = img.into_raw();
        // local self-preview
        if let Ok(mut slot) = local.lock() {
            *slot = Some((w, h, rgb.clone()));
        }
        // encode to H.264
        if force_key.swap(false, Ordering::Relaxed) {
            enc.force_intra_frame(); // peer asked (PLI/FIR) or first frame -> send SPS+PPS+IDR
        }
        let yuv = YUVBuffer::from_rgb_source(RgbSliceU8::new(&rgb, (w, h)));
        let bitstream = match enc.encode(&yuv) {
            Ok(b) => b,
            Err(_) => continue,
        };
        let au = bitstream.to_vec();
        let nals = h264::iter_nals(&au);
        if nals.is_empty() {
            continue;
        }
        let (pkts, next) = h264::packetize(&nals, seq, ts, ssrc, 96, 1200, true);
        seq = next;
        ts = ts.wrapping_add(3000); // ~30 fps at 90 kHz
        for p in pkts {
            let wire = match tx.as_mut() {
                Some(ctx) => ctx.protect(&p),
                None => p,
            };
            let _ = sock.send(&wire);
        }
    }
    Ok(())
}

/// RTCP PLI (RFC 4585 PSFB, FMT=1): ask the peer for a keyframe.
fn rtcp_pli(sender_ssrc: u32, media_ssrc: u32) -> Vec<u8> {
    let mut v = vec![0x81u8, 206, 0, 2];
    v.extend_from_slice(&sender_ssrc.to_be_bytes());
    v.extend_from_slice(&media_ssrc.to_be_bytes());
    v
}

/// True if a (possibly compound) RTCP packet contains a PLI or FIR payload-specific feedback message.
fn is_keyframe_request(data: &[u8]) -> bool {
    let mut i = 0;
    while i + 4 <= data.len() {
        let pt = data[i + 1];
        let fmt = data[i] & 0x1F;
        if pt == 206 && (fmt == 1 || fmt == 4) {
            return true;
        }
        let size = (((data[i + 2] as usize) << 8 | data[i + 3] as usize) + 1) * 4;
        if size == 0 {
            break;
        }
        i += size;
    }
    false
}

fn recv_decode_loop(
    sock: UdpSocket,
    stop: &AtomicBool,
    remote: FrameSlot,
    mut rx: Option<Srtp>,
    rtcp: UdpSocket,
    mut pli_tx: Option<Srtp>,
) -> Result<(), String> {
    use openh264::decoder::Decoder;
    use openh264::formats::YUVSource;
    let mut dec = Decoder::new().map_err(|e| e.to_string())?;
    let mut dep = Depacketizer::new();
    let mut expect: Option<u16> = None;
    let mut last_pli = std::time::Instant::now() - Duration::from_secs(2);
    let mut buf = [0u8; 2048];
    while !stop.load(Ordering::Relaxed) {
        let n = match sock.recv(&mut buf) {
            Ok(n) => n,
            Err(_) => continue,
        };
        let pkt = match rx.as_mut() {
            Some(ctx) => match ctx.unprotect(&buf[..n]) {
                Some(p) => p,
                None => continue,
            },
            None => buf[..n].to_vec(),
        };
        if pkt.len() < 12 || (pkt[0] >> 6) != 2 {
            continue;
        }
        let seq = u16::from_be_bytes([pkt[2], pkt[3]]);
        let marker = pkt[1] & 0x80 != 0;
        let ssrc = u32::from_be_bytes([pkt[8], pkt[9], pkt[10], pkt[11]]);
        let payload = &pkt[12..];
        if let Some(e) = expect {
            if seq != e {
                dep.reset();
                // loss: ask the peer for a fresh keyframe (rate-limited to once a second)
                if last_pli.elapsed() >= Duration::from_secs(1) {
                    last_pli = std::time::Instant::now();
                    let pli = rtcp_pli(0x4C46_0002, ssrc);
                    let wire = match pli_tx.as_mut() {
                        Some(c) => c.protect_rtcp(&pli),
                        None => pli,
                    };
                    let _ = rtcp.send(&wire);
                }
            }
        }
        expect = Some(seq.wrapping_add(1));
        if let Some(au) = dep.push(payload, marker) {
            if let Ok(Some(yuv)) = dec.decode(&au) {
                let (w, h) = yuv.dimensions();
                let mut rgb = vec![0u8; w * h * 3];
                yuv.write_rgb8(&mut rgb);
                if let Ok(mut slot) = remote.lock() {
                    *slot = Some((w, h, rgb));
                }
            }
        }
    }
    Ok(())
}
