//! What the page is told of a group call's people: from the ring to the last leave, with
//! real members' offers, terminals and dropped legs.

use std::collections::HashMap;
use std::time::Duration;

use client_core::callstate::{CallTerminalReason, CALL_RING_TIMEOUT_SECS};
use client_core::groupcall::GroupCallEvent;
use serde_json::json;

use super::*;
use crate::call::group_media_tests::{page, settle};
use crate::call::group_pump_tests::voice_call;
use crate::call::group_test_mesh::{
    device, device_knowing, group, offer, offer_at, terminal, ticket, Device, Group, BOB, CAROL,
    DAVE,
};

/// The offer of a member coming back: later than their leave, and one that does not ring.
fn return_of(g: &Group, name: &str, key: &str) -> InboundEvent {
    return_at(g, name, key, now_secs() + 1)
}

fn return_at(g: &Group, name: &str, key: &str, at: u64) -> InboundEvent {
    offer_at(&g.group_id, &g.ring, name, key, &ticket(), at, true)
}

/// A leave as every client sends it: good for a control's lifetime from the moment it is said.
fn leave_at(g: &Group, key: &str, at: u64) -> InboundEvent {
    let mut leave = terminal(g, key, CallTerminalReason::DeclinedHere);
    if let InboundEvent::GroupCallTerminalV2 { expires_at, .. } = &mut leave {
        *expires_at = at + client_core::callstate::CALL_SIGNAL_TTL_SECS;
    }
    leave
}

