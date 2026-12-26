//! When members left a group call, by their own word — so that an offer they sent before it is
//! not taken for their coming back.
//!
//! Offers and leaves travel apart: an offer is posted at once, by a task of its own, and a leave
//! goes through the durable outbox. A member who offered somebody a room and hung up in the next
//! moment can have the leave delivered first. Taken for a return, the offer put that member back
//! into what a device outside the call believes ("Join call", with nobody in it) and showed them
//! as "connecting…" to one in it, pursued until the pursuit was spent.
//!
//! Every leave this device is told of is noted here for as long as an offer sent before it can
//! still arrive, whether this device is in the call, rung for it or outside it. The two stamps
//! compared are the sender's: a leave's expiry less [`CALL_SIGNAL_TTL_SECS`], and the offer's
//! `created_at`.
//!
//! * An offer that rings carries the *ring's* stamp, whenever it was sent. A device sends them
//!   once, as it starts or answers the call, and comes back with `resume` offers only: after a
//!   leave of that very device one is always old. From another device of the member's it is
//!   not: one of them declines, another answers.
//! * A `resume` offer is stamped as it is sent: old if that is not later than a leave of the
//!   device that sends it. A leave is the member's, whichever of their devices said it, but two
//!   devices have two clocks, and somebody can hang up on the one and come back on the other at
//!   once: another device's offer is old only if it is clearly older ([`TWO_CLOCKS`]).
//!
//! The other way round, a leave can come after the offer of the return that followed it: then it
//! says nothing any more ([`overtaken`]). It used to mark that person as gone until their next
//! word, seconds later or never, while they were getting in.
//!
//! Whole seconds are compared, and somebody can leave and come back within one: the offers of a
//! return are stamped later than our own last leave ([`stamp`]). An older version stamps them as
//! they are; its second word, seconds later, is taken.

use client_core::callstate::{CALL_CLOCK_SKEW_SECS, CALL_SIGNAL_TTL_SECS};
use client_core::history::KeptLeave;

use crate::*;

/// How far the clocks of two devices of one account may be apart (seconds): each knows the
/// relay's to a second or two.
const TWO_CLOCKS: u64 = 5;
/// Leaves kept at once: several full calls' worth.
const KEPT: usize = 64;

/// The leaves this device was told of, and its own (`SeenCalls::leaves`), and the returns.
#[derive(Default)]
pub(crate) struct Leaves(Vec<KeptLeave>, Vec<Return>);

/// The newest `resume` offer of `device` for a call.
struct Return {
    call_instance: String,
    device: String,
    at: u64,
}

impl Leaves {
    /// A lock's: what is worth keeping for the unlock.
    pub(super) fn kept(&self) -> Vec<KeptLeave> {
        let mut leaves = self.0.clone();
        leaves.retain(|l| matters(l, now_secs()));
        leaves
    }

    pub(super) fn back(&mut self, kept: Vec<KeptLeave>) {
        self.0 = kept;
    }

    /// Whether the device `device` itself left `call_instance`.
    pub(super) fn device_left(&self, call_instance: &str, device: &str) -> bool {
        self.0
            .iter()
            .any(|l| l.call_instance == call_instance && l.device == device)
    }
}

/// An offer sent before `leave` can still be valid at `now`.
fn matters(leave: &KeptLeave, now: u64) -> bool {
    still_to_come(leave.at, now)
}

/// What was sent before `at` can still arrive, and be valid, at `now`.
fn still_to_come(at: u64, now: u64) -> bool {
    at + CALL_SIGNAL_TTL_SECS + 2 * CALL_CLOCK_SKEW_SECS >= now
}

/// This device tells the call's members, or its starter, that it is not in `call_instance` (any
/// more), at `at`.
pub(crate) fn note_ours(s: &mut Session, call_instance: &str, at: u64) {
    if let Some(account) = s.account.as_ref() {
        let me = account.ratchet_ref().identity_key();
        note(s, call_instance, &me, false, at);
    }
}

/// `device` left `call_instance` at `at`; `whole`: and its member with it.
pub(crate) fn note(s: &mut Session, call_instance: &str, device: &str, whole: bool, at: u64) {
    let member = s.history.attribute_device(device);
    let now = now_secs();
    let leaves = &mut s.group_seen.leaves.0;
    leaves.retain(|l| {
        matters(l, now) && !(l.call_instance == call_instance && l.device == device && l.at <= at)
    });
    if leaves.len() >= KEPT {
        leaves.remove(0);
    }
    leaves.push(KeptLeave {
        call_instance: call_instance.into(),
        member,
        device: device.into(),
        whole,
        at,
    });
}

/// Whether the offer `device` sent for `call_instance`, stamped `created_at`, was sent before a
/// leave this device has been told of.
pub(crate) fn outdated(
    s: &Session,
    call_instance: &str,
    device: &str,
    created_at: u64,
    resume: bool,
) -> bool {
    let leaves = &s.group_seen.leaves;
    if !resume {
        return leaves.device_left(call_instance, device);
    }
    let member = s.history.attribute_device(device);
    leaves.0.iter().any(|l| {
        l.call_instance == call_instance
            && if l.device == device {
                created_at <= l.at
            } else {
                l.whole && l.member == member && created_at + TWO_CLOCKS < l.at
            }
    })
}

/// A `resume` offer of `device`, stamped `at` and not [`outdated`]: it is in `call_instance`.
pub(crate) fn came_back(s: &mut Session, call_instance: &str, device: &str, at: u64) {
    let now = now_secs();
    let returns = &mut s.group_seen.leaves.1;
    let same = |r: &Return| r.call_instance == call_instance && r.device == device;
    if returns.iter().any(|r| same(r) && r.at >= at) {
        return;
    }
    // (As long as a leave from before it can still arrive.)
    returns.retain(|r| still_to_come(r.at, now) && !same(r));
    if returns.len() >= KEPT {
        returns.remove(0);
    }
    returns.push(Return {
        call_instance: call_instance.into(),
        device: device.into(),
        at,
    });
}

/// Whether the leave of `call_instance` that `device` said at `at` is older than a return of its
/// member's this device has been told of: they are in the call. (Another device's return has to be
/// clearly later, as in [`outdated`].)
pub(crate) fn overtaken(s: &Session, call_instance: &str, device: &str, at: u64) -> bool {
    let member = s.history.attribute_device(device);
    s.group_seen.leaves.1.iter().any(|r| {
        r.call_instance == call_instance
            && if r.device == device {
                r.at > at
            } else {
                r.at > at + TWO_CLOCKS && s.history.attribute_device(&r.device) == member
            }
    })
}

/// The stamp of an offer of ours that brings us (back) into `call_instance`: now, and later than
/// our own last leave of it.
pub(crate) fn stamp(s: &Session, call_instance: &str) -> u64 {
    let now = now_secs();
    let me = s
        .account
        .as_ref()
        .map(|a| a.ratchet_ref().identity_key())
        .unwrap_or_default();
    let left = s
        .group_seen
        .leaves
        .0
        .iter()
        .filter(|l| l.call_instance == call_instance && l.device == me)
        .map(|l| l.at)
        .max();
    match left {
        // (A leave far ahead of the clock is a clock set back: no offer waits for it.)
        Some(at) if at >= now && at - now < CALL_CLOCK_SKEW_SECS / 2 => at + 1,
        _ => now,
    }
}
