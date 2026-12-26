//! A very blurry preview of a camera or a screen, for who does not watch it: the lowest few
//! cosine coefficients of one picture, 64 bytes, in one control cell
//! ([`ControlMsg::Preview`](super::ControlMsg)). It is there to look at, not to follow: one at
//! once, one more when the camera has got used to the light ([`SETTLED`]), and after that one
//! every [`EVERY`], if the picture has changed.
//!
//! It is made where the picture is: nothing sharper leaves the device for somebody who has not
//! asked to watch. From a peer on an older version, which sends its video unasked in a 1:1
//! call, the same is made here, of the frames that are decoded and not shown ([`Unwatched`]).
//!
//! **The 64 bytes**: luma 8 x 5, then Cb and Cr 4 x 3 each; of a picture taller than it is wide
//! (`aspect` under 100) 5 x 8 and 3 x 4. Each plane row by row, the frequency in x running
//! fastest. With `p` a plane's sample over 255, as the frames have it (BT.601, limited range),
//! on a grid of W x H, `c[v][u] = n(u) n(v) / (W H) * sum p[y][x] cos(pi u (x+.5)/W)
//! cos(pi v (y+.5)/H)`, n(0) = 1 and n(>0) = 2, so that `p = sum c cos cos`; the byte is
//! `round(127 * clamp(c * S, -1, 1)) + 128`. S is 1 for luma's first; for the chroma's first,
//! taken of `p - 0.5`, 2; and [`GAIN`] for all others.

use std::f32::consts::PI;
use std::time::{Duration, Instant};

use base64::{engine::general_purpose::STANDARD_NO_PAD, Engine as _};

use super::{peer_slot, video, Track};

/// A new one this often, and only of a new picture.
pub const EVERY: Duration = Duration::from_secs(120);
/// The second one, after the first: a camera's first pictures are dark, a window that is shared
/// may still be opening, and a cell can get lost.
pub const SETTLED: Duration = Duration::from_secs(3);
/// No picture for this long: the next is of another stream, or as good as.
const GAP: Duration = Duration::from_secs(5);
/// How many bytes one is.
pub const LEN: usize = 64;
/// What every coefficient but a plane's first is multiplied by: they are small.
const GAIN: f32 = 3.0;
/// The grid a plane is averaged to (or the plane itself, if it is smaller).
const GRID: usize = 32;

/// One preview, as it is on the wire and as the page gets it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preview {
    /// 100 times the picture's width over its height.
    pub aspect: u16,
    /// The [`LEN`] bytes, base64 without padding.
    pub data: String,
}

/// Columns and rows of the coefficients: luma's and each chroma plane's.
fn shape(aspect: u16) -> [(usize, usize); 3] {
    if aspect < 100 {
        [(5, 8), (3, 4), (3, 4)]
    } else {
        [(8, 5), (4, 3), (4, 3)]
    }
}

impl Preview {
    /// Of a picture; `None` for one that is not well formed.
    pub fn of(frame: &video::Frame) -> Option<Preview> {
        if !frame.valid() {
            return None;
        }
        let (w, h) = (frame.width, frame.height);
        let aspect = ((100 * w + h / 2) / h).clamp(20, 500) as u16;
        let (y, chroma) = frame.i420.split_at(w * h);
        let (u, v) = chroma.split_at(w * h / 4);
        let planes = [(y, w, h), (u, w / 2, h / 2), (v, w / 2, h / 2)];
        let mut bytes = Vec::with_capacity(LEN);
        for (i, ((plane, w, h), (us, vs))) in planes.into_iter().zip(shape(aspect)).enumerate() {
            transform(plane, (w, h), (us, vs), i > 0, &mut bytes);
        }
        let data = STANDARD_NO_PAD.encode(bytes);
        Some(Preview { aspect, data })
    }

    /// One off the wire, if it is one.
    pub(crate) fn checked(aspect: u16, data: String) -> Option<Preview> {
        let whole = || STANDARD_NO_PAD.decode(&data).is_ok_and(|b| b.len() == LEN);
        ((20..=500).contains(&aspect) && whole()).then_some(Preview { aspect, data })
    }
}

/// The lowest `us` x `vs` coefficients of a plane, as bytes.
fn transform(
    plane: &[u8],
    (w, h): (usize, usize),
    (us, vs): (usize, usize),
    chroma: bool,
    out: &mut Vec<u8>,
) {
    let (gw, gh) = (GRID.min(w), GRID.min(h));
    // (A few samples of each cell are enough: a large screen is not read whole for this.)
    let (sx, sy) = ((w / gw / 8).max(1), (h / gh / 8).max(1));
    let mut grid = vec![0f32; gw * gh];
    for (gy, row) in grid.chunks_exact_mut(gw).enumerate() {
        for (gx, cell) in row.iter_mut().enumerate() {
            let (mut sum, mut n) = (0u32, 0u32);
            for y in (gy * h / gh..(gy + 1) * h / gh).step_by(sy) {
                for x in (gx * w / gw..(gx + 1) * w / gw).step_by(sx) {
                    sum += u32::from(plane[y * w + x]);
                    n += 1;
                }
            }
            *cell = sum as f32 / n.max(1) as f32 / 255.0 - if chroma { 0.5 } else { 0.0 };
        }
    }
    let wave =
        |f: usize, at: usize, of: usize| (PI * f as f32 * (at as f32 + 0.5) / of as f32).cos();
    for v in 0..vs {
        for u in 0..us {
            let mut sum = 0f32;
            for (y, row) in grid.chunks_exact(gw).enumerate() {
                let across: f32 = row
                    .iter()
                    .enumerate()
                    .map(|(x, p)| p * wave(u, x, gw))
                    .sum();
                sum += across * wave(v, y, gh);
            }
            let n = [1.0, 2.0][usize::from(u > 0)] * [1.0, 2.0][usize::from(v > 0)];
            let scale = match (u + v, chroma) {
                (0, false) => 1.0,
                (0, true) => 2.0,
                _ => GAIN,
            };
            let c = n * sum / (gw * gh) as f32 * scale;
            out.push(((127.0 * c.clamp(-1.0, 1.0)).round() + 128.0) as u8);
        }
    }
}

