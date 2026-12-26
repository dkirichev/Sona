use super::*;

fn ms(t0: Instant, ms: u64) -> Instant {
    t0 + Duration::from_millis(ms)
}

/// Drive a [`Focus`] every 10 ms through `page(ms)` until `until`; the `want`s it sent.
fn drive(
    f: &mut Focus,
    t0: Instant,
    from: u64,
    until: u64,
    page: impl Fn(u64) -> Layer,
) -> Vec<(u64, Layer)> {
    let mut sent = Vec::new();
    let mut at = from;
    while at < until {
        if let Some(layer) = f.poll(page(at), ms(t0, at)) {
            sent.push((at, layer));
        }
        at += 10;
    }
    sent
}

#[test]
fn the_full_stream_is_asked_for_half_a_second_into_the_stage() {
    let t0 = Instant::now();
    let mut f = Focus::new();
    let sent = drive(&mut f, t0, 0, 3_000, |_| Layer::Full);
    // The thumbnail at once (it shows while the full stream comes), the full stream at 0.5 s.
    assert_eq!(sent, vec![(0, Layer::Thumb), (500, Layer::Full)]);
    assert_eq!(f.asked(), Some(Layer::Full));
}

#[test]
fn a_share_off_the_stage_is_let_go_twenty_seconds_later() {
    let t0 = Instant::now();
    let mut f = Focus::new();
    drive(&mut f, t0, 0, 1_000, |_| Layer::Full);
    let sent = drive(&mut f, t0, 1_000, 30_000, |_| Layer::Thumb);
    assert_eq!(sent, vec![(21_000, Layer::Thumb)]);
    // Back on stage within the twenty seconds: nothing was ever let go, nothing is said.
    let mut g = Focus::new();
    drive(&mut g, t0, 0, 1_000, |_| Layer::Full);
    let sent = drive(&mut g, t0, 1_000, 60_000, |at| {
        if at < 19_000 {
            Layer::Thumb
        } else {
            Layer::Full
        }
    });
    assert!(sent.is_empty(), "{sent:?}");
}

#[test]
fn not_shown_at_all_pauses_the_thumbnail_and_lets_the_full_stream_go_as_late() {
    let t0 = Instant::now();
    let mut f = Focus::new();
    let sent = drive(&mut f, t0, 0, 2_000, |at| {
        if at < 1_000 {
            Layer::Thumb
        } else {
            Layer::None
        }
    });
    assert_eq!(sent, vec![(0, Layer::Thumb), (1_000, Layer::None)]);
    // And back: a thumbnail again at once, the full stream half a second on stage.
    let sent = drive(&mut f, t0, 2_000, 4_000, |_| Layer::Full);
    assert_eq!(sent, vec![(2_000, Layer::Thumb), (2_500, Layer::Full)]);
    let sent = drive(&mut f, t0, 4_000, 30_000, |_| Layer::None);
    assert_eq!(sent, vec![(24_000, Layer::None)]);
}

