//! A producer's buffer to one packed picture, and the mailbox it is handed over in.
//!
//! Everything about the buffer — where the picture starts, how rows are padded, how large
//! the memory is — is another process's word, so it is checked here against the size of
//! the memory before a byte is read, in arithmetic that cannot wrap.

use std::collections::TryReserveError;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use super::pwffi::{Region, SpaChunk};
use crate::media_shell::pixels::Order;

/// One picture: rows of four-byte pixels in `order`, no padding, the right way up.
pub(super) struct RawFrame {
    pub width: usize,
    pub height: usize,
    pub order: Order,
    pub pixels: Vec<u8>,
}

/// Where a picture lies in a buffer: `rows` rows of `row` bytes, `stride` apart, the first
/// at `start`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Layout {
    pub start: usize,
    pub stride: usize,
    pub row: usize,
    pub rows: usize,
}

impl Layout {
    /// The bytes from the first pixel to the last.
    pub(super) fn span(&self) -> usize {
        self.stride * (self.rows - 1) + self.row
    }

    pub(super) fn width(&self) -> usize {
        self.row / 4
    }
}

/// Lay a `width`×`height` frame out in a buffer of `maxsize` bytes, or the `crop` of it
/// that is the picture. `None` when what the producer says does not fit the memory it gave.
///
/// `chunk.size` is not held against the picture: it is only ever a hint for video (some
/// compositors write 1), and the memory's own size is the bound that matters. Zero is the
/// producer saying "nothing new" and is filtered out before this.
pub(super) fn layout(
    (width, height): (u32, u32),
    crop: Option<Region>,
    chunk: SpaChunk,
    maxsize: u32,
) -> Option<Layout> {
    let row = u64::from(width) * 4;
    let stride = match chunk.stride {
        0 => row,                    // packed
        s => u64::try_from(s).ok()?, // bottom-up pictures are not offered by anyone
    };
    if maxsize == 0 || row == 0 || height == 0 || stride < row {
        return None;
    }
    // Both ends of the crop inside the frame; one that is empty is "no crop".
    let whole = (0, 0, u64::from(width), u64::from(height));
    let (x, y, w, h) = match crop.filter(|c| c.width > 0 && c.height > 0) {
        None => whole,
        Some(c) => {
            let left = i64::from(c.x).clamp(0, i64::from(width)) as u64;
            let top = i64::from(c.y).clamp(0, i64::from(height)) as u64;
            let right = (i64::from(c.x) + i64::from(c.width)).clamp(0, i64::from(width)) as u64;
            let bottom = (i64::from(c.y) + i64::from(c.height)).clamp(0, i64::from(height)) as u64;
            (
                left,
                top,
                right.checked_sub(left)?,
                bottom.checked_sub(top)?,
            )
        }
    };
    if w == 0 || h == 0 {
        return None;
    }
    let start = (y.checked_mul(stride)?)
        .checked_add(x * 4)?
        .checked_add(u64::from(chunk.offset % maxsize))?;
    let end = ((h - 1).checked_mul(stride)?)
        .checked_add(start)?
        .checked_add(w * 4)?;
    (end <= u64::from(maxsize)).then_some(Layout {
        start: start as usize,
        stride: stride as usize,
        row: (w * 4) as usize,
        rows: h as usize,
    })
}

/// Close the gaps between rows in `pixels`, which holds a layout's span from its first
/// pixel on.
pub(super) fn pack(pixels: &mut Vec<u8>, l: &Layout) {
    if l.stride != l.row {
        for y in 1..l.rows {
            pixels.copy_within(y * l.stride..y * l.stride + l.row, y * l.row);
        }
    }
    pixels.truncate(l.row * l.rows);
}

