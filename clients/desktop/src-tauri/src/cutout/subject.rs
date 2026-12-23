//! Finding what a picture is a picture of.

use super::ground::Ground;
use super::scale::{fit, resample, Pixels};
use super::solve::Colour;
use super::{bounds, check_picture, matte, net, shapes, CutError, MAX_INPUT_SIDE};

/// What [`find_subject`] or [`find_within`] proposes to keep.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subject {
    /// One value per pixel, row by row: 0 is background, 255 subject, between them the
    /// soft edge.
    pub alpha: Vec<u8>,
    /// Whether there is a clear subject at all. If not, [`find_subject`] leaves `alpha` all
    /// zero, for the user to cut by hand, and [`find_within`] answers with the drawn area.
    pub found: bool,
    /// The rectangle `(x, y, w, h)` around what `alpha` keeps; empty if that is nothing.
    pub bbox: (u32, u32, u32, u32),
}

impl Subject {
    fn none(w: usize, h: usize) -> Self {
        Subject {
            alpha: vec![0; w * h],
            found: false,
            bbox: (0, 0, 0, 0),
        }
    }
}

/// The outline is worked out on a copy of the subject's surroundings of at most this size:
/// more than a sticker will ever show.
const WORK_SIDE: usize = 640;
/// A picture smaller than this on either side has no subject to find.
const TINY: usize = 8;

/// What the network looks at.
const SQUARE: (usize, usize) = (net::SIDE, net::SIDE);

/// How deep into the subject a plain ground may be followed, in steps of the network.
const GROUND_REACH: f32 = 8.0;

/// A rectangle of the picture.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Region {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
}

/// Find the subject of a picture: `rgba` is `w` × `h` pixels, not premultiplied, its own
/// transparency ignored.
pub fn find_subject(rgba: &[u8], w: u32, h: u32) -> Result<Subject, CutError> {
    let picture = to_search(rgba, w, h)?;
    if picture.w < TINY || picture.h < TINY {
        return Ok(Subject::none(picture.w, picture.h));
    }
    let found = search(&picture);
    give_memory_back();
    found
}

/// Find what somebody drew a line around, roughly: `drawn` has a value for every pixel of the
/// picture, 128 and more inside the line. What is there is cut out to its own outline, never
/// beyond the line. If nothing in there stands out, `found` is false and `alpha` is the drawn
/// area itself.
pub fn find_within(rgba: &[u8], w: u32, h: u32, drawn: &[u8]) -> Result<Subject, CutError> {
    let picture = to_search(rgba, w, h)?;
    if drawn.len() != picture.w * picture.h {
        return Err(CutError::BadPicture);
    }
    let Some((x, y, dw, dh)) = bounds(drawn, picture.w, picture.h, 128) else {
        return Ok(Subject::none(picture.w, picture.h));
    };
    let found = search_within(&picture, drawn, Region { x, y, w: dw, h: dh });
    give_memory_back();
    found
}

fn to_search(rgba: &[u8], w: u32, h: u32) -> Result<Pixels<'_>, CutError> {
    if w > MAX_INPUT_SIDE || h > MAX_INPUT_SIDE {
        return Err(CutError::BadPicture);
    }
    let (w, h) = check_picture(rgba, w, h)?;
    Ok(Pixels::new(rgba, w, h))
}

/// The search takes some 200 MB for a second, in many pieces. glibc would keep most of them
/// for the program's next needs; other allocators hand them back by themselves.
fn give_memory_back() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: may be called at any time from any thread.
    unsafe {
        libc::malloc_trim(0);
    }
}

