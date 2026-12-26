//! The shell wired to the group media engine, with a scripted engine in its place: the
//! same signature as `client_core::groupshare::run::run_group_media`, playing what each
//! test tells it — events, frames and share sound into the sink — and reading back what the
//! real engine reads (what is watched here, the call's switches). Everything else is real: the
//! assembly and launch of the call (`group_media`), its pump, its stage, the sink and the
//! frame path, the page's commands, the terminal handler, the hang-up.
//!
//! One call at a time ([`RIGS`]): the live stage, the frame path's members' ids and the
//! share-level hook are process-wide.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::Mutex as StdMutex;
use std::time::Duration;

use client_core::callstate::{CallPhase, CallTerminalReason, CALL_RING_TIMEOUT_SECS};
use client_core::groupcall::GroupLeg;
use client_core::groupshare::api::{
    GroupMediaEvent, GroupMediaIo, GroupMediaShared, GroupMediaSink, Layer, Viewing,
};
use client_core::groupshare::{caps_for, PeerCaps, GROUP_CAMERA_CAP, GROUP_SHARE_CAP};
use client_core::media::{
    video, NoScreenAudio, NoVideo, ScreenAudioSource, Track, VideoSource, SCREEN_AUDIO_SAMPLES,
};
use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot, watch};

mod members;

use super::group_media::{launch, media, Platform, Setup};
use super::group_pump_tests::past_drop_grace;
use super::group_test_mesh::{
    device, group, ring_by, terminal_of, Device, Group, Ring, BOB, CAROL, DAVE,
};
use crate::call::switches::{CallMedia, Capturing};
use crate::engine::observed;
use crate::*;

/// One rig at a time.
pub(crate) static RIGS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// A microphone that hears nothing and a speaker that plays nowhere.
pub(crate) struct Quiet;

impl client_core::call::AudioIo for Quiet {
    fn read_frame(&mut self, _: &mut [i16; client_core::call::SAMPLES_PER_FRAME]) -> bool {
        false
    }
    fn write_frame(&mut self, _: &[i16; client_core::call::SAMPLES_PER_FRAME]) {}
}

