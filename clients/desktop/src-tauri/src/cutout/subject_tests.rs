//! The whole search, on drawn pictures small enough to be quick.

use super::ground::Ground;
use super::tests::{picture, Noise};
use super::*;

/// A ball with light and shade on a table that gets darker towards the back.
fn ball(w: u32, h: u32) -> Vec<u8> {
    let r = w.min(h) as f32 * 0.28;
    let (cx, cy) = (w as f32 * 0.55, h as f32 * 0.5);
    picture(w, h, |x, y| {
        let (dx, dy) = (x as f32 + 0.5 - cx, y as f32 + 0.5 - cy);
        let inside = (r - dx.hypot(dy) + 0.5).clamp(0.0, 1.0);
        let light = 1.0 - ((dx + r * 0.4).hypot(dy + r * 0.4) / r * 0.45).min(0.8);
        let back = 0.55 + 0.3 * y as f32 / h as f32;
        let mix = |f: f32, b: f32| ((f * light * inside + b * back * (1.0 - inside)) * 255.0) as u8;
        [mix(1.0, 0.7), mix(0.35, 0.75), mix(0.1, 0.8), 255]
    })
}

#[test]
fn the_subject_is_found_with_a_clean_outline() {
    let (w, h) = (300, 220);
    let s = find_subject(&ball(w, h), w, h).unwrap();
    assert!(s.found);
    let (r, cx, cy) = (220.0 * 0.28, 300.0 * 0.55, 110.0);
    let mut wrong = 0;
    for (i, &a) in s.alpha.iter().enumerate() {
        let (x, y) = ((i as u32 % w) as f32 + 0.5, (i as u32 / w) as f32 + 0.5);
        let d = (x - cx).hypot(y - cy) - r;
        // Three pixels either side of the outline are the soft edge's.
        wrong += u32::from((d < -3.0 && a < 200) || (d > 3.0 && a > 55));
    }
    let area = std::f32::consts::PI * r * r;
    assert!(
        (wrong as f32) < area * 0.01,
        "{wrong} pixels of {area} are wrong"
    );
    let (x, y, bw, bh) = s.bbox;
    assert!(x.abs_diff(103) <= 5 && y.abs_diff(48) <= 5, "{:?}", s.bbox);
    assert!(
        bw.abs_diff(123) <= 10 && bh.abs_diff(123) <= 10,
        "{:?}",
        s.bbox
    );
}

#[test]
fn thin_lines_of_a_drawing_stay() {
    // A lollipop on paper: a disc on a stick two pixels wide.
    let (w, h) = (240, 320);
    let rgba = picture(w, h, |x, y| {
        let head = (x as f32 - 120.0).hypot(y as f32 - 100.0) < 55.0;
        let stick = (119..121).contains(&x) && (150..290).contains(&y);
        match (head, stick) {
            (true, _) => [214, 40, 57, 255],
            (_, true) => [60, 40, 30, 255],
            _ => [250, 249, 245, 255],
        }
    });
    let s = find_subject(&rgba, w, h).unwrap();
    assert!(s.found);
    let at = |x: u32, y: u32| s.alpha[(y * w + x) as usize];
    for y in 160..285 {
        assert!(at(119, y).max(at(120, y)) > 150, "the stick breaks at {y}");
        assert!(
            at(100, y) < 40 && at(140, y) < 40,
            "paper beside the stick at {y}"
        );
    }
    assert!(at(120, 100) == 255 && at(10, 10) == 0);
}

