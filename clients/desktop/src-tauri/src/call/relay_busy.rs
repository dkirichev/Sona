//! A call pressed while the relay turns this device away for asking too much (`429`).
//!
//! That is "later", not "no" (`client_core::patience`): the relay counts by the minute and says
//! when it will listen again. A message waits that out by itself; a call used to fail there
//! with "server returned status 429". Now the press stands: the page says that the relay is
//! busy and when it will ring, and it rings the moment it may — a new offer, for a ring lasts
//! from its offer on and the refused one's time would be mostly gone. The user can hang up
//! meanwhile. Past [`GIVE_UP`] the call fails, in words.
//!
//! **An answer** waits as patiently: the claim of the device that picked up, and the caller's word
//! that it is the one. Both go when the relay takes them (`outbox`), and both ends' pages say
//! why nothing happens until then ([`answer_waits`], [`winner_waits`]). Not for longer than it
//! can come to anything: a caller takes an answer until its ring has run out, and one that
//! cannot get there before is given up as soon as that is known.

use std::collections::HashSet;
use std::time::Duration;

use client_core::ClientError;
use tokio::time::Instant;

use crate::outbox::ControlKey;
use crate::*;

/// The longest a pressed call waits to ring. The relay's window is a minute, so this is the end
/// of it with room to spare; nobody is still looking at a call button after that.
pub(super) const GIVE_UP: Duration = Duration::from_secs(75);
/// Without word from the relay on when.
const UNSAID: Duration = Duration::from_secs(5);
/// Past the time it named: its window is a whole-second one.
const MARGIN: Duration = Duration::from_millis(300);

/// How often what waits is looked at.
const LOOK: Duration = Duration::from_millis(200);

const SAID: &str = "The relay is busy right now. Try again in a minute.";
const NOT_ANSWERED: &str = "The relay is busy right now: your answer could not get through.";

/// Whether `error` (a [`ClientError`] as the call paths carry it) is the relay's "later".
pub(super) fn refused(error: &str) -> bool {
    error == ClientError::Status(429).to_string() || error.contains("429 Too Many Requests")
}

/// `error` as the user is told it.
pub(super) fn in_words(error: String) -> String {
    if refused(&error) {
        SAID.into()
    } else if error.contains(crate::outbox::NOT_SAVED) {
        crate::outbox::NOT_SAVED.into()
    } else {
        error
    }
}

/// How long until the relay takes requests again, as far as it has said.
pub(crate) fn left(client: &Client) -> Duration {
    client.rate_refusal_left().unwrap_or(UNSAID) + MARGIN
}

/// Wait until the relay will take the call, telling the page (`event`, kind `waiting`) how long
/// it is every second. `Err` when that is past `give_up`, or as soon as `wanted` says that the
/// call is not wanted any more.
pub(super) async fn wait<F, Fut>(
    client: &Client,
    event: &str,
    give_up: Instant,
    mut wanted: F,
) -> Result<(), String>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let until = Instant::now() + left(client);
    if until > give_up {
        return Err(SAID.into());
    }
    crate::diag!(
        "[call] the relay turned the offers away for rate: ringing in {:?}",
        until - Instant::now()
    );
    let mut said = None;
    loop {
        if !wanted().await {
            return Err("the call was given up while it waited to ring".into());
        }
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(());
        }
        let secs = left.as_secs() + 1;
        if said != Some(secs) {
            said = Some(secs);
            eng().emit(
                event,
                serde_json::json!({ "kind": "waiting", "secs": secs }),
            );
        }
        tokio::time::sleep(left.min(Duration::from_millis(200))).await;
    }
}

/// What the page was told of an answer that waits for the relay: a line a second, and one that it
/// is over.
#[derive(Default)]
struct Said(u64);

impl Said {
    fn waits(&mut self, left: Duration) {
        self.say(left.as_secs() + 1);
    }

    fn over(&mut self) {
        self.say(0);
    }

    fn say(&mut self, secs: u64) {
        if std::mem::replace(&mut self.0, secs) != secs {
            eng().emit(
                "call",
                serde_json::json!({ "kind": "waiting", "what": "connect", "secs": secs }),
            );
        }
    }
}

/// The call `call_instance_id` was answered here with `claim`, which the relay may put off: the
/// page is told while it does. Its caller takes no answer after `until` (this device's clock),
/// so if the relay takes none before, the call is over here, and the user hears why.
pub(super) async fn answer_waits(
    inner: &Arc<Mutex<Session>>,
    call_instance_id: &str,
    claim: &HashSet<ControlKey>,
    until: u64,
) {
    let mut said = Said::default();
    loop {
        tokio::time::sleep(LOOK).await;
        let mut s = inner.lock().await;
        let ours = |p: &mut PendingClaim| p.offer.call_instance_id == call_instance_id;
        if !s.claiming.as_mut().is_some_and(ours) {
            return; // won, lost, hung up or over
        }
        if !crate::outbox::still_queued(&s, claim) {
            said.over();
            return;
        }
        let Some(at) = crate::outbox::put_off(claim) else {
            said.over();
            continue;
        };
        let left = at.saturating_duration_since(Instant::now());
        if now_secs() + left.as_secs() < until {
            said.waits(left);
            continue;
        }
        if let Some(pending) = s.claiming.take_if(ours) {
            crate::diag!("[call] the relay takes our answer in {left:?}: too late, given up");
            unanswerable(&mut s, &pending.offer, claim, NOT_ANSWERED);
        }
        return;
    }
}

/// The answer to `offer`, sealed as `claim`, cannot get to the caller, and is not to any more: the
/// call is over on this device — for the system, in the thread and on the page, which says `why`.
/// (Our other devices ring on: they may be luckier.)
pub(super) fn unanswerable(
    s: &mut Session,
    offer: &PendingOffer,
    claim: &HashSet<ControlKey>,
    why: &str,
) {
    for (msg_id, mailbox) in claim {
        s.history.call_outbox_withdraw(msg_id, mailbox);
    }
    eng().end_system_call(&offer.ring_handle, telecom::cause::MISSED);
    let (call, offer_id) = (&offer.call_instance_id, &offer.offer_id);
    let expired = client_core::callstate::CallTerminalReason::Expired;
    record_call_terminal(s, call, offer_id, expired);
    log_call_event(s, &offer.peer_key, "📞 Call ended");
    eng().emit("call", serde_json::json!({ "kind": "ended", "error": why }));
}

/// The caller's word to the device that won its call, `winner`, is on its way: give that device
/// `time` to come into the call's room, not counting what the relay puts the word off. The page
/// is told of that meanwhile. `false`: the call is over before.
pub(super) async fn winner_waits(
    inner: &Arc<Mutex<Session>>,
    call_id: &str,
    winner: &HashSet<ControlKey>,
    time: Duration,
) -> bool {
    let (mut left, mut said) = (time, Said::default());
    while !left.is_zero() {
        let step = left.min(LOOK);
        tokio::time::sleep(step).await;
        let Some(at) = crate::outbox::put_off(winner) else {
            said.over();
            left -= step;
            continue;
        };
        let s = inner.lock().await;
        if !s.call.as_ref().is_some_and(|c| c.call_id == call_id) {
            return false;
        }
        said.waits(at.saturating_duration_since(Instant::now()));
    }
    true
}
