//! What this device watches in a group call: one member's camera or its screen, or nothing.
//!
//! The person's click decides it ([`group_call_watch`]) and nothing else starts it: a stream
//! that comes on is announced to the page and sends no picture. The shell owns the fact, so
//! that the engine (which asks the stream's owner for it: `groupshare::api::Watch`), the
//! frame channel and both of the app's windows never differ about it: the page asks for a
//! change here and draws what the `watching` event says.
//!
//! It outlives a dropped leg — the member who comes back is watched again without a click —
//! and ends when the stream does: they switched it off, they left, or they did not come back
//! within the call's window (`group_pump::RECONNECTING_WINDOW`). One [`Watching`] per call,
//! inside its stage's state (`call::group_stage`); pure but for the engine's shared `Watch`.

use std::time::Duration;

use client_core::groupshare::api::Watch;
use client_core::media::Track;
use serde_json::{json, Value};
use tokio::time::Instant;

use super::group_stage::{stream_kind, Ended};
use crate::*;

/// How long a member who is back in the call has to say that the stream we watched is still
/// on: their device announces it with its first words on the new leg.
const BACK_WITHOUT: Duration = Duration::from_secs(10);

/// Why nothing is watched any more, for the page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Over {
    /// Their owner switched it off.
    Stopped,
    /// They left the call.
    Left,
    /// Their leg dropped, and they did not come back.
    Lost,
    /// The person here stopped watching.
    User,
}

impl Over {
    fn word(self) -> &'static str {
        match self {
            Over::Stopped => "stopped",
            Over::Left => "left",
            Over::Lost => "lost",
            Over::User => "user",
        }
    }
}

/// The one stream watched.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Watched {
    /// Its owner's device in the call.
    owner: String,
    username: String,
    track: Track,
    /// Off just now: their leg dropped, or is back and has not announced it yet.
    away: bool,
    /// ... and by when it has to be announced.
    until: Option<Instant>,
}

/// See the module docs.
#[derive(Debug, Default)]
pub(crate) struct Watching {
    engine: Watch,
    now: Option<Watched>,
    /// `watching` events not told to the page yet.
    news: Vec<Value>,
}

impl Watching {
    /// What the engine asks for (`GroupMediaShared::viewing`).
    pub(crate) fn engine(&self) -> Watch {
        self.engine.clone()
    }

    pub(crate) fn is(&self, owner: &str, track: Track) -> bool {
        self.now
            .as_ref()
            .is_some_and(|w| w.owner == owner && w.track == track)
    }

    /// Watch `owner`'s (`username`'s) `track`, which is on, and nothing else. Returns the
    /// stream this ended, if there was another.
    pub(crate) fn start(
        &mut self,
        owner: &str,
        username: &str,
        track: Track,
    ) -> Option<(String, Track)> {
        if self.is(owner, track) {
            return None;
        }
        let before = self.now.replace(Watched {
            owner: owner.to_string(),
            username: username.to_string(),
            track,
            away: false,
            until: None,
        });
        self.engine.set(owner, track);
        self.news.push(self.event(None));
        before.map(|w| (w.owner, w.track))
    }

    /// Watch nothing, for `why`. Returns the stream this ended, if there was one.
    pub(crate) fn stop(&mut self, why: Over) -> Option<(String, Track)> {
        let before = self.now.take()?;
        self.engine.stop();
        self.news.push(self.event(Some(why)));
        Some((before.owner, before.track))
    }

    /// `owner` (`username`) announced `track`. If it is what was being watched when their leg
    /// dropped, it is watched again — on whichever device of theirs it is now.
    pub(crate) fn on(&mut self, owner: &str, username: &str, track: Track) {
        let Some(w) = self.now.as_mut() else { return };
        if w.track != track || w.username != username || (w.owner != owner && !w.away) {
            return;
        }
        if w.owner != owner {
            w.owner = owner.to_string();
            self.engine.set(owner, track);
        }
        (w.away, w.until) = (false, None);
    }