/// When the next one of a stream is due.
#[derive(Default, Clone, Copy)]
struct Pace {
    made: Option<Instant>,
    settled: bool,
}

impl Pace {
    fn due(&self, now: Instant) -> bool {
        let wait = if self.settled { EVERY } else { SETTLED };
        self.made.is_none_or(|at| now.duration_since(at) >= wait)
    }

    fn made(&mut self, now: Instant) {
        self.settled = self.made.is_some();
        self.made = Some(now);
    }
}

/// One of our streams' previews: a new one when it is time and there is a new picture.
#[derive(Default)]
pub(crate) struct Maker {
    pace: Pace,
    /// When the picture the last one shows was captured.
    of: Option<Instant>,
    latest: Option<(u64, Preview)>,
    count: u64,
}

impl Maker {
    /// `newest`: the stream's newest picture, and when it came. Whether a new one was made.
    pub(crate) fn look(&mut self, newest: Option<(&video::Frame, Instant)>, now: Instant) -> bool {
        let Some((frame, came)) = newest.filter(|(_, came)| self.of != Some(*came)) else {
            return false;
        };
        if !self.pace.due(now) {
            return false;
        }
        let Some(preview) = Preview::of(frame) else {
            return false;
        };
        self.pace.made(now);
        self.of = Some(came);
        self.count += 1;
        self.latest = Some((self.count, preview));
        true
    }

    /// The last one made, and its number: no two of a call's have the same.
    pub(crate) fn latest(&self) -> Option<&(u64, Preview)> {
        self.latest.as_ref()
    }

    /// The stream is over, or somebody new is to see one: the next picture makes one at once.
    pub(crate) fn restart(&mut self) {
        (self.pace, self.of, self.latest) = (Pace::default(), None, None);
    }
}

/// Frames of the peer's that were decoded and are not watched: not shown, and a preview made
/// of one as often as a peer that makes them itself would send one.
pub(crate) struct Unwatched {
    watched: Box<dyn Fn(Track) -> bool + Send>,
    tell: Box<dyn Fn(Track, Preview) + Send>,
    pace: [Pace; 2],
    seen: [Option<Instant>; 2],
}

impl Unwatched {
    pub(crate) fn new(
        watched: impl Fn(Track) -> bool + Send + 'static,
        tell: impl Fn(Track, Preview) + Send + 'static,
    ) -> Unwatched {
        Unwatched {
            watched: Box::new(watched),
            tell: Box::new(tell),
            pace: Default::default(),
            seen: [None; 2],
        }
    }

    /// Is this frame to be shown?
    pub(crate) fn shows(&mut self, track: Track, frame: &video::Frame, now: Instant) -> bool {
        let slot = peer_slot(track);
        let pace = &mut self.pace[slot];
        let before = self.seen[slot].replace(now);
        if (self.watched)(track) || before.is_some_and(|at| now.duration_since(at) > GAP) {
            *pace = Pace::default(); // (the next one at once)
        }
        if (self.watched)(track) {
            return true;
        }
        if pace.due(now) {
            pace.made(now);
            if let Some(preview) = Preview::of(frame) {
                (self.tell)(track, preview);
            }
        }
        false
    }
}

/// The previews of one peer's camera and screen as they arrive: in the order they were sent
/// (control cells may overtake each other), and none of a stream before it is said to be on.
#[derive(Default)]
pub(crate) struct Inbox {
    seq: [Option<u64>; 2],
    early: [Option<Preview>; 2],
}

impl Inbox {
    /// One in control cell `seq`. `current`: that cell is newer than the last word on whether
    /// the stream is on; `on`: it is. Returns it if the page is to have it now.
    pub(crate) fn take(
        &mut self,
        slot: usize,
        seq: u64,
        preview: Preview,
        current: bool,
        on: bool,
    ) -> Option<Preview> {
        if !current || self.seq[slot].is_some_and(|last| seq <= last) {
            return None;
        }
        self.seq[slot] = Some(seq);
        if on {
            return Some(preview);
        }
        self.early[slot] = Some(preview);
        None
    }

    /// The stream is said to be on: what came before the word, if anything did.
    pub(crate) fn on(&mut self, slot: usize) -> Option<Preview> {
        self.early[slot].take()
    }
}

#[cfg(test)]
mod tests;
