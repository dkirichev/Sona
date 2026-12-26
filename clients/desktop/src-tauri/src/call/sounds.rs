//! Which news of a call makes a sound ([`crate::audio::cue`]).
//!
//! Everybody in the call hears it, whoever pressed included, in a 1:1 call as in a group's: a
//! camera came on, a screen is shared, somebody muted themselves or is live again.
//!
//! Not what was so already when we met them (whoever comes into a call would hear one for every
//! camera in it), and not what is back after a dropped connection.

use std::time::Duration;

use client_core::media::Track;
use tokio::time::Instant;

use super::switches::Mute;
use crate::audio::cue::{Cue, CUES};

/// What a member has on is told within moments of meeting them, on a slow line within this.
const MEETING: Duration = Duration::from_secs(3);
/// How long a camera or a screen is on before it is worth a sound.
const SETTLED: Duration = Duration::from_millis(300);

fn sound_of(track: Track) -> Option<Cue> {
    match track {
        Track::Camera => Some(Cue::Camera),
        Track::Screen => Some(Cue::Screen),
        Track::ScreenAudio | Track::Control => None,
    }
}

/// The sound of `track` coming on at somebody first heard at `met`, if it is news at `now`.
fn begun(met: Option<Instant>, track: Track, now: Instant) -> Option<Cue> {
    sound_of(track).filter(|_| met.is_some_and(|met| now.saturating_duration_since(met) >= MEETING))
}

/// The sound of a member's microphone, known to be muted (or not) before and now.
fn turned(was: Option<bool>, now: Option<bool>) -> Option<Cue> {
    let muted = now.filter(|now| was.is_some_and(|was| was != *now))?;
    Some(if muted { Cue::Muted } else { Cue::Live })
}

/// We turned `track` on. `still`: whether it is.
pub(crate) fn ours_on(track: Track, still: impl Fn() -> bool + Send + 'static) {
    if let Some(cue) = sound_of(track) {
        once_settled(cue, still);
    }
}

/// `cue`, if it is so for a moment: a camera that cannot be opened goes off again at once.
fn once_settled(cue: Cue, still: impl Fn() -> bool + Send + 'static) {
    crate::eng().spawn(async move {
        tokio::time::sleep(SETTLED).await;
        if still() {
            CUES.play(cue);
        }
    });
}

/// What is known of a member's microphone changed.
pub(crate) fn mic(was: Option<bool>, now: Option<bool>) {
    if let Some(cue) = turned(was, now) {
        CUES.play(cue);
    }
}

/// Somebody first heard at `met` turned `track` on. `still`: whether it is.
pub(crate) fn came_on(
    met: Option<Instant>,
    track: Track,
    still: impl Fn() -> bool + Send + 'static,
) {
    if let Some(cue) = begun(met, track, Instant::now()) {
        once_settled(cue, still);
    }
}

/// The user pressed mute, or unmute.
pub(crate) fn press(mute: &Mute, muted: bool) {
    if mute.user() != muted {
        CUES.play(if muted { Cue::Muted } else { Cue::Live });
    }
    mute.set_user(muted);
    crate::callwin::muted(muted); // the call's other window shows it too
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_was_on_when_we_met_is_not_news_and_what_comes_on_later_is() {
        let met = Instant::now();
        assert_eq!(begun(None, Track::Camera, met), None, "not met yet");
        let soon = met + Duration::from_millis(900);
        assert_eq!(begun(Some(met), Track::Camera, soon), None);
        let later = met + Duration::from_secs(4);
        assert_eq!(begun(Some(met), Track::Camera, later), Some(Cue::Camera));
        assert_eq!(begun(Some(met), Track::Screen, later), Some(Cue::Screen));
        // The share's sound comes with the share: one sound for both.
        assert_eq!(begun(Some(met), Track::ScreenAudio, later), None);
    }

    #[test]
    fn a_member_who_mutes_is_heard_and_one_met_muted_or_lost_is_not() {
        assert_eq!(turned(Some(false), Some(true)), Some(Cue::Muted));
        assert_eq!(turned(Some(true), Some(false)), Some(Cue::Live));
        for (was, now) in [(None, Some(true)), (None, Some(false)), (Some(true), None)] {
            assert_eq!(turned(was, now), None, "{was:?} to {now:?}");
        }
        assert_eq!(turned(Some(true), Some(true)), None, "said again");
    }
}
