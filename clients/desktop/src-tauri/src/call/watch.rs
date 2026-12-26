//! What is watched in a 1:1 call: the peer's camera or its screen, one at a time, or nothing —
//! as in a group call (`call::group_watch`) — and what each side has of the other's meanwhile.
//!
//! The person's click decides it ([`call_watch`]). The engine asks the peer for that stream and
//! shows its frames only (`client_core::media::watch`); of whatever else is on, the page gets a
//! very blurry preview, renewed every two minutes. One [`CallWatch`] per call, beside its switches: a
//! session that resumes the call, and both of the app's windows, go on with the same choice. A
//! new call begins with nothing watched.

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use client_core::media::preview::Preview;
use client_core::media::watch::OneWatch;
use client_core::media::Track;
use serde_json::{json, Value};

use super::group_stage::stream_kind;
use crate::*;

/// How long the peer of a call that is back has to say that the stream watched is still on.
const BACK_WITHOUT: Duration = Duration::from_secs(10);

#[derive(Default)]
struct State {
    /// What the page was last told is watched.
    now: Option<Track>,
    /// Which of ours the peer says it watches: camera, screen.
    watched: [bool; 2],
    /// The latest preview of the peer's camera and of its screen, while each is on.
    previews: [Option<Value>; 2],
    /// Counts the call's drops: a wait begun before one is not for the session after it.
    drops: u32,
}

/// See the module docs.
#[derive(Clone, Default)]
pub(crate) struct CallWatch {
    engine: OneWatch,
    state: Arc<Mutex<State>>,
}

fn slot(track: Track) -> Option<usize> {
    match track {
        Track::Camera => Some(0),
        Track::Screen => Some(1),
        Track::ScreenAudio | Track::Control => None,
    }
}

fn watched_event(track: Track, on: bool) -> Value {
    json!({ "kind": "watched", "stream": stream_kind(track), "on": on })
}

/// The page's `preview` event, of a group's member (`username`) or of the 1:1 peer.
pub(crate) fn preview_event(username: Option<&str>, track: Track, preview: Preview) -> Value {
    let mut event = json!({
        "kind": "preview",
        "stream": stream_kind(track),
        "aspect": f64::from(preview.aspect) / 100.0,
        "data": preview.data,
    });
    if let Some(username) = username {
        event["username"] = username.into();
    }
    event
}

impl CallWatch {
    /// Over what the engine reads (`MediaToggles::watch`).
    pub(crate) fn over(engine: OneWatch) -> CallWatch {
        CallWatch {
            engine,
            state: Arc::default(),
        }
    }

    /// The watch of the call that a session joining `call_id` resumes.
    pub(crate) fn of_resume(s: &Session, call_id: &str) -> CallWatch {
        s.resuming
            .as_ref()
            .filter(|r| r.call_id == call_id)
            .map(|r| r.rc.media.watch.clone())
            .unwrap_or_default()
    }

