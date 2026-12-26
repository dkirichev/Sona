//! Cameras in a group call, and one stream watched at a time: a member's camera or its
//! screen, sent to whoever clicked it and to nobody else.
//!
//! The first two tests are the cross-section CI runs (debug, wide bounds). The rest are the
//! release gates, beside `gates.rs`'s and with its reading of voice, frame rates and queues:
//!
//! ```text
//! cargo test --release -p client-core --test group_share -- --ignored --nocapture gate_cameras --test-threads=1
//! ```
//!
//! Everywhere: a leg nothing is watched over carries a voice leg's bytes ([`QUIET`]) however
//! many cameras and screens are on, and a leg whose viewer stopped is one a second later.

use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use std::time::Duration;

use client_core::groupshare::api::Layer;
use client_core::media::uplink::CAMERA_LADDER;
use client_core::media::Track;

use super::baseline::{breaches, home, SHARE_DEBUG};
use super::engine::GroupMedia;
use super::gates::{fps_floor, steady, tick_over, voice_over, STEADY_SECS};
use super::look::{fps, full, notes, share_lines};
use super::mesh::{run_mesh, Action, MemberSpec, MeshOutcome, MeshSpec, Via};
use super::riglock;
use super::smoke::transports;
use super::video::Shown;

/// What a leg nobody watches anything over carries, kbit/s: a voice leg's (as
/// `baseline::RELEASE`), and up to a dozen control cells a second.
const QUIET: std::ops::RangeInclusive<f64> = 100.0..=190.0;
/// How soon after "stop" a stream's bytes have stopped, ms.
const STOPPED_MS: u32 = 1_000;

const CAM: Track = Track::Camera;
const SCR: Track = Track::Screen;

/// What `viewer` was shown of `owner`'s `track` in `[from, to)`.
fn seen(
    out: &MeshOutcome,
    viewer: usize,
    (owner, track): (usize, Track),
    w: (u32, u32),
) -> Vec<Shown> {
    out.members[viewer]
        .frames
        .between(&format!("m{owner}"), track, w.0, w.1)
}

/// The first full frame of it at or after `from`, ms after that.
fn first(out: &MeshOutcome, viewer: usize, of: (usize, Track), from: u32) -> Option<u32> {
    full(&seen(out, viewer, of, (from, u32::MAX)))
        .first()
        .map(|s| s.at - from)
}

/// `engine`'s member `viewer` clicks "Watch" on `what` (`None`: stops).
fn click(engine: &Arc<GroupMedia>, viewer: usize, what: Option<(usize, Track)>) -> Action {
    let engine = engine.clone();
    Action::Call(Arc::new(move |_| engine.watch(viewer, what)))
}

fn on(m: usize, track: Track) -> Action {
    match track {
        Track::Camera => Action::Camera(m, true),
        _ => Action::Share(m, true),
    }
}

/// Bits a second `from` put on its leg to `to`, in kbit/s.
fn kbps(out: &MeshOutcome, from: usize, to: usize, w: (u32, u32)) -> f64 {
    out.leg_bps(from, to, w).0 / 1000.0
}

/// The rung `m`'s camera or screen settled at in a window (the worst of its lines).
fn rung(out: &MeshOutcome, m: usize, track: Track, w: (u32, u32)) -> usize {
    let line = match track {
        Track::Camera => "camera uplink:",
        _ => "screen uplink:",
    };
    out.members[m]
        .stats
        .iter()
        .filter(|(at, l)| (w.0..w.1).contains(at) && l.contains(line))
        .filter_map(|(_, l)| {
            let digits = l.split("fan r").nth(1)?;
            digits
                .split(|c: char| !c.is_ascii_digit())
                .next()?
                .parse()
                .ok()
        })
        .max()
        .unwrap_or(usize::MAX)
}

/// The fps floor for a rung of a track's ladder (`gates::fps_floor`'s reading).
fn floor(track: Track, rung: usize) -> f64 {
    match track {
        Track::Camera => {
            let fps = CAMERA_LADDER[rung.min(CAMERA_LADDER.len() - 1)].fps;
            // (The harness's camera paints twenty a second.)
            (f64::from(fps).min(20.0) * 0.6).max(3.0)
        }
        _ => fps_floor(rung),
    }
}

fn print(out: &MeshOutcome, senders: &[usize], w: (u32, u32)) {
    for &s in senders {
        for line in share_lines(out, s, (0, u32::MAX)) {
            eprintln!("m{s} {line}");
        }
    }
    eprintln!("{}", out.table(w));
}

