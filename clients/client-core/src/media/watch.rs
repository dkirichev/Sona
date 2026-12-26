//! What is watched in a 1:1 call, on both ends: a camera and a shared screen are sent to who
//! watches them, one at a time, as in a group call (`group::want`).
//!
//! **Viewer**: the person's choice is a [`OneWatch`], shared with the shell and the call's own:
//! a session that resumes the call goes on with it. Of each of the peer's tracks that is on the
//! peer is told `want` 2 if it is the one watched and 0 if not (`want::Watching` says when).
//! A peer on an older version drops that and sends all the same: what it sends unasked is
//! decoded and not shown (`preview::Unwatched`).
//!
//! **Sender** ([`Wanted`]): a peer that never says `want` is sent everything, as ever. One that
//! has said it is sent what it asked for, and nothing of a track it has yet to ask for: it
//! gets previews of that. The first track of a call waits a moment for the peer's answer to our
//! first probe as it always did ([`super::PROBE_HOLD`]), and the peer's `want` comes with it.

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::Arc;

use super::group::want::Newest;
use super::{peer_slot, Track};
use crate::groupshare::api::Layer;

/// The one of the peer's streams that is watched here, or none.
#[derive(Clone, Default, Debug)]
pub struct OneWatch(Arc<AtomicU8>);

impl OneWatch {
    /// Watch the peer's camera or its screen, and nothing else; `None`: nothing.
    pub fn set(&self, track: Option<Track>) {
        self.0
            .store(track.map_or(0, |t| t as u8), Ordering::Relaxed);
    }

    pub fn get(&self) -> Option<Track> {
        Track::from_byte(self.0.load(Ordering::Relaxed))
    }

    pub fn is(&self, track: Track) -> bool {
        self.get() == Some(track)
    }

    /// The peer turned `track` off: it is not watched any more.
    pub(crate) fn ended(&self, track: Track) {
        let _ = self
            .0
            .compare_exchange(track as u8, 0, Ordering::Relaxed, Ordering::Relaxed);
    }

    pub(crate) fn slot(&self) -> Option<usize> {
        self.get().map(peer_slot)
    }
}

/// What the peer wants of our camera and our screen (by [`peer_slot`]).
pub(crate) struct Wanted {
    seq: [Newest; 2],
    /// `None`: it has not said, of the track that is on now.
    said: [Option<bool>; 2],
    /// It has said `want` in this session: it is a version that does.
    speaks: bool,
    /// For the encode task: is the track to be sent?
    flags: [Arc<AtomicBool>; 2],
}

impl Wanted {
    pub(crate) fn new() -> Wanted {
        Wanted {
            seq: Default::default(),
            said: [None; 2],
            speaks: false,
            flags: std::array::from_fn(|_| Arc::new(AtomicBool::new(true))),
        }
    }

    pub(crate) fn flag(&self, slot: usize) -> Arc<AtomicBool> {
        self.flags[slot].clone()
    }

    /// Is the track to be sent?
    pub(crate) fn is(&self, slot: usize) -> bool {
        self.said[slot].unwrap_or(!self.speaks)
    }

    fn publish(&self) {
        for slot in [0, 1] {
            self.flags[slot].store(self.is(slot), Ordering::Relaxed);
        }
    }

    /// A `want` in control cell `seq`; `on`: that track of ours is on. Returns whether the peer
    /// watches it now, if that is news.
    pub(crate) fn apply(&mut self, slot: usize, seq: u64, layer: Layer, on: bool) -> Option<bool> {
        if !self.seq[slot].take(seq) {
            return None;
        }
        self.speaks = true;
        let watches = layer != Layer::None;
        // (Of a track that is off it is about the one before.)
        let before = match on {
            true => self.said[slot].replace(watches),
            false => Some(watches),
        };
        self.publish();
        (before.unwrap_or(false) != watches).then_some(watches)
    }

    /// Our track went on or off: what was said was of the one before. Returns whether the peer
    /// was watching that.
    pub(crate) fn track_changed(&mut self, slot: usize) -> bool {
        let watched = self.said[slot].take() == Some(true);
        self.publish();
        watched
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_is_watched_at_a_time_and_ends_with_its_track() {
        let watch = OneWatch::default();
        let engine = watch.clone();
        assert_eq!(engine.get(), None);
        watch.set(Some(Track::Camera));
        watch.set(Some(Track::Screen));
        assert!(engine.is(Track::Screen) && !engine.is(Track::Camera));
        engine.ended(Track::Camera);
        assert_eq!(watch.get(), Some(Track::Screen), "another's end");
        engine.ended(Track::Screen);
        assert_eq!(watch.get(), None);
    }

    #[test]
    fn who_never_says_want_is_sent_everything_and_who_does_what_it_asked_for() {
        let mut w = Wanted::new();
        let (camera, screen) = (w.flag(0), w.flag(1));
        let sent = || {
            [
                camera.load(Ordering::Relaxed),
                screen.load(Ordering::Relaxed),
            ]
        };
        assert_eq!(sent(), [true, true]);
        assert!(!w.track_changed(0));
        assert_eq!(sent(), [true, true], "an older version");
        assert_eq!(w.apply(0, 4, Layer::None, true), None, "it never watched");
        assert_eq!(
            sent(),
            [false, false],
            "nor is the other sent before it asks"
        );
        assert_eq!(w.apply(1, 5, Layer::Full, true), Some(true));
        assert_eq!(sent(), [false, true]);
        assert_eq!(
            w.apply(1, 3, Layer::None, true),
            None,
            "an older word, late"
        );
        assert_eq!(sent(), [false, true]);
        // Off, with a word about it still on its way, and on again: it asks again.
        assert!(w.track_changed(1), "it was watching");
        assert_eq!(w.apply(1, 6, Layer::Full, false), None);
        assert!(!w.track_changed(1));
        assert_eq!(sent(), [false, false]);
        assert_eq!(w.apply(1, 7, Layer::Full, true), Some(true));
        assert_eq!(w.apply(1, 8, Layer::None, true), Some(false));
        assert_eq!(sent(), [false, false]);
    }
}
