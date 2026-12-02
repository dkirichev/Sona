//! Platform audio for voice calls: capture/playout bridged to the call engine's
//! [`AudioIo`] (20 ms frames of 48 kHz mono i16).
//!
//! cpal streams are not `Send`, so they live on a dedicated std thread that parks until
//! the call ends; the engine talks to them through bounded [`FrameRing`]s (audio
//! callbacks only ever push/pop — never block on the network, never allocate). Devices
//! run at whatever rate/channel count/sample format they prefer; this module downmixes,
//! converts and linearly resamples to/from the engine format (plenty for speech).
//!
//! Echo & noise, per platform:
//! * **Android** — no cpal at all: the Kotlin `MediaBridge` owns both directions.
//!   Capture is a VOICE_COMMUNICATION AudioRecord (hardware AEC/NS/AGC +
//!   MODE_IN_COMMUNICATION routing) — cpal's AAudio input uses the generic preset,
//!   which bypasses the platform echo canceller, and loudspeaker → mic feedback
//!   builds into static within seconds of a phone↔phone call. Playout is a
//!   USAGE_VOICE_COMMUNICATION AudioTrack: playing the far end through a MEDIA-usage
//!   stream while the device sits in MODE_IN_COMMUNICATION is silently muted/ducked
//!   by many OEM ROMs (observed as a completely dead call), ignores the
//!   earpiece↔speaker communication routing, and never feeds the AEC its far-end
//!   reference.
//! * **Desktop** — cpal capture, then acoustic echo cancellation ([`echo`], WebRTC's
//!   AEC3, gated by [`ECHO_CANCELLATION`]), then RNNoise (`nnnoiseless`) noise
//!   suppression, gated by [`NOISE_SUPPRESSION`] (both UI toggles, default on). The
//!   canceller is ours because nothing else provides one: a cpal input stream is a
//!   plain capture on every desktop host, with no voice processing behind it.
//!
//! Timing, which is the whole of whether a call sounds like one. The microphone hands
//! over exactly fifty frames a second and the sound card takes exactly fifty a second,
//! but the *network* delivers them in whatever clumps it feels like — so the two
//! directions are not symmetric and must not be treated as such:
//! * **Capture** is drained by the engine on a hard 20 ms schedule
//!   ([`client_core::call::VoicePacer`]); depth here is insurance against a late
//!   scheduler pass, and anything else sitting in it is latency on the way out.
//! * **Playout** is a jitter buffer with an adaptive target depth ([`Jitter`]) —
//!   60 ms on a clean link, up to 200 ms on one that keeps running dry, and at least a
//!   whole device period whatever the link is doing. Below the target the device is fed
//!   silence and the engine is told the queue is empty, which is what puts libopus'
//!   concealment into the gap instead of a hole.
//!
//! Screen-share audio from the peer arrives on a second ("aux") ring as 48 kHz
//! stereo; the playout callback downmixes and sums it with the voice stream. That
//! same mix is published to [`crate::aec`] as the reference used to keep our own
//! playout out of the system audio we share.
//!
//! Devices: by default the platform's own defaults, which is what most people want and
//! what mobile has no alternative to. Desktop users can pin a specific microphone and
//! output in the call settings ([`set_device`]); the choice is applied to the live call
//! by rebuilding both streams, so it is auditable immediately instead of "next call".

#[cfg(target_os = "android")]
mod android;
#[cfg(target_os = "android")]
use android::audio_thread;
mod devices;
#[cfg(not(target_os = "android"))]
pub mod echo;
// The microphone canceller on real devices: `#[ignore]`d, opt-in, plays noise.
#[cfg(all(test, target_os = "linux"))]
mod echo_live_test;
mod jitter;
pub mod probe;
mod resample;
#[cfg(target_os = "windows")]
mod timer_period;

use jitter::Jitter;

#[cfg(not(target_os = "android"))]
use devices::pinned_device;
#[cfg(not(target_os = "android"))]
#[cfg_attr(not(target_os = "windows"), allow(unused_imports))]
pub(crate) use devices::playout_id;
#[cfg(not(target_os = "android"))]
pub use devices::{list_devices, pinned_devices, set_device, DeviceOption};
pub(crate) use resample::Resampler;

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use client_core::call::{AudioIo, SAMPLES_PER_FRAME, SAMPLE_RATE};
use client_core::media::SCREEN_AUDIO_SAMPLES;
#[cfg_attr(target_os = "android", allow(unused_imports))]
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

/// Frames buffered from the microphone (120 ms).
///
/// Deliberately shallow, and it is not a jitter buffer: the engine reads this on a hard
/// 20 ms schedule ([`client_core::call::VoicePacer`]) and anything sitting here is
/// latency on the way out. Depth is insurance against a late scheduler pass, not storage.
const CAPTURE_RING_FRAMES: usize = 6;

