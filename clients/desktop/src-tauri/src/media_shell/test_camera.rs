//! A camera that is not there, for running the app itself in a test: a debug build started
//! with `SONA_TEST_CAMERA` in its environment (`1`, or `portrait` for a phone's) captures
//! this moving picture instead of opening a device, and offers no other camera. Compiled
//! into debug builds only: a release has neither the picture nor the switch.

use std::time::{Duration, Instant};

use client_core::media::video;

use super::SlotShared;

/// The name it has in the list of cameras.
pub(super) const NAME: &str = "Test picture";

/// The picture's size, if this process was asked for one: what a camera is asked for
/// (`super::camera`), so that it costs the encoder what one does.
pub(super) fn size() -> Option<(usize, usize)> {
    match std::env::var("SONA_TEST_CAMERA").ok()?.as_str() {
        "" | "0" => None,
        "portrait" => Some((480, 640)),
        _ => Some((640, 480)),
    }
}

/// Paint into the slot, 30 a second, for as long as the engine polls it — what
/// [`super::camera::capture_camera`] does with a device.
pub(super) fn capture(shared: &SlotShared, (w, h): (usize, usize)) {
    let mut next = Instant::now();
    for n in 0.. {
        if !shared.wanted() {
            return;
        }
        shared.publish(paint(w, h, n));
        next += Duration::from_millis(33);
        std::thread::sleep(next.saturating_duration_since(Instant::now()));
    }
}

/// Picture `n`: a slow diagonal wash with a light square going round over it, one lap in
/// three seconds — enough to see that it moves, which way is up and how smoothly it comes.
fn paint(w: usize, h: usize, n: usize) -> video::Frame {
    let mut i420 = vec![0u8; w * h + 2 * (w / 2) * (h / 2)];
    let (luma, chroma) = i420.split_at_mut(w * h);
    for (y, row) in luma.chunks_exact_mut(w).enumerate() {
        for (x, p) in row.iter_mut().enumerate() {
            let v = (x + y + n * 4) % 256;
            *p = 48 + (if v < 128 { v } else { 255 - v }) as u8;
        }
    }
    let (u, v) = chroma.split_at_mut((w / 2) * (h / 2));
    let turn = (n % 90) as f32 / 90.0 * std::f32::consts::TAU;
    u.fill((128.0 + 40.0 * turn.sin()) as u8);
    v.fill((128.0 + 40.0 * turn.cos()) as u8);
    let side = w.min(h) / 5;
    let at = |room: usize, along: f32| ((room - side) as f32 * (0.5 + 0.4 * along)) as usize;
    let (x0, y0) = (at(w, turn.cos()), at(h, turn.sin()));
    for row in luma.chunks_exact_mut(w).skip(y0).take(side) {
        row[x0..x0 + side].fill(235);
    }
    video::Frame {
        width: w,
        height: h,
        i420,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_picture_is_whole_and_unlike_the_last() {
        for (w, h) in [(1280, 720), (720, 1280)] {
            let pictures: Vec<_> = (0..90).step_by(15).map(|n| paint(w, h, n)).collect();
            for two in pictures.windows(2) {
                assert_eq!(two[0].i420.len(), w * h * 3 / 2);
                assert_ne!(two[0].i420, two[1].i420);
            }
        }
    }
}
