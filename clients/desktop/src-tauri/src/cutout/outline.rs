//! The white border of a die-cut sticker.

use super::bounds;
use super::filter::distance_to;

/// Alpha from which a pixel belongs to what is outlined.
const SOLID: u8 = 128;
/// Width of the border, as a share of the longer side of what is outlined, and the least in
/// pixels.
const WIDTH: f32 = 0.02;
const LEAST: f32 = 1.5;

/// The visible part of a cut-out (`w` × `h` pixels, not premultiplied) on its border: larger
/// by the border on every side. `None` if nothing is visible. Returns pixels, width, height.
pub(super) fn drawn(rgba: &[u8], w: usize, h: usize) -> Option<(Vec<u8>, usize, usize)> {
    let alpha: Vec<u8> = rgba.chunks_exact(4).map(|p| p[3]).collect();
    let (x, y, bw, bh) = bounds(&alpha, w, h, 4)?;
    let width = (bw.max(bh) as f32 * WIDTH).max(LEAST);
    let pad = width.ceil() as usize;
    let (ow, oh) = (bw + 2 * pad, bh + 2 * pad);
    let mut out = vec![0u8; ow * oh * 4];
    for row in 0..bh {
        let from = ((y + row) * w + x) * 4;
        let to = ((pad + row) * ow + pad) * 4;
        out[to..to + bw * 4].copy_from_slice(&rgba[from..from + bw * 4]);
    }
    let solid: Vec<bool> = out.chunks_exact(4).map(|p| p[3] >= SOLID).collect();
    for (p, far) in out.chunks_exact_mut(4).zip(distance_to(&solid, (ow, oh))) {
        // The picture over white, both with soft edges.
        let own = f32::from(p[3]) / 255.0;
        let white = (width + 0.5 - far).clamp(0.0, 1.0) * (1.0 - own);
        let both = own + white;
        if both > 0.0 {
            for c in &mut p[..3] {
                *c = ((f32::from(*c) * own + 255.0 * white) / both).round() as u8;
            }
            p[3] = (both * 255.0).round() as u8;
        }
    }
    Some((out, ow, oh))
}
