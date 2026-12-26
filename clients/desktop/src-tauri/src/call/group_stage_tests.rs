//! The stage on its own: what the page is told about members' streams, and the one of them
//! watched here — no engine, no session.

use std::time::Duration;

use super::*;
use serde_json::json;

const CAROL: &str = "carol-key";
const DAVE: &str = "dave-key";

fn on_event(id: u8, user: &str, since: u64, served: Option<&str>) -> Value {
    let mut event = json!({
        "kind": "member_stream", "username": user, "stream": "screen", "id": id,
        "on": true, "since": since,
    });
    if let Some(served) = served {
        event["served"] = served.into();
    }
    event
}

fn off_event(id: u8, user: &str, why: &str) -> Value {
    json!({
        "kind": "member_stream", "username": user, "stream": "screen", "id": id,
        "on": false, "reason": why,
    })
}

/// A share comes on, is watched, is served as a thumbnail and then reduced, stops. The same
/// member's camera is a stream of its own.
#[test]
fn a_share_is_told_on_served_and_off() {
    let stage = GroupStage::new(true);
    assert_eq!(
        stage.track_on(CAROL, "carol", Track::Screen, 1000),
        Some(on_event(3, "carol", 1000, None))
    );
    assert_eq!(
        stage.track_on(CAROL, "carol", Track::Camera, 1000).unwrap()["id"],
        4
    );
    assert_eq!(
        stage.track_on(CAROL, "carol", Track::ScreenAudio, 1000),
        None,
        "not a picture"
    );
    for track in [Track::Camera, Track::Screen] {
        assert_eq!(
            stage.serving(CAROL, track, Layer::Full, false),
            None,
            "nobody watches it"
        );
    }
    assert_eq!(stage.watch("carol", Track::Screen), Ok(None));
    assert_eq!(
        stage.serving(CAROL, Track::Screen, Layer::Thumb, false),
        Some(on_event(3, "carol", 1000, Some("thumb")))
    );
    assert_eq!(
        stage.serving(CAROL, Track::Screen, Layer::Thumb, false),
        None,
        "the same again changes nothing"
    );
    assert_eq!(
        stage.serving(CAROL, Track::Screen, Layer::Thumb, true),
        Some(on_event(3, "carol", 1000, Some("reduced")))
    );
    assert_eq!(
        stage.serving(CAROL, Track::Screen, Layer::Full, false),
        Some(on_event(3, "carol", 1000, Some("full")))
    );
    // `Layer::None`: no label at all.
    assert_eq!(
        stage.serving(CAROL, Track::Screen, Layer::None, false),
        Some(on_event(3, "carol", 1000, None))
    );
    assert_eq!(
        stage.streams_status(),
        json!([{ "username": "carol", "stream": "screen", "id": 3, "since": 1000 },
               { "username": "carol", "stream": "camera", "id": 4, "since": 1000 }])
    );
    let end = stage
        .track_off(CAROL, Track::Screen, Ended::Stopped)
        .unwrap();
    assert_eq!(end.id, 3);
    assert_eq!(end.event, off_event(3, "carol", "stopped"));
    assert_eq!(stage.track_off(CAROL, Track::Screen, Ended::Stopped), None);
    assert_eq!(stage.streams_status().as_array().unwrap().len(), 1);
    // Stopped is over: back on, it is a new share (since, served).
    assert_eq!(
        stage.track_on(CAROL, "carol", Track::Screen, 5000),
        Some(on_event(3, "carol", 5000, None)),
        "the same id: a dropped leg or a stop never lets it go"
    );
}

/// A dropped leg ends its streams ("dropped") but keeps when they began, what was served
/// and that one is watched: back, the share is the same share in the same place, and is
/// watched as it was. A leave forgets all of it and gives the id back.
#[test]
fn a_drop_keeps_the_stream_and_a_leave_does_not() {
    let stage = GroupStage::new(true);
    stage.track_on(CAROL, "carol", Track::Screen, 1000);
    stage.watch("carol", Track::Screen).unwrap();
    stage.serving(CAROL, Track::Screen, Layer::Full, false);
    let ended = stage.member_off(CAROL, Ended::Dropped);
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0].event, off_event(3, "carol", "dropped"));
    let carols = Some((CAROL.to_string(), Track::Screen));
    assert_eq!(stage.engine_watch().get(), carols, "still watched");
    assert_eq!(
        stage.track_on(CAROL, "carol", Track::Screen, 9000),
        Some(on_event(3, "carol", 1000, Some("full"))),
        "the same stream, in the same place in the order"
    );
    // The leave: the id goes back, and she is not watched any more.
    let ended = stage.release_member(CAROL);
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0].event, off_event(3, "carol", "left"));
    assert_eq!(stage.get(CAROL, Track::Screen), None);
    assert_eq!(stage.engine_watch().get(), None);
    // A frame still in flight from the leaver takes nothing back.
    assert_eq!(stage.frame_id(CAROL, Track::Screen), None);
    assert_eq!(stage.get(CAROL, Track::Screen), None);
    // Back in the call (her announcement): a member again, her old id again.
    assert_eq!(
        stage.track_on(CAROL, "carol", Track::Screen, 20_000),
        Some(on_event(3, "carol", 20_000, None))
    );
    assert_eq!(stage.frame_id(CAROL, Track::Screen), None, "not of itself");
    assert_eq!(stage.watch("carol", Track::Screen), Ok(None));
    assert_eq!(stage.frame_id(CAROL, Track::Screen), Some(3));
}

