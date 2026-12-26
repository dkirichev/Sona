//! Watching in a 1:1 call: a camera and a shared screen go to who watches them, one at a time;
//! who does not gets a very blurry preview. And both ways with a peer from before that.
//!
//! The ends that count what is on the wire, or that stand for an older version, are written out
//! here ([`Raw`]): keys, cells and control messages over a real relay, and no engine.

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use client_core::call::{
    codec, AudioIo, CallKeys, CallMedia, CallTicket, CallWireEvent, OPUS_BITRATE,
    SAMPLES_PER_FRAME, SAMPLE_RATE,
};
use client_core::groupshare::api::Layer;
use client_core::media::{
    classify, run_media_call, video, ControlMsg, MediaEvent, MediaIo, MediaSink, MediaToggles,
    ScreenAudioSource, Track, TrackOpen, TrackSeal, VideoSource, WireClass, SCREEN_AUDIO_SAMPLES,
};

mod common;
#[path = "liveness/harness.rs"]
mod harness;
use harness::{Path, Relay, Via};

const CAM: Track = Track::Camera;
const SCR: Track = Track::Screen;
/// How soon something asked for has come, or stopped.
const SOON: Duration = Duration::from_secs(4);

/// A moving picture, twenty a second.
struct Moving(u32, Instant);
impl Moving {
    fn new() -> Moving {
        Moving(0, Instant::now())
    }
    fn picture(&mut self) -> video::Frame {
        self.0 += 1;
        let (w, h) = (320, 240);
        let mut i420 = vec![128u8; w * h * 3 / 2];
        for (i, p) in i420[..w * h].iter_mut().enumerate() {
            *p = ((i % w + i / w) as u32 + self.0 * 12) as u8;
        }
        video::Frame {
            width: w,
            height: h,
            i420,
        }
    }
}
impl VideoSource for Moving {
    fn frame(&mut self) -> Option<video::Frame> {
        (self.1.elapsed() >= Duration::from_millis(50)).then(|| {
            self.1 = Instant::now();
            self.picture()
        })
    }
}

struct Silent;
impl AudioIo for Silent {
    fn read_frame(&mut self, _: &mut [i16; SAMPLES_PER_FRAME]) -> bool {
        false
    }
    fn write_frame(&mut self, _: &[i16; SAMPLES_PER_FRAME]) {}
}
struct Hum;
impl ScreenAudioSource for Hum {
    fn read_frame(&mut self, buf: &mut [i16; SCREEN_AUDIO_SAMPLES]) -> bool {
        *buf = std::array::from_fn(|i| if i % 100 < 50 { 6_000 } else { -6_000 });
        true
    }
}

