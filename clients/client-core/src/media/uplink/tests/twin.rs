//! Camera and screen of one member at once, each with viewers of its own, on the link model
//! (`mesh::twin`): what two Fans that see each other (`fan::beside`) are held to, against two
//! that do not.

use super::mesh::Mesh;
use super::*;
use crate::media::fan::Rules;
use crate::media::uplink::CAMERA_LADDER;

const ON: u64 = 2_000;

/// `cams` pairs watch the camera and the next `screens` the screen, from [`ON`]; `idle` more
/// watch nothing.
fn both(up: u64, (cams, screens, idle): (usize, usize, usize), beside: bool, seed: u32) -> Mesh {
    let mut m = Mesh::new(up, cams + screens + idle, Rules::default());
    m.reseed(seed);
    m.camera_on(Rules::default(), beside);
    m.run(ON);
    m.share();
    for i in 0..cams {
        m.watch(i, Some(CAMERA));
    }
    for i in cams..cams + screens {
        m.watch(i, Some(SCREEN));
    }
    m
}

/// Worst 90th percentile of any pair's voice over `[from, to)`.
fn p90(m: &Mesh, from: u64, to: u64) -> i64 {
    (0..m.pairs.len())
        .map(|i| m.voice(i, from, to).1)
        .max()
        .unwrap_or(0)
}

fn row(m: &Mesh, name: &str, from: u64, to: u64) -> String {
    let (cam, cam_changes) = m.camera_rung(from, to);
    let (_, screen) = m.rung_changes(from, to);
    let fps: Vec<String> = (0..m.pairs.len())
        .map(|i| format!("{:.0}", m.video(i, from, to, false).0))
        .collect();
    let moved = m.log.iter().filter(|(_, l)| l.contains("Thumb")).count();
    format!(
        "{name:<34} voice p90 {:>4}  queue p95 {:>4}  camera r{cam} ({cam_changes:.1}/min)  \
         screen r{screen} ({:.1}/min)  fps {}  moved {moved}{}{}",
        p90(m, from, to),
        m.queue(from, to).1,
        m.settled_changes(from, to),
        fps.join("/"),
        if m.fan.starved() {
            "  SCREEN REFUSED"
        } else {
            ""
        },
        if m.cam.as_ref().is_some_and(|c| c.fan.starved()) {
            "  CAMERA REFUSED"
        } else {
            ""
        },
    )
}

const SHAPES: [(usize, usize, usize); 6] = [
    (1, 1, 0),
    (1, 1, 5),
    (2, 2, 0),
    (3, 1, 0),
    (1, 3, 0),
    (3, 4, 0),
];

#[test]
#[ignore = "a survey to read: steady, two Fans beside each other against two that are not"]
fn survey_steady() {
    for up in [1_500_000, 3_000_000, 10_000_000, 20_000_000] {
        for shape in SHAPES {
            for seed in SEEDS {
                for beside in [false, true] {
                    let mut m = both(up, shape, beside, seed);
                    m.run(120_000);
                    let name = format!(
                        "{:.1}M {shape:?} {}",
                        up as f64 / 1e6,
                        if beside { "beside" } else { "blind" }
                    );
                    eprintln!("{}", row(&m, &name, 40_000, 120_000));
                }
            }
        }
    }
}

/// When the voice of every pair is under 100 ms late for good, after `from`, ms after it.
fn recovered(m: &Mesh, from: u64) -> u64 {
    (0..m.pairs.len())
        .map(|i| {
            let best = m.pairs[i].voice_late.iter().map(|(_, o)| *o).min();
            let best = best.unwrap_or(0);
            m.pairs[i]
                .voice_late
                .iter()
                .filter(|(at, late)| *at >= from && late - best > 100)
                .map(|(at, _)| at - from)
                .max()
                .unwrap_or(0)
        })
        .max()
        .unwrap_or(0)
}

#[test]
#[ignore = "a survey to read: the uplink falls from 10 to 1.5 Mbit/s at 40 s"]
fn survey_fall() {
    for shape in SHAPES {
        for seed in SEEDS {
            for beside in [false, true] {
                let mut m = both(10_000_000, shape, beside, seed);
                m.up = vec![(0, 10_000_000), (40_000, 1_500_000)];
                m.run(80_000);
                let name = format!("fall {shape:?} {}", if beside { "beside" } else { "blind" });
                eprintln!(
                    "{}  voice p90 0-10 s after {} ms, late until {} ms after",
                    row(&m, &name, 50_000, 80_000),
                    p90(&m, 40_000, 50_000),
                    recovered(&m, 40_000).min(40_000),
                );
            }
        }
    }
}

/// The first frame captured after `from` that pair `i` was shown, ms after `from`.
fn first_picture(m: &Mesh, i: usize, from: u64) -> Option<u64> {
    m.pairs[i]
        .shown
        .iter()
        .find(|(f, _)| m.frames[*f].captured >= from && !m.frames[*f].thumb)
        .map(|(_, at)| at - from)
}

#[test]
#[ignore = "a survey to read: one viewer switches between camera and screen"]
fn survey_switch() {
    for up in [3_000_000, 10_000_000] {
        for (shape, who, to) in [
            ((1, 1, 0), 0, SCREEN),
            ((1, 1, 0), 1, CAMERA),
            ((2, 2, 0), 0, SCREEN),
            ((2, 2, 0), 3, CAMERA),
            ((1, 0, 3), 0, SCREEN),
            ((0, 1, 3), 0, CAMERA),
        ] {
            for seed in SEEDS {
                let mut m = both(up, shape, true, seed);
                m.run(40_000);
                m.watch(who, Some(to));
                m.run(80_000);
                eprintln!(
                    "{}  first picture {:?} ms, voice p90 0-10 s after {}",
                    row(&m, &format!("{up} {shape:?} {who}→{to}"), 50_000, 80_000),
                    first_picture(&m, who, 40_000),
                    p90(&m, 40_000, 50_000),
                );
            }
        }
    }
}

