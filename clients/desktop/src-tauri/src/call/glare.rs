//! The peer calls us while we are calling them: one of the two calls goes, and the other
//! rings through. Which one is [`client_core::callglare`]'s to say — the same answer on both
//! ends; what becomes of the two calls on this device is here.
//!
//! * **Ours goes** ([`withdraw`]). It ends without a word: no "No answer", no chat line. The
//!   devices it rang are told `busy` — the caller turned out to be in a call: the peer's own —
//!   which stops a ring without making a missed call of it. Then the peer's offer is handled
//!   as any offer is, and rings here at once.
//! * **Theirs goes** ([`HeldOffer`]). It does not ring here and nothing is answered to it: the
//!   peer withdraws it when our offer reaches them. Until that word comes it is kept, not
//!   refused, because it may be all that is left: if our own call ends first — turned down, hung
//!   up, never placed after all — a call the peer has *not* withdrawn is a call that rings.
//!   (Someone who turns our call down and at once calls back is exactly that.) And if nobody says
//!   anything more — they vanished, or this device is locked — it was a missed call.
//!
//! **Whose keys are compared** is `callglare`'s too: the calling devices', and towards a version
//! that compares accounts the two accounts' as they know themselves ([`sides`]). Such a peer may
//! not have accepted a key of ours that changed, and then both calls may give way: theirs, which
//! rings here because ours went, is given up as well. That is not left without a trace
//! ([`both_gave_way`]).
//!
//! Ours can go at any point of its start. The start ([`super::cmd`]) runs with the session
//! unlocked across its network waits, so it holds a reservation; taking the reservation away
//! is how it learns that its call is over, and [`withdraw`] is also what a hang-up during that
//! time does.

use std::time::Duration;

use client_core::callglare::{decide, Glare, OwnCall, Side};
use client_core::callstate::{CallTerminalReason, CALL_CLOCK_SKEW_SECS, CALL_SIGNAL_TTL_SECS};

use super::auth::{same_peer, valid_offer_shape, verified_sender_route};
use super::busy_ring::BusyRing;
use crate::*;

/// How often a held call looks whether ours still rings.
const LOOK: Duration = Duration::from_millis(200);
/// Held at once, at most: the peer's devices that may each be calling us.
const MAX_HELD: usize = 4;

/// A call from the person our own call is ringing, waiting for either of the two to end.
pub(crate) struct HeldOffer {
    call_instance_id: String,
    /// The offer as it arrived, for the ordinary path if it comes to that.
    event: InboundEvent,
}

/// An offer has arrived (its handler's first step): if it crosses a call of ours to the same
/// person, decide between the two. `true`: ours goes on and the offer is held — nothing more to
/// do with it now. Everything else is the handler's, a call of ours gone or not.
pub(super) async fn meets_ours(
    inner: &Arc<Mutex<Session>>,
    client: &Arc<Client>,
    event: &InboundEvent,
) -> bool {
    let InboundEvent::CallOfferedV2 {
        sender_identity_key,
        sender_username,
        call_instance_id,
        offer_id,
        call_id,
        key_b64,
        created_at,
        ring_expires_at,
        expires_at,
        caller_device_id,
        reply_to_mailbox,
        caps,
        resume_of,
    } = event
    else {
        return false;
    };
    let mut s = inner.lock().await;
    let Some(own) = own_call_to(&s, sender_identity_key, sender_username) else {
        return false;
    };
    // Only an offer that would ring: what is malformed, stale, unplaceable or withdrawn already
    // is the ordinary path's to refuse, and costs our own call nothing.
    let now = now_secs();
    if !resume_of.is_empty()
        || !valid_offer_shape(
            &[call_instance_id, offer_id],
            call_id,
            key_b64,
            *created_at,
            *ring_expires_at,
            *expires_at,
            now,
        )
        || *created_at > now.saturating_add(CALL_CLOCK_SKEW_SECS)
        || *ring_expires_at <= now
        || !verified_sender_route(
            client,
            &s.history,
            sender_username,
            sender_identity_key,
            caller_device_id,
            reply_to_mailbox,
        )
        || s.history.peer_blocked(sender_identity_key)
        || s.history
            .peer_blocked(&s.history.attribute_device(sender_identity_key))
        || s.calls()
            .registry
            .terminal_reason(call_instance_id)
            .is_some()
    {
        return false;
    }
    if s.held_offers
        .iter()
        .any(|held| held.call_instance_id == *call_instance_id)
    {
        return true; // its other copy
    }
    let Some((ours, theirs)) = sides(&s, sender_username, sender_identity_key) else {
        return false;
    };
    let ours = Side {
        device: &ours,
        account: s.history.self_primary_key(),
    };
    let theirs = Side {
        device: sender_identity_key,
        account: Some(&theirs),
    };
    match decide(own, ours, theirs, caps) {
        Glare::Busy => false,
        Glare::Withdraw => {
            crate::diag!("[call] they are calling us too: our call goes ({own:?}), theirs rings");
            withdraw(client, &mut s, CallTerminalReason::Busy);
            s.gave_way_to = Some(call_instance_id.clone());
            let _ = s.persist();
            false
        }
        Glare::Hold => {
            crate::diag!("[call] they are calling us too: our call goes on, theirs is held");
            if s.held_offers.len() >= MAX_HELD {
                s.held_offers.remove(0);
            }
            s.held_offers.push(HeldOffer {
                call_instance_id: call_instance_id.clone(),
                event: event.clone(),
            });
            watch(
                inner.clone(),
                client.clone(),
                call_instance_id.clone(),
                *ring_expires_at,
            );
            true
        }
    }
}

