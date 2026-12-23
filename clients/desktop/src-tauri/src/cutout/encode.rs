//! Packing a finished cut-out into a small WebP picture.

use super::scale::{fit, resample};
use super::{bounds, check_picture, CutError, MAX_STICKER_SIDE};

/// A finished sticker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sticker {
    /// The file: one lossy WebP picture with transparency.
    pub webp: Vec<u8>,
    /// Its width in pixels, at most [`MAX_STICKER_SIDE`].
    pub w: u32,
    /// Its height in pixels, at most [`MAX_STICKER_SIDE`].
    pub h: u32,
}

impl Sticker {
    fn new(webp: Vec<u8>, (w, h): (usize, usize)) -> Self {
        Sticker {
            webp,
            w: w as u32,
            h: h as u32,
        }
    }
}

/// Alpha below this is invisible; it does not count when the picture is trimmed.
const VISIBLE: u8 = 4;

/// Sizes tried for the longer side, largest first.
const SIDES: [usize; 7] = [MAX_STICKER_SIDE as usize, 448, 384, 320, 256, 192, 128];
/// The quality nobody can tell from a higher one at the size a chat shows.
const BEST: u8 = 90;
/// Below this a photo visibly falls apart: a smaller picture looks better than that.
const WORST: u8 = 40;
/// At the smallest size there is nothing left to trade but quality.
const LAST_RESORT: u8 = 5;
/// How exactly the transparency is kept. All of it if there is room; it can take more bytes
/// than the picture, though, and with a handful of steps between clear and solid an edge a
/// pixel or two wide looks the same.
const ALPHA_EXACT: u8 = 100;
const ALPHA_ROUGH: u8 = 25;

/// Pack a cut-out (`w` × `h` pixels, not premultiplied) into at most `max_bytes`: cut to
/// its visible part, its longer side scaled down to at most [`MAX_STICKER_SIDE`] (never
/// up), and encoded with the highest quality that fits. Quality gives way first, down to
/// where a photo would visibly suffer, then size.
pub fn encode_sticker(rgba: &[u8], w: u32, h: u32, max_bytes: usize) -> Result<Sticker, CutError> {
    let (w, h) = check_picture(rgba, w, h)?;
    let alpha: Vec<u8> = rgba.chunks_exact(4).map(|p| p[3]).collect();
    let (x, y, tw, th) = bounds(&alpha, w, h, VISIBLE).ok_or(CutError::Empty)?;
    // Colour times alpha, so that the colour of transparent pixels cannot reach the edge
    // when pixels are averaged.
    let mut part = Vec::with_capacity(tw * th * 4);
    for row in rgba.chunks_exact(w * 4).skip(y).take(th) {
        for p in row[x * 4..(x + tw) * 4].chunks_exact(4) {
            let a = f32::from(p[3]) / 255.0;
            part.extend([
                f32::from(p[0]) * a,
                f32::from(p[1]) * a,
                f32::from(p[2]) * a,
                a,
            ]);
        }
    }
    let mut size = (0, 0);
    let mut pixels = Vec::new();
    for side in SIDES {
        if fit(tw, th, side) == size {
            continue; // No larger than this side to begin with.
        }
        size = fit(tw, th, side);
        pixels = straight(&resample::<4>(&part, (tw, th), size), size);
        if let Some(webp) = best_quality(&pixels, size, max_bytes, WORST)? {
            return Ok(Sticker::new(webp, size));
        }
    }
    match best_quality(&pixels, size, max_bytes, LAST_RESORT)? {
        Some(webp) => Ok(Sticker::new(webp, size)),
        None => Err(CutError::TooLarge),
    }
}

