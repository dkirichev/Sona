use std::time::Duration;

use client_core::groupcall::GroupCallEvent;
use serde_json::json;

use super::super::group_media_tests::{page, settle};
use super::super::group_pump_tests::{past_drop_grace, voice_call};
use super::super::group_test_mesh::{CAROL, DAVE};
use super::super::reconnect::begin_resume;
use super::*;
use crate::call::system::tests::a_call;
use crate::state::PendingReconnect;

/// A dropped 1:1 call goes on knowing its peer's mute while it reconnects, and the resumed
/// session — which finds it by its room — replaces it with its first word.
#[test]
fn a_resumed_call_keeps_what_it_knew_until_the_peer_says_otherwise() {
    let mut s = Session::default();
    let call = a_call("ring", "old-room");
    assert_eq!(
        call.media.mics.one(),
        None,
        "known before anything was said"
    );
    assert_eq!(
        call.media.mics.heard_one(Some(true)),
        json!({ "kind": "peer_muted", "muted": true })
    );
    let rc = PendingReconnect::of(&call);
    drop(call);
    assert_eq!(rc.media.mics.one(), Some(true), "lost in the drop");
    begin_resume(&mut s, rc, "new-room");
    assert_eq!(PeerMics::of_resume(&s, "another-room").one(), None);
    let resumed = PeerMics::of_resume(&s, "new-room");
    assert_eq!(resumed.one(), Some(true));
    resumed.heard_one(Some(false));
    // It is the call's: what `call_status` reads once the session is installed.
    let r = s.resuming.as_ref().unwrap();
    assert_eq!(r.rc.media.mics.one(), Some(false));
}

/// A peer that says nothing is not known, and its session's first word says so to the page —
/// which may have been left with a word from the call before.
#[test]
fn a_peer_that_does_not_say_is_not_unmuted() {
    let mics = PeerMics::default();
    let unknown = json!({ "kind": "peer_muted", "muted": null });
    assert_eq!(mics.heard_one(None), unknown);
    assert_eq!(mics.one(), None);
    mics.heard_one(Some(true));
    assert_eq!(mics.heard_one(None), unknown);
    assert_eq!(mics.one(), None);
}

fn connected(of: &[(&str, &str)]) -> HashMap<String, String> {
    of.iter()
        .map(|(key, name)| (key.to_string(), name.to_string()))
        .collect()
}

/// A member who moves the call from their phone to their computer is in it twice for a
/// moment: muted only if both devices are, and not known while one of them has not said.
#[test]
fn a_member_on_two_devices_is_muted_when_both_are() {
    let mics = PeerMics::default();
    let muted = |now: Option<bool>| {
        Some(json!({ "kind": "peer_muted", "username": "carol", "muted": now }))
    };
    let phone = connected(&[("phone", "carol"), ("d", "dave")]);
    assert_eq!(
        mics.heard(&phone, "phone", "carol", Some(true)),
        muted(Some(true))
    );
    // The computer comes up beside it and has not said yet.
    let both = connected(&[("phone", "carol"), ("computer", "carol"), ("d", "dave")]);
    assert_eq!(mics.changed(&both, "carol"), muted(None));
    assert!(mics.members(&both).is_empty());
    assert_eq!(
        mics.heard(&both, "computer", "carol", Some(false)),
        muted(Some(false))
    );
    assert_eq!(mics.members(&both), [("carol".to_string(), false)].into());
    // The phone lets go: nothing changed.
    let computer = connected(&[("computer", "carol"), ("d", "dave")]);
    assert_eq!(mics.heard(&computer, "phone", "carol", None), None);
    assert_eq!(
        mics.heard(&computer, "computer", "carol", Some(true)),
        muted(Some(true))
    );
    assert_eq!(
        mics.members(&computer),
        [("carol".to_string(), true)].into()
    );
}

fn mic(peer_key: &str, muted: Option<bool>) -> GroupCallEvent {
    GroupCallEvent::PeerMic {
        peer_key: peer_key.into(),
        muted,
    }
}

/// A group call's members, through its pump: each change told once and by name, what
/// `call_status` answers the same, an older version's member never claimed to be anything;
/// and a member whose leg drops is not known until they are back and say it again.
#[tokio::test]
async fn a_group_member_s_mute_is_told_by_name_and_goes_with_their_leg() {
    let (dev, events) = voice_call(true, Duration::from_secs(20)).await;
    let send = |event| events.send(event).unwrap();
    let up = |key: &str| GroupCallEvent::PeerConnected {
        peer_key: key.into(),
    };
    let status = || async {
        let s = dev.inner.lock().await;
        let call = s.group_call.as_ref().expect("the call goes on");
        let connected = call.connected.lock().unwrap().clone();
        json!(call.media.mics.members(&connected))
    };
    send(up(CAROL));
    send(mic(CAROL, Some(false)));
    send(up(DAVE));
    send(mic(DAVE, None)); // an older version
    send(mic(CAROL, Some(true)));
    send(mic(CAROL, Some(true)));
    settle().await;
    assert_eq!(
        page(),
        vec![
            json!({ "kind": "peer_connected", "username": "carol", "gshare": true, "gcam": true }),
            json!({ "kind": "peer_muted", "username": "carol", "muted": false }),
            json!({ "kind": "peer_connected", "username": "dave" }),
            json!({ "kind": "peer_muted", "username": "carol", "muted": true }),
        ]
    );
    assert_eq!(status().await, json!({ "carol": true }));
    // Her leg drops, and comes back.
    send(GroupCallEvent::PeerLeft {
        peer_key: CAROL.into(),
    });
    past_drop_grace().await;
    assert_eq!(
        page(),
        vec![
            json!({ "kind": "peer_muted", "username": "carol", "muted": null }),
            json!({ "kind": "peer_left", "username": "carol", "reason": "dropped" }),
        ]
    );
    assert_eq!(status().await, json!({}));
    send(up(CAROL));
    send(mic(CAROL, Some(true)));
    settle().await;
    assert_eq!(
        page(),
        vec![
            json!({ "kind": "peer_connected", "username": "carol", "gshare": true, "gcam": true }),
            json!({ "kind": "peer_muted", "username": "carol", "muted": true }),
        ]
    );
    assert_eq!(status().await, json!({ "carol": true }));
}

/// The same with group sharing off.
#[tokio::test]
async fn with_group_sharing_off_a_member_s_mute_is_told_too() {
    let (_dev, events) = voice_call(false, Duration::from_millis(30)).await;
    events
        .send(GroupCallEvent::PeerConnected {
            peer_key: CAROL.into(),
        })
        .unwrap();
    events.send(mic(CAROL, Some(true))).unwrap();
    settle().await;
    assert_eq!(
        page(),
        vec![
            json!({ "kind": "peer_connected", "username": "carol" }),
            json!({ "kind": "peer_muted", "username": "carol", "muted": true }),
        ]
    );
}
