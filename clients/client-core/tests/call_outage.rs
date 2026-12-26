//! A call whose network is gone for a few seconds is heard again as soon as it is back.
//!
//! The outages here are shorter than the eight seconds of silence that end a session
//! (`media::PEER_SILENCE_DROP`): the session goes on, and the voice has to come back on the
//! path it has, both ways, within [`HEARD_WITHIN`] of the network's return. Longer ones are in
//! `call_liveness`.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use client_core::call::CallTicket;

mod common;
#[path = "liveness/harness.rs"]
mod harness;
use harness::*;

const HEARD_WITHIN: Duration = Duration::from_millis(1500);

/// The caller's network carries nothing for `outage`, then everything. How long after its
/// return each end heard the other.
async fn outage(via: [Via; 2], muted: bool, cut: u8, outage: Duration) {
    let call = Call::up(via, muted).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    call.a_path.set(cut);
    tokio::time::sleep(outage).await;
    // What is heard from here on; the last of what was on its way is long gone.
    let before = [&call.a, &call.b].map(|e| e.audio.heard.load(Ordering::Relaxed));
    let back = Instant::now();
    call.a_path.set(OPEN);
    let mut heard = [None; 2];
    while back.elapsed() < Duration::from_secs(6) && heard.iter().any(Option::is_none) {
        for (i, end) in [&call.a, &call.b].into_iter().enumerate() {
            // (A tenth of a second of voice, not a frame that slipped through.)
            if heard[i].is_none() && end.audio.heard.load(Ordering::Relaxed) >= before[i] + 5 {
                heard[i] = Some(back.elapsed());
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    eprintln!(
        "{via:?}, {outage:?} without a network: caller hears again after {}, callee after {}",
        secs(heard[0]),
        secs(heard[1])
    );
    // And it stays: a second later voice still flows both ways, in the same session.
    let then = [&call.a, &call.b].map(|e| e.audio.heard.load(Ordering::Relaxed));
    tokio::time::sleep(Duration::from_secs(1)).await;
    let flowing = [&call.a, &call.b]
        .iter()
        .zip(then)
        .all(|(e, n)| e.running() && e.audio.heard.load(Ordering::Relaxed) >= n + 40);
    call.hang_up();
    for (who, took) in ["caller", "callee"].into_iter().zip(heard) {
        assert!(
            took.is_some_and(|d| d <= HEARD_WITHIN),
            "{outage:?} without a network: the {who} hears the other after {}",
            secs(took)
        );
    }
    assert!(flowing, "{outage:?}: voice did not go on after the outage");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn voice_is_back_at_once_after_three_seconds_without_a_network() {
    outage(
        [Via::Quic, Via::Quic],
        false,
        BLACKHOLE,
        Duration::from_secs(3),
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn voice_is_back_at_once_after_five_seconds_without_a_network() {
    outage(
        [Via::Quic, Via::Quic],
        false,
        BLACKHOLE,
        Duration::from_secs(5),
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn voice_is_back_at_once_after_four_seconds_without_a_network() {
    outage(
        [Via::Quic, Via::Ws],
        true,
        BLACKHOLE,
        Duration::from_secs(4),
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn voice_is_back_at_once_after_the_way_down_was_dead() {
    outage(
        [Via::Quic, Via::Quic],
        false,
        DOWN_LOST,
        Duration::from_secs(5),
    )
    .await;
}

/// Nobody speaks, a link loses some packets and stalls: the call stays where it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_quiet_call_on_a_bad_link_stays_on_its_socket() {
    let call = Call::up([Via::Quic, Via::Quic], true).await;
    call.a_path.loss(0.1);
    for _ in 0..8 {
        call.a_path.stall(Duration::from_millis(600));
        tokio::time::sleep(Duration::from_millis(1500)).await;
    }
    let running = call.a.running() && call.b.running();
    call.hang_up();
    assert!(running, "the call ended");
    assert_eq!((call.a_path.addresses(), call.b_path.addresses()), (1, 1));
}

/// Nothing but a ping every two seconds goes over it, and that is no silence.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_leg_alone_in_its_room_stays_on_its_socket() {
    let relay = Relay::start().await;
    let path = Path::new();
    let mut leg = relay
        .join(&CallTicket::mint().call_id, Via::Quic, &path)
        .await;
    let _ = tokio::time::timeout(Duration::from_secs(9), async {
        while leg.next_event().await.is_ok() {}
    })
    .await;
    assert_eq!(path.addresses(), 1);
}