/// Every viewer in `who` (viewer, what it watches) gets that at its rung's fps floor in `w`,
/// and nothing of anything else that is on.
fn delivered(
    out: &MeshOutcome,
    who: &[(usize, (usize, Track))],
    streams: &[(usize, Track)],
    w: (u32, u32),
) -> Vec<String> {
    let mut bad = Vec::new();
    for &(v, of) in who {
        let got = fps(&full(&seen(out, v, of, w)), w.1 - w.0);
        let r = rung(out, of.0, of.1, w);
        let least = floor(of.1, r);
        eprintln!(
            "m{v} of m{}'s {:?}: {got:.1} fps at r{r} (floor {least:.1})",
            of.0, of.1
        );
        if got < least {
            bad.push(format!(
                "m{v}: {got:.1} fps of m{}'s {:?} at r{r}",
                of.0, of.1
            ));
        }
        for &other in streams.iter().filter(|s| **s != of && s.0 != v) {
            let n = seen(out, v, other, w).len();
            if n > 0 {
                bad.push(format!(
                    "m{v}: {n} frames of m{}'s {:?} unasked",
                    other.0, other.1
                ));
            }
        }
    }
    bad
}

/// A camera and a screen on, and nobody watching: nobody is sent a picture, and no leg
/// carries more than a voice leg. One viewer watches the camera: it comes, to that viewer
/// alone; it switches to the screen: that comes instead; it stops: nothing does, a second
/// later. The member hears of both all along, and the sender of who watches.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_camera_goes_to_who_watches_it_and_to_nobody_else() {
    let _rig = riglock::take("group_share camera basic").await;
    let engine = GroupMedia::watching();
    let members = (0..3)
        .map(|i| MemberSpec::new(engine.clone(), home(i, 10_000_000)))
        .collect();
    let spec = MeshSpec::new(Via::Quic, members, 24)
        .at(2_000, on(0, CAM))
        .at(2_000, on(0, SCR))
        .at(7_000, click(&engine, 1, Some((0, CAM))))
        .at(13_000, click(&engine, 1, Some((0, SCR))))
        .at(19_000, click(&engine, 1, None));
    let out = run_mesh(spec).await;
    print(&out, &[0], (3_000, 23_500));
    for (at, note) in notes(&out, 1, (0, 24_000)) {
        eprintln!("[{at:>6}] m1: {note}");
    }
    // On, and announced.
    for v in [1, 2] {
        for track in ["Camera", "Screen"] {
            let what = format!("PeerTrack {{ peer_key: \"m0\", track: {track}, on: true }}");
            assert!(
                notes(&out, v, (2_000, 5_000))
                    .iter()
                    .any(|(_, n)| *n == what),
                "m{v} not told of m0's {track}"
            );
        }
    }
    // Nobody watches, or not any more: voice.
    for (what, w, viewers) in [
        ("before", (4_000, 7_000), &[1, 2][..]),
        ("beside", (8_000, 19_000), &[2]),
        ("after", (19_000 + STOPPED_MS, 23_000), &[1, 2]),
    ] {
        for &v in viewers {
            let carried = kbps(&out, 0, v, w);
            eprintln!("{what}: m0>m{v} {carried:.0} kbit/s");
            assert!(
                QUIET.contains(&carried),
                "{what}: m0>m{v} {carried:.0} kbit/s"
            );
        }
    }
    let all = (0, u32::MAX);
    for of in [(0, CAM), (0, SCR)] {
        assert!(seen(&out, 2, of, all).is_empty(), "m2 clicked nothing");
    }
    assert!(seen(&out, 1, (0, CAM), (0, 7_000)).is_empty());
    assert!(seen(&out, 1, (0, SCR), (0, 13_000)).is_empty());
    // What a member does not watch it has a preview of at once, one when that has settled,
    // and then none for two minutes; of what it does, none; of what it let go, one at once.
    let previews = |v: usize, track: Track, w: (u32, u32)| {
        let what = format!("Preview {{ peer_key: \"m0\", track: {track:?}");
        let all = notes(&out, v, w);
        all.iter().filter(|(_, n)| n.starts_with(&what)).count()
    };
    for track in [CAM, SCR] {
        let n = previews(2, track, (0, 23_000));
        assert_eq!(n, 2, "m2: previews of {track:?}");
    }
    for (what, track, w, some) in [
        ("watched", CAM, (7_500, 13_000), false),
        ("beside it", SCR, (0, 13_000), true),
        ("let go", CAM, (13_000, 16_000), true),
        ("watched", SCR, (13_500, 19_000), false),
        ("let go", SCR, (19_000, 22_000), true),
    ] {
        let n = previews(1, track, w);
        assert_eq!(n > 0, some, "m1: {n} previews of {track:?}, {what}");
    }
    // Watched: there, and gone a second after the next click.
    for (of, at, until) in [((0, CAM), 7_000, 13_000), ((0, SCR), 13_000, 19_000)] {
        let came = first(&out, 1, of, at);
        eprintln!("{of:?}: first full frame +{came:?} ms");
        assert!(came.is_some_and(|ms| ms < 4_000), "{of:?}: {came:?}");
        let late = seen(&out, 1, of, (until + STOPPED_MS, u32::MAX));
        assert!(late.is_empty(), "{} frames after it was let go", late.len());
    }
    // The sender is told who watches which.
    for (track, w) in [("Camera", (7_000, 9_000)), ("Screen", (13_000, 15_000))] {
        let what = format!("Viewers {{ track: {track}, full: [\"m1\"], thumb: [], limited: [] }}");
        assert!(
            notes(&out, 0, w).iter().any(|(_, n)| *n == what),
            "m0 not told that m1 watches its {track}: {:?}",
            notes(&out, 0, w)
        );
    }
    let up = out.mesh_up_at().unwrap();
    let bad = breaches(&out, (up + 2000, 23_500), &SHARE_DEBUG);
    assert!(bad.is_empty(), "voice:\n{}", bad.join("\n"));
}

