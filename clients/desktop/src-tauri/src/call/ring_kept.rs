//! A ring whose process ended while it rang.
//!
//! The offer behind a ring is in this process's memory. On Android the process ends with the
//! app's screen, so swiping Sona out of recents while it rings ends the ring and everything
//! known of it; the process the system starts next could only be silent about a call the user
//! may not even have seen. The sealed call store therefore always names the ring that is up
//! ([`up`], written with every start and end of one), and the next unlock settles what it
//! finds there: "Missed call" in the conversation and as a notification — unless the call was
//! taken or declined on another of our devices.
//!
//! Like a call that came while this device was busy (`busy_ring`), it is missed when the caller
//! gives up or the ring runs out, and not before: until then somebody may answer it. And only
//! if this device could have been told otherwise: word that another of our devices took the
//! call lives a minute, so a vault opened later, or a device without a connection, cannot
//! know. Then the line says only that a call came in ([`Outcome::Unknown`]).
//!
//! **A lock ends a ring as the process does**: by hand, or by the timer, while it rings. Nothing of
//! it can be written into a history that is being closed, and nobody knows yet how the call will
//! end; so it is kept the same way ([`keep_at_lock`]), and so are the calls that never rang here
//! and wait for their outcome (`busy_ring`, `glare`).
//!
//! **Called back while it still rings at the other end** ([`called_back`]), the kept call is turned
//! down first. This device cannot answer it any more, but its caller goes on calling, sees a call
//! that crosses its own, and holds it, waiting for a word that nobody here would say
//! (`glare`): for as long as a ring lasts.
//!
//! A **group's** call is not turned down but gone into: who started it is kept with the ring, and
//! that device lets one of the group in who has no room of the ring any more, as it does one who
//! left ("Join call": `group_seen::rang_before`, `group_rejoin`). A second call of the group beside
//! it would leave both ringing for as long as a ring lasts: its starter waits for the other of two
//! crossing calls to be given up (`group_glare`), by a device that knows of only one.

use std::time::Duration;

use client_core::callstate::{
    CallPhase, CallRecordState, CallTerminalReason, CALL_SIGNAL_TTL_SECS,
};
use client_core::keptring::KeptRing;

use super::busy_ring::BusyRing;
use crate::*;

/// How long past the ring's end another of our devices' answer may take to be told here.
const OUTCOME_SECS: u64 = super::ring_out::RING_ANSWER_GRACE_SECS + 5;

/// How long the connection must have been up to have brought what waited in our mailbox, and
/// how long past the ring's end one is waited for.
const MAILBOX_READ: Duration = Duration::from_secs(5);
#[cfg(not(test))]
const NO_CONNECTION_SECS: u64 = 60;
#[cfg(test)]
const NO_CONNECTION_SECS: u64 = 1;

/// What can be said of a kept ring that nobody has said anything about.
#[derive(Clone, Copy, PartialEq)]
enum Outcome {
    Missed,
    /// Perhaps taken on another of our devices.
    Unknown,
}

/// The ring that is up on this device, as the next process would need it.
pub(crate) fn up(s: &Session) -> Option<KeptRing> {
    let ring = if let Some(o) = &s.incoming {
        KeptRing {
            call_instance_id: o.call_instance_id.clone(),
            offer_id: o.offer_id.clone(),
            ring_handle: o.ring_handle.clone(),
            convo: o.peer_key.clone(),
            group: false,
            from: o.username.clone(),
            name: o.username.clone(),
            rang_at: 0,
            ring_expires_at: 0,
            starter: None,
        }
    } else {
        of_group(s.group_incoming.as_ref()?)
    };
    with_its_times(s, ring)
}

/// `ring` with when it rang and until when, as the registry has it. `None`: it is over.
fn with_its_times(s: &Session, ring: KeptRing) -> Option<KeptRing> {
    let mut records = s.call_store.registry.records().iter();
    let record = records
        .find(|r| r.call_instance_id == ring.call_instance_id)
        .filter(|r| matches!(r.state, CallRecordState::Live { .. }))?;
    Some(KeptRing {
        rang_at: record.updated_at,
        ring_expires_at: record.expires_at,
        ..ring
    })
}

/// A call told busy here, as a ring that was up.
fn of_busy(ring: &BusyRing) -> KeptRing {
    KeptRing {
        call_instance_id: ring.call_instance_id.clone(),
        offer_id: ring.offer_id.clone(),
        ring_handle: ring.ring_handle.clone(),
        convo: ring.peer_key.clone(),
        group: false,
        from: ring.username.clone(),
        name: ring.username.clone(),
        rang_at: 0,
        ring_expires_at: 0,
        starter: None,
    }
}

