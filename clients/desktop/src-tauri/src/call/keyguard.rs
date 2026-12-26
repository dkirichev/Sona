//! The phone's own lock, opened for an answer: that is a person proving themselves, and Sona
//! does not ask for the same PIN a second time.
//!
//! Answer is pressed in front of the lock screen, on a window of ours (`CallActivity`). That
//! window asks the system to take the lock screen down, and the system asks for the PIN, the
//! pattern or the finger. What came of it is told here, by a direct call from that window, under
//! the number of the press ([`said`]); the answer that press gave ([`PendingUnlock::press`]) has
//! it looked up ([`before_the_prompt`]).
//!
//! It counts for that one answer and for nothing else:
//!
//! * only where the phone really asked: a lock screen that a swipe opens, or one that a trusted
//!   device holds open, proves nobody ([`Outcome::NothingAsked`]), and the check of before stays;
//! * only for the call it was given for: the mark is on its [`PendingUnlock`] and goes with it.
//!   `last_presence_ok` is not touched, because changes to the account go by that one, and
//!   unlocking a phone to take a call must not allow any;
//! * a vault that is locked still has to be opened.

use crate::*;
use std::sync::OnceLock;
use std::time::Duration;
use tokio::sync::watch;

/// How long a window that was started to ask the lock screen may take until it does. (The system
/// may not have shown it at all; then the check comes without one.)
const ASKS_WITHIN: Duration = Duration::from_secs(3);
/// How often the lock screen itself is looked at, where nobody says what became of it.
const LOOK_AGAIN: Duration = Duration::from_millis(500);

/// What the window says of the lock screen. The numbers are `CallActivity.kt`'s.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// It is being asked to go: whoever holds the phone is looking at the system's own prompt.
    Asked,
    /// It is gone, and the phone was locked for real: somebody proved themselves to it.
    Proved,
    /// It is gone (or could not be asked), and nobody had to prove anything.
    NothingAsked,
    /// Backed out of, or refused: it is still up.
    Stays,
}

impl Outcome {
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(crate) fn from_code(code: i32) -> Option<Outcome> {
        match code {
            0 => Some(Outcome::Asked),
            1 => Some(Outcome::Proved),
            2 => Some(Outcome::NothingAsked),
            3 => Some(Outcome::Stays),
            _ => None,
        }
    }
}

/// The last press that had a lock screen before it, and what became of that. One is enough: a
/// device holds one answer at a time.
fn last() -> &'static watch::Sender<(i64, Option<Outcome>)> {
    static LAST: OnceLock<watch::Sender<(i64, Option<Outcome>)>> = OnceLock::new();
    LAST.get_or_init(|| watch::channel((0, None)).0)
}

/// The window that was given `press` says what the lock screen does. Presses are counted up, and
/// what is late about an older one is nobody's news; what a press came to stays what it came to.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub(crate) fn said(press: i64, outcome: Outcome) {
    let taken = press > 0
        && last().send_if_modified(|(of, was)| {
            let news = press > *of || (press == *of && *was == Some(Outcome::Asked));
            if news {
                (*of, *was) = (press, Some(outcome));
            }
            news
        });
    if taken {
        crate::diag!("[call] the lock screen, asked for an answer: {outcome:?}");
    }
}

/// Whether the answer still has to be asked about once the lock screen has had its say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Next {
    /// The phone's own lock was opened for this answer, and it is marked so.
    Vouched,
    /// Ask, as before.
    Prompt,
    /// The answer is not waiting any more.
    Over,
}

/// Wait for the lock screen before anybody is prompted: a prompt that is up already when the PIN
/// has just been typed is the second question this is here to spare them. Bounded by the answer's
/// own deadline.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub(crate) async fn before_the_prompt(
    inner: &Arc<Mutex<Session>>,
    call_instance_id: &str,
    deadline: u64,
) -> Next {
    let mut rx = last().subscribe();
    let asked_by = tokio::time::Instant::now() + ASKS_WITHIN;
    let mut gone_since = None;
    loop {
        if now_secs() >= deadline {
            return Next::Over;
        }
        let press = {
            let s = inner.lock().await;
            let pending = s.pending_unlock.as_ref();
            match pending.filter(|p| p.call_instance_id == call_instance_id) {
                Some(pending) => pending.press,
                None => return Next::Over,
            }
        };
        let (of, outcome) = *rx.borrow_and_update();
        // (Our press is over for good once another one is asked about.)
        match outcome.filter(|_| of == press) {
            Some(Outcome::Proved) => return vouch(inner, call_instance_id, press).await,
            Some(Outcome::NothingAsked) => return Next::Prompt,
            None if press == 0 || of > press => return Next::Prompt,
            None if tokio::time::Instant::now() >= asked_by => return Next::Prompt,
            None => {}
            // Being asked, or refused. Gone all the same, and nobody said so: the window that
            // was to say it is not there any more, or they unlocked the phone by themselves.
            // (With a moment for the word of it, which comes when the lock screen has left.)
            Some(Outcome::Asked | Outcome::Stays) => {
                if notifier::device_locked() {
                    gone_since = None;
                } else if gone_since.replace(()).is_some() {
                    return Next::Prompt;
                }
            }
        }
        let _ = tokio::time::timeout(LOOK_AGAIN, rx.changed()).await;
    }
}

/// Mark the answer `press` gave as one the phone's own lock was opened for.
async fn vouch(inner: &Arc<Mutex<Session>>, call_instance_id: &str, press: i64) -> Next {
    let mut s = inner.lock().await;
    let pending = s
        .pending_unlock
        .as_mut()
        .filter(|p| p.call_instance_id == call_instance_id && p.press == press);
    let Some(pending) = pending else {
        return Next::Over;
    };
    pending.vouched = true;
    crate::diag!("[call] the phone was unlocked for this answer: nobody is asked again");
    Next::Vouched
}
