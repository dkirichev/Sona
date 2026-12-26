//! One pair leg of a group call, on the session loop's side: its socket, its voice, and —
//! once its peer has shown `gshare1` — everything a 1:1 call's socket loop does for its one
//! peer beyond voice, for this pair: track on/off both ways, probes and their answers,
//! reports on what arrives of the peer's camera or screen, keyframe requests, the peer's
//! share audio, `want` (viewer) and `serving` (sharer), and the decode task for the peer's
//! video. Of our camera a peer is told only once it has shown `gcam1`.
//!
//! **A leg whose peer has not shown `gshare1` carries `run_group_call`'s bytes and nothing
//! else.** Every control cell leaves through one method ([`Leg::control`]), which seals
//! through `group::control::seal_for` and needs the leg's reliable-send task — which exists
//! only once the peer is capable, in the room, and the relay takes video ([`Leg::v2`]).
//! The share's sound needs the same; our video needs the encode task to have been given the
//! leg (`share::LinkMsg::Add`), which happens at the same moment. Until then the leg is a
//! voice leg: one v1 frame per tick while its peer is in the room.
//!
//! What it learns of the peer it keeps per leg (the control sequences start again on a new
//! leg); what the session keeps per member device across legs — what we ask of its streams,
//! what it asked of ours, its id in our Fans — is in [`Peers`].

use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::{oneshot, watch};

use super::control::LegCaps;
use super::peer::{Decoding, SharedSink};
use super::share::{LinkMsg, LinkShared};
use super::voice::LegVoice;
use super::want::{Asked, Focus, Newest, Served, Told, Watching};
use crate::call::CallWireEvent;
use crate::callmedia::{CellSender, LossySender};
use crate::groupcall::GroupLeg;
use crate::groupshare::api::{GroupMediaEvent, GroupMediaShared, Layer};
use crate::media::decode::{self, DecodeMsg};
use crate::media::preview::{Inbox, Preview};
use crate::media::sharerx::{ShareAudioRx, Waiting};
use crate::media::{
    classify, peer_slot, ControlMsg, Feedback, MediaToggles, Track, TrackOpen, TrackSeal, WireClass,
};
use crate::Result;

mod duties;

/// What reaches the session loop about a leg: its socket's events, and its decode task's.
pub(crate) enum LegIn {
    Wire(CallWireEvent),
    /// A cell of the peer's video opened (`decode::Opened`).
    Opened(decode::Opened),
    /// The decoder lost its place: ask the peer for a keyframe.
    KeyReq(Track),
    /// A frame was decoded of a stream that is not watched here: its preview.
    Unwatched(Track, Preview),
}

/// What the session keeps per member device, across its legs.
#[derive(Default)]
pub(super) struct Peers {
    /// Its id in our share's Fan: stable for the call, so a leg that comes back is the
    /// same viewer (`media::fan`, "a leg that drops and comes back").
    ids: HashMap<String, u32>,
    /// What it asked of our camera and our screen (`want`, in control-sequence order per
    /// leg).
    asked: HashMap<String, [Asked; 2]>,
    /// What we ask of its camera and its screen (`Viewing::Watch`).
    watching: HashMap<String, Watching>,
    /// How our page shows its share (one per sharer whose share is on; `Viewing::Stage`).
    focus: HashMap<String, Focus>,
    /// Members whose tile is owed a `video_off`: the sink was busy when their camera or
    /// share ended here (see [`Ctx::video_off`]).
    offs: Vec<(String, Track)>,
}

/// Our two video tracks, and the peer's, by their slot ([`peer_slot`]).
const VIDEO: [Track; 2] = [Track::Camera, Track::Screen];

impl Peers {
    pub(super) fn fan_id(&mut self, peer_key: &str) -> u32 {
        let next = self.ids.len() as u32;
        *self.ids.entry(peer_key.to_string()).or_insert(next)
    }

    /// The tiles owed a `video_off`, if the sink is free now (each tick).
    pub(super) fn deliver_offs(&mut self, sink: &SharedSink) {
        if self.offs.is_empty() {
            return;
        }
        match sink.try_lock() {
            Ok(mut s) => {
                for (peer_key, track) in self.offs.drain(..) {
                    s.video_off(&peer_key, track);
                }
            }
            Err(std::sync::TryLockError::WouldBlock) => {}
            Err(std::sync::TryLockError::Poisoned(_)) => self.offs.clear(),
        }
    }