fn of_group(o: &PendingGroupOffer) -> KeptRing {
    // A group's name has no bound of its own. What it is shown under for a missed call may end.
    let mut name = o.group_name.clone();
    while name.len() > client_core::keptring::MAX_FIELD {
        name.pop();
    }
    KeptRing {
        call_instance_id: o.call_instance.clone(),
        offer_id: o.ring_id.clone(),
        ring_handle: o.ring_handle.clone(),
        convo: o.group_id.clone(),
        group: true,
        from: o.rang_by_username.clone(),
        name,
        rang_at: 0,
        ring_expires_at: 0,
        starter: Some(client_core::history::RunningCallStarter {
            username: o.coordinator.username.clone(),
            identity_key: o.coordinator.identity_key.clone(),
            device_id: o.coordinator.device_id.clone(),
            reply_to_mailbox: o.coordinator.reply_to_mailbox.clone(),
        }),
    }
}

/// The vault is locking: the ring that is up ends on this device, and what became of its call —
/// and of those that wait for their outcome — is for the next unlock to find out ([`settle`]).
/// The caller writes the store.
pub(crate) fn keep_at_lock(s: &mut Session) {
    let mut kept: Vec<KeptRing> = up(s).into_iter().collect();
    if let Some(offer) = s.incoming.take() {
        eng().cancel_ring(&offer.ring_handle, "");
    }
    if let Some(offer) = s.group_incoming.take() {
        eng().cancel_ring(&offer.ring_handle, "");
    }
    let busy = std::mem::take(&mut s.busy_rings);
    let groups = std::mem::take(&mut s.busy_group_rings);
    let waiting = busy.iter().map(of_busy).chain(groups.iter().map(of_group));
    kept.extend(waiting.filter_map(|ring| with_its_times(s, ring)));
    keep(s, kept);
}

/// The same for the calls held behind our own (`glare`), before that one ends with the lock and
/// they ring.
pub(crate) fn keep_held_at_lock(s: &mut Session) {
    let held = super::glare::as_busy_rings(s);
    let held = held.iter().map(|(ring, _)| of_busy(ring));
    let kept = held.filter_map(|ring| with_its_times(s, ring)).collect();
    keep(s, kept);
}

fn keep(s: &mut Session, rings: Vec<KeptRing>) {
    for ring in rings {
        known_here(s, &ring.call_instance_id); // once
        s.call_store.kept.push(ring);
        s.mark_calls_dirty();
    }
}

/// This device is about to call the person `peer_key` belongs to. If a call of theirs is known here
/// that may still be ringing at their end — its ring went with the process or the lock, or was told
/// busy and our other devices ring for it — that one is over first: its caller and our other
/// devices are told it was declined, and the thread that it was missed. Returns what was queued
/// for the caller.
pub(crate) fn called_back(
    client: &Arc<Client>,
    s: &mut Session,
    peer_key: &str,
) -> std::collections::HashSet<crate::outbox::ControlKey> {
    let person = s.history.attribute_device(peer_key);
    let waiting = s.busy_rings.iter().map(of_busy);
    let waiting = waiting.filter_map(|ring| with_its_times(s, ring));
    let theirs: Vec<KeptRing> = (s.call_store.kept.iter().cloned())
        .chain(waiting)
        .filter(|r| !r.group && s.history.attribute_device(&r.convo) == person)
        .filter(|r| {
            let registry = &s.call_store.registry;
            now_secs() < r.ring_expires_at
                && registry.terminal_reason(&r.call_instance_id).is_none()
        })
        .collect();
    let mut told = std::collections::HashSet::new();
    for ring in theirs {
        crate::diag!("[call] calling back somebody whose own call may still ring: declined first");
        let (call, offer) = (&ring.call_instance_id, &ring.offer_id);
        known_here(s, call);
        s.busy_rings.retain(|r| r.call_instance_id != *call);
        let caller = s.history.device_contact(&ring.from, &ring.convo);
        let (declined, elsewhere) = (
            CallTerminalReason::DeclinedHere,
            CallTerminalReason::DeclinedElsewhere,
        );
        let (_, sent) = crate::outbox::sends(s, |s| {
            let to = (&caller.identity_key, &caller.identity_hash);
            send_call_terminal_to_device(client, s, to.0, to.1, call, offer, declined)
        });
        told.extend(sent);
        ring_terminal_selfsync(client, s, call, offer, elsewhere);
        record_call_terminal(s, call, offer, declined);
        s.history
            .record_past_call(&person, false, "📞 Missed call", ring.rang_at);
        eng().cancel_ring(&ring.ring_handle, "");
    }
    if !told.is_empty() {
        let _ = s.persist();
        eng().emit("sync", ());
    }
    told
}