/// Different viewers on one member's camera and its screen at the same time, and a member
/// as 0.1.75 is: that one gets the screen as it always did — a thumbnail unasked, the full
/// stream once it is on its stage — and nothing of the camera, not a word; its own share
/// sends no picture to who has not clicked it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_camera_and_the_screen_go_to_different_viewers_and_older_ones_get_what_they_did() {
    let _rig = riglock::take("group_share camera mixed").await;
    let engine = GroupMedia::watching();
    let old = GroupMedia::new();
    old.show(3, 0, Layer::Thumb);
    let members = (0..4)
        .map(|i| {
            let engine = if i == 3 { old.clone() } else { engine.clone() };
            MemberSpec::new(engine, home(i, 10_000_000))
        })
        .collect();
    let stage = old.clone();
    let spec = MeshSpec::new(Via::WebSocket, members, 20)
        .at(1_000, click(&engine, 1, Some((0, CAM))))
        .at(1_000, click(&engine, 2, Some((0, SCR))))
        .at(2_000, on(0, CAM))
        .at(2_000, on(0, SCR))
        .at(2_500, on(3, SCR))
        .at(
            9_000,
            Action::Call(Arc::new(move |_| stage.show(3, 0, Layer::Full))),
        )
        .at(13_000, click(&engine, 1, Some((3, SCR))));
    let out = run_mesh(spec).await;
    print(&out, &[0, 3], (6_000, 19_500));
    let all = (0, u32::MAX);
    assert!(first(&out, 1, (0, CAM), 2_000).is_some_and(|ms| ms < 4_000));
    assert!(first(&out, 2, (0, SCR), 2_000).is_some_and(|ms| ms < 4_000));
    assert!(seen(&out, 1, (0, SCR), all).is_empty());
    assert!(seen(&out, 2, (0, CAM), all).is_empty());
    // The older member.
    let before = seen(&out, 3, (0, SCR), (4_000, 9_000));
    assert!(before.len() >= 2 && full(&before).is_empty(), "{before:?}");
    let staged = first(&out, 3, (0, SCR), 9_000);
    assert!(staged.is_some_and(|ms| ms < 5_000), "{staged:?}");
    assert!(seen(&out, 3, (0, CAM), all).is_empty());
    let heard = notes(&out, 3, (0, 20_000));
    assert!(
        !heard.iter().any(|(_, n)| n.contains("Camera")),
        "{heard:?}"
    );
    // Its share: on, told, and no picture — not even the thumbnail its version sends to
    // whoever says nothing — until clicked.
    assert!(seen(&out, 2, (3, SCR), all).is_empty());
    assert!(seen(&out, 1, (3, SCR), (0, 13_000)).is_empty());
    let quiet = kbps(&out, 3, 2, (6_000, 19_000));
    assert!(QUIET.contains(&quiet), "m3>m2 {quiet:.0} kbit/s");
    let came = first(&out, 1, (3, SCR), 13_000);
    assert!(came.is_some_and(|ms| ms < 4_000), "{came:?}");
}

