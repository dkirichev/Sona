//! A group call's stage, on the shell's side: the members' cameras and screens on the page's
//! frame channel (ids 3..=16, [`super::group_streams`]), the one of them this device watches
//! ([`super::group_watch`]: the only one with a picture, or a sound), each sharer's share
//! volume, who receives our own camera and share, and the members whose leg dropped and is
//! being brought back.
//!
//! One per call, cheap to clone and shared: the call holds it ([`CallStage`] in
//! `GroupCallCtl::stage`), the event pump writes what the group media engine reports, the
//! sink reads it on every frame it is handed, and the page's frame-channel commands —
//! which carry no call with them — reach it through [`live`] while it is the stage of the
//! group call in progress. Nothing here waits: one short lock, never held across an await.
//!
//! The page reads the shapes it builds as they are (`src/js/89-groupstage.js`).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

use client_core::groupshare::api::{Layer, Watch};
use client_core::media::preview::Preview;
use client_core::media::Track;
use serde_json::{json, Value};
use tokio::time::Instant as TokioInstant;

use super::group_streams::GroupStreams;
use super::group_watch::{Over, Watching};

/// How a member's stream ended, as the page is told (`member_stream.reason`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ended {
    /// The member switched it off (`TrackOff`).
    Stopped,
    /// Their leg died without a terminal: the pair is being brought back.
    Dropped,
    /// They left the call (their terminal).
    Left,
}

impl Ended {
    pub(crate) fn word(self) -> &'static str {
        match self {
            Ended::Stopped => "stopped",
            Ended::Dropped => "dropped",
            Ended::Left => "left",
        }
    }
}

/// A member's stream that is on: who it belongs to, and the name the page knows them by.
#[derive(Clone, Debug)]
struct On {
    owner: String,
    track: Track,
    username: String,
}

/// What a stream keeps through a dropped leg: when the shell first saw it on (unix ms —
/// the page orders shares by it), and what the sharer last said it is sending us.
#[derive(Clone, Copy, Debug, Default)]
struct Kept {
    since: u64,
    served: Option<&'static str>,
}

/// A member whose leg dropped, until it is back, they leave, or the window runs out.
#[derive(Clone, Debug)]
struct Reconnecting {
    username: String,
    until: TokioInstant,
}

#[derive(Debug, Default)]
struct Viewers {
    full: Vec<String>,
    thumb: Vec<String>,
    limited: Vec<String>,
}

#[derive(Default)]
struct State {
    ids: GroupStreams,
    /// Streams that are on, by id.
    on: BTreeMap<u8, On>,
    kept: HashMap<(String, Track), Kept>,
    /// The latest preview of each stream that is on, as the page was sent it.
    previews: BTreeMap<u8, Value>,
    /// The one stream watched here.
    watch: Watching,
    /// Each sharer's share volume (percent, muted), by username: per call.
    gains: HashMap<String, (u32, bool)>,
    /// Who receives our camera and our screen, by device key (the engine's `Viewers`).
    viewers: HashMap<Track, Viewers>,
    /// Member devices heard in this call at some point, since when.
    heard: HashMap<String, TokioInstant>,
    /// Member devices whose voice is speaking right now (device key → username), and us.
    speaking: HashMap<String, String>,
    self_speaking: bool,
    reconnecting: HashMap<String, Reconnecting>,
}

impl State {
    /// A stream that was watched here is not any more: what its owner said it served was of
    /// then. Its channel id.
    fn let_go(&mut self, stream: Option<(String, Track)>) -> Option<u8> {
        let (owner, track) = stream?;
        if let Some(kept) = self.kept.get_mut(&(owner.clone(), track)) {
            kept.served = None;
        }
        self.ids.get(&owner, track)
    }
}

#[derive(Default)]
struct Inner {
    /// This call runs the group media engine (the page's `video_ready`).
    media: bool,
    state: Mutex<State>,
}

/// The stage of one group call. See the module doc.
#[derive(Clone, Default)]
pub(crate) struct GroupStage(Arc<Inner>);