/// A member on two devices for a moment (the call moving from one to the other): the stream
/// that came on last is the one watched. Watching another gives back the id of the one it
/// ends, whose tile comes down.
#[test]
fn a_member_s_stream_is_watched_on_the_device_it_came_on_last() {
    let stage = GroupStage::new(true);
    stage.track_on(CAROL, "carol", Track::Camera, 1); // 3
    stage.track_on("carol-desktop", "carol", Track::Camera, 2); // 4
    stage.track_on(DAVE, "dave", Track::Screen, 3); // 5
    assert_eq!(stage.watch("carol", Track::Camera), Ok(None));
    assert_eq!(
        stage.engine_watch().get(),
        Some(("carol-desktop".into(), Track::Camera))
    );
    assert_eq!(stage.watch("dave", Track::Screen), Ok(Some(4)));
    assert_eq!(stage.unwatch(), Some(5));
    assert_eq!(stage.unwatch(), None);
    assert!(stage.watch("dave", Track::Camera).is_err(), "not on");
}

/// Only the share watched here is heard, at its sharer's own level.
#[test]
fn only_the_share_watched_is_heard_at_its_sharer_s_level() {
    let stage = GroupStage::new(true);
    stage.track_on(CAROL, "carol", Track::Screen, 1);
    stage.track_on(DAVE, "dave", Track::Screen, 2);
    assert_eq!(stage.audible(CAROL, Some("carol")), None);
    assert_eq!(stage.audible(DAVE, Some("dave")), None);
    stage.watch("dave", Track::Screen).unwrap();
    assert_eq!(stage.audible(CAROL, Some("carol")), None);
    assert_eq!(stage.audible(DAVE, Some("dave")), Some(50));
    stage.set_share_gain("dave", 140);
    assert_eq!(stage.audible(DAVE, Some("dave")), Some(140));
    stage.set_share_muted("dave", true);
    assert_eq!(stage.audible(DAVE, Some("dave")), Some(0));
    assert_eq!(stage.share_volume("dave"), (140, true), "the slider kept");
    stage.set_share_muted("dave", false);
    assert_eq!(stage.share_volume("dave"), (140, false));
    assert_eq!(stage.share_volume("carol"), (50, false), "per sharer");
    // Not watched any more: not heard. Nor is the share of a member whose camera is.
    stage.unwatch();
    assert_eq!(stage.audible(DAVE, Some("dave")), None);
    stage.track_on(DAVE, "dave", Track::Camera, 3);
    stage.watch("dave", Track::Camera).unwrap();
    assert_eq!(stage.audible(DAVE, Some("dave")), None);
}

/// Who receives our share, by name; several devices of one member are one name. Our camera's
/// audience is its own.
#[test]
fn reach_is_by_name() {
    let stage = GroupStage::new(true);
    stage.set_viewers(
        Track::Screen,
        vec![CAROL.into(), "carol-phone".into()],
        vec![DAVE.into(), "frank-key".into()],
        vec![DAVE.into()],
    );
    let name = |key: &str| key.split('-').next().unwrap().to_string();
    assert_eq!(
        stage.reach(Track::Screen, name, vec!["erin".into()]),
        json!({ "watchers": ["carol", "dave"], "seen": ["carol", "dave", "frank"],
                "cant": ["erin"], "limited": ["dave"] })
    );
    let nobody = json!({ "watchers": [], "seen": [], "cant": [], "limited": [] });
    assert_eq!(stage.reach(Track::Camera, name, Vec::new()), nobody);
    stage.set_viewers(Track::Screen, Vec::new(), Vec::new(), Vec::new());
    assert_eq!(stage.reach(Track::Screen, name, Vec::new()), nobody);
}

