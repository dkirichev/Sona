//! A 1:1 call that rang while this device was in another one (or ringing for another).
//!
//! It never rings here: the caller is told this device is busy and that is all the user of
//! this device used to know of it, or rather did not — no chat line, no notification. Now it
//! leaves what a ring nobody answered leaves: "📞 Missed call" in the caller's thread, and the
//! missed-call notification.
//!
//! When it is missed depends on who else could have taken it. With no other device on our
//! account the call is over as soon as we say busy. Otherwise our other devices ring on, and
//! this one learns the outcome as a ringing device does: answered or declined on one of
//! them, it was not missed; the caller gave up, or the ring ran out, it was.

use client_core::callstate::CallTerminalReason;

use crate::*;

/// How long past the ring's end its outcome is waited for: the caller takes an answer given
/// at the last moment ([`RING_ANSWER_GRACE_SECS`]) and then says how the call ended, which has
/// to reach us. Only a caller that says nothing (gone, offline) is waited out.
///
/// [`RING_ANSWER_GRACE_SECS`]: super::ring_out::RING_ANSWER_GRACE_SECS
const OUTCOME_SECS: u64 = super::ring_out::RING_ANSWER_GRACE_SECS + 5;

/// A call told busy, until it is known whether it was missed (`Session::busy_rings`).
pub(crate) struct BusyRing {
    pub(crate) call_instance_id: String,
    pub(crate) offer_id: String,
    /// Never shown: what its missed-call notification is posted under.
    pub(crate) ring_handle: String,
    pub(crate) username: String,
    pub(crate) peer_key: String,
}

/// The call `ring` was told busy; its ring runs until `ring_expires_at`.
pub(crate) fn told_busy(
    inner: &Arc<Mutex<Session>>,
    s: &mut Session,
    ring: BusyRing,
    ring_expires_at: u64,
) {
    if !others_ring(s) {
        missed(s, ring);
        return;
    }
    let call_instance_id = ring.call_instance_id.clone();
    s.busy_rings.push(ring);
    let inner = inner.clone();
    eng().spawn(async move {
        let left = (ring_expires_at + OUTCOME_SECS).saturating_sub(now_secs());
        tokio::time::sleep(std::time::Duration::from_secs(left)).await;
        let mut s = inner.lock().await;
        over(&mut s, &call_instance_id, CallTerminalReason::Expired);
    });
}

/// The call `call_instance_id` ended with `reason`, whoever said so. Nothing for a call that
/// was not told busy here, or whose outcome is already written down.
pub(crate) fn over(s: &mut Session, call_instance_id: &str, reason: CallTerminalReason) {
    let Some(at) = s
        .busy_rings
        .iter()
        .position(|r| r.call_instance_id == call_instance_id)
    else {
        return;
    };
    let ring = s.busy_rings.swap_remove(at);
    use CallTerminalReason as R;
    match reason {
        R::AnsweredHere | R::AnsweredElsewhere | R::DeclinedHere | R::DeclinedElsewhere => {}
        R::CallerCancelled | R::Expired | R::Busy | R::TransportError => missed(s, ring),
    }
}

/// The caller's device `caller_key` named the winner of this call: another of our devices, as
/// this one never answered. It says so as it takes the answer; that device's own word comes
/// only once it is in the call.
pub(crate) fn answered(s: &mut Session, caller_key: &str, call_instance_id: &str, offer_id: &str) {
    if s.busy_rings.iter().any(|r| {
        r.call_instance_id == call_instance_id && r.offer_id == offer_id && r.peer_key == caller_key
    }) {
        over(s, call_instance_id, CallTerminalReason::AnsweredElsewhere);
    }
}

/// Our account has another device, which the caller rings too.
fn others_ring(s: &Session) -> bool {
    let me = s.account.as_ref().map(|a| a.account_id().to_string());
    s.multi_device
        && me
            .and_then(|me| s.history.pinned_roster(&me))
            .is_some_and(|roster| roster.devices.len() > 1)
}

/// As a ring that ran out here ends (`signal::handle_call_signal`), without a ring to take
/// down — and without the page's `missed`, which closes the ring it is showing: another's.
fn missed(s: &mut Session, ring: BusyRing) {
    crate::diag!("[call] a call came while we were busy, and nobody took it: missed");
    let name = ring_title(s, &ring.username);
    eng().cancel_ring(&ring.ring_handle, &name);
    let (call, offer) = (&ring.call_instance_id, &ring.offer_id);
    record_call_terminal(s, call, offer, CallTerminalReason::Expired);
    log_call_event(s, &ring.peer_key, "📞 Missed call");
}