/// One of a member's streams that a leave took down: for its `member_stream` "off" and the
/// channel's off marker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StreamEnd {
    pub(crate) id: u8,
    pub(crate) event: Value,
}

fn served_word(layer: Layer, reduced: bool) -> Option<&'static str> {
    match layer {
        Layer::None => None,
        _ if reduced => Some("reduced"),
        Layer::Full => Some("full"),
        Layer::Thumb => Some("thumb"),
    }
}

/// The kind of stream a track is to the page.
pub(crate) fn stream_kind(track: Track) -> Option<&'static str> {
    match track {
        Track::Camera => Some("camera"),
        Track::Screen => Some("screen"),
        _ => None,
    }
}

fn stream_on(id: u8, on: &On, kept: Kept, watched: bool) -> Value {
    let mut event = json!({
        "kind": "member_stream",
        "username": on.username,
        "stream": stream_kind(on.track).unwrap_or("screen"),
        "id": id,
        "on": true,
        "since": kept.since,
    });
    if let Some(served) = kept.served.filter(|_| watched) {
        event["served"] = served.into();
    }
    event
}

fn stream_off(id: u8, on: &On, why: Ended) -> Value {
    json!({
        "kind": "member_stream",
        "username": on.username,
        "stream": stream_kind(on.track).unwrap_or("screen"),
        "id": id,
        "on": false,
        "reason": why.word(),
    })
}

impl GroupStage {
    /// The stage of a call that runs the group media engine (`media`), or of one that does
    /// not (voice only: nothing ever comes on).
    pub(crate) fn new(media: bool) -> GroupStage {
        GroupStage(Arc::new(Inner {
            media,
            ..Inner::default()
        }))
    }

    /// Whether this call runs the group media engine: what the page's `video_ready` says.
    pub(crate) fn media(&self) -> bool {
        self.0.media
    }

    /// What is watched here, shared with the engine (`GroupMediaShared::viewing`).
    pub(crate) fn engine_watch(&self) -> Watch {
        self.with(|s| s.watch.engine())
    }

    fn with<T>(&self, f: impl FnOnce(&mut State) -> T) -> T {
        f(&mut self.0.state.lock().unwrap_or_else(PoisonError::into_inner))
    }

    fn same(&self, other: &GroupStage) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    // ── Stream ids ──────────────────────────────────────────────────────────────────

    /// The id of `member`'s `track`, handed out the first time (a member back after
    /// leaving is a member again). The pump binds through [`GroupStage::track_on`].
    #[cfg(test)]
    pub(crate) fn id(&self, member: &str, track: Track) -> Option<u8> {
        self.with(|s| s.ids.id(member, track))
    }

    /// The id `member`'s `track` has, without handing one out.
    pub(crate) fn get(&self, member: &str, track: Track) -> Option<u8> {
        self.with(|s| s.ids.get(member, track))
    }

    /// The id a decoded frame of `member`'s `track` goes to the page on: only of the stream
    /// watched here. (One of a stream just let go may still be on its way.)
    pub(crate) fn frame_id(&self, member: &str, track: Track) -> Option<u8> {
        self.with(|s| {
            s.watch
                .is(member, track)
                .then(|| s.ids.get(member, track))?
        })
    }

    /// `member` left the call (their terminal): their ids go back, every stream of theirs
    /// that was on ends ("left"), and one of them is not watched any more.
    pub(crate) fn release_member(&self, member: &str) -> Vec<StreamEnd> {
        self.with(|s| {
            s.ids.release_member(member);
            s.kept.retain(|(owner, _), _| owner != member);
            s.watch.left(member);
            s.reconnecting.remove(member);
            let ended: Vec<u8> =
                s.on.iter()
                    .filter(|(_, on)| on.owner == member)
                    .map(|(id, _)| *id)
                    .collect();
            ended
                .into_iter()
                .filter_map(|id| {
                    s.previews.remove(&id);
                    s.on.remove(&id).map(|on| (id, on))
                })
                .map(|(id, on)| StreamEnd {
                    id,
                    event: stream_off(id, &on, Ended::Left),
                })
                .collect()
        })
    }

    // ── What the engine reports ─────────────────────────────────────────────────────