/// How much capture to keep in front of the engine after shedding a stale backlog
/// (40 ms).
///
/// Not zero, and this is the send side's own small jitter buffer. The engine reads on a
/// 20 ms wall clock and the microphone delivers on the card's period — two 50 fps
/// streams that are never in phase — so a queue kept at nothing misses a read every time
/// the phase wobbles, and a missed read is a frame of encoded silence spliced into the
/// middle of a word. Two frames of slack covers any ordinary capture period, and unlike
/// the playout side there is nothing to adapt to: the reader's rate is ours, not the
/// network's. It rebuilds itself — the microphone keeps producing whether or not
/// anything drained the cushion.
const CAPTURE_CUSHION: usize = 2;

/// Frames buffered toward the sound card (480 ms of headroom).
///
/// This is the far end's audio, and it arrives over the internet — the depth that gets
/// *played* is [`Jitter`]'s adaptive target (60–200 ms); this is only the ceiling before
/// the ring itself starts evicting. It was 120 ms, shared with the capture ring, and a
/// peer whose backlog arrived in one clump had the front of it thrown away by the ring
/// before the mixer ever saw it. Buffer the burst, then let the jitter buffer decide how
/// much of it is worth keeping.
const PLAYOUT_RING_FRAMES: usize = 24;

/// Noise-suppression toggle (UI, default on). Desktop: gates RNNoise in the capture
/// callback, effective immediately mid-call. Android's equivalent is the platform
/// `NoiseSuppressor` effect, toggled over the Kotlin bridge instead — see
/// [`crate::android_media::set_voice_noise_suppression`].
pub static NOISE_SUPPRESSION: AtomicBool = AtomicBool::new(true);

/// Echo-cancellation toggle (UI, default on). Desktop only: gates [`echo::MicEcho`] in
/// the capture callback, effective immediately mid-call. Android's canceller is the
/// platform's own and is not optional.
pub static ECHO_CANCELLATION: AtomicBool = AtomicBool::new(true);

/// How loud to play the **peer's shared system audio**, in percent, and whether the
/// listener has muted it outright.
///
/// Not the same thing as the peer's voice, and not persisted: a share is a thing that
/// happens during one call, so the control resets with it. The default is deliberately
/// half — shared audio is a whole desktop's output arriving next to one person talking,
/// and at unity it buries them. Mute is separate from the level so that un-muting
/// returns to where the slider was rather than to the default.
///
/// Same 0-200 % range and the same curve as a voice
/// ([`client_core::call::gain_factor`]): a share can be too quiet as easily as too
/// loud, and one scale for both is one thing to learn.
pub static SHARE_AUDIO_GAIN: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(SHARE_AUDIO_DEFAULT);
pub static SHARE_AUDIO_MUTED: AtomicBool = AtomicBool::new(false);
/// Half. See [`SHARE_AUDIO_GAIN`].
pub const SHARE_AUDIO_DEFAULT: u32 = 50;

/// The gain the mixer should actually apply to shared audio right now.
pub fn share_audio_gain() -> u32 {
    if SHARE_AUDIO_MUTED.load(Ordering::Relaxed) {
        0
    } else {
        SHARE_AUDIO_GAIN.load(Ordering::Relaxed)
    }
}

/// Reset the share controls to their defaults. Called when a call ends: these are
/// per-call by design, and a level left over from the last call would be a surprise.
pub fn reset_share_audio() {
    SHARE_AUDIO_GAIN.store(SHARE_AUDIO_DEFAULT, Ordering::Relaxed);
    SHARE_AUDIO_MUTED.store(false, Ordering::Relaxed);
}

/// Pinned capture/playout devices, as [`cpal::DeviceId`] strings (`"host:id"`, which is
/// what `DeviceId`'s `Display` produces and what the UI round-trips). `None` — the
/// default — means "whatever the platform calls the default", including following it
/// when the user changes it in the OS.
#[cfg(not(target_os = "android"))]
static PREF_INPUT: Mutex<Option<String>> = Mutex::new(None);
#[cfg(not(target_os = "android"))]
static PREF_OUTPUT: Mutex<Option<String>> = Mutex::new(None);

/// Bumped whenever a pinned device changes. The audio thread watches it and rebuilds
/// both streams in place — a device swap must not require hanging up.
#[cfg(not(target_os = "android"))]
static DEVICE_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Bounded frame queue between an audio callback and the call engine.
///
/// Overflow drops the **oldest** frame. A queue that sheds the newest instead (what a
/// `SyncSender::try_send` does) stays permanently full of stale audio the moment the
/// consumer falls behind once: every later frame is discarded on arrival, and what does
/// get through is a fixed 120 ms late. Dropping from the front keeps the delay bounded
/// and costs one frame per overrun instead of all of them.
pub(crate) struct FrameRing<T> {
    q: Mutex<VecDeque<T>>,
    cap: usize,
    /// Set by the first [`FrameRing::pop`]. Until then nothing is reading this ring and
    /// its overflow is not a loss — the caller's microphone opens when a call is
    /// *placed*, so a capture ring evicts continuously for the whole ring-out and
    /// counting that as loss reported "the send clock is slipping" over discarded
    /// pre-call audio. Roughly two seconds of it, on every outgoing call.
    consuming: AtomicBool,
    /// Where this ring's traffic and its evictions are counted (see [`probe`]). An
    /// eviction here is audio nobody ever hears, and it used to be entirely silent.
    pushed: &'static probe::Counter,
    dropped: &'static probe::Counter,
}

