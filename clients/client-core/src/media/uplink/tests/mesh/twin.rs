//! The sharer's camera beside its screen, on the model: a second encoder with a Fan of its
//! own, over the same uplink, and pairs that watch one of the two, or neither, and switch.
//!
//! A pair that watches is in one of the two Fans; its `Path` moves with it
//! ([`Fan::part`], [`Fan::join`]), as the engine moves it. One that watches neither keeps
//! its `Path` by it and is sent the voice only.

use super::*;
use crate::media::fan::Stream;
use crate::media::uplink::CAMERA_LADDER;

/// What a camera's opening keyframe costs, bytes: a face at 640 × 480.
const CAMERA_KEY: usize = 22_000;

pub(in super::super) struct Cam {
    pub(in super::super) fan: Fan,
    /// The two Fans are shown each other as they are ticked (`Fan::tick_beside`). Off: two
    /// Fans that know nothing of each other, to compare with.
    pub(in super::super) beside: bool,
    built: bool,
    next_frame: u64,
    capture_next: u64,
    pad_from: u64,
    /// Every 100 ms: `(ms, rung index)`.
    pub(in super::super) rungs: Vec<(u64, usize)>,
}

/// The `Path` of `pair`, wherever it is.
pub(super) fn path_mut<'a>(
    fan: &'a mut Fan,
    cam: &'a mut Option<Cam>,
    pair: &'a mut Pair,
) -> Option<&'a mut Path> {
    if pair.idle.is_some() {
        return pair.idle.as_mut();
    }
    match cam.as_mut() {
        Some(cam) if pair.cam => cam.fan.path_mut(pair.id),
        _ => fan.path_mut(pair.id),
    }
}

impl Mesh {
    /// The camera is on, and nobody watches anything yet: every pair keeps its `Path` by it
    /// until [`Mesh::watch`]. (Then [`Mesh::share`] starts the screen for nobody.)
    pub(in super::super) fn camera_on(&mut self, rules: Rules, beside: bool) {
        self.cam = Some(Cam {
            fan: Fan::of(Stream::CAMERA, rules),
            beside,
            built: false,
            next_frame: self.ms,
            capture_next: self.ms,
            pad_from: self.ms,
            rungs: Vec::new(),
        });
        for pair in &mut self.pairs {
            let mut path = Path::new();
            path.peer_reports(Some(Duration::from_millis(2 * pair.delay)));
            pair.idle = Some(path);
        }
    }

    /// The sharer hears that pair `i` watches its camera ([`CAMERA`]), its screen
    /// ([`SCREEN`]) or nothing: what waits in the pair's pacer for the old stream is
    /// dropped, and its `Path` goes to the new one's Fan.
    pub(in super::super) fn watch(&mut self, i: usize, what: Option<usize>) {
        let (now, id) = (self.now(), i as u32);
        let idle = self.pairs[i].idle.take();
        let mut path = match idle {
            Some(path) => path,
            None => self.fan_of(i).part(id, now).expect("in one of the Fans"),
        };
        let pair = &mut self.pairs[i];
        pair.queue.clear();
        pair.backlog = 0;
        pair.head_due = None;
        let Some(slot) = what else {
            pair.idle = Some(path);
            self.log.push((self.ms, format!("{i} watches nothing")));
            return;
        };
        pair.cam = slot == CAMERA;
        path.track(slot, true, now);
        self.fan_of(i).join(id, path, Layer::Full, now);
        self.log.push((self.ms, format!("{i} watches {slot}")));
    }

    /// The Fan pair `i` is in (or was last).
    pub(super) fn fan_of(&mut self, i: usize) -> &mut Fan {
        match self.cam.as_mut() {
            Some(cam) if self.pairs[i].cam => &mut cam.fan,
            _ => &mut self.fan,
        }
    }

    pub(super) fn slot_of(&self, i: usize) -> usize {
        if self.pairs[i].cam {
            CAMERA
        } else {
            SCREEN
        }
    }

    /// Is pair `i` in either Fan now?
    pub(super) fn watching(&self, i: usize) -> bool {
        let id = i as u32;
        (self.on && self.fan.viewer(id).is_some())
            || self
                .cam
                .as_ref()
                .is_some_and(|cam| cam.fan.viewer(id).is_some())
    }