#[test]
fn the_camera_is_steered_by_its_own_ladder() {
    let mut m = both(20_000_000, (1, 1, 0), true, SEEDS[0]);
    m.run(30_000);
    let (cam, _) = m.camera_rung(20_000, 30_000);
    assert_eq!(cam, 0, "its best on a wide link");
    assert_eq!(CAMERA_LADDER[cam].bitrate, 600_000);
    let (fps, _) = m.video(0, 20_000, 30_000, false);
    // (30 a second, on the model's 10 ms ticks.)
    assert!(fps >= 24.0, "{fps:.1} frames a second");
}

/// Times pair `i` was moved to the small picture, on either stream.
fn moves(m: &Mesh, i: usize) -> u32 {
    let id = i as u32;
    [Some(&m.fan), m.cam.as_ref().map(|c| &c.fan)]
        .into_iter()
        .flatten()
        .filter_map(|fan| fan.viewer(id))
        .map(|v| v.demoted)
        .sum()
}

/// Whoever goes from one of our streams to the other has the new one's picture at once, is
/// not taken for a slow link by it, and nobody's voice pays for it.
#[test]
fn a_viewer_that_switches_has_the_other_picture_at_once_and_keeps_it() {
    for up in [3_000_000, 10_000_000] {
        for (shape, who, to) in [
            ((1, 1, 0), 0, SCREEN),
            ((1, 1, 0), 1, CAMERA),
            ((2, 2, 0), 0, SCREEN),
            ((2, 2, 0), 3, CAMERA),
        ] {
            for seed in SEEDS {
                let mut m = both(up, shape, true, seed);
                m.run(40_000);
                m.watch(who, Some(to));
                m.run(70_000);
                let what = format!("{up} {shape:?} {who}→{to} {seed:x}");
                let first = first_picture(&m, who, 40_000);
                assert!(first.is_some_and(|ms| ms <= 2_000), "{what}: {first:?}");
                assert_eq!(moves(&m, who), 0, "{what}: moved");
                let voice = p90(&m, 40_000, 50_000);
                assert!(voice <= 120, "{what}: voice p90 {voice} ms");
            }
        }
    }
}

/// ... and one whose link is too slow for the screen, but not for the camera, keeps the
/// camera: what the screen taught its `Path` is not held against it there.
#[test]
fn a_slow_viewer_that_goes_from_the_screen_to_the_camera_keeps_it() {
    for seed in SEEDS {
        let mut m = both(3_000_000, (1, 1, 0), true, seed);
        m.pairs[1].down = vec![(0, 700_000)];
        m.run(40_000);
        m.watch(1, Some(CAMERA));
        m.run(70_000);
        let (fps, _) = m.video(1, 50_000, 70_000, false);
        assert!(fps >= 15.0, "{seed:x}: {fps:.1} frames a second");
    }
}

/// The uplink falls to a seventh with three on the camera and one on the screen: the camera
/// goes on, slower. (Two Fans that did not see each other's viewers refused it to all three:
/// each took the other stream's queue for its own viewers' links.)
#[test]
fn a_camera_outlives_the_uplink_falling_beside_a_screen() {
    for seed in SEEDS {
        let mut m = both(10_000_000, (3, 1, 0), true, seed);
        m.up = vec![(0, 10_000_000), (40_000, 1_500_000)];
        m.run(80_000);
        assert!(!m.cam.as_ref().unwrap().fan.starved(), "{seed:x}: refused");
        for i in 0..3 {
            let (fps, _) = m.video(i, 50_000, 80_000, false);
            assert!(fps >= 4.0, "{seed:x}: {i} has {fps:.1} frames a second");
        }
    }
}

/// The screen tries its next step again and again, and is refused: the camera beside it,
/// which had room all the time, stays where it is.
#[test]
fn a_trial_the_screen_is_refused_is_not_held_against_the_camera() {
    for seed in SEEDS {
        let mut m = both(10_000_000, (2, 2, 0), true, seed);
        m.run(120_000);
        let (cam, per_min) = m.camera_rung(40_000, 120_000);
        assert_eq!(cam, 0, "{seed:x}");
        assert!(per_min <= 1.5, "{seed:x}: {per_min:.1} changes a minute");
    }
}

/// A step of the screen is tried on every copy at once. Refused, it is not asked again a
/// moment later because another viewer's own clock has come up.
#[test]
fn a_step_refused_to_every_copy_is_not_asked_again_at_once() {
    let mut refusals = 0;
    for seed in SEEDS {
        let mut m = both(10_000_000, (2, 2, 0), true, seed);
        m.run(30_000);
        // Per viewer of the screen: trying at the last look, holding at the last look.
        let mut last = [(false, false); 2];
        let mut refused_at: Option<u64> = None;
        for ms in (30_020..150_000).step_by(20) {
            m.run(ms);
            let is: Vec<(bool, bool)> = m
                .fan
                .viewers()
                .map(|v| (v.path.trying(), v.path.holding()))
                .collect();
            for (k, (trying, holding)) in is.iter().enumerate() {
                let (tried, held) = last[k];
                if *trying && !tried {
                    let since = refused_at.map(|at| ms - at);
                    assert!(
                        since.is_none_or(|since| since > 5_000),
                        "{seed:x}: asked again {since:?} ms after it was refused"
                    );
                }
                if tried && !*trying && *holding && !held {
                    refused_at = Some(ms);
                    refusals += 1;
                }
                last[k] = (*trying, *holding);
            }
        }
    }
    assert!(refusals >= 3, "only {refusals} refused trials to judge by");
}
