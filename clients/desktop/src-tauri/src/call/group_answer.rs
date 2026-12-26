//! The answer to a group's ring, from the press to the relay having it.
//!
//! The claim of the device that picked up goes through the durable outbox, and what can happen to
//! it there is a group's what it is a 1:1 call's (`relay_busy`):
//!
//! * **It cannot be written to disk.** Then it is not to be posted either, not even once the disk
//!   has room again: the call is over on this device ([`withdraw`]), and an answer that went out
//!   later would bring its starter's word for a call nobody here is in.
//! * **The relay puts it off** for asking too much. The page says so, with the seconds
//!   ([`taken`]) — and so for the offers of a won answer ([`until_relay_takes`]).
//!
//! How long the starter may take to name the winner (`group_fallback`) counts from the moment the
//! relay has the claim. It used to count from the press: with the claim put off, or two slow links
//! between the two, the answer was given up while its winner was on the way, and this device came
//! in the long way round.

use std::collections::HashSet;
use std::time::Duration;

use tokio::time::Instant;

use super::relay_busy;
use crate::outbox::ControlKey;
use crate::*;

const LOOK: Duration = Duration::from_millis(100);
/// A claim that nobody has turned down and that does not get out: the network, or the relay, is
/// away. Then the answer is as good as undecided (`group_fallback`).
const STUCK: Duration = Duration::from_secs(6);
const NOT_ANSWERED: &str = "The relay is busy right now: your answer could not get through.";

/// The page is told that the answer waits for the relay, `left` more. (`None`: not any more.)
fn say(said: &mut u64, left: Option<Duration>) {
    let secs = left.map_or(0, |left| left.as_secs() + 1);
    if std::mem::replace(said, secs) != secs {
        eng().emit(
            "group_call",
            serde_json::json!({ "kind": "waiting", "what": "connect", "secs": secs }),
        );
    }
}

/// The answer to `offer`, sealed as `claim`, does not go out: what is queued of it is taken back,
/// and the call is over here. (It runs on without us, as after a ring we declined.)
pub(super) fn withdraw(s: &mut Session, offer: &PendingGroupOffer, claim: &HashSet<ControlKey>) {
    for (msg_id, mailbox) in claim {
        s.history.call_outbox_withdraw(msg_id, mailbox);
    }
    let expired = client_core::callstate::CallTerminalReason::Expired;
    record_call_terminal(s, &offer.call_instance, &offer.ring_id, expired);
    super::group_seen::ring_over(s, offer, false);
}

/// An answer that came to nothing, for whoever pressed it: the page, a headset, the system.
pub(super) fn failed(s: &mut Session, offer: (&str, &str), why: String) {
    let (group_id, ring_handle) = offer;
    crate::diag!("[group] our answer came to nothing: {why}");
    eng().end_system_call(ring_handle, telecom::cause::MISSED);
    log_group_call_event(s, group_id, "📞 Group call ended");
    let error = relay_busy::in_words(why);
    eng().emit(
        "group_call",
        serde_json::json!({ "kind": "ended", "error": error }),
    );
}

/// Wait until the relay has our answer `claim_nonce` to `call_instance`, or it is stuck on its
/// way: `true`, and its winner is waited for from now on. The page is told while the relay puts it
/// off. `false`: it was decided, ended, or could not get there before `until`, when it comes to
/// nothing.
pub(super) async fn taken(
    inner: &Arc<Mutex<Session>>,
    call_instance: &str,
    claim_nonce: &str,
    claim: &HashSet<ControlKey>,
    until: u64,
) -> bool {
    let (mut said, mut tried_since) = (0, Instant::now());
    loop {
        {
            let mut s = inner.lock().await;
            let ours = |c: &mut PendingGroupClaim| {
                c.won.is_none()
                    && c.claim_nonce == claim_nonce
                    && c.offer.call_instance == call_instance
            };
            if !s.group_claiming.as_mut().is_some_and(ours) {
                return false;
            }
            if !crate::outbox::still_queued(&s, claim) {
                say(&mut said, None);
                return true;
            }
            if let Some(at) = crate::outbox::put_off(claim) {
                tried_since = at;
                let left = at.saturating_duration_since(Instant::now());
                if now_secs() + left.as_secs() < until {
                    say(&mut said, Some(left));
                } else if let Some(pending) = s.group_claiming.take_if(ours) {
                    withdraw(&mut s, &pending.offer, claim);
                    let of = (&*pending.offer.group_id, &*pending.offer.ring_handle);
                    failed(&mut s, of, NOT_ANSWERED.into());
                    return false;
                }
            } else {
                say(&mut said, None);
                if tried_since.elapsed() > STUCK {
                    crate::diag!("[group] our answer does not get out: not waited for");
                    return true;
                }
            }
        }
        tokio::time::sleep(LOOK).await;
    }
}

/// The relay turned down every offer of our won answer for rate: wait until it takes them, the
/// page told, while `wanted`. `false`: not wanted any more, or not before `until`.
pub(super) async fn until_relay_takes<F, Fut>(client: &Client, until: u64, mut wanted: F) -> bool
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let at = Instant::now() + relay_busy::left(client);
    let mut said = 0;
    loop {
        let left = at.saturating_duration_since(Instant::now());
        if now_secs() + left.as_secs() >= until || !wanted().await {
            return false;
        }
        if left.is_zero() {
            say(&mut said, None);
            return true;
        }
        say(&mut said, Some(left));
        tokio::time::sleep(left.min(LOOK)).await;
    }
}
