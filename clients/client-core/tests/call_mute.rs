//! Everyone in a call knows who is muted: each engine's voice frames say whether their
//! microphone is, and the engine at the other end tells its shell (`PeerMic`) — on the first
//! frame it hears and at every change. Through the real relay, over both transports:
//!
//! * a 1:1 call: a mute and an unmute are told within the second, once each; on a link that
//!   loses a tenth of its datagrams the last word is still the right one; a session that
//!   resumes a call says it again by itself;
//! * a group call, on both of its engines: a member who comes in while another has been
//!   muted for a while learns it with the first frame;
//! * a peer that says nothing (a version from before this — `run_call`, which never does)
//!   is told as unknown, never as unmuted, and hears the voice as ever.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use client_core::call::{run_call, AudioIo, CallTicket, SAMPLES_PER_FRAME};
use client_core::groupcall::{run_group_call, GroupCallEvent, GroupLeg};
use client_core::groupshare::api::{
    GroupMediaEvent, GroupMediaIo, GroupMediaShared, GroupMediaSink, Viewing,
};
use client_core::groupshare::run::run_group_media;
use client_core::groupshare::PeerCaps;
use client_core::media::{
    video, MediaEvent, MediaToggles, NoScreenAudio, NoVideo, Track, SCREEN_AUDIO_SAMPLES,
};
use client_core::Client;
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};

mod common;
#[path = "liveness/harness.rs"]
mod harness;
use harness::*;

