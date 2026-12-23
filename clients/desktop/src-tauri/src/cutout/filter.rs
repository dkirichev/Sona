//! Averages over squares, and the guided filter built on them.

use super::solve::{invert, Colour};

/// Replace every value of `C` interleaved channels by its mean over the `2r + 1` square around
/// it, counting only the part of the square that is inside the picture. In place: these are
/// the largest buffers of the whole search.
pub(super) fn box_mean<const C: usize>(data: &mut [f32], (w, h): (usize, usize), r: usize) {
    // Across every row with a running sum …
    let mut before = vec![0f32; w * C];
    for row in data.chunks_exact_mut(w * C) {
        before.copy_from_slice(row);
        let mut sum = [0f64; C];
        for x in 0..w + r {
            if x < w {
                for (s, &v) in sum.iter_mut().zip(&before[x * C..]) {
                    *s += f64::from(v);
                }
            }
            if x > 2 * r {
                for (s, &v) in sum.iter_mut().zip(&before[(x - 2 * r - 1) * C..]) {
                    *s -= f64::from(v);
                }
            }
            if x >= r {
                let at = x - r;
                let n = 1.0 / ((at + r).min(w - 1) - at.saturating_sub(r) + 1) as f64;
                for (o, s) in row[at * C..].iter_mut().zip(&sum) {
                    *o = (s * n) as f32;
                }
            }
        }
    }
    // … then down, whole rows at a time. Rows still to be taken out of the sum are kept
    // aside, since their places have been written to by then.
    let kept = (2 * r + 2).min(h);
    let mut aside = vec![0f32; w * C * kept];
    let mut sum = vec![0f64; w * C];
    for y in 0..h + r {
        if y > 2 * r {
            let old = (y - 2 * r - 1) % kept * w * C;
            for (s, &v) in sum.iter_mut().zip(&aside[old..old + w * C]) {
                *s -= f64::from(v);
            }
        }
        if y < h {
            let row = &data[y * w * C..(y + 1) * w * C];
            aside[y % kept * w * C..][..w * C].copy_from_slice(row);
            for (s, &v) in sum.iter_mut().zip(row) {
                *s += f64::from(v);
            }
        }
        if y >= r {
            let at = y - r;
            let n = 1.0 / ((at + r).min(h - 1) - at.saturating_sub(r) + 1) as f64;
            for (o, s) in data[at * w * C..(at + 1) * w * C].iter_mut().zip(&sum) {
                *o = (s * n) as f32;
            }
        }
    }
}

/// The guided filter (He, Sun, Tang 2010): around every pixel, `value` as a linear function
/// of the picture's colour. Returns that function, `[a0, a1, a2, b]` a pixel, already
/// averaged over the windows; evaluated on the picture it follows the picture's edges, also
/// on a larger copy of it.
pub(super) fn guided(
    colour: &[Colour],
    value: &[f32],
    (w, h): (usize, usize),
    r: usize,
    epsilon: f32,
) -> Vec<f32> {
    // Everything that is averaged, side by side: colour, its products, the value, and the
    // value times colour.
    const K: usize = 13;
    let mut all = Vec::with_capacity(w * h * K);
    for (c, &v) in colour.iter().zip(value) {
        let [x, y, z, _] = *c;
        all.extend_from_slice(&[
            x,
            y,
            z,
            x * x,
            x * y,
            x * z,
            y * y,
            y * z,
            z * z,
            v,
            v * x,
            v * y,
            v * z,
        ]);
    }
    box_mean::<K>(&mut all, (w, h), r);
    let mut line = Vec::with_capacity(w * h * 4);
    for m in all.chunks_exact(K) {
        let (x, y, z, v) = (m[0], m[1], m[2], m[9]);
        let inv = invert([
            m[3] - x * x + epsilon,
            m[4] - x * y,
            m[5] - x * z,
            m[6] - y * y + epsilon,
            m[7] - y * z,
            m[8] - z * z + epsilon,
        ]);
        let c = [m[10] - v * x, m[11] - v * y, m[12] - v * z];
        let a = [
            inv[0] * c[0] + inv[1] * c[1] + inv[2] * c[2],
            inv[1] * c[0] + inv[3] * c[1] + inv[4] * c[2],
            inv[2] * c[0] + inv[4] * c[1] + inv[5] * c[2],
        ];
        line.extend_from_slice(&[a[0], a[1], a[2], v - a[0] * x - a[1] * y - a[2] * z]);
    }
    drop(all);
    box_mean::<4>(&mut line, (w, h), r);
    line
}

/// How far every pixel is from the nearest marked one, as the crow flies. Everything is far
/// from nothing.
pub(super) fn distance_to(marked: &[bool], (w, h): (usize, usize)) -> Vec<f32> {
    // Exact squared distances (Felzenszwalb and Huttenlocher 2012), columns then rows.
    const FAR: f64 = 1e12;
    let mut d: Vec<f64> = marked.iter().map(|&m| if m { 0.0 } else { FAR }).collect();
    let mut envelope = Envelope::default();
    let mut column = vec![0f64; h];
    for x in 0..w {
        for (y, v) in column.iter_mut().enumerate() {
            *v = d[y * w + x];
        }
        envelope.lower(&mut column);
        for (y, v) in column.iter().enumerate() {
            d[y * w + x] = *v;
        }
    }
    for row in d.chunks_exact_mut(w) {
        envelope.lower(row);
    }
    d.into_iter().map(|v| v.sqrt() as f32).collect()
}

/// The lower envelope of parabolas, one standing on every sample of a line.
#[derive(Default)]
struct Envelope {
    /// Which parabola is lowest, and from where on.
    lowest: Vec<(usize, f64)>,
    line: Vec<f64>,
}

impl Envelope {
    /// Replace every sample by the height of the envelope over it.
    fn lower(&mut self, line: &mut [f64]) {
        self.line.clear();
        self.line.extend_from_slice(line);
        self.lowest.clear();
        let f = &self.line;
        let square = |v: usize| (v * v) as f64;
        for q in 0..f.len() {
            let mut from = f64::NEG_INFINITY;
            while let Some(&(p, start)) = self.lowest.last() {
                let cross = ((f[q] + square(q)) - (f[p] + square(p))) / (2 * (q - p)) as f64;
                if cross > start {
                    from = cross;
                    break;
                }
                self.lowest.pop();
            }
            self.lowest.push((q, from));
        }
        let mut k = 0;
        for (q, out) in line.iter_mut().enumerate() {
            while k + 1 < self.lowest.len() && self.lowest[k + 1].1 < q as f64 {
                k += 1;
            }
            let p = self.lowest[k].0;
            *out = square(q.abs_diff(p)) + f[p];
        }
    }
}
