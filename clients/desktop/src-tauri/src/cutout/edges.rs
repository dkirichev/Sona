//! Taking the background's colour out of a soft edge.
//!
//! A pixel half covered by the subject shows a mixture of two colours. Cut out as it is, it
//! carries the old background with it: a green rim around a dog that sat on grass. Here the
//! mixture is taken apart, with the multi-level method of Germer et al. (2020): two smooth
//! pictures, one of the subject's colours and one of the background's, that mix to the
//! picture that is there, found on a tiny copy first and carried to larger ones.

use super::scale::{fit, resample, Pixels};

/// The two colours are estimated on a copy of at most this size; full size only adds what
/// the picture itself still says about each soft pixel.
const WORK_SIDE: usize = 400;

/// How strongly neighbouring pixels must agree where alpha is flat, and how much more so
/// where it changes.
const SMOOTH: f32 = 1e-5;
const SMOOTH_ACROSS_EDGE: f32 = 1.0;

/// Replace the colour of every partly transparent pixel by the subject's share of it.
/// `rgba` is `w` × `h`, not premultiplied; transparent pixels should still have the
/// picture's colour if the caller has it, and are left as they are.
pub(super) fn clean(rgba: &mut [u8], w: usize, h: usize) {
    if !rgba.chunks_exact(4).any(|p| (1..255).contains(&p[3])) {
        return;
    }
    let (sw, sh) = fit(w, h, WORK_SIDE);
    let small = Pixels::new(rgba, w, h).resampled((sw, sh));
    let (front, back) = two_layers(&small, sw, sh);
    let (kx, ky) = (sw as f32 / w as f32, sh as f32 / h as f32);
    for (i, p) in rgba.chunks_exact_mut(4).enumerate() {
        if p[3] == 0 || p[3] == 255 {
            continue;
        }
        let (x, y) = ((i % w) as f32, (i / w) as f32);
        let at = ((x + 0.5) * kx - 0.5, (y + 0.5) * ky - 0.5);
        let f = sample(&front, sw, sh, at);
        let b = sample(&back, sw, sh, at);
        let a = f32::from(p[3]) / 255.0;
        let rest = 1.0 - a;
        // The smallest change to both layers that makes them mix to this very pixel. The
        // more transparent it is, the less it says about the subject.
        let share = a / (a * a + rest * rest);
        for c in 0..3 {
            let seen = f32::from(p[c]) / 255.0;
            let v = f[c] + share * (seen - a * f[c] - rest * b[c]);
            p[c] = (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        }
    }
}

/// Bilinear value of a picture at `(x, y)`.
fn sample(picture: &[[f32; 3]], w: usize, h: usize, (x, y): (f32, f32)) -> [f32; 3] {
    let (x, y) = (x.clamp(0.0, w as f32 - 1.0), y.clamp(0.0, h as f32 - 1.0));
    let (x0, y0) = (x as usize, y as usize);
    let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
    let (fx, fy) = (x - x0 as f32, y - y0 as f32);
    let (a, b) = (picture[y0 * w + x0], picture[y0 * w + x1]);
    let (c, d) = (picture[y1 * w + x0], picture[y1 * w + x1]);
    std::array::from_fn(|k| {
        let top = a[k] + (b[k] - a[k]) * fx;
        let bottom = c[k] + (d[k] - c[k]) * fx;
        top + (bottom - top) * fy
    })
}

/// The subject's colours and the background's, for every pixel, from the smallest copy up.
fn two_layers(rgba: &[f32], w: usize, h: usize) -> (Vec<[f32; 3]>, Vec<[f32; 3]>) {
    let mut sizes = vec![(w, h)];
    while let Some(&(w, h)) = sizes.last().filter(|(w, h)| *w > 1 || *h > 1) {
        sizes.push((w.div_ceil(2), h.div_ceil(2)));
    }
    let mut front = vec![[0f32; 3]; 1];
    let mut back = vec![[0f32; 3]; 1];
    let (mut pw, mut ph) = (1, 1);
    for &(lw, lh) in sizes.iter().rev() {
        let level = resample::<4>(rgba, (w, h), (lw, lh));
        let grown = |from: &[[f32; 3]]| -> Vec<[f32; 3]> {
            (0..lw * lh)
                .map(|i| from[(i / lw * ph / lh) * pw + i % lw * pw / lw])
                .collect()
        };
        front = grown(&front);
        back = grown(&back);
        (pw, ph) = (lw, lh);
        let rounds = if lw.max(lh) <= 32 { 10 } else { 3 };
        for _ in 0..rounds {
            relax(&level, lw, lh, &mut front, &mut back);
        }
    }
    (front, back)
}

/// One sweep: every pixel's two colours become the best ones given its neighbours'.
fn relax(rgba: &[f32], w: usize, h: usize, front: &mut [[f32; 3]], back: &mut [[f32; 3]]) {
    let alpha = |i: usize| rgba[i * 4 + 3];
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            let a = alpha(i);
            let mut around = [i; 4];
            if x > 0 {
                around[0] = i - 1;
            }
            if x + 1 < w {
                around[1] = i + 1;
            }
            if y > 0 {
                around[2] = i - w;
            }
            if y + 1 < h {
                around[3] = i + w;
            }
            // Colour that was thrown away with the pixel (black under nothing) says nothing.
            let colour = &rgba[i * 4..i * 4 + 3];
            let lost = a <= 0.0 && colour.iter().all(|&c| c <= 0.0);
            let (ka, kb) = if lost { (0.0, 0.0) } else { (a, 1.0 - a) };
            let (mut aa, ab, mut bb) = (ka * ka, ka * kb, kb * kb);
            let mut fsum = [0f32; 3];
            let mut bsum = [0f32; 3];
            for (c, &v) in colour.iter().enumerate() {
                fsum[c] = ka * v;
                bsum[c] = kb * v;
            }
            for n in around {
                let pull = SMOOTH + SMOOTH_ACROSS_EDGE * (a - alpha(n)).abs();
                aa += pull;
                bb += pull;
                for c in 0..3 {
                    fsum[c] += pull * front[n][c];
                    bsum[c] += pull * back[n][c];
                }
            }
            let k = 1.0 / (aa * bb - ab * ab).max(1e-20);
            for c in 0..3 {
                front[i][c] = (k * (bb * fsum[c] - ab * bsum[c])).clamp(0.0, 1.0);
                back[i][c] = (k * (aa * bsum[c] - ab * fsum[c])).clamp(0.0, 1.0);
            }
        }
    }
}