    /// `owner` announced `track` (`username` to the page): its id bound, and the page's
    /// `member_stream` "on". `None` for a track the page has no tile for.
    pub(crate) fn track_on(
        &self,
        owner: &str,
        username: &str,
        track: Track,
        now_ms: u64,
    ) -> Option<Value> {
        stream_kind(track)?;
        self.with(|s| {
            let id = s.ids.id(owner, track)?;
            s.watch.on(owner, username, track);
            // (What the sharer serves may have been said first; when it began was not.)
            let kept = s.kept.entry((owner.to_string(), track)).or_default();
            if kept.since == 0 {
                kept.since = now_ms;
            }
            let kept = *kept;
            let on = On {
                owner: owner.to_string(),
                track,
                username: username.to_string(),
            };
            let event = stream_on(id, &on, kept, s.watch.is(owner, track));
            s.on.insert(id, on);
            Some(event)
        })
    }

    /// Whether `owner`'s `track` coming on now would be its beginning, and not a stream that is
    /// back with its leg.
    pub(crate) fn begins(&self, owner: &str, track: Track) -> bool {
        self.with(|s| {
            s.kept
                .get(&(owner.to_string(), track))
                .is_none_or(|k| k.since == 0)
        })
    }

    /// Whether `owner`'s `track` is on.
    pub(crate) fn is_on(&self, owner: &str, track: Track) -> bool {
        self.with(|s| {
            let mut on = s.on.values();
            on.any(|on| on.owner == owner && on.track == track)
        })
    }

    /// `owner`'s `track` ended, for `why`: the page's `member_stream` "off", and the id
    /// whose tile comes down. A stop or a leave forgets when it began, and it is not watched
    /// any more; a drop keeps both for its return.
    pub(crate) fn track_off(&self, owner: &str, track: Track, why: Ended) -> Option<StreamEnd> {
        self.with(|s| {
            s.watch.off(owner, track, why);
            let id = s.ids.get(owner, track)?;
            if why != Ended::Dropped {
                s.kept.remove(&(owner.to_string(), track));
            }
            s.previews.remove(&id);
            let on = s.on.remove(&id)?;
            Some(StreamEnd {
                id,
                event: stream_off(id, &on, why),
            })
        })
    }

    /// Every stream of `owner`'s that is on, ended for `why` (their leg went).
    pub(crate) fn member_off(&self, owner: &str, why: Ended) -> Vec<StreamEnd> {
        let tracks: Vec<Track> = self.with(|s| {
            s.on.values()
                .filter(|on| on.owner == owner)
                .map(|on| on.track)
                .collect()
        });
        tracks
            .into_iter()
            .filter_map(|track| self.track_off(owner, track, why))
            .collect()
    }

    /// What `owner` says it is sending us of `track`: the `member_stream` "on" again when
    /// that changed and the stream is on (the label goes with it). Said of one we do not
    /// watch it is a moment old, or a version's that says it of every share: nothing.
    pub(crate) fn serving(
        &self,
        owner: &str,
        track: Track,
        layer: Layer,
        reduced: bool,
    ) -> Option<Value> {
        stream_kind(track)?;
        let served = served_word(layer, reduced);
        self.with(|s| {
            if !s.watch.is(owner, track) {
                return None;
            }
            let kept = s.kept.entry((owner.to_string(), track)).or_default();
            if kept.served == served {
                return None;
            }
            kept.served = served;
            let kept = *kept;
            let id = s.ids.get(owner, track)?;
            let on = s.on.get(&id)?;
            Some(stream_on(id, on, kept, true))
        })
    }

    /// A preview of `owner`'s `track`, which is on: the page's `preview`, if it is not the
    /// stream watched here.
    pub(crate) fn preview(&self, owner: &str, track: Track, preview: Preview) -> Option<Value> {
        self.with(|s| {
            let id = s.ids.get(owner, track)?;
            let username = s.on.get(&id)?.username.as_str();
            let event = super::watch::preview_event(Some(username), track, preview);
            s.previews.insert(id, event.clone());
            (!s.watch.is(owner, track)).then_some(event)
        })
    }