    /// `owner`'s `track` ended, for `why`: a drop keeps it.
    pub(crate) fn off(&mut self, owner: &str, track: Track, why: Ended) {
        if !self.is(owner, track) {
            return;
        }
        match why {
            Ended::Stopped => drop(self.stop(Over::Stopped)),
            Ended::Left => drop(self.stop(Over::Left)),
            Ended::Dropped => {
                if let Some(w) = self.now.as_mut() {
                    (w.away, w.until) = (true, None);
                }
            }
        }
    }

    /// `owner` left the call.
    pub(crate) fn left(&mut self, owner: &str) {
        if self.now.as_ref().is_some_and(|w| w.owner == owner) {
            self.stop(Over::Left);
        }
    }

    /// `username`'s leg is up at `now`. If what we watched of theirs went with the last one,
    /// it is to be announced soon.
    pub(crate) fn back(&mut self, username: &str, now: Instant) {
        if let Some(w) = self.now.as_mut() {
            if w.away && w.username == username {
                w.until = Some(now + BACK_WITHOUT);
            }
        }
    }

    /// `username` did not come back.
    pub(crate) fn lost(&mut self, username: &str) {
        if self
            .now
            .as_ref()
            .is_some_and(|w| w.away && w.username == username)
        {
            self.stop(Over::Lost);
        }
    }

    /// When [`Watching::lapse`] has something to look at.
    pub(crate) fn due(&self) -> Option<Instant> {
        self.now.as_ref().and_then(|w| w.until)
    }

    /// A member who is back and has not announced the stream by now switched it off
    /// meanwhile.
    pub(crate) fn lapse(&mut self, now: Instant) {
        if self.due().is_some_and(|until| until <= now) {
            self.stop(Over::Stopped);
        }
    }

    /// The events the page is owed, in order.
    pub(crate) fn news(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.news)
    }

    /// `{username, stream}`, or `null` (`call_status`, and what the command answers).
    pub(crate) fn status(&self) -> Value {
        match &self.now {
            Some(w) => json!({ "username": w.username, "stream": stream_kind(w.track) }),
            None => Value::Null,
        }
    }

    fn event(&self, why: Option<Over>) -> Value {
        let mut event = json!({ "kind": "watching", "username": null, "stream": null });
        if let Some(w) = &self.now {
            event["username"] = w.username.as_str().into();
            event["stream"] = stream_kind(w.track).into();
        }
        if let Some(why) = why {
            event["reason"] = why.word().into();
        }
        event
    }
}

/// Watch one member's camera or screen in the group call (`stream`: `"camera"` or
/// `"screen"`), whatever was watched until now ending in the same step — or, with no
/// `username`, nothing. Answers what is watched now, as `watching` in `call_status` says it.
#[tauri::command]
pub fn group_call_watch(username: Option<String>, stream: Option<String>) -> Result<Value, String> {
    let stage = super::group_stage::live().ok_or("There is no group call.")?;
    let ended = match username {
        None => stage.unwatch(),
        Some(username) => {
            let track = match stream.as_deref() {
                Some("camera") => Track::Camera,
                Some("screen") => Track::Screen,
                _ => return Err("unknown stream".into()),
            };
            stage.watch(&username, track)?
        }
    };
    // Its last picture must not stay up as if it were live.
    if let Some(id) = ended {
        media_shell::stream_off(&eng().media_ui, id);
    }
    tell(&stage);
    Ok(stage.watching())
}