impl<T> FrameRing<T> {
    fn new(
        cap: usize,
        pushed: &'static probe::Counter,
        dropped: &'static probe::Counter,
    ) -> Arc<Self> {
        Arc::new(Self {
            q: Mutex::new(VecDeque::with_capacity(cap)),
            cap,
            consuming: AtomicBool::new(false),
            pushed,
            dropped,
        })
    }

    /// Append a frame, evicting the oldest when full. Called from audio callbacks and
    /// from the engine task; the critical section is a move of one 20 ms frame.
    pub(crate) fn push(&self, frame: T) {
        if let Ok(mut q) = self.q.lock() {
            self.pushed.bump();
            let counts = self.consuming.load(Ordering::Relaxed);
            while q.len() >= self.cap {
                q.pop_front();
                if counts {
                    self.dropped.bump();
                }
            }
            q.push_back(frame);
        }
    }

    fn pop(&self) -> Option<T> {
        self.consuming.store(true, Ordering::Relaxed);
        self.q.lock().ok().and_then(|mut q| q.pop_front())
    }

    fn len(&self) -> usize {
        self.q.lock().map(|q| q.len()).unwrap_or(0)
    }

    /// Discard the oldest frames down to `keep`, returning how many went. Used to shed
    /// audio that is stale rather than merely queued — pre-answer capture, and the front
    /// of a late burst the jitter buffer has decided not to pay latency for.
    ///
    /// Deliberately **not** counted as a drop: this is a decision, not a loss, and
    /// folding the two together made `play.drop` unreadable — a healthy trim and a ring
    /// overflowing under a burst reported the same number.
    fn trim_to(&self, keep: usize) -> usize {
        let mut n = 0;
        if let Ok(mut q) = self.q.lock() {
            while q.len() > keep {
                q.pop_front();
                n += 1;
            }
        }
        n
    }
}

/// Peer screen-share audio into the playout mixer (see [`crate::media_shell::ShellSink`]).
pub type AuxSink = Arc<FrameRing<[i16; SCREEN_AUDIO_SAMPLES]>>;

/// The engine-side endpoints. Dropping it (or the stop flag) ends the audio thread.
pub struct ShellAudio {
    cap: Arc<FrameRing<[i16; SAMPLES_PER_FRAME]>>,
    play: Arc<FrameRing<[i16; SAMPLES_PER_FRAME]>>,
    /// The playout side is rebuilding its cushion and the device is being fed silence.
    /// Written by whichever half owns the [`Jitter`] (the cpal callback on the desktop,
    /// the pump thread on Android); read by [`AudioIo::playout_queued`].
    starving: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
}

impl Drop for ShellAudio {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        end_timer_period();
    }
}

impl AudioIo for ShellAudio {
    fn read_frame(&mut self, buf: &mut [i16; SAMPLES_PER_FRAME]) -> bool {
        match self.cap.pop() {
            Some(frame) => {
                *buf = frame;
                true
            }
            None => false, // warming up / device hiccup → engine sends silence
        }
    }

    fn write_frame(&mut self, frame: &[i16; SAMPLES_PER_FRAME]) {
        self.play.push(*frame);
    }

    fn playout_queued(&self) -> Option<usize> {
        // While the jitter buffer is rebuilding its cushion the speaker is getting
        // silence, whatever is nominally queued behind it — and silence in the middle of
        // someone's sentence is exactly what the concealer exists to replace. Reporting
        // the raw ring depth here is what let a gap be bridged by a single concealed
        // frame and then 60 ms of digital nothing: the first conceal pushed the depth to
        // one, and one is not zero, so the engine stopped.
        if self.starving.load(Ordering::Relaxed) {
            return Some(0);
        }
        Some(self.play.len())
    }

    fn drop_stale_capture(&mut self) {
        self.cap.trim_to(CAPTURE_CUSHION);
    }
}

#[cfg(target_os = "windows")]
fn begin_timer_period() {
    timer_period::begin();
}
#[cfg(target_os = "windows")]
fn end_timer_period() {
    timer_period::end();
}
#[cfg(not(target_os = "windows"))]
fn begin_timer_period() {}
#[cfg(not(target_os = "windows"))]
fn end_timer_period() {}