    /// The latest preview of each stream, for `call_status`.
    pub(crate) fn previews(&self) -> Value {
        self.with(|s| s.previews.values().cloned().collect())
    }

    /// Who receives our `track` now (the engine's `Viewers`), by device key.
    pub(crate) fn set_viewers(
        &self,
        track: Track,
        full: Vec<String>,
        thumb: Vec<String>,
        limited: Vec<String>,
    ) {
        let viewers = Viewers {
            full,
            thumb,
            limited,
        };
        self.with(|s| s.viewers.insert(track, viewers));
    }

    /// `{watchers, seen, cant, limited}` of our `track`, by username: `name` turns a device
    /// key into the page's name; `cant` is worked out by the caller (it is about the call's
    /// members, not the stream). Who watches is sent the full stream, or is held on the small
    /// picture; whoever else sees something is on a version that shows a preview unasked.
    pub(crate) fn reach(
        &self,
        track: Track,
        name: impl Fn(&str) -> String,
        cant: Vec<String>,
    ) -> Value {
        self.with(|s| {
            let names = |of: &[&Vec<String>]| -> Vec<String> {
                let mut names: Vec<String> =
                    of.iter().copied().flatten().map(|k| name(k)).collect();
                names.sort();
                names.dedup();
                names
            };
            let none = Viewers::default();
            let v = s.viewers.get(&track).unwrap_or(&none);
            json!({
                "watchers": names(&[&v.full, &v.limited]),
                "seen": names(&[&v.full, &v.thumb]),
                "cant": cant,
                "limited": names(&[&v.limited]),
            })
        })
    }

    /// The streams that are on, for `call_status` (a page reloaded mid-call).
    pub(crate) fn streams_status(&self) -> Value {
        self.with(|s| {
            let streams: Vec<Value> =
                s.on.iter()
                    .map(|(id, on)| {
                        let kept = s
                            .kept
                            .get(&(on.owner.clone(), on.track))
                            .copied()
                            .unwrap_or_default();
                        let mut status = json!({
                            "username": on.username,
                            "stream": stream_kind(on.track).unwrap_or("screen"),
                            "id": id,
                            "since": kept.since,
                        });
                        let watched = s.watch.is(&on.owner, on.track);
                        if let Some(served) = kept.served.filter(|_| watched) {
                            status["served"] = served.into();
                        }
                        status
                    })
                    .collect();
            Value::Array(streams)
        })
    }

    // ── What is watched here ────────────────────────────────────────────────────────

    /// Watch `username`'s `track` and nothing else — on the device of theirs it came on last.
    /// Returns the channel id of the stream this ended, if there was another. Refused, and
    /// nothing changed, if theirs is not on.
    pub(crate) fn watch(&self, username: &str, track: Track) -> Result<Option<u8>, String> {
        self.with(|s| {
            let since = |on: &On| s.kept.get(&(on.owner.clone(), on.track)).map(|k| k.since);
            let owner =
                s.on.values()
                    .filter(|on| on.username == username && on.track == track)
                    .max_by_key(|on| since(on))
                    .map(|on| on.owner.clone())
                    .ok_or(match track {
                        Track::Camera => "Their camera is off.",
                        _ => "They are not sharing their screen any more.",
                    })?;
            let before = s.watch.start(&owner, username, track);
            Ok(s.let_go(before))
        })
    }

    /// Watch nothing: the person said so. Returns the channel id of the stream this ended.
    pub(crate) fn unwatch(&self) -> Option<u8> {
        self.with(|s| {
            let before = s.watch.stop(Over::User);
            s.let_go(before)
        })
    }

    /// `{username, stream}` of what is watched, or `null`.
    pub(crate) fn watching(&self) -> Value {
        self.with(|s| s.watch.status())
    }

    /// The `watching` events the page has not been told yet ([`super::group_watch::tell`]).
    pub(crate) fn watch_news(&self) -> Vec<Value> {
        self.with(|s| s.watch.news())
    }