    /// The call is over: every tile still owed one, waiting for the sink.
    pub(super) fn deliver_offs_now(&mut self, sink: &SharedSink) {
        if let Ok(mut s) = sink.lock() {
            for (peer_key, track) in self.offs.drain(..) {
                s.video_off(&peer_key, track);
            }
        }
    }

    /// `peer_key` announced `track` anew: a `video_off` still owed for the last one would
    /// take the new one's tile down.
    pub(super) fn owes_no_off(&mut self, peer_key: &str, track: Track) {
        self.offs.retain(|(k, t)| k != peer_key || *t != track);
    }

    /// A new leg to `peer_key`: what is said in sequence starts again on it.
    pub(super) fn restarted(&mut self, peer_key: &str) {
        for asked in self.asked.get_mut(peer_key).into_iter().flatten() {
            asked.restarted();
        }
        if let Some(watching) = self.watching.get_mut(peer_key) {
            watching.restarted();
        }
        if let Some(focus) = self.focus.get_mut(peer_key) {
            focus.restarted();
        }
    }
}

/// What every leg's handlers work with: the call's shared state and the session's.
pub(super) struct Ctx<'a> {
    pub(super) shared: &'a GroupMediaShared,
    pub(super) events: &'a UnboundedSender<GroupMediaEvent>,
    pub(super) sink: &'a SharedSink,
    pub(super) links: &'a UnboundedSender<LinkMsg>,
    pub(super) back: &'a UnboundedSender<(u64, LegIn)>,
    pub(super) peers: &'a mut Peers,
}

impl Ctx<'_> {
    fn toggles(&self) -> &MediaToggles {
        &self.shared.toggles
    }

    /// `peer_key`'s `track` is over here: its tile comes down (`video_off`) — now if the sink
    /// is free, else at the next tick ([`Peers::deliver_offs`]). The session loop never
    /// waits on the sink: a decode task holds it while it scales a frame for the page, and
    /// a voice tick behind it would be late for every member.
    fn video_off(&mut self, peer_key: &str, track: Track) {
        video_off(self.sink, self.peers, peer_key, track);
    }
}

/// See [`Ctx::video_off`].
fn video_off(sink: &SharedSink, peers: &mut Peers, peer_key: &str, track: Track) {
    match sink.try_lock() {
        Ok(mut s) => s.video_off(peer_key, track),
        Err(std::sync::TryLockError::WouldBlock) => {
            if !peers.offs.iter().any(|(k, t)| k == peer_key && *t == track) {
                peers.offs.push((peer_key.to_string(), track));
            }
        }
        Err(std::sync::TryLockError::Poisoned(_)) => {}
    }
}

/// The track keys of a pair beyond voice, derived as the leg starts (as a 1:1 session
/// derives them up front): ours to seal, the peer's to open. The camera's and the screen's
/// seals go to the encode task, and the peer's video opens to the decode task, when each
/// starts.
struct Keys {
    ctl_seal: TrackSeal,
    ctl_open: TrackOpen,
    sa_seal: TrackSeal,
    sa_open: TrackOpen,
    video_seal: Option<[TrackSeal; 2]>,
    video_open: Option<(TrackOpen, TrackOpen)>,
}