/// When each thing happened.
type Times<T> = Arc<Mutex<Vec<(Instant, T)>>>;
fn note<T>(times: &Times<T>, what: T) {
    times.lock().unwrap().push((Instant::now(), what));
}
/// How many of them `is` true of, since `from`.
fn count<T>(times: &Times<T>, from: Instant, is: impl Fn(&T) -> bool) -> usize {
    let times = times.lock().unwrap();
    times.iter().filter(|(at, t)| *at >= from && is(t)).count()
}
async fn wait(what: &str, for_: Duration, is: impl Fn() -> bool) -> Duration {
    let from = Instant::now();
    while !is() {
        assert!(from.elapsed() < for_, "{what}: not within {for_:?}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    from.elapsed()
}
async fn secs(s: f32) {
    tokio::time::sleep(Duration::from_secs_f32(s)).await;
}

/// What an end was shown: a picture of this track, or (`ScreenAudio`) its sound.
#[derive(Clone, Default)]
struct Seen(Times<Track>);
impl MediaSink for Seen {
    fn video(&mut self, track: Track, _: video::Frame) {
        note(&self.0, track);
    }
    fn video_off(&mut self, _: Track) {}
    fn screen_audio(&mut self, _: &[i16; SCREEN_AUDIO_SAMPLES]) {
        note(&self.0, Track::ScreenAudio);
    }
}

/// An end that runs the engine.
struct End {
    toggles: MediaToggles,
    seen: Seen,
    events: Times<MediaEvent>,
    stop: tokio::sync::watch::Sender<bool>,
}
impl End {
    fn start(media: CallMedia, key: &str, caller: bool) -> End {
        let (stop, stop_rx) = tokio::sync::watch::channel(false);
        let (ev_tx, mut ev_rx) = tokio::sync::mpsc::unbounded_channel();
        let (toggles, seen, events) = (MediaToggles::default(), Seen::default(), Times::default());
        let io = MediaIo {
            audio: Silent,
            camera: Moving::new(),
            screen: Moving::new(),
            screen_audio: Hum,
            encoders: None,
            sink: seen.clone(),
        };
        let (key, tg, log) = (key.to_string(), toggles.clone(), events.clone());
        tokio::spawn(async move {
            while let Some(event) = ev_rx.recv().await {
                note(&log, event);
            }
        });
        tokio::spawn(async move {
            let media2 = Arc::new(AtomicBool::new(true));
            run_media_call(media, &key, caller, media2, io, stop_rx, tg, ev_tx).await
        });
        End {
            toggles,
            seen,
            events,
            stop,
        }
    }
    fn watch(&self, track: Option<Track>) -> Instant {
        self.toggles.watch.set(track);
        Instant::now()
    }
    fn shown(&self, track: Track, from: Instant) -> usize {
        count(&self.seen.0, from, |t| *t == track)
    }
    fn told(&self, event: &MediaEvent) -> bool {
        self.events.lock().unwrap().iter().any(|(_, e)| e == event)
    }
    fn previews(&self, track: Track, from: Instant) -> usize {
        count(
            &self.events,
            from,
            |e| matches!(e, MediaEvent::Preview { track: t, .. } if *t == track),
        )
    }
}
impl Drop for End {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
    }
}

/// An end without the engine: it speaks, notes what arrives, and says what the test has it say.
struct Raw {
    /// Cells of each track.
    cells: Times<Track>,
    control: Times<ControlMsg>,
    /// Whole messages of the peer's camera.
    camera: Times<Vec<u8>>,
    say: tokio::sync::mpsc::UnboundedSender<ControlMsg>,
    show: tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
}
impl Raw {
    /// `wants`: it says of every track that comes on that it does not want it.
    fn start(mut media: CallMedia, key: &str, caller: bool, wants: bool) -> Raw {
        let (say, mut say_rx) = tokio::sync::mpsc::unbounded_channel::<ControlMsg>();
        let (show, mut show_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
        let (cells, control, camera) = (Times::default(), Times::default(), Times::default());
        let raw = Raw {
            cells: Arc::clone(&cells),
            control: Arc::clone(&control),
            camera: Arc::clone(&camera),
            say: say.clone(),
            show,
        };
        let mut voice = CallKeys::derive(key, caller).unwrap();
        let mut seal = TrackSeal::derive(key, caller, Track::Control).unwrap();
        let mut open = TrackOpen::derive_unordered(key, caller, Track::Control).unwrap();
        let mut cam_seal = TrackSeal::derive(key, caller, CAM).unwrap();
        let mut cam_open = TrackOpen::derive(key, caller, CAM).unwrap();
        let mut opus = codec::Encoder::voip_mono_cbr(SAMPLE_RATE, OPUS_BITRATE).unwrap();
        tokio::spawn(async move {
            let (lossy, out) = (media.lossy_sender(), media.cell_sender());
            let mut buf = [0u8; 400];
            let mut tick = tokio::time::interval(Duration::from_millis(20));
            loop {
                tokio::select! {
                    _ = tick.tick() => {
                        let n = opus.encode(&[0i16; SAMPLES_PER_FRAME], &mut buf).unwrap();
                        lossy.send(voice.seal_frame(&buf[..n]).unwrap());
                    }
                    Some(msg) = say_rx.recv() => {
                        out.send_cells(vec![msg.seal(&mut seal).unwrap()]).await.unwrap();
                    }
                    Some(unit) = show_rx.recv() => {
                        out.send_cells(cam_seal.seal_cells(&unit).unwrap()).await.unwrap();
                    }
                    event = media.next_event() => match event {
                        Ok(CallWireEvent::Frame(wire)) => {
                            let Some(WireClass::Cell(track)) = classify(&wire) else { continue };
                            note(&cells, track);
                            if track == Track::Control {
                                let Ok(msg) = ControlMsg::open(&mut open, &wire) else { continue };
                                if let (ControlMsg::TrackOn { track: 1 | 2 }, true) = (&msg, wants) {
                                    let ControlMsg::TrackOn { track } = msg else { unreachable!() };
                                    let _ = say.send(ControlMsg::Want { track, layer: Layer::None });
                                }
                                note(&control, msg);
                            } else if track == CAM {
                                if let Ok(Some(unit)) = cam_open.open_cell(&wire) {
                                    note(&camera, unit);
                                }
                            }
                        }
                        Ok(CallWireEvent::PeerLeft | CallWireEvent::Closed) | Err(_) => break,
                        Ok(_) => {}
                    }
                }
            }
        });
        raw
    }
    fn say(&self, msg: ControlMsg) -> Instant {
        self.say.send(msg).unwrap();
        Instant::now()
    }
    fn carried(&self, track: Track, from: Instant) -> usize {
        count(&self.cells, from, |t| *t == track)
    }
    fn previews(&self, from: Instant) -> usize {
        count(&self.control, from, |m| {
            matches!(m, ControlMsg::Preview { .. })
        })
    }
}

/// The two ends' sockets, and the call's key.
async fn room(relay: &Relay) -> (CallMedia, CallMedia, String) {
    let ticket = CallTicket::mint();
    let a = relay.join(&ticket.call_id, Via::Quic, &Path::new()).await;
    let b = relay.join(&ticket.call_id, Via::Quic, &Path::new()).await;
    (a, b, ticket.key_b64)
}

/// Not a cell of a camera nobody watches; a preview at once, one when it has
/// settled, and no more for a long while. Watched, it begins with
/// a keyframe, and there are no previews; let go, it stops and they are back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_is_not_watched_is_previewed_and_not_sent() {
    let relay = Relay::start().await;
    let (a, b, key) = room(&relay).await;
    let sender = End::start(a, &key, true);
    let viewer = Raw::start(b, &key, false, true);
    let want = |layer| ControlMsg::Want { track: 1, layer };
    let t0 = Instant::now();
    sender.toggles.camera_on.store(true, Relaxed);
    wait("a preview", SOON, || viewer.previews(t0) > 0).await;
    secs(5.0).await;
    let n = viewer.previews(t0);
    assert_eq!(n, 2, "previews in five seconds");
    assert_eq!(viewer.carried(CAM, t0), 0, "cells of what nobody watches");

    let watched = viewer.say(want(Layer::Full));
    let took = wait("the camera", SOON, || viewer.carried(CAM, watched) > 0).await;
    eprintln!("first cell {took:?} after `want`");
    let told = |on| MediaEvent::PeerWatching { track: CAM, on };
    secs(3.0).await;
    assert!(sender.told(&told(true)) && !sender.told(&told(false)));
    assert!(count(&viewer.camera, watched, |_| true) > 20);
    let first = viewer.camera.lock().unwrap()[0].1.clone();
    let shown = video::Decoder::new().unwrap().decode(&first);
    assert!(
        shown.is_ok_and(|f| f.is_some()),
        "it begins with a keyframe"
    );
    let since = watched + Duration::from_millis(200);
    assert_eq!(viewer.previews(since), 0, "watched, and previewed as well");

    let let_go = viewer.say(want(Layer::None));
    wait("previews again", SOON, || viewer.previews(let_go) > 0).await;
    secs(3.0).await;
    let late = let_go + Duration::from_secs(1);
    assert_eq!(viewer.carried(CAM, late), 0, "cells after it was let go");
    assert!(sender.told(&told(false)));
}

/// Between two ends of this version: one stream at a time, the share's sound with the screen
/// and with nothing else, and a stream that ends is not watched when it is back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_stream_is_watched_at_a_time() {
    let relay = Relay::start().await;
    let (a, b, key) = room(&relay).await;
    let (sender, viewer) = (End::start(a, &key, true), End::start(b, &key, false));
    let t0 = Instant::now();
    for on in [
        &sender.toggles.camera_on,
        &sender.toggles.screen_on,
        &sender.toggles.screen_audio_on,
    ] {
        on.store(true, Relaxed);
    }
    wait("both previews", SOON, || {
        viewer.previews(CAM, t0) > 0 && viewer.previews(SCR, t0) > 0
    })
    .await;
    secs(1.0).await;
    assert_eq!(
        count(&viewer.seen.0, t0, |_| true),
        0,
        "nothing was clicked"
    );

    let mut let_go: Option<Track> = None;
    for (track, other, sound) in [(CAM, SCR, false), (SCR, CAM, true), (CAM, SCR, false)] {
        let at = viewer.watch(Some(track));
        let took = wait("its picture", SOON, || viewer.shown(track, at) > 0).await;
        eprintln!("{track:?}: first picture after {took:?} (before: {let_go:?})");
        secs(2.5).await;
        let settled = at + Duration::from_secs(1);
        assert!(viewer.shown(track, settled) > 10);
        assert_eq!(viewer.shown(other, settled), 0, "the other one");
        assert_eq!(viewer.shown(Track::ScreenAudio, settled) > 20, sound);
        assert_eq!(viewer.previews(track, settled), 0, "of what is watched");
        assert!(viewer.previews(other, at) > 0, "of what is not");
        assert!(sender.told(&MediaEvent::PeerWatching { track, on: true }));
        let_go = Some(track);
    }

    sender.toggles.camera_on.store(false, Relaxed);
    wait("the end of the watch", SOON, || {
        viewer.toggles.watch.get().is_none()
    })
    .await;
    let back = Instant::now();
    sender.toggles.camera_on.store(true, Relaxed);
    wait("its preview", SOON, || viewer.previews(CAM, back) > 0).await;
    secs(1.5).await;
    assert_eq!(viewer.shown(CAM, back), 0, "back, and not clicked");
    viewer.watch(Some(CAM));
    wait("its picture", SOON, || viewer.shown(CAM, back) > 0).await;
}