/// However the page flips, the relay sees no more than the promised rate: a `want` at most
/// every [`WANT_EVERY`], the full stream asked for at most once per stay on stage of half
/// a second, and let go only twenty seconds after a stay ended.
#[test]
fn rapid_stage_flipping_never_exceeds_the_promised_rate() {
    let t0 = Instant::now();
    let mut rng = 0x2545_f491u32;
    let mut rand = move || {
        rng ^= rng << 13;
        rng ^= rng >> 17;
        rng ^= rng << 5;
        rng
    };
    for period in [10u64, 50, 120, 300, 490, 510, 900, 5_000] {
        let mut f = Focus::new();
        // Flip on a jittered period, among all three.
        let mut flips = Vec::new();
        let mut at = 0;
        while at < 300_000 {
            flips.push((
                at,
                [Layer::Full, Layer::Thumb, Layer::None][rand() as usize % 3],
            ));
            at += period / 2 + rand() as u64 % period.max(1);
        }
        let page = |ms: u64| {
            flips
                .iter()
                .rev()
                .find(|(at, _)| *at <= ms)
                .map_or(Layer::Full, |(_, l)| *l)
        };
        let sent = drive(&mut f, t0, 0, 300_000, page);
        for pair in sent.windows(2) {
            assert!(
                pair[1].0 - pair[0].0 >= WANT_EVERY.as_millis() as u64,
                "period {period}: {pair:?}"
            );
        }
        let fulls: Vec<u64> = sent
            .iter()
            .filter(|(_, l)| *l == Layer::Full)
            .map(|(at, _)| *at)
            .collect();
        let stage = STAGE_AFTER.as_millis() as u64;
        for full in &fulls {
            // Asked for only after half a second on stage without a break — decided
            // then, and sent then or once the spacing allows.
            let decided = (full.saturating_sub(WANT_EVERY.as_millis() as u64)..=*full)
                .step_by(10)
                .any(|end| {
                    end >= stage
                        && (end - stage..=end)
                            .step_by(10)
                            .all(|ms| page(ms) == Layer::Full)
                });
            assert!(decided, "period {period}: full asked at {full} ms");
        }
        // Let go only after twenty seconds off stage: the first `want` after a full one.
        let mut full = false;
        for (at, layer) in &sent {
            if *layer == Layer::Full {
                full = true;
                continue;
            }
            if std::mem::take(&mut full) {
                let off = (at - RELEASE_AFTER.as_millis() as u64..*at)
                    .step_by(10)
                    .all(|ms| page(ms) != Layer::Full);
                assert!(off, "period {period}: let go at {at} ms");
            }
        }
        // Flipping every few milliseconds never stays on stage long enough.
        if period <= 10 {
            assert!(fulls.is_empty(), "period {period}: {fulls:?}");
        }
    }
}

#[test]
fn a_new_leg_hears_what_is_asked_at_once() {
    let t0 = Instant::now();
    let mut f = Focus::new();
    drive(&mut f, t0, 0, 1_000, |_| Layer::Full);
    assert!(drive(&mut f, t0, 1_000, 5_000, |_| Layer::Full).is_empty());
    f.restarted();
    let sent = drive(&mut f, t0, 5_000, 8_000, |_| Layer::Full);
    assert_eq!(sent, vec![(5_000, Layer::Full)], "no half second again");
    // Also while a change waits out the spacing.
    let mut g = Focus::new();
    drive(&mut g, t0, 0, 10, |_| Layer::Thumb);
    g.restarted();
    assert_eq!(g.poll(Layer::None, ms(t0, 20)), Some(Layer::None));
}

#[test]
fn a_stale_want_after_a_newer_one_is_ignored() {
    let mut asked = Asked::new();
    assert_eq!(asked.layer(), Layer::Thumb, "said nothing: the thumbnail");
    assert!(asked.apply(4, Layer::Full));
    assert_eq!(asked.layer(), Layer::Full);
    // Sent before it, arriving after it: history.
    assert!(!asked.apply(3, Layer::None));
    assert!(!asked.apply(4, Layer::None), "the same cell twice");
    assert_eq!(asked.layer(), Layer::Full);
    assert!(asked.apply(9, Layer::Thumb));
    assert_eq!(asked.layer(), Layer::Thumb);
    // A new leg numbers from the start again; what was asked stands until it is said.
    asked.restarted();
    assert_eq!(asked.layer(), Layer::Thumb);
    assert!(asked.apply(0, Layer::Full));
    assert_eq!(asked.layer(), Layer::Full);
}

