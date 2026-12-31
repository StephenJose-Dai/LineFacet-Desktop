//! LineFacet desktop softphone engine.
//!
//! Pure-Rust, OS-free core shared by the desktop GUI. Mirrors the wire behaviour of the Android
//! client and the Linefacet server (V26.12.272900+): PCMA/PCMU audio and H.264 Constrained Baseline
//! video over RTP, SDES SRTP, RTCP PLI/FIR keyframes. Everything here uses bounded buffers and owns
//! no OS resources, so it cannot leak across a long-running call.
//!
//! Modules: `call` (SIP transactions, registration, calls, messages), `transport` (timers + driver),
//! `sdp`, `h264`, `rtp`, `srtp`, `g711`, `conference`, `messaging`, `block` (the user's blocking rules).

pub mod block;
pub mod call;
pub mod conference;
pub mod g711;
pub mod h264;
pub mod messaging;
pub mod rtp;
pub mod sdp;
pub mod sip;
pub mod srtp;
pub mod transport;