fn search(picture: &Pixels) -> Result<Subject, CutError> {
    let (w, h) = (picture.w, picture.h);
    let whole = Region { x: 0, y: 0, w, h };

    // A first look at everything …
    let model = net::model()?;
    let squeezed = picture.resampled(SQUARE);
    let mut first = net::look(&model, &squeezed)?;
    let ground = Ground::of(&colours(&squeezed), SQUARE);
    if let Some(ground) = &ground {
        let everything = (0.0, 0.0, 1.0, 1.0);
        ground.correct(
            &mut first,
            &colours(&squeezed),
            SQUARE,
            everything,
            GROUND_REACH,
        );
    }
    let Some(around) = shapes::surroundings(&first, net::SIDE).map(|part| in_picture(part, whole))
    else {
        return Ok(Subject::none(w, h));
    };

    // … and a second, closer one at what it found, in the mirror: what the network misses
    // one way round it often sees the other way round.
    let near = picture.part(around.x, around.y, around.w, around.h);
    let work = fit(around.w, around.h, WORK_SIDE);
    let closer = look_mirrored(&model, &near.resampled(SQUARE))?;
    drop(model);
    let closer = resample::<1>(&closer, SQUARE, work);
    let first = cut_map(&first, whole, around, work);
    // One step of the network, in pixels of the working copy, now and at the first look.
    let step = work.0.max(work.1) as f32 / net::SIDE as f32;
    let first_step = step * (w as f32 / around.w as f32).max(h as f32 / around.h as f32);
    let mut map = shapes::both(&first, &closer, work, (first_step - step).min(step * 4.0));

    let small = colours(&near.resampled(work));
    if let Some(ground) = &ground {
        let place = (
            around.x as f32 / w as f32,
            around.y as f32 / h as f32,
            around.w as f32 / w as f32,
            around.h as f32 / h as f32,
        );
        ground.correct(&mut map, &small, work, place, step * GROUND_REACH);
    }
    if !shapes::is_clear(&map) {
        return Ok(Subject::none(w, h));
    }
    let alpha = outlined(&small, &map, work, &near);
    Ok(subject(&alpha, around, w, h))
}

fn search_within(picture: &Pixels, drawn: &[u8], inside: Region) -> Result<Subject, CutError> {
    let (w, h) = (picture.w, picture.h);
    // The drawn area, and a little around it to tell what it was drawn around.
    let room = inside.w.max(inside.h) / 12 + 4;
    let (x, y) = (inside.x.saturating_sub(room), inside.y.saturating_sub(room));
    let around = Region {
        x,
        y,
        w: (inside.x + inside.w + room).min(w) - x,
        h: (inside.y + inside.h + room).min(h) - y,
    };
    let area: Vec<f32> = drawn
        .chunks_exact(w)
        .skip(around.y)
        .take(around.h)
        .flat_map(|row| &row[around.x..around.x + around.w])
        .map(|&d| f32::from(u8::from(d >= 128)))
        .collect();
    let size = (around.w, around.h);
    let near = picture.part(around.x, around.y, around.w, around.h);
    let work = fit(around.w, around.h, WORK_SIDE);

    // The network looks for what stands out. So everything outside the line is painted over
    // with the colour just outside it, and what is left to stand out is what was meant.
    let mut squeezed = near.resampled(SQUARE);
    let mask = resample::<1>(&area, size, SQUARE);
    shapes::paint_over_outside(&mut squeezed, &mask, SQUARE);
    let model = net::model()?;
    let one = net::look(&model, &squeezed)?;
    let other = look_mirrored(&model, &squeezed)?;
    drop(model);
    let map = shapes::both(&one, &other, SQUARE, 0.0);
    let mut map = resample::<1>(&map, SQUARE, work);
    let area = resample::<1>(&area, size, work);
    for (p, a) in map.iter_mut().zip(&area) {
        *p = p.min(*a);
    }

    let small = colours(&near.resampled(work));
    let seen = map.iter().filter(|&&p| p > 0.5).count() as f32;
    let meant = area.iter().filter(|&&a| a > 0.5).count() as f32;
    if seen > meant * 0.12 && shapes::is_clear(&map) {
        let mut alpha = outlined(&small, &map, work, &near);
        // The outline is looked for on both sides of the line; what is kept ends at it.
        let rows = drawn.chunks_exact(w).skip(around.y);
        for (line, row) in alpha.chunks_exact_mut(around.w).zip(rows) {
            for (a, &d) in line.iter_mut().zip(&row[around.x..]) {
                if d < 128 {
                    *a = 0.0;
                }
            }
        }
        let cut = subject(&alpha, around, w, h);
        if cut.found {
            return Ok(cut);
        }
    }
    let alpha: Vec<u8> = drawn.iter().map(|&d| u8::from(d >= 128) * 255).collect();
    let Region { x, y, w, h } = inside;
    Ok(Subject {
        alpha,
        found: false,
        bbox: (x as u32, y as u32, w as u32, h as u32),
    })
}