/// The encoding of (nearly) the highest quality from `floor` to [`BEST`] that fits, if one
/// does. Every try costs a full encoding, so the search aims instead of halving.
fn best_quality(
    rgba: &[u8],
    size: (usize, usize),
    max_bytes: usize,
    floor: u8,
) -> Result<Option<Vec<u8>>, CutError> {
    let top = webp::encode(rgba, size, BEST, ALPHA_EXACT)?;
    if top.len() <= max_bytes {
        return Ok(Some(top));
    }
    let top = webp::encode(rgba, size, BEST, ALPHA_ROUGH)?;
    if top.len() <= max_bytes {
        return Ok(Some(top));
    }
    // What the qualities below `BEST` usually save, of a picture's size: (quality, share).
    const USUAL: [(f32, f32); 6] = [
        (90.0, 1.0),
        (80.0, 0.68),
        (70.0, 0.55),
        (50.0, 0.41),
        (25.0, 0.28),
        (5.0, 0.15),
    ];
    let wanted = max_bytes as f32 / top.len() as f32;
    let usual = |share: f32| -> f32 {
        let pair = USUAL.windows(2).find(|p| share >= p[1].1);
        pair.map_or(0.0, |p| {
            let along = (share - p[1].1) / (p[0].1 - p[1].1);
            p[1].0 + along * (p[0].0 - p[1].0)
        })
    };
    if floor > LAST_RESORT && usual(wanted * 1.3) < f32::from(floor) {
        return Ok(None); // Not even close: a smaller picture is what helps.
    }
    let mut best: Option<Vec<u8>> = None;
    // `fits` is the highest quality known to fit, less one until there is one; `above` the
    // lowest known not to.
    let (mut fits, mut above) = (floor - 1, BEST);
    // How this picture differs from the usual one.
    let mut bias = 1.0;
    for _ in 0..12 {
        if above - fits <= 1 {
            break;
        }
        let aim = usual(wanted * 0.97 / bias) as u8;
        let quality = aim.clamp(fits + 1, above - 1);
        let data = webp::encode(rgba, size, quality, ALPHA_ROUGH)?;
        let share = data.len() as f32 / top.len() as f32;
        if data.len() <= max_bytes {
            let close = data.len() as f32 > max_bytes as f32 * 0.93 || above - quality <= 3;
            (best, fits) = (Some(data), quality);
            if close {
                break;
            }
        } else {
            above = quality;
        }
        let expected = USUAL
            .windows(2)
            .find(|p| f32::from(quality) >= p[1].0)
            .map_or(1.0, |p| {
                let along = (f32::from(quality) - p[1].0) / (p[0].0 - p[1].0);
                p[1].1 + along * (p[0].1 - p[1].1)
            });
        bias = share / expected;
    }
    if best.is_none() && above > floor {
        // Aimed too high all along: a picture whose size hardly depends on the quality.
        let data = webp::encode(rgba, size, floor, ALPHA_ROUGH)?;
        best = (data.len() <= max_bytes).then_some(data);
    }
    Ok(best)
}

/// Back to straight alpha and bytes. Pixels that are transparent, or nearly, take their
/// colour from the picture around them: the encoder works in blocks and at half the
/// resolution for colour, and a jump in colour under the outline would show as ringing on
/// the visible side of it.
fn straight(premultiplied: &[f32], (w, h): (usize, usize)) -> Vec<u8> {
    let around = spread(premultiplied, w, h);
    let mut out = Vec::with_capacity(w * h * 4);
    for (p, f) in premultiplied.chunks_exact(4).zip(around.chunks_exact(3)) {
        let a = p[3].clamp(0.0, 1.0);
        // From a quarter opaque on, a pixel's own colour is certain enough to stand alone.
        let own = (a * 4.0).min(1.0);
        for c in 0..3 {
            let colour = if a > 1.0 / 512.0 { p[c] / a } else { f[c] };
            let v = colour * own + f[c] * (1.0 - own);
            out.push(v.round().clamp(0.0, 255.0) as u8);
        }
        out.push((a * 255.0).round() as u8);
    }
    out
}

