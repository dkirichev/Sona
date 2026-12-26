//! The members of a call and its media, on the rig of [`super`]: who watches ours, a member
//! that drops and one that leaves, and every way a call ends.

use super::*;

/// Who watches our share, and our camera: by name, those that cannot (older versions) by the
/// caps their devices sent or proved on the leg, and again when the call's membership changes
/// while either is on.
#[tokio::test]
async fn share_reach_follows_the_audience_and_the_members() {
    let rig = rig().await;
    rig.connected(CAROL).await;
    rig.connected(DAVE).await;
    {
        let s = rig.dev.inner.lock().await;
        let media = crate::call::group_share::share_switches(&s).unwrap();
        crate::call::capture::switch_screen(media, true);
    }
    page();
    let reach = |stream: &str, watchers: Value, seen: Value, cant: Value, limited: Value| {
        json!({ "kind": "share_reach", "stream": stream, "watchers": watchers, "seen": seen,
                "cant": cant, "limited": limited })
    };
    rig.event(GroupMediaEvent::Viewers {
        track: Track::Screen,
        full: vec![CAROL.into()],
        thumb: Vec::new(),
        limited: Vec::new(),
    })
    .await;
    let (none, carol, dave) = (json!([]), json!(["carol"]), json!(["dave"]));
    assert_eq!(
        page(),
        vec![reach(
            "screen",
            carol.clone(),
            carol.clone(),
            dave.clone(),
            none.clone()
        )]
    );
    // Dave's device proves on the leg that it can: known from now on, and the page told.
    for (cap, gcam, cant) in [
        (GROUP_SHARE_CAP, false, dave.clone()),
        (GROUP_CAMERA_CAP, true, none.clone()),
    ] {
        rig.event(GroupMediaEvent::Capable {
            peer_key: DAVE.into(),
            cap,
        })
        .await;
        assert_eq!(
            page(),
            vec![
                json!({ "kind": "peer_connected", "username": "dave", "gshare": true,
                        "gcam": gcam }),
                reach(
                    "screen",
                    carol.clone(),
                    carol.clone(),
                    none.clone(),
                    none.clone()
                ),
            ]
        );
        assert_eq!(
            rig.status().await["camera_reach"]["cant"],
            cant,
            "a camera is another matter"
        );
    }
    assert_eq!(
        rig.call(|c| c.peer_caps.group_camera(DAVE)).await,
        Some(true)
    );
    // Our camera, watched by both, Dave held on the small picture; our screen is not touched.
    rig.event(GroupMediaEvent::Viewers {
        track: Track::Camera,
        full: vec![CAROL.into()],
        thumb: vec![DAVE.into()],
        limited: vec![DAVE.into()],
    })
    .await;
    let both = json!(["carol", "dave"]);
    assert_eq!(
        page(),
        vec![reach(
            "camera",
            both.clone(),
            both,
            none.clone(),
            dave.clone()
        )]
    );
    assert_eq!(rig.status().await["reach"]["watchers"], carol);
    // Carol's leg drops while we share: the reach again, without her. (Dave, on a version
    // that shows a preview unasked, sees something and does not watch.)
    rig.event(GroupMediaEvent::Viewers {
        track: Track::Screen,
        full: Vec::new(),
        thumb: vec![DAVE.into()],
        limited: Vec::new(),
    })
    .await;
    page();
    rig.event(GroupMediaEvent::PeerLeft {
        peer_key: CAROL.into(),
    })
    .await;
    past_drop_grace().await;
    let events = page();
    assert_eq!(
        events.last().unwrap(),
        &reach("screen", none.clone(), dave, none.clone(), none)
    );
}