fn look_mirrored(model: &rten::Model, squeezed: &[f32]) -> Result<Vec<f32>, CutError> {
    let map = net::look(model, &mirror::<4>(squeezed, net::SIDE))?;
    Ok(mirror::<1>(&map, net::SIDE))
}

/// Alpha for all of `near` from the network's `map` of its working copy `small`.
fn outlined(small: &[Colour], map: &[f32], work: (usize, usize), near: &Pixels) -> Vec<f32> {
    let mut alpha = matte::refine(small, map, work);
    shapes::tidy(&mut alpha, work);
    matte::enlarge(small, &alpha, work, near)
}

/// `alpha` of one region as the answer for the whole picture of `w` × `h`.
fn subject(alpha: &[f32], region: Region, w: usize, h: usize) -> Subject {
    let mut out = vec![0u8; w * h];
    for (row, line) in alpha.chunks_exact(region.w).enumerate() {
        let at = (region.y + row) * w + region.x;
        for (o, &a) in out[at..at + region.w].iter_mut().zip(line) {
            *o = (a * 255.0).round() as u8;
        }
    }
    if bounds(&out, w, h, 128).is_none() {
        return Subject::none(w, h);
    }
    let (x, y, bw, bh) = bounds(&out, w, h, 1).unwrap_or((0, 0, w, h));
    Subject {
        alpha: out,
        found: true,
        bbox: (x as u32, y as u32, bw as u32, bh as u32),
    }
}

/// A part of the network's square, `(x0, y0, x1, y1)` in shares of its side, as pixels.
fn in_picture((x0, y0, x1, y1): (f32, f32, f32, f32), whole: Region) -> Region {
    let along = |from: f32, to: f32, len: usize| {
        let a = ((from * len as f32).floor().max(0.0) as usize).min(len - 1);
        let b = ((to * len as f32).ceil() as usize).clamp(a + 1, len);
        // Never so little that there is nothing to look at.
        let short = TINY.min(len).saturating_sub(b - a);
        let a = a.saturating_sub(short);
        (a, (b + short).min(len) - a)
    };
    let (x, w) = along(x0, x1, whole.w);
    let (y, h) = along(y0, y1, whole.h);
    Region { x, y, w, h }
}

/// Every row back to front.
fn mirror<const C: usize>(picture: &[f32], w: usize) -> Vec<f32> {
    picture
        .chunks_exact(w * C)
        .flat_map(|row| row.chunks_exact(C).rev().flatten().copied())
        .collect()
}

fn colours(rgba: &[f32]) -> Vec<Colour> {
    rgba.chunks_exact(4)
        .map(|p| [p[0], p[1], p[2], 0.0])
        .collect()
}

/// The part of the network's first answer that covers `part`, at size `to`.
fn cut_map(map: &[f32], whole: Region, part: Region, to: (usize, usize)) -> Vec<f32> {
    let side = net::SIDE as f32;
    let (kx, ky) = (
        part.w as f32 / to.0 as f32 / whole.w as f32 * side,
        part.h as f32 / to.1 as f32 / whole.h as f32 * side,
    );
    let (ox, oy) = (
        part.x as f32 / whole.w as f32 * side,
        part.y as f32 / whole.h as f32 * side,
    );
    let last = side - 1.0;
    let mut out = Vec::with_capacity(to.0 * to.1);
    for y in 0..to.1 {
        let v = (oy + (y as f32 + 0.5) * ky - 0.5).clamp(0.0, last);
        let (y0, fy) = (v as usize, v.fract());
        let y1 = (y0 + 1).min(net::SIDE - 1);
        for x in 0..to.0 {
            let u = (ox + (x as f32 + 0.5) * kx - 0.5).clamp(0.0, last);
            let (x0, fx) = (u as usize, u.fract());
            let x1 = (x0 + 1).min(net::SIDE - 1);
            let at = |x: usize, y: usize| map[y * net::SIDE + x];
            let top = at(x0, y0) + (at(x1, y0) - at(x0, y0)) * fx;
            let bottom = at(x0, y1) + (at(x1, y1) - at(x0, y1)) * fx;
            out.push(top + (bottom - top) * fy);
        }
    }
    out
}
