//! Alpha matting: how much of every pixel along an outline belongs to the subject.
//!
//! The closed-form method (Levin, Lischinski, Weiss 2008): inside a small enough window the
//! colours of a picture lie near a line between one colour of the subject and one of the
//! background, so alpha there is a linear function of colour. Asking that of every 3 × 3
//! window at once gives a sparse linear system. It is solved only where alpha is unknown —
//! a band along the outline — which keeps it fast.

/// Interleaved colour, 0..=1, the fourth value unused: four lanes keep the loops simple.
pub(super) type Colour = [f32; 4];

/// One 3 × 3 window: the picture's mean colour in it, and the inverse of the colours'
/// covariance (symmetric: xx, xy, xz, yy, yz, zz).
struct Window {
    /// Index of the window's first pixel.
    at: u32,
    mean: Colour,
    inv: [f32; 6],
}

const N: f32 = 9.0;

/// How far colours may stray from the line. Larger is smoother, smaller follows the
/// picture's grain.
const EPSILON: f32 = 1e-3;

/// Solve for alpha in the pixels where `unknown` is set; `alpha` holds the known values and,
/// for the unknown ones, the starting guess. `target` and `weight` pull an unknown pixel
/// towards what is believed of it already.
pub(super) fn alpha_in_band(
    colour: &[Colour],
    (w, h): (usize, usize),
    unknown: &[bool],
    target: &[f32],
    weight: &[f32],
    alpha: &mut [f32],
    rounds: usize,
) {
    if w < 3 || h < 3 {
        return;
    }
    let windows = windows_over(colour, (w, h), unknown);
    let band: Vec<u32> = (0..w * h)
        .filter(|&i| unknown[i])
        .map(|i| i as u32)
        .collect();
    if windows.is_empty() || band.is_empty() {
        return;
    }

    // Conjugate gradients on the unknown pixels, preconditioned by the diagonal.
    let mut product = vec![0f32; w * h];
    laplacian(&windows, colour, w, alpha, &mut product);
    let mut diagonal = vec![0f32; w * h];
    laplacian_diagonal(&windows, colour, w, &mut diagonal);
    let mut residual = vec![0f32; w * h];
    let mut direction = vec![0f32; w * h];
    let mut energy = 0f64;
    for &i in &band {
        let i = i as usize;
        residual[i] = weight[i] * (target[i] - alpha[i]) - product[i];
        diagonal[i] = 1.0 / (diagonal[i] + weight[i] + 1e-6);
        direction[i] = diagonal[i] * residual[i];
        energy += f64::from(residual[i]) * f64::from(direction[i]);
    }
    let enough = energy * 1e-6;
    for _ in 0..rounds {
        if energy <= enough || energy <= f64::MIN_POSITIVE {
            break;
        }
        laplacian(&windows, colour, w, &direction, &mut product);
        let mut along = 0f64;
        for &i in &band {
            let i = i as usize;
            product[i] += weight[i] * direction[i];
            along += f64::from(product[i]) * f64::from(direction[i]);
        }
        if along <= 0.0 {
            break;
        }
        let step = (energy / along) as f32;
        let mut next = 0f64;
        for &i in &band {
            let i = i as usize;
            alpha[i] += step * direction[i];
            residual[i] -= step * product[i];
            next += f64::from(residual[i]) * f64::from(residual[i] * diagonal[i]);
        }
        let keep = (next / energy) as f32;
        for &i in &band {
            let i = i as usize;
            direction[i] = residual[i] * diagonal[i] + keep * direction[i];
        }
        energy = next;
    }
    for &i in &band {
        let a = &mut alpha[i as usize];
        *a = if a.is_finite() {
            a.clamp(0.0, 1.0)
        } else {
            target[i as usize]
        };
    }
}