/// A ring starts in this process, with its state in `s`: have it on disk now, before anything
/// else happens. If it is one of ours come again (a group's ring does, when another member
/// joins), this process has it from here: its end is written down like any ring's.
pub(crate) fn started(s: &mut Session) {
    if let Some(ring) = up(s) {
        known_here(s, &ring.call_instance_id);
    }
    s.mark_calls_dirty(); // whatever the ring's record has been saved as before
    save_call_store(s);
    // Its end comes over the delivery socket, wherever the ring itself came from.
    s.word.awaited();
}

/// The offer of this call has come to this process too, which writes its end down: once.
pub(super) fn known_here(s: &mut Session, call_instance_id: &str) {
    let kept = &mut s.call_store.kept;
    kept.retain(|r| r.call_instance_id != call_instance_id);
}

/// The store was just read from disk: drop what needs no word from us. A call that was being
/// answered here, or that is known to have been taken or declined, is none; one the caller is
/// known to have given up is (a locked device is told that too).
pub(crate) fn read_back(s: &mut Session) {
    let store = &mut s.call_store;
    let registry = &store.registry;
    store.kept.retain(|ring| {
        registry.records().iter().any(|r| {
            r.call_instance_id == ring.call_instance_id
                && match r.state {
                    CallRecordState::Live { phase } => phase <= CallPhase::Ringing,
                    CallRecordState::Terminal { reason, .. } => nobody_took_it(reason),
                }
        })
    });
    let still = |ring: &&KeptRing| {
        let reason = registry.terminal_reason(&ring.call_instance_id);
        ring.group && reason.is_none() && now_secs() < ring.ring_expires_at
    };
    let ringing: Vec<KeptRing> = store.kept.iter().filter(still).cloned().collect();
    for ring in ringing {
        super::group_seen::rang_before(s, &ring);
    }
}

/// How long the offer of the call a group's ring was given up for may take to come here.
#[cfg(not(test))]
const FOLLOWS: Duration = Duration::from_secs(6);
#[cfg(test)]
const FOLLOWS: Duration = Duration::from_millis(400);

/// The group's call `call_instance` was given up by its starter for another of the group,
/// `moved_to` (`group_glare`): that is the one that rings now, and the only one that can be missed
/// — if it rings here. One that does not (its offers went to the process that ended, too) is not
/// known to anybody on this device, and somebody did call.
pub(super) fn moved(
    inner: &Arc<Mutex<Session>>,
    s: &mut Session,
    call_instance: &str,
    moved_to: &str,
) {
    let known = |s: &Session, call: &str| {
        let mut records = s.call_store.registry.records().iter();
        records.any(|r| r.call_instance_id == call)
    };
    let mut kept = s.call_store.kept.iter();
    let Some(ring) = kept.find(|r| r.group && r.call_instance_id == call_instance) else {
        return;
    };
    let ring = ring.clone();
    known_here(s, call_instance);
    s.mark_calls_dirty();
    if known(s, moved_to) {
        return;
    }
    let (inner, moved_to) = (inner.clone(), moved_to.to_string());
    eng().spawn(async move {
        tokio::time::sleep(FOLLOWS).await;
        let mut s = inner.lock().await;
        if s.account.is_some() && !known(&s, &moved_to) {
            write_down(&mut s, &ring, Outcome::Missed);
        }
    });
}

fn nobody_took_it(reason: CallTerminalReason) -> bool {
    use CallTerminalReason as R;
    match reason {
        R::AnsweredHere | R::AnsweredElsewhere | R::DeclinedHere | R::DeclinedElsewhere => false,
        // The caller gave it up for a call of ours to them (`glare`).
        R::Busy => false,
        R::CallerCancelled | R::Expired | R::TransportError => true,
    }
}

