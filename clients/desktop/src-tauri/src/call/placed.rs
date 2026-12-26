//! A call we placed whose process ended before anybody answered.
//!
//! The process ends with the app's screen, or for memory, or by a fault, and nobody tells the other
//! end: their devices ring on for as long as a ring lasts, for a call that can not be answered any
//! more. So the sealed call store names the call while it is nobody's yet ([`rings`], written as soon
//! as its offers are out), and the next unlock calls it off: they stop ringing and have a missed
//! call, and here the conversation says that there was no answer.
//!
//! And a device that calls has no other call ([`older_is_over`]): called again by the same one
//! before that word is here, or by one that will never say it, this device does not take the call
//! that is gone for one that keeps it busy.

use std::sync::atomic::{AtomicU8, Ordering::SeqCst};

use client_core::callstate::CallTerminalReason;
use client_core::keptring::KeptRing;

use crate::*;

/// Two devices' clocks, and the whole seconds they are read in.
const CLOCKS_APART: u64 = 2;

/// What this process knows of the call that is named in the store.
///
/// A hang-up, an answer and a refusal each end it on their own way, and not all of them change
/// anything else in the store: so whoever saves looks, and the file is written once more without it.
#[derive(Default)]
pub(crate) struct Here(AtomicU8);

/// It is one of an earlier process: for [`call_off`] alone, which may have to wait for the unlock.
const BEFORE: u8 = 0;
/// This process placed it, and the file says so.
const RINGS: u8 = 1;
/// This process placed it, and the file has it no more.
const DROPPED: u8 = 2;

/// `ring`, a call of ours, has gone out: on the disk from the next write on.
pub(super) fn rings(s: &mut Session, ring: KeptRing) {
    s.call_store.placed = Some(ring);
    s.placed.0.store(RINGS, SeqCst);
    s.mark_calls_dirty();
}

/// The call this process placed was answered, or is over: the next one is not to call it off.
pub(super) fn settled(s: &Session) -> bool {
    s.placed.0.load(SeqCst) != BEFORE && !unanswered(s)
}

/// It is, and the file still has it.
pub(super) fn to_be_dropped(s: &Session) -> bool {
    s.placed.0.load(SeqCst) == RINGS && !unanswered(s)
}

/// The file has it no more.
pub(super) fn dropped(s: &Session) {
    s.placed.0.store(DROPPED, SeqCst);
}

/// The call that was placed is there, and nobody has answered it.
pub(super) fn unanswered(s: &Session) -> bool {
    let Some(placed) = s.call_store.placed.as_ref() else {
        return false;
    };
    let of = &placed.call_instance_id;
    let setup = s.outgoing_setup.as_ref();
    let up = s.call.as_ref().filter(|c| super::glare::unanswered(c));
    setup.is_some_and(|c| c.call_instance_id == *of)
        || up.is_some_and(|c| c.call_instance_id == *of)
}

/// The store was just read from the disk: a call that is in it as placed is over. (Said by the
/// account, so not before that is open.)
pub(super) fn call_off(s: &mut Session) {
    s.placed.0.store(BEFORE, SeqCst);
    let Some(client) = s.client.clone().filter(|_| s.account.is_some()) else {
        return;
    };
    let Some(ring) = s.call_store.placed.take() else {
        return;
    };
    s.mark_calls_dirty();
    let (call, offer) = (&ring.call_instance_id, &ring.offer_id);
    if s.call_store.registry.terminal_reason(call).is_some() {
        return; // it had ended, and that was said
    }
    crate::diag!("[call] the process ended while a call of ours rang: calling it off");
    let cancelled = CallTerminalReason::CallerCancelled;
    if now_secs() < ring.ring_expires_at {
        send_call_terminal_everywhere(&client, s, &ring.name, &ring.convo, call, offer, cancelled);
    }
    record_call_terminal(s, call, offer, cancelled);
    let person = s.history.attribute_device(&ring.convo);
    let line = "📞 Unanswered call";
    s.history
        .record_past_call(&person, false, line, ring.rang_at);
    let _ = s.persist();
    eng().emit("sync", ());
}

/// The device `caller_key` calls, with an offer made at `created_at`, good until `expires_at`:
/// whatever this device holds of an older call of that device's own is over, as if it had said so.
/// It has one call at a time, so the older one ended without a word, or with one that is still on
/// its way.
///
/// Older for certain, that is. An offer may come late, and one that was given up when both called
/// at once comes when the call that was kept is up already.
pub(super) fn older_is_over(s: &mut Session, caller_key: &str, created_at: u64, expires_at: u64) {
    // Theirs, not up yet: both offers are of the same device, and say when they were made.
    let offer = |o: &PendingOffer| {
        let ids = (o.call_instance_id.clone(), o.offer_id.clone());
        (o.peer_key == caller_key && o.expires_at <= expires_at).then_some(ids)
    };
    // Up, or dropped: they were heard in it before they made this one.
    let heard_before = |clock: &CallClock| {
        let heard = clock.first_heard_wall();
        heard.is_some_and(|at| at + CLOCKS_APART < created_at)
    };
    let dropped = |rc: &PendingReconnect| {
        let ids = (rc.call_instance_id.clone(), rc.offer_id.clone());
        (rc.peer_device_key == caller_key && heard_before(&rc.clock)).then_some(ids)
    };
    let up = |c: &CallCtl| {
        let ids = (c.call_instance_id.clone(), c.offer_id.clone());
        (c.peer_device_key == caller_key && heard_before(&c.clock)).then_some(ids)
    };
    let older = (s.incoming.as_ref().and_then(offer))
        .or_else(|| s.claiming.as_ref().and_then(|c| offer(&c.offer)))
        .or_else(|| s.reconnect.as_ref().and_then(dropped))
        .or_else(|| s.resuming.as_ref().and_then(|r| dropped(&r.rc)))
        .or_else(|| s.call.as_ref().and_then(up));
    let Some((call, offer)) = older else {
        return;
    };
    crate::diag!("[call] a new call from the device whose call this one had: that one is over");
    let cancelled = CallTerminalReason::CallerCancelled;
    record_call_terminal(s, &call, &offer, cancelled);
    end_local_call_state(s, &call, cancelled);
}