#[test]
fn on_a_photographed_ground_a_stalk_is_added_and_a_patch_of_light_is_not() {
    // The network found the ball only. A stalk goes up from it and out of the picture; under
    // it a flat patch of light lies along the picture's lower edge.
    let (w, h) = (200, 200);
    let in_ball = |x: usize, y: usize| (x as f32 - 100.0).hypot(y as f32 - 140.0) < 57.0;
    let in_stalk = |x: usize, y: usize| (98..102).contains(&x) && y < 90;
    let in_patch = |x: usize, y: usize| (60..140).contains(&x) && y >= 196;
    let mut noise = Noise(7);
    let mut colour = Vec::new();
    let mut map = Vec::new();
    for i in 0..w * h {
        let (x, y) = (i % w, i / w);
        let grain = (noise.next() % 100) as f32 / 100.0 * 0.06 - 0.03;
        let c = match (in_ball(x, y), in_stalk(x, y), in_patch(x, y)) {
            (true, ..) => [0.7, 0.1, 0.1],
            (_, true, _) => [0.1, 0.4, 0.1],
            (.., true) => [0.95, 0.95, 0.9],
            _ => [0.6, 0.5, 0.4],
        };
        colour.push([c[0] + grain, c[1] + grain, c[2] + grain, 1.0]);
        map.push(f32::from(u8::from(in_ball(x, y))));
    }
    let ground = Ground::of(&colour, (w, h)).unwrap();
    ground.correct(&mut map, &colour, (w, h), (0.0, 0.0, 1.0, 1.0), 8.0);
    let at = |x: usize, y: usize| map[y * w + x];
    assert!((0..85).all(|y| at(100, y) == 1.0), "the stalk is missing");
    let patch = (60..140).filter(|&x| !in_ball(x, 198) && at(x, 198) > 0.5);
    assert_eq!(patch.count(), 0, "the patch of light came along");
}

#[test]
fn a_line_drawn_around_one_of_two_gets_that_one() {
    // Two balls side by side; the line goes loosely around the right one.
    let (w, h) = (400, 200);
    let one = ball(200, 200);
    let two = picture(w, h, |x, y| {
        let at = ((y * 200 + x % 200) * 4) as usize;
        [one[at], one[at + 1], one[at + 2], 255]
    });
    let inside = |x: u32, y: u32| (225..395).contains(&x) && (15..185).contains(&y);
    let drawn: Vec<u8> = (0..w * h)
        .map(|i| u8::from(inside(i % w, i / w)) * 255)
        .collect();
    let s = find_within(&two, w, h, &drawn).unwrap();
    assert!(s.found);
    let (r, cx, cy) = (56.0, 310.0, 100.0);
    let mut wrong = 0;
    for (i, &a) in s.alpha.iter().enumerate() {
        let (x, y) = (i as u32 % w, i as u32 / w);
        assert!(a == 0 || inside(x, y), "beyond the line at {x}, {y}");
        let d = (x as f32 + 0.5 - cx).hypot(y as f32 + 0.5 - cy) - r;
        wrong += u32::from((d < -3.0 && a < 200) || (d > 3.0 && a > 55));
    }
    assert!(wrong < 100, "{wrong} pixels are wrong");
}

#[test]
fn nothing_beyond_the_line_is_kept_however_tight_it_is() {
    // The line cuts a little off the ball all around: its real edge is just outside.
    let (w, h) = (300, 220);
    let inside = |x: u32, y: u32| (x as f32 - 165.0).hypot(y as f32 - 110.0) < 57.0;
    let drawn: Vec<u8> = (0..w * h)
        .map(|i| u8::from(inside(i % w, i / w)) * 255)
        .collect();
    let s = find_within(&ball(w, h), w, h, &drawn).unwrap();
    assert!(s.found);
    for (i, (&a, &d)) in s.alpha.iter().zip(&drawn).enumerate() {
        assert!(
            a == 0 || d == 255,
            "beyond the line at {}, {}",
            i as u32 % w,
            i as u32 / w
        );
    }
}

#[test]
fn a_line_drawn_around_nothing_keeps_what_was_drawn() {
    let (w, h) = (120, 90);
    let flat = vec![200u8; (w * h * 4) as usize];
    let drawn: Vec<u8> = (0..w * h)
        .map(|i| u8::from((30..70).contains(&(i % w))) * 255)
        .collect();
    let s = find_within(&flat, w, h, &drawn).unwrap();
    assert!(!s.found);
    assert_eq!(s.alpha, drawn);
    assert_eq!(s.bbox, (30, 0, 40, 90));
    // No line at all, one that does not fit the picture, and one around everything.
    assert!(
        !find_within(&flat, w, h, &vec![0; (w * h) as usize])
            .unwrap()
            .found
    );
    assert_eq!(
        find_within(&flat, w, h, &drawn[1..]),
        Err(CutError::BadPicture)
    );
    let all = vec![255; (w * h) as usize];
    assert_eq!(find_within(&flat, w, h, &all).unwrap().alpha, all);
}