/// The leg's reliable-send task, and what the encode task tells the session of it.
struct LinkHandle {
    ctrl_tx: UnboundedSender<Vec<Vec<u8>>>,
    shared: Arc<LinkShared>,
    _stop: watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for LinkHandle {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Probes of whether the peer reports on our video (the 1:1 socket loop's).
#[derive(Default)]
struct Probe {
    seq: u32,
    sent: Option<(u32, Instant)>,
    due: Option<Instant>,
    left: u8,
    owed: Option<u32>,
    answered: Option<Instant>,
}

/// What this leg put on the wire, by kind (logged as the leg ends: a leg to a member
/// without `gshare1` must show voice and nothing else).
#[derive(Default, Clone, Copy)]
pub(super) struct Sent {
    pub(super) voice: u64,
    pub(super) control: u64,
    pub(super) sound: u64,
}

/// See the module docs.
pub(super) struct Leg {
    pub(super) id: u64,
    pub(super) peer_key: String,
    fan_id: u32,
    pub(super) voice: LegVoice,
    lossy: LossySender,
    cells: CellSender,
    /// Dropped, the socket's pump closes the socket.
    _pump: oneshot::Sender<()>,
    pub(super) peer_here: bool,
    relay_media: u8,
    caps: LegCaps,
    /// Ticks until the peer's caps are read again (`PeerCaps`, live).
    caps_in: u32,
    keys: Keys,
    link: Option<LinkHandle>,
    /// A link that was stopped is never started again on this leg: its video tracks'
    /// seals went with it, and a seal is never derived twice for one key.
    link_spent: bool,
    dec: Option<Decoding>,
    sa_rx: Option<ShareAudioRx>,
    sa_waiting: Waiting,
    feedback: Arc<Mutex<Feedback>>,
    /// Which of our tracks the peer was told are on: camera, screen, screen audio.
    sent_on: [bool; 3],
    probe: Probe,
    steering_was: bool,
    peer_speaks_feedback: bool,
    /// Per peer video track (`peer_slot`): the newest cell opened and when; when last
    /// reported on; whether the peer said it is on; when a cell last opened; whether the
    /// shell was told it is on; when the peer said it is off.
    opened: [Option<(u64, Instant)>; 2],
    reported_at: [Option<Instant>; 2],
    report_now: bool,
    peer_declared: [bool; 2],
    peer_seen: [Option<Instant>; 2],
    peer_on: [bool; 2],
    peer_off_at: [Option<Instant>; 2],
    /// Which of the peer's video tracks we ask it for: those are reported on. (One it only
    /// said is on sends nothing there is to report.)
    asks: [bool; 2],
    /// The viewer on this leg as the encode task was last told of it: what it is granted of
    /// our camera and our screen, and whether it has shown `gcam1`.
    granted: Option<([Layer; 2], bool)>,
    /// The control sequence of the last track on/off applied: camera, screen, screen audio.
    track_seq: [Newest; 3],
    told: [Told; 2],
    served: [Served; 2],
    /// The number of the last preview of our camera and our screen that went to the peer
    /// since it last watched it; and the peer's, as they come.
    previewed: [Option<u64>; 2],
    previews: Inbox,
    pub(super) sent: Sent,
}

/// Read the peer's caps every this many ticks (half a second).
const CAPS_EVERY: u32 = 25;

impl Leg {
    /// Take over `leg` as leg `id` of the call; its socket's events go to `back`.
    pub(super) fn new(
        leg: GroupLeg,
        id: u64,
        fan_id: u32,
        back: &UnboundedSender<(u64, LegIn)>,
        toggles: &MediaToggles,
    ) -> Result<Leg> {
        let GroupLeg {
            peer_key,
            mut media,
            key_b64,
            caller,
        } = leg;
        let epoch = Instant::now();
        let voice = LegVoice::new(&key_b64, caller, epoch)?;
        let keys = Keys {
            ctl_seal: TrackSeal::derive(&key_b64, caller, Track::Control)?,
            ctl_open: TrackOpen::derive_unordered(&key_b64, caller, Track::Control)?,
            sa_seal: TrackSeal::derive(&key_b64, caller, Track::ScreenAudio)?,
            sa_open: TrackOpen::derive(&key_b64, caller, Track::ScreenAudio)?,
            video_seal: Some([
                TrackSeal::derive(&key_b64, caller, Track::Camera)?,
                TrackSeal::derive(&key_b64, caller, Track::Screen)?,
            ]),
            video_open: Some((
                TrackOpen::derive(&key_b64, caller, Track::Camera)?,
                TrackOpen::derive(&key_b64, caller, Track::Screen)?,
            )),
        };
        let (lossy, cells) = (media.lossy_sender(), media.cell_sender());
        let (close_tx, mut close_rx) = oneshot::channel::<()>();
        let back = back.clone();
        // The socket's reader: every event to the session loop, until the room ends or the
        // leg is let go (then the socket is closed).
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut close_rx => break,
                    ev = media.next_event() => {
                        let ev = ev.unwrap_or(CallWireEvent::Closed);
                        let done = matches!(ev, CallWireEvent::Closed | CallWireEvent::PeerLeft);
                        if back.send((id, LegIn::Wire(ev))).is_err() || done {
                            break;
                        }
                    }
                }
            }
            media.close().await;
        });
        Ok(Leg {
            id,
            peer_key,
            fan_id,
            voice,
            lossy,
            cells,
            _pump: close_tx,
            peer_here: false,
            relay_media: 1,
            caps: LegCaps::default(),
            caps_in: 0,
            keys,
            link: None,
            link_spent: false,
            dec: None,
            sa_rx: None,
            sa_waiting: Waiting::new(),
            feedback: Arc::default(),
            sent_on: [false; 3],
            probe: Probe::default(),
            steering_was: toggles.video_adaptive.load(Ordering::Relaxed),
            peer_speaks_feedback: false,
            opened: [None; 2],
            reported_at: [None; 2],
            report_now: false,
            peer_declared: [false; 2],
            peer_seen: [None; 2],
            peer_on: [false; 2],
            peer_off_at: [None; 2],
            asks: [false; 2],
            granted: None,
            track_seq: [Newest::default(); 3],
            told: [Told::default(); 2],
            served: [Served::default(); 2],
            previewed: [None; 2],
            previews: Inbox::default(),
            sent: Sent::default(),
        })
    }

    /// This tick's voice frame, sealed for the leg (`run_group_call`'s).
    pub(super) fn send_voice(&mut self, opus: &[u8], muted: bool) -> Result<()> {
        let wire = self.voice.seal(opus, muted)?;
        // A failed send just means the socket is gone: its `Closed` reaps the leg.
        let _ = self.lossy.send(wire);
        self.sent.voice += 1;
        // (The shell's `voice 5 s` line: per leg in a group call.)
        crate::call::note_sent();
        Ok(())
    }

    /// Our voice cadence restarted: what the peer reports of its lateness starts again.
    pub(super) fn voice_restarted(&self) {
        if let Ok(mut fb) = self.feedback.lock() {
            fb.voice_restarted = true;
        }
    }

    /// Is the share's sound going to this leg (the peer was told it is on)?
    pub(super) fn sounding(&self) -> bool {
        self.link.is_some() && self.sent_on[2]
    }

    /// This tick's frame of our share's sound, sealed for the leg.
    pub(super) fn send_sound(&mut self, opus: &[u8]) -> Result<()> {
        let cell = self
            .keys
            .sa_seal
            .seal_padded(opus, crate::media::SCREEN_AUDIO_PLAINTEXT)?;
        let _ = self.lossy.send(cell);
        self.sent.sound += 1;
        Ok(())
    }

    /// Anything beyond voice may go to this peer, and the relay carries it.
    fn v2(&self) -> bool {
        self.caps.capable() && self.relay_media >= 2 && self.peer_here
    }

    /// Seal `msg` for the peer and hand it to the reliable-send task — the one way a
    /// control cell leaves a group leg. Nothing, and `false`, for a peer that has not shown
    /// `gshare1` (`control::seal_for`) or a leg with no reliable path yet.
    fn control(&mut self, msg: &ControlMsg) -> bool {
        let Some(link) = self.link.as_ref() else {
            return false;
        };
        match super::control::seal_for(&self.caps, msg, &mut self.keys.ctl_seal) {
            Some(Ok(cell)) => {
                let _ = link.ctrl_tx.send(vec![cell]);
                self.sent.control += 1;
                true
            }
            _ => false,
        }
    }

    /// One event of the leg's socket. `false`: the leg is over (the peer left, or the
    /// socket closed).
    pub(super) fn wire(&mut self, ev: CallWireEvent, cx: &mut Ctx) -> bool {
        match ev {
            CallWireEvent::Joined { peers, media } => {
                self.relay_media = media;
                self.peer_here = peers >= 2;
            }
            CallWireEvent::PeerJoined => self.peer_here = true,
            CallWireEvent::Frame(wire) => self.frame(wire, cx),
            CallWireEvent::PeerLeft | CallWireEvent::Closed => return false,
        }
        true
    }

    fn frame(&mut self, wire: Vec<u8>, cx: &mut Ctx) {
        match classify(&wire) {
            Some(WireClass::VoiceV1) => {
                if !self.voice.arrived(&wire) {
                    return;
                }
                if !self.voice.connected {
                    self.voice.connected = true;
                    let _ = cx.events.send(GroupMediaEvent::PeerConnected {
                        peer_key: self.peer_key.clone(),
                    });
                }
                if let Some(muted) = self.voice.mic_news() {
                    let _ = cx.events.send(GroupMediaEvent::PeerMic {
                        peer_key: self.peer_key.clone(),
                        muted,
                    });
                }
            }
            Some(WireClass::Cell(Track::Camera | Track::Screen)) => {
                if let Some(dec) = self.decoding(cx) {
                    dec.queued.fetch_add(wire.len(), Ordering::Relaxed);
                    let _ = dec.tx.send(DecodeMsg::Cell(wire));
                }
            }
            Some(WireClass::Cell(Track::ScreenAudio)) => self.sound_in(&wire, cx),
            Some(WireClass::Cell(Track::Control)) => self.control_in(&wire, cx),
            None => {} // not ours — dropped
        }
    }

    /// The decode task for the peer's video, started at its first cell.
    fn decoding(&mut self, cx: &Ctx) -> Option<&Decoding> {
        if self.dec.is_none() {
            let opens = self.keys.video_open.take()?;
            self.dec = Some(Decoding::start(
                self.id,
                &self.peer_key,
                cx.sink,
                opens,
                &cx.shared.viewing,
                cx.back,
            ));
        }
        self.dec.as_ref()
    }

    /// A cell of the peer's share audio. Played only while we ask for its share and it serves
    /// us the full stream (it sends the sound with nothing else; one arriving otherwise is
    /// from a moment ago).
    fn sound_in(&mut self, wire: &[u8], cx: &mut Ctx) {
        // The cell's own sequence, trusted only once it has opened (the AEAD binds it).
        let seq = wire
            .get(1..9)
            .and_then(|b| b.try_into().ok())
            .map(u64::from_be_bytes)
            .unwrap_or(0);
        let Ok(Some(opus)) = self.keys.sa_open.open_cell(wire) else {
            return;
        };
        if self.sa_rx.is_none() {
            self.sa_rx = ShareAudioRx::new().ok();
        }
        let Some(rx) = self.sa_rx.as_mut() else {
            return;
        };
        let screen = peer_slot(Track::Screen);
        let full = self.asks[screen]
            && self.told[screen]
                .now()
                .is_some_and(|(l, _)| l == Layer::Full);
        let now = Instant::now();
        let waiting = &mut self.sa_waiting;
        rx.accept(seq, &opus, |pcm| {
            if full {
                waiting.push(pcm, now);
            }
        });
        // Handed over without waiting for the sink (see `sharerx::Waiting`).
        match cx.sink.try_lock() {
            Ok(mut s) => waiting.drain(now, |pcm| s.screen_audio(&self.peer_key, pcm)),
            Err(std::sync::TryLockError::WouldBlock) => {}
            Err(std::sync::TryLockError::Poisoned(_)) => waiting.clear(),
        }
    }

    /// The leg ends: the encode task lets its pair go, the peer's camera and share come down
    /// (`GroupMediaSink::video_off`), and what it sent is noted.
    pub(super) fn end(mut self, cx: &mut Ctx) {
        if self.link.take().is_some() {
            let _ = cx.links.send(LinkMsg::Remove { leg: self.id });
        }
        for track in VIDEO {
            let i = peer_slot(track);
            if self.peer_on[i] || self.peer_declared[i] {
                cx.video_off(&self.peer_key, track);
            }
        }
        let s = self.sent;
        let q = &self.voice.queue;
        cx.toggles().video_stats.note(format!(
            "group leg to {}: sent {} voice frames, {} control cells, {} share-audio cells{}; \
             its voice: queue ran dry {} times, kept its depth {} times, gave back {} frames",
            self.peer_key,
            s.voice,
            s.control,
            s.sound,
            if self.link_spent {
                "; carried a video path"
            } else {
                "; voice only (no video path)"
            },
            q.dried,
            q.kept,
            q.drained,
        ));
    }
}

#[cfg(test)]
mod tests;
