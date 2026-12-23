//! Pictures, pieces of them, and copies of another size.

/// A piece of an RGBA picture, a byte a channel, that stays where it is.
#[derive(Clone, Copy)]
pub(super) struct Pixels<'a> {
    rgba: &'a [u8],
    /// Pixels from one row of the whole picture to the next.
    stride: usize,
    pub(super) w: usize,
    pub(super) h: usize,
}

impl<'a> Pixels<'a> {
    /// A whole picture: `rgba` holds `w` × `h` pixels.
    pub(super) fn new(rgba: &'a [u8], w: usize, h: usize) -> Self {
        debug_assert_eq!(rgba.len(), w * h * 4);
        let stride = w;
        Pixels { rgba, stride, w, h }
    }

    /// The rectangle of `w` × `h` pixels at `(x, y)`.
    pub(super) fn part(self, x: usize, y: usize, w: usize, h: usize) -> Self {
        debug_assert!(x + w <= self.w && y + h <= self.h);
        let rgba = &self.rgba[(y * self.stride + x) * 4..];
        Pixels { rgba, w, h, ..self }
    }

    /// Red, green and blue of one pixel, 0..=1.
    pub(super) fn at(&self, x: usize, y: usize) -> [f32; 3] {
        let p = &self.rgba[(y * self.stride + x) * 4..][..3];
        [p[0], p[1], p[2]].map(|v| f32::from(v) / 255.0)
    }

    /// A copy of another size, four values a pixel, 0..=1.
    pub(super) fn resampled(&self, to: (usize, usize)) -> Vec<f32> {
        let row = |y: usize| &self.rgba[y * self.stride * 4..][..self.w * 4];
        resample_rows::<u8, 4>(row, 1.0 / 255.0, (self.w, self.h), to)
    }
}

/// One output sample: where its input window starts, and the weights over that window.
struct Window {
    start: usize,
    weights: Vec<f32>,
}

/// Windows for resampling `src` samples to `dst`. The kernel is a Hamming-windowed sinc one
/// input pixel (scaled down: one output pixel) either side: as sharp as a small kernel gets
/// without a negative lobe, so an edge never overshoots — a cut-out has a hard outline, and
/// overshoot there is a halo.
fn windows(src: usize, dst: usize) -> Vec<Window> {
    let ratio = src as f64 / dst as f64;
    let support = ratio.max(1.0);
    (0..dst)
        .map(|i| {
            let centre = (i as f64 + 0.5) * ratio;
            let start = (centre - support).floor().max(0.0) as usize;
            let end = ((centre + support).ceil() as usize).min(src).max(start + 1);
            let mut weights: Vec<f64> = (start..end)
                .map(|s| hamming((s as f64 + 0.5 - centre) / support))
                .collect();
            let sum: f64 = weights.iter().sum();
            if sum > 0.0 {
                weights.iter_mut().for_each(|w| *w /= sum);
            } else {
                let even = 1.0 / weights.len() as f64;
                weights.iter_mut().for_each(|w| *w = even);
            }
            Window {
                start,
                weights: weights.into_iter().map(|w| w as f32).collect(),
            }
        })
        .collect()
}

fn hamming(x: f64) -> f64 {
    let x = x.abs();
    if x >= 1.0 {
        return 0.0;
    }
    if x < 1e-9 {
        return 1.0;
    }
    let p = std::f64::consts::PI * x;
    p.sin() / p * (0.54 + 0.46 * p.cos())
}

/// Resample `src` (`C` interleaved channels, `sw` × `sh`) to `dw` × `dh`.
pub(super) fn resample<const C: usize>(
    src: &[f32],
    (sw, sh): (usize, usize),
    to: (usize, usize),
) -> Vec<f32> {
    debug_assert_eq!(src.len(), sw * sh * C);
    if (sw, sh) == to {
        return src.to_vec();
    }
    resample_rows::<f32, C>(|y| &src[y * sw * C..][..sw * C], 1.0, (sw, sh), to)
}

fn resample_rows<'a, T: Copy + Into<f32> + 'a, const C: usize>(
    row: impl Fn(usize) -> &'a [T],
    unit: f32,
    (sw, sh): (usize, usize),
    (dw, dh): (usize, usize),
) -> Vec<f32> {
    // Across, then down. Rows are contiguous both times, so the inner loops vectorise.
    let mut across = windows(sw, dw);
    for win in &mut across {
        win.weights.iter_mut().for_each(|k| *k *= unit);
    }
    let mut mid = vec![0f32; dw * sh * C];
    for (y, out) in mid.chunks_exact_mut(dw * C).enumerate() {
        let row = row(y);
        for (win, px) in across.iter().zip(out.chunks_exact_mut(C)) {
            for (s, &k) in row[win.start * C..].chunks_exact(C).zip(&win.weights) {
                for c in 0..C {
                    px[c] += s[c].into() * k;
                }
            }
        }
    }
    let mut dst = vec![0f32; dw * dh * C];
    for (win, out) in windows(sh, dh).iter().zip(dst.chunks_exact_mut(dw * C)) {
        let rows = mid[win.start * dw * C..].chunks_exact(dw * C);
        for (row, &k) in rows.zip(&win.weights) {
            for (o, s) in out.iter_mut().zip(row) {
                *o += s * k;
            }
        }
    }
    dst
}

/// `w` × `h` scaled so that the longer side is `side`, never up, never below one pixel.
pub(super) fn fit(w: usize, h: usize, side: usize) -> (usize, usize) {
    let long = w.max(h);
    if long <= side {
        return (w, h);
    }
    let scale = |v: usize| ((v * side + long / 2) / long).max(1);
    (scale(w), scale(h))
}