/// Everybody's standing, in the page's words.
async fn standings(dev: &Device, now: u64) -> Vec<(String, String)> {
    let s = dev.inner.lock().await;
    let people = match (&s.group_call, &s.group_claiming) {
        (Some(gc), _) => people(&s, gc, now),
        (None, Some(pending)) => people_joining(&s, &pending.offer, now),
        _ => panic!("no call"),
    };
    serde_json::to_value(people)
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            (
                p["username"].as_str().unwrap().to_string(),
                p["state"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn are(want: &[(&str, &str)]) -> Vec<(String, String)> {
    want.iter()
        .map(|(name, state)| (name.to_string(), state.to_string()))
        .collect()
}

async fn signal(dev: &Device, event: InboundEvent) {
    crate::call::group_signal::handle_group_answer_signal(&dev.inner, &dev.client, event).await;
}

/// Bob answers Alice's ring: while he is on his way in, and once he is in. Carol had turned
/// the ring down before he was in the call at all: she is not shown as ringing.
#[tokio::test]
async fn who_is_shown_from_the_answer_on() {
    let _device = crate::test_device::share().await;
    let g = group(CALL_RING_TIMEOUT_SECS);
    let bob = device(&g, "bob", BOB);
    let now = now_secs();
    bob.rung(&g, &ticket()).await;
    signal(&bob, terminal(&g, CAROL, CallTerminalReason::DeclinedHere)).await;
    let nonce = bob.answered().await;
    assert_eq!(
        standings(&bob, now).await,
        are(&[("alice", "connecting"), ("dave", "ringing")])
    );
    bob.won(&g, &nonce).await;
    let start = bob.starting(&g, &nonce).await.unwrap();
    let tickets = HashMap::from([("alice", ticket()), ("carol", ticket()), ("dave", ticket())]);
    let (installed, _stop) = bob.install(&g, start, &tickets).await;
    assert!(installed.is_ok());
    {
        // Alice's offer was in hand: Bob sits in a room for her (`establish_group_leg`).
        let mut s = bob.inner.lock().await;
        let gc = s.group_call.as_mut().unwrap();
        gc.legs_added.insert(g.alice_key.clone());
    }
    assert_eq!(
        standings(&bob, now).await,
        are(&[("alice", "connecting"), ("dave", "ringing")]),
        "the same people a moment later, now in the call"
    );
    // Alice is heard; Dave comes in and is not heard yet; Carol changed her mind.
    {
        let s = bob.inner.lock().await;
        let gc = s.group_call.as_ref().unwrap();
        gc.connected
            .lock()
            .unwrap()
            .insert(g.alice_key.clone(), "alice".into());
    }
    bob.deliver(offer(&g.group_id, &g.ring, "dave", DAVE, &ticket()))
        .await;
    bob.deliver(return_of(&g, "carol", CAROL)).await;
    assert_eq!(
        standings(&bob, now).await,
        are(&[
            ("alice", "in"),
            ("carol", "connecting"),
            ("dave", "connecting")
        ])
    );
    // Dave leaves: gone, though the ring still runs.
    signal(&bob, terminal(&g, DAVE, CallTerminalReason::DeclinedHere)).await;
    assert_eq!(
        standings(&bob, now).await,
        are(&[("alice", "in"), ("carol", "connecting")])
    );
}

/// A member who was in the call, left, and is coming back is shown from their word on, not
/// from the moment they are heard; and gone again when they change their mind.
#[tokio::test]
async fn a_member_coming_back_is_shown_before_they_are_heard() {
    let _device = crate::test_device::share().await;
    let g = group(CALL_RING_TIMEOUT_SECS);
    let bob = device(&g, "bob", BOB);
    let over = g.ring.deadline.ring_expires_at + 1;
    bob.in_call(&g, &g.ring).await;
    let hears = |key: &'static str| {
        let (inner, call) = (bob.inner.clone(), g.ring.call_instance.clone());
        async move {
            let mut s = inner.lock().await;
            crate::call::group_recover::mark_heard(&mut s, &call, key);
        }
    };
    hears(DAVE).await;
    hears(CAROL).await;
    let now = now_secs();
    signal(&bob, leave_at(&g, DAVE, now)).await;
    {
        let s = bob.inner.lock().await;
        let gc = s.group_call.as_ref().unwrap();
        gc.connected.lock().unwrap().remove(DAVE);
    }
    assert_eq!(standings(&bob, over).await, are(&[("carol", "in")]));
    crate::engine::observed::take();
    bob.deliver(return_at(&g, "dave", DAVE, now + 1)).await;
    assert_eq!(
        standings(&bob, over).await,
        are(&[("carol", "in"), ("dave", "connecting")])
    );
    let said = crate::engine::observed::take();
    assert!(
        said.iter().any(|e| e.contains(r#""kind":"coming""#)),
        "the page is not told: {said:?}"
    );
    signal(&bob, leave_at(&g, DAVE, now + 1)).await;
    assert_eq!(standings(&bob, over).await, are(&[("carol", "in")]));
    bob.deliver(return_at(&g, "dave", DAVE, now + 2)).await;
    hears(DAVE).await;
    assert_eq!(
        standings(&bob, over).await,
        are(&[("carol", "in"), ("dave", "in")])
    );
}

/// The ring's own end: a member who never answered is not shown any more.
#[tokio::test]
async fn nobody_rings_past_the_ring() {
    let _device = crate::test_device::share().await;
    let g = group(CALL_RING_TIMEOUT_SECS);
    let bob = device(&g, "bob", BOB);
    bob.rung(&g, &ticket()).await;
    let nonce = bob.answered().await;
    let over = g.ring.deadline.ring_expires_at + 1;
    assert_eq!(
        standings(&bob, over).await,
        are(&[("alice", "connecting")]),
        "on the way in"
    );
    bob.won(&g, &nonce).await;
    let start = bob.starting(&g, &nonce).await.unwrap();
    let tickets = HashMap::from([("alice", ticket()), ("carol", ticket()), ("dave", ticket())]);
    let _installed = bob.install(&g, start, &tickets).await;
    assert_eq!(standings(&bob, over - 1).await.len(), 3);
    assert_eq!(standings(&bob, over).await, are(&[]), "in the call");
}

/// A call we came back to rings nobody, and the rooms a way back in opens for every member
/// of the group do not make them members of the call: only those believed in it.
#[tokio::test]
async fn a_way_back_in_shows_only_who_was_there() {
    let (dev, _events) = voice_call(true, Duration::from_secs(60)).await;
    {
        let mut s = dev.inner.lock().await;
        let mut gc = s.group_call.take().unwrap();
        gc.connected
            .lock()
            .unwrap()
            .insert(CAROL.into(), "carol".into());
        crate::call::group_seen::left_call(&mut s, &gc);
        let seen = crate::call::group_seen::running(&s, &gc.group_id);
        assert!(seen.is_some(), "left with Carol in it: it runs");
        gc.connected.lock().unwrap().clear();
        gc.rejoin = Some(crate::call::group_rejoin::Rejoin {
            latest: seen,
            ..Default::default()
        });
        gc.my_tickets = [("carol".into(), ticket()), ("dave".into(), ticket())].into();
        gc.legs_added.extend([CAROL.to_string(), DAVE.to_string()]);
        s.group_call = Some(gc);
    }
    assert_eq!(
        standings(&dev, now_secs()).await,
        are(&[("carol", "connecting")])
    );
}

/// A dropped member is reconnecting for as long as the page was told so, and gone after —
/// however long the pair goes on being pursued.
#[tokio::test]
async fn a_dropped_member_is_reconnecting_until_given_up_on() {
    for on in [true, false] {
        let (dev, events) = voice_call(on, Duration::from_millis(900)).await;
        let now = now_secs();
        let send = |event| events.send(event).unwrap();
        send(GroupCallEvent::PeerConnected {
            peer_key: CAROL.into(),
        });
        settle().await;
        assert_eq!(standings(&dev, now).await, are(&[("carol", "in")]));
        send(GroupCallEvent::PeerLeft {
            peer_key: CAROL.into(),
        });
        // (Bob owns their pair: his recovery of it starts only seconds later.)
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert_eq!(
            standings(&dev, now).await,
            are(&[("carol", "reconnecting")]),
            "with group sharing {on}"
        );
        tokio::time::sleep(Duration::from_millis(1100)).await;
        assert_eq!(standings(&dev, now).await, are(&[]), "given up on");
    }
}

/// Whoever speaks is said to the page by name, once per change — whichever engine runs —
/// and is quiet the moment their leg ends. The same in the status a reloaded page reads.
#[tokio::test]
async fn who_speaks_is_said_by_name_and_ends_with_the_leg() {
    for on in [false, true] {
        let (dev, events) = voice_call(on, Duration::from_secs(60)).await;
        let send = |event| events.send(event).unwrap();
        let speaking = |on| GroupCallEvent::Speaking {
            peer_key: CAROL.into(),
            on,
        };
        // Before the leg has a name there is nobody to light.
        send(speaking(true));
        send(speaking(false));
        send(GroupCallEvent::PeerConnected {
            peer_key: CAROL.into(),
        });
        settle().await;
        assert!(page().iter().all(|e| e["kind"] != "speaking"));
        send(speaking(true));
        send(GroupCallEvent::SelfSpeaking { on: true });
        settle().await;
        assert_eq!(
            page(),
            vec![
                json!({ "kind": "speaking", "username": "carol", "on": true }),
                json!({ "kind": "speaking", "me": true, "on": true }),
            ]
        );
        {
            let s = dev.inner.lock().await;
            let gc = s.group_call.as_ref().unwrap();
            assert!(people(&s, gc, now_secs())[0].speaking && gc.stage.we_speak());
        }
        send(GroupCallEvent::PeerLeft {
            peer_key: CAROL.into(),
        });
        settle().await;
        assert_eq!(
            page().first(),
            Some(&json!({ "kind": "speaking", "username": "carol", "on": false })),
            "with group sharing {on}"
        );
        assert!(!dev
            .inner
            .lock()
            .await
            .group_call
            .as_ref()
            .unwrap()
            .stage
            .speaks("carol"));
    }
}

/// A member of the group who is nobody's contact here is shown like any other.
#[tokio::test]
async fn a_member_who_is_no_contact_is_shown() {
    let _device = crate::test_device::share().await;
    let g = group(CALL_RING_TIMEOUT_SECS);
    let bob = device_knowing(
        &g,
        crate::call::group_test_mesh::account("bob"),
        BOB,
        |name| name == "alice",
    );
    bob.rung(&g, &ticket()).await;
    bob.deliver(offer(&g.group_id, &g.ring, "dave", DAVE, &ticket()))
        .await;
    bob.answered().await;
    assert_eq!(
        standings(&bob, now_secs()).await,
        are(&[
            ("alice", "connecting"),
            ("carol", "ringing"),
            ("dave", "connecting")
        ])
    );
}

/// The pictures come once, by name, for everybody the call can show.
#[tokio::test]
async fn faces_are_the_group_s_other_members_and_us() {
    let g = group(CALL_RING_TIMEOUT_SECS);
    let bob = device(&g, "bob", BOB);
    let mut s = bob.inner.lock().await;
    let picture = "data:image/png;base64,iVBORw0KGgo=".to_string();
    assert!(s.history.set_contact_avatar(CAROL, Some(picture.clone())));
    let faces = serde_json::to_value(faces(&s, &g.group_id).unwrap()).unwrap();
    assert_eq!(faces["me"]["username"], "bob");
    let members: Vec<_> = faces["members"].as_array().unwrap().iter().collect();
    assert_eq!(members.len(), 3);
    for m in members {
        let want = if m["username"] == "carol" {
            json!(picture)
        } else {
            json!(null)
        };
        assert_eq!(m["avatar"], want, "{}", m["username"]);
    }
    assert!(super::faces(&s, "no such group").is_err());
}