#[test]
fn serving_is_said_on_change_and_on_every_new_leg_and_heard_in_order() {
    let mut served = Served::default();
    assert_eq!(
        served.update(Layer::Thumb, false),
        Some((Layer::Thumb, false))
    );
    assert_eq!(served.update(Layer::Thumb, false), None);
    assert_eq!(
        served.update(Layer::Thumb, true),
        Some((Layer::Thumb, true))
    );
    served.restarted();
    assert_eq!(
        served.update(Layer::Thumb, true),
        Some((Layer::Thumb, true))
    );

    let mut told = Told::default();
    assert_eq!(
        told.apply(1, Layer::Thumb, false),
        Some((Layer::Thumb, false))
    );
    assert_eq!(
        told.apply(3, Layer::Full, false),
        Some((Layer::Full, false))
    );
    assert_eq!(told.apply(2, Layer::Thumb, true), None, "history");
    assert_eq!(told.apply(4, Layer::Full, false), None, "no change");
    assert_eq!(told.now(), Some((Layer::Full, false)));
    told.restarted();
    assert_eq!(
        told.apply(0, Layer::Thumb, true),
        Some((Layer::Thumb, true))
    );
}

const CAM: usize = 0;
const SCR: usize = 1;

/// Everything it has to say now.
fn says(
    w: &mut Watching,
    watched: Option<usize>,
    on: [bool; 2],
    at: Instant,
) -> Vec<(usize, Layer)> {
    std::iter::from_fn(|| w.poll(watched, on, at)).collect()
}

#[test]
fn what_is_watched_is_asked_for_at_once_and_everything_else_is_not() {
    let t0 = Instant::now();
    let mut w = Watching::default();
    assert_eq!(says(&mut w, None, [false; 2], t0), [], "nothing is on");
    // Both go on, nothing is watched: neither is wanted, and a sharer of a version that
    // sends a thumbnail unless told otherwise is told.
    assert_eq!(
        says(&mut w, None, [true; 2], t0),
        [(CAM, Layer::None), (SCR, Layer::None)]
    );
    assert_eq!(
        says(&mut w, None, [true; 2], ms(t0, 9_000)),
        [],
        "said once"
    );
    assert!(!w.asks(CAM) && !w.asks(SCR));
    assert_eq!(
        says(&mut w, Some(CAM), [true; 2], ms(t0, 9_010)),
        [(CAM, Layer::Full)]
    );
    assert!(w.asks(CAM) && !w.asks(SCR));
    // "Stop watching": at once.
    assert_eq!(
        says(&mut w, None, [true; 2], ms(t0, 9_020)),
        [(CAM, Layer::None)]
    );
    assert!(!w.asks(CAM));
}

#[test]
fn a_switch_between_one_members_streams_stops_the_first_before_it_starts_the_second() {
    let t0 = Instant::now();
    let mut w = Watching::default();
    says(&mut w, Some(CAM), [true; 2], t0);
    assert_eq!(
        says(&mut w, Some(SCR), [true; 2], ms(t0, 3_000)),
        [(CAM, Layer::None), (SCR, Layer::Full)]
    );
}

#[test]
fn clicks_in_a_row_stop_at_once_and_start_no_more_often_than_promised() {
    let t0 = Instant::now();
    let mut w = Watching::default();
    let mut started = Vec::new();
    let mut watching = false;
    // Watch and stop, ten times a second, for ten seconds.
    for step in 0..1_000u64 {
        let at = ms(t0, step * 10);
        let watched = (step / 5 % 2 == 0).then_some(SCR);
        for (slot, layer) in says(&mut w, watched, [false, true], at) {
            assert_eq!(slot, SCR);
            if layer == Layer::Full {
                started.push(at);
            }
            watching = layer == Layer::Full;
        }
        assert!(watched.is_some() || !watching, "a stop is never held back");
    }
    assert!(started.len() > 5, "{} starts", started.len());
    for two in started.windows(2) {
        assert!(two[1] - two[0] >= WANT_EVERY);
    }
}

