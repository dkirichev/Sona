use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use super::*;
use crate::call::CallTicket;
use crate::media::{ControlMsg, TrackOpen, TrackSeal, CONTROL_PLAINTEXT};

/// A picture of `w` x `h`, each plane by its own rule (over 0..1 each way).
fn picture(w: usize, h: usize, at: impl Fn(usize, f32, f32) -> u8) -> video::Frame {
    let mut i420 = Vec::with_capacity(w * h * 3 / 2);
    for (plane, w, h) in [(0, w, h), (1, w / 2, h / 2), (2, w / 2, h / 2)] {
        for y in 0..h {
            i420.extend((0..w).map(|x| at(plane, x as f32 / w as f32, y as f32 / h as f32)));
        }
    }
    video::Frame {
        width: w,
        height: h,
        i420,
    }
}

/// What the page makes of one: a plane's sample at (`x`, `y`), 0..1 each way.
fn sample(p: &Preview, plane: usize, x: f32, y: f32) -> f32 {
    let bytes = STANDARD_NO_PAD.decode(&p.data).unwrap();
    let shapes = shape(p.aspect);
    let skip: usize = shapes[..plane].iter().map(|(u, v)| u * v).sum();
    let (us, vs) = shapes[plane];
    let mut sum = if plane > 0 { 0.5 } else { 0.0 };
    for v in 0..vs {
        for u in 0..us {
            let scale = match (u + v, plane) {
                (0, 0) => 1.0,
                (0, _) => 2.0,
                _ => GAIN,
            };
            let c = (f32::from(bytes[skip + v * us + u]) - 128.0) / 127.0 / scale;
            sum += c * (PI * u as f32 * x).cos() * (PI * v as f32 * y).cos();
        }
    }
    sum * 255.0
}

#[test]
fn a_bright_half_comes_back_where_it_was() {
    let near = |got: f32, want: f32| (got - want).abs() < 25.0;
    // Landscape: the left half bright; blue at the top, red at the right.
    let p = Preview::of(&picture(640, 360, |plane, x, y| match plane {
        0 => [170, 80][usize::from(x >= 0.5)],
        1 => [180, 100][usize::from(y >= 0.5)],
        _ => [90, 170][usize::from(x >= 0.5)],
    }))
    .unwrap();
    assert_eq!(p.aspect, 178);
    for y in [0.2, 0.8] {
        assert!(
            near(sample(&p, 0, 0.2, y), 170.0),
            "{}",
            sample(&p, 0, 0.2, y)
        );
        assert!(
            near(sample(&p, 0, 0.8, y), 80.0),
            "{}",
            sample(&p, 0, 0.8, y)
        );
        assert!(near(sample(&p, 2, 0.2, y), 90.0) && near(sample(&p, 2, 0.8, y), 170.0));
    }
    assert!(near(sample(&p, 1, 0.5, 0.2), 180.0) && near(sample(&p, 1, 0.5, 0.8), 100.0));
    // Portrait: the top half bright.
    let p = Preview::of(&picture(360, 640, |plane, _, y| match plane {
        0 => [170, 80][usize::from(y >= 0.5)],
        _ => 128,
    }))
    .unwrap();
    assert_eq!(p.aspect, 56);
    assert!(near(sample(&p, 0, 0.5, 0.2), 170.0) && near(sample(&p, 0, 0.5, 0.8), 80.0));
    assert!(near(sample(&p, 1, 0.5, 0.5), 128.0));
    // The smallest frame there is, and a flat one: no more than its mean.
    let p = Preview::of(&picture(16, 16, |_, _, _| 128)).unwrap();
    let bytes = STANDARD_NO_PAD.decode(&p.data).unwrap();
    assert_eq!((p.aspect, bytes.len()), (100, LEN));
    assert!(bytes[1..].iter().all(|b| *b == 128), "{bytes:?}");
}

