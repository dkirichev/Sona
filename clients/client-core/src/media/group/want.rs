//! Who wants which layer of a camera or a screen, both ends of a pair leg.
//!
//! **Viewer** ([`Watching`], one per member): the person chose one stream to watch, a member's
//! camera or its screen, or none (`groupshare::api::Watch`). The full stream of that one is
//! asked for at once, and of every other stream that is on, nothing: said at once too, so
//! that what is let go stops costing its owner and this device's downlink within about a
//! round trip. The stop goes before the start: a member never has reason to send two. Only
//! the start is spaced, [`WANT_EVERY`] apart to one member: each costs its owner a keyframe
//! for everyone who watches it. All of it is said again on every new leg to that member: its
//! record went with the old one's sequence. (The relay can read off a pair room's bandwidth
//! when someone starts and stops watching: `docs/THREAT_MODEL.md`, "Group calls".)
//!
//! **Viewer, as versions before `gcam1`** ([`Focus`], one per sharer whose share is on;
//! `Viewing::Stage`): the page says how it shows the share *now* — on stage (`Full`), a
//! thumbnail (`Thumb`), not at all (`None`) — as jumpily as its layout changes. The full
//! stream is asked for only once the share has been on stage [`STAGE_AFTER`] without a
//! break, and let go only [`RELEASE_AFTER`] after it left. A `want` goes out when what is
//! asked changes, at most one every [`WANT_EVERY`] (a change meanwhile goes when that has
//! passed), and again at once on every new leg.
//!
//! **Sharer** ([`Asked`], [`Served`], per viewer per track): a viewer's `want` is applied
//! only if its control sequence is above the last one applied (the control track accepts
//! cells out of order: an older `want` arriving late is history). A viewer that has said
//! nothing gets nothing if it has shown `gcam1`, and otherwise the thumbnail of a screen, as
//! it always did; one that asks for camera and screen both gets the one it asked for last
//! ([`granted`]). What it is actually sent — the Fan may hold it on the thumbnail although it
//! asked for the full stream: `reduced` — is told it with `serving`, on every change and on
//! every new leg.
//!
//! **Viewer again** ([`Told`]): `serving` applied in control-sequence order; each change is
//! one `GroupMediaEvent::Serving` for the shell.
//!
//! Plain state machines on an injected clock: no task, no socket.

use std::time::{Duration, Instant};

use crate::groupshare::api::Layer;

/// The full stream is asked for once a share has been on stage this long without a break.
pub const STAGE_AFTER: Duration = Duration::from_millis(500);
/// ... and let go this long after it left the stage (if it has not come back meanwhile).
pub const RELEASE_AFTER: Duration = Duration::from_secs(20);
/// At most one `want` per share this often (a new leg excepted, which hears at once).
pub const WANT_EVERY: Duration = Duration::from_millis(500);

/// Control sequences of one kind of message on one leg: is this one newer than the last
/// one applied?
#[derive(Debug, Default, Clone, Copy)]
pub struct Newest(Option<u64>);

impl Newest {
    /// `seq` is newer than any applied before: it is applied now. An older or repeated one
    /// is history and is not.
    pub fn take(&mut self, seq: u64) -> bool {
        if !self.is_newer(seq) {
            return false;
        }
        self.0 = Some(seq);
        true
    }

    /// Would `seq` be applied?
    pub fn is_newer(&self, seq: u64) -> bool {
        self.0.is_none_or(|last| seq > last)
    }

    /// A new leg: its sequences start again.
    pub fn restart(&mut self) {
        self.0 = None;
    }
}

/// The viewer's side, for one member's camera and screen: which of the two is watched in,
/// `want`s out. Tracks by their slot (`media::peer_slot`): camera, screen.
#[derive(Debug, Default, Clone, Copy)]
pub struct Watching {
    /// What its owner was last asked for of each track on the current leg.
    sent: [Option<Layer>; 2],
    /// When a full stream was last asked for on it.
    full_at: Option<Instant>,
}

