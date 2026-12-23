//! From the network's rough answer to an outline that fits the picture.
//!
//! The network sees 352 pixels a side, so its outline is off by a pixel of its own — several
//! of the picture's — and knows no hair. Everything well inside or outside is taken from it;
//! a band along the outline is decided anew from the picture itself: by the colours found
//! on either side of the band, and by the matting in [`super::solve`].

use super::filter::{box_mean, distance_to, guided};
use super::scale::Pixels;
use super::solve::{alpha_in_band, Colour};

/// Above this the network means "subject", below one minus this "background".
const SURE: f32 = 0.9;
/// Half the width of the band, as a share of the longer side.
const BAND: f32 = 0.014;
/// Average softness of the surroundings from which on a soft edge is fog.
const FOG: f32 = 0.3;
/// Pull towards what the network said, and towards what the colours say.
const TRUST_NET: f32 = 0.1;
const TRUST_COLOUR: f32 = 0.01;

/// Alpha for a `w` × `h` picture from the network's `map` of it at the same size.
pub(super) fn refine(colour: &[Colour], map: &[f32], size: (usize, usize)) -> Vec<f32> {
    let (w, h) = size;
    let reach = (w.max(h) as f32 * BAND).max(2.0);
    // Deep inside and far outside need no work.
    let inside = distance_to(&map.iter().map(|&p| p <= SURE).collect::<Vec<_>>(), size);
    let outside = distance_to(
        &map.iter().map(|&p| p >= 1.0 - SURE).collect::<Vec<_>>(),
        size,
    );
    let mut alpha = vec![0f32; w * h];
    let mut unknown = vec![false; w * h];
    for i in 0..w * h {
        if inside[i] > reach {
            alpha[i] = 1.0;
        } else if outside[i] <= reach {
            unknown[i] = true;
        }
    }
    let band = unknown.iter().filter(|&&u| u).count();
    if band == 0 {
        return alpha;
    }

    let (believed, follows) = std::thread::scope(|s| {
        let follows = s.spawn(|| guided(colour, map, size, (reach / 2.0).ceil() as usize, 1e-4));
        let believed = by_colour(colour, &alpha, &unknown, size, reach.round() as usize);
        (believed, joined(follows))
    });
    let mut target = map.to_vec();
    let mut weight = vec![0f32; w * h];
    for i in (0..w * h).filter(|&i| unknown[i]) {
        let p = map[i];
        // The network is least certain on its own outline: there, the colours decide.
        let certain = (2.0 * p - 1.0) * (2.0 * p - 1.0);
        let net = TRUST_NET * (0.05 + certain);
        let (guess, confidence) = believed[i];
        let col = TRUST_COLOUR * confidence * confidence * (1.0 - certain);
        target[i] = (net * p + col * guess) / (net + col);
        weight[i] = net + col;
        let c = colour[i];
        let f = &follows[i * 4..i * 4 + 4];
        alpha[i] = (c[0] * f[0] + c[1] * f[1] + c[2] * f[2] + f[3]).clamp(0.0, 1.0);
    }
    // A long outline gets fewer rounds: it starts from the guided filter's answer, which is
    // close, and the time stays bounded.
    let rounds = (2_000_000 / band).clamp(12, 40);
    alpha_in_band(colour, size, &unknown, &target, &weight, &mut alpha, rounds);
    for a in &mut alpha {
        // Nearly nothing is nothing, nearly solid is solid.
        *a = ((*a - 0.06) / 0.88).clamp(0.0, 1.0);
    }
    decide_fog(&mut alpha, size, reach);
    alpha
}

/// Where the network was in two minds and the picture has no edge to go by, alpha fades over
/// a wide stretch, and a cut-out with fog around it looks broken. Hair is soft too, but in
/// strands: between them it is clear or solid. So where it is soft all around, it is decided.
fn decide_fog(alpha: &mut [f32], size: (usize, usize), reach: f32) {
    let mut softness: Vec<f32> = alpha.iter().map(|a| 4.0 * a * (1.0 - a)).collect();
    // An ordinary soft edge is a few pixels wide, in a small picture too.
    box_mean::<1>(&mut softness, size, reach.max(6.0) as usize);
    for (a, s) in alpha.iter_mut().zip(softness) {
        let gain = 1.0 + 7.0 * ((s - FOG) / 0.2).clamp(0.0, 1.0);
        *a = ((*a - 0.5) * gain + 0.5).clamp(0.0, 1.0);
    }
}

