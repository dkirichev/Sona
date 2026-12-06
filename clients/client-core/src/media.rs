//! Media v2: camera video, screen sharing, and screen audio on top of the voice-call
//! engine — same blind relay room, same E2E posture, extra tracks.
//!
//! Design (what changed vs. [`crate::call`] and why):
//!
//! * **One room, multiplexed tracks.** Video does not get its own relay room (a second
//!   room would give the relay a linkable "this call has video" record and a second
//!   join event to correlate). Instead every wire frame carries a track id; voice keeps
//!   the exact v1 format so a v2 client interoperates with a v1 peer bit-for-bit.
//! * **Wire compatibility by construction.** A v1 voice frame is `seq(8) || ct` and its
//!   first byte is the high byte of a u64 sequence counter — zero for the next ~45
//!   million years of 20 ms frames. v2 cells start with a nonzero track byte
//!   (1/2/3/15), so the two framings cannot collide and no version handshake is needed
//!   on the media socket itself. A v1 peer that somehow receives a v2 cell drops it as
//!   an unauthenticated frame; nothing breaks.
//! * **Per-track, per-direction keys.** Each track direction gets its own AEAD key from
//!   HKDF over the same per-call root key (`sona-call-v2 <dir> track <id>`), so nonces
//!   are counters with no cross-track collision surface, and each track's sequence is
//!   independently replay-checked. Voice stays under the v1 labels — untouched.
//! * **Padded cells, honest threat model.** Video is bursty by nature (keyframes).
//!   Every cell's plaintext is padded to a 1 KiB multiple (max 16 KiB; larger encoded
//!   frames fragment), the encoder runs CBR-ish with periodic-IDR only, and screen
//!   audio/control ride constant-size cells — but unlike voice, video's *rate* still
//!   varies with motion, and track on/off is visible to the relay as a bandwidth
//!   change. We do not pretend otherwise: the relay learns "call with video-ish
//!   bandwidth", never content. Voice retains its perfectly constant cadence.
//! * **Negotiated, three ways.** Video tracks are enabled only when (a) the peer
//!   advertised the `media2` capability inside the ratchet-encrypted offer/answer,
//!   and (b) the relay's `joined` message reports `media >= 2` (an old relay closes
//!   connections on video-sized frames — better to degrade to voice than drop calls).
//! * **Latency discipline.** Encoding is skipped — never queued — when the socket is
//!   backlogged (drop-before-encode keeps the H.264 reference chain intact), capture
//!   sources hand over only their freshest frame, and decode runs off the socket task
//!   so a slow decode can't stall voice.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;

use chacha20poly1305::{
    aead::{Aead, KeyInit},
    XChaCha20Poly1305, XNonce,
};
use hkdf::Hkdf;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use zeroize::{Zeroize, Zeroizing};

use crate::call::{
    codec, AudioIo, CallKeys, CallMedia, CallWireEvent, SAMPLES_PER_FRAME, SAMPLE_RATE, WIRE_FRAME,
};
use crate::{ClientError, Result};

mod offload;
pub(crate) mod pad;
pub(crate) mod playout;
pub mod qp;
pub mod sharerx;
pub(crate) mod stamp;
pub mod uplink;

/// Capability string advertised in v2 call offers/answer claims by clients that can
/// run this module. Absent (old client) ⇒ the call runs voice-only, v1 wire format.
pub const MEDIA2_CAP: &str = "media2";

/// Capability string advertised by clients that hold a dropped call for the long resume
/// window and re-dial through it (re-offering until the window closes, rather than once).
/// A peer without it gives up on a resume after about fifteen seconds of its own, so the
/// shell waits for it only as long as that can still come to anything.
pub const RESUME2_CAP: &str = "resume2";

/// The caps this client advertises when offering/answering a call.
pub fn local_caps() -> Vec<String> {
    vec![MEDIA2_CAP.to_string(), RESUME2_CAP.to_string()]
}

/// Did the peer advertise [`RESUME2_CAP`]?
pub fn peer_holds_resumes(caps: &[String]) -> bool {
    caps.iter().any(|c| c == RESUME2_CAP)
}

/// Did the peer advertise media v2?
pub fn peer_supports_media2(caps: &[String]) -> bool {
    caps.iter().any(|c| c == MEDIA2_CAP)
}

// ── Tracks ──────────────────────────────────────────────────────────────────────────

/// Media tracks multiplexed over one call room. Voice is implicit track 0 (v1 wire
/// format, no track byte). Byte values are on the wire — never renumber.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Track {
    /// Camera video (H.264, camera-tuned realtime encoder).
    Camera = 1,
    /// Screen-share video (H.264, screen-content realtime encoder).
    Screen = 2,
    /// Screen-share audio (Opus stereo, CBR — system sound, not the mic).
    ScreenAudio = 3,
    /// In-band control: track on/off, keyframe requests. Sealed like everything else.
    Control = 15,
}

impl Track {
    pub fn from_byte(b: u8) -> Option<Track> {
        match b {
            1 => Some(Track::Camera),
            2 => Some(Track::Screen),
            3 => Some(Track::ScreenAudio),
            15 => Some(Track::Control),
            _ => None,
        }
    }
}

/// What kind of frame arrived on the call socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireClass {
    /// A v1 voice frame (open with [`CallKeys`]).
    VoiceV1,
    /// A v2 media cell for this track (open with [`TrackOpen`]).
    Cell(Track),
}

/// Classify a raw relay frame. `None` = not ours (drop it; the relay is untrusted).
pub fn classify(frame: &[u8]) -> Option<WireClass> {
    let first = *frame.first()?;
    if frame.len() == WIRE_FRAME && first == 0 {
        return Some(WireClass::VoiceV1);
    }
    Track::from_byte(first).map(WireClass::Cell)
}

// ── Cells: sealed, padded, fragmenting wire units ──────────────────────────────────

/// How long a call may have both parties in the room and still no voice frame that opens
/// before it is given up on (E-7).
///
/// Generous by an order of magnitude: with the room up and the keys agreeing, the first
/// frame opens within a frame interval. This is not a "poor network" threshold — a lossy
/// link still lands frames, and the ones that arrive still open — it is the threshold for
/// "these two endpoints cannot talk to each other at all", which is what a `caller`-flag
/// disagreement produces, in both directions, permanently.
pub const VOICE_SILENCE_GIVEUP: std::time::Duration = std::time::Duration::from_secs(10);

/// How long a session waits for the **peer to join the room at all** before giving up.
///
/// [`VOICE_SILENCE_GIVEUP`] only starts counting once the peer has joined, so it says nothing
/// about a peer that never arrives — and nothing else bounded that wait. A call whose room
/// never assembles therefore hung indefinitely: both ends held a live call, the callee sat on
/// "establishing secure connection…" with no timeout at all, and the only thing that ever
/// ended it was the signal TTL minutes later. Measured 2026-08-01, on the fifth call of a run
/// with a minute between each, so not a teardown race.
///
/// Bounded well inside the ring timeout, because by the time this expires the answer has
/// already happened and the user is looking at a call that is going nowhere.
pub const PEER_JOIN_GIVEUP: std::time::Duration = std::time::Duration::from_secs(20);

/// How long a call that has been heard may then hear **nothing at all** from the peer
/// before its path is taken for dead and the session ends (the shell then resumes the
/// call). See [`crate::callmedia`]'s module docs, "Liveness".
///
/// A healthy call never goes this quiet: voice goes out every 20 ms whether the peer is
/// talking, silent or muted (encoded silence, CBR — never nothing), so this is not a quiet
/// call. Before it, a path that died silently was noticed only by quinn's 30 s idle timeout
/// on QUIC and never on WebSocket, with the peer's last frame on screen all the while.
/// Measured against links with 10 % datagram loss and 300 ms stalls every two seconds, the
/// longest wait between two voice frames stays far below this (`tests/call_liveness_lossy`).
pub const PEER_SILENCE_DROP: std::time::Duration = std::time::Duration::from_secs(8);

/// Cell plaintexts are padded to a multiple of this (coarse size hiding).
pub const CELL_QUANTUM: usize = 1024;
/// Largest single cell plaintext; bigger messages fragment across cells.
pub const MAX_CELL_PLAINTEXT: usize = 16 * 1024;
/// Cell plaintext header: `more(1) || chunk_len(4, BE)`.
const CELL_HEADER: usize = 5;
/// Largest wire cell: `track(1) || seq(8) || ct(plaintext + 16 tag)`. The relay's
/// per-frame cap must admit this.
pub const MAX_WIRE_CELL: usize = 1 + 8 + MAX_CELL_PLAINTEXT + 16;
/// Reassembly bound: no encoded media message may exceed this (a hostile relay must
/// not be able to balloon our memory by never sending a final fragment).
pub const MAX_MEDIA_MESSAGE: usize = 256 * 1024;
/// Fixed plaintext size for control cells (tiny JSON, constant on the wire).
pub const CONTROL_PLAINTEXT: usize = 128;
/// Fixed plaintext size for screen-audio cells (Opus stereo CBR fits with headroom).
pub const SCREEN_AUDIO_PLAINTEXT: usize = 256;

/// Round a plaintext length up to the cell padding grid.
fn bucket(n: usize) -> usize {
    n.div_ceil(CELL_QUANTUM) * CELL_QUANTUM
}

fn derive_track_key(key_b64: &str, caller_to_callee: bool, track: Track) -> Result<[u8; 32]> {
    use base64::{engine::general_purpose::STANDARD_NO_PAD, Engine as _};
    let raw = Zeroizing::new(
        STANDARD_NO_PAD
            .decode(key_b64)
            .map_err(|_| ClientError::Crypto("bad call key".into()))?,
    );
    if raw.len() != 32 {
        return Err(ClientError::Crypto("bad call key length".into()));
    }
    let hk = Hkdf::<Sha256>::new(None, &raw);
    let mut info = Vec::with_capacity(48);
    info.extend_from_slice(b"sona-call-v2 ");
    info.extend_from_slice(if caller_to_callee {
        b"caller->callee"
    } else {
        b"callee->caller"
    });
    info.extend_from_slice(b" track ");
    info.push(track as u8);
    let mut key = [0u8; 32];
    hk.expand(&info, &mut key)
        .map_err(|e| ClientError::Crypto(e.to_string()))?;
    Ok(key)
}

/// XChaCha20 nonce for a cell: track byte, zeros, then the counter (big-endian). Keys
/// are per track+direction, so counters can never collide across tracks anyway; the
/// track byte in the nonce (and AAD) is belt-and-suspenders.
fn cell_nonce(track: Track, seq: u64) -> [u8; 24] {
    let mut n = [0u8; 24];
    n[0] = track as u8;
    n[16..].copy_from_slice(&seq.to_be_bytes());
    n
}

/// Sealing half of one track direction. Zeroized on drop.
pub struct TrackSeal {
    key: [u8; 32],
    track: Track,
    next_seq: u64,
}

impl Drop for TrackSeal {
    fn drop(&mut self) {
        self.key.zeroize();
    }
}

impl TrackSeal {
    /// `caller: true` on the side that minted the offer (we seal caller→callee).
    pub fn derive(key_b64: &str, caller: bool, track: Track) -> Result<TrackSeal> {
        Ok(TrackSeal {
            key: derive_track_key(key_b64, caller, track)?,
            track,
            next_seq: 0,
        })
    }

    fn seal_one(&mut self, more: bool, chunk: &[u8], padded_plaintext: usize) -> Result<Vec<u8>> {
        debug_assert!(CELL_HEADER + chunk.len() <= padded_plaintext);
        let seq = self.next_seq;
        self.next_seq += 1;
        let mut plain = Zeroizing::new(vec![0u8; padded_plaintext]);
        plain[0] = more as u8;
        plain[1..5].copy_from_slice(&(chunk.len() as u32).to_be_bytes());
        plain[5..5 + chunk.len()].copy_from_slice(chunk);

        let mut wire = Vec::with_capacity(1 + 8 + padded_plaintext + 16);
        wire.push(self.track as u8);
        wire.extend_from_slice(&seq.to_be_bytes());
        let cipher = XChaCha20Poly1305::new((&self.key).into());
        let ct = cipher
            .encrypt(
                XNonce::from_slice(&cell_nonce(self.track, seq)),
                chacha20poly1305::aead::Payload {
                    msg: &plain,
                    aad: &wire[..9], // track byte + sequence
                },
            )
            .map_err(|_| ClientError::Crypto("seal failed".into()))?;
        wire.extend_from_slice(&ct);
        Ok(wire)
    }

    /// The sequence number the next cell will be sealed under. A frame sealed now
    /// occupies `next_seq()..` up to whatever this reads afterwards, which is how the
    /// uplink controller matches the peer's acknowledgements to frames.
    pub fn next_seq(&self) -> u64 {
        self.next_seq
    }

    /// Seal one encoded media message into 1..n cells, each padded to the 1 KiB grid.
    pub fn seal_cells(&mut self, data: &[u8]) -> Result<Vec<Vec<u8>>> {
        self.seal_cells_sized(data, MAX_CELL_PLAINTEXT)
    }

    /// As [`TrackSeal::seal_cells`], cutting the message into cells of at most
    /// `max_plaintext` bytes of plaintext each (clamped to what a cell can be).
    ///
    /// The receiver reassembles whatever sizes arrive, so this is the sender's choice
    /// alone — and small cells, released at a pace (see [`uplink`]), are what let a
    /// voice frame go out *between* the pieces of a video frame instead of after all of
    /// it, and let the far end say how much of a large frame has arrived so far.
    pub fn seal_cells_sized(&mut self, data: &[u8], max_plaintext: usize) -> Result<Vec<Vec<u8>>> {
        if data.is_empty() || data.len() > MAX_MEDIA_MESSAGE {
            return Err(ClientError::Crypto("media message size".into()));
        }
        let max_chunk = max_plaintext.clamp(CELL_QUANTUM, MAX_CELL_PLAINTEXT) - CELL_HEADER;
        let mut cells = Vec::with_capacity(data.len().div_ceil(max_chunk));
        let mut chunks = data.chunks(max_chunk).peekable();
        while let Some(chunk) = chunks.next() {
            let more = chunks.peek().is_some();
            cells.push(self.seal_one(more, chunk, bucket(CELL_HEADER + chunk.len()))?);
        }
        Ok(cells)
    }

    /// Seal a small message into a single cell with an exact (constant) plaintext size.
    /// Used for control and screen-audio cells so their wire size never varies.
    pub fn seal_padded(&mut self, data: &[u8], padded_plaintext: usize) -> Result<Vec<u8>> {
        if CELL_HEADER + data.len() > padded_plaintext {
            return Err(ClientError::Crypto("cell payload too large".into()));
        }
        self.seal_one(false, data, padded_plaintext)
    }
}

/// Opening half of one track direction: authenticates, replay-checks, reassembles
/// fragments. Zeroized on drop.
pub struct TrackOpen {
    key: [u8; 32],
    track: Track,
    last_seq: Option<u64>,
    /// `Some` on a track whose cells may arrive in any order: which of the
    /// [`crate::call::REPLAY_WINDOW`] sequences below `last_seq` have been accepted
    /// (bit *i* is `last_seq - 1 - i`). `None` on a track that requires order.
    seen: Option<u64>,
    partial: Vec<u8>,
}

impl Drop for TrackOpen {
    fn drop(&mut self) {
        self.key.zeroize();
    }
}

impl TrackOpen {
    /// `caller: true` on the side that minted the offer (we open callee→caller).
    pub fn derive(key_b64: &str, caller: bool, track: Track) -> Result<TrackOpen> {
        Ok(TrackOpen {
            key: derive_track_key(key_b64, !caller, track)?,
            track,
            last_seq: None,
            seen: None,
            partial: Vec::new(),
        })
    }

    /// As [`TrackOpen::derive`], for a track of **single-cell messages that need not
    /// arrive in order** — in practice, the control track.
    ///
    /// The ordinary opener refuses any cell whose sequence is not above the last one it
    /// accepted. That is right for video, whose cells are fragments of a frame and are
    /// meaningless out of order. For control it was a quiet way to lose messages: each
    /// control cell travels as its own reliable group, the relay forwards a group
    /// toward a QUIC member from a freshly spawned task, and two tasks spawned
    /// back to back are not obliged to run in that order. When they do not, the later
    /// cell arrives first, raises the mark, and the earlier one — delivered intact, a
    /// moment late — is thrown away as a "replay". That is the `TrackOff` that
    /// "does not always arrive" and left a stopped share frozen on the far screen.
    ///
    /// So here the rule is the one voice already uses (RFC 3711 / RFC 4303): each
    /// sequence is accepted **at most once**, anything within the window behind the mark
    /// that has not been seen is accepted, and order is not what enforces either.
    pub fn derive_unordered(key_b64: &str, caller: bool, track: Track) -> Result<TrackOpen> {
        let mut open = TrackOpen::derive(key_b64, caller, track)?;
        open.seen = Some(0);
        Ok(open)
    }

    /// The highest cell sequence opened so far — what a [`ControlMsg::VideoAck`] reports.
    pub fn last_seq(&self) -> Option<u64> {
        self.last_seq
    }

    /// Open one wire cell. `Ok(Some(msg))` when a complete message is reassembled,
    /// `Ok(None)` for a middle fragment. Errors are non-fatal to the call: the relay is
    /// untrusted, so a bad cell is dropped and any half-built message is discarded.
    pub fn open_cell(&mut self, wire: &[u8]) -> Result<Option<Vec<u8>>> {
        if wire.len() < 1 + 8 + CELL_HEADER + 16
            || wire.len() > MAX_WIRE_CELL
            || wire[0] != self.track as u8
        {
            self.partial.clear();
            return Err(ClientError::Crypto("bad cell".into()));
        }
        let seq = u64::from_be_bytes(wire[1..9].try_into().expect("8 bytes"));
        // Video requires order — its cells are fragments reassembled across
        // `self.partial` — so there the rule is a high-water mark. A track opened with
        // [`TrackOpen::derive_unordered`] (control) gets the sliding window voice uses.
        //
        // **Screen-audio** cells are single, ride datagrams, and would be correct under
        // the window too; they are still on the high-water mark, so a reordered datagram
        // costs them 20 ms. Deliberately left: accepting late audio frames changes what
        // the Opus decoder is fed and wants a test round with a live share behind it.
        if let Some(last) = self.last_seq.filter(|last| seq <= *last) {
            let back = last - seq;
            // In order: anything not ahead of the mark is refused. Unordered: refused
            // only if it is the mark itself, already accepted, or too old to tell.
            let fresh = self.seen.is_some_and(|seen| {
                back != 0 && back < crate::call::REPLAY_WINDOW && seen & (1 << (back - 1)) == 0
            });
            if !fresh {
                self.partial.clear();
                return Err(ClientError::Crypto("replayed media cell".into()));
            }
        }
        let cipher = XChaCha20Poly1305::new((&self.key).into());
        let plain = Zeroizing::new(
            cipher
                .decrypt(
                    XNonce::from_slice(&cell_nonce(self.track, seq)),
                    chacha20poly1305::aead::Payload {
                        msg: &wire[9..],
                        aad: &wire[..9],
                    },
                )
                .map_err(|_| {
                    self.partial.clear();
                    ClientError::Crypto("cell authentication failed".into())
                })?,
        );
        // Cells of an ordered track are numbered consecutively, so a gap means cells
        // that will never come — skipped past by this end's own backlog rule, or
        // abandoned by a sender whose link collapsed under the frame. Whatever was
        // being assembled is missing its end; joining the next frame onto it would hand
        // the decoder something that was never sent.
        if self.seen.is_none() && self.last_seq.is_some_and(|last| seq != last + 1) {
            self.partial.clear();
        }
        self.mark_seen(seq);
        let more = match plain[0] {
            0 => false,
            1 => true,
            _ => {
                self.partial.clear();
                return Err(ClientError::Crypto("bad cell header".into()));
            }
        };
        let len = u32::from_be_bytes(plain[1..5].try_into().expect("4 bytes")) as usize;
        if CELL_HEADER + len > plain.len() || self.partial.len() + len > MAX_MEDIA_MESSAGE {
            self.partial.clear();
            return Err(ClientError::Crypto("bad cell length".into()));
        }
        // An unordered track carries whole messages only: a fragment has no meaning
        // without its neighbours in order, so it is refused rather than reassembled
        // into something that was never sent.
        if self.seen.is_some() {
            self.partial.clear();
            if more {
                return Err(ClientError::Crypto("fragment on an unordered track".into()));
            }
            return Ok(Some(plain[5..5 + len].to_vec()));
        }
        self.partial.extend_from_slice(&plain[5..5 + len]);
        if more {
            return Ok(None);
        }
        Ok(Some(std::mem::take(&mut self.partial)))
    }