/// Call a stream builder monomorphised for whatever sample format the device picked.
///
/// Every format cpal can hand out is listed on purpose: a device format missing from
/// this match is not a degraded call, it is a **dead** one (the stream is never built,
/// both directions go silent), and the format a host reports is not something we get to
/// choose. PipeWire boxes hand the PulseAudio host `I32` — the omission that made every
/// Linux call silent in both directions.
macro_rules! build_for_format {
    ($fmt:expr, $build:ident, ($($arg:expr),* $(,)?)) => {{
        use cpal::SampleFormat as F;
        match $fmt {
            F::I8 => $build::<i8>($($arg),*),
            F::I16 => $build::<i16>($($arg),*),
            F::I32 => $build::<i32>($($arg),*),
            F::I64 => $build::<i64>($($arg),*),
            F::U8 => $build::<u8>($($arg),*),
            F::U16 => $build::<u16>($($arg),*),
            F::U32 => $build::<u32>($($arg),*),
            F::U64 => $build::<u64>($($arg),*),
            F::F32 => $build::<f32>($($arg),*),
            F::F64 => $build::<f64>($($arg),*),
            other => Err(format!("unsupported sample format {other:?}")),
        }
    }};
}
pub(crate) use build_for_format;

/// Start capture + playout. Returns the engine-side [`ShellAudio`] plus the aux (peer
/// screen-audio) ring for the sink, or a human-readable error.
///
/// Blocks until the audio thread has actually built and started both streams: a call
/// whose audio never came up must fail loudly at `call_start` (with the device error),
/// not connect and sit silent. The caller runs this on a blocking task concurrently
/// with the room join, so the wait costs nothing.
pub fn start() -> Result<(ShellAudio, AuxSink), String> {
    let cap = FrameRing::new(CAPTURE_RING_FRAMES, &probe::CAP_PUSH, &probe::CAP_DROP);
    let play = FrameRing::new(PLAYOUT_RING_FRAMES, &probe::PLAY_PUSH, &probe::PLAY_DROP);
    // Same depth as voice: the mixer takes one of each per 20 ms step, so a shallower aux
    // ring would evict shared audio while the voice it is summed with was still buffered.
    let aux = FrameRing::new(PLAYOUT_RING_FRAMES, &probe::AUX_PUSH, &probe::AUX_DROP);
    let stop = Arc::new(AtomicBool::new(false));
    // True until the playout side has built its first cushion, which it has not.
    let starving = Arc::new(AtomicBool::new(true));
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();

    begin_timer_period();
    let thread = {
        let (cap, play, aux, stop) = (cap.clone(), play.clone(), aux.clone(), stop.clone());
        let starving = starving.clone();
        std::thread::Builder::new()
            .name("sona-call-audio".into())
            .spawn(move || audio_thread(cap, play, aux, starving, stop, ready_tx))
    };
    if let Err(e) = thread {
        end_timer_period();
        return Err(e.to_string());
    }

    // The thread reports once, either way; a disconnect means it panicked before that.
    match ready_rx.recv() {
        Ok(Ok(())) => {}
        Ok(Err(e)) => {
            end_timer_period();
            return Err(e);
        }
        Err(_) => {
            end_timer_period();
            return Err("audio thread failed to start".into());
        }
    }

    Ok((
        ShellAudio {
            cap,
            play,
            starving,
            stop,
        },
        aux,
    ))
}

/// Hosts to try for the call, best first.
///
/// Linux: ALSA before whatever `default_host()` picks. Enabling cpal's `pulseaudio`
/// feature (for screen-share monitor sources, which ALSA cannot enumerate) silently
/// changed `default_host()` to PulseAudio for *everything*, and that host is wrong for
/// telephony: its first playout callback asks for a two-second prefill, i.e. two seconds
/// of latency welded onto every call. ALSA's `default` PCM routes into PipeWire/Pulse
/// anyway, so this keeps the audio server's routing and drops the buffering. Pulse stays
/// as the fallback for boxes with no working ALSA `default` (no pipewire-alsa, no
/// libasound pulse plugin).
#[cfg(not(target_os = "android"))]
fn call_hosts() -> Vec<cpal::Host> {
    // Annotated: everywhere but Linux the `cfg` block below is compiled out, leaving
    // nothing to infer the element type from until the push after it.
    let mut hosts: Vec<cpal::Host> = Vec::new();
    #[cfg(target_os = "linux")]
    if let Ok(alsa) = cpal::host_from_id(cpal::HostId::Alsa) {
        hosts.push(alsa);
    }
    let default = cpal::default_host();
    if !hosts.iter().any(|h| h.id() == default.id()) {
        hosts.push(default);
    }
    hosts
}

