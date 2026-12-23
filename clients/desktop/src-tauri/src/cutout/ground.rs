//! Pictures on a plain ground: a drawing on paper, a logo on white, a thing on a table top.
//!
//! There the network misses what is thin — a stalk, a whisker, the leg of a chair — while
//! the picture itself could not be clearer: whatever is not the ground belongs to the
//! subject. So the ground is measured along the picture's border, and where it is plain,
//! everything that clearly differs from it and hangs together with the subject is added, and
//! what the network took of the ground along the outline is given back.

use super::filter::{box_mean, distance_to};
use super::shapes::Parts;
use super::solve::Colour;

/// How far a colour may be from the ground and still be ground, and how far something must
/// be to be surely something else. Between them lie shadows, blur and noise.
const SAME: f32 = 0.05;
const OTHER: f32 = 0.22;
/// Noise up to which a ground is a page or a drawn colour, not a photographed one.
const CLEAN: f32 = 0.02;
/// Half the width, as a share of the longer side, up to which a thing is thin.
const THIN: f32 = 0.025;
/// What may be ground seen through the subject's edge, and where it stops being likely.
const ALIKE: f32 = 0.10;
const CLOSE: f32 = 0.14;
/// So much of the border must be ground, the rest is where the subject leaves the picture.
const BORDER_SHARE: f32 = 0.6;

/// The ground's colour, as a smooth function of the place in the picture: light falls off
/// towards a corner, walls are never lit evenly.
pub(super) struct Ground {
    /// By channel, the weights of `terms`.
    weights: [[f32; 6]; 3],
    /// How far a pixel of this ground may be from its colour: little on a white page, more
    /// on a noisy photo of a wall.
    noise: f32,
}

/// `x` and `y` run from 0 to 1 over the whole picture.
fn terms(x: f32, y: f32) -> [f32; 6] {
    [1.0, x, y, x * x, x * y, y * y]
}

fn apart(a: [f32; 3], b: &Colour) -> f32 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

impl Ground {
    /// The ground of a whole picture, if it has a plain one.
    pub(super) fn of(colour: &[Colour], (w, h): (usize, usize)) -> Option<Ground> {
        let depth = (w.min(h) / 50).max(1);
        let border: Vec<(f32, f32, &Colour)> = colour
            .iter()
            .enumerate()
            .filter_map(|(i, c)| {
                let (x, y) = (i % w, i / w);
                let near = x.min(y).min(w - 1 - x).min(h - 1 - y);
                let at = |v: usize, n: usize| (v as f32 + 0.5) / n as f32;
                (near < depth).then_some((at(x, w), at(y, h), c))
            })
            .collect();
        // Begin with the middle value of each channel, then fit to what is close, twice, each
        // time stricter: a subject that leaves the picture must not bend the fit.
        let middle: [f32; 3] = std::array::from_fn(|k| {
            let mut v: Vec<f32> = border.iter().map(|(_, _, c)| c[k]).collect();
            let half = v.len() / 2;
            *v.select_nth_unstable_by(half, f32::total_cmp).1
        });
        let mut ground = Ground {
            weights: middle.map(|m| [m, 0.0, 0.0, 0.0, 0.0, 0.0]),
            noise: SAME,
        };
        for reach in [0.16, 0.08] {
            ground = ground.fitted(&border, reach)?;
        }
        let mut off: Vec<f32> = border
            .iter()
            .map(|(x, y, c)| apart(ground.at(*x, *y), c))
            .filter(|&off| off < SAME)
            .collect();
        if (off.len() as f32) < border.len() as f32 * BORDER_SHARE {
            return None;
        }
        let most = off.len() * 9 / 10;
        let most = *off.select_nth_unstable_by(most, f32::total_cmp).1;
        ground.noise = (most * 1.5).clamp(0.015, SAME);
        Some(ground)
    }

    fn at(&self, x: f32, y: f32) -> [f32; 3] {
        let t = terms(x, y);
        self.weights
            .map(|w| w.iter().zip(t).map(|(w, t)| w * t).sum())
    }

    /// Least squares over the samples within `reach` of the present ground.
    fn fitted(&self, samples: &[(f32, f32, &Colour)], reach: f32) -> Option<Ground> {
        let mut a = [[0f64; 9]; 6];
        let mut used = 0;
        for (x, y, c) in samples {
            if apart(self.at(*x, *y), c) > reach {
                continue;
            }
            used += 1;
            let t = terms(*x, *y);
            for i in 0..6 {
                for j in 0..6 {
                    a[i][j] += f64::from(t[i] * t[j]);
                }
                for k in 0..3 {
                    a[i][6 + k] += f64::from(t[i] * c[k]);
                }
            }
        }
        if (used as f32) < samples.len() as f32 * BORDER_SHARE {
            return None;
        }
        // A little towards nothing at all, so that a border on one side only stays solvable.
        for (i, row) in a.iter_mut().enumerate().skip(1) {
            row[i] += used as f64 * 1e-4;
        }
        for i in 0..6 {
            let best = (i..6).max_by(|&p, &q| a[p][i].abs().total_cmp(&a[q][i].abs()))?;
            a.swap(i, best);
            if a[i][i].abs() < 1e-9 {
                return None;
            }
            let pivot = a[i];
            for (j, row) in a.iter_mut().enumerate() {
                if j != i {
                    let k = row[i] / pivot[i];
                    row.iter_mut().zip(pivot).for_each(|(v, p)| *v -= k * p);
                }
            }
        }
        Some(Ground {
            weights: std::array::from_fn(|k| {
                std::array::from_fn(|i| (a[i][6 + k] / a[i][i]) as f32)
            }),
            noise: self.noise,
        })
    }