/// A member whose leg dropped is reconnecting until they are heard (on any device), leave,
/// or the window runs out.
#[test]
fn reconnecting_lasts_until_back_gone_or_the_window() {
    let stage = GroupStage::new(false);
    let now = TokioInstant::now();
    let soon = now + Duration::from_secs(5);
    assert_eq!(stage.next_lapse(), None);
    stage.heard(CAROL, "carol");
    assert!(stage.was_heard(CAROL) && !stage.was_heard(DAVE));
    stage.dropped(CAROL, "carol", soon);
    stage.dropped(DAVE, "dave", soon + Duration::from_secs(1));
    assert_eq!(stage.reconnecting(), vec!["carol", "dave"]);
    assert_eq!(stage.next_lapse(), Some(soon));
    // Carol back on another device: no longer reconnecting.
    stage.heard("carol-desktop", "carol");
    assert_eq!(stage.reconnecting(), vec!["dave"]);
    // Not yet; then Dave's window runs out — unless he is in the call on another device.
    assert!(stage.lapsed(now, &HashSet::new()).is_empty());
    let later = soon + Duration::from_secs(2);
    let dave_elsewhere = HashSet::from(["dave".to_string()]);
    assert!(stage.lapsed(later, &dave_elsewhere).is_empty());
    assert!(
        stage.reconnecting().is_empty(),
        "his window is over either way"
    );
    stage.dropped(DAVE, "dave", soon);
    assert_eq!(stage.lapsed(later, &HashSet::new()), vec!["dave"]);
    // A leave ends it at once.
    stage.dropped(CAROL, "carol", soon);
    stage.release_member(CAROL);
    assert_eq!(stage.next_lapse(), None);
}

/// A stream watched here whose owner drops is waited for as long as they are: not back, it
/// ends ("lost"); back without it, it ends soon after ("stopped").
#[test]
fn a_stream_watched_is_waited_for_with_its_owner() {
    let over = |stage: &GroupStage| stage.watch_news().pop().unwrap()["reason"].clone();
    let stage = GroupStage::new(true);
    let until = TokioInstant::now() + Duration::from_secs(120);
    let drop_carol = || {
        stage.heard(CAROL, "carol");
        stage.track_on(CAROL, "carol", Track::Camera, 1);
        stage.watch("carol", Track::Camera).unwrap();
        stage.watch_news();
        stage.member_off(CAROL, Ended::Dropped);
        stage.dropped(CAROL, "carol", until);
        assert_eq!(stage.next_lapse(), Some(until));
    };
    drop_carol();
    stage.lapsed(until, &HashSet::new());
    assert_eq!(over(&stage), "lost");
    drop_carol();
    stage.heard(CAROL, "carol");
    let soon = stage.next_lapse().expect("waiting for her camera");
    assert!(soon < until);
    stage.lapsed(soon, &HashSet::new());
    assert_eq!(over(&stage), "stopped");
    assert_eq!((stage.next_lapse(), stage.watching()), (None, Value::Null));
}

/// The live stage is the newest call's, and a call that ends lets go of its own only.
#[test]
fn the_live_stage_is_let_go_by_its_own_call_only() {
    let _rigs = super::super::group_media_tests::RIGS.blocking_lock();
    let first = GroupStage::new(true);
    let held = CallStage::live(first.clone());
    assert!(live().is_some_and(|s| s.same(&first)));
    let second = GroupStage::new(true);
    let newer = CallStage::live(second.clone());
    drop(held);
    assert!(
        live().is_some_and(|s| s.same(&second)),
        "the older call let go of the newer one's"
    );
    drop(newer);
    assert!(live().is_none());
    // A voice call's stage is never live.
    let voice = CallStage::voice(GroupStage::new(false));
    assert!(live().is_none() && !voice.media());
}

/// A preview goes to the page by the member's name, of what is on and not watched; the latest
/// is there for a page that reloads, and goes with its stream.
#[test]
fn a_preview_is_of_a_stream_that_is_on_and_not_watched() {
    let stage = GroupStage::new(true);
    let preview = |n: u16| client_core::media::preview::Preview {
        aspect: n,
        data: "AAAA".into(),
    };
    let of = |aspect: f64| {
        json!({
            "kind": "preview", "username": "alice", "stream": "camera",
            "aspect": aspect, "data": "AAAA",
        })
    };
    assert_eq!(stage.preview("a-key", Track::Camera, preview(150)), None);
    stage.track_on("a-key", "alice", Track::Camera, 1);
    let told = stage.preview("a-key", Track::Camera, preview(150));
    assert_eq!(told, Some(of(1.5)));
    stage.preview("a-key", Track::Camera, preview(56));
    assert_eq!(stage.previews(), json!([of(0.56)]));
    stage.watch("alice", Track::Camera).unwrap();
    assert_eq!(stage.preview("a-key", Track::Camera, preview(150)), None);
    stage.track_off("a-key", Track::Camera, Ended::Stopped);
    assert_eq!(stage.previews(), json!([]));
}