impl Watching {
    /// What to ask for now, if anything: call it until it has nothing more to say. `watched`:
    /// which of this member's tracks is watched. `on`: which it has said are on (nothing is
    /// asked of one that is not).
    pub fn poll(
        &mut self,
        watched: Option<usize>,
        on: [bool; 2],
        now: Instant,
    ) -> Option<(usize, Layer)> {
        let says = |w: &Watching, slot: usize, layer| on[slot] && w.sent[slot] != Some(layer);
        // Whatever is not watched first, and at once.
        for slot in [0, 1] {
            if watched != Some(slot) && says(self, slot, Layer::None) {
                self.sent[slot] = Some(Layer::None);
                return Some((slot, Layer::None));
            }
        }
        let slot = watched.filter(|slot| says(self, *slot, Layer::Full))?;
        if self
            .full_at
            .is_some_and(|at| now.saturating_duration_since(at) < WANT_EVERY)
        {
            return None;
        }
        self.sent[slot] = Some(Layer::Full);
        self.full_at = Some(now);
        Some((slot, Layer::Full))
    }

    /// Is this track asked for on this leg?
    pub fn asks(&self, slot: usize) -> bool {
        self.sent[slot].is_some_and(|layer| layer != Layer::None)
    }

    /// The member's track went on or off: what was asked was of the one before.
    pub fn track_changed(&mut self, slot: usize) {
        self.sent[slot] = None;
    }

    /// A new leg to the member: everything is said again on it, at once.
    pub fn restarted(&mut self) {
        *self = Watching::default();
    }
}

/// The viewer's side of a version before `gcam1`, for one sharer's share: the page's focus
/// in, `want`s out.
#[derive(Debug, Default, Clone)]
pub struct Focus {
    /// What is asked for, once decided.
    asked: Option<Layer>,
    /// What the sharer was last sent on the current leg, and when.
    sent: Option<Layer>,
    sent_at: Option<Instant>,
    /// Since when the page has shown the share on stage without a break, or not.
    staged_since: Option<Instant>,
    unstaged_since: Option<Instant>,
}

impl Focus {
    pub fn new() -> Focus {
        Focus::default()
    }

    /// How the page shows the share now (`ShareFocus::get`). Call it on the engine's tick;
    /// returns the `want` to send now, if one is due.
    pub fn poll(&mut self, page: Layer, now: Instant) -> Option<Layer> {
        if page == Layer::Full {
            self.staged_since.get_or_insert(now);
            self.unstaged_since = None;
        } else {
            self.staged_since = None;
            self.unstaged_since.get_or_insert(now);
        }
        let held = |since: Option<Instant>, d: Duration| {
            since.is_some_and(|at| now.saturating_duration_since(at) >= d)
        };
        let full = self.asked == Some(Layer::Full);
        let asked = match page {
            Layer::Full if full || held(self.staged_since, STAGE_AFTER) => Layer::Full,
            // On stage but not for long enough yet: the thumbnail meanwhile (it shows
            // upscaled at once while the full stream comes).
            Layer::Full => Layer::Thumb,
            _ if full && !held(self.unstaged_since, RELEASE_AFTER) => Layer::Full,
            other => other,
        };
        self.asked = Some(asked);
        let spaced = self
            .sent_at
            .is_none_or(|at| now.saturating_duration_since(at) >= WANT_EVERY);
        if self.sent != Some(asked) && spaced {
            self.sent = Some(asked);
            self.sent_at = Some(now);
            return Some(asked);
        }
        None
    }

    /// A new leg to the sharer (a first one, or one after a drop): what is asked is said
    /// again on it, at the next [`Focus::poll`].
    pub fn restarted(&mut self) {
        self.sent = None;
        self.sent_at = None;
    }

    /// What is asked for, once decided (for the engine's account of itself).
    pub fn asked(&self) -> Option<Layer> {
        self.asked
    }
}

/// The sharer's side, per viewer per track: what the viewer asked for.
#[derive(Debug, Clone, Copy)]
pub struct Asked {
    seq: Newest,
    /// `None`: it has said nothing of this share.
    said: Option<Layer>,
    /// It has said so on the leg there is now.
    here: bool,
}