    fn with<T>(&self, f: impl FnOnce(&mut State) -> T) -> T {
        f(&mut self.state.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// Watch `track` and nothing else, or nothing. The page's `watching`, if that is a change;
    /// `why`, for nothing: `"user"`, or `"stopped"` by the peer.
    fn set(&self, track: Option<Track>, why: &str) -> Option<Value> {
        self.with(|s| {
            if s.now == track {
                return None;
            }
            s.now = track;
            self.engine.set(track);
            let mut event = json!({ "kind": "watching", "stream": track.and_then(stream_kind) });
            if track.is_none() {
                event["reason"] = why.into();
            }
            Some(event)
        })
    }

    /// The peer's `track` went on or off. Off, it is not watched any more.
    fn track(&self, track: Track, on: bool) -> Option<Value> {
        let slot = slot(track).filter(|_| !on)?;
        self.with(|s| s.previews[slot] = None);
        (self.with(|s| s.now) == Some(track))
            .then(|| self.set(None, "stopped"))
            .flatten()
    }

    /// A preview of the peer's `track`: the page's event.
    fn preview(&self, track: Track, preview: Preview) -> Option<Value> {
        let slot = slot(track)?;
        let event = preview_event(None, track, preview);
        self.with(|s| {
            s.previews[slot] = Some(event.clone());
            (s.now != Some(track)).then_some(event)
        })
    }

    /// The peer watches our `track`, or not any more.
    fn peer_watches(&self, track: Track, on: bool) -> Option<Value> {
        let slot = slot(track)?;
        let was = self.with(|s| std::mem::replace(&mut s.watched[slot], on));
        (was != on).then(|| watched_event(track, on))
    }

    /// The call dropped: what was watched stays so, for when it is back; the peer has nothing
    /// of ours meanwhile, nor we of theirs.
    fn dropped(&self) -> Vec<Value> {
        self.with(|s| {
            s.previews = Default::default();
            s.drops += 1;
        });
        [Track::Camera, Track::Screen]
            .into_iter()
            .filter_map(|track| self.peer_watches(track, false))
            .collect()
    }

    /// For `call_status`: `watching`, `watched` and `previews`.
    pub(crate) fn status(&self) -> (Value, Value, Value) {
        self.with(|s| {
            let ours = [Track::Camera, Track::Screen];
            let watched = ours.iter().zip(s.watched).filter(|(_, on)| *on);
            (
                json!(s.now.and_then(stream_kind)),
                watched.map(|(t, _)| json!(stream_kind(*t))).collect(),
                s.previews.iter().flatten().cloned().collect(),
            )
        })
    }
}

fn tell(events: impl IntoIterator<Item = Value>) {
    for event in events {
        eng().emit("call", event);
    }
}

/// What the event pump of one session of the call (`call::engine`) works with.
pub(crate) struct Peer {
    pub(crate) watch: CallWatch,
    /// Their camera and their screen are on.
    pub(crate) camera: Arc<AtomicBool>,
    pub(crate) screen: Arc<AtomicBool>,
}

impl Peer {
    fn flag(&self, track: Track) -> Option<&Arc<AtomicBool>> {
        slot(track).map(|slot| [&self.camera, &self.screen][slot])
    }

    /// They turned a track on or off (`MediaEvent::PeerTrack`). `met`: when they were first
    /// heard, for the sound of it.
    pub(crate) fn track(&self, met: Option<tokio::time::Instant>, track: Track, on: bool) {
        let name = match (stream_kind(track), track) {
            (Some(name), _) => name,
            (None, Track::ScreenAudio) => "screen_audio",
            (None, _) => return,
        };
        if let Some(flag) = self.flag(track).filter(|f| !f.swap(on, Relaxed) && on) {
            let flag = flag.clone();
            super::sounds::came_on(met, track, move || flag.load(Relaxed));
        }
        tell([json!({ "kind": "peer_track", "track": name, "on": on })]);
        tell(self.watch.track(track, on));
    }

    pub(crate) fn preview(&self, track: Track, preview: Preview) {
        tell(self.watch.preview(track, preview));
    }

    pub(crate) fn watches(&self, track: Track, on: bool) {
        tell(self.watch.peer_watches(track, on));
    }

    /// The peer is heard (again). A stream that was watched when the call dropped, and that
    /// they do not say is on by and by, was switched off meanwhile.
    pub(crate) fn heard(&self) {
        let Some(track) = self.watch.with(|s| s.now) else {
            return;
        };
        let Some(flag) = self.flag(track).cloned() else {
            return;
        };
        let (watch, drops) = (self.watch.clone(), self.watch.with(|s| s.drops));
        eng().spawn(async move {
            tokio::time::sleep(BACK_WITHOUT).await;
            tell(watch.not_back(track, drops, flag.load(Relaxed)));
        });
    }

    /// The call lost its media and is to be resumed. Their streams went with it, and a session
    /// that ends says nothing about them: their tiles come down now — the resumed session
    /// starts with none, which is what `call_status` reports — and come back with their tracks,
    /// instead of freezing on a last frame until the page's stale-tile reaper notices.
    pub(crate) fn dropped(&self) {
        for track in [Track::Camera, Track::Screen] {
            if self.flag(track).is_some_and(|on| on.swap(false, Relaxed)) {
                media_shell::peer_track_off(&eng().media_ui, track);
                let name = stream_kind(track);
                tell([json!({ "kind": "peer_track", "track": name, "on": false })]);
            }
        }
        tell(self.watch.dropped());
    }
}

impl CallWatch {
    /// Heard for a while since drop number `drops`: `track` was watched then, and is `on` now.
    fn not_back(&self, track: Track, drops: u32, on: bool) -> Option<Value> {
        let waits = self.with(|s| s.drops == drops && s.now == Some(track));
        (waits && !on).then(|| self.set(None, "stopped")).flatten()
    }
}

/// Watch the peer's camera or its screen in the 1:1 call (`stream`: `"camera"` or `"screen"`),
/// whatever was watched until now ending in the same step — or, with none, nothing. Answers
/// what is watched now. The page is sent no frame of anything else.
#[tauri::command]
pub async fn call_watch(
    state: tauri::State<'_, AppState>,
    stream: Option<String>,
) -> Result<Value, String> {
    let (event, stream) = set_watched(&*state.inner.lock().await, stream.as_deref())?;
    tell(event);
    Ok(json!({ "stream": stream }))
}

/// The change itself: the page's event, if it is one, and what is watched now.
fn set_watched(s: &Session, stream: Option<&str>) -> Result<(Option<Value>, Value), String> {
    let track = match stream {
        None => None,
        Some("camera") => Some(Track::Camera),
        Some("screen") => Some(Track::Screen),
        Some(_) => return Err("unknown stream".into()),
    };
    let waiting = s.reconnect.as_ref().or(s.resuming.as_ref().map(|r| &r.rc));
    let watch = match (&s.call, waiting) {
        (Some(call), _) => {
            let on = match track {
                Some(Track::Camera) => call.peer_camera.load(Relaxed),
                Some(_) => call.peer_screen.load(Relaxed),
                None => true,
            };
            if !on && call.media.watch.with(|s| s.now) != track {
                return Err(match track {
                    Some(Track::Camera) => "Their camera is off.",
                    _ => "They are not sharing their screen any more.",
                }
                .into());
            }
            &call.media.watch
        }
        // (Nothing of theirs is on while the call is away; what was watched can be let go.)
        (None, Some(rc)) if track.is_none() => &rc.media.watch,
        _ => return Err("There is no call.".into()),
    };
    let event = watch.set(track, "user");
    Ok((event, watch.status().0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::call::system::tests::a_call;

    fn watching(stream: &str) -> Value {
        json!({ "kind": "watching", "stream": stream })
    }
    fn nothing(why: &str) -> Value {
        json!({ "kind": "watching", "stream": null, "reason": why })
    }
    fn a_preview() -> Preview {
        Preview {
            aspect: 178,
            data: "AAAA".into(),
        }
    }

    #[test]
    fn one_at_a_time_of_what_is_on_and_ended_by_the_peer() {
        let mut s = Session::default();
        assert!(set_watched(&s, Some("camera")).is_err(), "no call");
        let call = a_call("ring", "room");
        let (watch, engine) = (call.media.watch.clone(), call.media.toggles.watch.clone());
        let (camera, screen) = (call.peer_camera.clone(), call.peer_screen.clone());
        s.call = Some(call);
        assert!(set_watched(&s, Some("camera")).is_err(), "it is off");
        camera.store(true, Relaxed);
        screen.store(true, Relaxed);
        assert!(set_watched(&s, Some("microphone")).is_err());
        let click = |stream| set_watched(&s, stream).unwrap();
        assert_eq!(
            click(Some("camera")),
            (Some(watching("camera")), json!("camera"))
        );
        assert_eq!(engine.get(), Some(Track::Camera));
        assert_eq!(click(Some("camera")).0, None, "no change");
        assert_eq!(click(Some("screen")).0, Some(watching("screen")));
        assert_eq!(engine.get(), Some(Track::Screen), "not both");
        assert_eq!(click(None), (Some(nothing("user")), Value::Null));
        assert_eq!(engine.get(), None);
        // The peer turns off what is not watched, then what is.
        click(Some("screen"));
        assert_eq!(watch.track(Track::Camera, false), None);
        assert_eq!(watch.track(Track::ScreenAudio, false), None);
        assert_eq!(watch.track(Track::Screen, false), Some(nothing("stopped")));
        assert_eq!((engine.get(), watch.status().0), (None, Value::Null));
    }

    #[test]
    fn the_page_has_the_latest_previews_and_who_watches_ours() {
        let w = CallWatch::default();
        let event = json!({
            "kind": "preview", "stream": "screen", "aspect": 1.78, "data": "AAAA",
        });
        assert_eq!(w.preview(Track::Screen, a_preview()), Some(event.clone()));
        assert_eq!(w.status().2, json!([event]));
        w.set(Some(Track::Screen), "user");
        assert_eq!(w.preview(Track::Screen, a_preview()), None, "watched");
        w.track(Track::Screen, false);
        assert_eq!(w.status().2, json!([]), "it is off");
        assert_eq!(
            w.peer_watches(Track::Camera, true),
            Some(json!({ "kind": "watched", "stream": "camera", "on": true }))
        );
        assert_eq!(w.peer_watches(Track::Camera, true), None);
        assert_eq!(w.status().1, json!(["camera"]));
        assert_eq!(w.dropped(), [watched_event(Track::Camera, false)]);
        assert_eq!(w.status().1, json!([]));
    }

    #[test]
    fn it_holds_over_a_dropped_call_unless_the_stream_does_not_come_back() {
        let call = crate::call::switches::CallMedia::inert();
        call.watch.set(Some(Track::Camera), "user");
        call.watch.preview(Track::Camera, a_preview());
        call.watch.dropped();
        assert_eq!(call.watch.status().2, json!([]));
        // The resumed session's engine asks for it by itself.
        assert!(call.resumed_toggles().watch.is(Track::Camera));
        let w = call.watch.clone();
        assert_eq!(
            w.not_back(Track::Camera, 0, false),
            None,
            "an earlier drop's"
        );
        assert_eq!(w.not_back(Track::Camera, 1, true), None, "it is back");
        let over = Some(nothing("stopped"));
        assert_eq!(w.not_back(Track::Camera, 1, false), over);
        // And a new call begins with nothing.
        let next = crate::call::switches::CallMedia::inert();
        assert_eq!(next.toggles.watch.get(), None);
    }
}