    /// Correct `map` by what is known of the ground. What is surely not ground and touches
    /// what `map` holds already is added; if it holds nothing, everything that is surely not
    /// ground. What is ground, and hangs together with the ground around, is taken out along
    /// the outline, `reach` pixels deep at most: inside a subject the same colour may well be
    /// its own. `place` is where in the whole picture this piece lies: `(x, y, w, h)` in
    /// shares of it.
    pub(super) fn correct(
        &self,
        map: &mut [f32],
        colour: &[Colour],
        size: (usize, usize),
        place: (f32, f32, f32, f32),
        reach: f32,
    ) {
        let (w, h) = size;
        let mut ground: Vec<[f32; 3]> = Vec::with_capacity(w * h);
        for i in 0..w * h {
            let x = place.0 + ((i % w) as f32 + 0.5) / w as f32 * place.2;
            let y = place.1 + ((i / w) as f32 + 0.5) / h as f32 * place.3;
            ground.push(self.at(x, y));
        }
        // Paper has stains and walls have shades: close to the subject, the ground is what
        // is there around it, not only what the border promises.
        let mut around = Vec::with_capacity(w * h * 4);
        for ((g, c), &p) in ground.iter().zip(colour).zip(map.iter()) {
            if p < 0.1 && apart(*g, c) < CLOSE {
                around.extend_from_slice(&[c[0] - g[0], c[1] - g[1], c[2] - g[2], 1.0]);
            } else {
                around.extend_from_slice(&[0.0; 4]);
            }
        }
        box_mean::<4>(&mut around, size, (reach * 1.5) as usize + 1);
        for (g, a) in ground.iter_mut().zip(around.chunks_exact(4)) {
            if a[3] > 0.02 {
                *g = std::array::from_fn(|k| g[k] + a[k] / a[3]);
            }
        }
        let mut differs = vec![0f32; w * h];
        let mut alike = vec![0f32; w * h];
        let mut far = vec![0f32; w * h];
        for (i, (g, c)) in ground.into_iter().zip(colour).enumerate() {
            far[i] = apart(g, c);
            differs[i] = f32::from(u8::from(far[i] > OTHER && !is_shadow(g, c)));
            alike[i] = f32::from(u8::from(far[i] < ALIKE));
        }

        let outside: Vec<bool> = map.iter().map(|&p| p < 0.5).collect();
        for (a, &d) in alike.iter_mut().zip(&distance_to(&outside, size)) {
            if d > reach {
                *a = 0.0;
            }
        }
        // Parts of it that lie outside, at least somewhere.
        let around = Parts::of(&alike, size, 0.5).that(|i| map[i] < 0.1);
        let empty = !map.iter().any(|&p| p > 0.5);
        let mut more = Parts::of(&differs, size, 0.5).that(|i| empty || map[i] > 0.5);
        if self.noise > CLEAN && !empty {
            // Not a page but a photo: what the network left out may be thin, or it had its
            // reasons — a reflection in water, the table's edge.
            let missed: Vec<f32> = more
                .iter()
                .zip(map.iter())
                .map(|(&m, &p)| f32::from(u8::from(m && p <= 0.5)))
                .collect();
            let not_missed: Vec<bool> = missed.iter().map(|&m| m == 0.0).collect();
            let depth = distance_to(&not_missed, size);
            // Nor what goes on where this piece ends: it would be cut off straight. A stalk
            // may leave the picture itself, a patch of light on the table may not.
            let ends = |i: usize| {
                let (x, y) = (i % w, i / w);
                (x == 0 && place.0 > 0.0)
                    || (y == 0 && place.1 > 0.0)
                    || (x + 1 == w && place.0 + place.2 < 0.999)
                    || (y + 1 == h && place.1 + place.3 < 0.999)
            };
            let thin = w.max(h) as f32 * THIN;
            let missed = Parts::of(&missed, size, 0.5);
            let thick = missed
                .that(|i| depth[i] > thin || ends(i) || missed.on_border(i) as f32 > thin * 2.0);
            more.iter_mut().zip(thick).for_each(|(m, t)| *m &= !t);
        }
        for (i, p) in map.iter_mut().enumerate() {
            if around[i] {
                *p = p.min(((far[i] - self.noise) / (CLOSE - self.noise)).clamp(0.0, 1.0));
            } else if more[i] {
                *p = 1.0;
            }
        }
    }
}

/// The ground itself, only darker: the same mixture of red, green and blue, down to under
/// half its light.
fn is_shadow(ground: [f32; 3], c: &Colour) -> bool {
    let light = ground[0] + ground[1] + ground[2];
    let share = (c[0] + c[1] + c[2]) / light.max(1e-3);
    (0.45..1.0).contains(&share) && apart(ground.map(|g| g * share), c) < 0.07
}