/// A camera switched off and on again faster than the session loop looks (a double click):
/// the viewer who watches it is told of no end, and goes on seeing it — after every one, not
/// only once a later one has put it right.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_camera_flicked_off_and_on_is_still_seen_by_who_watches_it() {
    let _rig = riglock::take("group_share camera flick").await;
    let engine = GroupMedia::watching();
    let members = (0..2)
        .map(|i| MemberSpec::new(engine.clone(), home(i, 10_000_000)))
        .collect();
    let mut spec = MeshSpec::new(Via::Quic, members, 20)
        .at(1_000, on(0, CAM))
        .at(1_500, click(&engine, 1, Some((0, CAM))));
    // (Off for less than the encode task's 10 ms, and the session loop looks at every packet:
    // some of these are seen by the one and not by the other. The picture may take the
    // second keyframes are apart (`Rules::key_every`).)
    let flicks: Vec<u32> = (0..10).map(|k| 4_000 + 1_507 * k).collect();
    for at in &flicks {
        spec = spec.at(
            u64::from(*at),
            Action::Call(Arc::new(|call| {
                let camera = &call.members[0].toggles.camera_on;
                camera.store(false, Relaxed);
                std::thread::sleep(Duration::from_millis(4));
                camera.store(true, Relaxed);
            })),
        );
    }
    let out = run_mesh(spec).await;
    print(&out, &[0], (2_000, 19_500));
    let dark: Vec<u32> = flicks
        .into_iter()
        .filter(|at| full(&seen(&out, 1, (0, CAM), (at + 1_150, at + 1_507))).is_empty())
        .collect();
    assert!(dark.is_empty(), "no picture after the ones at {dark:?} ms");
}

/// Who watched a camera, left the call and came back has clicked nothing since: they are sent
/// nothing of it and the owner is not told that they watch it, however far away they are and
/// so however long it takes them to say so. (One who watches it all along, and whose
/// connection was made anew: [`gate_cameras_a_viewer_whose_leg_comes_back_sees_it_again`].)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn who_comes_back_into_the_call_is_sent_no_camera_until_they_click_it() {
    let _rig = riglock::take("group_share camera back").await;
    let engine = GroupMedia::watching();
    let mut members: Vec<MemberSpec> = (0..3)
        .map(|i| MemberSpec::new(engine.clone(), home(i, 10_000_000)))
        .collect();
    let far = &mut members[1].link;
    far.up = std::mem::take(&mut far.up).delay(250);
    far.down = std::mem::take(&mut far.down).delay(250);
    let spec = MeshSpec::new(Via::Quic, members, 22)
        .at(2_000, on(0, CAM))
        .at(3_000, click(&engine, 1, Some((0, CAM))))
        .at(3_000, click(&engine, 2, Some((0, CAM))))
        .at(8_000, Action::Leave(1))
        .at(8_500, click(&engine, 1, None))
        .at(11_000, Action::Join(1));
    let out = run_mesh(spec).await;
    print(&out, &[0], (12_000, 21_500));
    let told = notes(&out, 0, (0, 22_000));
    for (at, note) in told.iter().filter(|(_, n)| n.contains("Viewers")) {
        eprintln!("[{at:>6}] m0: {note}");
    }
    assert!(first(&out, 1, (0, CAM), 3_000).is_some_and(|ms| ms < 5_000));
    let watches = |(at, n): &&(u32, String)| *at >= 11_000 && n.contains("m1");
    let watched = |n: &str| n.contains("Viewers");
    let wrong: Vec<_> = told
        .iter()
        .filter(watches)
        .filter(|(_, n)| watched(n))
        .collect();
    assert!(wrong.is_empty(), "the owner is told of a viewer: {wrong:?}");
    let carried = kbps(&out, 0, 1, (13_000, 21_000));
    assert!(QUIET.contains(&carried), "m0>m1 {carried:.0} kbit/s");
}