/// "Within about a second", with room for a debug build on a loaded machine.
const SOON: Duration = Duration::from_secs(5);

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + SOON;
    while !done() {
        assert!(Instant::now() < deadline, "{what}: not within {SOON:?}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// What `end` was told of its peer's microphone, in order.
fn told(end: &End) -> Vec<Option<bool>> {
    let events = end.events.lock().unwrap();
    events
        .iter()
        .filter_map(|(_, e)| match e {
            MediaEvent::PeerMic { muted } => Some(*muted),
            _ => None,
        })
        .collect()
}

fn mute(end: &End, on: bool) {
    end.toggles.muted.store(on, Ordering::Relaxed);
}

// ── 1:1 ──────────────────────────────────────────────────────────────────────────────

async fn a_mute_and_an_unmute_are_told(via: [Via; 2]) {
    let call = Call::up(via, false).await;
    until("the first word", || {
        told(&call.a) == [Some(false)] && told(&call.b) == [Some(false)]
    })
    .await;
    mute(&call.a, true);
    until("the mute", || told(&call.b) == [Some(false), Some(true)]).await;
    // Both at once, and one lifted again.
    mute(&call.b, true);
    until("the other's", || told(&call.a) == [Some(false), Some(true)]).await;
    mute(&call.a, false);
    until("the unmute", || {
        told(&call.b) == [Some(false), Some(true), Some(false)]
    })
    .await;
    // Nothing more is said while nothing changes.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(told(&call.a), [Some(false), Some(true)]);
    assert_eq!(told(&call.b), [Some(false), Some(true), Some(false)]);
    call.hang_up();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_mute_is_told_on_quic() {
    a_mute_and_an_unmute_are_told([Via::Quic, Via::Quic]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_mute_is_told_on_websocket() {
    a_mute_and_an_unmute_are_told([Via::Ws, Via::Ws]).await;
}

/// The network goes while the caller is muted; the resumed session (a fresh room, the same
/// switches, as the shell makes it) says so with its first frame. And the peer unmuted
/// meanwhile: that is what the caller is told, not what the last session left.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_resumed_session_says_it_again() {
    let call = Call::up([Via::Ws, Via::Ws], true).await;
    until("the first word", || {
        told(&call.a) == [Some(true)] && told(&call.b) == [Some(true)]
    })
    .await;
    call.hang_up();
    let room = CallTicket::mint();
    let (path_a, path_b) = (Path::new(), Path::new());
    let a = call.relay.join(&room.call_id, Via::Ws, &path_a).await;
    let b = call.relay.join(&room.call_id, Via::Ws, &path_b).await;
    let a = End::start(a, &room.key_b64, true, true);
    let b = End::start(b, &room.key_b64, false, false);
    until("the first word of the resumed session", || {
        told(&a) == [Some(false)] && told(&b) == [Some(true)]
    })
    .await;
    a.hang_up();
    b.hang_up();
}

/// A tenth of the datagrams lost, the mute pressed again and again: whatever was lost, the
/// last word is what the button says.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lossy_link_does_not_leave_a_wrong_word_standing() {
    let call = Call::up([Via::Quic, Via::Quic], false).await;
    call.a_path.loss(0.1);
    for i in 0..40u64 {
        mute(&call.a, i % 2 == 0);
        tokio::time::sleep(Duration::from_millis(5 + i % 4 * 10)).await;
    }
    for on in [true, false, true] {
        mute(&call.a, on);
        until("the last word", || told(&call.b).last() == Some(&Some(on))).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(told(&call.b).last(), Some(&Some(on)));
    }
    call.hang_up();
}

// ── A peer that says nothing ─────────────────────────────────────────────────────────

/// A version from before this, in `room`: it hears the voice (`heard`) and says nothing of
/// its microphone. Runs until its `stop` is dropped.
struct Old {
    audio: Loud,
    _stop: tokio::sync::watch::Sender<bool>,
}

/// A microphone with a tone in it, and a speaker that counts what is not silence.
#[derive(Clone, Default)]
struct Loud {
    phase: f32,
    heard: Arc<std::sync::atomic::AtomicU64>,
}

impl AudioIo for Loud {
    fn read_frame(&mut self, buf: &mut [i16; SAMPLES_PER_FRAME]) -> bool {
        for s in buf.iter_mut() {
            *s = (self.phase.sin() * 6000.0) as i16;
            self.phase += 2.0 * std::f32::consts::PI * 440.0 / 48_000.0;
        }
        true
    }
    fn write_frame(&mut self, frame: &[i16; SAMPLES_PER_FRAME]) {
        if frame.iter().any(|s| s.unsigned_abs() > 1000) {
            self.heard.fetch_add(1, Ordering::Relaxed);
        }
    }
}

async fn old(client: &Client, room: &CallTicket, caller: bool) -> Old {
    let media = client.join_call_ws(&room.call_id).await.unwrap();
    let audio = Loud::default();
    let (stop, stop_rx) = tokio::sync::watch::channel(false);
    let (events, _) = unbounded_channel();
    let (key, io) = (room.key_b64.clone(), audio.clone());
    tokio::spawn(async move {
        let _ = run_call(media, &key, caller, io, stop_rx, Arc::default(), events).await;
    });
    Old { audio, _stop: stop }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_peer_that_does_not_say_is_unknown_not_unmuted() {
    let relay = Relay::start().await;
    let client = Client::new(&relay.base, &relay.ws, &relay.pinned);
    let room = CallTicket::mint();
    let ours = relay.join(&room.call_id, Via::Ws, &Path::new()).await;
    let ours = End::start(ours, &room.key_b64, true, false);
    let theirs = old(&client, &room, false).await;
    until("the voice", || {
        ours.audio.heard.load(Ordering::Relaxed) > 20
    })
    .await;
    mute(&ours, true);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(told(&ours), [None], "claimed to know an old peer's mute");
    assert!(ours.running());
    drop(theirs);
}

// ── Group calls ──────────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug)]
enum Kind {
    /// `run_group_call` (group sharing off).
    Voice,
    /// `run_group_media`.
    Media,
}

/// (member, what was said) in order.
type Said = Arc<Mutex<Vec<(String, Option<bool>)>>>;

struct Member {
    legs: UnboundedSender<GroupLeg>,
    toggles: MediaToggles,
    audio: Loud,
    said: Said,
    /// Members said to be muted or not before they were connected.
    early: Arc<AtomicBool>,
    _stop: tokio::sync::watch::Sender<bool>,
}

struct NoSink;
impl GroupMediaSink for NoSink {
    fn video(&mut self, _: &str, _: Track, _: video::Frame) {}
    fn video_off(&mut self, _: &str, _: Track) {}
    fn screen_audio(&mut self, _: &str, _: &[i16; SCREEN_AUDIO_SAMPLES]) {}
}

fn member(kind: Kind, muted: bool) -> Member {
    let (legs, legs_rx) = unbounded_channel();
    let (stop, stop_rx) = tokio::sync::watch::channel(false);
    let toggles = MediaToggles::default();
    toggles.muted.store(muted, Ordering::Relaxed);
    let (audio, said, early) = (
        Loud::default(),
        Said::default(),
        Arc::<AtomicBool>::default(),
    );
    // One list from either engine's events.
    let (tx, mut rx) = unbounded_channel::<(String, Option<Option<bool>>)>();
    {
        let (said, early) = (said.clone(), early.clone());
        tokio::spawn(async move {
            let mut connected = Vec::new();
            while let Some((peer, word)) = rx.recv().await {
                match word {
                    None => connected.push(peer),
                    Some(word) => {
                        if !connected.contains(&peer) {
                            early.store(true, Ordering::Relaxed);
                        }
                        said.lock().unwrap().push((peer, word));
                    }
                }
            }
        });
    }
    match kind {
        Kind::Voice => {
            let (events, mut ev) = unbounded_channel();
            tokio::spawn(run_group_call(
                legs_rx,
                audio.clone(),
                stop_rx,
                toggles.muted.clone(),
                Default::default(),
                events,
            ));
            tokio::spawn(async move {
                while let Some(e) = ev.recv().await {
                    let _ = match e {
                        GroupCallEvent::PeerConnected { peer_key } => tx.send((peer_key, None)),
                        GroupCallEvent::PeerMic { peer_key, muted } => {
                            tx.send((peer_key, Some(muted)))
                        }
                        _ => Ok(()),
                    };
                }
            });
        }
        Kind::Media => {
            let (events, mut ev) = unbounded_channel();
            tokio::spawn(run_group_media(
                legs_rx,
                GroupMediaIo {
                    audio: audio.clone(),
                    camera: NoVideo,
                    screen: NoVideo,
                    screen_audio: NoScreenAudio,
                    sink: NoSink,
                    encoders: None,
                },
                GroupMediaShared {
                    toggles: toggles.clone(),
                    gains: Default::default(),
                    caps: PeerCaps::default(),
                    viewing: Viewing::default(),
                },
                stop_rx,
                events,
            ));
            tokio::spawn(async move {
                while let Some(e) = ev.recv().await {
                    let _ = match e {
                        GroupMediaEvent::PeerConnected { peer_key } => tx.send((peer_key, None)),
                        GroupMediaEvent::PeerMic { peer_key, muted } => {
                            tx.send((peer_key, Some(muted)))
                        }
                        _ => Ok(()),
                    };
                }
            });
        }
    }
    Member {
        legs,
        toggles,
        audio,
        said,
        early,
        _stop: stop,
    }
}

impl Member {
    async fn leg(&self, client: &Client, room: &CallTicket, peer: &str, caller: bool) {
        let media = client.join_call_ws(&room.call_id).await.unwrap();
        let _ = self.legs.send(GroupLeg {
            peer_key: peer.into(),
            media,
            key_b64: room.key_b64.clone(),
            caller,
        });
    }

    /// What was said of `peer`, in order.
    fn of(&self, peer: &str) -> Vec<Option<bool>> {
        let said = self.said.lock().unwrap();
        said.iter()
            .filter(|(p, _)| p == peer)
            .map(|(_, w)| *w)
            .collect()
    }
}

async fn pair(client: &Client, a: (&Member, &str), b: (&Member, &str)) {
    let room = CallTicket::mint();
    a.0.leg(client, &room, b.1, true).await;
    b.0.leg(client, &room, a.1, false).await;
}

async fn a_group(kinds: [Kind; 3]) {
    let (base, ws, _state) = common::spawn_relay().await;
    let pinned = Client::fetch_kt_pubkey(&base, None).await.unwrap();
    let client = Client::new(&base, &ws, &pinned);
    let (alice, bob) = (member(kinds[0], false), member(kinds[1], false));
    pair(&client, (&alice, "alice"), (&bob, "bob")).await;
    until("the first word", || {
        alice.of("bob") == [Some(false)] && bob.of("alice") == [Some(false)]
    })
    .await;
    alice.toggles.muted.store(true, Ordering::Relaxed);
    until("the mute", || bob.of("alice") == [Some(false), Some(true)]).await;

    // Carol comes in late: everyone's state, from their first frames.
    let carol = member(kinds[2], true);
    pair(&client, (&alice, "alice"), (&carol, "carol")).await;
    pair(&client, (&bob, "bob"), (&carol, "carol")).await;
    until("the late joiner", || {
        carol.of("alice") == [Some(true)]
            && carol.of("bob") == [Some(false)]
            && alice.of("carol") == [Some(true)]
            && bob.of("carol") == [Some(true)]
    })
    .await;

    // Dave's version says nothing: unknown to everyone, and he hears Bob as ever.
    let room = CallTicket::mint();
    bob.leg(&client, &room, "dave", true).await;
    let dave = old(&client, &room, false).await;
    until("the old member's voice both ways", || {
        dave.audio.heard.load(Ordering::Relaxed) > 20 && !bob.of("dave").is_empty()
    })
    .await;

    alice.toggles.muted.store(false, Ordering::Relaxed);
    until("the unmute, to each", || {
        bob.of("alice").last() == Some(&Some(false))
            && carol.of("alice") == [Some(true), Some(false)]
    })
    .await;
    assert_eq!(
        bob.of("dave"),
        [None],
        "claimed to know an old member's mute"
    );
    assert_eq!(bob.of("carol"), [Some(true)]);
    for m in [&alice, &bob, &carol] {
        assert!(
            !m.early.load(Ordering::Relaxed),
            "a word about a member not connected yet"
        );
        assert!(m.audio.heard.load(Ordering::Relaxed) > 0);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_late_joiner_learns_who_is_muted_on_the_group_media_engine() {
    a_group([Kind::Media; 3]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_late_joiner_learns_who_is_muted_on_the_voice_engine() {
    a_group([Kind::Voice; 3]).await;
}

/// A call whose members run different engines (the flag is each device's own).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_late_joiner_learns_who_is_muted_across_engines() {
    a_group([Kind::Media, Kind::Voice, Kind::Media]).await;
}