/// Every window that holds an unknown pixel.
fn windows_over(colour: &[Colour], (w, h): (usize, usize), unknown: &[bool]) -> Vec<Window> {
    let mut out = Vec::new();
    for y in 0..h - 2 {
        for x in 0..w - 2 {
            let at = y * w + x;
            if !(0..3).any(|r| unknown[at + r * w..][..3].iter().any(|&u| u)) {
                continue;
            }
            let mut sum = [0f32; 3];
            let mut square = [0f32; 6];
            for r in 0..3 {
                for c in &colour[at + r * w..][..3] {
                    for k in 0..3 {
                        sum[k] += c[k];
                    }
                    square[0] += c[0] * c[0];
                    square[1] += c[0] * c[1];
                    square[2] += c[0] * c[2];
                    square[3] += c[1] * c[1];
                    square[4] += c[1] * c[2];
                    square[5] += c[2] * c[2];
                }
            }
            let mean = sum.map(|s| s / N);
            let e = EPSILON / N;
            out.push(Window {
                at: at as u32,
                mean: [mean[0], mean[1], mean[2], 0.0],
                inv: invert([
                    square[0] / N - mean[0] * mean[0] + e,
                    square[1] / N - mean[0] * mean[1],
                    square[2] / N - mean[0] * mean[2],
                    square[3] / N - mean[1] * mean[1] + e,
                    square[4] / N - mean[1] * mean[2],
                    square[5] / N - mean[2] * mean[2] + e,
                ]),
            });
        }
    }
    out
}

/// Inverse of a symmetric, positive 3 × 3 matrix.
pub(super) fn invert([xx, xy, xz, yy, yz, zz]: [f32; 6]) -> [f32; 6] {
    let (a, b, c) = (yy * zz - yz * yz, xz * yz - xy * zz, xy * yz - xz * yy);
    let det = xx * a + xy * b + xz * c;
    let k = if det > 0.0 { 1.0 / det } else { 0.0 };
    [
        a * k,
        b * k,
        c * k,
        (xx * zz - xz * xz) * k,
        (xy * xz - xx * yz) * k,
        (xx * yy - xy * xy) * k,
    ]
}

fn times(m: &[f32; 6], v: [f32; 3]) -> [f32; 3] {
    [
        m[0] * v[0] + m[1] * v[1] + m[2] * v[2],
        m[1] * v[0] + m[3] * v[1] + m[4] * v[2],
        m[2] * v[0] + m[4] * v[1] + m[5] * v[2],
    ]
}

/// `out` = the matting Laplacian times `p`: over every window, how far `p` is from a linear
/// function of colour.
fn laplacian(windows: &[Window], colour: &[Colour], w: usize, p: &[f32], out: &mut [f32]) {
    out.fill(0.0);
    for win in windows {
        let at = win.at as usize;
        let mut sum = 0f32;
        let mut cross = [0f32; 3];
        for r in 0..3 {
            let row = at + r * w;
            for (c, &v) in colour[row..row + 3].iter().zip(&p[row..row + 3]) {
                sum += v;
                for k in 0..3 {
                    cross[k] += (c[k] - win.mean[k]) * v;
                }
            }
        }
        let slope = times(&win.inv, cross).map(|v| v / N);
        let mean = sum / N;
        for r in 0..3 {
            let row = at + r * w;
            for ((c, &v), o) in colour[row..row + 3]
                .iter()
                .zip(&p[row..row + 3])
                .zip(&mut out[row..row + 3])
            {
                let line = (c[0] - win.mean[0]) * slope[0]
                    + (c[1] - win.mean[1]) * slope[1]
                    + (c[2] - win.mean[2]) * slope[2];
                *o += v - mean - line;
            }
        }
    }
}

fn laplacian_diagonal(windows: &[Window], colour: &[Colour], w: usize, out: &mut [f32]) {
    for win in windows {
        let at = win.at as usize;
        for r in 0..3 {
            let row = at + r * w;
            for (c, o) in colour[row..row + 3].iter().zip(&mut out[row..row + 3]) {
                let d = [c[0] - win.mean[0], c[1] - win.mean[1], c[2] - win.mean[2]];
                let m = times(&win.inv, d);
                *o += 1.0 - (1.0 + d[0] * m[0] + d[1] * m[1] + d[2] * m[2]) / N;
            }
        }
    }
}
