//! Why system audio is not being taken app by app right now — remembered per media
//! session, and never carried into the next one.
//!
//! There are two reasons, and they are not alike:
//!
//! * **Broken**: the platform refused it — Windows' process loopback would not activate
//!   or captured nothing while others played, or the sound server refused every capture.
//!   Trying again would only fail again, with a gap in the share each time, so it holds
//!   for the rest of the session.
//! * **Waiting**: it is not *safe* for the moment — the call's own playout cannot be
//!   found on the sound server, so there is no telling it apart from anyone else's, or
//!   the server stopped answering. That is a state to wait out: it is looked at again
//!   while it lasts, and the moment the playout is found the share goes back to taking
//!   applications one by one.
//!
//! A *session* is one run of the call's media: a new call, and also a call resumed
//! after its connection dropped. Each starts with neither, and captures still winding
//! down from an older one (they linger a second and a half after their last poll) can
//! no longer report into it. Before this the "broken" switch was one process-wide flag
//! set by any pass and cleared only when a new call was bound: an output-device switch
//! inside Sona — which drops the playout before reopening it — or a reconnect, whose
//! old capture outlives its playout, left the rest of the call on the output device
//! and its canceller.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

/// The current session. Bumped at the start of every one.
static GENERATION: AtomicU64 = AtomicU64::new(0);

static STATE: Mutex<State> = Mutex::new(State::new());

/// What one session knows about why it is not taking applications one by one.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct State {
    generation: u64,
    broken: Option<String>,
    waiting: Option<String>,
    /// A look-again is running for this session's `waiting`.
    rechecking: bool,
}

/// What a report changed, for the caller to say and act on.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Change {
    Nothing,
    /// Newly broken for this session.
    Broken(String),
    /// Newly waiting; start looking again (no look is running yet).
    Waiting(String),
}

impl State {
    pub(super) const fn new() -> State {
        State {
            generation: 0,
            broken: None,
            waiting: None,
            rechecking: false,
        }
    }

    pub(super) fn start(&mut self, generation: u64) {
        *self = State {
            generation,
            ..State::new()
        };
    }

    pub(super) fn usable(&self) -> bool {
        self.broken.is_none() && self.waiting.is_none()
    }

    pub(super) fn waiting(&self, generation: u64) -> bool {
        self.generation == generation && self.waiting.is_some()
    }

    /// A pass of session `generation` found app by app impossible (`broken`) or unsafe
    /// for now (`waiting`). A pass of any other session changes nothing.
    pub(super) fn report(
        &mut self,
        generation: u64,
        broken: Option<String>,
        waiting: Option<String>,
    ) -> Change {
        if generation != self.generation {
            return Change::Nothing;
        }
        if let Some(why) = broken {
            if self.broken.is_none() {
                self.broken = Some(why.clone());
                return Change::Broken(why);
            }
            return Change::Nothing;
        }
        if let Some(why) = waiting {
            if self.waiting.is_none() {
                self.waiting = Some(why.clone());
                if !std::mem::replace(&mut self.rechecking, true) {
                    return Change::Waiting(why);
                }
            }
        }
        Change::Nothing
    }

    /// The look-again found the playout. True if that ended a wait of this session.
    pub(super) fn found_again(&mut self, generation: u64) -> bool {
        if generation != self.generation {
            return false;
        }
        self.rechecking = false;
        self.waiting.take().is_some()
    }

    /// The look-again stopped without finding it: the share's system audio was switched
    /// off, or the session ended. Nothing is waited on any more — the next share starts
    /// app by app again, with the grace to protect it — since while the output device
    /// stands in nobody else is watching for the playout to come back.
    pub(super) fn stopped_looking(&mut self, generation: u64) {
        if generation == self.generation {
            self.rechecking = false;
            self.waiting = None;
        }
    }
}

fn state<T>(f: impl FnOnce(&mut State) -> T) -> T {
    let mut g = match STATE.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    f(&mut g)
}

/// A media session has started — a new call, or a dropped one resumed. Returns its
/// generation, which every capture it starts carries.
pub(crate) fn session_started() -> u64 {
    let generation = GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    state(|s| s.start(generation));
    generation
}

pub(super) fn generation() -> u64 {
    GENERATION.load(Ordering::SeqCst)
}

/// Neither broken nor waiting, in the current session.
pub(super) fn usable() -> bool {
    state(|s| s.usable())
}

pub(super) fn waiting(generation: u64) -> bool {
    state(|s| s.waiting(generation))
}

pub(super) fn report(generation: u64, broken: Option<String>, waiting: Option<String>) -> Change {
    state(|s| s.report(generation, broken, waiting))
}

pub(super) fn found_again(generation: u64) -> bool {
    state(|s| s.found_again(generation))
}

pub(super) fn stopped_looking(generation: u64) {
    state(|s| s.stopped_looking(generation))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(generation: u64) -> State {
        let mut s = State::new();
        s.start(generation);
        s
    }

    #[test]
    fn a_wait_is_looked_at_again_and_ends_when_the_playout_is_back() {
        let mut s = session(1);
        assert!(s.usable());
        assert_eq!(
            s.report(1, None, Some("playout missing".into())),
            Change::Waiting("playout missing".into())
        );
        assert!(!s.usable() && s.waiting(1));
        // A second pass while waiting starts no second look.
        assert_eq!(s.report(1, None, Some("still".into())), Change::Nothing);
        assert!(s.found_again(1));
        assert!(s.usable(), "found again: back to app by app");
        // And it can wait again later in the same session, with a fresh look.
        assert_eq!(
            s.report(1, None, Some("gone again".into())),
            Change::Waiting("gone again".into())
        );
    }

    #[test]
    fn broken_holds_for_the_session_and_not_a_moment_longer() {
        let mut s = session(4);
        assert_eq!(
            s.report(4, Some("refused".into()), None),
            Change::Broken("refused".into())
        );
        assert!(!s.usable());
        assert!(
            !s.found_again(4) && !s.usable(),
            "a look-again does not mend it"
        );
        // A resumed call, or the next one, is a new session.
        s.start(5);
        assert!(s.usable());
    }

    /// The capture of a session that ended — still winding down after a reconnect, or
    /// after a call that was redialled at once — reports nothing into the next one.
    #[test]
    fn an_old_sessions_capture_cannot_set_the_new_one_aside() {
        let mut s = session(7);
        assert_eq!(s.report(6, Some("old".into()), None), Change::Nothing);
        assert_eq!(s.report(6, None, Some("old".into())), Change::Nothing);
        assert!(s.usable());
        s.report(7, None, Some("now".into()));
        assert!(!s.found_again(6), "nor end its wait");
        assert!(!s.usable());
        s.stopped_looking(6);
        assert_eq!(s.report(7, None, Some("again".into())), Change::Nothing);
    }

    /// The share stopped while waiting: the next share of the same call starts app by
    /// app again — there is nobody left looking who could end the wait.
    #[test]
    fn a_share_stopped_while_waiting_leaves_nothing_waiting() {
        let mut s = session(2);
        s.report(2, None, Some("missing".into()));
        s.stopped_looking(2);
        assert!(s.usable() && !s.waiting(2));
        assert_eq!(
            s.report(2, None, Some("missing".into())),
            Change::Waiting("missing".into()),
            "and a wait after that is looked at again"
        );
    }
}