/// One camera, watched by everybody (four viewers): each gets it at its rung's frame rate,
/// the sender's uplink queue p95 ≤ 300 ms, every pair's voice and every tick as in a voice
/// call.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "release gate: -- --ignored --nocapture gate_"]
async fn gate_cameras_one_watched_by_everybody() {
    let mut bad = Vec::new();
    for via in transports() {
        for up in [3_000_000u64, 10_000_000] {
            let _rig = riglock::take(&format!("gate camera one {via:?} {up}")).await;
            let engine = GroupMedia::watching();
            let mut spec =
                MeshSpec::new(via, members(5, up, &engine), STEADY_SECS).at(2_000, on(0, CAM));
            for v in 1..5 {
                spec = spec.at(3_000, click(&engine, v, Some((0, CAM))));
            }
            let out = run_mesh(spec).await;
            let w = steady();
            print(&out, &[0], w);
            let who: Vec<_> = (1..5).map(|v| (v, (0, CAM))).collect();
            let mut over = delivered(&out, &who, &[], w);
            let (q95, qmax) = out.up_queue(0, w);
            eprintln!("{via:?} {up}: sender queue p95 {q95:.0} ms, max {qmax:.0}");
            if q95 > 300.0 {
                over.push(format!("sender queue p95 {q95:.0} ms"));
            }
            over.extend(voice_over(&out, 5, via, up, w));
            over.extend(tick_over(&out, w));
            bad.extend(over.into_iter().map(|b| format!("{via:?} {up}: {b}")));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// The camera and the screen of one member, two viewers each, over one uplink: both at their
/// rung's frame rate, and the voice as in a voice call.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "release gate: -- --ignored --nocapture gate_"]
async fn gate_cameras_and_a_screen_of_one_member() {
    let mut bad = Vec::new();
    for via in transports() {
        for up in [3_000_000u64, 10_000_000] {
            let _rig = riglock::take(&format!("gate camera+screen {via:?} {up}")).await;
            let engine = GroupMedia::watching();
            let who = [(1, (0, CAM)), (2, (0, CAM)), (3, (0, SCR)), (4, (0, SCR))];
            let mut spec = MeshSpec::new(via, members(5, up, &engine), STEADY_SECS)
                .at(2_000, on(0, CAM))
                .at(2_000, on(0, SCR));
            for (k, (v, of)) in who.into_iter().enumerate() {
                spec = spec.at(3_000 + 1_000 * k as u64, click(&engine, v, Some(of)));
            }
            let out = run_mesh(spec).await;
            let w = steady();
            print(&out, &[0], w);
            let mut over = delivered(&out, &who, &[(0, CAM), (0, SCR)], w);
            let (q95, qmax) = out.up_queue(0, w);
            eprintln!("{via:?} {up}: sender queue p95 {q95:.0} ms, max {qmax:.0}");
            if q95 > 300.0 {
                over.push(format!("sender queue p95 {q95:.0} ms"));
            }
            over.extend(voice_over(&out, 5, via, up, w));
            over.extend(tick_over(&out, w));
            bad.extend(over.into_iter().map(|b| format!("{via:?} {up}: {b}")));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// Three cameras on, five members watching them crosswise — every sender watches another —
/// the voice as in a voice call.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "release gate: -- --ignored --nocapture gate_"]
async fn gate_cameras_three_watched_crosswise_by_five() {
    let mut bad = Vec::new();
    for via in transports() {
        for up in [3_000_000u64, 10_000_000] {
            let _rig = riglock::take(&format!("gate cameras crosswise {via:?} {up}")).await;
            let engine = GroupMedia::watching();
            let who = [
                (0, (1, CAM)),
                (1, (2, CAM)),
                (2, (0, CAM)),
                (3, (0, CAM)),
                (4, (1, CAM)),
            ];
            let mut spec = MeshSpec::new(via, members(5, up, &engine), STEADY_SECS);
            for s in 0..3 {
                spec = spec.at(2_000 + 500 * s as u64, on(s, CAM));
            }
            for (v, of) in who {
                spec = spec.at(4_000, click(&engine, v, Some(of)));
            }
            let out = run_mesh(spec).await;
            let w = steady();
            print(&out, &[0, 1, 2], w);
            let mut over = delivered(&out, &who, &[(0, CAM), (1, CAM), (2, CAM)], w);
            over.extend(voice_over(&out, 5, via, up, w));
            over.extend(tick_over(&out, w));
            bad.extend(over.into_iter().map(|b| format!("{via:?} {up}: {b}")));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// Switching: a viewer goes from one stream to another every five seconds — the camera and
/// the screen of one member, then another member's camera — while a second viewer keeps
/// watching the first camera. The first picture is there within 2 s (p90 over the
/// switches), the last stream's bytes stop within a second, and the other viewer's picture
/// goes on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "release gate: -- --ignored --nocapture gate_"]
async fn gate_cameras_switching_what_is_watched() {
    let mut bad = Vec::new();
    for via in transports() {
        let _rig = riglock::take(&format!("gate camera switch {via:?}")).await;
        let engine = GroupMedia::watching();
        let round = [(0, CAM), (0, SCR), (2, CAM)];
        let mut spec = MeshSpec::new(via, members(4, 10_000_000, &engine), 72)
            .at(2_000, on(0, CAM))
            .at(2_000, on(0, SCR))
            .at(2_000, on(2, CAM))
            .at(3_000, click(&engine, 3, Some((0, CAM))));
        let clicks: Vec<(u32, (usize, Track))> = (0..12)
            .map(|k| (10_000 + 5_000 * k as u32, round[k % 3]))
            .collect();
        for &(at, of) in &clicks {
            spec = spec.at(at.into(), click(&engine, 1, Some(of)));
        }
        spec = spec.at(70_000, click(&engine, 1, None));
        let out = run_mesh(spec).await;
        print(&out, &[0, 2], (5_000, 71_500));
        let mut waits = Vec::new();
        for (k, &(at, of)) in clicks.iter().enumerate() {
            waits.push(first(&out, 1, of, at).unwrap_or(u32::MAX));
            let next = clicks.get(k + 1).map_or(70_000, |(at, _)| *at);
            let late = seen(&out, 1, of, (next + STOPPED_MS, next + 5_000));
            if !late.is_empty() {
                bad.push(format!(
                    "{via:?}: {} frames of {of:?} after {next}",
                    late.len()
                ));
            }
        }
        // The bytes: m0's leg to it while it watches m2, m2's while it watches m0.
        for (k, &(at, of)) in clicks.iter().enumerate() {
            let other = if of.0 == 0 { 2 } else { 0 };
            let carried = kbps(&out, other, 1, (at + STOPPED_MS, at + 5_000));
            if k > 0 && !QUIET.contains(&carried) {
                bad.push(format!(
                    "{via:?}: m{other}>m1 {carried:.0} kbit/s from {at}"
                ));
            }
        }
        let other = fps(&full(&seen(&out, 3, (0, CAM), (10_000, 70_000))), 60_000);
        let mut sorted = waits.clone();
        sorted.sort_unstable();
        let p90 = sorted[((sorted.len() - 1) as f64 * 0.9) as usize];
        eprintln!(
            "{via:?}: first picture p90 {p90} ms ({waits:?}); the other viewer {other:.1} fps"
        );
        if p90 > 2_000 {
            bad.push(format!("{via:?}: first picture p90 {p90} ms ({waits:?})"));
        }
        if other < 6.0 {
            bad.push(format!("{via:?}: the other viewer {other:.1} fps"));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// A slow viewer (a downlink of 500 kbit/s: under the camera's lowest rung with the voices on
/// it) among three watching one camera is moved to the small picture and the other two keep
/// theirs; the voice of the others is as in a voice call.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "release gate: -- --ignored --nocapture gate_"]
async fn gate_cameras_a_slow_viewer_is_moved_and_the_rest_keep_theirs() {
    let mut bad = Vec::new();
    for via in transports() {
        let _rig = riglock::take(&format!("gate camera slow viewer {via:?}")).await;
        let engine = GroupMedia::watching();
        let mut ms = members(4, 3_000_000, &engine);
        ms[3].link.down.bps = Some(500_000);
        let mut spec = MeshSpec::new(via, ms, 75).at(2_000, on(0, CAM));
        for v in 1..4 {
            spec = spec.at(3_000, click(&engine, v, Some((0, CAM))));
        }
        let out = run_mesh(spec).await;
        let moved = notes(&out, 3, (3_000, 75_000))
            .into_iter()
            .find(|(_, n)| n.contains("Serving") && n.contains("reduced: true"))
            .map(|(at, _)| at);
        let w = (moved.unwrap_or(42_000) + 10_000, 74_500);
        print(&out, &[0], w);
        eprintln!("{via:?}: moved at {moved:?} (watching from 3000)");
        if moved.is_none_or(|at| at > 3_000 + 40_000) {
            bad.push(format!("{via:?}: moved at {moved:?}"));
        }
        let rest = [(1, (0, CAM)), (2, (0, CAM))];
        bad.extend(
            delivered(&out, &rest, &[], w)
                .into_iter()
                .map(|b| format!("{via:?}: {b}")),
        );
        let small = seen(&out, 3, (0, CAM), w);
        if small.is_empty() {
            bad.push(format!("{via:?}: the slow viewer sees nothing at all"));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// A slow sender: camera and screen on, a viewer each, and the uplink falls from 10 to
/// 1 Mb/s behind a router's 500 ms buffer. From 10 s after, its voice reaches everyone, and
/// both viewers still see something; back at 10 Mb/s both are on their full streams.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "release gate: -- --ignored --nocapture gate_"]
async fn gate_cameras_a_senders_uplink_falling() {
    use super::shaper::PipeSpec;
    use super::trouble::{heard, ROUTER_MS};
    let mut bad = Vec::new();
    for via in transports() {
        let _rig = riglock::take(&format!("gate camera slow sender {via:?}")).await;
        let engine = GroupMedia::watching();
        let mut ms = members(4, 10_000_000, &engine);
        let uplink = |bps| {
            PipeSpec::rate(bps)
                .delay(super::baseline::delay_ms(0))
                .queue(ROUTER_MS)
        };
        ms[0].link.up = uplink(10_000_000);
        let who = [(1, (0, CAM)), (2, (0, SCR))];
        let mut spec = MeshSpec::new(via, ms, 110)
            .at(2_000, on(0, CAM))
            .at(2_000, on(0, SCR))
            .at(30_000, Action::UpSpec(0, uplink(1_000_000)))
            .at(65_000, Action::UpSpec(0, uplink(10_000_000)));
        for (v, of) in who {
            spec = spec.at(3_000, click(&engine, v, Some(of)));
        }
        let out = run_mesh(spec).await;
        let (low, back) = ((40_000, 64_000), (90_000, 109_000));
        print(&out, &[0], low);
        for v in 1..4 {
            let h = heard(&out, 0, v, low, 0);
            eprintln!(
                "{via:?} m0>m{v} at 1 Mb/s: heard {:.1} %, longest silence {} ms",
                h.pct(),
                h.longest
            );
            if h.pct() < 95.0 {
                bad.push(format!("{via:?}: m{v} heard {:.1} % of m0", h.pct()));
            }
        }
        for (v, of) in who {
            if seen(&out, v, of, low).is_empty() {
                bad.push(format!("{via:?}: m{v} sees nothing of {of:?} at 1 Mb/s"));
            }
        }
        bad.extend(
            delivered(&out, &who, &[], back)
                .into_iter()
                .map(|b| format!("{via:?} back: {b}")),
        );
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// A viewer whose legs drop and are re-made while it watches a camera is shown it again
/// without a click, within 4 s of the new legs.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "release gate: -- --ignored --nocapture gate_"]
async fn gate_cameras_a_viewer_whose_leg_comes_back_sees_it_again() {
    let mut bad = Vec::new();
    for via in transports() {
        let _rig = riglock::take(&format!("gate camera relink {via:?}")).await;
        let engine = GroupMedia::watching();
        let spec = MeshSpec::new(via, members(3, 10_000_000, &engine), 40)
            .at(2_000, on(0, CAM))
            .at(3_000, click(&engine, 1, Some((0, CAM))))
            .at(12_000, Action::Outage(1, true))
            .at(22_000, Action::Up(1, Some(10_000_000)))
            .at(22_000, Action::Down(1, Some(20_000_000)))
            .at(23_000, Action::Relink(1));
        let out = run_mesh(spec).await;
        print(&out, &[0], (26_000, 39_500));
        let again = first(&out, 1, (0, CAM), 23_000);
        eprintln!("{via:?}: again +{again:?} ms");
        if again.is_none_or(|ms| ms > 4_000) {
            bad.push(format!("{via:?}: again at {again:?}"));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

fn members(n: usize, up: u64, engine: &Arc<GroupMedia>) -> Vec<MemberSpec> {
    (0..n)
        .map(|i| {
            let mut m = MemberSpec::new(engine.clone(), home(i, up));
            // A webcam's picture as the shell hands it over.
            m.camera = (960, 540);
            m
        })
        .collect()
}
