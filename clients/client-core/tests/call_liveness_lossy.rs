//! A bad link is not a dead one.
//!
//! The other side of `call_liveness`: a session ends when it has heard nothing from its
//! peer for `media::PEER_SILENCE_DROP`, and nothing short of a path that has stopped
//! carrying anything may get there. Datagram loss of five and ten per cent, the link
//! stalling for 300 ms every two seconds, and a single stall of five seconds (a Wi-Fi
//! roam, a train between two cells) must all leave the call up — and say how long the
//! longest wait for the peer's voice actually was, which is the margin the threshold has.
//!
//! Its own binary because loss like this may demote QUIC for the rest of the process
//! (`quicmedia::demote_quic_media`); see the harness.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

mod common;
#[path = "liveness/harness.rs"]
mod harness;
use harness::*;

/// `for_secs` of a flowing call while `stall_every` holds each path for `stall` at a time
/// (the two paths out of step); both ends must still be in the call.
async fn bad_link(via: [Via; 2], loss: [f64; 2], stall: Duration, stall_every: Duration) {
    let call = Call::up(via, false).await;
    call.a_path.loss(loss[0]);
    call.b_path.loss(loss[1]);
    let stalls = {
        let (a, b) = (call.a_path.clone(), call.b_path.clone());
        tokio::spawn(async move {
            loop {
                a.stall(stall);
                tokio::time::sleep(stall_every / 2).await;
                b.stall(stall);
                tokio::time::sleep(stall_every / 2).await;
            }
        })
    };
    let for_secs = 40;
    let before = [&call.a, &call.b].map(|e| e.audio.heard.load(Ordering::Relaxed));
    tokio::time::sleep(Duration::from_secs(for_secs)).await;
    stalls.abort();
    let after = [&call.a, &call.b].map(|e| e.audio.heard.load(Ordering::Relaxed));
    let gaps = [&call.a, &call.b].map(|e| e.audio.longest_gap_ms.load(Ordering::Relaxed));
    eprintln!(
        "bad link ({via:?}, loss {loss:?}, {stall:?} stalls every {stall_every:?}), {for_secs} \
         s: caller heard {} frames, callee {} (of {} each way); longest wait between two: \
         {} / {} ms",
        after[0] - before[0],
        after[1] - before[1],
        for_secs * 50,
        gaps[0],
        gaps[1]
    );
    assert!(
        call.a.running() && call.b.running(),
        "{via:?}: a bad but live link was taken for a dead one: caller {}, callee {}",
        call.a.how(),
        call.b.how()
    );
    call.hang_up();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lossy_stalling_link_is_not_a_dead_one_on_quic() {
    bad_link(
        [Via::Quic, Via::Quic],
        [0.10, 0.05],
        Duration::from_millis(300),
        Duration::from_secs(2),
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stalling_link_is_not_a_dead_one_on_websocket() {
    // (TCP loses nothing here; what loss does to it is delay, which the stalls are.)
    bad_link(
        [Via::Ws, Via::Ws],
        [0.0, 0.0],
        Duration::from_millis(300),
        Duration::from_secs(2),
    )
    .await;
}

/// One long stall, both ways, on one end's path: everything held for five seconds, then
/// delivered. The voice comes back at both ends, and the call is still up ten seconds on.
///
/// The machine's own pauses add to the stall, and a call that hears nothing for
/// `media::PEER_SILENCE_DROP` (8 s) is right to end. So when one ends, how long it had
/// really heard nothing decides: up to [`STALL_AND_SLACK`] it gave up on the stall, and the
/// test fails; beyond, the stall was not the one meant, and it says so ([`NOT_MEANT`]).
async fn one_long_stall(via: [Via; 2]) {
    let call = Call::up(via, false).await;
    let ends = [&call.a, &call.b];
    let heard = || ends.map(|e| e.audio.heard.load(Ordering::Relaxed));
    tokio::time::sleep(Duration::from_secs(2)).await;
    call.a_path.stall(STALL);
    let from = Instant::now();
    tokio::time::sleep(STALL).await;
    let held = heard();
    let back = || {
        heard()
            .iter()
            .zip(held)
            .all(|(now, then)| *now >= then + 50)
    };
    while ends.iter().all(|e| e.running()) && !(back() && from.elapsed() > STALL * 3) {
        assert!(
            from.elapsed() < Duration::from_secs(90),
            "{via:?}: the voice did not come back after the stall: {held:?} frames heard by \
             its end, {:?} now",
            heard()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let gaps = ends.map(|e| e.audio.longest_gap_ms.load(Ordering::Relaxed));
    eprintln!(
        "one 5 s stall ({via:?}): longest wait for the peer's voice {} / {} ms",
        gaps[0], gaps[1]
    );
    // The first to end: the other one may only have been told.
    let first = ends
        .iter()
        .filter_map(|e| Some((e.ended.lock().unwrap().as_ref()?.0, e)))
        .min_by_key(|(at, _)| *at);
    if let Some((at, end)) = first {
        let silence = end.audio.silent_before(at);
        let said = format!(
            "{via:?}: after {silence:?} without the peer: caller {}, callee {}",
            call.a.how(),
            call.b.how()
        );
        assert!(
            silence > STALL_AND_SLACK,
            "a 5 s stall ended the call: {said}"
        );
        panic!("{NOT_MEANT} {said}");
    }
    call.hang_up();
}

const STALL: Duration = Duration::from_secs(5);
const STALL_AND_SLACK: Duration = Duration::from_secs(7);
const NOT_MEANT: &str = "the machine stood still for longer than the stall:";

/// Runs [`one_long_stall`] as `test`, in a process of its own, again if the machine spoilt
/// it. (A process of its own: seconds of held acknowledgements read as loss, which can demote
/// QUIC for all that runs in the process, a second attempt and the other tests included.)
async fn ridden_out(test: &str, via: [Via; 2]) {
    const INSIDE: &str = "SONA_TEST_STALL_INSIDE";
    if std::env::var_os(INSIDE).is_some() {
        return one_long_stall(via).await;
    }
    for _ in 0..5 {
        let mut inside = std::process::Command::new(std::env::current_exe().unwrap());
        inside
            .args(["--exact", test, "--nocapture"])
            .env(INSIDE, "1");
        let run = tokio::task::spawn_blocking(move || inside.output().unwrap())
            .await
            .unwrap();
        let said = [run.stdout, run.stderr].map(|b| String::from_utf8_lossy(&b).into_owned());
        eprintln!("{}{}", said[0], said[1]);
        if run.status.success() {
            assert!(said[0].contains("1 passed"), "{test} is not in this binary");
            return;
        }
        assert!(said[1].contains(NOT_MEANT), "see above");
    }
    panic!("five times out of five, {NOT_MEANT} too busy to tell");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_five_second_stall_is_ridden_out_on_quic() {
    let test = "a_five_second_stall_is_ridden_out_on_quic";
    ridden_out(test, [Via::Quic, Via::Quic]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_five_second_stall_is_ridden_out_on_websocket() {
    let test = "a_five_second_stall_is_ridden_out_on_websocket";
    ridden_out(test, [Via::Ws, Via::Ws]).await;
}