/// What the test has the scripted engine do.
pub(crate) enum Step {
    /// Report this.
    Event(GroupMediaEvent),
    /// A decoded frame of (owner, track), this wide and tall, into the sink.
    Video(&'static str, Track, (usize, usize)),
    VideoOff(&'static str, Track),
    /// 20 ms of (owner)'s share sound, every sample this value.
    Sound(&'static str, i16),
    /// What is watched here, as the engine reads it.
    Watched(oneshot::Sender<Option<(String, Track)>>),
    /// Whether our camera and our share are switched on, as the engine reads them.
    SwitchedOn(oneshot::Sender<(bool, bool)>),
    /// Return, cleanly or not.
    End,
    Fail,
}

type Steps = mpsc::UnboundedReceiver<(Step, oneshot::Sender<()>)>;

/// The scripted engine. `stopped`: set when the call's stop reached it.
async fn scripted<A, C, S, SA, K>(
    mut legs: mpsc::UnboundedReceiver<GroupLeg>,
    mut io: GroupMediaIo<A, C, S, SA, K>,
    shared: GroupMediaShared,
    mut stop: watch::Receiver<bool>,
    events: mpsc::UnboundedSender<GroupMediaEvent>,
    mut steps: Steps,
    stopped: Arc<AtomicBool>,
) -> client_core::Result<()>
where
    A: client_core::call::AudioIo,
    C: VideoSource,
    S: VideoSource,
    SA: ScreenAudioSource,
    K: GroupMediaSink,
{
    let mut legs_open = true;
    loop {
        tokio::select! {
            changed = stop.changed() => {
                if changed.is_err() || *stop.borrow() {
                    stopped.store(true, SeqCst);
                    return Ok(());
                }
            }
            leg = legs.recv(), if legs_open => legs_open = leg.is_some(),
            step = steps.recv() => {
                let Some((step, done)) = step else { return Ok(()) };
                match step {
                    Step::Event(event) => {
                        let _ = events.send(event);
                    }
                    Step::Video(owner, track, (width, height)) => io.sink.video(
                        owner,
                        track,
                        video::Frame { width, height, i420: vec![9; width * height * 3 / 2] },
                    ),
                    Step::VideoOff(owner, track) => io.sink.video_off(owner, track),
                    Step::Sound(owner, v) => io.sink.screen_audio(owner, &[v; SCREEN_AUDIO_SAMPLES]),
                    Step::Watched(answer) => {
                        let Viewing::Watch(watch) = &shared.viewing else {
                            panic!("the shell watches one stream at a time");
                        };
                        let _ = answer.send(watch.get());
                    }
                    Step::SwitchedOn(answer) => {
                        let t = &shared.toggles;
                        let _ = answer.send((t.camera_on.load(SeqCst), t.screen_on.load(SeqCst)));
                    }
                    Step::End => {
                        let _ = done.send(());
                        return Ok(());
                    }
                    Step::Fail => {
                        let _ = done.send(());
                        return Err(client_core::ClientError::Crypto("scripted failure".into()));
                    }
                }
                let _ = done.send(());
            }
        }
    }
}

/// The level the sink last gave the mixer (`u64::MAX`: none).
static LEVEL: AtomicU64 = AtomicU64::new(u64::MAX);

fn level(gain: Option<u32>) {
    LEVEL.store(gain.map_or(u64::MAX, u64::from), SeqCst);
}

/// The toggles the platform was begun with (the call's own screen-audio switch?).
static BEGUN: StdMutex<Option<Arc<AtomicBool>>> = StdMutex::new(None);

fn begun(toggles: &client_core::media::MediaToggles) {
    media_shell::frames::new_group_call();
    *BEGUN.lock().unwrap() = Some(toggles.screen_audio_on.clone());
}

thread_local! {
    static CAPTURE_STOPPED: std::cell::RefCell<Vec<Capturing>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

fn capture_stopped(was: Capturing) {
    CAPTURE_STOPPED.with(|s| s.borrow_mut().push(was));
}

/// A call of four on the media engine, joined by Bob — Carol and Dave are the members the
/// tests use (Bob owns his pair with Carol; Dave owns his with Bob).
pub(crate) struct Rig {
    pub(crate) g: Arc<Group>,
    pub(crate) ring: Ring,
    pub(crate) dev: Device,
    steps: mpsc::UnboundedSender<(Step, oneshot::Sender<()>)>,
    /// Every message on the page's frame channel.
    pub(crate) channel: Arc<StdMutex<Vec<Vec<u8>>>>,
    pub(crate) aux: crate::audio::AuxSink,
    /// The engine saw the call's stop.
    pub(crate) stopped: Arc<AtomicBool>,
    _one: tokio::sync::MutexGuard<'static, ()>,
}

impl Drop for Rig {
    /// The call ends with the rig (before the next rig may start): its engine stops, and
    /// the live stage is let go.
    fn drop(&mut self) {
        // (Another thread's task may hold the session for a moment.)
        for _ in 0..200 {
            if let Ok(mut s) = self.dev.inner.try_lock() {
                drop(s.group_call.take());
                return;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

/// The page's frame channel, writing down what is sent on it.
pub(crate) fn channel() -> (media_shell::UiChannel, Arc<StdMutex<Vec<Vec<u8>>>>) {
    let seen = Arc::new(StdMutex::new(Vec::new()));
    let into = seen.clone();
    let channel = tauri::ipc::Channel::new(move |body| {
        if let tauri::ipc::InvokeResponseBody::Raw(bytes) = body {
            into.lock().unwrap().push(bytes);
        }
        Ok(())
    });
    (Arc::new(StdMutex::new(Some(channel))), seen)
}

/// The rig, its members' devices having advertised `caps` (device key → what this version
/// does, or nothing).
pub(crate) async fn rig_with(caps: &[(&str, bool)]) -> Rig {
    rig_in(Arc::new(group(CALL_RING_TIMEOUT_SECS)), caps).await
}

/// [`rig_with`], in Alice's group `g` (made once for several rigs: an account is slow to
/// make in a debug build).
pub(crate) async fn rig_in(g: Arc<Group>, caps: &[(&str, bool)]) -> Rig {
    let one = RIGS.lock().await;
    observed::take();
    CAPTURE_STOPPED.with(|s| s.borrow_mut().clear());
    // A ring of its own, from now: a group made for several rigs outlives a ring.
    let ring = ring_by("alice", &g.alice_key, CALL_RING_TIMEOUT_SECS);
    let dev = device(&g, "bob", BOB);
    {
        let mut s = dev.inner.lock().await;
        // The ring at its winner, as a call being started is when its media starts.
        let retention = call_retention_secs(&s);
        let now = now_secs();
        let (ci, id) = (&ring.call_instance, &ring.ring_id);
        let _ = s.calls().registry.receive_offer(
            ci,
            id,
            ring.deadline.created_at,
            ring.deadline.ring_expires_at,
            now,
            retention,
        );
        let _ = s
            .calls()
            .registry
            .transition(ci, id, CallPhase::Winner, now);
        s.group_starting = Some(crate::state::GroupStarting {
            group_id: g.group_id.clone(),
            call_instance: ci.clone(),
            ring_id: id.clone(),
            ring_handle: "ring".into(),
            coordinator: ring.coordinator.clone(),
            mute: crate::call::switches::Mute::new(Arc::default()),
            claims: Vec::new(),
        });
    }
    let peer_caps = PeerCaps::default();
    for (key, can) in caps {
        peer_caps.learn(key, &caps_for(*can));
    }
    let setup = Setup {
        group_id: g.group_id.clone(),
        group_name: "G".into(),
        call_instance: ring.call_instance.clone(),
        ring_id: ring.ring_id.clone(),
        ring_handle: "ring".into(),
        coordinator: ring.coordinator.clone(),
        deadline: ring.deadline,
        my_key: BOB.into(),
        my_tickets: HashMap::new(),
        media: CallMedia::stopping_with(capture_stopped),
        peer_caps,
    };
    let (ui, seen) = channel();
    // In the app the two are one channel: what a command sends the page (`group_call_watch`
    // takes a tile down) is written down with the rest.
    *eng().media_ui.lock().unwrap() = ui.lock().unwrap().clone();
    let aux = crate::audio::test_aux();
    let platform = Platform {
        camera: NoVideo,
        screen: NoVideo,
        screen_audio: NoScreenAudio,
        encoders: None,
        ui,
        begin: begun,
        share_level: level,
    };
    let (steps, script) = mpsc::unbounded_channel();
    let stopped = Arc::new(AtomicBool::new(false));
    let probe = stopped.clone();
    let assembled = media(
        &dev.inner,
        &dev.client,
        setup,
        Quiet,
        aux.clone(),
        platform,
        move |legs, io, shared, stop, events| {
            scripted(legs, io, shared, stop, events, script, probe)
        },
    );
    let installed = launch(
        &mut *dev.inner.lock().await,
        &dev.client,
        assembled,
        &super::group_join::GroupSetup::Start,
        |task| {
            tokio::spawn(task);
        },
    );
    assert!(installed.is_ok(), "{:?}", installed.err());
    let rig = Rig {
        g,
        ring,
        dev,
        steps,
        channel: seen,
        aux,
        stopped,
        _one: one,
    };
    settle().await;
    rig
}

/// Carol's device can see shares and cameras, Dave's is a version from before both.
pub(crate) async fn rig() -> Rig {
    rig_with(&[(CAROL, true), (DAVE, false)]).await
}

/// Long enough for the pump to have handled whatever was sent to it.
pub(crate) async fn settle() {
    tokio::time::sleep(Duration::from_millis(40)).await;
}

impl Rig {
    /// A member's group terminal for this rig's ring, as the delivery loop hands it over.
    pub(crate) fn terminal(&self, from_key: &str, reason: CallTerminalReason) -> InboundEvent {
        terminal_of(&self.g, &self.ring, from_key, reason)
    }

    pub(crate) async fn step(&self, step: Step) {
        let (done, taken) = oneshot::channel();
        self.steps.send((step, done)).expect("the engine runs");
        taken.await.expect("the engine took the step");
        settle().await;
    }

    pub(crate) async fn event(&self, event: GroupMediaEvent) {
        self.step(Step::Event(event)).await;
    }

    pub(crate) async fn connected(&self, key: &str) {
        self.event(GroupMediaEvent::PeerConnected {
            peer_key: key.into(),
        })
        .await;
    }

    pub(crate) async fn track(&self, key: &str, on: bool) {
        self.track_of(key, Track::Screen, on).await;
    }

    pub(crate) async fn track_of(&self, key: &str, track: Track, on: bool) {
        self.event(GroupMediaEvent::PeerTrack {
            peer_key: key.into(),
            track,
            on,
        })
        .await;
    }

    async fn serving(&self, key: &str, track: Track, layer: Layer, reduced: bool) {
        self.event(GroupMediaEvent::Serving {
            peer_key: key.into(),
            track,
            layer,
            reduced,
        })
        .await;
    }

    async fn watched(&self) -> Option<(String, Track)> {
        let (answer, read) = oneshot::channel();
        self.step(Step::Watched(answer)).await;
        read.await.unwrap()
    }

    async fn switched_on(&self) -> (bool, bool) {
        let (answer, read) = oneshot::channel();
        self.step(Step::SwitchedOn(answer)).await;
        read.await.unwrap()
    }

    async fn status(&self) -> serde_json::Map<String, Value> {
        let s = self.dev.inner.lock().await;
        let g = s.group_call.as_ref().unwrap();
        crate::call::group_share::stage_status(&s.history, g).unwrap()
    }

    /// The frame-channel messages since the last call: (id, width, height, bytes).
    pub(crate) fn sent(&self) -> Vec<(u8, u16, u16, usize)> {
        std::mem::take(&mut *self.channel.lock().unwrap())
            .into_iter()
            .map(|m| {
                let w = u16::from_be_bytes([m[1], m[2]]);
                let h = u16::from_be_bytes([m[3], m[4]]);
                (m[0], w, h, m.len())
            })
            .collect()
    }

    pub(crate) async fn call<T>(&self, f: impl FnOnce(&GroupCallCtl) -> T) -> Option<T> {
        self.dev.inner.lock().await.group_call.as_ref().map(f)
    }
}

/// The page's `group_call` events since the last call, on this thread.
pub(crate) fn page() -> Vec<Value> {
    observed::take()
        .into_iter()
        .filter_map(|line| {
            line.strip_prefix("emit group_call ")
                .map(|json| serde_json::from_str(json).unwrap())
        })
        .collect()
}

fn kinds(events: &[Value]) -> Vec<&str> {
    events.iter().filter_map(|e| e["kind"].as_str()).collect()
}

/// The person clicks "Watch" on `username`'s `stream`, or (`None`) "Stop watching".
fn click(what: Option<(&str, &str)>) -> Result<Value, String> {
    let (username, stream) = what.map(|(u, s)| (u.into(), s.into())).unzip();
    super::group_watch::group_call_watch(username, stream)
}

fn watching(username: &str, stream: &str) -> Value {
    json!({ "kind": "watching", "username": username, "stream": stream })
}

fn watching_nothing(why: &str) -> Value {
    json!({ "kind": "watching", "username": null, "stream": null, "reason": why })
}

fn stream(events: &[Value]) -> Vec<Value> {
    events
        .iter()
        .filter(|e| e["kind"] == "member_stream")
        .map(|e| {
            let mut e = e.clone();
            // `since` is the shell's clock: checked on its own where it matters.
            e.as_object_mut().unwrap().remove("since");
            e
        })
        .collect()
}

/// Once the call is installed the page hears that it carries shares — once; a call the
/// install refuses (it ended while its audio started) says nothing, and its engine stops.
#[tokio::test]
async fn video_ready_once_the_call_is_installed() {
    let rig = rig().await;
    let events = page();
    assert_eq!(
        events,
        vec![json!({ "kind": "video_ready", "ready": true })],
        "{events:?}"
    );
    assert!(
        super::group_stage::live().is_some(),
        "the page's commands reach it"
    );
    assert_eq!(rig.call(|c| c.stage.media()).await, Some(true));
    // The engine is handed what the call has: the toggles the call's switches are, the
    // platform begun on that call's own share-audio switch (desktop: `appaudio::bind`).
    let audio_switch = rig.call(|c| c.media.toggles.screen_audio_on.clone()).await;
    let begun = BEGUN.lock().unwrap().clone();
    assert!(Arc::ptr_eq(&audio_switch.unwrap(), &begun.unwrap()));
    let g = rig.g.clone();
    drop(rig);

    // Refused: the ring is gone (no `group_starting` to take).
    let one = RIGS.lock().await;
    let ring = ring_by("alice", &g.alice_key, CALL_RING_TIMEOUT_SECS);
    let dev = device(&g, "bob", BOB);
    let (ui, _) = channel();
    let stopped = Arc::new(AtomicBool::new(false));
    let probe = stopped.clone();
    let (_steps, script) = mpsc::unbounded_channel();
    let setup = Setup {
        group_id: g.group_id.clone(),
        group_name: "G".into(),
        call_instance: ring.call_instance.clone(),
        ring_id: ring.ring_id.clone(),
        ring_handle: "ring".into(),
        coordinator: ring.coordinator.clone(),
        deadline: ring.deadline,
        my_key: BOB.into(),
        my_tickets: HashMap::new(),
        media: CallMedia::inert(),
        peer_caps: PeerCaps::default(),
    };
    let platform = Platform {
        camera: NoVideo,
        screen: NoVideo,
        screen_audio: NoScreenAudio,
        encoders: None,
        ui,
        begin: |_| {},
        share_level: level,
    };
    let assembled = media(
        &dev.inner,
        &dev.client,
        setup,
        Quiet,
        crate::audio::test_aux(),
        platform,
        move |legs, io, shared, stop, events| {
            scripted(legs, io, shared, stop, events, script, probe)
        },
    );
    observed::take();
    let refused = launch(
        &mut *dev.inner.lock().await,
        &dev.client,
        assembled,
        &super::group_join::GroupSetup::Start,
        |task| {
            tokio::spawn(task);
        },
    );
    assert!(refused.is_err());
    settle().await;
    assert!(
        page().is_empty(),
        "video_ready for a call that is not there"
    );
    assert!(stopped.load(SeqCst), "its engine runs on");
    assert!(super::group_stage::live().is_none());
    drop(one);
}

/// The stream watched here goes to the page on its own id, header and all, through the 1:1
/// frame path, and no other stream's does; the page is told what is on which id, what the
/// sender serves of the one watched, and when each ends.
#[tokio::test]
async fn the_stream_watched_reaches_the_page_on_its_own_id() {
    let rig = rig().await;
    page();
    rig.connected(CAROL).await;
    rig.connected(DAVE).await;
    let events = page();
    assert_eq!(
        events,
        vec![
            json!({ "kind": "peer_connected", "username": "carol", "gshare": true, "gcam": true }),
            json!({ "kind": "peer_connected", "username": "dave", "gshare": false, "gcam": false }),
        ]
    );
    let before = crate::now_secs() * 1000;
    rig.track(CAROL, true).await;
    let events = page();
    assert_eq!(
        stream(&events),
        vec![
            json!({ "kind": "member_stream", "username": "carol", "stream": "screen",
                     "id": 3, "on": true })
        ]
    );
    let since = events[0]["since"].as_u64().unwrap();
    assert!(since >= before && since <= crate::now_secs() * 1000 + 1000);
    rig.track_of(CAROL, Track::Camera, true).await;
    rig.track(DAVE, true).await;
    let ids: Vec<Value> = stream(&page())
        .iter()
        .map(|e| json!([e["username"], e["stream"], e["id"]]))
        .collect();
    assert_eq!(
        ids,
        [json!(["carol", "camera", 4]), json!(["dave", "screen", 5])]
    );
    // Nobody has clicked anything: whatever comes, no picture, and no word on its quality.
    rig.step(Step::Video(CAROL, Track::Screen, (64, 36))).await;
    rig.serving(CAROL, Track::Screen, Layer::Thumb, false).await;
    assert!(rig.sent().is_empty() && page().is_empty());
    assert_eq!(rig.watched().await, None);
    // Carol's screen.
    assert_eq!(
        click(Some(("carol", "screen"))),
        Ok(json!({ "username": "carol", "stream": "screen" }))
    );
    assert_eq!(page(), vec![watching("carol", "screen")]);
    assert_eq!(rig.watched().await, Some((CAROL.into(), Track::Screen)));
    rig.step(Step::Video(CAROL, Track::Screen, (64, 36))).await;
    assert_eq!(rig.sent(), vec![(3, 64, 36, 5 + 64 * 36 * 3 / 2)]);
    crate::call::frame_cmd::frame_ack(3, Some(320.0), Some(180.0), Some(false));
    for (owner, track) in [(CAROL, Track::Camera), (DAVE, Track::Screen)] {
        rig.step(Step::Video(owner, track, (32, 18))).await;
        assert!(rig.sent().is_empty(), "a picture nobody asked for");
    }
    // What Carol serves us, labelled; the same again is not news, nor is what she says of
    // the stream not watched.
    for (track, layer, reduced) in [
        (Track::Screen, Layer::Thumb, false),
        (Track::Screen, Layer::Thumb, false),
        (Track::Camera, Layer::Full, false),
        (Track::Screen, Layer::Thumb, true),
    ] {
        rig.serving(CAROL, track, layer, reduced).await;
    }
    let served: Vec<Value> = stream(&page())
        .iter()
        .map(|e| json!([e["stream"], e["served"]]))
        .collect();
    assert_eq!(
        served,
        [json!(["screen", "thumb"]), json!(["screen", "reduced"])]
    );
    // Her camera instead: the screen's tile comes down, its late frame goes nowhere, and it
    // is still on for whoever wants it.
    click(Some(("carol", "camera"))).unwrap();
    assert_eq!(page(), vec![watching("carol", "camera")]);
    assert_eq!(rig.sent(), vec![(3, 0, 0, 5)]);
    assert_eq!(rig.watched().await, Some((CAROL.into(), Track::Camera)));
    rig.step(Step::Video(CAROL, Track::Screen, (64, 36))).await;
    assert!(rig.sent().is_empty());
    rig.step(Step::Video(CAROL, Track::Camera, (32, 18))).await;
    assert_eq!(rig.sent(), vec![(4, 32, 18, 5 + 32 * 18 * 3 / 2)]);
    let status = rig.status().await;
    assert_eq!(
        status["watching"],
        json!({ "username": "carol", "stream": "camera" })
    );
    assert_eq!(status["streams"][0]["stream"], "screen");
    assert_eq!(status["streams"][0].get("served"), None, "said of then");
    // A stream that is not on is not watched, and what was still is.
    assert!(click(Some(("dave", "camera"))).is_err());
    assert!(click(Some(("nobody", "screen"))).is_err());
    assert!(click(Some(("carol", "microphone"))).is_err());
    assert_eq!(rig.watched().await, Some((CAROL.into(), Track::Camera)));
    // An unknown member's off: nothing.
    rig.step(Step::VideoOff("nobody", Track::Screen)).await;
    assert!(rig.sent().is_empty() && page().is_empty());
    // "Stop watching", and nothing is.
    assert_eq!(click(None), Ok(Value::Null));
    assert_eq!(page(), vec![watching_nothing("user")]);
    assert_eq!(rig.sent(), vec![(4, 0, 0, 5)]);
    assert_eq!(rig.watched().await, None);
    assert_eq!(click(None), Ok(Value::Null));
    assert!(
        page().is_empty() && rig.sent().is_empty(),
        "nothing to stop"
    );
    // She stops sharing while we watch: the page is told both, and her tile comes down.
    click(Some(("carol", "screen"))).unwrap();
    page();
    rig.track(CAROL, false).await;
    let events = page();
    assert_eq!(
        stream(&events),
        vec![
            json!({ "kind": "member_stream", "username": "carol", "stream": "screen",
                     "id": 3, "on": false, "reason": "stopped" })
        ]
    );
    assert_eq!(events.last(), Some(&watching_nothing("stopped")));
    assert_eq!(rig.watched().await, None);
    assert_eq!(rig.sent(), vec![(3, 0, 0, 5)]);
    // The engine's own off for it: the marker again (the page takes the first).
    rig.step(Step::VideoOff(CAROL, Track::Screen)).await;
    assert_eq!(rig.sent(), vec![(3, 0, 0, 5)]);
    // `call_status` for a page reloaded now: what is on, the switches, the stage.
    let status = rig.status().await;
    assert_eq!(status["video_ready"], true);
    assert_eq!(status["screen_on"], false);
    assert_eq!(status["camera_on"], false);
    assert_eq!(status["watching"], Value::Null);
    assert_eq!(status["cams"], json!({ "carol": true, "dave": false }));
    assert_eq!(status["streams"][0]["username"], "carol");
    assert_eq!(status["streams"][0]["stream"], "camera");
    assert_eq!(status["streams"][1]["username"], "dave");
    assert_eq!(status["streams"][1]["id"], 5);
    assert_eq!(status["streams"].as_array().unwrap().len(), 2);
    assert_eq!(status["reconnecting"], json!([]));
    let nobody = json!({ "watchers": [], "seen": [], "cant": ["dave"], "limited": [] });
    assert_eq!(status["reach"], nobody);
    assert_eq!(status["camera_reach"], nobody);
}

/// Only the share watched here is heard, at its sharer's own level, which the share-volume
/// commands set by name. How the page shows a stream says nothing of what is watched.
#[tokio::test]
async fn the_share_watched_is_what_is_heard() {
    let rig = rig().await;
    rig.connected(CAROL).await;
    rig.connected(DAVE).await;
    rig.track(CAROL, true).await; // 3
    rig.track(DAVE, true).await; // 4
    use crate::call::frame_cmd::{frame_ack as call_frame_ack, tile_room as call_tile_room};
    use crate::call::volume::{call_set_share_gain, call_set_share_muted, call_share_volume};
    call_tile_room(3, 300.0, 170.0, Some(true));
    call_frame_ack(4, Some(1600.0), Some(900.0), Some(false));
    assert_eq!(rig.watched().await, None, "a click, and nothing else");
    rig.step(Step::Sound(DAVE, 5)).await;
    assert!(rig.aux.drain().is_empty(), "nothing is watched");
    // Only Dave's sound — his share is watched, whatever size it is shown at — at his level.
    click(Some(("dave", "screen"))).unwrap();
    call_tile_room(4, 300.0, 170.0, Some(true));
    assert_eq!(rig.watched().await, Some((DAVE.into(), Track::Screen)));
    rig.step(Step::Sound(CAROL, 7)).await;
    assert!(rig.aux.drain().is_empty(), "a share not watched was heard");
    rig.step(Step::Sound(DAVE, 5)).await;
    assert_eq!(rig.aux.drain().len(), 1);
    assert_eq!(LEVEL.load(SeqCst), 50, "the default share level");
    call_set_share_gain(80, Some("dave".into()));
    call_set_share_muted(true, Some("carol".into()));
    assert_eq!(call_share_volume(Some("dave".into())).gain, 80);
    let carol = call_share_volume(Some("carol".into()));
    assert!(carol.muted && carol.gain == 50);
    rig.step(Step::Sound(DAVE, 5)).await;
    assert_eq!(LEVEL.load(SeqCst), 80);
    assert_eq!(rig.aux.drain().len(), 1);
    // Carol's share instead: her sound (muted for this call), not his.
    click(Some(("carol", "screen"))).unwrap();
    rig.step(Step::Sound(DAVE, 5)).await;
    assert!(rig.aux.drain().is_empty());
    rig.step(Step::Sound(CAROL, 7)).await;
    assert_eq!(rig.aux.drain().len(), 1);
    assert_eq!(LEVEL.load(SeqCst), 0, "muted");
    // Her camera: a share's sound does not come with it.
    rig.track_of(CAROL, Track::Camera, true).await;
    click(Some(("carol", "camera"))).unwrap();
    rig.step(Step::Sound(CAROL, 7)).await;
    assert!(rig.aux.drain().is_empty());
    // The call over, the commands reach no stage.
    drop(rig.dev.inner.lock().await.group_call.take());
    assert!(super::group_stage::live().is_none());
    assert!(click(Some(("carol", "screen"))).is_err());
}

/// Our camera and our share in a group call are the call's own switches: the commands reach
/// them, the engine reads them, and a capture that stops by itself turns its own off.
#[tokio::test]
async fn the_camera_and_share_switches_are_the_calls() {
    let rig = rig().await;
    {
        let s = rig.dev.inner.lock().await;
        let media = crate::call::group_share::share_switches(&s).expect("the group call's");
        crate::call::capture::switch_screen(media, true);
        let media = crate::call::group_share::camera_switches(&s).expect("the group call's");
        crate::call::capture::switch_camera(media, true);
    }
    assert_eq!(rig.switched_on().await, (true, true));
    assert_eq!(rig.status().await["camera_on"], true);
    {
        let s = rig.dev.inner.lock().await;
        let media = crate::call::group_share::capture_switches(&s).expect("the group call's");
        crate::call::capture::switch_screen(media, false);
    }
    assert_eq!(
        rig.switched_on().await,
        (true, false),
        "a lost share is off for the engine"
    );
    {
        let s = rig.dev.inner.lock().await;
        let media = crate::call::group_share::capture_switches(&s).expect("the group call's");
        crate::call::capture::switch_camera(media, false);
    }
    assert_eq!(rig.switched_on().await, (false, false), "and a lost camera");
}

/// The group media engine runs only with the feature on in a build that carries it; every
/// other combination is v0.1.69's voice-only engine. (`ENGINE_BUILT` is a parameter here,
/// so every combination is checked whatever this build's value.)
#[test]
fn the_media_engine_needs_the_flag_and_the_build() {
    use super::group_media::{engine_for, Engine};
    assert_eq!(engine_for(false, false), Engine::Voice);
    assert_eq!(
        engine_for(false, true),
        Engine::Voice,
        "flag off: as v0.1.69"
    );
    assert_eq!(engine_for(true, false), Engine::Voice, "no engine yet");
    assert_eq!(engine_for(true, true), Engine::Media);
}