#[cfg(not(target_os = "android"))]
fn audio_thread(
    cap: Arc<FrameRing<[i16; SAMPLES_PER_FRAME]>>,
    play: Arc<FrameRing<[i16; SAMPLES_PER_FRAME]>>,
    aux: Arc<FrameRing<[i16; SCREEN_AUDIO_SAMPLES]>>,
    starving: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    ready: std::sync::mpsc::Sender<Result<(), String>>,
) {
    // Open once, then supervise: hold the streams until the call ends, rebuilding them
    // in place whenever the user pins a different microphone or output.
    let mut epoch = DEVICE_EPOCH.load(Ordering::SeqCst);
    let mut last_health = std::time::Instant::now();
    // Mirrored before the baseline, not just before each report: a baseline taken from
    // the previous call's last mirror is a baseline from the wrong call.
    probe::mirror_engine();
    let mut health_base = probe::snapshot();
    // Has a single decoded frame ever arrived this session? Until it has, the peer simply
    // is not in the room yet and silence from them is not a fault.
    let mut heard_peer = false;
    let mut streams = match open_streams(&cap, &play, &aux, &starving, &stop) {
        Ok(s) => {
            let _ = ready.send(Ok(()));
            Some(s)
        }
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    while !stop.load(Ordering::Relaxed) {
        let now = DEVICE_EPOCH.load(Ordering::SeqCst);
        if now != epoch {
            epoch = now;
            // Release the old devices FIRST: many backends refuse to open a device
            // that is still held, and "pin the device I am already on" must not fail.
            drop(streams.take());
            // A rebuilt stream starts with an empty device buffer and no cushion.
            starving.store(true, Ordering::Relaxed);
            match open_streams(&cap, &play, &aux, &starving, &stop) {
                Ok(s) => streams = Some(s),
                // Nothing to fall back to that hasn't already been tried (the last
                // attempt inside open_streams ignores the pin) — stay silent and retry
                // on the next change rather than kill a live call.
                Err(e) => crate::diag!("[call] audio device switch failed: {e}"),
            }
        }
        if last_health.elapsed() >= std::time::Duration::from_secs(5) {
            last_health = std::time::Instant::now();
            // Only speaks up when a direction is dead, so a healthy call stays silent in
            // the log and a broken one names which half broke.
            if let Some(line) = probe::voice_health_since(&health_base, &mut heard_peer) {
                crate::diag!("[call] {line}");
            }
            // The full picture, printed whether or not anything looks wrong. The two
            // reports above can *both* stay silent through a call that is chopping
            // steadily — one only speaks when a direction is dead, the other only names
            // what was lost — which is exactly what happened on 2026-08-02 and cost a
            // round of testing.
            probe::mirror_engine();
            crate::diag!("[call] {}", probe::voice_report_since(&health_base));
            // The transport's own account, when it keeps one. On QUIC this is what
            // separates "the wire dropped our audio" from "the transport never sent it" —
            // a datagram send that returned Ok has been queued, not transmitted.
            if let Some(line) = client_core::call::take_transport_stats() {
                crate::diag!("[call] {line}");
            }
            // Whether the microphone's echo canceller has found an echo and what it is
            // doing about it. Locally a working canceller and an idle one sound the same.
            if let Some(line) = echo::report() {
                crate::diag!("[call] {line}");
            }
            // And what our own video is doing on the way out — the rung the link was
            // judged to carry, whether anything is queued, how many frames were held
            // back. A share that "lags" is this machine's uplink, the far machine, or
            // the display path, and this is the line that says which.
            for line in client_core::media::take_video_stats() {
                crate::diag!("[call] {line}");
            }
            health_base = probe::snapshot();
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    drop(streams);
}

/// Build capture + playout, trying each host in turn.
///
/// Three attempts. The first two honour the pinned devices; a reconnect (or an instant
/// re-dial) builds the new session's streams while the previous one is still tearing
/// its devices down, and a capture device caught mid-release reports "busy" — a second
/// attempt a moment later succeeds, where failing outright would end an otherwise fine
/// call. The last attempt drops the pin: a call on the platform default beats no call
/// because a pinned device is wedged or gone.
#[cfg(not(target_os = "android"))]
fn open_streams(
    cap: &Arc<FrameRing<[i16; SAMPLES_PER_FRAME]>>,
    play: &Arc<FrameRing<[i16; SAMPLES_PER_FRAME]>>,
    aux: &Arc<FrameRing<[i16; SCREEN_AUDIO_SAMPLES]>>,
    starving: &Arc<AtomicBool>,
    stop: &Arc<AtomicBool>,
) -> Result<(cpal::Stream, cpal::Stream), String> {
    let mut errors = Vec::<String>::new();
    for attempt in 0..3 {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_millis(250));
            errors.clear();
        }
        if stop.load(Ordering::Relaxed) {
            break; // the call is already gone; nothing to retry for
        }
        let pinned = attempt < 2;
        for host in call_hosts() {
            match build_duplex(&host, pinned, cap, play, aux, starving) {
                Ok(streams) => return Ok(streams),
                Err(e) => errors.push(format!("{}: {e}", host.id().name())),
            }
        }
    }
    Err(if errors.is_empty() {
        "no audio host available".into()
    } else {
        errors.join("; ")
    })
}

/// On the PulseAudio host, name the buffer size rather than letting the server pick it.
///
/// `BufferSize::Default` reaches PulseAudio as a `BufferAttr` of all-`u32::MAX` — the
/// protocol's "server, you decide" — and PulseAudio decides in *seconds*. That is why
/// [`call_hosts`] prefers ALSA in the first place, but Pulse is still the fallback for a
/// box with no working ALSA `default`, and there it welds seconds of latency onto the
/// call. Measured on the share-capture path, which had no such fallback and so wore the
/// whole fault for six releases: a rock-steady 2.012 s, cut to 32 ms by asking for one
/// frame. See [`crate::media_shell::sysaudio`] for the full measurement.
///
/// Deliberately *only* that host. The ALSA path already runs ~10 ms periods, Windows and
/// macOS were never affected, and a working low-latency path is not worth disturbing to
/// fix one that is not on it.
#[cfg(not(target_os = "android"))]
fn host_config(
    #[allow(unused_mut)] mut cfg: cpal::StreamConfig,
    host: cpal::HostId,
) -> cpal::StreamConfig {
    // `HostId::PulseAudio` only exists where cpal builds that host at all.
    #[cfg(target_os = "linux")]
    if host == cpal::HostId::PulseAudio {
        cfg.buffer_size = cpal::BufferSize::Fixed(SAMPLES_PER_FRAME as u32);
    }
    #[cfg(not(target_os = "linux"))]
    let _ = host;
    cfg
}

/// Build and start capture + playout on the pinned devices, falling back to this
/// host's defaults for whichever side is not pinned (or whose pin has gone away).
#[cfg(not(target_os = "android"))]
fn build_duplex(
    host: &cpal::Host,
    pinned: bool,
    cap: &Arc<FrameRing<[i16; SAMPLES_PER_FRAME]>>,
    play: &Arc<FrameRing<[i16; SAMPLES_PER_FRAME]>>,
    aux: &Arc<FrameRing<[i16; SCREEN_AUDIO_SAMPLES]>>,
    starving: &Arc<AtomicBool>,
) -> Result<(cpal::Stream, cpal::Stream), String> {
    // ── Capture: device format → mono f32 → 48 kHz → RNNoise (when enabled) → i16
    //    frames → engine.
    fn build_capture<T>(
        device: &cpal::Device,
        cfg: cpal::StreamConfig,
        in_ch: usize,
        in_rate: u32,
        cap: Arc<FrameRing<[i16; SAMPLES_PER_FRAME]>>,
    ) -> Result<cpal::Stream, String>
    where
        T: cpal::SizedSample,
        f32: cpal::FromSample<T>,
    {
        use nnnoiseless::DenoiseState;
        let mut mono = Vec::<f32>::new();
        let mut at48 = Vec::<f32>::new();
        let mut rs = Resampler::new();
        // Noise suppression (gated by NOISE_SUPPRESSION): RNNoise runs on 10 ms blocks
        // (480 samples) in i16-range floats, exactly half an engine frame — no extra
        // buffering layer. When toggled off the samples pass through the same chunking
        // untouched, so flipping mid-call never disturbs the framing.
        let mut denoise = DenoiseState::new();
        let mut dn_in = Vec::<f32>::new();
        let mut dn_out = [0f32; DenoiseState::FRAME_SIZE];
        let mut pending = Vec::<i16>::new();
        // Echo cancellation, ahead of noise suppression (the order every voice stack
        // uses: the canceller wants the microphone as the room delivered it). Same
        // 10 ms blocks as RNNoise, so it adds no framing of its own. See [`echo`].
        let mut canceller = echo::MicEcho::new();
        let reference = crate::aec::reference();
        let mut ec_in = Vec::<f32>::new();
        device
            .build_input_stream(
                cfg,
                move |data: &[T], _| {
                    use cpal::Sample as _;
                    mono.clear();
                    for frame in data.chunks(in_ch) {
                        let sum: f32 = frame.iter().map(|s| f32::from_sample(*s)).sum();
                        mono.push(sum / in_ch as f32);
                    }
                    rs.process(&mono, in_rate, SAMPLE_RATE, &mut at48);
                    ec_in.extend(at48.iter().map(|s| s.clamp(-1.0, 1.0)));
                    while ec_in.len() >= echo::BLOCK {
                        let mut block = [0f32; echo::BLOCK];
                        block.copy_from_slice(&ec_in[..echo::BLOCK]);
                        ec_in.drain(..echo::BLOCK);
                        canceller.process(&mut block, reference);
                        dn_in.extend(block.iter().map(|s| s.clamp(-1.0, 1.0) * 32767.0));
                    }
                    while dn_in.len() >= DenoiseState::FRAME_SIZE {
                        if NOISE_SUPPRESSION.load(Ordering::Relaxed) {
                            denoise.process_frame(&mut dn_out, &dn_in[..DenoiseState::FRAME_SIZE]);
                        } else {
                            dn_out.copy_from_slice(&dn_in[..DenoiseState::FRAME_SIZE]);
                        }
                        dn_in.drain(..DenoiseState::FRAME_SIZE);
                        pending.extend(dn_out.iter().map(|s| s.clamp(-32768.0, 32767.0) as i16));
                    }
                    while pending.len() >= SAMPLES_PER_FRAME {
                        let mut frame = [0i16; SAMPLES_PER_FRAME];
                        frame.copy_from_slice(&pending[..SAMPLES_PER_FRAME]);
                        pending.drain(..SAMPLES_PER_FRAME);
                        cap.push(frame);
                    }
                },
                |e| crate::diag!("[call] capture error: {e}"),
                None,
            )
            .map_err(|e| format!("capture: {e}"))
    }

    // ── Playout: engine frames (48 kHz mono voice + 48 kHz stereo peer screen audio)
    //    mixed, then taken to device rate/channels. ──
    fn build_playout<T>(
        device: &cpal::Device,
        cfg: cpal::StreamConfig,
        out_ch: usize,
        out_rate: u32,
        play: Arc<FrameRing<[i16; SAMPLES_PER_FRAME]>>,
        aux: Arc<FrameRing<[i16; SCREEN_AUDIO_SAMPLES]>>,
        starving: Arc<AtomicBool>,
    ) -> Result<cpal::Stream, String>
    where
        T: cpal::SizedSample + cpal::FromSample<f32>,
    {
        let mut queue = Vec::<f32>::new(); // mono at device rate, pending output
        let mut frame48 = Vec::<f32>::new();
        let mut updev = Vec::<f32>::new();
        let mut rs = Resampler::new();
        // How deep to hold the queue, and whether it is deep enough to play from yet.
        // Adaptive: see [`Jitter`].
        let mut jit = Jitter::new();
        // Echo reference (see `crate::aec`): this stream owns the published timeline
        // until a newer one claims it, and wipes it when its callback is dropped.
        let reference = crate::aec::reference();
        let claim = crate::aec::Claim::take();
        let token = claim.token();
        // 48 kHz-domain samples the device has pulled but the mixer had nothing for.
        // Underruns and the pre-fill cushion are played as silence; the reference has
        // to contain those stretches or it drifts against the capture by their length.
        let mut owed = 0.0f64;
        device
            .build_output_stream(
                cfg,
                move |data: &mut [T], _| {
                    let _held = &claim;
                    let needed = data.len() / out_ch;
                    probe::PLAYOUT_CB.bump();
                    probe::PLAYOUT_DEMAND
                        .add((needed as f64 * SAMPLE_RATE as f64 / out_rate as f64) as u64);
                    owed += needed as f64 * SAMPLE_RATE as f64 / out_rate as f64;
                    // The card names its own period, and the cushion has to cover it or
                    // it is drained on every callback. Recomputed each time rather than
                    // once: cpal does not promise a constant buffer size, and this is
                    // three integer ops.
                    jit.cover_period(
                        ((needed as u64 * SAMPLE_RATE as u64 / out_rate as u64)
                            .div_ceil(SAMPLES_PER_FRAME as u64)) as usize,
                    );
                    // A burst that arrived all at once after a stall on the far side is
                    // delay, not audio: shed the front of it rather than carry it for the
                    // rest of the call. Both rings, because the mixer steps them together.
                    let (vd, ad) = (play.len(), aux.len());
                    if jit.overrun(vd.max(ad)) > 0 {
                        let keep = jit.keep();
                        if vd > keep {
                            probe::PLAYOUT_TRIM.add(play.trim_to(keep) as u64);
                        }
                        if ad > keep {
                            probe::PLAYOUT_TRIM.add(aux.trim_to(keep) as u64);
                        }
                    }
                    probe::publish_jitter(jit.rearm(), jit.allow());
                    let mut armed = jit.armed(vd.max(ad));
                    // Publish before the mixing loop as well as after it: the engine may
                    // read this between two callbacks, and a cushion that has just been
                    // built is playable now, not next callback.
                    starving.store(!armed, Ordering::Relaxed);
                    while armed && queue.len() < needed {
                        // One 20 ms step: voice and/or screen audio, summed at 48 kHz
                        // (stereo aux downmixed — the voice path is mono end-to-end).
                        let voice = play.pop();
                        let aux_frame = aux.pop();
                        if voice.is_none() && aux_frame.is_none() {
                            probe::PLAYOUT_UNDERRUN.bump();
                            // Pad the rest of this callback with silence, re-cushion, and
                            // hold a deeper queue next time — a link that ran dry once
                            // will do it again at the same depth.
                            jit.underran();
                            armed = false;
                            // The engine's concealer keys off this: while it is set, its
                            // 20 ms tick synthesises audio into the ring instead of
                            // leaving the cushion to be rebuilt out of silence.
                            starving.store(true, Ordering::Relaxed);
                            break;
                        }
                        jit.released();
                        if voice.is_some() {
                            probe::PLAY_POP.bump();
                        }
                        if aux_frame.is_some() {
                            probe::AUX_POP.bump();
                        }
                        frame48.clear();
                        // The listener's volume for the shared audio, applied to the aux
                        // contribution only — the peer's voice is a separate control and
                        // must not move when someone turns a screen share down.
                        //
                        // Read once per 20 ms frame rather than per sample: this runs in
                        // an audio callback, and it is the same value for the whole frame.
                        // The same curve the voice path uses, so a percentage means the
                        // same loudness change wherever it is shown.
                        let share = client_core::call::gain_factor(share_audio_gain());
                        for i in 0..SAMPLES_PER_FRAME {
                            let v = voice.map_or(0.0, |f| f[i] as f32 / 32768.0);
                            let a = aux_frame.map_or(0.0, |f| {
                                (f[2 * i] as f32 + f[2 * i + 1] as f32) / 2.0 / 32768.0
                            });
                            frame48.push((v + a * share).clamp(-1.0, 1.0));
                        }
                        // Publish before the device resampler: this is exactly what the
                        // machine is about to play, in the engine's own 48 kHz domain.
                        reference.publish(token, &frame48);
                        probe::REF_REAL.add(frame48.len() as u64);
                        owed -= SAMPLES_PER_FRAME as f64;
                        rs.process(&frame48, SAMPLE_RATE, out_rate, &mut updev);
                        queue.extend_from_slice(&updev);
                    }
                    if owed >= 1.0 {
                        reference.publish_silence(token, owed as usize);
                        probe::REF_SILENCE.add(owed as u64);
                        owed -= owed.floor();
                    }
                    for (i, frame) in data.chunks_mut(out_ch).enumerate() {
                        let s = queue.get(i).copied().unwrap_or(0.0);
                        for ch in frame.iter_mut() {
                            *ch = <T as cpal::FromSample<f32>>::from_sample_(s);
                        }
                    }
                    let consumed = needed.min(queue.len());
                    queue.drain(..consumed);
                },
                |e| crate::diag!("[call] playout error: {e}"),
                None,
            )
            .map_err(|e| format!("playout: {e}"))
    }

    let input = pinned
        .then(|| pinned_device(true))
        .flatten()
        .or_else(|| host.default_input_device())
        .ok_or("no microphone available")?;
    let in_cfg = input
        .default_input_config()
        .map_err(|e| format!("microphone config: {e}"))?;
    let output = pinned
        .then(|| pinned_device(false))
        .flatten()
        .or_else(|| host.default_output_device())
        .ok_or("no audio output available")?;
    let out_cfg = output
        .default_output_config()
        .map_err(|e| format!("output config: {e}"))?;
    // Name the device the call actually plays into, and at what rate.
    //
    // This is half of a comparison: the screen-share capture logs the source it monitors
    // (see `media_shell::sysaudio`). If the two are not the same device, the echo
    // canceller is being handed a reference for one signal and asked to find it in
    // another — which is indistinguishable, from inside the canceller, from an echo that
    // simply is not there, and a whole test round was spent unable to tell those apart.
    // The microphone too, for the same reason and one more: "I couldn't hear him" and "he
    // couldn't hear me" are different faults on different machines, and with only the
    // playout device logged a one-directional call could not be attributed at all. A
    // capture device that opens and delivers silence looks, from every other vantage point,
    // exactly like a peer who is not sending.
    {
        use cpal::traits::DeviceTrait;
        let name = input
            .id()
            .map(|i| i.id().to_string())
            .unwrap_or_else(|_| "<unnamed>".into());
        crate::diag!(
            "[media] call capture device: {name} @ {} Hz, {} ch",
            in_cfg.sample_rate(),
            in_cfg.channels()
        );
    }
    {
        use cpal::traits::DeviceTrait;
        let name = output
            .id()
            .map(|i| i.id().to_string())
            .unwrap_or_else(|_| "<unnamed>".into());
        devices::note_playout(&name);
        crate::diag!(
            "[media] call playout device: {name} @ {} Hz, {} ch",
            out_cfg.sample_rate(),
            out_cfg.channels()
        );
    }

    let framed = |cfg: &cpal::SupportedStreamConfig| host_config((*cfg).into(), host.id());

    let in_stream = build_for_format!(
        in_cfg.sample_format(),
        build_capture,
        (
            &input,
            framed(&in_cfg),
            in_cfg.channels() as usize,
            in_cfg.sample_rate(),
            cap.clone(),
        )
    )?;
    let out_stream = build_for_format!(
        out_cfg.sample_format(),
        build_playout,
        (
            &output,
            framed(&out_cfg),
            out_cfg.channels() as usize,
            out_cfg.sample_rate(),
            play.clone(),
            aux.clone(),
            starving.clone(),
        )
    )?;

    in_stream
        .play()
        .map_err(|e| format!("capture start: {e}"))?;
    out_stream
        .play()
        .map_err(|e| format!("playout start: {e}"))?;
    Ok((in_stream, out_stream))
}

#[cfg(test)]
mod tests;
