//! Two of our streams at once — the camera beside the screen — over the one uplink.
//!
//! Each stream has its own encoder, and so its own Fan: a rung, a gate, joint trials, a
//! refusal and viewers of its own. A member watches one of them at a time, so a pair's
//! `Path` is in one Fan at a time ([`Fan::part`] takes it out, [`Fan::join`] puts it in the
//! other) and nobody's rate is counted twice. What the two share is the uplink, and all a
//! Fan has to know for that is what the *other* one's viewers show of it. It is handed the
//! other as it is ticked ([`Fan::tick_beside`]):
//!
//! * **Late together is the uplink, whichever stream it was sent on.** A viewer's hold is
//!   evidence about its own link only if nobody on either stream held or was as late
//!   (`layers`), and one opening while the other stream's viewers are held up opens again
//!   rather than fail.
//! * **A queue under every copy is measured over every copy** (`collapse`): what the uplink
//!   carried of both streams, divided equally among the copies of both. A copy that needs
//!   less than its equal part (the camera's best is a tenth of the screen's) leaves the
//!   rest to the others. So the screen comes down first, to where the two cost the same,
//!   and from there both come down together. One viewer on each stream is measured too:
//!   alone in its Fan, each `Path` would take the lateness for the other's.
//! * **A trial of either stream is a trial of the uplink.** What it was too much for makes
//!   the voice of every pair late; the other stream's copies hold for it too, but their rate
//!   is not cut: it had the voice on time until then ([`Path::tried_beside`]).
//! * **A joint trial refused is refused to all of its stream's viewers** that held for it
//!   ([`Path::refused_too`]), not only to the one whose clock began it: the next one's came
//!   up a second or two later, asked again, and the voice paid twice.
//! * **A thumbnail waits while anyone on either stream holds** (`thumbs`).
//!
//! What stays each Fan's own: who holds whom down (a slow camera viewer holds up the camera,
//! never the screen), joint trials (every copy of *that* stream is padded: that is what the
//! uplink would carry if its encoder moved up), being refused. With nobody on the other
//! stream every rule reads exactly as it does for one.
//!
//! Tried on the model with two streams (`uplink/tests/twin.rs`) against two Fans that know
//! nothing of each other; the numbers are there. The shared refusal shows on the engine only
//! (`gate_cameras_and_a_screen_of_one_member`, over WebSocket), not on the model.

use std::time::{Duration, Instant};

use super::*;
use crate::media::uplink::{CAMERA, CAMERA_LADDER, SCREEN, SCREEN_LADDER};

/// Another viewer's hold comes this soon after a refusal if it is the same trial's.
const REFUSED_WITHIN: Duration = Duration::from_millis(1000);

/// Which of our streams a [`Fan`] steers: its track in every pair's `Path`, and its steps
/// of quality.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stream {
    pub slot: usize,
    pub ladder: &'static [Rung],
}

impl Stream {
    pub const SCREEN: Stream = Stream {
        slot: SCREEN,
        ladder: &SCREEN_LADDER,
    };
    pub const CAMERA: Stream = Stream {
        slot: CAMERA,
        ladder: &CAMERA_LADDER,
    };

    /// What the bottom rung needs of a `Path`'s verified rate (the rung over `USE`).
    pub(super) fn floor_rate(&self) -> f64 {
        self.ladder[self.ladder.len() - 1].bitrate as f64 / USE
    }
}

/// What the other stream's counted viewers show of the uplink now.
#[derive(Debug, Clone, Default)]
pub(super) struct Beside {
    /// `(id, when last seen holding)` and `(id, how late its voice is, ms)`.
    pub(super) held: Vec<(u32, Option<Instant>)>,
    pub(super) late: Vec<(u32, u64)>,
    /// Who holds now.
    pub(super) holding: Vec<u32>,
    /// Someone it sends to holds, but for one moved to thumbnails for its own link: no
    /// thumbnail goes meanwhile.
    pub(super) held_up: bool,
}

impl Beside {
    pub(super) fn of(other: Option<&Fan>, now: Instant) -> Beside {
        let Some(other) = other else {
            return Beside::default();
        };
        let counted = other.counted_ids();
        let them = || other.viewers.iter().filter(|v| counted.contains(&v.id));
        Beside {
            held: them().map(|v| (v.id, v.held_at)).collect(),
            late: them()
                .map(|v| (v.id, layers::late_ms(&v.path, now)))
                .collect(),
            holding: them().filter(|v| v.path.holding()).map(|v| v.id).collect(),
            held_up: other.held_up(),
        }
    }
}