#[test]
fn it_fits_a_control_cell_and_only_a_whole_one_is_taken() {
    let ticket = CallTicket::mint();
    let mut seal = TrackSeal::derive(&ticket.key_b64, true, Track::Control).unwrap();
    let mut open = TrackOpen::derive_unordered(&ticket.key_b64, false, Track::Control).unwrap();
    let data = STANDARD_NO_PAD.encode([255u8; LEN]);
    let msg = ControlMsg::Preview {
        track: Track::Screen as u8,
        aspect: 500,
        data: data.clone(),
    };
    let json = serde_json::to_string(&msg).unwrap();
    assert_eq!(json, format!(r#"{{"t":"pv","k":2,"a":500,"d":"{data}"}}"#));
    assert!(json.len() <= 123, "{}", json.len());
    // The same size as any other control cell.
    let cell = msg.seal(&mut seal).unwrap();
    let other = ControlMsg::Probe { n: 1 }.seal(&mut seal).unwrap();
    assert_eq!(cell.len(), other.len());
    assert_eq!(cell.len(), 1 + 8 + CONTROL_PLAINTEXT + 16);
    assert_eq!(ControlMsg::open(&mut open, &cell).unwrap(), msg);

    assert!(Preview::checked(178, data.clone()).is_some());
    for aspect in [0, 19, 501] {
        assert!(Preview::checked(aspect, data.clone()).is_none());
    }
    for bytes in [LEN - 1, LEN + 1] {
        assert!(Preview::checked(178, STANDARD_NO_PAD.encode(vec![1; bytes])).is_none());
    }
    assert!(Preview::checked(178, "<b>".into()).is_none());
}

#[test]
fn one_at_once_one_when_it_has_settled_then_seldom_and_only_of_a_new_picture() {
    let frame = picture(64, 64, |_, _, _| 90);
    let t0 = Instant::now();
    let ms = |n| t0 + Duration::from_millis(n);
    let mut maker = Maker::default();
    assert!(!maker.look(None, t0), "no picture yet");
    assert!(
        maker.look(Some((&frame, ms(5))), ms(10)),
        "the first at once"
    );
    assert!(!maker.look(Some((&frame, ms(900))), ms(1_000)), "too soon");
    assert!(maker.look(Some((&frame, ms(3_000))), ms(3_010)), "settled");
    let made = (4..=363)
        .filter(|s| maker.look(Some((&frame, ms(s * 1_000))), ms(s * 1_000 + 20)))
        .collect::<Vec<_>>();
    assert_eq!(made, [123, 243, 363], "then every two minutes");
    assert!(
        !maker.look(Some((&frame, ms(363_000))), ms(900_000)),
        "the same"
    );
    assert_eq!(maker.latest().unwrap().0, 5);
    maker.restart();
    assert!(maker.latest().is_none());
    assert!(maker.look(Some((&frame, ms(363_000))), ms(900_010)));
    assert_eq!(maker.latest().unwrap().0, 6, "never the same number twice");
}

#[test]
fn of_frames_that_are_not_shown_one_is_there_at_once_whenever_it_is_looked_for() {
    let frame = picture(64, 64, |_, _, _| 90);
    let t0 = Instant::now();
    let watched = Arc::new(AtomicBool::new(false));
    let told = Arc::new(AtomicUsize::new(0));
    let (w, n) = (watched.clone(), told.clone());
    let mut unwatched = Unwatched::new(
        move |_| w.load(Ordering::Relaxed),
        move |_, _| {
            n.fetch_add(1, Ordering::Relaxed);
        },
    );
    // Ten frames a second, `from` to `to` seconds in: how many previews came of them.
    let mut run = |from: u64, to: u64| {
        let before = told.load(Ordering::Relaxed);
        for i in from * 10..to * 10 {
            let shown = unwatched.shows(Track::Camera, &frame, t0 + Duration::from_millis(i * 100));
            assert_eq!(shown, watched.load(Ordering::Relaxed));
        }
        told.load(Ordering::Relaxed) - before
    };
    assert_eq!(run(0, 1), 1);
    assert_eq!(run(1, 60), 1, "settled");
    assert_eq!(run(60, 200), 1, "two minutes later");
    watched.store(true, Ordering::Relaxed);
    assert_eq!(run(200, 210), 0, "it is watched");
    watched.store(false, Ordering::Relaxed);
    assert_eq!(run(210, 211), 1, "let go: at once");
    assert_eq!(run(211, 230), 1);
    assert_eq!(run(240, 241), 1, "off for a while: another stream");
}

#[test]
fn one_that_overtakes_the_word_that_the_stream_is_on_waits_for_it() {
    let p = |n: u8| Preview {
        aspect: 178,
        data: STANDARD_NO_PAD.encode([n; LEN]),
    };
    let mut inbox = Inbox::default();
    assert_eq!(inbox.take(0, 5, p(1), true, false), None);
    assert_eq!(inbox.on(0), Some(p(1)));
    assert_eq!(inbox.on(0), None);
    assert_eq!(inbox.take(0, 7, p(3), true, true), Some(p(3)));
    assert_eq!(
        inbox.take(0, 6, p(2), true, true),
        None,
        "an older one, late"
    );
    assert_eq!(
        inbox.take(0, 8, p(4), false, false),
        None,
        "of a stream that is over"
    );
    assert_eq!(inbox.on(0), None);
    assert_eq!(
        inbox.take(1, 6, p(2), true, true),
        Some(p(2)),
        "the other stream's"
    );
}