/// A member's leg dropping is not their leaving: the page hears "dropped", their share ends
/// "dropped", they are reconnecting; back, their share returns on the same id, in the same
/// place in the order, and is watched as it was. Their terminal — before or after
/// the leg goes — is a leave, and gives the id back.
#[tokio::test]
async fn a_drop_comes_back_and_a_leave_does_not() {
    let rig = rig().await;
    rig.connected(CAROL).await;
    rig.connected(DAVE).await;
    rig.track(CAROL, true).await;
    let since = page().last().unwrap()["since"].clone();
    click(Some(("carol", "screen"))).unwrap();
    page();
    rig.event(GroupMediaEvent::PeerLeft {
        peer_key: CAROL.into(),
    })
    .await;
    assert_eq!(
        page(),
        Vec::<serde_json::Value>::new(),
        "a drop said before its grace"
    );
    past_drop_grace().await;
    assert_eq!(
        page(),
        vec![
            json!({ "kind": "member_stream", "username": "carol", "stream": "screen", "id": 3,
                    "on": false, "reason": "dropped" }),
            json!({ "kind": "peer_left", "username": "carol", "reason": "dropped" }),
        ]
    );
    assert_eq!(rig.sent(), vec![(3, 0, 0, 5)]);
    let reconnecting = |rig: &Rig| {
        let inner = rig.dev.inner.clone();
        async move {
            let s = inner.lock().await;
            let g = s.group_call.as_ref().unwrap();
            crate::call::group_share::stage_status(&s.history, g).unwrap()["reconnecting"].clone()
        }
    };
    assert_eq!(reconnecting(&rig).await, json!(["carol"]));
    let carols = json!({ "username": "carol", "stream": "screen" });
    assert_eq!(rig.status().await["watching"], carols);
    // The pair is brought back (`group_recover`): her leg is up, her share re-announced.
    rig.connected(CAROL).await;
    assert_eq!(reconnecting(&rig).await, json!([]));
    rig.track(CAROL, true).await;
    let events = page();
    let back = events.last().unwrap();
    assert_eq!(
        (back["id"].clone(), back["since"].clone()),
        (json!(3), since)
    );
    assert_eq!(rig.status().await["watching"], carols);
    assert_eq!(rig.watched().await, Some((CAROL.into(), Track::Screen)));
    rig.step(Step::Video(CAROL, Track::Screen, (64, 36))).await;
    assert_eq!(rig.sent().len(), 1, "without a click");
    // Dave hangs up: his terminal, then his leg ends.
    rig.track(DAVE, true).await;
    page();
    let leave = rig.terminal(DAVE, CallTerminalReason::DeclinedHere);
    crate::call::group_signal::handle_group_answer_signal(&rig.dev.inner, &rig.dev.client, leave)
        .await;
    assert_eq!(
        stream(&page()),
        vec![
            json!({ "kind": "member_stream", "username": "dave", "stream": "screen",
                     "id": 4, "on": false, "reason": "left" })
        ]
    );
    assert_eq!(
        rig.call(|c| c.stage.get(DAVE, Track::Screen)).await,
        Some(None)
    );
    rig.event(GroupMediaEvent::PeerLeft {
        peer_key: DAVE.into(),
    })
    .await;
    assert_eq!(
        page(),
        vec![json!({ "kind": "peer_left", "username": "dave", "reason": "left" })]
    );
    // Carol's leg drops, and then her terminal comes (within the grace, as a hang-up's
    // does): it was a leave after all, and the page never heard of a drop.
    rig.event(GroupMediaEvent::PeerLeft {
        peer_key: CAROL.into(),
    })
    .await;
    let leave = rig.terminal(CAROL, CallTerminalReason::DeclinedHere);
    crate::call::group_signal::handle_group_answer_signal(&rig.dev.inner, &rig.dev.client, leave)
        .await;
    past_drop_grace().await;
    let events = page();
    assert!(
        events.contains(&json!({ "kind": "peer_left", "username": "carol", "reason": "left" })),
        "{events:?}"
    );
    assert!(
        !events.iter().any(|e| e["reason"] == "dropped"),
        "a leave shown as a drop first: {events:?}"
    );
    assert!(
        events.contains(
            &json!({ "kind": "member_stream", "username": "carol", "stream": "screen",
                                  "id": 3, "on": false, "reason": "left" })
        ),
        "her share not ended: {events:?}"
    );
    assert!(events.contains(&watching_nothing("left")), "{events:?}");
    assert_eq!(rig.watched().await, None);
    assert_eq!(reconnecting(&rig).await, json!([]));
}

/// However the call ends, the engine is stopped, the page's commands reach nothing of it,
/// and what it captured stops — hang-up, the coordinator's end, the engine's own end or
/// failure, and the session dropping it (vault lock, account wipe, no answer: all take it).
#[tokio::test]
async fn every_end_takes_the_media_down() {
    let g = Arc::new(group(CALL_RING_TIMEOUT_SECS));
    for how in [
        "hang-up",
        "coordinator",
        "engine end",
        "engine failure",
        "taken",
    ] {
        let rig = rig_in(g.clone(), &[]).await;
        {
            let s = rig.dev.inner.lock().await;
            let media = crate::call::group_share::share_switches(&s).unwrap();
            crate::call::capture::switch_screen(media, true);
            crate::call::capture::switch_camera(media, true);
        }
        page();
        match how {
            "hang-up" => {
                crate::call::group_end::group_call_hangup_inner(&rig.dev.inner)
                    .await
                    .unwrap();
            }
            "coordinator" => {
                let end = rig.terminal(&rig.g.alice_key, CallTerminalReason::CallerCancelled);
                crate::call::group_signal::handle_group_answer_signal(
                    &rig.dev.inner,
                    &rig.dev.client,
                    end,
                )
                .await;
            }
            "engine end" => rig.step(Step::End).await,
            "engine failure" => rig.step(Step::Fail).await,
            _ => drop(rig.dev.inner.lock().await.group_call.take()),
        }
        settle().await;
        assert!(rig.dev.inner.lock().await.group_call.is_none(), "{how}");
        if how.starts_with("engine") {
            assert!(kinds(&page()).contains(&"ended"), "{how}");
        } else {
            assert!(rig.stopped.load(SeqCst), "{how}: the engine runs on");
        }
        assert!(crate::call::group_stage::live().is_none(), "{how}");
        let stopped: Vec<Capturing> = CAPTURE_STOPPED.with(|s| s.borrow_mut().drain(..).collect());
        assert_eq!(
            stopped,
            vec![Capturing {
                camera: true,
                screen: true,
                screen_audio: false
            }],
            "{how}"
        );
    }
}
