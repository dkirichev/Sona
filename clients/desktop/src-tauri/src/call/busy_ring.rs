//! A call — 1:1, or a group's — that rang while this device was in another one (or ringing for
//! another).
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
//!
//! A group's ring leaves "📞 Missed group call from …" in the group by the same rules, and the
//! group's call button joins that call, as after any ring missed here. Not a ring of the very
//! group whose call this device is in: whoever rang is shown into that call (`group_redirect`).

use client_core::callstate::CallTerminalReason;

use crate::*;

/// How long past the ring's end its outcome is waited for: the caller takes an answer given
/// at the last moment ([`RING_ANSWER_GRACE_SECS`]) and then says how the call ended, which has
/// to reach us. Only a caller that says nothing (gone, offline) is waited out.
///
/// [`RING_ANSWER_GRACE_SECS`]: super::ring_out::RING_ANSWER_GRACE_SECS
const OUTCOME_SECS: u64 = super::ring_out::RING_ANSWER_GRACE_SECS + 5;

const MISSED: &str = "📞 Missed group call";
/// Calls of one group told busy this close together came at the same moment.
const SAME_MOMENT_SECS: u64 = 10;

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
    super::ring_kept::known_here(s, &ring.call_instance_id);
    // Somebody we have just got into a call with: perhaps the call of theirs that crossed ours and
    // lost (`glare`), arriving late. They say so if it is, and then it was no missed call.
    if !others_ring(s) && !super::glare::may_have_crossed(s, &ring.peer_key) {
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
    group_over(s, call_instance_id, reason);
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
        // The caller gave it up for a call of ours to them (`glare`).
        R::Busy => {}
        R::CallerCancelled | R::Expired | R::TransportError => missed(s, ring),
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
pub(super) fn others_ring(s: &Session) -> bool {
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

/// The group ring `ring` was told busy. Every member already in its call offers a leg of its
/// own: what a second one says of a ring that still waits here is added to it.
pub(super) fn group_told_busy(
    inner: &Arc<Mutex<Session>>,
    s: &mut Session,
    ring: PendingGroupOffer,
) {
    if let Some(known) = s
        .busy_group_rings
        .iter_mut()
        .find(|r| r.call_instance == ring.call_instance)
    {
        for (key, offer) in ring.offers {
            if let Some(caps) = ring.peer_caps.get(&key) {
                known.peer_caps.learn(&key, &caps);
            }
            known.offers.insert(key, offer);
        }
        return;
    }
    super::ring_kept::known_here(s, &ring.call_instance);
    let blocked = ring.offers.keys().any(|key| s.history.peer_blocked(key));
    if blocked {
        return;
    }
    if super::group_seen::busy_with(s, &ring.group_id) {
        super::group_other::rang_here(inner, s, &ring);
        return;
    }
    if !others_ring(s) {
        group_missed(s, ring);
        return;
    }
    let (call_instance, ring_expires_at) =
        (ring.call_instance.clone(), ring.deadline.ring_expires_at);
    s.busy_group_rings.push(ring);
    let inner = inner.clone();
    eng().spawn(async move {
        let left = (ring_expires_at + OUTCOME_SECS).saturating_sub(now_secs());
        tokio::time::sleep(std::time::Duration::from_secs(left)).await;
        let mut s = inner.lock().await;
        group_over(&mut s, &call_instance, CallTerminalReason::Expired);
    });
}

/// [`over`] for a group's ring: its coordinator called it off, or one of our devices dealt with
/// it, or its time is up.
fn group_over(s: &mut Session, call_instance: &str, reason: CallTerminalReason) {
    let Some(at) = s
        .busy_group_rings
        .iter()
        .position(|r| r.call_instance == call_instance)
    else {
        return;
    };
    let ring = s.busy_group_rings.swap_remove(at);
    // In a call of that group by now (its button shows into the one that runs): not missed.
    if super::group_seen::busy_with(s, &ring.group_id) {
        return;
    }
    use CallTerminalReason as R;
    match reason {
        R::AnsweredHere | R::AnsweredElsewhere | R::DeclinedHere | R::DeclinedElsewhere => {
            super::group_seen::ring_over(s, &ring, reason == R::AnsweredElsewhere);
        }
        R::CallerCancelled | R::Expired | R::Busy | R::TransportError => group_missed(s, ring),
    }
}

/// The group call `call_instance`, told busy here, was given up by its starter for another of the
/// group (`group_glare`): that one's outcome is what counts.
pub(super) fn given_up(s: &mut Session, call_instance: &str) {
    s.busy_group_rings
        .retain(|r| r.call_instance != call_instance);
}

/// As a group's ring that ran out here ends (`group_offer`), without a ring to take down. Two
/// calls of the group that came at the same moment are one of them in the end (`group_glare`),
/// and one missed call.
fn group_missed(s: &mut Session, ring: PendingGroupOffer) {
    let group = s.history.group(&ring.group_id);
    let last = group.and_then(|group| group.messages.last());
    let crossed = last.is_some_and(|line| {
        line.body.starts_with(MISSED)
            && now_secs().saturating_sub(line.received_at) < SAME_MOMENT_SECS
    });
    if crossed {
        let (call, ring_id) = (&ring.call_instance, &ring.ring_id);
        record_call_terminal(s, call, ring_id, CallTerminalReason::Expired);
        super::group_seen::ring_over(s, &ring, false);
        return;
    }
    crate::diag!("[group] a call of a group came while we were busy, and nobody took it: missed");
    let name = ring_title(s, &ring.group_name);
    eng().cancel_ring(&ring.ring_handle, &name);
    let (call, ring_id) = (&ring.call_instance, &ring.ring_id);
    record_call_terminal(s, call, ring_id, CallTerminalReason::Expired);
    super::group_seen::ring_over(s, &ring, false);
    log_group_call_event(
        s,
        &ring.group_id,
        &format!("{MISSED} from {}", ring.rang_by_username),
    );
}