/// What a viewer is granted of our camera and our screen, by what it asked of each.
///
/// One that has shown `gcam1` (`gcam`) gets nothing it has not asked for on this leg — who
/// watched and left the call comes back watching nothing; who still watches says so at our
/// `track_on`, one way there and back into the leg — and one stream at a time: asked for
/// both, the one it asked for last (a pair carries one full stream, and what it costs our
/// uplink is one stream's whatever the viewer says). One that has not is granted what it
/// always was: the screen's thumbnail until it asks for something else, and never the camera.
pub fn granted(asked: &[Asked; 2], gcam: bool) -> [Layer; 2] {
    if !gcam {
        return [Layer::None, asked[1].layer()];
    }
    let mut layers = asked.map(|a| a.said.filter(|_| a.here).unwrap_or(Layer::None));
    if layers.iter().all(|l| *l != Layer::None) {
        let older = usize::from(asked[0].seq.0 > asked[1].seq.0);
        layers[older] = Layer::None;
    }
    layers
}

/// Does a viewer granted that get previews of the track in `slot` (`media::preview`)? One that
/// has shown `gcam1` does, of what it is not sent; nobody who is sent it, at any size.
pub fn previewed((granted, gcam): ([Layer; 2], bool), slot: usize) -> bool {
    gcam && granted[slot] == Layer::None
}

impl Default for Asked {
    fn default() -> Asked {
        Asked::new()
    }
}

impl Asked {
    pub fn new() -> Asked {
        Asked {
            seq: Newest::default(),
            said: None,
            here: false,
        }
    }

    /// A `want` arrived in control cell `seq`. Returns whether it was applied — newer than
    /// the last one applied on this leg — and so whether what is asked may have changed.
    pub fn apply(&mut self, seq: u64, layer: Layer) -> bool {
        let newer = self.seq.take(seq);
        if newer {
            self.said = Some(layer);
            self.here = true;
        }
        newer
    }

    /// A new leg to the viewer: its sequences start again. What one from before `gcam1` asked
    /// stands until it says otherwise (it says it again on the new leg at once); any other is
    /// granted what it asks for on this one ([`granted`]).
    pub fn restarted(&mut self) {
        self.seq.restart();
        self.here = false;
    }

    /// Our share is over: what the viewer asked of it goes with it (its sequence stays).
    /// It asks afresh for the next share — its page's focus starts again at our track-on —
    /// and until it does, the next share is not opened on what it asked of this one.
    pub fn share_over(&mut self) {
        self.said = None;
    }

    /// What a viewer from before `gcam1` gets by it: having said nothing yet, the thumbnail.
    /// (See [`granted`].)
    pub fn layer(&self) -> Layer {
        self.said.unwrap_or(Layer::Thumb)
    }
}

/// The sharer's side, per viewer per track: what the viewer has been told it is served.
#[derive(Debug, Default, Clone, Copy)]
pub struct Served {
    sent: Option<(Layer, bool)>,
}

impl Served {
    /// What the viewer is served now (the Fan's `serving`). Returns it if it is to be sent:
    /// it changed, or the leg is new.
    pub fn update(&mut self, layer: Layer, reduced: bool) -> Option<(Layer, bool)> {
        let now = (layer, reduced);
        if self.sent == Some(now) {
            return None;
        }
        self.sent = Some(now);
        Some(now)
    }

    /// A new leg: say it again.
    pub fn restarted(&mut self) {
        self.sent = None;
    }
}

/// The viewer's side again: what a sharer says it serves us, in control-sequence order.
#[derive(Debug, Default, Clone, Copy)]
pub struct Told {
    seq: Newest,
    now: Option<(Layer, bool)>,
}

impl Told {
    /// A `serving` arrived in control cell `seq`. Returns what changed, for the shell
    /// (`GroupMediaEvent::Serving`); `None` for history or no change.
    pub fn apply(&mut self, seq: u64, layer: Layer, reduced: bool) -> Option<(Layer, bool)> {
        if !self.seq.take(seq) || self.now == Some((layer, reduced)) {
            return None;
        }
        self.now = Some((layer, reduced));
        self.now
    }

    pub fn restarted(&mut self) {
        self.seq.restart();
    }

    /// The share ended (`track_off`): the next one's `serving` is news, whatever it says.
    pub fn clear(&mut self) {
        self.now = None;
    }

    pub fn now(&self) -> Option<(Layer, bool)> {
        self.now
    }
}

#[cfg(test)]
mod tests;