    /// Whether `owner`'s share sound plays — only that of the share watched here does — and
    /// at what level (`username`'s share volume).
    pub(crate) fn audible(&self, owner: &str, username: Option<&str>) -> Option<u32> {
        self.with(|s| {
            if !s.watch.is(owner, Track::Screen) {
                return None;
            }
            let (gain, muted) = username
                .and_then(|u| s.gains.get(u).copied())
                .unwrap_or((crate::audio::SHARE_AUDIO_DEFAULT, false));
            Some(if muted { 0 } else { gain })
        })
    }

    /// `username`'s share volume in this call: (percent, muted).
    pub(crate) fn share_volume(&self, username: &str) -> (u32, bool) {
        self.with(|s| {
            s.gains
                .get(username)
                .copied()
                .unwrap_or((crate::audio::SHARE_AUDIO_DEFAULT, false))
        })
    }

    pub(crate) fn set_share_gain(&self, username: &str, percent: u32) {
        let muted = self.share_volume(username).1;
        self.with(|s| s.gains.insert(username.to_string(), (percent, muted)));
    }

    pub(crate) fn set_share_muted(&self, username: &str, muted: bool) {
        let gain = self.share_volume(username).0;
        self.with(|s| s.gains.insert(username.to_string(), (gain, muted)));
    }

    // ── A member's leg dropping and coming back ─────────────────────────────────────

    /// `owner`'s leg is up (as `username`): it is not reconnecting, nor is any other device
    /// of theirs that dropped (they came back on this one).
    pub(crate) fn heard(&self, owner: &str, username: &str) {
        self.with(|s| {
            s.heard
                .entry(owner.to_string())
                .or_insert_with(TokioInstant::now);
            s.watch.back(username, TokioInstant::now());
            s.reconnecting.retain(|_, r| r.username != username);
        });
    }

    /// When `owner` was first heard in this call.
    pub(crate) fn met(&self, owner: &str) -> Option<TokioInstant> {
        self.with(|s| s.heard.get(owner).copied())
    }

    /// `owner` (`username`) was heard in this call at some point.
    pub(crate) fn was_heard(&self, owner: &str) -> bool {
        self.with(|s| s.heard.contains_key(owner))
    }

    // ── Who is speaking ─────────────────────────────────────────────────────────────

    /// `owner` (`username`) started or stopped speaking: the page's event, when that changes
    /// whether the member speaks — two devices of theirs can be up for a moment.
    pub(crate) fn speaking(&self, owner: &str, username: &str, on: bool) -> Option<Value> {
        let changed = self.with(|s| {
            let speaks = |s: &State| s.speaking.values().any(|name| name == username);
            let before = speaks(s);
            if on {
                s.speaking.insert(owner.to_string(), username.to_string());
            } else {
                s.speaking.remove(owner);
            }
            speaks(s) != before
        });
        changed.then(|| json!({ "kind": "speaking", "username": username, "on": on }))
    }

    /// `owner`'s leg ended: whatever it was saying, it is not heard any more.
    pub(crate) fn silent(&self, owner: &str) -> Option<Value> {
        let username = self.with(|s| s.speaking.get(owner).cloned())?;
        self.speaking(owner, &username, false)
    }

    /// We started or stopped speaking.
    pub(crate) fn self_speaking(&self, on: bool) -> Value {
        self.with(|s| s.self_speaking = on);
        json!({ "kind": "speaking", "me": true, "on": on })
    }

    /// Whether `username` is speaking (for `call_status`), and whether we are.
    pub(crate) fn speaks(&self, username: &str) -> bool {
        self.with(|s| s.speaking.values().any(|name| name == username))
    }

    pub(crate) fn we_speak(&self) -> bool {
        self.with(|s| s.self_speaking)
    }

    /// `owner`'s leg dropped without a terminal: `username` is reconnecting until `until`.
    pub(crate) fn dropped(&self, owner: &str, username: &str, until: TokioInstant) {
        self.with(|s| {
            s.reconnecting.insert(
                owner.to_string(),
                Reconnecting {
                    username: username.to_string(),
                    until,
                },
            );
        });
    }

