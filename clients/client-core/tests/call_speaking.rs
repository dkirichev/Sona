//! Who is heard speaking in a 1:1 call: the engine tells its shell when the peer's voice
//! starts and when it stops (`PeerSpeaking`), from the sound itself, through the real relay.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use client_core::call::{run_call, AudioIo, CallTicket, SAMPLES_PER_FRAME};
use client_core::media::MediaEvent;
use client_core::Client;

mod common;
#[path = "liveness/harness.rs"]
mod harness;
use harness::*;

/// What `end` was told of its peer speaking, in order.
fn told(end: &End) -> Vec<bool> {
    let events = end.events.lock().unwrap();
    events
        .iter()
        .filter_map(|(_, e)| match e {
            MediaEvent::PeerSpeaking { on } => Some(*on),
            _ => None,
        })
        .collect()
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(Instant::now() < deadline, "{what}: not within 5 s");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// A microphone somebody talks into while `talking`.
#[derive(Clone, Default)]
struct Mouth {
    talking: Arc<AtomicBool>,
    phase: f32,
}

impl AudioIo for Mouth {
    fn read_frame(&mut self, buf: &mut [i16; SAMPLES_PER_FRAME]) -> bool {
        let loud = self.talking.load(Ordering::Relaxed);
        for s in buf.iter_mut() {
            *s = if loud {
                (self.phase.sin() * 6000.0) as i16
            } else {
                0
            };
            self.phase += 2.0 * std::f32::consts::PI * 440.0 / 48_000.0;
        }
        true
    }
    fn write_frame(&mut self, _frame: &[i16; SAMPLES_PER_FRAME]) {}
}

async fn talked_to(via: Via) {
    let relay = Relay::start().await;
    let room = CallTicket::mint();
    let path = Path::new();
    let ours = relay.join(&room.call_id, via, &path).await;
    let ours = End::start(ours, &room.key_b64, true, false);
    let client = Client::new(&relay.base, &relay.ws, &relay.pinned);
    let theirs = client.join_call_ws(&room.call_id).await.unwrap();
    let mouth = Mouth::default();
    let (stop, stop_rx) = tokio::sync::watch::channel(false);
    let (events, _) = tokio::sync::mpsc::unbounded_channel();
    let (key, io) = (room.key_b64.clone(), mouth.clone());
    let peer = tokio::spawn(async move {
        let _ = run_call(theirs, &key, false, io, stop_rx, Arc::default(), events).await;
    });
    until("the voice", || {
        ours.audio.heard.load(Ordering::Relaxed) > 25
    })
    .await;
    assert!(
        told(&ours).is_empty(),
        "a quiet peer taken for a speaking one"
    );
    let talk = |on| mouth.talking.store(on, Ordering::Relaxed);
    talk(true);
    until("they start", || told(&ours) == [true]).await;
    // How loud we play them is ours: turned right down, they are still speaking.
    ours.toggles.voice_gain.store(0, Ordering::Relaxed);
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(told(&ours), [true]);
    talk(false);
    until("they stop", || told(&ours) == [true, false]).await;
    // Cut off in the middle of a word: not left speaking.
    talk(true);
    until("again", || told(&ours) == [true, false, true]).await;
    path.set(DOWN_LOST);
    until("cut off", || told(&ours) == [true, false, true, false]).await;
    drop(stop);
    peer.abort();
    ours.hang_up();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_peer_is_heard_speaking_on_quic() {
    talked_to(Via::Quic).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_peer_is_heard_speaking_on_websocket() {
    talked_to(Via::Ws).await;
}