/// A colour for every pixel, visible or not: averages over ever larger squares, each
/// filling only what the finer ones left empty.
fn spread(premultiplied: &[f32], w: usize, h: usize) -> Vec<f32> {
    // Coarser and coarser: every level is half the size of the one before.
    let mut levels = vec![(premultiplied.to_vec(), w, h)];
    while let Some((fine, w, h)) = levels.last().filter(|(_, w, h)| *w > 1 || *h > 1) {
        let (hw, hh) = (w.div_ceil(2), h.div_ceil(2));
        let mut half = vec![0f32; hw * hh * 4];
        for y in 0..*h {
            for x in 0..*w {
                let from = &fine[(y * w + x) * 4..][..4];
                let to = &mut half[(y / 2 * hw + x / 2) * 4..][..4];
                for c in 0..4 {
                    to[c] += from[c];
                }
            }
        }
        // A sum, but never more than one opaque pixel's worth: full is full.
        for p in half.chunks_exact_mut(4) {
            if p[3] > 1.0 {
                let k = 1.0 / p[3];
                p.iter_mut().for_each(|v| *v *= k);
            }
        }
        levels.push((half, hw, hh));
    }
    // And back: what a level does not know comes from the one above it.
    let mut above: Option<(Vec<f32>, usize)> = None;
    for (level, w, _) in levels.into_iter().rev() {
        let mut colours = Vec::with_capacity(level.len() / 4 * 3);
        for (i, p) in level.chunks_exact(4).enumerate() {
            let a = p[3].min(1.0);
            let from = above.as_ref().map(|(coarse, cw)| {
                let at = (i / w / 2 * cw + i % w / 2) * 3;
                [coarse[at], coarse[at + 1], coarse[at + 2]]
            });
            for c in 0..3 {
                let missing = from.map_or(0.0, |f| f[c]);
                colours.push(p[c] + missing * (1.0 - a));
            }
        }
        above = Some((colours, w));
    }
    above.map(|(colours, _)| colours).unwrap_or_default()
}

/// The one place that talks to libwebp.
mod webp {
    use super::CutError;
    use libwebp_sys as sys;

    /// Frees what libwebp allocated, on every way out.
    struct Picture(sys::WebPPicture);
    impl Drop for Picture {
        fn drop(&mut self) {
            // SAFETY: initialised by `WebPPicture::new`; freeing one without pixels is allowed.
            unsafe { sys::WebPPictureFree(&mut self.0) }
        }
    }

    /// Where the encoder writes. An ordinary `Vec`, so nothing of libwebp's outlives a call.
    unsafe extern "C" fn write(
        data: *const u8,
        len: usize,
        picture: *const sys::WebPPicture,
    ) -> std::ffi::c_int {
        if len > 0 {
            // SAFETY: `encode` below points `custom_ptr` at a `Vec` that lives through the
            // whole call and that nothing else touches meanwhile; libwebp hands over `len`
            // readable bytes, and calls this from the thread that called it.
            unsafe {
                let out = &mut *(*picture).custom_ptr.cast::<Vec<u8>>();
                out.extend_from_slice(std::slice::from_raw_parts(data, len));
            }
        }
        1
    }

    pub(super) fn encode(
        rgba: &[u8],
        (w, h): (usize, usize),
        quality: u8,
        alpha_quality: u8,
    ) -> Result<Vec<u8>, CutError> {
        if w == 0 || h == 0 || w > 16383 || h > 16383 || rgba.len() != w * h * 4 {
            return Err(CutError::BadPicture);
        }
        let mut config = sys::WebPConfig::new().map_err(|()| CutError::Internal)?;
        config.quality = f32::from(quality);
        config.method = 4;
        // Colour is stored at half the resolution. This way of halving it keeps thin and
        // saturated edges, which cut-outs and drawings are full of.
        config.use_sharp_yuv = 1;
        config.alpha_quality = i32::from(alpha_quality);
        config.alpha_filtering = 2;
        // The colours under transparent pixels were chosen by `straight`.
        config.exact = 1;

        let mut picture = Picture(sys::WebPPicture::new().map_err(|()| CutError::Internal)?);
        picture.0.use_argb = 1;
        picture.0.width = w as i32;
        picture.0.height = h as i32;
        // SAFETY: `rgba` holds `h` rows of `w * 4` bytes, checked above; libwebp copies them.
        if unsafe { sys::WebPPictureImportRGBA(&mut picture.0, rgba.as_ptr(), w as i32 * 4) } == 0 {
            return Err(CutError::Internal);
        }
        let mut out: Vec<u8> = Vec::new();
        picture.0.writer = Some(write);
        picture.0.custom_ptr = (&raw mut out).cast();
        // SAFETY: both structures were initialised by libwebp's own functions, and `out`
        // outlives the call.
        let done = unsafe { sys::WebPEncode(&config, &mut picture.0) };
        drop(picture);
        if done == 0 {
            return Err(CutError::Internal);
        }
        Ok(out)
    }
}
