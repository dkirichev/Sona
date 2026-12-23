//! The parts that turn a rough mask into an outline, each against an answer that is known.

use super::filter::{box_mean, distance_to, guided};
use super::tests::Noise;
use super::{edges, make_sticker, matte, outline, scale, shapes, solve, CutError};

#[test]
fn averages_match_a_plain_sum() {
    let (w, h) = (23, 17);
    let mut noise = Noise(3);
    let src: Vec<f32> = (0..w * h * 2)
        .map(|_| noise.below(1000) as f32 / 999.0)
        .collect();
    for r in [1, 2, 5, 40] {
        let mut got = src.clone();
        box_mean::<2>(&mut got, (w, h), r);
        for (y, x, c) in [(0, 0, 0), (16, 22, 1), (8, 11, 0), (3, 20, 1), (15, 1, 0)] {
            let (mut sum, mut n) = (0.0, 0.0);
            for yy in y.max(r) - r..(y + r + 1).min(h) {
                for xx in x.max(r) - r..(x + r + 1).min(w) {
                    sum += src[(yy * w + xx) * 2 + c];
                    n += 1.0;
                }
            }
            assert!((got[(y * w + x) * 2 + c] - sum / n).abs() < 1e-5);
        }
    }
}

#[test]
fn distances_match_a_plain_search() {
    let (w, h) = (31, 19);
    let mut noise = Noise(5);
    let marked: Vec<bool> = (0..w * h).map(|_| noise.below(40) == 0).collect();
    let got = distance_to(&marked, (w, h));
    for (i, d) in got.iter().enumerate() {
        let nearest = (0..w * h)
            .filter(|&j| marked[j])
            .map(|j| ((i % w) as f32 - (j % w) as f32).hypot((i / w) as f32 - (j / w) as f32))
            .fold(f32::INFINITY, f32::min);
        assert!((d - nearest).abs() < 1e-3, "at {i}: {d}, not {nearest}");
    }
    assert!(distance_to(&vec![false; w * h], (w, h))
        .iter()
        .all(|&d| d > 1e5));
}

#[test]
fn resampling_keeps_flat_areas_flat_and_never_overshoots() {
    let (w, h) = (50, 40);
    let step: Vec<f32> = (0..w * h)
        .map(|i| if i % w < 21 { 0.0 } else { 1.0 })
        .collect();
    for to in [(1, 1), (13, 40), (50, 7), (99, 85), (50, 40)] {
        let out = scale::resample::<1>(&step, (w, h), to);
        assert_eq!(out.len(), to.0 * to.1);
        assert!(out.iter().all(|v| (-1e-6..=1.0 + 1e-6).contains(v)));
        let flat = scale::resample::<1>(&vec![0.3; w * h], (w, h), to);
        assert!(flat.iter().all(|v| (v - 0.3).abs() < 1e-5));
    }
}

/// A disc of one colour over a ground of another, mixed exactly along a rim `soft` wide.
fn mixed(side: usize, soft: f32) -> (Vec<solve::Colour>, Vec<f32>) {
    let truth: Vec<f32> = (0..side * side)
        .map(|i| {
            let (x, y) = ((i % side) as f32 + 0.5, (i / side) as f32 + 0.5);
            let d = (x - side as f32 / 2.0).hypot(y - side as f32 / 2.0);
            ((side as f32 * 0.3 - d) / soft + 0.5).clamp(0.0, 1.0)
        })
        .collect();
    let colour = truth
        .iter()
        .enumerate()
        .map(|(i, a)| {
            // Neither colour is quite flat.
            let wave = ((i % side) as f32 * 0.2).sin() * 0.02;
            let (f, b) = ([0.85 + wave, 0.55, 0.2], [0.15, 0.35 + wave, 0.6]);
            let c: [f32; 3] = std::array::from_fn(|k| f[k] * a + b[k] * (1.0 - a));
            [c[0], c[1], c[2], 0.0]
        })
        .collect();
    (colour, truth)
}

