//! Making a sticker out of a picture: finding its subject, and packing the result.
//!
//! Everything here runs on the device. The functions are pure — pixels in, pixels or bytes
//! out; no files, no network, no state a caller could notice — and may be called from any
//! thread. They are slow by the standards of a UI thread (a second is normal), so callers
//! put them on a blocking worker.
//!
//! - [`find_subject`] proposes what to keep of a picture, as an alpha channel;
//!   [`find_within`] does the same for what somebody drew a line around.
//! - [`make_sticker`] turns the picture and the finished mask into a sticker: clean edges, a
//!   white border if wanted, and [`encode_sticker`], which packs it into a small WebP file.
//! - [`check_sticker`] decides whether bytes received from somebody else are such a
//!   picture, before anything stores or shows them.

mod check;
mod edges;
mod encode;
mod filter;
mod ground;
mod matte;
mod net;
mod outline;
#[cfg(test)]
mod outline_tests;
mod scale;
mod shapes;
mod solve;
mod subject;
#[cfg(test)]
mod subject_tests;
#[cfg(test)]
mod tests;

pub use check::check_sticker;
pub use encode::{encode_sticker, Sticker};
pub use subject::{find_subject, find_within};

/// Longest side of a finished sticker, in pixels.
pub const MAX_STICKER_SIDE: u32 = 512;

/// More bytes than this are never a sticker, whatever they contain. What a message can
/// carry is less; that limit belongs to the sender and is passed to [`encode_sticker`].
pub const MAX_STICKER_BYTES: usize = 64 * 1024;

/// Longest side of a picture handed to [`find_subject`]. The page scales to 1280 px first;
/// anything beyond this bound is a mistake, not a picture.
pub const MAX_INPUT_SIDE: u32 = 2048;

/// The same for a finished cut-out, which may have a border around it.
const MAX_DRAWN_SIDE: u32 = MAX_INPUT_SIDE + 128;

/// Why a picture could not be worked on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CutError {
    /// No pixels, a side that is too long, or a buffer that does not match its size.
    BadPicture,
    /// Nothing in the picture is visible: there is no sticker to make.
    Empty,
    /// The picture could not be made small enough for the limit that was given.
    TooLarge,
    /// The network or the encoder failed; the picture is not to blame.
    Internal,
}

impl std::fmt::Display for CutError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            CutError::BadPicture => "that is not a picture Sona can cut",
            CutError::Empty => "there is nothing left in the picture",
            CutError::TooLarge => "the sticker does not fit into a message",
            CutError::Internal => "the picture could not be processed",
        })
    }
}

impl std::error::Error for CutError {}

/// From a finished cut to a sticker, all of it: `rgba` is the picture (`w` × `h`, not
/// premultiplied) with the mask as its alpha. The old background's colour is taken out of
/// the soft edge, a white border is drawn around it if `outline` is set, and the result is
/// packed as [`encode_sticker`] does. The picture's own colours should still be there under
/// the transparent pixels: they tell the edge from the background.
pub fn make_sticker(
    mut rgba: Vec<u8>,
    w: u32,
    h: u32,
    outline: bool,
    max_bytes: usize,
) -> Result<Sticker, CutError> {
    clean_edges(&mut rgba, w, h)?;
    if !outline {
        return encode_sticker(&rgba, w, h, max_bytes);
    }
    let bordered = outline::drawn(&rgba, w as usize, h as usize);
    drop(rgba);
    let (rgba, w, h) = bordered.ok_or(CutError::Empty)?;
    encode_sticker(&rgba, w as u32, h as u32, max_bytes)
}

/// Take the old background's colour out of the soft edge of a cut-out: the first step of
/// [`make_sticker`]. Only partly transparent pixels change. To be called before anything is
/// drawn behind the cut-out.
pub fn clean_edges(rgba: &mut [u8], w: u32, h: u32) -> Result<(), CutError> {
    let (w, h) = check_picture(rgba, w, h)?;
    edges::clean(rgba, w, h);
    Ok(())
}

/// `rgba` holds exactly `w` × `h` pixels of a size we are ready to work on.
fn check_picture(rgba: &[u8], w: u32, h: u32) -> Result<(usize, usize), CutError> {
    if w == 0 || h == 0 || w > MAX_DRAWN_SIDE || h > MAX_DRAWN_SIDE {
        return Err(CutError::BadPicture);
    }
    let (w, h) = (w as usize, h as usize);
    if rgba.len() != w * h * 4 {
        return Err(CutError::BadPicture);
    }
    Ok((w, h))
}

/// The smallest rectangle `(x, y, w, h)` holding every value of at least `min`.
fn bounds(alpha: &[u8], w: usize, h: usize, min: u8) -> Option<(usize, usize, usize, usize)> {
    let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0, 0);
    for (y, row) in alpha.chunks_exact(w).enumerate() {
        let Some(first) = row.iter().position(|&a| a >= min) else {
            continue;
        };
        let last = row.iter().rposition(|&a| a >= min).unwrap_or(first);
        x0 = x0.min(first);
        x1 = x1.max(last + 1);
        y0 = y0.min(y);
        y1 = y + 1;
    }
    (x1 > x0).then(|| (x0, y0, x1 - x0, y1 - y0))
}