    /// Record `seq` as accepted. On an unordered track this slides the window; the
    /// arithmetic is [`crate::call::CallKeys`]', for the same reasons.
    fn mark_seen(&mut self, seq: u64) {
        let Some(seen) = self.seen.as_mut() else {
            self.last_seq = Some(seq);
            return;
        };
        match self.last_seq {
            Some(last) if seq > last => {
                let jump = seq - last;
                *seen = if jump >= crate::call::REPLAY_WINDOW {
                    0
                } else {
                    (*seen << jump) | (1 << (jump - 1))
                };
                self.last_seq = Some(seq);
            }
            Some(last) => *seen |= 1 << (last - seq - 1),
            None => self.last_seq = Some(seq),
        }
    }
}

// ── In-band control ─────────────────────────────────────────────────────────────────

/// Control messages on [`Track::Control`]. Sealed and replay-checked like media; the
/// relay sees only a constant-size cell.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ControlMsg {
    /// The sender started streaming this track.
    TrackOn {
        track: u8,
    },
    /// The sender stopped this track (peer hides the tile / resets its decoder).
    TrackOff {
        track: u8,
    },
    /// Ask the sender to force an IDR on this track (our decoder lost sync).
    KeyframeReq {
        track: u8,
    },
    /// "Do you acknowledge video, and how far away are you?" — answered with a
    /// [`ControlMsg::ProbeAck`] carrying the same number.
    ///
    /// Two questions in one cell. A client from before video acknowledgements existed
    /// does not know this message and drops it, so *no answer* is the answer "treat me
    /// as you always did"; and the time an answer takes is the round trip on this path
    /// with nothing queued in front of it, which is the baseline every later
    /// acknowledgement is judged against (see [`uplink`]).
    Probe {
        n: u32,
    },
    ProbeAck {
        n: u32,
    },
    /// What this end has measured of the sender's video and voice: [`uplink::Report`],
    /// field for field (see there for what each is). The one thing a sender on a
    /// reliable transport never had is knowledge of what has actually arrived — and
    /// without it the only sign that a link is too small is the transport refusing
    /// more, which both transports do only after megabytes: at a slow link's rate, many
    /// seconds of video already in the past.
    ///
    /// Short names on the wire: a control cell has 123 bytes for all of it.
    #[serde(rename = "va")]
    VideoAck {
        #[serde(rename = "k")]
        track: u8,
        #[serde(rename = "s", default, skip_serializing_if = "Option::is_none")]
        seq: Option<u64>,
        #[serde(rename = "h", default, skip_serializing_if = "is_zero")]
        held_ms: u32,
        #[serde(rename = "v")]
        voice: u32,
        #[serde(rename = "l", default, skip_serializing_if = "Option::is_none")]
        lo: Option<i32>,
        #[serde(rename = "g", default, skip_serializing_if = "is_zero")]
        gap_ms: u32,
        #[serde(rename = "q", default, skip_serializing_if = "is_zero")]
        decode_queue: u32,
    },
}

fn is_zero(v: &u32) -> bool {
    *v == 0
}

impl ControlMsg {
    pub fn seal(&self, seal: &mut TrackSeal) -> Result<Vec<u8>> {
        let json = serde_json::to_vec(self).map_err(|e| ClientError::Crypto(e.to_string()))?;
        seal.seal_padded(&json, CONTROL_PLAINTEXT)
    }

    pub fn open(open: &mut TrackOpen, wire: &[u8]) -> Result<ControlMsg> {
        let msg = open
            .open_cell(wire)?
            .ok_or_else(|| ClientError::Crypto("fragmented control cell".into()))?;
        serde_json::from_slice(&msg).map_err(|e| ClientError::Crypto(e.to_string()))
    }
}

// ── Video codec (openh264, realtime) ────────────────────────────────────────────────

/// Thin realtime-tuned wrapper over the `openh264` crate (safe Rust bindings over
/// Cisco's C++ encoder/decoder, vendored + built from source). H.264 baseline-ish,
/// zero frame lag, no B-frames — every encoded frame decodes immediately.
pub mod video {
    use openh264::decoder;
    use openh264::encoder::{
        self, BitRate, Complexity, EncoderConfig, FrameRate, IntraFramePeriod, RateControlMode,
        UsageType,
    };
    use openh264::formats::{YUVBuffer, YUVSource};
    use openh264::OpenH264API;

    /// One raw video frame, packed planar I420 (Y then U then V, even dimensions).
    #[derive(Clone)]
    pub struct Frame {
        pub width: usize,
        pub height: usize,
        pub i420: Vec<u8>,
    }

    impl Frame {
        /// Wellformedness: even dimensions, exact plane sizes, sane bounds.
        pub fn valid(&self) -> bool {
            self.width >= 16
                && self.height >= 16
                && self.width <= 4096
                && self.height <= 4096
                && self.width.is_multiple_of(2)
                && self.height.is_multiple_of(2)
                && self.i420.len() == self.width * self.height * 3 / 2
        }
    }

    /// What the encoder is looking at — picks the tuning profile.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Content {
        Camera,
        Screen,
    }

    /// Camera encode target: ~600 kb/s @ up to 30 fps (VGA-ish source).
    pub const CAMERA_BITRATE: u32 = 600_000;
    pub const CAMERA_MAX_FPS: f32 = 30.0;
    /// Screen encode target: ~3 Mb/s @ up to 20 fps.
    ///
    /// The original 1.5 Mb/s @ 15 fps was chosen for a shared text editor. What people
    /// actually share is motion — a game, a video, a scrolling page — and at that
    /// budget a 1080p source spends the whole frame on quantisation noise and still
    /// stutters. Motion reads as "laggy" long before resolution reads as "soft", so
    /// the rate and the frame rate both go up; the capture side caps resolution
    /// instead (`media_shell::SCREEN_MAX_W`).
    ///
    /// What a screen encoder opens at, and all an unsteered share is ever given: the
    /// ladder's [`super::uplink::SCREEN_UNSTEERED`], by name — the rungs above it are only
    /// ever climbed to.
    pub const SCREEN_BITRATE: u32 = super::uplink::SCREEN_UNSTEERED.bitrate;
    pub const SCREEN_MAX_FPS: f32 = super::uplink::SCREEN_UNSTEERED.fps;

    /// One H.264 encoder, whatever is actually doing the work.
    ///
    /// The software encoder below always exists; a platform may offer a hardware one
    /// through [`super::EncoderFactory`]. Everything downstream — the sealing, the
    /// cells, the wire — is identical either way: this trait hands back an Annex-B
    /// access unit and nothing above it knows or cares where it came from.
    pub trait H264Encode: Send {
        /// Encode one frame. An empty return means "the rate controller skipped this
        /// one, send nothing", which is not an error.
        fn encode(&mut self, frame: &Frame) -> Result<Vec<u8>, String>;
        /// Make the next encoded frame an IDR (the peer's decoder lost sync).
        fn force_keyframe(&mut self);
        /// Aim for `bitrate` bits per second at `fps` frames per second from here on.
        ///
        /// Called when the uplink controller changes rung (see [`super::uplink`]): the
        /// link has shown it carries less, or more, than the encoder was aiming at. An
        /// encoder that can change its target mid-stream should do so without a
        /// keyframe; one that cannot may restart itself, which costs one. The default
        /// ignores the request — the track is then steered by frame rate and the
        /// uplink gate alone, which is slower to settle but still bounded.
        fn set_rate(&mut self, _bitrate: u32, _fps: f32) {}
        /// Does a change of rate restart this encoder — a stall of a frame or several
        /// while it comes back up, and a keyframe? True of the hardware backends,
        /// which reopen rather than trust a driver to retarget mid-stream. The engine
        /// then asks for a new rate rarely (see `Leg::rate`) instead of at every rung.
        fn rate_change_restarts(&self) -> bool {
            false
        }
    }

    pub struct Encoder {
        inner: encoder::Encoder,
        content: Content,
        bitrate: u32,
        fps: f32,
        /// Size of the last frame encoded; `None` until the first one.
        dims: Option<(usize, usize)>,
    }

    impl H264Encode for Encoder {
        fn encode(&mut self, frame: &Frame) -> Result<Vec<u8>, String> {
            Encoder::encode(self, frame)
        }
        fn force_keyframe(&mut self) {
            Encoder::force_keyframe(self)
        }
        fn set_rate(&mut self, bitrate: u32, fps: f32) {
            Encoder::set_rate(self, bitrate, fps)
        }
    }

    impl Encoder {
        pub fn realtime(content: Content) -> Result<Encoder, String> {
            let (bitrate, fps) = match content {
                Content::Camera => (CAMERA_BITRATE, CAMERA_MAX_FPS),
                Content::Screen => (SCREEN_BITRATE, SCREEN_MAX_FPS),
            };
            Ok(Encoder {
                inner: Self::build(content, bitrate, fps)?,
                content,
                bitrate,
                fps,
                dims: None,
            })
        }

        fn build(content: Content, bitrate: u32, fps: f32) -> Result<encoder::Encoder, String> {
            let cfg = EncoderConfig::new()
                // The same usage type for a screen as for a camera, deliberately.
                // OpenH264's "screen content" mode holds every frame at one fixed
                // quantiser and meets its bitrate only by *skipping frames*: measured on
                // moving content at 1080p it sent 5 frames a second at 3 Mb/s, each of
                // them 70 kB, and no bitrate target changed the size of any of them —
                // which makes a ladder of bitrates a ladder of nothing. The ordinary
                // rate control trades sharpness for motion the way a share needs it
                // to: every frame is sent, blurrier while things move, and refined
                // back to sharp within a second of their stopping (48–49 dB on a page
                // of text at the upper rungs, against 41 in screen mode).
                .usage_type(UsageType::CameraVideoRealTime)
                .bitrate(BitRate::from_bps(bitrate))
                .max_frame_rate(FrameRate::from_hz(fps))
                .rate_control_mode(RateControlMode::Bitrate)
                // No periodic keyframes. A keyframe is the largest thing a link is ever
                // asked to carry — a second or more of a slow one — and the transport is
                // reliable: nothing is lost that a keyframe would repair. The peer asks
                // when its decoder needs one, and a track nobody reports on is sent one
                // on a timer by the session (`BLIND_KEYFRAME_EVERY`).
                .intra_frame_period(IntraFramePeriod::from_num_frames(0));
            let cfg = match content {
                Content::Camera => cfg.complexity(Complexity::Medium).num_threads(0),
                Content::Screen => cfg
                    // Screen frames are 4–9× the pixels of a camera frame at a
                    // comparable deadline. Low complexity buys back the encode time a
                    // full-screen share needs to hit its frame rate at all.
                    .complexity(Complexity::Low)
                    // Auto — one encode thread per core the machine has.
                    .num_threads(0)
                    // Coarse enough at the top that a busy screen fits a small rung
                    // without the encoder dropping frames to get there (that decision
                    // belongs to the sender, which knows what the link is doing), fine
                    // enough at the bottom that still text ends up sharp.
                    .qp(openh264::encoder::QpRange::new(18, 48))
                    .skip_frames(false)
                    // A window switch is a new scene, and would be made a keyframe —
                    // an unplanned one, at a size nothing budgeted for.
                    .scene_change_detect(false),
            };
            encoder::Encoder::with_api_config(OpenH264API::from_source(), cfg)
                .map_err(|e| e.to_string())
        }

        /// Change the target bitrate and frame rate, live where possible.
        ///
        /// OpenH264 takes both as options on a running encoder and applies them from the
        /// next frame with no keyframe — the same two calls WebRTC makes on every
        /// bandwidth estimate. The safe wrapper has no method for it (it only knows the
        /// rate it was constructed with), hence the raw API.
        ///
        /// If the encoder refuses, it is rebuilt at the new rate instead: that costs a
        /// keyframe, which is exactly what a narrowing link least wants, so it is the
        /// fallback and not the plan.
        pub fn set_rate(&mut self, bitrate: u32, fps: f32) {
            if bitrate == self.bitrate && fps == self.fps {
                return;
            }
            let rising = bitrate > self.bitrate;
            self.bitrate = bitrate;
            self.fps = fps;
            // Not initialised until the first frame: nothing live to change, and the
            // configuration it will initialise from is the one to replace.
            let live = self.dims.is_some() && self.apply_rate_live(rising);
            if !live {
                if let Ok(inner) = Self::build(self.content, bitrate, fps) {
                    self.inner = inner;
                    self.dims = None;
                }
            }
        }

        /// `true` if the running encoder accepted the new rate.
        fn apply_rate_live(&mut self, rising: bool) -> bool {
            use openh264_sys2::{
                SBitrateInfo, ENCODER_OPTION_BITRATE, ENCODER_OPTION_FRAME_RATE,
                ENCODER_OPTION_MAX_BITRATE, SPATIAL_LAYER_ALL,
            };
            let Ok(bps) = i32::try_from(self.bitrate) else {
                return false;
            };
            let mut target = SBitrateInfo {
                iLayer: SPATIAL_LAYER_ALL,
                iBitrate: bps,
            };
            let mut ceiling = SBitrateInfo {
                iLayer: SPATIAL_LAYER_ALL,
                iBitrate: bps,
            };
            let mut fps = self.fps;
            // SAFETY: each option is paired with the struct its documentation names —
            // `SBitrateInfo` for the two bitrates, a `float` for the frame rate — and all
            // three outlive the calls, which copy what they are given. The encoder is
            // initialised (the caller checked a frame has been encoded), which is the
            // precondition for `SetOption` on anything rate-related.
            unsafe {
                let raw = self.inner.raw_api();
                let max = |raw: &mut encoder::EncoderRawAPI, v: &mut SBitrateInfo| {
                    raw.set_option(ENCODER_OPTION_MAX_BITRATE, std::ptr::from_mut(v).cast())
                };
                let rate = |raw: &mut encoder::EncoderRawAPI, v: &mut SBitrateInfo| {
                    raw.set_option(ENCODER_OPTION_BITRATE, std::ptr::from_mut(v).cast())
                };
                // The target may never exceed the ceiling, so which goes first depends
                // on the direction of travel. Both are always attempted; a refusal of
                // either sends the caller to the rebuild.
                let codes = if rising {
                    [max(raw, &mut ceiling), rate(raw, &mut target)]
                } else {
                    [rate(raw, &mut target), max(raw, &mut ceiling)]
                };
                codes == [0, 0]
                    && raw.set_option(
                        ENCODER_OPTION_FRAME_RATE,
                        std::ptr::from_mut(&mut fps).cast(),
                    ) == 0
            }
        }

        /// Encode one frame; returns the Annex-B access unit (may be empty when the
        /// rate controller skips a frame — send nothing).
        ///
        /// A change of frame size rebuilds the encoder rather than letting the wrapped
        /// one re-initialise itself: its own re-initialisation starts from the rate it
        /// was *constructed* with, so a share that had been steered down to a slow link
        /// would open its new resolution with a keyframe sized for a fast one.
        pub fn encode(&mut self, frame: &Frame) -> Result<Vec<u8>, String> {
            if !frame.valid() {
                return Err("invalid frame".into());
            }
            let dims = (frame.width, frame.height);
            if self.dims.is_some_and(|d| d != dims) {
                self.inner = Self::build(self.content, self.bitrate, self.fps)?;
            }
            self.dims = Some(dims);
            let buf = YUVBuffer::from_vec(frame.i420.clone(), frame.width, frame.height);
            Ok(self.inner.encode(&buf).map_err(|e| e.to_string())?.to_vec())
        }

        /// Force the next encoded frame to be an IDR (peer decoder asked for sync).
        pub fn force_keyframe(&mut self) {
            self.inner.force_intra_frame();
        }
    }

    pub struct Decoder {
        inner: decoder::Decoder,
    }

    impl Decoder {
        pub fn new() -> Result<Decoder, String> {
            Ok(Decoder {
                inner: decoder::Decoder::new().map_err(|e| e.to_string())?,
            })
        }

        /// Decode one access unit. `Ok(None)` = no picture yet (e.g. bare SPS/PPS).
        pub fn decode(&mut self, packet: &[u8]) -> Result<Option<Frame>, String> {
            let Some(yuv) = self.inner.decode(packet).map_err(|e| e.to_string())? else {
                return Ok(None);
            };
            let (w, h) = yuv.dimensions();
            // Bound decoder-reported dimensions before allocating: the stream is only
            // peer-authenticated, so a malicious call peer could otherwise declare huge
            // dimensions to force an oversized allocation (memory amplification). Reuse the
            // same 4096 cap the encode side enforces via `Frame::valid` (L-4).
            if w == 0 || h == 0 || w > 4096 || h > 4096 || w % 2 != 0 || h % 2 != 0 {
                return Err(format!("decoded frame dimensions out of bounds: {w}x{h}"));
            }
            let (sy, su, sv) = yuv.strides();
            let (cw, ch) = (w / 2, h / 2);
            // The decoder is only peer-authenticated, so its self-reported strides and plane
            // lengths are untrusted too. If the (dimensions, stride, plane-length) triple is
            // inconsistent, the per-row `plane[row*stride .. row*stride + width]` slices below
            // would panic and take down the call-media task — return an error instead so a
            // crafted stream is a dropped frame, not a crash.
            if sy < w
                || su < cw
                || sv < cw
                || yuv.y().len() < (h - 1) * sy + w
                || yuv.u().len() < (ch - 1) * su + cw
                || yuv.v().len() < (ch - 1) * sv + cw
            {
                return Err("decoded frame planes inconsistent with dimensions".into());
            }
            let mut i420 = vec![0u8; w * h * 3 / 2];
            for (row, dst) in i420[..w * h].chunks_exact_mut(w).enumerate() {
                dst.copy_from_slice(&yuv.y()[row * sy..row * sy + w]);
            }
            let (upl, vpl) = i420[w * h..].split_at_mut(cw * ch);
            for (row, dst) in upl.chunks_exact_mut(cw).enumerate() {
                dst.copy_from_slice(&yuv.u()[row * su..row * su + cw]);
            }
            for (row, dst) in vpl.chunks_exact_mut(cw).enumerate() {
                dst.copy_from_slice(&yuv.v()[row * sv..row * sv + cw]);
            }
            Ok(Some(Frame {
                width: w,
                height: h,
                i420,
            }))
        }
    }
}