/// A stream that is on and not watched sends nothing for as long as it likes: it is not taken
/// for gone after forty seconds, and comes as soon as ever when it is wanted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stream_nobody_watches_is_not_taken_for_gone() {
    let relay = Relay::start().await;
    let (a, b, key) = room(&relay).await;
    let (sender, viewer) = (End::start(a, &key, true), End::start(b, &key, false));
    sender.toggles.camera_on.store(true, Relaxed);
    let at = viewer.watch(Some(CAM));
    wait("its picture", SOON, || viewer.shown(CAM, at) > 5).await;
    viewer.watch(None);
    secs(43.0).await;
    let off = MediaEvent::PeerTrack {
        track: CAM,
        on: false,
    };
    assert!(!viewer.told(&off), "said to be off");
    let at = viewer.watch(Some(CAM));
    let took = wait("its picture", SOON, || viewer.shown(CAM, at) > 0).await;
    eprintln!("first picture after {took:?}");
    secs(2.0).await;
    assert!(viewer.shown(CAM, at) > 20 && !viewer.told(&off));
}

/// A viewer from before all this never says what it wants: it is sent the camera as ever, and
/// no previews.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_viewer_that_never_says_want_is_streamed_to() {
    let relay = Relay::start().await;
    let (a, b, key) = room(&relay).await;
    let sender = End::start(a, &key, true);
    let viewer = Raw::start(b, &key, false, false);
    let t0 = Instant::now();
    sender.toggles.camera_on.store(true, Relaxed);
    let whole = || count(&viewer.camera, t0, |_| true);
    wait("the camera", Duration::from_secs(8), || whole() > 40).await;
    assert_eq!(viewer.previews(t0), 0);
    let watching = |e: &MediaEvent| matches!(e, MediaEvent::PeerWatching { .. });
    assert_eq!(count(&sender.events, t0, watching), 0, "it does not say");
}