impl Fan {
    /// Which of our streams it steers.
    pub fn stream(&self) -> Stream {
        self.stream
    }

    /// [`Fan::tick`], with our other stream's Fan beside it: see the module docs.
    pub fn tick_beside(
        &mut self,
        other: Option<&Fan>,
        backlog: impl Fn(u32) -> usize,
        blocked: impl Fn(u32) -> f32,
        now: Instant,
    ) {
        let tried = other.is_some_and(Fan::trying);
        for v in &mut self.viewers {
            if tried {
                v.path.tried_beside(now);
            }
            v.path.tick(backlog(v.id), blocked(v.id), now);
            if v.layer == Layer::Full && v.path.take_resync(self.stream.slot) {
                v.keyless = true;
                self.key_owed = true;
            }
        }
        self.gone
            .retain(|(_, at)| now.saturating_duration_since(*at) < REJOIN_MEMORY);
        self.beside = Beside::of(other, now);
        self.refuse_together(now);
        self.note_rises();
        self.settle_openings(now);
        self.make_room(now);
        self.mark_lone(now);
        self.watch_uplink(other, now);
        self.pace_thumbs(other, now);
        self.demote_and_retry(now);
        self.decide();
    }

    /// The viewer asks for nothing of this stream any more, or for our other one: its
    /// `Path`, to be handed to that one's Fan or kept until it asks again. As with a leg that
    /// drops ([`Fan::leave`]), what was decided about the viewer stands for a while: one moved
    /// off the full stream does not come back to it at once by looking away for a moment.
    ///
    /// The `Path` starts anew at the rate its link was carrying, which is the link's and not
    /// the stream's: the first picture comes as soon as on the old one. The rest of what it
    /// learned was about the old stream. (Kept, in the model: a viewer on 700 kbit/s going
    /// from a screen that was too much for it to a camera that is not was moved to the small
    /// picture in 9 of 10 runs; so, in none.) One that has been timing thumbnails starts
    /// without the rate too: they taught it one several times the link's (`audience`).
    pub fn part(&mut self, id: u32, now: Instant) -> Option<Path> {
        let k = self.viewers.iter().position(|v| v.id == id)?;
        let mut v = self.viewers.remove(k);
        let slot = self.stream.slot;
        let mut path = std::mem::take(&mut v.path);
        if v.layer == Layer::Full {
            v.before = Some(path.verified());
        }
        let carried = (!v.taught).then(|| path.verified());
        path = cold_known(&path, slot, now);
        if let Some(rate) = carried {
            path.seed_known(rate, now);
        }
        path.track(slot, false, now);
        self.gone.retain(|(g, _)| g.id != id);
        self.gone.push((v, now));
        Some(path)
    }

    /// A step tried on every copy, refused with others held up by it as well: see the module
    /// docs. (One stream alone is steered as it always was.)
    fn refuse_together(&mut self, now: Instant) {
        if self.beside.late.is_empty() {
            return;
        }
        let holding: Vec<u32> = self
            .counted_ids()
            .into_iter()
            .filter(|id| self.viewer(*id).is_some_and(|v| v.path.holding()))
            .collect();
        for k in 0..self.viewers.len() {
            let (before, rest) = self.viewers.split_at_mut(k);
            let Some((v, after)) = rest.split_first_mut() else {
                return;
            };
            if !holding.contains(&v.id) {
                continue;
            }
            for of in before.iter().chain(after.iter()) {
                if holding.contains(&of.id) {
                    v.path.refused_too(&of.path, REFUSED_WITHIN, now);
                }
            }
        }
    }

    /// Is a trial on, for any viewer that is counted? (Every copy is padded for it.)
    fn trying(&self) -> bool {
        let counted = self.counted_ids();
        self.viewers
            .iter()
            .any(|v| counted.contains(&v.id) && v.path.trying())
    }

    /// Anyone it sends to holds: no thumbnail goes (see `thumbs`). Not a viewer moved to
    /// thumbnails for its own link: its holds are its link's.
    pub(super) fn held_up(&self) -> bool {
        self.viewers
            .iter()
            .any(|v| v.path.holding() && !(v.layer == Layer::Thumb && v.own_link))
    }
}