/// The key of this device, and the key the account behind `sender_key` goes by itself. (Which is
/// not always what it is known by here: see the module docs.)
fn sides(s: &Session, sender_username: &str, sender_key: &str) -> Option<(String, String)> {
    let ours = s.account.as_ref()?.ratchet_ref().identity_key();
    let roster = s.history.pinned_roster(sender_username);
    let theirs = roster
        .filter(|r| r.devices.iter().any(|d| d.identity_key == sender_key))
        .map_or_else(
            || s.history.attribute_device(sender_key),
            |r| r.primary_key.clone(),
        );
    Some((ours, theirs))
}

/// The caller gave up the call `call_instance_id`, which rings here, for one of ours: is it the
/// one that ours was given up for? Then nothing is left of either.
pub(super) fn both_gave_way(s: &Session, call_instance_id: &str) -> bool {
    s.gave_way_to.as_deref() == Some(call_instance_id)
}

/// Where a 1:1 call of ours to the person `sender_key` belongs to stands, if there is one.
fn own_call_to(s: &Session, sender_key: &str, sender_username: &str) -> Option<OwnCall> {
    if let Some(call) = s
        .call
        .as_ref()
        .filter(|call| same_peer(&s.history, sender_key, &call.peer_key))
    {
        return Some(if unanswered(call) {
            OwnCall::Ringing
        } else {
            OwnCall::Answered
        });
    }
    if s.outgoing_setup
        .as_ref()
        .is_some_and(|setup| same_peer(&s.history, sender_key, &setup.peer_key))
    {
        return Some(OwnCall::Ringing);
    }
    if s.dialing.as_deref() == Some(sender_username) && s.outgoing_setup.is_none() {
        return Some(OwnCall::Preparing);
    }
    let (up, _) = in_call_with(s, sender_key);
    up.then_some(OwnCall::Answered)
}

/// A call we placed that nobody has answered yet.
pub(super) fn unanswered(call: &CallCtl) -> bool {
    call.caller
        && call.resume_of.is_none()
        && !call.connected.load(std::sync::atomic::Ordering::Relaxed)
        && call
            .answer_arbiter
            .as_ref()
            .is_none_or(|arbiter| arbiter.winner().is_none())
}

/// Whether this device is in a call with the person `key` belongs to — up, being answered, or
/// getting back from a drop; not one that only rings, either way — and since when they have been
/// heard in it (`None`: not yet).
fn in_call_with(s: &Session, key: &str) -> (bool, Option<u64>) {
    let up = s.call.as_ref().filter(|call| !unanswered(call));
    let heard = |clock: &CallClock| clock.first_heard_wall();
    [
        up.map(|call| (&call.peer_key, heard(&call.clock))),
        s.claiming.as_ref().map(|c| (&c.offer.peer_key, None)),
        s.answering.as_ref().map(|c| (&c.offer.peer_key, None)),
        s.reconnect
            .as_ref()
            .or(s.resuming.as_ref().map(|r| &r.rc))
            .map(|rc| (&rc.peer_key, heard(&rc.clock))),
    ]
    .into_iter()
    .flatten()
    .find(|(with, _)| same_peer(&s.history, key, with))
    .map_or((false, None), |(_, heard)| (true, heard))
}

/// Whether a call from the person `key` belongs to may have crossed the one we are in with them:
/// an offer lives a minute, so not once we have been talking for longer.
pub(super) fn may_have_crossed(s: &Session, key: &str) -> bool {
    let (up, heard) = in_call_with(s, key);
    up && heard.is_none_or(|at| now_secs().saturating_sub(at) < CALL_SIGNAL_TTL_SECS)
}