/// The vault is open and `s` holds the store: wait for the outcome of each kept ring.
pub(crate) fn settle(inner: &Arc<Mutex<Session>>, s: &Session) {
    let others = super::busy_ring::others_ring(s);
    for ring in &s.call_store.kept {
        crate::diag!("[call] a ring was up when the process ended: waiting for its outcome");
        // (`Expired` may be this device's own clock speaking.)
        let given_up = s
            .call_store
            .registry
            .terminal_reason(&ring.call_instance_id)
            .is_some_and(|reason| reason != CallTerminalReason::Expired);
        let (ring, inner) = (ring.clone(), inner.clone());
        eng().spawn(async move {
            let outcome = if given_up {
                Outcome::Missed
            } else {
                wait_for_outcome(&ring, others).await
            };
            let mut s = inner.lock().await;
            // Locked meanwhile: the next unlock settles it.
            if s.account.is_some() {
                if let Some(ring) = take(&mut s, &ring.call_instance_id, &ring.offer_id) {
                    write_down(&mut s, &ring, outcome);
                }
            }
        });
    }
}

/// Until nothing more can be said about `ring`, and what that means. (Whoever does say
/// something ends the ring there and then: [`ended`].)
async fn wait_for_outcome(ring: &KeptRing, others: bool) -> Outcome {
    let until = |at: u64| Duration::from_secs(at.saturating_sub(now_secs()));
    if !others {
        tokio::time::sleep(until(ring.ring_expires_at)).await;
        return Outcome::Missed;
    }
    let ends = ring.ring_expires_at + OUTCOME_SECS;
    let connected = async {
        while !matches!(eng().conn_state(), notifier::ConnState::Connected) {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        now_secs()
    };
    let connected = tokio::time::timeout(until(ends + NO_CONNECTION_SECS), connected).await;
    let Ok(at) = connected else {
        return Outcome::Unknown;
    };
    tokio::time::sleep(until(ends).max(MAILBOX_READ)).await;
    // The earliest word there can have been, sent as it began to ring, was still to be had.
    if at < ring.rang_at + CALL_SIGNAL_TTL_SECS {
        Outcome::Missed
    } else {
        Outcome::Unknown
    }
}

fn take(s: &mut Session, call_instance_id: &str, offer_id: &str) -> Option<KeptRing> {
    let kept = &mut s.call_store.kept;
    let at = kept
        .iter()
        .position(|r| r.call_instance_id == call_instance_id && r.offer_id == offer_id)?;
    let ring = kept.remove(at);
    s.mark_calls_dirty();
    Some(ring)
}

/// The call `call_instance_id` ended with `reason`, whoever said so. Nothing for a call that
/// is not kept here.
pub(crate) fn ended(
    s: &mut Session,
    call_instance_id: &str,
    offer_id: &str,
    reason: CallTerminalReason,
) {
    let Some(ring) = take(s, call_instance_id, offer_id) else {
        return;
    };
    if nobody_took_it(reason) {
        write_down(s, &ring, Outcome::Missed);
    } else {
        save_call_store(s);
    }
}

/// The caller's device `caller_key` named another of our devices the winner: it says so as it
/// takes the answer, that device itself only once it is in the call (as `busy_ring::answered`).
pub(crate) fn answered(s: &mut Session, caller_key: &str, call_instance_id: &str, offer_id: &str) {
    let kept = &s.call_store.kept;
    if kept.iter().any(|r| !r.group && r.convo == caller_key) {
        let reason = CallTerminalReason::AnsweredElsewhere;
        ended(s, call_instance_id, offer_id, reason);
    }
}

/// A line in the conversation, at the time it rang — and for a missed call what a ring that
/// ran out here leaves as well, the notification.
fn write_down(s: &mut Session, ring: &KeptRing, outcome: Outcome) {
    let (what, name) = match outcome {
        Outcome::Missed => ("Missed", ring_title(s, &ring.name)),
        Outcome::Unknown => ("Incoming", String::new()),
    };
    crate::diag!("[call] the call that rang as the process ended: {what}");
    eng().cancel_ring(&ring.ring_handle, &name);
    let (call, offer) = (&ring.call_instance_id, &ring.offer_id);
    record_call_terminal(s, call, offer, CallTerminalReason::Expired);
    let line = match ring.group {
        true => format!("📞 {what} group call from {}", ring.from),
        false => format!("📞 {what} call"),
    };
    let convo = match ring.group {
        true => ring.convo.clone(),
        false => s.history.attribute_device(&ring.convo), // they may have called from another device
    };
    s.history
        .record_past_call(&convo, ring.group, &line, ring.rang_at);
    let _ = s.persist();
    eng().emit("sync", ());
}