#[test]
fn a_rough_mask_becomes_the_true_outline() {
    let side = 160;
    let (colour, truth) = mixed(side, 4.0);
    // What a network would say: the right thing, two pixels off and blurred.
    let shifted: Vec<f32> = (0..side * side)
        .map(|i| truth[(i / side).saturating_sub(2) * side + (i % side).saturating_sub(1)])
        .collect();
    let mut rough = shifted;
    box_mean::<1>(&mut rough, (side, side), 2);
    let error = |a: &[f32]| {
        a.iter()
            .zip(&truth)
            .map(|(a, t)| (a - t).abs())
            .sum::<f32>()
    };
    let refined = matte::refine(&colour, &rough, (side, side));
    let (before, after) = (error(&rough), error(&refined));
    assert!(after < before * 0.35, "{before} before, {after} after");
}

#[test]
fn an_undecided_stretch_is_decided_where_the_picture_has_no_edge() {
    // One colour everywhere, and a network that fades from yes to no over a third of it.
    let (w, h) = (240, 160);
    let colour = vec![[0.5, 0.45, 0.4, 0.0]; w * h];
    let map: Vec<f32> = (0..w * h)
        .map(|i| ((160.0 - (i % w) as f32) / 80.0).clamp(0.0, 1.0))
        .collect();
    let alpha = matte::refine(&colour, &map, (w, h));
    let soft = alpha.iter().filter(|a| (0.05..0.95).contains(*a)).count();
    assert!(soft < h * 24, "{} soft pixels in a row", soft / h);
    assert!(alpha[80 * w + 60] == 1.0 && alpha[80 * w + 180] == 0.0);
}

#[test]
fn matting_finds_the_mixture_between_two_known_sides() {
    let side = 96;
    let (colour, truth) = mixed(side, 8.0);
    let unknown: Vec<bool> = truth.iter().map(|a| (0.001..0.999).contains(a)).collect();
    let mut alpha: Vec<f32> = truth
        .iter()
        .zip(&unknown)
        .map(|(&t, &u)| if u { 0.5 } else { t })
        .collect();
    let none = vec![0.0; side * side];
    solve::alpha_in_band(
        &colour,
        (side, side),
        &unknown,
        &alpha.clone(),
        &none,
        &mut alpha,
        200,
    );
    let worst = alpha
        .iter()
        .zip(&truth)
        .map(|(a, t)| (a - t).abs())
        .fold(0.0, f32::max);
    assert!(worst < 0.12, "off by {worst}");
}

#[test]
fn the_guided_filter_follows_colour() {
    let side = 64;
    let (colour, truth) = mixed(side, 3.0);
    let line = guided(&colour, &truth, (side, side), 2, 1e-6);
    let (mut rim, mut count) = (0.0, 0.0);
    for (i, c) in colour.iter().enumerate() {
        let f = &line[i * 4..i * 4 + 4];
        let off = (c[0] * f[0] + c[1] * f[1] + c[2] * f[2] + f[3] - truth[i]).abs();
        let (x, y) = ((i % side) as f32 + 0.5, (i / side) as f32 + 0.5);
        let from_rim = ((x - 32.0).hypot(y - 32.0) - side as f32 * 0.3).abs();
        if from_rim > 6.0 {
            assert!(off < 0.02, "off by {off} away from any edge");
        } else if from_rim < 1.5 {
            (rim, count) = (rim + off, count + 1.0);
        }
    }
    assert!(rim / count < 0.12, "off by {} on the edge", rim / count);
}

#[test]
fn a_soft_edge_loses_the_old_background() {
    let side = 120;
    let (colour, truth) = mixed(side, 6.0);
    let mut rgba: Vec<u8> = colour
        .iter()
        .zip(&truth)
        .flat_map(|(c, a)| [c[0], c[1], c[2], *a].map(|v| (v * 255.0).round() as u8))
        .collect();
    let before = rgba.clone();
    edges::clean(&mut rgba, side, side);
    for (p, b) in rgba.chunks_exact(4).zip(before.chunks_exact(4)) {
        assert_eq!(p[3], b[3], "alpha is not touched");
        if p[3] == 0 || p[3] == 255 {
            assert_eq!(p, b, "nor is anything but the soft edge");
        } else if p[3] > 30 {
            let off = p[0]
                .abs_diff(217)
                .max(p[1].abs_diff(140))
                .max(p[2].abs_diff(51));
            assert!(off < 30, "{p:?} still has the ground in it (was {b:?})");
        }
    }
}

