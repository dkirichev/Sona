//! Judging and tidying masks as shapes: is there one, where is it, what in it is dirt.

use super::filter::distance_to;

/// Where the subject lies in the network's answer, with some room around it, as
/// `(x0, y0, x1, y1)` in shares of the side. `None` when the network saw nothing.
pub(super) fn surroundings(map: &[f32], side: usize) -> Option<(f32, f32, f32, f32)> {
    let parts = Parts::of(map, (side, side), 0.4);
    let main = parts.mass.iter().copied().fold(0.0, f32::max);
    if main < (side * side) as f32 * 1e-3 {
        return None;
    }
    let (mut x0, mut y0, mut x1, mut y1) = (side, side, 0, 0);
    for (i, &label) in parts.label.iter().enumerate() {
        if label != 0 && parts.mass[label as usize - 1] >= main * SPECK {
            let (x, y) = (i % side, i / side);
            (x0, y0) = (x0.min(x), y0.min(y));
            (x1, y1) = (x1.max(x + 1), y1.max(y + 1));
        }
    }
    let room = (x1 - x0).max(y1 - y0) as f32 * 0.14 + 4.0;
    let share = |v: f32| (v / side as f32).clamp(0.0, 1.0);
    Some((
        share(x0 as f32 - room),
        share(y0 as f32 - room),
        share(x1 as f32 + room),
        share(y1 as f32 + room),
    ))
}

/// Parts smaller than this share of the largest are dirt, not a second subject.
const SPECK: f32 = 0.03;

/// What two looks saw together: everything either is sure of. They miss different things, and
/// seldom invent any. `coarse` is how many pixels of the map the `first` look was unsure of
/// along an outline because it saw the picture from further away; so far in, its outline
/// does not count.
pub(super) fn both(first: &[f32], closer: &[f32], size: (usize, usize), coarse: f32) -> Vec<f32> {
    let outside: Vec<bool> = first.iter().map(|&p| p <= 0.5).collect();
    let deep = distance_to(&outside, size);
    first
        .iter()
        .zip(closer)
        .zip(deep)
        .map(|((&a, &b), d)| if d > coarse { a.max(b) } else { b })
        .collect()
}

/// Whether the answer is about something: neither nothing nor everything, and decided.
pub(super) fn is_clear(map: &[f32]) -> bool {
    let n = map.len() as f32;
    let inside = map.iter().filter(|&&p| p > 0.5).count() as f32;
    let vague = map.iter().filter(|&&p| p > 0.15 && p < 0.85).count() as f32;
    inside > n * 0.01 && inside < n * 0.98 && vague < inside * 0.8
}

/// Paint everything outside `mask` with the mean colour of a strip along its outer edge.
/// `rgba` and `mask` are of the same size.
pub(super) fn paint_over_outside(rgba: &mut [f32], mask: &[f32], size: (usize, usize)) {
    let inside: Vec<bool> = mask.iter().map(|&m| m >= 0.5).collect();
    let far = distance_to(&inside, size);
    let strip = size.0.max(size.1) as f32 * 0.05;
    let (mut sum, mut n) = ([0f32; 3], 0f32);
    for (p, &d) in rgba.chunks_exact(4).zip(&far) {
        if d > 1.0 && d <= strip {
            sum = std::array::from_fn(|k| sum[k] + p[k]);
            n += 1.0;
        }
    }
    if n == 0.0 {
        return; // The line goes around everything there is.
    }
    for (p, &m) in rgba.chunks_exact_mut(4).zip(mask) {
        for (c, s) in p.iter_mut().zip(sum) {
            *c = *c * m + s / n * (1.0 - m);
        }
    }
}

/// Remove specks and faint ghosts, close pinholes.
pub(super) fn tidy(alpha: &mut [f32], size: (usize, usize)) {
    let parts = Parts::of(alpha, size, 0.08);
    let main = parts.mass.iter().copied().fold(0.0, f32::max);
    for (a, &label) in alpha.iter_mut().zip(&parts.label) {
        let keep = label != 0 && {
            let k = label as usize - 1;
            parts.mass[k] >= main * SPECK && parts.peak[k] > 0.8
        };
        if !keep {
            *a = 0.0;
        }
    }
    let missing: Vec<f32> = alpha.iter().map(|a| 1.0 - a).collect();
    let holes = Parts::of(&missing, size, 0.08);
    let small = (main * 0.0015).max(3.0);
    for (a, &label) in alpha.iter_mut().zip(&holes.label) {
        let hole = (label as usize).wrapping_sub(1);
        if label != 0 && holes.border[hole] == 0 && holes.mass[hole] < small {
            *a = 1.0;
        }
    }
}

/// The connected parts (over corners too) where a mask is above a level.
pub(super) struct Parts {
    /// For every pixel the number of its part from 1, or 0.
    label: Vec<u32>,
    /// By part: the sum of the mask, its highest value, how many of its pixels are on the
    /// border.
    mass: Vec<f32>,
    peak: Vec<f32>,
    border: Vec<usize>,
}

impl Parts {
    /// The pixels of those parts in which `test` holds for at least one pixel.
    pub(super) fn that(&self, test: impl Fn(usize) -> bool) -> Vec<bool> {
        let mut wanted = vec![false; self.mass.len() + 1];
        for (i, &label) in self.label.iter().enumerate() {
            if label != 0 && !wanted[label as usize] && test(i) {
                wanted[label as usize] = true;
            }
        }
        self.label.iter().map(|&l| wanted[l as usize]).collect()
    }

    /// How many pixels on the border the part has to which pixel `i` belongs.
    pub(super) fn on_border(&self, i: usize) -> usize {
        self.label[i]
            .checked_sub(1)
            .map_or(0, |part| self.border[part as usize])
    }

    pub(super) fn of(mask: &[f32], (w, h): (usize, usize), level: f32) -> Parts {
        let mut parts = Parts {
            label: vec![0; mask.len()],
            mass: Vec::new(),
            peak: Vec::new(),
            border: Vec::new(),
        };
        let mut todo = Vec::new();
        for start in 0..mask.len() {
            if parts.label[start] != 0 || mask[start] <= level {
                continue;
            }
            let number = parts.mass.len() as u32 + 1;
            let (mut mass, mut peak, mut border) = (0f32, 0f32, 0);
            parts.label[start] = number;
            todo.push(start);
            while let Some(i) = todo.pop() {
                let (x, y) = (i % w, i / w);
                mass += mask[i];
                peak = peak.max(mask[i]);
                border += usize::from(x == 0 || y == 0 || x + 1 == w || y + 1 == h);
                for ny in y.saturating_sub(1)..(y + 2).min(h) {
                    for nx in x.saturating_sub(1)..(x + 2).min(w) {
                        let n = ny * w + nx;
                        if parts.label[n] == 0 && mask[n] > level {
                            parts.label[n] = number;
                            todo.push(n);
                        }
                    }
                }
            }
            parts.mass.push(mass);
            parts.peak.push(peak);
            parts.border.push(border);
        }
        parts
    }
}