/// For every pixel: where its colour lies between the subject's and the background's
/// nearby, and how much that says (nothing where the two look alike).
fn by_colour(
    colour: &[Colour],
    alpha: &[f32],
    unknown: &[bool],
    size: (usize, usize),
    reach: usize,
) -> Vec<(f32, f32)> {
    // Around every pixel, the mean colour of the certain pixels of one side, how much they
    // vary, and how many there are.
    let side = |subject: bool| -> Vec<f32> {
        let mut own = Vec::with_capacity(colour.len() * 5);
        for (i, c) in colour.iter().enumerate() {
            if !unknown[i] && (alpha[i] > 0.5) == subject {
                let square = c[0] * c[0] + c[1] * c[1] + c[2] * c[2];
                own.extend_from_slice(&[c[0], c[1], c[2], square, 1.0]);
            } else {
                own.extend_from_slice(&[0.0; 5]);
            }
        }
        // Twice over a square is close to a round, soft window.
        box_mean::<5>(&mut own, size, reach * 2);
        box_mean::<5>(&mut own, size, reach);
        own
    };
    let (front, back) = std::thread::scope(|s| {
        let back = s.spawn(|| side(false));
        (side(true), joined(back))
    });
    colour
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let (f, b) = (&front[i * 5..i * 5 + 5], &back[i * 5..i * 5 + 5]);
            if !unknown[i] || f[4] < 1e-4 || b[4] < 1e-4 {
                return (0.5, 0.0);
            }
            let mean = |s: &[f32]| [s[0] / s[4], s[1] / s[4], s[2] / s[4]];
            let spread = |s: &[f32], m: [f32; 3]| {
                (s[3] / s[4] - m[0] * m[0] - m[1] * m[1] - m[2] * m[2]).max(0.0)
            };
            let (fm, bm) = (mean(f), mean(b));
            let d = [fm[0] - bm[0], fm[1] - bm[1], fm[2] - bm[2]];
            let apart = d[0] * d[0] + d[1] * d[1] + d[2] * d[2];
            let along = (c[0] - bm[0]) * d[0] + (c[1] - bm[1]) * d[1] + (c[2] - bm[2]) * d[2];
            let guess = (along / (apart + 1e-4)).clamp(0.0, 1.0);
            let noise = spread(f, fm) + spread(b, bm);
            (guess, apart / (apart + 2.0 * noise + 0.01))
        })
        .collect()
}

/// `alpha`, worked out on a `small` copy, at the size of the picture itself: near the
/// outline as a function of the picture's colours, so that it follows them.
pub(super) fn enlarge(
    small: &[Colour],
    alpha: &[f32],
    (sw, sh): (usize, usize),
    picture: &Pixels,
) -> Vec<f32> {
    let (w, h) = (picture.w, picture.h);
    if (sw, sh) == (w, h) {
        return alpha.to_vec();
    }
    let line = guided(small, alpha, (sw, sh), 2, 1e-5);
    let (kx, ky) = (sw as f32 / w as f32, sh as f32 / h as f32);
    let row = |y: usize, out: &mut [f32]| {
        let v = ((y as f32 + 0.5) * ky - 0.5).clamp(0.0, sh as f32 - 1.0);
        let (y0, fy) = (v as usize, v.fract());
        let y1 = (y0 + 1).min(sh - 1);
        for (x, out) in out.iter_mut().enumerate() {
            let u = ((x as f32 + 0.5) * kx - 0.5).clamp(0.0, sw as f32 - 1.0);
            let (x0, fx) = (u as usize, u.fract());
            let x1 = (x0 + 1).min(sw - 1);
            let corners = [y0 * sw + x0, y0 * sw + x1, y1 * sw + x0, y1 * sw + x1];
            let near = corners.map(|i| alpha[i]);
            // Most of a picture is one or the other.
            if near == [0.0; 4] || near == [1.0; 4] {
                *out = near[0];
                continue;
            }
            let weight = [
                (1.0 - fx) * (1.0 - fy),
                fx * (1.0 - fy),
                (1.0 - fx) * fy,
                fx * fy,
            ];
            let colour = picture.at(x, y);
            let mut a = 0.0;
            for (i, k) in corners.into_iter().zip(weight) {
                let f = &line[i * 4..i * 4 + 4];
                a += k * (f[0] * colour[0] + f[1] * colour[1] + f[2] * colour[2] + f[3]);
            }
            // Not further from the small copy's answer than its corners allow.
            let low = near.into_iter().fold(1.0, f32::min);
            let high = near.into_iter().fold(0.0, f32::max);
            *out = a.clamp((low - 0.25).max(0.0), (high + 0.25).min(1.0));
        }
    };
    let mut out = vec![0f32; w * h];
    let share = h.div_ceil(WORKERS);
    std::thread::scope(|s| {
        for (n, part) in out.chunks_mut(share * w).enumerate() {
            let row = &row;
            s.spawn(move || {
                for (y, line) in part.chunks_exact_mut(w).enumerate() {
                    row(n * share + y, line);
                }
            });
        }
    });
    out
}

/// Threads for a share of the picture each: what every phone and laptop has.
const WORKERS: usize = 4;

/// A helper thread's answer; its panic, if it had one, is ours.
fn joined<T>(helper: std::thread::ScopedJoinHandle<'_, T>) -> T {
    helper
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}
