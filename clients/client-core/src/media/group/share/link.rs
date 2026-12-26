//! One capable pair leg as our encoders see it: its send queue and pacer, what its far end
//! reports, its camera's and screen's seals, its `Path` while it is in neither Fan — and what
//! the session loop reads back of it (what it is served, whether the share's sound goes to it).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use tokio::sync::mpsc;

use crate::groupshare::api::Layer;
use crate::media::preview::Preview;
use crate::media::send::{Outbound, Pacing, Released};
use crate::media::uplink::{Path, CAMERA, SCREEN};
use crate::media::{Feedback, TrackSeal};

/// Session loop → encode task.
pub(in crate::media::group) enum LinkMsg {
    /// A leg became able to carry the share (its peer is capable and in the room, the relay
    /// takes video).
    Add(Box<Link>),
    /// That leg ended (or stopped being able to).
    Remove { leg: u64 },
    /// What the viewer on `fan_id` is granted now of our camera and our screen
    /// (`want::granted`), and whether it has shown `gcam1`.
    Asked {
        fan_id: u32,
        asked: [Layer; 2],
        gcam: bool,
    },
    /// The viewer on `fan_id` lost its place in the full stream of our track `slot`
    /// (`keyframe_req`).
    KeyReq { fan_id: u32, slot: usize },
}

/// What the session loop reads of a link, written by the encode task.
#[derive(Default)]
pub(in crate::media::group) struct LinkShared {
    /// The share's own sound goes to this viewer (`Fan::sound`, and our switch).
    pub(in crate::media::group) sound: AtomicBool,
    /// What it is served of our camera and our screen (`Fan::serving`): `serving` tells it.
    /// `None` while that is not on.
    serving: Mutex<[Option<(Layer, bool)>; 2]>,
    /// The last preview of each, while that is on and this viewer does not watch it; with its
    /// number.
    preview: Mutex<[Option<(u64, Preview)>; 2]>,
}

impl LinkShared {
    pub(in crate::media::group) fn serving(&self, slot: usize) -> Option<(Layer, bool)> {
        self.serving.lock().unwrap_or_else(|p| p.into_inner())[slot]
    }

    /// The preview of our track `slot` it is to have, if it has not had it: `had` is the
    /// number of the last one that went to it.
    pub(in crate::media::group) fn preview(
        &self,
        slot: usize,
        had: Option<u64>,
    ) -> Option<(u64, Preview)> {
        let preview = self.preview.lock().unwrap_or_else(|p| p.into_inner());
        preview[slot]
            .as_ref()
            .filter(|(n, _)| had != Some(*n))
            .cloned()
    }

    pub(super) fn set_preview(&self, slot: usize, latest: Option<&(u64, Preview)>) {
        let mut preview = self.preview.lock().unwrap_or_else(|p| p.into_inner());
        if preview[slot].as_ref().map(|p| p.0) != latest.map(|p| p.0) {
            preview[slot] = latest.cloned();
        }
    }

    /// Of our track `slot`; `sound` counts for the screen, whose sound it is.
    pub(super) fn set(&self, slot: usize, serving: Option<(Layer, bool)>, sound: bool) {
        self.serving.lock().unwrap_or_else(|p| p.into_inner())[slot] = serving;
        if slot == SCREEN {
            self.sound.store(sound, Ordering::Relaxed);
        }
    }

    /// The leg is over.
    pub(super) fn clear(&self) {
        self.set(CAMERA, None, false);
        self.set(SCREEN, None, false);
        self.set_preview(CAMERA, None);
        self.set_preview(SCREEN, None);
    }
}

/// See the module docs.
pub(in crate::media::group) struct Link {
    pub(in crate::media::group) leg: u64,
    /// The member's id in the Fan: stable for the member's device for the whole call, so
    /// a leg that drops and comes back is the same viewer.
    pub(in crate::media::group) fan_id: u32,
    pub(in crate::media::group) peer_key: String,
    pub(in crate::media::group) pacing: Arc<Pacing>,
    pub(in crate::media::group) cells: mpsc::Sender<Outbound>,
    pub(in crate::media::group) released: mpsc::UnboundedReceiver<Released>,
    pub(in crate::media::group) feedback: Arc<Mutex<Feedback>>,
    /// The pair's camera and screen tracks: each the full stream and thumbnails both, one at
    /// a time.
    pub(super) seals: [TrackSeal; 2],
    pub(in crate::media::group) shared: Arc<LinkShared>,
    /// What its viewer is granted of our camera and our screen, and whether it has shown
    /// `gcam1`, as last applied.
    pub(super) asked: [Layer; 2],
    pub(super) gcam: bool,
    /// Its `Path` while it is in neither Fan (the one it is in holds it meanwhile).
    pub(super) path: Option<Path>,
    /// Each frame handed to its pacer and not yet out: its last cell, and when.
    pub(super) waiting: VecDeque<(u64, Instant)>,
    /// Its account since the last line: copies of the full stream, thumbnails, bytes,
    /// copies thrown away (abandoned), copies not queued (the queue was full).
    pub(super) tally: Tally,
    /// Its `Path` held at the last look; when its holds began since the last account
    /// line, ms since the share began (the pairs' holds on one uplink queue should begin
    /// within 500 ms of each other; the log shows whether they do).
    pub(super) held: bool,
    pub(super) holds: Vec<u32>,
}