    /// When the next reconnecting member's window runs out, or a stream watched here has to
    /// be back.
    pub(crate) fn next_lapse(&self) -> Option<TokioInstant> {
        self.with(|s| {
            let windows = s.reconnecting.values().map(|r| r.until);
            windows.chain(s.watch.due()).min()
        })
    }

    /// The members whose window ran out by `now` without them coming back: no longer
    /// reconnecting, nor watched. Their usernames — less any of them in the call on another
    /// device.
    pub(crate) fn lapsed(&self, now: TokioInstant, in_call: &HashSet<String>) -> Vec<String> {
        self.with(|s| {
            s.watch.lapse(now);
            let mut gone: Vec<String> = Vec::new();
            s.reconnecting.retain(|_, r| {
                let lapsed = r.until <= now;
                if lapsed && !in_call.contains(&r.username) {
                    gone.push(r.username.clone());
                }
                !lapsed
            });
            gone.sort();
            gone.dedup();
            for username in &gone {
                s.watch.lost(username);
            }
            gone
        })
    }

    /// The members being brought back right now, by username (`call_status`).
    pub(crate) fn reconnecting(&self) -> Vec<String> {
        self.with(|s| {
            let mut names: Vec<String> = s
                .reconnecting
                .values()
                .map(|r| r.username.clone())
                .collect();
            names.sort();
            names.dedup();
            names
        })
    }
}

// ── The live stage, for the page's commands ─────────────────────────────────────────

/// The stage of the group call in progress, if it runs the media engine. The frame-channel
/// commands (`call_tile_room`, `call_frame_ack`) are synchronous and carry no call, and
/// must not wait on the session for every acknowledgement; the share-volume commands
/// likewise.
#[cfg(not(test))]
static LIVE: Mutex<Option<GroupStage>> = Mutex::new(None);

// (Tests have many calls beside each other, each on a thread of its own.)
#[cfg(test)]
thread_local! {
    static LIVE: Mutex<Option<GroupStage>> = const { Mutex::new(None) };
}

fn with_live<R>(f: impl FnOnce(&mut Option<GroupStage>) -> R) -> R {
    let f = |live: &Mutex<_>| f(&mut live.lock().unwrap_or_else(PoisonError::into_inner));
    #[cfg(not(test))]
    return f(&LIVE);
    #[cfg(test)]
    LIVE.with(f)
}

/// The live group call's stage (see [`LIVE`]).
pub(crate) fn live() -> Option<GroupStage> {
    with_live(|live| live.clone())
}

/// A call's hold on being the live stage: taken when the call is made, let go when the
/// call is — whichever way it ends, since every way drops the `GroupCallCtl`. Never lets go
/// of a newer call's.
struct Live(GroupStage);

impl Live {
    fn take(stage: &GroupStage) -> Live {
        with_live(|live| *live = Some(stage.clone()));
        Live(stage.clone())
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        with_live(|live| {
            if live.as_ref().is_some_and(|s| s.same(&self.0)) {
                *live = None;
                // Whatever share sound is still in the mixer plays at the 1:1 level again.
                crate::audio::set_group_share_gain(None);
            }
        });
    }
}

/// What a group call holds of its stage: the stage, and — for a call that runs the media
/// engine — its hold on being the live one.
#[derive(Default)]
pub(crate) struct CallStage {
    stage: GroupStage,
    _live: Option<Live>,
}

impl CallStage {
    /// The stage of a call that runs the group media engine, live from now.
    pub(crate) fn live(stage: GroupStage) -> CallStage {
        CallStage {
            _live: Some(Live::take(&stage)),
            stage,
        }
    }

    /// The stage of a voice-only call: never live (nothing reaches it from the page).
    pub(crate) fn voice(stage: GroupStage) -> CallStage {
        CallStage { stage, _live: None }
    }
}

impl std::ops::Deref for CallStage {
    type Target = GroupStage;
    fn deref(&self) -> &GroupStage {
        &self.stage
    }
}

impl std::fmt::Debug for CallStage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CallStage")
            .field("media", &self.stage.media())
            .finish()
    }
}

#[cfg(test)]
#[path = "group_stage_tests.rs"]
mod tests;