    /// The camera's side of the sharer's loop: its capture, its encoder, its thumbnails.
    pub(super) fn camera(&mut self, now: Instant) {
        let Some(mut cam) = self.cam.take() else {
            return;
        };
        for pair in &mut self.pairs {
            if let Some(path) = pair.idle.as_mut() {
                path.tick(0, 0.0, now);
            }
        }
        if self.ms >= cam.capture_next {
            cam.fan.fresh(now);
            cam.capture_next = self.ms + (1000.0 / cam.fan.cadence()) as u64;
        }
        if self.ms.is_multiple_of(10) {
            let backlogs: Vec<usize> = self.pairs.iter().map(|p| p.backlog).collect();
            let screen = (cam.beside && self.on).then_some(&self.fan);
            cam.fan
                .tick_beside(screen, |id| backlogs[id as usize], |_| 0.0, now);
            if self.ms >= cam.next_frame {
                if cam.fan.full_viewers() > 0 && cam.fan.may_encode(|id| backlogs[id as usize], now)
                {
                    self.encode_camera(&mut cam, now);
                    cam.next_frame = self.ms + (1000.0 / cam.fan.rung().fps) as u64;
                }
                cam.pad_from = self.ms;
            }
            self.camera_thumbs(&mut cam, now);
        }
        if self.ms.is_multiple_of(100) {
            cam.rungs.push((self.ms, cam.fan.rung_index()));
        }
        self.cam = Some(cam);
    }

    fn encode_camera(&mut self, cam: &mut Cam, now: Instant) {
        let forced = cam.fan.take_key(now);
        let opening = !std::mem::replace(&mut cam.built, true);
        let (key, rung) = (opening || forced, cam.fan.rung());
        let per_frame = rung.bitrate as f64 / rung.fps as f64 / 8.0;
        let bytes = if opening {
            CAMERA_KEY
        } else if key {
            (per_frame * self.key_frames) as usize
        } else {
            (per_frame * (0.7 + 0.6 * Self::rand(&mut self.rng))) as usize
        }
        .max(200);
        let frame = self.frames.len();
        self.frames.push(Frame {
            captured: self.ms,
            key,
            thumb: false,
        });
        let interval = (1000.0 / rung.fps) as u64;
        let stands_for = (self.ms - cam.pad_from).clamp(interval, interval * 4);
        for i in 0..self.pairs.len() {
            let id = i as u32;
            if self.pairs[i].gone || !cam.fan.route(id, key) {
                continue;
            }
            let padded = (cam.fan.padding(id) as f64 / 8.0 * stands_for as f64 / 1000.0) as usize;
            let (first, last, sealed) = self.pairs[i].push_frame(bytes.max(padded), frame, self.ms);
            if let Some(path) = cam.fan.path_mut(id) {
                path.queued(CAMERA, (first, last), sealed, None, now);
            }
        }
    }

    fn camera_thumbs(&mut self, cam: &mut Cam, now: Instant) {
        for i in 0..self.pairs.len() {
            let id = i as u32;
            if self.pairs[i].gone || !cam.fan.thumb_due(id, self.pairs[i].backlog, now) {
                continue;
            }
            let frame = self.frames.len();
            self.frames.push(Frame {
                captured: self.ms,
                key: true,
                thumb: true,
            });
            let (first, last, sealed) = self.pairs[i].push_frame(self.thumb_bytes, frame, self.ms);
            if let Some(path) = cam.fan.path_mut(id) {
                path.queued(CAMERA, (first, last), sealed, None, now);
            }
            cam.fan.thumb_sent(id, now);
        }
    }

    /// The camera's rung most of `[from, to)`, and its settled changes a minute.
    pub(in super::super) fn camera_rung(&self, from: u64, to: u64) -> (usize, f64) {
        let rungs = &self.cam.as_ref().expect("a camera").rungs;
        let mut counts = [0usize; CAMERA_LADDER.len()];
        for (_, r) in rungs.iter().filter(|(at, _)| (from..to).contains(at)) {
            counts[*r] += 1;
        }
        let mode = (0..counts.len())
            .max_by_key(|r| (counts[*r], usize::MAX - r))
            .unwrap_or(0);
        (mode, settled_changes(rungs, from, to))
    }
}