#[derive(Default, Clone, Copy)]
pub(super) struct Tally {
    pub(super) copies: u32,
    pub(super) thumbs: u32,
    pub(super) bytes: u64,
    pub(super) abandoned: u32,
    pub(super) full: u32,
}

impl Link {
    #[allow(clippy::too_many_arguments)] // one of each, as the session loop has them
    pub(in crate::media::group) fn new(
        leg: u64,
        fan_id: u32,
        peer_key: String,
        pacing: Arc<Pacing>,
        cells: mpsc::Sender<Outbound>,
        released: mpsc::UnboundedReceiver<Released>,
        feedback: Arc<Mutex<Feedback>>,
        seals: [TrackSeal; 2],
        shared: Arc<LinkShared>,
        (asked, gcam): ([Layer; 2], bool),
    ) -> Link {
        Link {
            leg,
            fan_id,
            peer_key,
            pacing,
            cells,
            released,
            feedback,
            seals,
            shared,
            asked,
            gcam,
            path: Some(Path::new()),
            waiting: VecDeque::new(),
            tally: Tally::default(),
            held: false,
            holds: Vec::new(),
        }
    }

    /// Could its viewer be shown our track `slot` at all?
    pub(super) fn can(&self, slot: usize) -> bool {
        slot == SCREEN || self.gcam
    }

    /// Is its viewer in the Fan of our track `slot` while that is on? One that has shown
    /// `gcam1`, while it watches it; one from before, in the screen's whatever it asks.
    pub(super) fn watches(&self, slot: usize) -> bool {
        if self.gcam {
            self.asked[slot] != Layer::None
        } else {
            slot == SCREEN
        }
    }

    /// When the oldest frame still waiting in its pacer was queued.
    pub(super) fn oldest(&mut self) -> Option<Instant> {
        if self.pacing.backlog() == 0 {
            // (Frames dropped by the pacer unsent — abandoned, or of a share that is over —
            // are never released: nothing waits once the backlog is empty.)
            self.waiting.clear();
        }
        self.waiting.front().map(|(_, at)| *at)
    }

    /// Throw away everything waiting for it (its pacer drops what it holds as it reaches
    /// it): the copy fell too far behind, or its queue was full.
    pub(super) fn abandon(&mut self) {
        self.pacing.abandon.fetch_add(1, Ordering::Relaxed);
        self.waiting.clear();
        self.tally.abandoned += 1;
    }

    /// Its viewer let our track `slot` go: what waits of it is not sent (its pacer drops it
    /// as it reaches it, `Pacing::shares`), and is not what the other track waits behind.
    pub(super) fn drop_waiting(&mut self, slot: usize) {
        self.pacing.shares[slot].fetch_add(1, Ordering::Relaxed);
        self.waiting.clear();
        self.held = false;
    }

    /// It was thrown away and its pacer has not got that far yet: it is still writing
    /// what came before (a transport that holds little unsent makes a write wait on the
    /// link), and what was thrown away is still in its backlog. Throwing it away again
    /// would be the same event, once a tick until the pacer is through it.
    pub(super) fn abandon_pending(&self) -> bool {
        self.pacing.backlog() > 0
            && self.pacing.taken.load(Ordering::Relaxed)
                != self.pacing.abandon.load(Ordering::Relaxed)
    }

    /// What its far end has said since the last look, and what its pacer let go, into
    /// `path`. `adaptive`: our video is steered at all (see `MediaToggles`); `steering`:
    /// it was at the last look. Returns whether the far end has yet to say whether it
    /// reports (an unsteered share waits a moment for that before its first frame).
    pub(super) fn drain(
        &mut self,
        path: &mut Path,
        adaptive: bool,
        steering: bool,
        now: Instant,
    ) -> bool {
        let undecided = match self.feedback.lock() {
            Ok(mut fb) => {
                if !adaptive {
                    fb.peer_reports = false;
                    fb.unanswered = false;
                    fb.rtt = None;
                    fb.reports.clear();
                    if steering {
                        path.unsteer();
                    }
                }
                if fb.peer_reports {
                    path.peer_reports(fb.rtt.take());
                }
                if std::mem::take(&mut fb.voice_restarted) {
                    path.voice_restarted(now);
                }
                for (report, at) in fb.reports.drain(..) {
                    path.report(&report, at);
                }
                !fb.unanswered && !fb.peer_reports && adaptive
            }
            Err(_) => false,
        };
        while let Ok((slot, seq, at)) = self.released.try_recv() {
            path.released(slot, seq, at);
            while self.waiting.front().is_some_and(|(last, _)| *last <= seq) {
                self.waiting.pop_front();
            }
        }
        undecided
    }
}