/// Undo the turn a buffer was drawn with (`enum spa_meta_videotransform_value`: quarter
/// turns counter-clockwise in the low two bits, after a mirroring if bit 2 is set), so the
/// picture is the way it is seen. Returns the new size; an unknown value is left alone. An
/// error is no memory for it.
pub(super) fn unturn(
    pixels: &mut Vec<u8>,
    (w, h): (usize, usize),
    transform: u32,
) -> Result<(usize, usize), TryReserveError> {
    if transform == 0 || transform > 7 {
        return Ok((w, h));
    }
    let (turns, mirrored) = (transform & 3, transform & 4 != 0);
    let (ow, oh) = if turns % 2 == 1 { (h, w) } else { (w, h) };
    // Where the picture's (x, y) is in the buffer. It moves by the same step for each step
    // of x, and of y.
    let at = |x: usize, y: usize| {
        let x = if mirrored { ow - 1 - x } else { x };
        let (bx, by) = match turns {
            0 => (x, y),
            1 => (y, h - 1 - x),
            2 => (w - 1 - x, h - 1 - y),
            _ => (w - 1 - y, x),
        };
        by * w + bx
    };
    let mut out = Vec::new();
    out.try_reserve_exact(ow * oh * 4)?;
    out.resize(ow * oh * 4, 0u8);
    let to = out.as_chunks_mut::<4>().0;
    let from = &pixels.as_chunks::<4>().0[..w * h];
    // In squares: a row of one is a column of the other, and a whole column of a 4K picture
    // is thousands of cache misses.
    const SIDE: usize = 32;
    for top in (0..oh).step_by(SIDE) {
        for left in (0..ow).step_by(SIDE) {
            let right = (left + SIDE).min(ow);
            for y in top..(top + SIDE).min(oh) {
                let first = at(left, y);
                let step = at(right - 1, y).wrapping_sub(first) as isize
                    / (right - left - 1).max(1) as isize;
                let mut i = first as isize;
                for px in &mut to[y * ow + left..y * ow + right] {
                    *px = from[i as usize];
                    i += step;
                }
            }
        }
    }
    *pixels = out;
    Ok((ow, oh))
}

/// Why no more frames will come.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum End {
    /// We let go of it: the share was stopped, or the call is over.
    Released,
    /// The desktop ended it: "stop sharing" in its own indicator, or the shared window
    /// closed. It does not say which.
    ByDesktop,
    Failed(String),
}

#[derive(Default)]
struct Slot {
    /// Counts frames, so that each reader knows whether it has seen the newest.
    seq: u64,
    latest: Option<Arc<RawFrame>>,
    /// The allocation of a frame nobody reads any more, for the next one: tens of
    /// megabytes at 4K, which are otherwise mapped and unmapped thirty times a second.
    spare: Option<Vec<u8>>,
    negotiated: bool,
    /// A share is running on this stream (as opposed to the dialog still being open).
    claimed: bool,
    end: Option<End>,
}

/// The newest frame of a stream, and whether there will be more. It stays here once read:
/// a call that resumes in a new media session starts a new capture thread, and a screen
/// that is not changing sends that one nothing by itself.
#[derive(Default)]
pub(super) struct Frames {
    state: Mutex<Slot>,
    /// For the capture thread.
    changed: Condvar,
    /// For the task that owns the stream.
    pub(super) news: tokio::sync::Notify,
}