// ── Engine ──────────────────────────────────────────────────────────────────────────

/// Screen audio format: 20 ms of 48 kHz *stereo*, interleaved.
pub const SCREEN_AUDIO_SAMPLES: usize = SAMPLES_PER_FRAME * 2;
/// Opus stereo CBR for system sound (music survives; 160 B/frame fits the padded cell).
pub const SCREEN_AUDIO_BITRATE: i32 = 64_000;

/// A camera or screen frame source. `frame()` must be non-blocking and hand over only
/// a *fresh* frame (return `None` if nothing new since the last poll) — the capture
/// thread paces the frame rate, the engine just drains it.
pub trait VideoSource: Send + 'static {
    fn frame(&mut self) -> Option<video::Frame>;
}

/// Screen-audio (system sound) source; same non-blocking contract as [`AudioIo`].
pub trait ScreenAudioSource: Send + 'static {
    fn read_frame(&mut self, buf: &mut [i16; SCREEN_AUDIO_SAMPLES]) -> bool;
}

/// Where decoded peer media lands. Must not block (called from engine tasks).
pub trait MediaSink: Send + 'static {
    /// A decoded peer video frame for this track.
    fn video(&mut self, track: Track, frame: video::Frame);
    /// The peer stopped this video track — hide the tile.
    fn video_off(&mut self, track: Track);
    /// 20 ms of decoded peer screen audio (48 kHz stereo, interleaved).
    fn screen_audio(&mut self, pcm: &[i16; SCREEN_AUDIO_SAMPLES]);
}

/// Sources that produce nothing — for voice-only shells/tests and the callee side of
/// capability-degraded calls.
pub struct NoVideo;
impl VideoSource for NoVideo {
    fn frame(&mut self) -> Option<video::Frame> {
        None
    }
}
pub struct NoScreenAudio;
impl ScreenAudioSource for NoScreenAudio {
    fn read_frame(&mut self, _buf: &mut [i16; SCREEN_AUDIO_SAMPLES]) -> bool {
        false
    }
}

/// Live toggles shared with the shell. All flips are safe at any time; the engine
/// notices within one tick. Mic mute keeps the voice cadence (silence goes out);
/// camera/screen toggles start/stop those tracks (visible to the relay as bandwidth —
/// see the module docs).
#[derive(Clone)]
pub struct MediaToggles {
    pub muted: Arc<AtomicBool>,
    pub camera_on: Arc<AtomicBool>,
    pub screen_on: Arc<AtomicBool>,
    pub screen_audio_on: Arc<AtomicBool>,
    /// What the screen capture is asked for, written by the encode task and read by the
    /// platform capture source: the width to scale to (see [`SCREEN_WIDTHS`]) and how
    /// many frames a second to hand over, packed into one word ([`CaptureAsk`]) so that
    /// one store hands over both. A capture that reads only the width finds it in the low
    /// bits; a frame rate of 0 is the capture's own default.
    pub screen_width: Arc<AtomicU32>,
    /// How loud to play *this peer's voice*, in percent ([`crate::call::GAIN_UNITY`] =
    /// as sent, 0 = muted for us only). The listener's own setting: it never reaches the
    /// wire, so the peer cannot tell they have been turned down, and it is applied after
    /// decode so a boost lifts concealed frames with the rest.
    pub voice_gain: Arc<AtomicU32>,
    /// Take part in video feedback: ask the peer whether it acknowledges video, answer
    /// when it asks, acknowledge what arrives (see [`uplink`]). On unless
    /// `SONA_VIDEO_FEEDBACK=off`.
    ///
    /// Off, this client behaves on the wire exactly like one from before feedback
    /// existed — which is what it is for: the means by which the tests put a new client
    /// opposite an "old" one, and a way to rule the whole mechanism out from the
    /// command line. It is read for the whole of a call as it stood at the start: a
    /// peer that has been reported to and then is not, mid-call, cannot tell that from
    /// a link that has gone, and holds its video waiting. What is safe to flip at any
    /// moment is [`MediaToggles::video_adaptive`].
    pub video_feedback: Arc<AtomicBool>,
    /// "Adaptive video": steer *this end's* outbound video by what the far end reports.
    /// On by default.
    ///
    /// Off, this end sends video as it did before any of this existed — a fixed top
    /// quality, unpaced, whatever is between the two ends. An engine-internal toggle:
    /// the shipped shell leaves it on and offers the user no switch for it (the tests
    /// drive it directly). It may be flipped in the middle of a call, either way: off,
    /// the video stops being steered at once; on, the peer is asked again whether it
    /// reports. Only the sending changes. This end goes on reporting what it receives
    /// and answering when asked, so the *peer's* video is steered as before — one end
    /// turning this off must not be the other's picture freezing.
    pub video_adaptive: Arc<AtomicBool>,
    /// Where this session's account of its outbound video goes: the process-wide record
    /// [`take_video_stats`] reads, unless it is given one of its own. Read once, as the
    /// session starts.
    pub video_stats: VideoStats,
}

/// `SONA_VIDEO_FEEDBACK=off` (or `0`): see [`MediaToggles::video_feedback`].
fn video_feedback_enabled() -> bool {
    !std::env::var("SONA_VIDEO_FEEDBACK").is_ok_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "off" | "0" | "false"
        )
    })
}

impl Default for MediaToggles {
    fn default() -> Self {
        MediaToggles {
            muted: Arc::default(),
            camera_on: Arc::default(),
            screen_on: Arc::default(),
            screen_audio_on: Arc::default(),
            screen_width: Arc::new(AtomicU32::new(SCREEN_WIDTHS[0])),
            voice_gain: Arc::new(AtomicU32::new(crate::call::GAIN_UNITY)),
            video_feedback: Arc::new(AtomicBool::new(video_feedback_enabled())),
            video_adaptive: Arc::new(AtomicBool::new(true)),
            video_stats: VideoStats::default(),
        }
    }
}

/// Capture widths the governor walks between, widest first. Dropping resolution is the
/// lever with the most effect per step: encode cost is roughly linear in pixels, so
/// 1920 → 1280 is well over half the work.
pub const SCREEN_WIDTHS: [u32; 4] = [1920, 1440, 1280, 960];

/// What the encode task asks of the screen capture ([`MediaToggles::screen_width`]).
///
/// The capture used to grab at a fixed twenty frames a second whatever the share was
/// being sent at — four times what the bottom rung sends, and too few for the rungs at
/// thirty. It is now told the rate as it is told the width.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaptureAsk {
    /// Width to scale to; 0 = the source's own.
    pub width: u32,
    /// Frames a second to hand over; 0 = the capture's own default.
    pub fps: u32,
}

impl CaptureAsk {
    /// One word: the width in the low sixteen bits, the frame rate in the next eight.
    pub fn pack(self) -> u32 {
        self.width.min(0xFFFF) | (self.fps.min(0xFF) << 16)
    }

    pub fn unpack(word: u32) -> CaptureAsk {
        CaptureAsk {
            width: word & 0xFFFF,
            fps: (word >> 16) & 0xFF,
        }
    }
}

/// Share of one core's wall time the screen encoder may spend. Above this the machine
/// has nothing left for the 20 ms voice tick, and the call — which is the part that
/// must not break — starts stuttering before the video does.
const ENCODE_BUDGET: f32 = 0.5;

/// Session events surfaced to the shell/UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaEvent {
    /// Both parties are **in the room**. Nothing more: it is the relay reporting
    /// `peers >= 2`, and it is not evidence that a single byte has decrypted.
    ///
    /// It used to say "voice is flowing", and the shell believed it — starting the call
    /// timer and taking the system call out of CONNECTING on the strength of it. So a call
    /// whose frames never opened at either end presented as a healthy running call in
    /// silence (E-7). [`MediaEvent::VoiceFlowing`] is the claim that was actually wanted.
    Connected,
    /// The first voice frame that **decrypted and decoded**. This is the honest "the call
    /// is up": it can only happen if the room, the relay, and — the case that made this
    /// necessary — the direction-derived track keys all agree.
    ///
    /// Safe to gate the UI on, because voice is sent at a constant cadence whether or not
    /// the peer is muted (a muted peer sends encoded silence, not nothing). A call that
    /// never produces this is broken, not quiet.
    VoiceFlowing,
    /// Video/screen tracks are (un)available on this call: requires the peer's
    /// `media2` capability *and* a relay that admits video-sized frames.
    VideoReady(bool),
    /// The peer toggled a track (show/hide the tile before/after frames arrive).
    PeerTrack { track: Track, on: bool },
    /// The peer hung up (or its connection died).
    PeerLeft,
    /// The session ended (stop signal, socket close, or fatal error).
    Ended,
}

/// How the engine obtains an encoder for a track.
///
/// The shell supplies this so platform-specific hardware encoders can live in the
/// platform crate — `client-core` stays free of any OS media API. Returning `None` (or
/// having no factory at all) means the built-in software encoder, which is also the
/// automatic outcome whenever a hardware encoder fails to prove itself; see the
/// shell's probe. Never called on the socket task.
pub type EncoderFactory =
    Arc<dyn Fn(video::Content) -> Option<Box<dyn video::H264Encode>> + Send + Sync>;

/// Everything the platform shell plugs into the engine.
pub struct MediaIo<A, C, S, SA, K>
where
    A: AudioIo,
    C: VideoSource,
    S: VideoSource,
    SA: ScreenAudioSource,
    K: MediaSink,
{
    pub audio: A,
    pub camera: C,
    pub screen: S,
    pub screen_audio: SA,
    pub sink: K,
    /// Optional hardware-encoder source; `None` = software only.
    pub encoders: Option<EncoderFactory>,
}

/// Slot for a peer video track in the liveness arrays. Written by hand rather than cast
/// from the discriminant: `Track::Camera as usize` is 1 and `Track::Screen` is 2, so any
/// arithmetic mapping reads backwards and silently crosses the two tracks over.
fn peer_slot(track: Track) -> usize {
    match track {
        Track::Screen => 1,
        _ => 0,
    }
}

/// How long a peer video track may go without a cell before it is treated as off.
///
/// A last resort, and long. The peer says when a track goes off, on a control path that
/// no longer loses that message; and a track that is *on* can be silent for a good
/// while with nothing wrong — a sender on a link too small for video rests for up to
/// half a minute between attempts (see [`uplink`]), and hiding the picture every time
/// would be reporting a fault that is not one.
const PEER_TRACK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(40);

/// How long after the peer says a track is off its cells are not taken as the track
/// being on again. Long enough for what was already in flight to land; short enough
/// that a share restarted at once, whose track-on went missing, is still noticed by its
/// cells soon after.
const PEER_OFF_GUARD: std::time::Duration = std::time::Duration::from_secs(2);

/// Bytes of queued cells past which the decode task stops decoding and starts skipping,
/// and the depth it skips down to.
///
/// In bytes, not cells: a cell is anything from 1 kB to 16 kB depending on what the
/// sender chose (small ones on a shared byte stream, so voice can pass between them), so
/// a count of them says nothing about how much video is waiting. Half a megabyte is over
/// a second of the best rung — enough to absorb one slow decode or one clump from the
/// network without letting a genuinely overloaded receiver build a queue it will never
/// work off.
const DECODE_BACKLOG_MAX: usize = 512 * 1024;
const DECODE_BACKLOG_KEEP: usize = 160 * 1024;

/// One encoded frame on its way to the wire.
struct Outbound {
    /// Which video track ([`peer_slot`]).
    slot: usize,
    /// Sequence of its first cell; the rest follow consecutively.
    first: u64,
    cells: Vec<Vec<u8>>,
    /// [`Pacing::abandon`] as it stood when this was queued.
    generation: u32,
    /// [`Pacing::shares`] for its track, likewise.
    share: u32,
}

/// What the session loop has heard from the peer about our outbound video, handed to
/// the encode task that owns the [`uplink::Path`].
#[derive(Default)]
struct Feedback {
    /// The peer answered a [`ControlMsg::Probe`]: it reports on video.
    peer_reports: bool,
    /// A whole round of probes went unanswered: the peer is a client that does not
    /// report, and there is nothing to wait for when a track starts.
    unanswered: bool,
    /// A fresh round trip on the control path.
    rtt: Option<std::time::Duration>,
    /// Reports not yet consumed, and when each arrived.
    reports: Vec<(uplink::Report, std::time::Instant)>,
    /// Our voice cadence was restarted since the encode task last looked.
    voice_restarted: bool,
}

/// What the encode task (which decides) and the send task (which paces) share.
#[derive(Default)]
struct Pacing {
    /// Bits per second video may leave at; 0 = no pacing.
    pace: AtomicU32,
    /// No new frame may be started (a queue is draining).
    hold: AtomicBool,
    /// Bytes of video handed to the send task and not yet on the wire.
    backlog: std::sync::atomic::AtomicUsize,
    /// Share of the last half second the send task spent waiting for the transport to
    /// take a cell, in thousandths.
    blocked: AtomicU32,
    /// The relay keeps reliable groups in order, so a frame may be split across them.
    split: AtomicBool,
    /// Bumped to throw away everything queued so far (see
    /// [`uplink::Path::should_abandon`]): a frame carries the value it was queued under
    /// and is dropped, wherever it has got to, once this has moved on.
    abandon: AtomicU32,
    /// Per video track, bumped when the track is switched off: what is still queued
    /// for it belongs to a share that is over. Sent anyway, it would arrive behind the
    /// track-off, find a decoder that has been reset, and draw a keyframe request —
    /// which the next share on this call would then pay for with a second keyframe.
    shares: [AtomicU32; 2],
}

/// How often the far end is told what has arrived while one of our tracks is on.
const REPORT_EVERY: std::time::Duration = std::time::Duration::from_millis(100);
/// ... and the least time between two reports when something is worth saying at once:
/// a frame has just arrived whole, or the voice has gone missing.
const REPORT_SPACING: std::time::Duration = std::time::Duration::from_millis(40);
/// A voice frame is due every 20 ms; this long without one is news.
const VOICE_OVERDUE: std::time::Duration = std::time::Duration::from_millis(60);
/// Probes sent, a second apart, each time one of our video tracks starts, before
/// concluding the peer is a client that does not answer them.
const PROBE_ATTEMPTS: u8 = 3;
/// How long a track that has just been switched on waits for that answer before its
/// first frame. Normally a round trip. A peer that never answers costs the start of a
/// share this much, once: opening blind at full size on a link that turns out to be
/// slow costs it seconds, and the voice with it.
const PROBE_HOLD: std::time::Duration = std::time::Duration::from_millis(1200);
/// Least time between two answers to probes. One is all a peer needs; a flood of
/// questions must not become a flood of answers on our own uplink.
const PROBE_ANSWER_EVERY: std::time::Duration = std::time::Duration::from_millis(250);
/// How often a track nobody reports on is sent a keyframe unasked. Encoders are built
/// with no periodic keyframes of their own — a keyframe is the most expensive thing a
/// link is ever asked to carry, and on a steered track the peer asks when it needs one
/// — but a peer from before reports existed gets what it always got.
const BLIND_KEYFRAME_EVERY: std::time::Duration = std::time::Duration::from_secs(15);

/// One record of the outbound video's account, for the shell's periodic call
/// diagnostics.
///
/// A share that "is laggy" has exactly three possible owners — this machine's uplink,
/// the far machine's downlink or decoder, or the display path — and without these lines
/// the first is indistinguishable from the other two. With them: the rung says what the
/// link was judged to carry, `voice late` says whether anything is queued in front of
/// speech, and `held` says how often a frame was not sent because of it.
struct Accounts {
    /// Things said once rather than every second (how a share's size is being chosen).
    notes: Vec<String>,
    /// The latest one-line account of each outbound video track, by [`peer_slot`];
    /// overwritten about once a second while the track is on.
    latest: [Option<String>; 2],
}

/// The process-wide record: where every session's account goes unless it was given one
/// of its own, and what [`take_video_stats`] reads. The shell runs one call at a time.
static VIDEO_STATS: std::sync::Mutex<Accounts> = std::sync::Mutex::new(Accounts {
    notes: Vec::new(),
    latest: [None, None],
});

/// Where a session keeps the account of its outbound video ([`MediaToggles::video_stats`]).
///
/// By default the process-wide record, which is what the shell reads. Two sessions in one
/// process — the tests' two ends of a call, both sharing — would write each other's lines
/// into it with nothing to say whose they were, so each can be given a record of its own
/// ([`VideoStats::own`]) and read it with [`VideoStats::take`].
#[derive(Clone, Default)]
pub struct VideoStats(Option<Arc<std::sync::Mutex<Accounts>>>);

impl VideoStats {
    /// A record of this session's own, apart from every other session's.
    pub fn own() -> VideoStats {
        VideoStats(Some(Arc::new(std::sync::Mutex::new(Accounts {
            notes: Vec::new(),
            latest: [None, None],
        }))))
    }

    /// Take what is pending: any one-off notes, then the camera's and the screen's latest
    /// account, if any.
    pub fn take(&self) -> Vec<String> {
        self.with(|record| {
            let mut out = std::mem::take(&mut record.notes);
            out.extend(record.latest.iter_mut().filter_map(Option::take));
            out
        })
        .unwrap_or_default()
    }

    /// Say something once (see [`Accounts::notes`]); a few at most wait to be taken.
    fn note(&self, note: String) {
        self.with(|record| {
            if record.notes.len() < 16 {
                record.notes.push(note);
            }
        });
    }

    /// A track's latest account, replacing the one before if it was not taken.
    fn latest(&self, slot: usize, line: String) {
        self.with(|record| record.latest[slot] = Some(line));
    }

    fn with<T>(&self, f: impl FnOnce(&mut Accounts) -> T) -> Option<T> {
        let record = match &self.0 {
            Some(own) => own.lock(),
            None => VIDEO_STATS.lock(),
        };
        record.ok().map(|mut record| f(&mut record))
    }
}

/// Take the pending outbound-video reports from the process-wide record: any one-off
/// notes, then the camera's and the screen's latest account, if any.
pub fn take_video_stats() -> Vec<String> {
    VideoStats::default().take()
}

/// Cells from the socket to the decode task.
enum DecodeMsg {
    Cell(Vec<u8>),
    /// Peer turned a track off: drop decoder state, tell the sink.
    Reset(Track),
}