/// A sender from before all this sends its camera whatever it is told: it is not shown until
/// it is watched, previews are made of it here, and it is there at once when it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_older_senders_camera_is_not_shown_until_it_is_watched() {
    let relay = Relay::start().await;
    let (a, b, key) = room(&relay).await;
    let sender = Raw::start(a, &key, true, false);
    let viewer = End::start(b, &key, false);
    wait("the call", SOON, || viewer.told(&MediaEvent::VoiceFlowing)).await;
    let t0 = sender.say(ControlMsg::TrackOn { track: 1 });
    let show = sender.show.clone();
    let filming = tokio::spawn(async move {
        let mut camera = Moving::new();
        let mut encoder = video::Encoder::realtime(video::Content::Camera).unwrap();
        loop {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let unit = encoder.encode(&camera.picture()).unwrap();
            if !unit.is_empty() && show.send(unit).is_err() {
                break;
            }
        }
    });
    wait("a preview", SOON, || viewer.previews(CAM, t0) > 0).await;
    secs(4.5).await;
    let n = viewer.previews(CAM, t0);
    assert_eq!(n, 2, "previews");
    assert_eq!(viewer.shown(CAM, t0), 0, "shown unasked");
    let wants = |layer| {
        let want = ControlMsg::Want { track: 1, layer };
        count(&sender.control, t0, |m| *m == want)
    };
    assert_eq!((wants(Layer::None), wants(Layer::Full)), (1, 0));
    let at = viewer.watch(Some(CAM));
    let took = wait("its picture", SOON, || viewer.shown(CAM, at) > 0).await;
    assert!(took < Duration::from_secs(1), "{took:?}");
    secs(1.0).await;
    assert!(viewer.shown(CAM, at) > 10);
    assert_eq!(wants(Layer::Full), 1);
    let at = viewer.watch(None) + Duration::from_millis(100);
    secs(1.0).await;
    assert_eq!(viewer.shown(CAM, at), 0, "shown after it was let go");
    filming.abort();
}