#[test]
fn a_new_leg_and_a_track_that_goes_on_anew_hear_what_is_watched_at_once() {
    let t0 = Instant::now();
    let mut w = Watching::default();
    says(&mut w, Some(CAM), [true; 2], t0);
    w.restarted();
    assert_eq!(
        says(&mut w, Some(CAM), [true; 2], ms(t0, 10)),
        [(SCR, Layer::None), (CAM, Layer::Full)]
    );
    // Its camera goes off and on again: asked for anew.
    w.track_changed(CAM);
    assert_eq!(says(&mut w, Some(CAM), [false, true], ms(t0, 4_000)), []);
    w.track_changed(CAM);
    assert_eq!(
        says(&mut w, Some(CAM), [true; 2], ms(t0, 5_000)),
        [(CAM, Layer::Full)]
    );
}

/// A new leg is a pair that dropped, or a member who left the call and is back: only the
/// second has let go of what it watched, and neither has said so yet.
#[test]
fn on_a_new_leg_a_viewer_with_cameras_is_granted_nothing_until_it_asks() {
    let mut asked = [Asked::new(); 2];
    assert!(asked[SCR].apply(1, Layer::Full));
    assert!(asked[CAM].apply(2, Layer::Full));
    assert_eq!(granted(&asked, true), [Layer::Full, Layer::None]);
    for a in &mut asked {
        a.restarted();
    }
    assert_eq!(granted(&asked, true), [Layer::None; 2]);
    // One from before `gcam1` is granted what it was.
    assert_eq!(granted(&asked, false), [Layer::None, Layer::Full]);
    // What it says on this leg counts, and what it said on the last does not beside it.
    assert!(asked[SCR].apply(1, Layer::Full));
    assert_eq!(granted(&asked, true), [Layer::None, Layer::Full]);
    assert!(asked[SCR].apply(2, Layer::None));
    assert_eq!(granted(&asked, true), [Layer::None; 2]);
}

#[test]
fn a_viewer_with_cameras_is_granted_one_stream_and_only_what_it_asked_for() {
    let mut asked = [Asked::new(); 2];
    assert_eq!(granted(&asked, true), [Layer::None; 2], "said nothing");
    assert!(asked[SCR].apply(1, Layer::Full));
    assert_eq!(granted(&asked, true), [Layer::None, Layer::Full]);
    // Both: the one it asked for last, in the order it said it.
    assert!(asked[CAM].apply(2, Layer::Full));
    assert_eq!(granted(&asked, true), [Layer::Full, Layer::None]);
    assert!(asked[SCR].apply(3, Layer::Full));
    assert_eq!(granted(&asked, true), [Layer::None, Layer::Full]);
    // Its stop of the one leaves the other.
    assert!(asked[SCR].apply(4, Layer::None));
    assert_eq!(granted(&asked, true), [Layer::Full, Layer::None]);
}

#[test]
fn a_viewer_from_before_cameras_is_granted_what_it_always_was() {
    let mut asked = [Asked::new(); 2];
    assert_eq!(granted(&asked, false), [Layer::None, Layer::Thumb]);
    asked[SCR].apply(1, Layer::Full);
    assert_eq!(granted(&asked, false), [Layer::None, Layer::Full]);
    asked[SCR].share_over();
    assert_eq!(granted(&asked, false), [Layer::None, Layer::Thumb]);
    // Whatever it says of a camera, it has not shown that it can take one.
    asked[CAM].apply(2, Layer::Full);
    assert_eq!(granted(&asked, false), [Layer::None, Layer::Thumb]);
}

#[test]
fn a_preview_goes_to_who_can_watch_and_is_sent_nothing() {
    for layer in [Layer::Thumb, Layer::Full] {
        // One that watches the screen gets one of the camera, and of nothing it is sent.
        assert!(previewed(([Layer::None, layer], true), 0));
        assert!(!previewed(([Layer::None, layer], true), 1));
    }
    assert!(previewed(([Layer::None; 2], true), 1));
    // A version from before cameras knows no previews.
    assert!(!previewed(([Layer::None; 2], false), 0));
    assert!(!previewed(([Layer::None; 2], false), 1));
}