/// End the 1:1 call this device is placing, wherever its start has got to, and tell the devices
/// it rang `reason`. Nothing is written in the chat and the page is told nothing: that is the
/// caller's to do. `None` if no call is being placed; else whether anybody was rung.
pub(super) fn withdraw(
    client: &Arc<Client>,
    s: &mut Session,
    reason: CallTerminalReason,
) -> Option<Rung> {
    let started = s.dialing.take().is_some();
    if started {
        // The start still running finds its reservation gone and stands down.
        s.call_setup = false;
        s.call_setup_seq += 1;
    }
    let (username, peer_key, instance, offer_id, ring_handle) =
        if let Some(call) = s.call.take_if(|call| unanswered(call)) {
            let _ = call.stop.send(true);
            let _ = call.clock.settle();
            s.outgoing_setup = None;
            (
                call.peer_username.clone(),
                call.peer_key.clone(),
                call.call_instance_id.clone(),
                call.offer_id.clone(),
                call.ring_handle.clone(),
            )
        } else if let Some(setup) = s.outgoing_setup.take() {
            (
                setup.peer_username,
                setup.peer_key,
                setup.call_instance_id,
                setup.offer_id,
                setup.ring_handle,
            )
        } else {
            return started.then_some(Rung::Nobody);
        };
    eng().end_system_call(&ring_handle, telecom::cause::LOCAL);
    // The offers may still be on their way: a terminal that overtakes one is kept, and the
    // late offer never rings. It is also what the start checks before each of its next steps.
    record_call_terminal(s, &instance, &offer_id, reason);
    send_call_terminal_everywhere(
        client, s, &username, &peer_key, &instance, &offer_id, reason,
    );
    Some(Rung::Peer(peer_key))
}

/// Whom a withdrawn call had been offered to.
pub(super) enum Rung {
    Nobody,
    /// The person with this conversation key.
    Peer(String),
}

/// The call `call_instance_id` is over, whoever said so: if it was held, it will not ring.
pub(crate) fn over(s: &mut Session, call_instance_id: &str) {
    s.held_offers
        .retain(|held| held.call_instance_id != call_instance_id);
}

/// The held calls as rings told busy, for what becomes of a call that never rang here, each with
/// the time its ring runs out: nobody is going to answer them on this device.
pub(super) fn as_busy_rings(s: &mut Session) -> Vec<(BusyRing, u64)> {
    let held = std::mem::take(&mut s.held_offers);
    held.into_iter()
        .filter_map(|held| as_busy_ring(s, held))
        .collect()
}

fn as_busy_ring(s: &mut Session, held: HeldOffer) -> Option<(BusyRing, u64)> {
    let InboundEvent::CallOfferedV2 {
        sender_identity_key,
        sender_username,
        call_instance_id,
        offer_id,
        created_at,
        ring_expires_at,
        ..
    } = held.event
    else {
        return None;
    };
    // As the ordinary path notes an offer: known from here on, and when it rang.
    let (retention, now) = (call_retention_secs(s), now_secs());
    let _ = s.calls().registry.receive_offer(
        &call_instance_id,
        &offer_id,
        created_at,
        ring_expires_at,
        now,
        retention,
    );
    let ring = BusyRing {
        call_instance_id,
        offer_id,
        ring_handle: client_core::callstate::random_call_id(),
        username: sender_username,
        peer_key: sender_identity_key,
    };
    Some((ring, ring_expires_at))
}

/// Wait with the held call until it is over, or ours no longer rings, or its own ring's time is
/// up. If ours is over, theirs goes to the ordinary path, and rings. If its time is up nobody has
/// said anything for as long as a ring lasts: whoever called is gone, and it was missed.
fn watch(inner: Arc<Mutex<Session>>, client: Arc<Client>, call: String, ring_expires_at: u64) {
    eng().spawn(async move {
        let event = loop {
            tokio::time::sleep(LOOK).await;
            let mut s = inner.lock().await;
            let Some(at) = s
                .held_offers
                .iter()
                .position(|h| h.call_instance_id == call)
            else {
                return;
            };
            let time_is_up = now_secs() >= ring_expires_at;
            if !time_is_up && ours_rings(&s, &s.held_offers[at].event) {
                continue;
            }
            let held = s.held_offers.swap_remove(at);
            if !time_is_up {
                break held.event;
            }
            if let Some((ring, until)) = as_busy_ring(&mut s, held) {
                super::busy_ring::told_busy(&inner, &mut s, ring, until);
            }
            let _ = s.persist();
            return;
        };
        handle_again(&inner, &client, event).await;
    });
}

fn ours_rings(s: &Session, event: &InboundEvent) -> bool {
    let InboundEvent::CallOfferedV2 {
        sender_identity_key,
        sender_username,
        ..
    } = event
    else {
        return false;
    };
    own_call_to(s, sender_identity_key, sender_username) == Some(OwnCall::Ringing)
}

/// [`handle_call_signal`], boxed: it is what got us here.
fn handle_again<'a>(
    inner: &'a Arc<Mutex<Session>>,
    client: &'a Arc<Client>,
    event: InboundEvent,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
    Box::pin(handle_call_signal(inner, client, event))
}