/// Tell the page of every change of what is watched it has not heard of.
pub(crate) fn tell(stage: &super::group_stage::GroupStage) {
    for event in stage.watch_news() {
        eng().emit("group_call", event);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALICE: &str = "alice-key";
    const BOB: &str = "bob-key";

    fn now_watching(user: &str, stream: &str) -> Value {
        json!({ "kind": "watching", "username": user, "stream": stream })
    }

    fn over(why: &str) -> Value {
        json!({ "kind": "watching", "username": null, "stream": null, "reason": why })
    }

    #[test]
    fn one_stream_at_a_time_and_every_change_is_told_once() {
        let mut w = Watching::default();
        let engine = w.engine();
        assert_eq!((w.status(), engine.get()), (Value::Null, None));
        assert_eq!(w.stop(Over::User), None, "nothing to stop");
        assert_eq!(w.start(ALICE, "alice", Track::Screen), None);
        assert_eq!(engine.get(), Some((ALICE.into(), Track::Screen)));
        assert_eq!(w.start(ALICE, "alice", Track::Screen), None, "again");
        // Another of hers, then somebody else's: the one before ends.
        assert_eq!(
            w.start(ALICE, "alice", Track::Camera),
            Some((ALICE.into(), Track::Screen))
        );
        assert_eq!(
            w.start(BOB, "bob", Track::Camera),
            Some((ALICE.into(), Track::Camera))
        );
        assert_eq!(engine.get(), Some((BOB.into(), Track::Camera)));
        assert_eq!(w.status(), json!({ "username": "bob", "stream": "camera" }));
        assert_eq!(w.stop(Over::User), Some((BOB.into(), Track::Camera)));
        assert_eq!((w.status(), engine.get()), (Value::Null, None));
        assert_eq!(
            w.news(),
            [
                now_watching("alice", "screen"),
                now_watching("alice", "camera"),
                now_watching("bob", "camera"),
                over("user"),
            ]
        );
        assert!(w.news().is_empty(), "told once");
    }

    #[test]
    fn it_ends_with_the_stream_and_with_no_other() {
        for (why, said) in [(Ended::Stopped, "stopped"), (Ended::Left, "left")] {
            let mut w = Watching::default();
            w.start(ALICE, "alice", Track::Camera);
            w.news();
            w.off(ALICE, Track::Screen, why);
            w.off(BOB, Track::Camera, why);
            w.left(BOB);
            assert!(w.is(ALICE, Track::Camera) && w.news().is_empty());
            w.off(ALICE, Track::Camera, why);
            assert_eq!(w.news(), [over(said)]);
            assert_eq!(w.engine().get(), None);
        }
    }

    #[test]
    fn a_member_whose_leg_dropped_is_watched_again_when_back() {
        let t0 = Instant::now();
        let mut w = Watching::default();
        w.start(ALICE, "alice", Track::Camera);
        w.news();
        w.off(ALICE, Track::Camera, Ended::Dropped);
        assert_eq!(w.due(), None, "the call's own window is what runs");
        w.back("alice", t0);
        w.on(ALICE, "alice", Track::Camera);
        assert_eq!(w.due(), None);
        assert!(w.is(ALICE, Track::Camera) && w.news().is_empty());
        // Again, and back on another device: watched there.
        w.off(ALICE, Track::Camera, Ended::Dropped);
        w.back("alice", t0);
        w.on("alice-desktop", "alice", Track::Camera);
        assert_eq!(
            w.engine().get(),
            Some(("alice-desktop".into(), Track::Camera))
        );
        assert!(w.news().is_empty(), "the page knows people, not devices");
        // (A second device of hers coming on while the first is watched changes nothing.)
        w.on(ALICE, "alice", Track::Camera);
        assert!(w.is("alice-desktop", Track::Camera));
    }

    #[test]
    fn a_member_back_without_the_stream_or_not_back_at_all_ends_it() {
        let t0 = Instant::now();
        let mut w = Watching::default();
        w.start(ALICE, "alice", Track::Camera);
        w.off(ALICE, Track::Camera, Ended::Dropped);
        w.news();
        w.back("alice", t0);
        assert_eq!(w.due(), Some(t0 + BACK_WITHOUT));
        // (What else she has on is not it.)
        w.on(ALICE, "alice", Track::Screen);
        w.lapse(t0 + BACK_WITHOUT - Duration::from_millis(1));
        assert!(w.is(ALICE, Track::Camera));
        w.lapse(t0 + BACK_WITHOUT);
        assert_eq!(w.news(), [over("stopped")]);
        // The window running out.
        w.start(ALICE, "alice", Track::Camera);
        w.news();
        w.lost("alice");
        assert!(w.is(ALICE, Track::Camera), "she is here");
        w.off(ALICE, Track::Camera, Ended::Dropped);
        w.lost("bob");
        assert!(w.is(ALICE, Track::Camera));
        w.lost("alice");
        assert_eq!(w.news(), [over("lost")]);
    }
}