#[test]
fn pictures_of_nothing_have_no_subject() {
    let mut noise = Noise(11);
    let grain: Vec<u8> = (0..160 * 120)
        .flat_map(|_| {
            let v = 100 + noise.below(40) as u8;
            [v, v, v, 255]
        })
        .collect();
    let sky = picture(200, 150, |_, y| {
        [90 + y as u8 / 3, 140 + y as u8 / 4, 220, 255]
    });
    let flat = vec![128u8; 90 * 90 * 4];
    for (rgba, w, h) in [(grain, 160, 120), (sky, 200, 150), (flat, 90, 90)] {
        let s = find_subject(&rgba, w, h).unwrap();
        assert!(!s.found, "{w}x{h}");
        assert!(s.alpha.iter().all(|&a| a == 0));
        assert_eq!(s.bbox, (0, 0, 0, 0));
    }
}

#[test]
fn the_same_picture_gives_the_same_answer_on_every_thread() {
    let (w, h) = (160, 120);
    let rgba = ball(w, h);
    let first = find_subject(&rgba, w, h).unwrap();
    std::thread::scope(|s| {
        let all: Vec<_> = (0..3)
            .map(|_| s.spawn(|| find_subject(&rgba, w, h).unwrap()))
            .collect();
        for other in all {
            assert_eq!(other.join().expect("no panic"), first);
        }
    });
}

#[test]
fn every_shape_of_picture_goes_through_the_search() {
    let shapes = [
        (1, 1),
        (1, 2),
        (7, 9),
        (8, 8),
        (9, 300),
        (1280, 40),
        (40, 1280),
        (3, 700),
    ];
    for (w, h) in shapes {
        for rgba in [
            ball(w, h),
            vec![0; (w * h * 4) as usize],
            vec![255; (w * h * 4) as usize],
        ] {
            let s = find_subject(&rgba, w, h).unwrap();
            assert_eq!(s.alpha.len(), (w * h) as usize);
            assert_eq!(s.found, s.alpha.iter().any(|&a| a > 0), "{w}x{h}");
            let (x, y, bw, bh) = s.bbox;
            assert!(x + bw <= w && y + bh <= h);
            assert_eq!(s.found, bw > 0 && bh > 0);
            let drawn: Vec<u8> = (0..w * h).map(|i| (i * 7 % 256) as u8).collect();
            let within = find_within(&rgba, w, h, &drawn).unwrap();
            assert_eq!(within.alpha.len(), (w * h) as usize);
        }
    }
}

/// Pictures nobody would take: whatever they hold, there is an answer and no panic.
#[test]
fn random_pictures_never_break_anything() {
    let mut noise = Noise(2024);
    for _ in 0..12 {
        let (w, h) = (1 + noise.below(90) as u32, 1 + noise.below(90) as u32);
        let blocks = 1 + noise.below(12) as u32;
        let palette: Vec<[u8; 4]> = (0..5).map(|_| noise.next().to_le_bytes()).collect();
        let pick: Vec<usize> = (0..64).map(|_| noise.below(5)).collect();
        let mut rgba = picture(w, h, |x, y| {
            palette[pick[(x / blocks * 7 + y / blocks * 3) as usize % 64]]
        });
        let s = find_subject(&rgba, w, h).unwrap();
        assert_eq!(s.alpha.len(), (w * h) as usize);
        for (p, a) in rgba.chunks_exact_mut(4).zip(&s.alpha) {
            p[3] = if s.found { *a } else { p[3] };
        }
        clean_edges(&mut rgba, w, h).unwrap();
        match encode_sticker(&rgba, w, h, 8000) {
            Ok(made) => assert!(check_sticker(&made.webp, made.w, made.h)),
            Err(e) => assert_eq!(e, CutError::Empty),
        }
    }
}