impl Frames {
    fn lock(&self) -> MutexGuard<'_, Slot> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn tell(&self) {
        self.changed.notify_all();
        self.news.notify_one();
    }

    /// An allocation to fill with the next frame.
    pub(super) fn spare(&self) -> Vec<u8> {
        self.lock().spare.take().unwrap_or_default()
    }

    pub(super) fn publish(&self, frame: RawFrame) {
        let mut s = self.lock();
        s.seq += 1;
        if let Some(old) = s.latest.replace(Arc::new(frame)) {
            if let Ok(old) = Arc::try_unwrap(old) {
                s.spare = Some(old.pixels);
            }
        }
        drop(s);
        self.tell();
    }

    pub(super) fn negotiated(&self) {
        self.lock().negotiated = true;
        self.tell();
    }

    /// No more frames, for this reason. The first one said stands.
    pub(super) fn finish(&self, end: End) {
        self.lock().end.get_or_insert(end);
        self.tell();
    }

    pub(super) fn end(&self) -> Option<End> {
        self.lock().end.clone()
    }

    pub(super) fn is_negotiated(&self) -> bool {
        self.lock().negotiated
    }

    pub(super) fn latest(&self) -> Option<Arc<RawFrame>> {
        self.lock().latest.clone()
    }

    /// A share starts on this stream: false if it has ended.
    pub(super) fn claim(&self) -> bool {
        let mut s = self.lock();
        s.claimed = s.end.is_none();
        s.claimed
    }

    pub(super) fn is_shared(&self) -> bool {
        let s = self.lock();
        s.claimed && s.end.is_none()
    }

    /// End it unless a share is running on it: false if one is. (Settled with [`claim`]
    /// under one lock: a share that starts at this moment has its frames, or an error.)
    ///
    /// [`claim`]: Frames::claim
    pub(super) fn give_up(&self) -> bool {
        let mut s = self.lock();
        if !s.claimed {
            s.end.get_or_insert(End::Released);
        }
        !s.claimed
    }

    /// The newest frame if it is not the one numbered `seen`, waiting up to `wait` for
    /// one; `Ok(None)` when nothing new came. An end is said before any last frame: what
    /// was shared is over the moment its owner says so.
    pub(super) fn newer(
        &self,
        seen: u64,
        wait: Duration,
    ) -> Result<Option<(u64, Arc<RawFrame>)>, End> {
        let s = self
            .changed
            .wait_timeout_while(self.lock(), wait, |s| s.end.is_none() && s.seq == seen)
            .unwrap_or_else(PoisonError::into_inner)
            .0;
        if let Some(end) = &s.end {
            return Err(end.clone());
        }
        Ok(s.latest
            .as_ref()
            .filter(|_| s.seq != seen)
            .map(|f| (s.seq, f.clone())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(offset: u32, stride: i32) -> SpaChunk {
        SpaChunk {
            offset,
            size: 1,
            stride,
            flags: 0,
        }
    }

    fn crop(x: i32, y: i32, width: u32, height: u32) -> Option<Region> {
        Some(Region {
            x,
            y,
            width,
            height,
        })
    }

    #[test]
    fn a_layout_never_reaches_past_the_memory() {
        // Packed (a stride of zero), padded, and offset.
        let l = layout((320, 240), None, chunk(0, 0), 320 * 240 * 4).unwrap();
        assert_eq!((l.start, l.stride, l.row, l.rows), (0, 1280, 1280, 240));
        assert_eq!(l.span(), 320 * 240 * 4);
        let l = layout((321, 240), None, chunk(64, 1344), 1344 * 240 + 64).unwrap();
        assert_eq!((l.start, l.stride, l.row), (64, 1344, 1284));
        // The last row needs no padding after it; one byte less than the picture is short.
        assert!(layout((321, 240), None, chunk(0, 1344), 1344 * 239 + 1284).is_some());
        assert!(layout((321, 240), None, chunk(0, 1344), 1344 * 239 + 1283).is_none());
        // Rows narrower than the picture, bottom-up rows, nothing at all.
        assert!(layout((320, 240), None, chunk(0, 1276), 1 << 24).is_none());
        assert!(layout((320, 240), None, chunk(0, -1280), 1 << 24).is_none());
        assert!(layout((320, 240), None, chunk(0, 0), 0).is_none());
        assert!(layout((0, 240), None, chunk(0, 0), 1 << 24).is_none());
        // Numbers made to wrap: the offset is taken modulo the size, and the rest is
        // bounded by it.
        for w in [1, 4, 1 << 14, u32::MAX] {
            for h in [1, 1 << 14, u32::MAX] {
                for stride in [0, 1, i32::MAX, i32::MIN] {
                    for offset in [0, 1, u32::MAX] {
                        for max in [1, 1 << 16, u32::MAX] {
                            for c in [
                                None,
                                crop(i32::MIN, i32::MIN, u32::MAX, u32::MAX),
                                crop(i32::MAX, 3, u32::MAX, 1),
                            ] {
                                if let Some(l) = layout((w, h), c, chunk(offset, stride), max) {
                                    assert!(l.start + l.span() <= max as usize);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_crop_is_the_picture_and_is_kept_inside_the_frame() {
        let max = 800 * 600 * 4;
        let l = layout((800, 600), crop(10, 20, 300, 200), chunk(0, 3200), max).unwrap();
        assert_eq!((l.start, l.stride), (20 * 3200 + 40, 3200));
        assert_eq!((l.width(), l.rows), (300, 200));
        // Empty: the whole frame. Overhanging: what is inside. Outside: nothing.
        let l = layout((800, 600), crop(5, 5, 0, 0), chunk(0, 3200), max).unwrap();
        assert_eq!((l.width(), l.rows), (800, 600));
        let l = layout((800, 600), crop(-10, 500, 100, 400), chunk(0, 3200), max).unwrap();
        assert_eq!((l.start, l.width(), l.rows), (500 * 3200, 90, 100));
        assert!(layout((800, 600), crop(800, 0, 10, 10), chunk(0, 3200), max).is_none());
    }

    #[test]
    fn padded_rows_are_packed() {
        let (w, h, stride) = (3usize, 4usize, 20usize);
        let l = layout((8, 8), crop(1, 2, 3, 4), chunk(0, 32), 256).unwrap();
        assert_eq!((l.width(), l.rows, l.start), (w, h, 68));
        let mut data: Vec<u8> = vec![0xEE; stride * h];
        for y in 0..h {
            for x in 0..w {
                data[y * stride + x * 4..][..4].copy_from_slice(&[x as u8, y as u8, 9, 255]);
            }
        }
        let l = Layout {
            start: 0,
            stride,
            row: w * 4,
            rows: h,
        };
        data.truncate(l.span());
        pack(&mut data, &l);
        assert_eq!(data.len(), w * h * 4);
        for (i, px) in data.chunks(4).enumerate() {
            assert_eq!(px, [(i % w) as u8, (i / w) as u8, 9, 255]);
        }
    }

    /// Turn a picture as a compositor does (mirror, then quarter turns counter-clockwise)
    /// and get it back.
    #[test]
    fn every_turn_is_undone() {
        for size in [(3usize, 2usize), (70, 33), (1, 5)] {
            turned_and_back(size);
        }
    }

    fn turned_and_back((w, h): (usize, usize)) {
        let picture: Vec<u8> = (0..w * h).flat_map(|i| (i as u32).to_ne_bytes()).collect();
        // Counter-clockwise: the right-hand column becomes the top row.
        let ccw = |p: &[u8], w: usize, h: usize| -> Vec<u8> {
            (0..w)
                .flat_map(|y| (0..h).map(move |x| (x, y)))
                .flat_map(|(x, y)| p[(x * w + (w - 1 - y)) * 4..][..4].to_vec())
                .collect()
        };
        for transform in 0..8u32 {
            let (mut p, mut size) = (picture.clone(), (w, h));
            if transform & 4 != 0 {
                p = p
                    .chunks(w * 4)
                    .flat_map(|row| row.chunks(4).rev().flatten().copied().collect::<Vec<_>>())
                    .collect();
            }
            for _ in 0..transform & 3 {
                p = ccw(&p, size.0, size.1);
                size = (size.1, size.0);
            }
            assert_eq!(unturn(&mut p, size, transform), Ok((w, h)), "{transform}");
            assert_eq!(p, picture, "{transform}");
        }
        let mut p = picture.clone();
        assert_eq!(unturn(&mut p, (w, h), 99), Ok((w, h)));
        assert_eq!(p, picture);
    }

    fn frame(v: u8) -> RawFrame {
        RawFrame {
            width: 1,
            height: 1,
            order: Order::Bgrx,
            pixels: vec![v; 4],
        }
    }

    #[test]
    fn a_share_and_the_end_of_waiting_for_one_exclude_each_other() {
        let f = Frames::default();
        assert!(!f.is_shared());
        assert!(f.claim() && f.is_shared());
        assert!(!f.give_up() && f.end().is_none(), "it is being shared");
        f.finish(End::ByDesktop);
        assert!(!f.is_shared());
        let f = Frames::default();
        assert!(f.give_up());
        assert!(!f.claim() && f.end() == Some(End::Released));
    }

    #[test]
    fn a_frame_stays_for_the_next_reader_and_an_end_comes_first() {
        let f = Frames::default();
        assert!(f.newer(0, Duration::ZERO).unwrap().is_none());
        f.publish(frame(1));
        f.publish(frame(2));
        let (seq, got) = f.newer(0, Duration::ZERO).unwrap().unwrap();
        assert_eq!(got.pixels[0], 2, "only the newest");
        assert!(f.newer(seq, Duration::ZERO).unwrap().is_none());
        // A new capture thread — a resumed call — gets the picture at once.
        assert_eq!(f.newer(0, Duration::ZERO).unwrap().unwrap().1.pixels[0], 2);
        // The allocation comes round once nobody holds the frame.
        drop(got);
        f.publish(frame(3));
        assert_eq!(f.spare().first(), Some(&2));
        f.publish(frame(4));
        f.finish(End::ByDesktop);
        f.finish(End::Released);
        assert_eq!(f.newer(0, Duration::ZERO).err(), Some(End::ByDesktop));
    }
}