/// Run a full-duplex call with optional camera/screen/screen-audio tracks until
/// hangup/peer-loss. Voice behaves exactly like [`crate::call::run_call`] (same keys,
/// same wire); extra tracks activate only when negotiated (`peer_media2` from the
/// offer/answer caps, relay `media >= 2` from the join message).
///
/// `peer_media2` is a live flag because the caller doesn't know the callee's caps
/// until the v2 answer claim arrives over the ratchet — usually around the same moment
/// the callee joins the room. The shell flips it whenever the answer lands; the
/// engine re-evaluates every tick and emits [`MediaEvent::VideoReady`] on changes.
#[allow(clippy::too_many_arguments)] // a call session simply has this many moving parts
pub async fn run_media_call<A, C, S, SA, K>(
    mut media: CallMedia,
    key_b64: &str,
    caller: bool,
    peer_media2: Arc<AtomicBool>,
    io: MediaIo<A, C, S, SA, K>,
    mut stop: tokio::sync::watch::Receiver<bool>,
    toggles: MediaToggles,
    events: tokio::sync::mpsc::UnboundedSender<MediaEvent>,
) -> Result<()>
where
    A: AudioIo,
    C: VideoSource,
    S: VideoSource,
    SA: ScreenAudioSource,
    K: MediaSink,
{
    let MediaIo {
        mut audio,
        camera,
        screen,
        mut screen_audio,
        sink,
        encoders,
    } = io;
    // No factory, or one that declines a track, means the built-in software encoder.
    let make: EncoderFactory = match encoders {
        Some(f) => Arc::new(move |content| {
            f(content).or_else(|| {
                video::Encoder::realtime(content)
                    .ok()
                    .map(|e| Box::new(e) as Box<dyn video::H264Encode>)
            })
        }),
        None => Arc::new(|content| {
            video::Encoder::realtime(content)
                .ok()
                .map(|e| Box::new(e) as Box<dyn video::H264Encode>)
        }),
    };

    // Voice: identical to v1 (keys, codec, framing).
    let mut voice_keys = CallKeys::derive(key_b64, caller)?;
    let mut voice_enc = codec::Encoder::voip_mono_cbr(SAMPLE_RATE, crate::call::OPUS_BITRATE)
        .map_err(ClientError::Crypto)?;
    let mut voice_dec = codec::Decoder::mono(SAMPLE_RATE).map_err(ClientError::Crypto)?;

    // v2 track crypto. Derived up front (cheap) even if never used.
    let mut ctl_seal = TrackSeal::derive(key_b64, caller, Track::Control)?;
    let mut ctl_open = TrackOpen::derive_unordered(key_b64, caller, Track::Control)?;
    let mut sa_seal = TrackSeal::derive(key_b64, caller, Track::ScreenAudio)?;
    let mut sa_open = TrackOpen::derive(key_b64, caller, Track::ScreenAudio)?;
    let mut sa_enc = codec::Encoder::audio_stereo_cbr(SAMPLE_RATE, SCREEN_AUDIO_BITRATE)
        .map_err(ClientError::Crypto)?;
    // Decodes the peer's shared audio and conceals what the network lost on the way.
    let mut sa_rx = sharerx::ShareAudioRx::new()?;

    let sink = Arc::new(std::sync::Mutex::new(sink));

    // Video tracks may stream only when: peer is in the room, peer speaks v2, and the
    // relay admits video-sized frames.
    let video_active = Arc::new(AtomicBool::new(false));
    let kf_camera = Arc::new(AtomicBool::new(false));
    let kf_screen = Arc::new(AtomicBool::new(false));

    // ── Reliable-send task: everything that must arrive intact (video cells, control
    //    cells) goes out from here and nowhere else.
    //
    //    This is the one structural rule that keeps a screen share from wrecking the
    //    call. A reliable send waits — for congestion control, for a retransmit, for a
    //    free QUIC stream — and while the session loop below was the thing doing that
    //    waiting, it was simultaneously failing to capture voice, send voice, and decode
    //    the peer's voice, because a `select!` arm parked in an `await` blocks every other
    //    arm. Voice, screen audio and video all went choppy together the moment anyone
    //    shared a screen, and no amount of making the *encoder* faster could fix it: the
    //    stall was on the wire, not in the codec. Here, that wait costs only video.
    //
    //    Control cells are polled ahead of video (`biased`): a keyframe request the peer
    //    is waiting on must not sit behind a queued frame, and it is 1 KB against tens. ──
    let (cells_tx, mut cells_rx) = tokio::sync::mpsc::channel::<Outbound>(8);
    let (ctrl_tx, mut ctrl_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<Vec<u8>>>();
    // Each cell as it goes onto the wire: `(track, sequence, when)`. The controller
    // times frames from when they actually left, not from when they were queued.
    let (out_tx, mut out_rx) =
        tokio::sync::mpsc::unbounded_channel::<(usize, u64, std::time::Instant)>();
    let pacing = Arc::new(Pacing::default());
    let send_task = {
        let cells = media.cell_sender();
        let mut stop = stop.clone();
        let pacing = pacing.clone();
        tokio::spawn(async move {
            let mut pacer = uplink::Pacer::new(std::time::Instant::now());
            // Time spent inside transport sends since `since`.
            let mut blocked = (std::time::Instant::now(), std::time::Duration::ZERO);
            'send: loop {
                tokio::select! {
                    biased;
                    _ = stop.changed() => break,
                    Some(group) = ctrl_rx.recv() => {
                        if cells.send_cells(group).await.is_err() {
                            break;
                        }
                    }
                    Some(out) = cells_rx.recv() => {
                        // What the transport refused a while ago says nothing about
                        // what it will take now: a figure left over from the last busy
                        // stretch is not carried into this one.
                        if blocked.0.elapsed() >= std::time::Duration::from_secs(1) {
                            blocked = (std::time::Instant::now(), std::time::Duration::ZERO);
                            pacing.blocked.store(0, Ordering::Relaxed);
                        }
                        // A hold applies between frames, never inside one: a frame
                        // that has begun is finished, or the part that did leave could
                        // never be shown — or, on a transport that delivers frames
                        // whole, even acknowledged.
                        while pacing.hold.load(Ordering::Relaxed) {
                            tokio::select! {
                                biased;
                                _ = stop.changed() => break 'send,
                                Some(group) = ctrl_rx.recv() => {
                                    if cells.send_cells(group).await.is_err() {
                                        break 'send;
                                    }
                                }
                                _ = tokio::time::sleep(std::time::Duration::from_millis(5)) => {}
                            }
                        }
                        let mut group = cells.group(pacing.split.load(Ordering::Relaxed));
                        let mut left: usize = out.cells.iter().map(Vec::len).sum();
                        for (i, cell) in out.cells.into_iter().enumerate() {
                            // Abandoned since it was queued, or its track switched off:
                            // the rest of it is not sent. What already left is a frame
                            // the far end will never complete, and it knows that from
                            // the gap in the sequence.
                            if pacing.abandon.load(Ordering::Relaxed) != out.generation
                                || pacing.shares[out.slot].load(Ordering::Relaxed) != out.share
                            {
                                pacing.backlog.fetch_sub(left, Ordering::Relaxed);
                                break;
                            }
                            // One cell, at the moment the pace allows it. Written all
                            // at once a frame would sit in a buffer between here and
                            // the far end as one block, and every voice frame due while
                            // it drained would be behind the whole of it. This way what
                            // waits, waits here — and control cells, which are polled
                            // in the gaps, never wait behind a frame they are not part
                            // of.
                            let len = cell.len();
                            let due = pacer.book(
                                len,
                                pacing.pace.load(Ordering::Relaxed),
                                std::time::Instant::now(),
                            );
                            while std::time::Instant::now() < due {
                                tokio::select! {
                                    biased;
                                    _ = stop.changed() => break 'send,
                                    Some(group) = ctrl_rx.recv() => {
                                        if cells.send_cells(group).await.is_err() {
                                            break 'send;
                                        }
                                    }
                                    _ = tokio::time::sleep_until(due.into()) => {}
                                }
                            }
                            let began = std::time::Instant::now();
                            if group.cell(cell).await.is_err() {
                                break 'send; // connection gone; the session loop sees it too
                            }
                            let done = std::time::Instant::now();
                            blocked.1 += done.duration_since(began);
                            let window = done.duration_since(blocked.0);
                            if window >= std::time::Duration::from_millis(500) {
                                let share = blocked.1.as_secs_f32() / window.as_secs_f32();
                                pacing
                                    .blocked
                                    .store((share.min(1.0) * 1000.0) as u32, Ordering::Relaxed);
                                blocked = (done, std::time::Duration::ZERO);
                            }
                            pacing.backlog.fetch_sub(len, Ordering::Relaxed);
                            left -= len;
                            let _ = out_tx.send((out.slot, out.first + i as u64, done));
                        }
                        group.finish();
                    }
                    else => break,
                }
            }
        })
    };

    // What the peer tells us about our outbound video, shared with the encode task.
    let feedback = Arc::new(std::sync::Mutex::new(Feedback::default()));
    // Capture times are stamped against this, so they run on across a track being
    // switched off and on again and the receiver's playout never sees them restart.
    // The reports this end sends are timed against it too.
    let session_epoch = std::time::Instant::now();
    // The share's own sound is given up while the link is too small for it — the
    // encode task's verdict (see [`uplink::Path::shed_audio`]), read by the tick.
    let audio_shed = Arc::new(AtomicBool::new(false));

    // ── Encode task: camera + screen → sealed cells. Skips (never queues) frames when
    //    the path is not ready for more; skipping happens *before* encoding so the
    //    peer's reference chain stays intact. See [`uplink`] for what "ready" means and
    //    why it is the whole of keeping a share live. ──
    let encode_task = {
        let seal_cam = TrackSeal::derive(key_b64, caller, Track::Camera)?;
        let seal_scr = TrackSeal::derive(key_b64, caller, Track::Screen)?;
        let toggles = toggles.clone();
        let video_active = video_active.clone();
        let (kf_camera, kf_screen) = (kf_camera.clone(), kf_screen.clone());
        let feedback = feedback.clone();
        let pacing = pacing.clone();
        let audio_shed = audio_shed.clone();
        let mut stop = stop.clone();
        tokio::spawn(async move {
            struct Leg<V: VideoSource> {
                source: V,
                seal: TrackSeal,
                content: video::Content,
                /// Index into the controller's tracks ([`peer_slot`]).
                slot: usize,
                on: Arc<AtomicBool>,
                kf: Arc<AtomicBool>,
                /// Destroyed on the codec thread, wherever it is let go (see [`offload::Owned`]).
                enc: Option<offload::Owned<Box<dyn video::H264Encode>>>,
                /// Where a replacement comes from; see [`EncoderFactory`].
                make: EncoderFactory,
                /// Size of the last frame the encoder was given. An encoder's first
                /// frame at a size is its *opening* keyframe — coded at a fixed
                /// quality, so its cost depends on the picture and not on the bitrate
                /// — and that is the number the controller wants when it weighs a
                /// change of resolution.
                dims: Option<(usize, usize)>,
                /// The bitrate and frame rate the live encoder was last told to aim for,
                /// and — for an encoder that restarts to change rate — since when the
                /// controller has wanted a different one of its few.
                applied: Option<(u32, f32)>,
                band_since: Option<std::time::Instant>,
                /// The freshest captured frame not yet encoded. Capture is polled even
                /// while nothing may be sent — that is what keeps the capture thread
                /// (and the self-view) alive through a long hold — and when sending
                /// resumes, this is the frame worth sending: the newest, not the one
                /// that happened to be waiting.
                latest: Option<video::Frame>,
                /// Whether the track was on at the last look, and since when.
                was_on: bool,
                on_since: Option<std::time::Instant>,
                /// Smoothed encode cost, seconds per frame.
                cost: f32,
                /// Whether that cost leaves room for the screen's rungs at thirty frames a
                /// second (see [`Leg::govern`]).
                keeps_up: bool,
                /// Earliest the next frame may be encoded — the governor's throttle.
                next_at: Option<std::time::Instant>,
                /// Index into [`SCREEN_WIDTHS`] the CPU governor has settled on; when
                /// it last moved, whether that was up, and how long it must now stay.
                level: usize,
                level_moved: Option<(std::time::Instant, bool)>,
                level_rest: std::time::Duration,
                /// Extra steps down that ladder forced by a frame too large to send.
                shrink: usize,
                width: Option<Arc<AtomicU32>>,
                /// When the capture was last asked for a different width.
                resized: Option<std::time::Instant>,
                /// Frame interval this leg is nominally aiming for (the rung's).
                interval: std::time::Duration,
                /// Since when the next frame has been the source's to produce — the
                /// last one sent, or the last time the controller would not have let
                /// one go. What a frame on trial is padded over: see `pad`.
                pad_from: Option<std::time::Instant>,
                epoch: std::time::Instant,
                last_key: Option<std::time::Instant>,
                /// Since the last report: frames sent, bytes sent, frames held back, and new
                /// frames the source handed over.
                tally: (u32, u64, u32, u32),
                /// The screen's quantiser, read from what its encoder writes (one reader
                /// per encoder: the parameter sets are that encoder's), and what the last
                /// frame sent was coded at. `None` for the camera, which is not sized.
                quantiser: Option<qp::SliceQp>,
                last_qp: Option<u8>,
                /// The last screen frame sent, kept to be sent again while the picture
                /// is not moving (see [`Leg::refine_due`]); when the source last handed
                /// over a new one; how many times since then it has been sent again; and
                /// whether the frame waiting to be encoded is one of those.
                last_sent: Option<video::Frame>,
                fresh_at: Option<std::time::Instant>,
                refined: u32,
                refining: bool,
                /// How this share's size is being chosen, as last announced.
                announced: Option<bool>,
                /// Where this session's account is kept.
                stats: VideoStats,
            }

            /// How long the governor leaves a resolution alone after giving it back.
            const LEVEL_REST: std::time::Duration = std::time::Duration::from_secs(10);
            /// How long the rung must stay in another band before an encoder that
            /// restarts to change rate is restarted for it. See [`Leg::rate`].
            const BAND_SETTLE: std::time::Duration = std::time::Duration::from_millis(1000);
            /// A still picture is sent again (see [`Leg::refine_due`]) once the source has
            /// handed over nothing new for this long, or three frame intervals if longer —
            /// longer than a capture capped under the rung's frame rate leaves between
            /// two frames (Android's, at about ten a second);
            const REFINE_AFTER: std::time::Duration = std::time::Duration::from_millis(300);
            /// ... until the last one sent was coded at this or finer ...
            const REFINE_QP: u8 = 24;
            /// ... or it has been sent again for this long, at the rung's frame rate: an
            /// encoder whose quantiser never comes down is not given the same picture for
            /// ever. Generous on purpose. A still game menu at 1920 wide takes about 60 kB in
            /// all to reach the floor quantiser (measured), and the bottom rung gives a
            /// frame 3.5 kB of it: seventeen frames, three seconds at six a second. This is
            /// four — twenty-four frames there, eighty at twenty a second — and a capture
            /// that grabs at a steady rate (X11) hands the encoder the same picture at the
            /// rung's rate for as long as it stays still, so this is never more than that
            /// has always carried.
            const REFINE_FOR: std::time::Duration = std::time::Duration::from_secs(4);
            /// The encode task looks for work every 10 ms. A frame due within half of that
            /// is taken at this look rather than the next: waited for, every frame would
            /// lose a look's worth of its interval, and a 20 fps rung sends 16.7.
            const EARLY: std::time::Duration = std::time::Duration::from_millis(5);
            /// The capture is asked for the rung's frame rate, but never fewer than this a
            /// second: grabbed at the bottom rung's six, a frame would be up to a sixth of
            /// a second old before it was even encoded — on the link that is already the
            /// slowest. Four grabs a second more is next to nothing.
            const CAPTURE_LEAST: f32 = 10.0;

            /// A frame's size as the capture is asked for it and the screen's sizing reckons
            /// it: its longer side. (Its width, for a landscape screen; for a portrait one,
            /// read as width, 540 asked 960 looks like a source that does not fill what is
            /// allowed, and is never grown.)
            fn long_side(frame: &video::Frame) -> u32 {
                frame.width.max(frame.height) as u32
            }

            async fn pump<V: VideoSource>(
                leg: &mut Leg<V>,
                path: &mut uplink::Path,
                pacing: &Pacing,
                tx: &tokio::sync::mpsc::Sender<Outbound>,
                undecided: bool,
                codec: &offload::Offload,
            ) {
                let now = std::time::Instant::now();
                let on = leg.on.load(Ordering::Relaxed);
                if on != leg.was_on {
                    leg.was_on = on;
                    leg.on_since = on.then_some(now);
                    // Off: whatever was in flight will never be shown, and whatever is
                    // still waiting to leave is not sent. What was learned about the
                    // link is kept, for the next share on this call.
                    if !on {
                        pacing.shares[leg.slot].fetch_add(1, Ordering::Relaxed);
                    }
                    path.track(leg.slot, on, now);
                }
                if !on {
                    leg.enc = None; // off→on later restarts with a fresh keyframe
                    leg.dims = None;
                    leg.applied = None;
                    leg.band_since = None;
                    leg.latest = None;
                    leg.next_at = None;
                    leg.pad_from = None;
                    leg.cost = 0.0;
                    leg.keeps_up = true;
                    leg.last_qp = None;
                    leg.last_sent = None;
                    leg.fresh_at = None;
                    leg.refined = 0;
                    leg.refining = false;
                    leg.announced = None;
                    return;
                }
                if let Some(frame) = leg.source.frame() {
                    leg.latest = Some(frame);
                    leg.fresh_at = Some(now);
                    leg.refined = 0;
                    leg.refining = false;
                    leg.tally.3 += 1;
                    path.fresh(leg.slot, now);
                } else if leg.refine_due(path, now) {
                    leg.latest = leg.last_sent.take();
                    leg.refining = true;
                }
                leg.follow(path);

                // Whether the peer reports is still being asked: wait a moment for the
                // answer rather than open blind.
                let asked = leg
                    .on_since
                    .is_some_and(|at| now.duration_since(at) < PROBE_HOLD);
                if !path.steered() && undecided && asked {
                    leg.pad_from = Some(now);
                    return;
                }
                if tx.capacity() == 0 {
                    leg.pad_from = Some(now);
                    return; // the send task itself is behind: drop before encoding
                }
                if !path.may_send(leg.slot, pacing.backlog.load(Ordering::Relaxed), now) {
                    leg.pad_from = Some(now);
                    // Counted once per frame that was actually ready to go, not once
                    // per 10 ms look.
                    if leg.latest.is_some() && leg.next_at.is_none_or(|t| now >= t) {
                        leg.tally.2 += 1;
                        leg.next_at = Some(now + leg.interval);
                    }
                    return;
                }
                // A steered leg keeps the rung's frame rate: a frame is taken at the look
                // it falls due in (`EARLY`), and the next is due an interval after this
                // one was *due* — not after whenever it happened to be looked at and
                // encoded, or the rate would be the rung's less the encode and a look's
                // worth of rounding, every frame (measured: 16.7 a second at a 20 fps
                // rung, 14 with a 1080p software encode). A frame later than an interval
                // is not caught up on: the next is an interval from now.
                //
                // A leg nobody steers keeps the schedule it always had — the next frame an
                // interval after this one was *encoded*, waited for to the look — and so
                // sends what it always sent. The encoder budgets each frame at the
                // bitrate over the frame rate, so frames a second are bits a second, and
                // nothing paces or gates an unsteered leg: the 16.7 frames a second of
                // that schedule are 2.4 Mb/s at the 3 Mb/s rung, the true 20 would be
                // 3.0, poured into a link nobody is measuring.
                let steered = path.steered();
                let early = if steered {
                    EARLY
                } else {
                    std::time::Duration::ZERO
                };
                if leg.next_at.is_some_and(|t| now + early < t) {
                    return; // the frame rate, or the governor, is holding this leg back
                }
                let due = steered.then(|| {
                    leg.next_at
                        .filter(|t| now.saturating_duration_since(*t) < leg.interval)
                        .unwrap_or(now)
                });
                // A frame captured before the capture was told its new, smaller size is
                // not the frame to send: it would be encoded at the old size — a
                // keyframe several times the one that was budgeted for. The capture
                // follows within a frame or two; if it has not in half a second it is a
                // source that does not resize, and gets sent as it is. (The size asked
                // for bounds a screen's *longer* side — `media_shell::scaled_size` — so a
                // portrait one is measured the same way.)
                if leg.latest.as_ref().is_some_and(|frame| {
                    leg.width.is_some()
                        && long_side(frame) > leg.capture_width(path)
                        && leg.resized.is_some_and(|at| {
                            now.duration_since(at) < std::time::Duration::from_millis(500)
                        })
                }) {
                    leg.latest = None;
                    return;
                }
                let Some(frame) = leg.latest.take() else {
                    return;
                };
                let fresh = leg.enc.is_none();
                if fresh {
                    // Opening one can take a hardware encoder a tenth of a second.
                    let (make, content, home) = (leg.make.clone(), leg.content, codec.home());
                    leg.enc = codec.run(move || make(content).map(|e| home.own(e))).await;
                    leg.applied = None;
                    if leg.width.is_some() {
                        leg.quantiser = Some(qp::SliceQp::new());
                    }
                }
                let coarse = leg.enc.as_ref().is_some_and(|e| e.rate_change_restarts());
                let rate = leg.rate(path, coarse, now);
                let Some(mut enc) = leg.enc.take() else {
                    return;
                };
                let retargeted = leg.applied != Some(rate);
                if retargeted {
                    leg.applied = Some(rate);
                }
                let dims = (frame.width, frame.height);
                let opening = fresh || leg.dims != Some(dims);
                leg.dims = Some(dims);
                // This frame is the first through an encoder that is starting up: new,
                // or about to restart itself for a new size or a new rate.
                let starting = opening || (retargeted && coarse);
                // The peer asked; or the controller wrote off frames the peer's decoder
                // may have needed; or nobody reports on this track and it is time. All
                // are consumed, so `|` not `||`.
                let blind = !path.steered()
                    && leg
                        .last_key
                        .is_none_or(|at| now.duration_since(at) >= BLIND_KEYFRAME_EVERY);
                let keyframe =
                    leg.kf.swap(false, Ordering::Relaxed) | path.take_resync(leg.slot) | blind;
                let captured = leg.epoch.elapsed().as_millis() as u32;
                // The encoder's own work — the new rate (a restart, for a hardware one), the
                // keyframe, the frame — on the codec thread, in the order it always had.
                // What the governor is given is the encode, timed there.
                let (enc, frame, encoded, took) = codec
                    .run(move || {
                        if retargeted {
                            enc.set_rate(rate.0, rate.1);
                        }
                        if keyframe {
                            enc.force_keyframe();
                        }
                        let started = std::time::Instant::now();
                        let encoded = enc.encode(&frame);
                        (enc, frame, encoded, started.elapsed())
                    })
                    .await;
                leg.enc = Some(enc);
                let encoded = match encoded {
                    Ok(e) if !e.is_empty() => e,
                    Ok(_) => return, // rate controller skipped the frame
                    Err(_) => {
                        leg.enc = None; // encoder wedged — rebuild on the next frame
                        return;
                    }
                };
                // (Unsteered: from now, after the encode, as it always was.)
                let due = due.unwrap_or_else(std::time::Instant::now);
                leg.govern(took, starting, path, due);
                let mut stamped = stamp::attach(captured, &encoded);
                // A rung on trial has to be *sent* to be tried, and a screen that is not
                // moving sends next to nothing at any rung: see `pad`. Each frame is
                // brought up to what the rung sends in the time the frame stands for:
                // the rung's own interval — or, from a source that hands frames over
                // more slowly than the rung would send them (a capture capped at ten a
                // second under a rung of twenty; one that only produces a frame when
                // something changed), however long it took over this one. Reckoned by
                // the interval alone, such a source carries half the rung or less, and
                // a trial of it can neither pass nor fail. (Up to four intervals: a
                // frame a second is not a rung being sent, however large the frame.)
                let trying = path.padding(leg.slot);
                if trying > 0 {
                    let stands_for = leg
                        .pad_from
                        .map_or(leg.interval, |at| now.duration_since(at))
                        .clamp(leg.interval, leg.interval * 4);
                    let frame = trying as f32 / 8.0 * stands_for.as_secs_f32();
                    pad::pad(&mut stamped, (frame as usize).min(MAX_MEDIA_MESSAGE / 4));
                }
                leg.pad_from = Some(now);
                if stamped.len() > MAX_MEDIA_MESSAGE {
                    // Too large for the far end to accept, at any speed: a picture
                    // this dense has to be a smaller picture. The frame is gone and
                    // the encoder believes it was sent, so the encoder goes too.
                    leg.shrink = (leg.shrink + 1).min(SCREEN_WIDTHS.len() - 1);
                    leg.enc = None;
                    leg.follow(path);
                    return;
                }
                let key = stamp::is_keyframe(&encoded);
                if key {
                    leg.last_key = Some(now);
                }
                // On a steered track, cells the link takes about one voice interval to
                // carry, so nothing waits long behind one; otherwise full-size, as ever.
                let cell = match path.pace(now) {
                    0 => MAX_CELL_PLAINTEXT,
                    pace => ((pace as usize / 8 / 50 / CELL_QUANTUM).max(1) * CELL_QUANTUM)
                        .min(MAX_CELL_PLAINTEXT),
                };
                let first = leg.seal.next_seq();
                let Ok(cells) = leg.seal.seal_cells_sized(&stamped, cell) else {
                    return;
                };
                let bytes: usize = cells.iter().map(Vec::len).sum();
                let last = leg.seal.next_seq().saturating_sub(1);
                pacing.backlog.fetch_add(bytes, Ordering::Relaxed);
                let out = Outbound {
                    slot: leg.slot,
                    first,
                    cells,
                    generation: pacing.abandon.load(Ordering::Relaxed),
                    share: pacing.shares[leg.slot].load(Ordering::Relaxed),
                };
                if tx.try_send(out).is_err() {
                    // Sealed and not sent: the peer will see a gap in the sequence and
                    // a frame that refers to one it never got.
                    pacing.backlog.fetch_sub(bytes, Ordering::Relaxed);
                    leg.kf.store(true, Ordering::Relaxed);
                    return;
                }
                leg.tally.0 += 1;
                leg.tally.1 += bytes as u64;
                path.queued(
                    leg.slot,
                    (first, last),
                    bytes as u32,
                    (opening && key).then_some(long_side(&frame)),
                    std::time::Instant::now(),
                );
                if let Some(reader) = leg.quantiser.as_mut() {
                    let qp = reader.read(&encoded);
                    path.coded(
                        uplink::Coded {
                            width: long_side(&frame),
                            qp,
                            key,
                            opening: starting,
                            refine: leg.refining,
                        },
                        std::time::Instant::now(),
                    );
                    leg.last_qp = qp;
                    leg.refined += u32::from(std::mem::take(&mut leg.refining));
                    leg.last_sent = Some(frame);
                    leg.announce(path);
                }
            }

            impl<V: VideoSource> Leg<V> {
                /// Keep the encoder inside its share of the machine.
                ///
                /// Software H.264 on a full-resolution screen can cost more than the
                /// frame interval it is trying to hit, and when it does, the thing that
                /// breaks first is not the video — it is the 20 ms voice tick, which now
                /// has to fight the encoder for a core. That is the "their voice broke up
                /// while I was sharing" report, and it is a scheduling problem, not a
                /// bandwidth one: the fix is to spend less CPU, not fewer bits.
                ///
                /// So measure what a frame actually costs and hold the leg to
                /// [`ENCODE_BUDGET`] of one core, first by pacing frames further apart,
                /// and — because cost is roughly linear in pixels — by stepping the
                /// capture down through [`SCREEN_WIDTHS`] when pacing alone is not
                /// enough. Both recover when the load does, but resolution only after
                /// a rest: every change of size costs a keyframe, and a screen that
                /// alternates between busy and still would otherwise pay one each way,
                /// every few seconds, for as long as it did.
                ///
                /// The *network's* limit is a separate thing with a separate owner
                /// ([`uplink`]); the two meet in [`Leg::capture_width`], which gives the
                /// capture the smaller of what the CPU and the link will each stand.
                ///
                /// What is measured must be the machine, and two things that are not
                /// look just like it. An encoder starting up — new, or restarted for a
                /// new size or rate — takes a hundred milliseconds or more over its
                /// first frame on a hardware backend whose every other frame takes
                /// one: `starting` frames are not counted at all. And any single frame
                /// can be slow for reasons that are nobody's fault (the scheduler, a
                /// driver), so one sample moves the estimate only so far; a machine
                /// that really is slow says so on every frame, and is believed within
                /// half a dozen. Counted as they came, one restart read as a machine
                /// three sizes too slow, and — the encoder being restarted for each
                /// new size — went on reading that way.
                fn govern(
                    &mut self,
                    took: std::time::Duration,
                    starting: bool,
                    path: &mut uplink::Path,
                    due: std::time::Instant,
                ) {
                    let nominal = self.interval.as_secs_f32();
                    let now = std::time::Instant::now();
                    if starting {
                        let paced = (self.cost / ENCODE_BUDGET).max(nominal);
                        self.next_at = Some(due + std::time::Duration::from_secs_f32(paced));
                        return;
                    }
                    let took = took.as_secs_f32().min(self.cost * 2.0 + 0.004);
                    // Fast to rise, slow to fall: react to a machine getting busy within
                    // a few frames, give back resolution only once it has really eased.
                    self.cost = if took > self.cost {
                        0.5 * self.cost + 0.5 * took
                    } else {
                        0.95 * self.cost + 0.05 * took
                    };
                    let paced = (self.cost / ENCODE_BUDGET).max(nominal);
                    self.next_at = Some(due + std::time::Duration::from_secs_f32(paced));
                    // The rungs at thirty frames a second are only for an encoder that can
                    // take that many within its budget at this size — thirty a second to be
                    // offered them, twenty to keep them: the gap is what keeps a machine
                    // near the line from being offered them and losing them by turns (seen
                    // at 24/20, 1440 wide, a second each way). One that cannot stays at the
                    // rungs it always had, so that a rung at thirty — more bits a frame,
                    // and more frames — is never what costs it a size.
                    self.keeps_up =
                        self.cost <= ENCODE_BUDGET / if self.keeps_up { 20.0 } else { 30.0 };
                    path.encoder_keeps_up(self.slot, self.keeps_up);

                    if self.width.is_none() {
                        return; // camera: VGA-ish, never the problem — pacing is enough
                    }
                    let before = self.capture_width(path);
                    let rested = self
                        .level_moved
                        .is_none_or(|(at, _)| now.duration_since(at) >= self.level_rest);
                    // What the size is judged against: the rung's interval — but never one
                    // shorter than twenty frames a second's. A rung at thirty is for motion,
                    // and on a machine that cannot encode thirty of this size the frame rate
                    // is what gives: it is paced down to twenty (above) before any size is
                    // given up, and the size is given up — or taken back — exactly where a
                    // twenty-frame rung would have it. The complaint was resolution; the
                    // rungs at thirty cannot make a picture smaller than it was.
                    let sizing = nominal.max(1.0 / video::SCREEN_MAX_FPS);
                    // Pacing is already at half rate and still over budget: fewer pixels.
                    if paced > sizing * 1.8 && self.level + 1 < SCREEN_WIDTHS.len() {
                        // Straight back down from a size just given back: this machine
                        // cannot hold it for now. Be slower to offer it again.
                        self.level_rest = match self.level_moved {
                            Some((at, true))
                                if now.duration_since(at) < std::time::Duration::from_secs(5) =>
                            {
                                (self.level_rest * 2).min(LEVEL_REST * 8)
                            }
                            _ => self.level_rest,
                        };
                        self.level += 1;
                        self.level_moved = Some((now, false));
                    } else if paced < sizing * 1.05 && self.level > 0 && self.cost > 0.0 && rested {
                        self.level -= 1;
                        self.level_moved = Some((now, true));
                    } else {
                        return;
                    }
                    self.follow(path);
                    // The next frame arrives at a new size; the encoder reinitialises
                    // and emits a keyframe on its own, but drop it so the change is
                    // clean — if the size the capture is asked for changed at all.
                    if self.capture_width(path) != before {
                        self.enc = None;
                        self.applied = None;
                    }
                }

                /// The bitrate and frame rate to ask of the encoder now.
                ///
                /// The rung's — for an encoder that can change its aim as it goes. One
                /// that restarts to do it (`coarse`) pays a stall and a keyframe each
                /// time, and a controller that finds its way by trying a rung and
                /// stepping back would have it restarting every few seconds: a picture
                /// that hitches at exactly the moments the link is being asked for
                /// more. So such an encoder is given the *band* the rung is in — one of
                /// three operating points ([`uplink::Path::band`]), each within half
                /// again of every rung it stands for — and moved only when the rung has
                /// stayed in another band for [`BAND_SETTLE`]. Between the two, the
                /// pacer does what it does anyway: what the link will not take is not
                /// encoded.
                fn rate(
                    &mut self,
                    path: &uplink::Path,
                    coarse: bool,
                    now: std::time::Instant,
                ) -> (u32, f32) {
                    if !coarse {
                        let rung = path.rung(self.slot);
                        return (rung.bitrate, rung.fps);
                    }
                    let band = path.band(self.slot);
                    let wanted = (band.bitrate, band.fps);
                    match self.applied {
                        Some(applied) if applied != wanted => {
                            let since = *self.band_since.get_or_insert(now);
                            if now.duration_since(since) < BAND_SETTLE {
                                return applied;
                            }
                        }
                        _ => {}
                    }
                    self.band_since = None;
                    wanted
                }

                /// Should the last frame be sent again?
                ///
                /// A capture that hands over a frame only when something on the screen
                /// changed (a Windows monitor; Android) hands over nothing once it stops
                /// changing — and the last frame sent may have been coded coarse, the
                /// moment of a window opening or a page turning, when the encoder had a
                /// whole new picture to fit into one frame's bits. A capture that grabs
                /// at a steady rate (X11) gives the encoder the same picture again and
                /// again, and it refines it to sharp within a second; this one never
                /// would, and the far end would look at the blur until the next change.
                /// So the same picture is given to the encoder again, at the rung's frame
                /// rate, through the same gate and pacer as any frame — never while the
                /// link is held — until the encoder's quantiser says it is sharp
                /// ([`REFINE_QP`]), and not once anything new comes in. And while the
                /// size is waiting on the quantiser (`uplink::Why::Measuring`): a picture
                /// that went sharp in three frames has not said enough for the size to be
                /// chosen by (`uplink::quant` believes a size after eight), and without
                /// those frames a still picture on this kind of capture could never earn a
                /// larger one. Never for longer than [`REFINE_FOR`]. (Only on a steered
                /// share whose quantiser can be read: one to a peer that does not report
                /// goes out as it always did.)
                fn refine_due(&self, path: &uplink::Path, now: std::time::Instant) -> bool {
                    // Coarse by the last frame, or by the smoothed quantiser the size is
                    // chosen by: an encoder that has just paid off a large keyframe codes a
                    // few frames at 40 and more before one comes out sharp, and a picture
                    // left there would be judged by those for good — no larger size is
                    // ever earned by a smoothed 32 (measured, a page appearing on a 2
                    // Mbit/s link).
                    let coarse = self.last_qp.is_some_and(|qp| qp > REFINE_QP)
                        || path.qp().is_some_and(|qp| qp > f64::from(REFINE_QP));
                    let measuring =
                        self.last_qp.is_some() && path.width_why() == uplink::Why::Measuring;
                    let most = REFINE_FOR.as_secs_f32() * path.rung(self.slot).fps;
                    self.quantiser.is_some()
                        && path.steered()
                        && self.latest.is_none()
                        && self.last_sent.is_some()
                        && self.enc.is_some()
                        && (self.refined as f32) < most
                        && (coarse || measuring)
                        && self.fresh_at.is_some_and(|at| {
                            now.duration_since(at) >= REFINE_AFTER.max(self.interval * 3)
                        })
                }

                /// Say, once a share, how its size is being chosen: by the encoder's
                /// quantiser, or — if what this encoder writes cannot be read — by the
                /// link's rung, as before there was a quantiser to read.
                fn announce(&mut self, path: &uplink::Path) {
                    let Some(by_qp) = path.sized_by_qp() else {
                        return;
                    };
                    if self.announced.replace(by_qp) == Some(by_qp) {
                        return;
                    }
                    let note = if by_qp {
                        "screen share: sized by the encoder's quantiser".to_string()
                    } else {
                        "screen share: the encoder's quantiser cannot be read from what it \
                         writes — sized by the link's rung"
                            .to_string()
                    };
                    self.stats.note(note);
                }

                /// The width the capture should produce: the narrowest of what the CPU
                /// governor, the link, and the far end's frame-size limit each allow.
                fn capture_width(&self, path: &uplink::Path) -> u32 {
                    let cpu =
                        SCREEN_WIDTHS[(self.level + self.shrink).min(SCREEN_WIDTHS.len() - 1)];
                    match path.width() {
                        0 => cpu,
                        link => cpu.min(link),
                    }
                }

                /// Take the controller's current rung as this leg's frame rate, and its
                /// width — and the frame rate it wants handed over (`uplink::Path::cadence`)
                /// — as the capture's. The bitrate is applied where the encoder is in hand.
                fn follow(&mut self, path: &uplink::Path) {
                    self.interval =
                        std::time::Duration::from_secs_f32(1.0 / path.rung(self.slot).fps);
                    if let Some(ask) = self.width.as_ref() {
                        // No encoder reset here: a frame of the new size reaching the
                        // encoder is what restarts it, and until one does there is
                        // nothing to restart *for* — dropping the encoder now would
                        // spend a keyframe on the old size and another on the new.
                        let wanted = self.capture_width(path);
                        let word = CaptureAsk {
                            width: wanted,
                            fps: path.cadence(self.slot).max(CAPTURE_LEAST).round() as u32,
                        }
                        .pack();
                        let was = CaptureAsk::unpack(ask.swap(word, Ordering::Relaxed));
                        if was.width != wanted {
                            self.resized = Some(std::time::Instant::now());
                        }
                    }
                }

                /// This leg's one-line account since the last one.
                fn account(&mut self, path: &uplink::Path, pacing: &Pacing, secs: f32) -> String {
                    let now = std::time::Instant::now();
                    let (frames, bytes, held, handed) = std::mem::take(&mut self.tally);
                    let rung = path.rung(self.slot);
                    // Every limit, so a small picture says whose doing it is — and the
                    // encoder's quantiser, which is what decides it when it can be read.
                    let size = match self.width {
                        None => "source size".to_string(),
                        Some(_) => {
                            let machine = SCREEN_WIDTHS
                                [(self.level + self.shrink).min(SCREEN_WIDTHS.len() - 1)];
                            let why = if machine < path.width() {
                                "this machine"
                            } else {
                                path.width_why().as_str()
                            };
                            format!(
                                "{}px for {why} (allowed {}, this machine {}; encoder QP {}, {})",
                                self.capture_width(path),
                                path.width(),
                                machine,
                                path.qp()
                                    .map_or("unread".to_string(), |qp| format!("{qp:.0}")),
                                match path.sized_by_qp() {
                                    Some(true) => "sized by QP",
                                    Some(false) => "QP unreadable, sized by rung",
                                    None => "no frame yet",
                                },
                            )
                        }
                    };
                    let steering = if !path.steered() {
                        "unsteered (adaptive video is off, or the peer does not report on video)"
                            .to_string()
                    } else {
                        format!(
                            "steered — link shown to carry {:.0} kbit/s{}, paced at {} kbit/s, \
                             voice {} late (path's own {} ms){}",
                            path.verified() / 1000.0,
                            path.limit(now)
                                .map_or(String::new(), |l| format!(" (ceiling {:.0})", l / 1000.0)),
                            path.pace(now) / 1000,
                            path.late(now).map_or("unreported".to_string(), |d| format!(
                                "{} ms",
                                d.as_millis()
                            )),
                            path.quiet().as_millis(),
                            if path.holding() { ", holding" } else { "" },
                        )
                    };
                    format!(
                        "{} uplink: {steering}; rung {} ({} kbit/s, {size}, {:.0} fps); last \
                         {secs:.1} s: {handed} new from the source (asked for {:.0}/s), {frames} \
                         frames / {} kbit sent, {held} held back, {} kB waiting to leave, \
                         transport busy {} %",
                        match self.content {
                            video::Content::Camera => "camera",
                            video::Content::Screen => "screen",
                        },
                        path.rung_index(self.slot),
                        rung.bitrate / 1000,
                        rung.fps,
                        path.cadence(self.slot).max(CAPTURE_LEAST),
                        bytes * 8 / 1000,
                        pacing.backlog.load(Ordering::Relaxed) / 1000,
                        pacing.blocked.load(Ordering::Relaxed) / 10,
                    )
                }
            }

            let secs = |fps: f32| std::time::Duration::from_secs_f32(1.0 / fps);
            let mut cam = Leg {
                source: camera,
                seal: seal_cam,
                content: video::Content::Camera,
                slot: peer_slot(Track::Camera),
                on: toggles.camera_on,
                kf: kf_camera,
                enc: None,
                make: make.clone(),
                dims: None,
                applied: None,
                band_since: None,
                latest: None,
                was_on: false,
                on_since: None,
                cost: 0.0,
                keeps_up: true,
                next_at: None,
                level: 0,
                level_moved: None,
                level_rest: LEVEL_REST,
                shrink: 0,
                width: None,
                resized: None,
                interval: secs(video::CAMERA_MAX_FPS),
                pad_from: None,
                epoch: session_epoch,
                last_key: None,
                tally: (0, 0, 0, 0),
                quantiser: None,
                last_qp: None,
                last_sent: None,
                fresh_at: None,
                refined: 0,
                refining: false,
                announced: None,
                stats: toggles.video_stats.clone(),
            };
            let mut scr = Leg {
                source: screen,
                seal: seal_scr,
                content: video::Content::Screen,
                slot: peer_slot(Track::Screen),
                on: toggles.screen_on,
                kf: kf_screen,
                enc: None,
                make,
                dims: None,
                applied: None,
                band_since: None,
                latest: None,
                was_on: false,
                on_since: None,
                cost: 0.0,
                keeps_up: true,
                next_at: None,
                level: 0,
                level_moved: None,
                level_rest: LEVEL_REST,
                shrink: 0,
                width: Some(toggles.screen_width.clone()),
                resized: None,
                interval: secs(video::SCREEN_MAX_FPS),
                pad_from: None,
                epoch: session_epoch,
                last_key: None,
                tally: (0, 0, 0, 0),
                quantiser: None,
                last_qp: None,
                last_sent: None,
                fresh_at: None,
                refined: 0,
                refining: false,
                announced: None,
                stats: toggles.video_stats.clone(),
            };
            // One picture of the path for the whole call: the tracks share the link,
            // so they share what is known about it.
            let mut path = uplink::Path::new();
            let stats = toggles.video_stats.clone();
            let (feedback_on, adaptive_on) = (
                toggles.video_feedback.clone(),
                toggles.video_adaptive.clone(),
            );
            let adaptive =
                move || feedback_on.load(Ordering::Relaxed) && adaptive_on.load(Ordering::Relaxed);
            let mut steering = adaptive();
            let mut accounted = std::time::Instant::now();
            // Where the encoders run (see [`offload`]); the thread ends with this task.
            let codec = offload::Offload::spawn("sona-encode");
            let mut tick = tokio::time::interval(std::time::Duration::from_millis(10));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = stop.changed() => break,
                    _ = tick.tick() => {}
                }
                if !video_active.load(Ordering::Relaxed) {
                    cam.enc = None;
                    scr.enc = None;
                    // Nothing is deciding the pace any more: do not leave the send task
                    // holding a frame for a hold nobody will lift.
                    pacing.hold.store(false, Ordering::Relaxed);
                    continue;
                }
                let now = std::time::Instant::now();
                let wanted = adaptive();
                let undecided = match feedback.lock() {
                    Ok(mut fb) => {
                        if !wanted {
                            // "Adaptive video" is off. Whatever the peer has said about
                            // reporting is void — it will be asked afresh if this is
                            // switched back on — and nothing it sends is steered by,
                            // now or for as long as this stays off. (It may well go on
                            // reporting: it cannot know, and does not need to.)
                            fb.peer_reports = false;
                            fb.unanswered = false;
                            fb.rtt = None;
                            fb.reports.clear();
                            if steering {
                                path.unsteer();
                            }
                        }
                        steering = wanted;
                        if fb.peer_reports {
                            path.peer_reports(fb.rtt.take());
                        }
                        if std::mem::take(&mut fb.voice_restarted) {
                            path.voice_restarted(now);
                        }
                        for (report, at) in fb.reports.drain(..) {
                            path.report(&report, at);
                        }
                        // Whether the peer reports is being asked, and has not been
                        // answered either way.
                        !fb.unanswered && wanted
                    }
                    Err(_) => false,
                };
                while let Ok((slot, seq, at)) = out_rx.try_recv() {
                    path.released(slot, seq, at);
                }
                let backlog = pacing.backlog.load(Ordering::Relaxed);
                // What the send task last measured is stale once it has nothing to send.
                let blocked = match backlog {
                    0 => 0.0,
                    _ => pacing.blocked.load(Ordering::Relaxed) as f32 / 1000.0,
                };
                path.tick(backlog, blocked, now);
                if path.should_abandon(backlog, now) {
                    // The link collapsed under what is waiting to leave. Throw it away;
                    // each track starts again from a keyframe once the queue has gone.
                    pacing.abandon.fetch_add(1, Ordering::Relaxed);
                    path.abandoned();
                    cam.kf.store(true, Ordering::Relaxed);
                    scr.kf.store(true, Ordering::Relaxed);
                }
                pacing.pace.store(path.pace(now), Ordering::Relaxed);
                pacing.hold.store(path.holding(), Ordering::Relaxed);
                audio_shed.store(path.shed_audio(), Ordering::Relaxed);

                pump(&mut cam, &mut path, &pacing, &cells_tx, undecided, &codec).await;
                pump(&mut scr, &mut path, &pacing, &cells_tx, undecided, &codec).await;

                let since = now.duration_since(accounted);
                if since >= std::time::Duration::from_secs(1) {
                    accounted = now;
                    let lines = [
                        cam.was_on
                            .then(|| cam.account(&path, &pacing, since.as_secs_f32())),
                        scr.was_on
                            .then(|| scr.account(&path, &pacing, since.as_secs_f32())),
                    ];
                    for (slot, line) in lines.into_iter().enumerate() {
                        if let Some(line) = line {
                            stats.latest(slot, line);
                        }
                    }
                }
            }
        })
    };

    // ── Decode task: sealed video cells → frames → sink. Off the socket task so a
    //    slow decode can't delay voice. Requests a keyframe (rate-limited) on errors,
    //    acknowledges what it opens (so the sender knows what has arrived — see
    //    [`uplink`]), and paces what it shows (see [`playout`]). ──
    let (dec_tx, mut dec_rx) = tokio::sync::mpsc::unbounded_channel::<DecodeMsg>();
    let (kfreq_tx, mut kfreq_rx) = tokio::sync::mpsc::unbounded_channel::<Track>();
    // Every cell the decode task opens: `(track, sequence, when, completes a frame)`.
    let (ack_tx, mut ack_rx) =
        tokio::sync::mpsc::unbounded_channel::<(Track, u64, std::time::Instant, bool)>();
    // Bytes of cells queued for the decode task (see `DECODE_BACKLOG_MAX`).
    let dec_queued = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let decode_task = {
        let dec_queued = dec_queued.clone();
        let mut open_cam = TrackOpen::derive(key_b64, caller, Track::Camera)?;
        let mut open_scr = TrackOpen::derive(key_b64, caller, Track::Screen)?;
        let sink = sink.clone();
        tokio::spawn(async move {
            // Destroyed on the codec thread, wherever they are let go (see `offload::Owned`).
            let mut dec_cam: Option<offload::Owned<video::Decoder>> = None;
            let mut dec_scr: Option<offload::Owned<video::Decoder>> = None;
            let mut last_kfreq: [Option<std::time::Instant>; 2] = [None, None];
            // Decoded frames waiting for their moment, per track ([`peer_slot`] order).
            let mut held: [playout::Dejitter<video::Frame>; 2] =
                [playout::Dejitter::new(), playout::Dejitter::new()];
            const HELD_TRACKS: [Track; 2] = [Track::Camera, Track::Screen];
            // Where the decoders run, and the shell scales and hands over what they made
            // (see [`offload`]); the thread ends with this task.
            let codec = offload::Offload::spawn("sona-decode");
            loop {
                // Show whatever has come due. First, every time round: cells can arrive
                // faster than they are handled, and a frame whose moment has come must
                // not wait behind a queue of cells for frames after it.
                let now = std::time::Instant::now();
                for (slot, track) in HELD_TRACKS.into_iter().enumerate() {
                    if let Some(frame) = held[slot].pop_due(now) {
                        let sink = sink.clone();
                        codec
                            .run(move || {
                                if let Ok(mut s) = sink.lock() {
                                    s.video(track, frame);
                                }
                            })
                            .await;
                    }
                }
                let due = held.iter().filter_map(|h| h.next_due()).min();
                let msg = tokio::select! {
                    msg = dec_rx.recv() => match msg {
                        Some(msg) => msg,
                        None => break,
                    },
                    _ = async {
                        match due {
                            Some(at) => tokio::time::sleep_until(at.into()).await,
                            None => std::future::pending().await,
                        }
                    } => continue,
                };
                // Never decode a backlog. Video decoding is the slowest thing in a call —
                // ~10 ms per 1080p frame in software, 20 of them a second — and this queue
                // was unbounded, so a receiver that could not keep up did not drop frames,
                // it *accumulated* them: every frame decoded was staler than the last and
                // the delay grew without limit for the rest of the call. That is the "his
                // screen is minutes behind and freezing while the audio is fine" report,
                // and it only became visible once the sender got a hardware encoder and
                // started delivering a genuine 20 fps instead of a governed trickle.
                //
                // A live frame is worth decoding and a stale one is worth skipping, so when
                // the queue runs deep the oldest cells go and the newest are kept. Whole
                // frames simply fail to reassemble and the next keyframe recovers the
                // picture — the track's cell reassembler already treats an incomplete frame
                // as nothing at all, so there is no corrupt output to guard against.
                //
                // Only a cell is ever skipped past. `msg` itself being a `Reset` means a
                // track just went off, which is never stale and never dropped — it is the
                // reason a tile hides, and losing it leaves the peer's last frame frozen on
                // screen after they stopped sharing.
                if let DecodeMsg::Cell(wire) = &msg {
                    dec_queued.fetch_sub(wire.len(), Ordering::Relaxed);
                }
                let backlogged = matches!(msg, DecodeMsg::Cell(_))
                    && dec_queued.load(Ordering::Relaxed) > DECODE_BACKLOG_MAX;
                let msg = if backlogged {
                    let mut newest = msg;
                    while dec_queued.load(Ordering::Relaxed) > DECODE_BACKLOG_KEEP {
                        let next = dec_rx.try_recv();
                        if let Ok(DecodeMsg::Cell(wire)) = &next {
                            dec_queued.fetch_sub(wire.len(), Ordering::Relaxed);
                        }
                        match next {
                            // A track going off must not be skipped past: it is the reason
                            // a tile hides, and dropping it leaves the last frame frozen
                            // on screen after the peer stopped sending.
                            Ok(DecodeMsg::Reset(t)) => {
                                held[peer_slot(t)].reset();
                                if let Ok(mut s) = sink.lock() {
                                    s.video_off(t);
                                }
                                match t {
                                    Track::Camera => dec_cam = None,
                                    Track::Screen => dec_scr = None,
                                    _ => {}
                                }
                            }
                            Ok(other) => newest = other,
                            Err(_) => break,
                        }
                    }
                    newest
                } else {
                    msg
                };
                match msg {
                    DecodeMsg::Reset(track) => {
                        match track {
                            Track::Camera => dec_cam = None,
                            Track::Screen => dec_scr = None,
                            _ => {}
                        }
                        // Frames still waiting for their moment belong to a track that
                        // no longer exists; showing one after the tile hid would bring
                        // it back.
                        held[peer_slot(track)].reset();
                        if let Ok(mut s) = sink.lock() {
                            s.video_off(track);
                        }
                    }
                    DecodeMsg::Cell(wire) => {
                        let (track, open, dec) = match Track::from_byte(wire[0]) {
                            Some(Track::Camera) => (Track::Camera, &mut open_cam, &mut dec_cam),
                            Some(Track::Screen) => (Track::Screen, &mut open_scr, &mut dec_scr),
                            _ => continue,
                        };
                        let slot = peer_slot(track);
                        // Bad cells are dropped (untrusted relay), not fatal.
                        let encoded = match open.open_cell(&wire) {
                            Ok(Some(encoded)) => encoded,
                            Ok(None) => {
                                // Part of a frame. The session reports it as it comes:
                                // on a slow link the whole of a keyframe is seconds
                                // away, and the sender is waiting to learn how fast the
                                // link is.
                                if let Some(seq) = open.last_seq() {
                                    let _ =
                                        ack_tx.send((track, seq, std::time::Instant::now(), false));
                                }
                                continue;
                            }
                            Err(_) => continue,
                        };
                        // A whole frame has arrived and authenticated: tell the sender,
                        // before spending the time to decode it. Arrival is what the
                        // sender is timing; how long this machine takes to decode is not
                        // the network's doing. (A decoder that cannot keep up still
                        // shows in the timing, as it should — cells wait in the queue
                        // above before they are opened.)
                        if let Some(seq) = open.last_seq() {
                            let _ = ack_tx.send((track, seq, std::time::Instant::now(), true));
                        }
                        let (fresh, home) = (dec.take(), codec.home());
                        let (decoder, encoded, decoded) = codec
                            .run(move || {
                                let mut d = fresh
                                    .or_else(|| video::Decoder::new().ok().map(|d| home.own(d)));
                                let decoded = d.as_mut().map(|d| d.decode(&encoded));
                                (d, encoded, decoded)
                            })
                            .await;
                        *dec = decoder;
                        let Some(decoded) = decoded else { continue };
                        match decoded {
                            Ok(Some(frame)) => {
                                // At most 48 MB of pictures waiting for their moment,
                                // whatever size the peer sends them at.
                                held[slot].room((48 << 20) / frame.i420.len().max(1));
                                held[slot].push(
                                    stamp::read(&encoded),
                                    frame,
                                    std::time::Instant::now(),
                                );
                            }
                            Ok(None) => {}
                            Err(_) => {
                                // Lost sync — rebuild and ask for an IDR, ≤ 1/s/track.
                                *dec = None;
                                let now = std::time::Instant::now();
                                let due = last_kfreq[slot]
                                    .is_none_or(|t| now.duration_since(t).as_secs() >= 1);
                                if due {
                                    last_kfreq[slot] = Some(now);
                                    let _ = kfreq_tx.send(track);
                                }
                            }
                        }
                    }
                }
            }
        })
    };

    // ── Socket task state ──
    let mut capture = [0i16; SAMPLES_PER_FRAME];
    let mut playout = [0i16; SAMPLES_PER_FRAME];
    let mut sa_capture = [0i16; SCREEN_AUDIO_SAMPLES];
    // The peer's shared sound, decoded and not yet handed to the sink (see its arm below).
    let mut sa_waiting = sharerx::Waiting::new();
    let mut opus_buf = [0u8; crate::call::PADDED_PLAINTEXT];
    let mut peer_here = false;
    let mut connected_sent = false;
    // Has a single voice frame opened yet? (E-7)
    let mut voice_flowing_sent = false;
    // When the peer joined the room, so a call that never produces audio can be given up on
    // instead of presenting as a healthy running call in silence.
    let mut peer_here_since: Option<std::time::Instant> = None;
    // What the relay last said the room held, carried into the give-up error below.
    //
    // It is the one fact that splits the remaining question in two, and nothing reports it:
    // `peers: 1` means the relay believes this device is alone in the room — which it can,
    // because `join_room` prunes members that read as closed and then tells the newcomer the
    // count *after* pruning, so a peer dropped from the room leaves the joiner alone and the
    // peer, already in, is never sent a `peer_joined` either. `peers: 2` would mean the relay
    // paired them and the fault is on this side. `None` means no `joined` arrived at all.
    let mut last_joined_peers: Option<u8> = None;
    // Voice frames seen on the wire, and how many of those refused to open. Carried into the
    // give-up error because they separate three failures that look identical from outside:
    // nothing arriving (the relay or the room), arriving but not opening (the track keys
    // disagree), and opening but not decoding.
    let mut voice_frames_seen: u64 = 0;
    let mut voice_frames_unopened: u64 = 0;
    let mut conceal = crate::call::Conceal::default();
    let mut fec = crate::call::FecGap::default();
    let mut recovered = [0i16; SAMPLES_PER_FRAME];
    // Ticks until the next transport report. Same five-second cadence as the shell's
    // voice line so the two read as one picture.
    let mut until_stats: u32 = crate::call::TRANSPORT_STATS_TICKS;
    // Hoisted out of the tick: the listener's volume for this peer, read once per frame.
    let voice_gain = toggles.voice_gain.clone();
    let mut relay_media2 = false;
    let mut video_ready_sent: Option<bool> = None;
    // Which of our tracks the peer currently believes are on (for edge-triggered
    // TrackOn/TrackOff control cells).
    let mut sent_on = [false; 3]; // camera, screen, screen-audio
                                  // When each of the peer's video tracks last produced a cell, and what we last told
                                  // the shell about it. A `TrackOff` is a single control cell and it does not always
                                  // arrive — twice now a stopped share has left the far side showing a frozen frame,
                                  // and once it left `peer_screen` stuck true so the share button refused for the rest
                                  // of the call. Frames stopping is evidence in its own right and it cannot go missing.
    let mut peer_seen: [Option<std::time::Instant>; 2] = [None, None];
    let mut peer_on = [false; 2];
    // When the peer last said a track was off. Cells of it can still be on their way
    // (they travel apart from the control path, and nothing orders the two): for a
    // moment after, they are not taken as the track being back.
    let mut peer_off_at: [Option<std::time::Instant>; 2] = [None, None];

    // Video feedback, both directions of it (see [`uplink`]).
    //
    // Outbound: probes asking whether the peer reports on video. `probe_due` is when
    // the next one goes — or, once the last has gone, when to stop waiting for an
    // answer; `None` once answered or given up on.
    let mut probe_seq: u32 = 0;
    let mut probe_sent: Option<(u32, std::time::Instant)> = None;
    let mut probe_due: Option<std::time::Instant> = None;
    let mut probes_left: u8 = 0;
    // The switch as it stood at the last tick, to notice it being flipped mid-call.
    let mut steering_was = toggles.video_adaptive.load(Ordering::Relaxed);
    // A probe of the peer's that is owed an answer, and when one was last given.
    let mut probe_owed: Option<u32> = None;
    let mut probe_answered: Option<std::time::Instant> = None;
    // Has the peer shown it understands any of this (sent a probe, or answered one)?
    // Reports go only to a peer that has. To an older client they are noise it drops —
    // harmless in itself, but each is one more reliable group in flight, and on a
    // relay that can reorder groups a client with a strict control sequence loses
    // whichever real message one of them overtakes.
    let mut peer_speaks_feedback = false;
    // Inbound: what this end measures of the peer's media, for the reports it sends
    // back. Voice frames opened, the least `arrival − nominal send time` among those
    // since the last report, and when the last one arrived; per video track the newest
    // cell opened and when; when each track was last reported on; whether something
    // just happened that is worth reporting at once; and whether the peer has said
    // each track is on.
    let mut voice_heard: u32 = 0;
    let mut voice_lo: Option<i32> = None;
    let mut voice_at: Option<std::time::Instant> = None;
    let mut opened: [Option<(u64, std::time::Instant)>; 2] = [None, None];
    let mut reported_at: [Option<std::time::Instant>; 2] = [None, None];
    let mut report_now = false;
    let mut peer_declared = [false; 2];
    // The control sequence of the last track on/off applied, per track (camera, screen,
    // screen audio). Control cells may arrive out of order now; a track's state must
    // still be the one its sender set *last*, not the one that happened to land last.
    let mut track_state_seq: [Option<u64>; 3] = [None, None, None];

    // Report on each of the peer's live video tracks that is due one.
    macro_rules! report {
        () => {{
            let now = std::time::Instant::now();
            let overdue = voice_at.is_some_and(|at| now.duration_since(at) >= VOICE_OVERDUE);
            let willing = peer_speaks_feedback && toggles.video_feedback.load(Ordering::Relaxed);
            let mut sent = false;
            for (slot, track) in [Track::Camera, Track::Screen].into_iter().enumerate() {
                let live = peer_declared[slot]
                    || peer_seen[slot]
                        .is_some_and(|at| at.elapsed() < std::time::Duration::from_secs(2));
                let due = reported_at[slot].is_none_or(|at| {
                    let since = now.duration_since(at);
                    since >= REPORT_EVERY || ((report_now || overdue) && since >= REPORT_SPACING)
                });
                if !(willing && live && due) {
                    continue;
                }
                reported_at[slot] = Some(now);
                let age =
                    |at: std::time::Instant| now.duration_since(at).as_millis().min(60_000) as u32;
                let msg = ControlMsg::VideoAck {
                    track: track as u8,
                    seq: opened[slot].map(|(seq, _)| seq),
                    held_ms: opened[slot].map_or(0, |(_, at)| age(at)),
                    voice: voice_heard,
                    lo: voice_lo,
                    gap_ms: voice_at.map_or(0, age),
                    decode_queue: dec_queued.load(Ordering::Relaxed).min(64 << 20) as u32,
                };
                // A report that somehow does not fit its cell is skipped, not fatal.
                if let Ok(cell) = msg.seal(&mut ctl_seal) {
                    let _ = ctrl_tx.send(vec![cell]);
                    sent = true;
                }
            }
            if sent {
                voice_lo = None;
                report_now = false;
            }
        }};
    }

    // The wire, off the cadence — see [`CallMedia::lossy_sender`]. Both this loop's
    // outbound paths (voice and screen audio) hand frames over and move on; awaiting a
    // WebSocket flush inside the tick stalled capture, send and decode at once.
    let lossy = media.lossy_sender();
    // Absolute-deadline send clock. `tokio::time::interval` cannot hold 50 fps across a
    // stall and is why calls chopped — see [`crate::call::VoicePacer`].
    let mut pacer = crate::call::VoicePacer::new();

    // Armed once, for the whole session: the deadline by which the peer must have joined the
    // room. Disarmed by its own `if !connected_sent` guard the moment they do.
    let join_deadline = tokio::time::sleep(media.join_giveup());
    tokio::pin!(join_deadline);
    // Pushed back by every voice frame that opens; armed once the first has
    // ([`PEER_SILENCE_DROP`]).
    let peer_silence = tokio::time::sleep(PEER_SILENCE_DROP);
    tokio::pin!(peer_silence);

    let result: Result<()> = 'session: {
        loop {
            // Biased: voice is the only track with a hard cadence, and a screen share
            // produces cells far faster than 50 Hz. Left to `select!`'s random choice,
            // a busy share wins the coin flip often enough to push the voice tick
            // around — the call itself starts sounding chunky the moment someone shares
            // their screen. Polled in order, the tick is served whenever it is due and
            // video only ever uses what is left.
            tokio::select! {
                biased;

                _ = stop.changed() => break 'session Ok(()),

                // The peer that never joins the room at all.
                //
                // This has to be its **own** arm, and getting that wrong is what left the
                // fault open for a whole round: the check first went inside the tick arm
                // below, which is guarded `if peer_here` — so the test for "the peer never
                // arrived" could only run once the peer had arrived. Unreachable in exactly
                // the case it was written for.
                //
                // With `peer_here` false the tick arm is disabled, so the loop has no live
                // arms left but this one, the wire receiver and the stop signal. That is the
                // hang the tester kept hitting: a media session that started cleanly (54 ms
                // from join to loop, on the phone) and then sat doing nothing at all while
                // the screen said "establishing secure connection…" — for minutes, ending
                // only when they hung up by hand.
                _ = &mut join_deadline, if !connected_sent => {
                    break 'session Err(ClientError::Protocol(match last_joined_peers {
                        Some(peers) => format!(
                            "the peer never joined the call room (the relay put {peers} \
                             member(s) in it)"
                        ),
                        None => "the call room never acknowledged this device's join".into(),
                    }));
                }

                slot = pacer.tick(), if peer_here => {
                    // The callee answered after a ring-out, or this task was starved past
                    // the point where the backlog is worth sending: what the microphone has
                    // queued is from before that, and forwarding it only buys latency.
                    if slot.resync {
                        // Every frame from here on is offset from the ones before; the
                        // peer's account of how late they are no longer compares.
                        if let Ok(mut fb) = feedback.lock() {
                            fb.voice_restarted = true;
                        }
                        audio.drop_stale_capture();
                    }
                    // E-7. Both parties are in the room and not one frame has opened. Voice
                    // is sent at a constant cadence whether or not the peer is muted — a
                    // muted peer sends encoded silence, not nothing — so this is not a quiet
                    // call, it is a broken one: a relay that is not forwarding, or track
                    // keys that disagree, which are direction-derived and therefore fail in
                    // BOTH directions at once. Ending it says so; the alternative is what
                    // the tester saw, a running timer over total silence.
                    if !voice_flowing_sent
                        && peer_here_since
                            .is_some_and(|t| t.elapsed() >= VOICE_SILENCE_GIVEUP)
                    {
                        break 'session Err(ClientError::Protocol(format!(
                            "no voice frame opened after the peer joined \
                             ({voice_frames_seen} voice frames seen, {voice_frames_unopened} \
                             refused to open)"
                        )));
                    }
                    // Voice, exactly as v1: constant cadence, silence when muted.
                    if toggles.muted.load(Ordering::Relaxed) || !audio.read_frame(&mut capture) {
                        capture = [0i16; SAMPLES_PER_FRAME];
                    }
                    let wire = match voice_enc
                        .encode(&capture, &mut opus_buf)
                        .map_err(ClientError::Crypto)
                        .and_then(|n| voice_keys.seal_frame(&opus_buf[..n]))
                    {
                        Ok(w) => w,
                        Err(e) => break 'session Err(e),
                    };
                    if !lossy.send(wire) {
                        break 'session Ok(());
                    }
                    crate::call::note_sent();
                    until_stats -= 1;
                    if until_stats == 0 {
                        until_stats = crate::call::TRANSPORT_STATS_TICKS;
                        crate::call::publish_transport_stats(media.transport_stats());
                    }
                    // Nothing arrived this tick and the speaker has run dry: conceal
                    // the gap rather than hand playout a hole (clicks at both edges).
                    if conceal.tick(audio.playout_queued())
                        && voice_dec.conceal(&mut playout).is_ok()
                    {
                        crate::call::apply_gain(&mut playout, voice_gain.load(Ordering::Relaxed));
                        audio.write_frame(&playout);
                    }

                    // A peer track whose cells have stopped is off, whatever the control
                    // path did or did not say.
                    for track in [Track::Camera, Track::Screen] {
                        let i = peer_slot(track);
                        let live = peer_seen[i]
                            .is_some_and(|t| t.elapsed() < PEER_TRACK_TIMEOUT);
                        if live != peer_on[i] {
                            peer_on[i] = live;
                            let _ = events.send(MediaEvent::PeerTrack { track, on: live });
                            if !live {
                                let _ = dec_tx.send(DecodeMsg::Reset(track));
                            }
                        }
                    }

                    // Re-evaluate negotiation every tick: the answer's caps can land
                    // after the peer already joined the room.
                    let ready = relay_media2 && peer_media2.load(Ordering::Relaxed);
                    video_active.store(ready && peer_here, Ordering::Relaxed);
                    if video_ready_sent != Some(ready) {
                        video_ready_sent = Some(ready);
                        let _ = events.send(MediaEvent::VideoReady(ready));
                    }

                    let v2 = video_active.load(Ordering::Relaxed);
                    // Edge-triggered track state signaling. The share's own sound is
                    // given up while the link is too small for it: it costs as much as
                    // the voice does, and the voice comes first.
                    let want = [
                        v2 && toggles.camera_on.load(Ordering::Relaxed),
                        v2 && toggles.screen_on.load(Ordering::Relaxed),
                        v2 && toggles.screen_audio_on.load(Ordering::Relaxed)
                            && !audio_shed.load(Ordering::Relaxed),
                    ];
                    // Asking the peer whether it reports is for steering our own video:
                    // with "Adaptive video" off there is nothing to ask it for.
                    let feedback_on = toggles.video_feedback.load(Ordering::Relaxed)
                        && toggles.video_adaptive.load(Ordering::Relaxed);
                    if feedback_on != steering_was {
                        steering_was = feedback_on;
                        if feedback_on && (sent_on[0] || sent_on[1]) {
                            // Switched on with video already running: ask now, as at
                            // the start of a track.
                            probes_left = PROBE_ATTEMPTS;
                            probe_due = Some(std::time::Instant::now());
                        } else if !feedback_on {
                            probes_left = 0;
                            probe_due = None;
                        }
                    }
                    for (i, track) in [Track::Camera, Track::Screen, Track::ScreenAudio].into_iter().enumerate() {
                        if want[i] != sent_on[i] {
                            sent_on[i] = want[i];
                            let msg = if want[i] {
                                ControlMsg::TrackOn { track: track as u8 }
                            } else {
                                ControlMsg::TrackOff { track: track as u8 }
                            };
                            let cell = match msg.seal(&mut ctl_seal) {
                                Ok(c) => c,
                                Err(e) => break 'session Err(e),
                            };
                            // Handed to the reliable-send task, never awaited here: the
                            // voice tick this is running inside must not wait on the wire.
                            let _ = ctrl_tx.send(vec![cell]);
                            // A video track of ours is starting: ask the peer whether it
                            // reports on video. Asked here and not when the call
                            // connects, so that a call which never carries video never
                            // carries a control cell either; and asked again at every
                            // start, because the round trip in the answer is only as
                            // fresh as the question.
                            if want[i] && i < 2 && feedback_on {
                                probes_left = PROBE_ATTEMPTS;
                                probe_due = Some(std::time::Instant::now());
                            }
                        }
                    }
                    if v2 && probe_due.is_some_and(|at| at <= std::time::Instant::now()) {
                        if probes_left == 0 {
                            // The last one went a second ago and nothing came back.
                            probe_due = None;
                            if let Ok(mut fb) = feedback.lock() {
                                fb.unanswered = !fb.peer_reports;
                            }
                        } else {
                            probes_left -= 1;
                            probe_seq = probe_seq.wrapping_add(1);
                            probe_sent = Some((probe_seq, std::time::Instant::now()));
                            probe_due = Some(std::time::Instant::now() + std::time::Duration::from_secs(1));
                            match (ControlMsg::Probe { n: probe_seq }).seal(&mut ctl_seal) {
                                Ok(cell) => {
                                    let _ = ctrl_tx.send(vec![cell]);
                                }
                                Err(e) => break 'session Err(e),
                            }
                        }
                    }
                    // An answer that was held back for spacing.
                    if let Some(n) = probe_owed
                        .filter(|_| probe_answered.is_none_or(|at| at.elapsed() >= PROBE_ANSWER_EVERY))
                    {
                        probe_owed = None;
                        probe_answered = Some(std::time::Instant::now());
                        if let Ok(cell) = (ControlMsg::ProbeAck { n }).seal(&mut ctl_seal) {
                            let _ = ctrl_tx.send(vec![cell]);
                        }
                    }

                    // Tell the peer what has arrived of its video, and how its voice
                    // is arriving. Normally said the moment the decode task reports a
                    // frame (the arm at the bottom of this loop); this is the steady
                    // beat under that, which is what the peer hears when nothing is
                    // arriving at all.
                    report!();

                    // Screen audio rides the voice tick: constant 20 ms cadence while on.
                    if want[2] {
                        if !screen_audio.read_frame(&mut sa_capture) {
                            sa_capture = [0i16; SCREEN_AUDIO_SAMPLES];
                        }
                        let cell = match sa_enc
                            .encode(&sa_capture, &mut opus_buf)
                            .map_err(ClientError::Crypto)
                            .and_then(|n| sa_seal.seal_padded(&opus_buf[..n], SCREEN_AUDIO_PLAINTEXT))
                        {
                            Ok(c) => c,
                            Err(e) => break 'session Err(e),
                        };
                        if !lossy.send(cell) {
                            break 'session Ok(());
                        }
                    }
                }

                ev = media.next_event() => match ev {
                    Err(e) => break 'session Err(e),
                    Ok(ev) => match ev {
                    CallWireEvent::Joined { peers, media: relay_media } => {
                        last_joined_peers = Some(peers);
                        relay_media2 = relay_media >= 2;
                        pacing.split.store(relay_media >= 3, Ordering::Relaxed);
                        let ready = relay_media2 && peer_media2.load(Ordering::Relaxed);
                        if video_ready_sent != Some(ready) {
                            video_ready_sent = Some(ready);
                            let _ = events.send(MediaEvent::VideoReady(ready));
                        }
                        peer_here = peers >= 2;
                        if peer_here && peer_here_since.is_none() {
                            peer_here_since = Some(std::time::Instant::now());
                        }
                        video_active.store(ready && peer_here, Ordering::Relaxed);
                        if peer_here && !connected_sent {
                            connected_sent = true;
                            let _ = events.send(MediaEvent::Connected);
                        }
                    }
                    CallWireEvent::PeerJoined => {
                        peer_here = true;
                        if peer_here_since.is_none() {
                            peer_here_since = Some(std::time::Instant::now());
                        }
                        video_active.store(
                            relay_media2 && peer_media2.load(Ordering::Relaxed),
                            Ordering::Relaxed,
                        );
                        if !connected_sent {
                            connected_sent = true;
                            let _ = events.send(MediaEvent::Connected);
                        }
                    }
                    CallWireEvent::Frame(wire) => match classify(&wire) {
                        Some(WireClass::VoiceV1) => {
                            voice_frames_seen += 1;
                            // Bad frames dropped, not fatal (untrusted relay), as in v1 —
                            // but counted, because "frames arrive and none of them open" is
                            // a key disagreement while "no frames arrive" is the relay or the
                            // room, and silently dropping made those two indistinguishable.
                            let opened = voice_keys.open_frame_seq(&wire);
                            if opened.is_err() {
                                voice_frames_unopened += 1;
                                crate::call::note_unopened();
                            }
                            if let Ok((seq, opus_bytes)) = opened {
                                // How this frame's arrival compares with when a frame
                                // of its number is due: the peer steers its video by
                                // how far that slips (see [`uplink`]).
                                let offset = session_epoch.elapsed().as_millis() as i64 - seq as i64 * 20;
                                let offset = offset.clamp(i32::MIN as i64, i32::MAX as i64) as i32;
                                voice_heard = voice_heard.wrapping_add(1);
                                voice_lo = Some(voice_lo.map_or(offset, |lo| lo.min(offset)));
                                voice_at = Some(std::time::Instant::now());
                                peer_silence
                                    .as_mut()
                                    .reset(tokio::time::Instant::now() + PEER_SILENCE_DROP);
                                // The first frame that actually opened. Everything upstream
                                // of here — the room, the relay, the direction-derived track
                                // keys — has just been proved to agree, which is the only
                                // honest basis for telling the user the call is up (E-7).
                                if !voice_flowing_sent {
                                    voice_flowing_sent = true;
                                    let _ = events.send(MediaEvent::VoiceFlowing);
                                }
                                // Exactly one frame missing before this one: Opus'
                                // in-band FEC carries a copy of it inside this packet, so
                                // the hole is filled with what the peer actually said
                                // rather than with an extrapolation of the frame before.
                                if fec.arrived(seq)
                                    && voice_dec.decode_fec(&opus_bytes, &mut recovered).is_ok()
                                {
                                    crate::call::note_decoded(true);
                                    conceal.on_frame();
                                    crate::call::apply_gain(
                                        &mut recovered,
                                        voice_gain.load(Ordering::Relaxed),
                                    );
                                    audio.write_frame(&recovered);
                                }
                                if voice_dec.decode(&opus_bytes, &mut playout).is_ok() {
                                    crate::call::note_decoded(false);
                                    conceal.on_frame();
                                    crate::call::apply_gain(
                                        &mut playout,
                                        voice_gain.load(Ordering::Relaxed),
                                    );
                                    audio.write_frame(&playout);
                                }
                            }
                        }
                        Some(WireClass::Cell(Track::Camera | Track::Screen)) => {
                            dec_queued.fetch_add(wire.len(), Ordering::Relaxed);
                            let _ = dec_tx.send(DecodeMsg::Cell(wire));
                        }
                        Some(WireClass::Cell(Track::ScreenAudio)) => {
                            // The cell's own sequence, read before opening and
                            // trusted only once it has: the AEAD binds it. A jump in it
                            // is how many packets the network lost, and `sa_rx` stands
                            // in for each of them before decoding this one.
                            let seq = wire
                                .get(1..9)
                                .and_then(|b| b.try_into().ok())
                                .map(u64::from_be_bytes)
                                .unwrap_or(0);
                            if let Ok(Some(opus_bytes)) = sa_open.open_cell(&wire) {
                                // Handed over without waiting for the sink: see
                                // `sharerx::Waiting`.
                                let now = std::time::Instant::now();
                                sa_rx.accept(seq, &opus_bytes, |pcm| sa_waiting.push(pcm, now));
                                match sink.try_lock() {
                                    Ok(mut s) => sa_waiting.drain(now, |pcm| s.screen_audio(pcm)),
                                    Err(std::sync::TryLockError::WouldBlock) => {}
                                    Err(std::sync::TryLockError::Poisoned(_)) => sa_waiting.clear(),
                                }
                            }
                        }
                        Some(WireClass::Cell(Track::Control)) => {
                            // The cell's own sequence, read before opening and trusted
                            // only once it has: the AEAD binds it.
                            let cseq = wire
                                .get(1..9)
                                .and_then(|b| b.try_into().ok())
                                .map(u64::from_be_bytes)
                                .unwrap_or(0);
                            let feedback_on = toggles.video_feedback.load(Ordering::Relaxed);
                            if let Ok(msg) = ControlMsg::open(&mut ctl_open, &wire) {
                                // Is this track on/off newer than the last one applied
                                // for its track? An older one that arrives late is
                                // history, and applying it would undo the present.
                                let mut newest = |track: u8| {
                                    let slot = match Track::from_byte(track) {
                                        Some(Track::Camera) => 0,
                                        Some(Track::Screen) => 1,
                                        Some(Track::ScreenAudio) => 2,
                                        _ => return false,
                                    };
                                    if track_state_seq[slot].is_some_and(|last| cseq <= last) {
                                        return false;
                                    }
                                    track_state_seq[slot] = Some(cseq);
                                    true
                                };
                                match msg {
                                    ControlMsg::TrackOn { track } if !newest(track) => {}
                                    ControlMsg::TrackOff { track } if !newest(track) => {}
                                    ControlMsg::TrackOn { track } => {
                                        if let Some(t) = Track::from_byte(track) {
                                            if t == Track::ScreenAudio {
                                                sa_waiting.clear(); // a new share's sound
                                            }
                                            if matches!(t, Track::Camera | Track::Screen) {
                                                peer_declared[peer_slot(t)] = true;
                                                peer_off_at[peer_slot(t)] = None;
                                            }
                                            let _ = events.send(MediaEvent::PeerTrack { track: t, on: true });
                                        }
                                    }
                                    ControlMsg::TrackOff { track } => {
                                        if let Some(t) = Track::from_byte(track) {
                                            if t == Track::ScreenAudio {
                                                sa_waiting.clear(); // that share's sound is over
                                            }
                                            let _ = events.send(MediaEvent::PeerTrack { track: t, on: false });
                                            if matches!(t, Track::Camera | Track::Screen) {
                                                let slot = peer_slot(t);
                                                peer_declared[slot] = false;
                                                opened[slot] = None;
                                                // Off, as far as the liveness check is
                                                // concerned too — or forty seconds from
                                                // now it would find the track "gone
                                                // quiet" and announce and reset it a
                                                // second time, under whatever share had
                                                // started since.
                                                peer_on[slot] = false;
                                                peer_seen[slot] = None;
                                                peer_off_at[slot] = Some(std::time::Instant::now());
                                                let _ = dec_tx.send(DecodeMsg::Reset(t));
                                            }
                                        }
                                    }
                                    ControlMsg::KeyframeReq { track } => match Track::from_byte(track) {
                                        Some(Track::Camera) => kf_camera.store(true, Ordering::Relaxed),
                                        Some(Track::Screen) => kf_screen.store(true, Ordering::Relaxed),
                                        _ => {}
                                    },
                                    // The peer asking whether we report on video. We
                                    // do; saying so promptly is most of the answer,
                                    // because the time it takes is a measurement — but
                                    // not more often than a peer could need, so a flood
                                    // of questions is not a flood of answers.
                                    ControlMsg::Probe { .. } if !feedback_on => {}
                                    ControlMsg::Probe { n } => {
                                        peer_speaks_feedback = true;
                                        if probe_answered.is_none_or(|at| at.elapsed() >= PROBE_ANSWER_EVERY) {
                                            probe_owed = None;
                                            probe_answered = Some(std::time::Instant::now());
                                            if let Ok(cell) = (ControlMsg::ProbeAck { n }).seal(&mut ctl_seal) {
                                                let _ = ctrl_tx.send(vec![cell]);
                                            }
                                        } else {
                                            probe_owed = Some(n);
                                        }
                                    }
                                    ControlMsg::ProbeAck { .. } | ControlMsg::VideoAck { .. }
                                        if !feedback_on => {}
                                    ControlMsg::ProbeAck { n } => {
                                        // Only the answer to the probe still outstanding
                                        // is a measurement, and only a prompt one; an
                                        // older one arriving late still proves the peer
                                        // answers at all.
                                        let rtt = probe_sent
                                            .take_if(|(sent, _)| *sent == n)
                                            .map(|(_, at)| at.elapsed())
                                            .filter(|rtt| *rtt <= std::time::Duration::from_secs(2));
                                        probes_left = 0;
                                        probe_due = None;
                                        peer_speaks_feedback = true;
                                        if let Ok(mut fb) = feedback.lock() {
                                            fb.peer_reports = true;
                                            fb.unanswered = false;
                                            if rtt.is_some() {
                                                fb.rtt = rtt;
                                            }
                                        }
                                    }
                                    ControlMsg::VideoAck { track, seq, held_ms, voice, lo, gap_ms, decode_queue } => {
                                        if let Some(t @ (Track::Camera | Track::Screen)) =
                                            Track::from_byte(track)
                                        {
                                            if let Ok(mut fb) = feedback.lock() {
                                                // The encode task drains this every
                                                // 10 ms; a peer cannot make it grow.
                                                if fb.reports.len() < 16 {
                                                    fb.reports.push((
                                                        uplink::Report {
                                                            slot: peer_slot(t),
                                                            seq,
                                                            held_ms,
                                                            voice,
                                                            lo,
                                                            gap_ms,
                                                            decode_queue,
                                                        },
                                                        std::time::Instant::now(),
                                                    ));
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        None => {} // not ours — drop
                    },
                    CallWireEvent::PeerLeft => {
                        let _ = events.send(MediaEvent::PeerLeft);
                        break 'session Ok(());
                    }
                    CallWireEvent::Closed => break 'session Ok(()),
                    },
                },

                // Our decoder lost sync — ask the peer for an IDR. Queued on the reliable
                // path ahead of outbound video: an unanswered request costs the peer a
                // second of broken picture, one late video frame costs 50 ms.
                Some(track) = kfreq_rx.recv() => {
                    let cell = match (ControlMsg::KeyframeReq { track: track as u8 }).seal(&mut ctl_seal) {
                        Ok(c) => c,
                        Err(e) => break 'session Err(e),
                    };
                    let _ = ctrl_tx.send(vec![cell]);
                }

                // The decode task opened a cell of the peer's video. That is what the
                // track's liveness is judged by — cells that authenticated, not frames
                // that merely arrived with the right first byte — and a whole frame is
                // reported at once: the sender is timing how long its frames take to
                // cross, and whatever this adds is read as distance.
                Some((track, seq, at, whole)) = ack_rx.recv() => {
                    let slot = peer_slot(track);
                    // (Not a straggler from a share the peer has just said is over.)
                    if peer_off_at[slot].is_none_or(|off| off.elapsed() >= PEER_OFF_GUARD) {
                        peer_seen[slot] = Some(at);
                    }
                    opened[slot] = Some((seq, at));
                    if whole {
                        report_now = true;
                        report!();
                    }
                }

                // Outbound video is deliberately absent from this loop — it belongs to
                // `send_task`, because putting it here is what made a share stall voice.

                // The peer has been heard and now nothing comes at all — not silence, which
                // still arrives every 20 ms: the path is gone ([`PEER_SILENCE_DROP`]). Last,
                // so frames already waiting are read before this is believed.
                _ = &mut peer_silence, if voice_flowing_sent => {
                    break 'session Err(ClientError::Protocol(format!(
                        "nothing heard from the peer for {} s: the path is gone",
                        PEER_SILENCE_DROP.as_secs()
                    )));
                }
            }
        }
    };

    encode_task.abort();
    send_task.abort();
    drop(dec_tx);
    decode_task.abort();
    media.close().await;
    let _ = events.send(MediaEvent::Ended);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::call::CallTicket;

    #[test]
    fn buckets_round_up_to_quantum() {
        assert_eq!(bucket(1), CELL_QUANTUM);
        assert_eq!(bucket(CELL_QUANTUM), CELL_QUANTUM);
        assert_eq!(bucket(CELL_QUANTUM + 1), 2 * CELL_QUANTUM);
    }

    #[test]
    fn classify_separates_v1_voice_from_v2_cells() {
        let t = CallTicket::mint();
        let mut voice = CallKeys::derive(&t.key_b64, true).unwrap();
        let w = voice.seal_frame(&[1u8; 60]).unwrap();
        assert_eq!(classify(&w), Some(WireClass::VoiceV1));

        let mut seal = TrackSeal::derive(&t.key_b64, true, Track::Camera).unwrap();
        let cells = seal.seal_cells(&[9u8; 100]).unwrap();
        assert_eq!(classify(&cells[0]), Some(WireClass::Cell(Track::Camera)));

        assert_eq!(classify(&[]), None);
        assert_eq!(classify(&[7u8; 32]), None); // unknown track byte
    }

    #[test]
    fn cells_round_trip_pad_and_fragment() {
        let t = CallTicket::mint();
        let mut seal = TrackSeal::derive(&t.key_b64, true, Track::Screen).unwrap();
        let mut open = TrackOpen::derive(&t.key_b64, false, Track::Screen).unwrap();

        // Small message: one cell, padded to the quantum grid.
        let small = vec![3u8; 100];
        let cells = seal.seal_cells(&small).unwrap();
        assert_eq!(cells.len(), 1);
        assert_eq!(cells[0].len(), 1 + 8 + CELL_QUANTUM + 16);
        assert_eq!(open.open_cell(&cells[0]).unwrap(), Some(small));

        // Two different sizes in the same bucket look identical on the wire.
        let a = seal.seal_cells(&[1u8; 10]).unwrap();
        let b = seal.seal_cells(&vec![2u8; 900]).unwrap();
        assert_eq!(a[0].len(), b[0].len());
        open.open_cell(&a[0]).unwrap();
        open.open_cell(&b[0]).unwrap();

        // Large message fragments and reassembles.
        let big: Vec<u8> = (0..40_000u32).map(|i| (i % 251) as u8).collect();
        let cells = seal.seal_cells(&big).unwrap();
        assert!(cells.len() >= 3);
        for c in &cells {
            assert!(c.len() <= MAX_WIRE_CELL);
        }
        let mut out = None;
        for c in &cells {
            let r = open.open_cell(c).unwrap();
            assert!(out.is_none());
            out = r;
        }
        assert_eq!(out.unwrap(), big);
    }

    #[test]
    fn cells_reject_replay_tamper_cross_track_and_wrong_direction() {
        let t = CallTicket::mint();
        let mut seal = TrackSeal::derive(&t.key_b64, true, Track::Camera).unwrap();
        let mut open = TrackOpen::derive(&t.key_b64, false, Track::Camera).unwrap();

        let cell = seal.seal_cells(&[5u8; 64]).unwrap().remove(0);
        assert!(open.open_cell(&cell).unwrap().is_some());
        // Replay.
        assert!(open.open_cell(&cell).is_err());

        // Tamper.
        let mut cell2 = seal.seal_cells(&[6u8; 64]).unwrap().remove(0);
        let last = cell2.len() - 1;
        cell2[last] ^= 0xff;
        assert!(open.open_cell(&cell2).is_err());

        // Cross-track: a Camera cell does not open as Screen even with Screen keys.
        let cam_cell = seal.seal_cells(&[7u8; 64]).unwrap().remove(0);
        let mut scr_open = TrackOpen::derive(&t.key_b64, false, Track::Screen).unwrap();
        assert!(scr_open.open_cell(&cam_cell).is_err());
        // ...even if the track byte is forged (AEAD covers it).
        let mut forged = cam_cell.clone();
        forged[0] = Track::Screen as u8;
        assert!(scr_open.open_cell(&forged).is_err());

        // Wrong direction: our own seals don't open with our own open-side keys.
        let mut same_dir = TrackOpen::derive(&t.key_b64, true, Track::Camera).unwrap();
        let cell3 = seal.seal_cells(&[8u8; 64]).unwrap().remove(0);
        assert!(same_dir.open_cell(&cell3).is_err());
    }

    /// A sender whose link collapses mid-frame abandons the rest of it, and the next
    /// thing sent is a fresh frame. The receiver must not glue that frame onto the
    /// stump of the abandoned one.
    #[test]
    fn a_gap_in_the_sequence_discards_the_frame_being_assembled() {
        let t = CallTicket::mint();
        let mut seal = TrackSeal::derive(&t.key_b64, false, Track::Screen).unwrap();
        let mut open = TrackOpen::derive(&t.key_b64, true, Track::Screen).unwrap();
        let abandoned = vec![1u8; 5000];
        let fresh = vec![2u8; 3000];
        let first = seal.seal_cells_sized(&abandoned, 1024).unwrap();
        assert!(first.len() >= 5);
        let second = seal.seal_cells_sized(&fresh, 1024).unwrap();
        // Two cells of the first frame arrive; the rest never do.
        assert_eq!(open.open_cell(&first[0]).unwrap(), None);
        assert_eq!(open.open_cell(&first[1]).unwrap(), None);
        let mut out = None;
        for cell in &second {
            out = open.open_cell(cell).unwrap();
        }
        assert_eq!(out, Some(fresh));
    }

    #[test]
    fn interrupted_fragment_sequence_is_discarded() {
        let t = CallTicket::mint();
        let mut seal = TrackSeal::derive(&t.key_b64, true, Track::Screen).unwrap();
        let mut open = TrackOpen::derive(&t.key_b64, false, Track::Screen).unwrap();

        let big: Vec<u8> = vec![1u8; 3 * MAX_CELL_PLAINTEXT];
        let cells = seal.seal_cells(&big).unwrap();
        assert!(open.open_cell(&cells[0]).unwrap().is_none());
        // A replayed/garbage cell mid-stream clears the partial buffer.
        assert!(open.open_cell(&cells[0]).is_err());
        // The rest of the message no longer reassembles into the original.
        let mut tail = None;
        for c in &cells[1..] {
            tail = open.open_cell(c).unwrap();
        }
        assert_ne!(tail, Some(big));
    }

    #[test]
    fn control_messages_round_trip_constant_size() {
        let t = CallTicket::mint();
        let mut seal = TrackSeal::derive(&t.key_b64, false, Track::Control).unwrap();
        let mut open = TrackOpen::derive(&t.key_b64, true, Track::Control).unwrap();

        let on = ControlMsg::TrackOn {
            track: Track::Camera as u8,
        };
        let kf = ControlMsg::KeyframeReq {
            track: Track::Screen as u8,
        };
        let w1 = on.seal(&mut seal).unwrap();
        let w2 = kf.seal(&mut seal).unwrap();
        assert_eq!(w1.len(), w2.len()); // constant wire size
        assert_eq!(ControlMsg::open(&mut open, &w1).unwrap(), on);
        assert_eq!(ControlMsg::open(&mut open, &w2).unwrap(), kf);
    }

    #[test]
    fn screen_audio_cell_is_constant_size_and_fits() {
        let t = CallTicket::mint();
        let mut enc = codec::Encoder::audio_stereo_cbr(SAMPLE_RATE, SCREEN_AUDIO_BITRATE).unwrap();
        let mut seal = TrackSeal::derive(&t.key_b64, true, Track::ScreenAudio).unwrap();
        let mut out = [0u8; crate::call::PADDED_PLAINTEXT];

        let loud: Vec<i16> = (0..SCREEN_AUDIO_SAMPLES)
            .map(|i| (((i * 5417) % 65536) as i32 - 32768) as i16)
            .collect();
        let n_loud = enc.encode(&loud, &mut out).unwrap();
        let w1 = seal
            .seal_padded(&out[..n_loud], SCREEN_AUDIO_PLAINTEXT)
            .unwrap();

        let silent = [0i16; SCREEN_AUDIO_SAMPLES];
        let n_silent = enc.encode(&silent, &mut out).unwrap();
        let w2 = seal
            .seal_padded(&out[..n_silent], SCREEN_AUDIO_PLAINTEXT)
            .unwrap();

        assert_eq!(w1.len(), w2.len());
        assert!(n_loud + CELL_HEADER <= SCREEN_AUDIO_PLAINTEXT, "{n_loud}B");
    }

    #[test]
    fn video_codec_round_trips_and_screen_mode_works() {
        for content in [video::Content::Camera, video::Content::Screen] {
            let mut enc = video::Encoder::realtime(content).unwrap();
            let mut dec = video::Decoder::new().unwrap();
            let (w, h) = (320usize, 240usize);
            let mut decoded = 0;
            for i in 0..12u32 {
                let mut i420 = vec![128u8; w * h * 3 / 2];
                for y in 0..h {
                    for x in 0..w {
                        i420[y * w + x] = ((x + y) as u32 + i * 16) as u8;
                    }
                }
                let frame = video::Frame {
                    width: w,
                    height: h,
                    i420,
                };
                let encoded = enc.encode(&frame).unwrap();
                if encoded.is_empty() {
                    continue;
                }
                if let Some(out) = dec.decode(&encoded).unwrap() {
                    assert_eq!((out.width, out.height), (w, h));
                    decoded += 1;
                }
            }
            assert!(decoded >= 8, "{content:?}: only {decoded} frames decoded");
        }
    }

    #[test]
    fn encoder_rejects_malformed_frames() {
        let mut enc = video::Encoder::realtime(video::Content::Camera).unwrap();
        // Odd dimensions.
        assert!(enc
            .encode(&video::Frame {
                width: 321,
                height: 240,
                i420: vec![0; 321 * 240 * 3 / 2],
            })
            .is_err());
        // Wrong buffer size.
        assert!(enc
            .encode(&video::Frame {
                width: 320,
                height: 240,
                i420: vec![0; 100],
            })
            .is_err());
    }

    #[test]
    fn forced_keyframes_decode_on_a_fresh_decoder() {
        let mut enc = video::Encoder::realtime(video::Content::Camera).unwrap();
        let (w, h) = (320usize, 240usize);
        let frame = |seed: u8| video::Frame {
            width: w,
            height: h,
            i420: vec![seed; w * h * 3 / 2],
        };
        // Warm the encoder past its initial IDR.
        for i in 0..5 {
            let _ = enc.encode(&frame(i * 30)).unwrap();
        }
        // A fresh decoder can't join mid-stream…
        let mut late = video::Decoder::new().unwrap();
        let delta = enc.encode(&frame(200)).unwrap();
        let got = late.decode(&delta).unwrap_or(None);
        assert!(got.is_none(), "delta frame must not decode from cold");
        // …until the sender forces an IDR (what KeyframeReq triggers).
        enc.force_keyframe();
        let idr = enc.encode(&frame(210)).unwrap();
        assert!(late.decode(&idr).unwrap().is_some());
    }
}