#[test]
fn specks_ghosts_and_pinholes_go_and_second_subjects_stay() {
    let (w, h) = (100, 60);
    let mut alpha = vec![0f32; w * h];
    let mut fill = |x0: usize, y0: usize, x1: usize, y1: usize, v: f32| {
        for y in y0..y1 {
            alpha[y * w + x0..y * w + x1].fill(v);
        }
    };
    fill(5, 5, 45, 55, 1.0); // the subject …
    fill(20, 20, 21, 21, 0.0); // … with a pinhole …
    fill(28, 28, 40, 40, 0.0); // … and a hole that is one, as in a cup's handle
    fill(60, 10, 75, 30, 1.0); // a second subject
    fill(90, 50, 92, 52, 1.0); // a speck
    fill(60, 40, 85, 55, 0.4); // a ghost
    shapes::tidy(&mut alpha, (w, h));
    let at = |x: usize, y: usize| alpha[y * w + x];
    assert_eq!((at(10, 10), at(20, 20), at(34, 34)), (1.0, 1.0, 0.0));
    assert_eq!((at(66, 20), at(91, 51), at(70, 48)), (1.0, 0.0, 0.0));
}

#[test]
fn nothing_everything_and_fog_are_not_subjects() {
    assert!(!shapes::is_clear(&[0.0; 900]));
    assert!(!shapes::is_clear(&[1.0; 900]));
    assert!(!shapes::is_clear(&[0.55; 900]));
    let half: Vec<f32> = (0..900)
        .map(|i| if i % 30 < 12 { 1.0 } else { 0.0 })
        .collect();
    assert!(shapes::is_clear(&half));
    assert!(shapes::surroundings(&[0.0; 900], 30).is_none());
}

/// A dark square of `side` pixels in the middle of `w` × `h` nothing.
fn square(w: usize, h: usize, side: usize) -> Vec<u8> {
    (0..w * h)
        .flat_map(|i| {
            let inside = |v: usize, n: usize| (n - side) / 2 <= v && v < (n + side) / 2;
            let a = u8::from(inside(i % w, w) && inside(i / w, h)) * 255;
            [30, 20, 10, a]
        })
        .collect()
}

#[test]
fn a_border_is_white_even_and_outside() {
    let (out, w, h) = outline::drawn(&square(200, 120, 100), 200, 120).unwrap();
    assert_eq!((w, h), (104, 104), "two pixels on every side");
    let at = |x: usize, y: usize| <[u8; 4]>::try_from(&out[(y * w + x) * 4..][..4]).unwrap();
    assert_eq!(at(52, 52), [30, 20, 10, 255], "the picture is not touched");
    assert_eq!(at(2, 52), [30, 20, 10, 255], "up to its very edge");
    for (x, y) in [(1, 52), (102, 52), (52, 1), (52, 102)] {
        assert_eq!(at(x, y), [255; 4], "white beside it");
    }
    assert!(at(0, 0)[3] < 40, "round at the corners");
    assert!(outline::drawn(&square(10, 10, 0), 10, 10).is_none());
}

#[test]
fn a_sticker_is_made_with_and_without_its_border() {
    let side = 300;
    let plain = make_sticker(square(side, side, 200), 300, 300, false, 15_000).unwrap();
    let bordered = make_sticker(square(side, side, 200), 300, 300, true, 15_000).unwrap();
    assert_eq!((plain.w, plain.h), (200, 200));
    assert_eq!((bordered.w, bordered.h), (208, 208));
    let nothing = make_sticker(square(20, 20, 0), 20, 20, true, 15_000);
    assert_eq!(nothing, Err(CutError::Empty));
}
