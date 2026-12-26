//! Who is not in a group any more is not in its running call either.
//!
//! [`follow`] compares the calls this device has to do with to their groups' members, after
//! everything that may have changed those: what was received, a list signed here, a look-up, chats
//! handed over. Nothing is announced for it and nobody is believed but the group's list and a
//! member's own leave (`History::gone_from_group`, which says when it cannot tell: then the leg
//! stays).
//!
//! * **Somebody else is gone**: as if they had left the call, but their leg is ended from here
//!   (`GroupCallCtl::leg_ends`). What would bring the pair back asks the group's members first, as
//!   it did, or [`gone`]. Still ringing, they are told by the call's starter that the ring is over.
//! * **We are gone**: the call is hung up here, or stops ringing. Which call it was is kept: let in
//!   again while it runs, the group's button gets into it.
//!
//! A locked vault has no call, and reads no list: a ring it shows goes on until the starter's word,
//! its end, or the unlock.

use client_core::callstate::CallTerminalReason;
use client_core::GroupMember;

use super::group_control::{send_group_call_terminal_to, Told};
use crate::*;

/// The device `peer` belongs to somebody who is gone from the group of the call we are in.
pub(crate) fn gone(s: &Session, peer: &str) -> bool {
    let call = s.group_call.as_ref();
    call.is_some_and(|gc| s.history.gone_with_device(&gc.group_id, peer).is_some())
}

/// The members of groups may have changed: their calls follow.
pub(crate) fn follow(inner: &Arc<Mutex<Session>>, s: &mut Session) {
    if s.account.is_none() {
        return;
    }
    for group_id in crate::group_list::in_a_call(s) {
        if let Some(why) = s.history.why_out_ourselves(&group_id) {
            out_ourselves(s, &group_id, why);
            continue;
        }
        for member in s.history.gone_from_group(&group_id).members {
            out_of_ring(inner, s, &group_id, &member);
            out_of_call(s, &group_id, &member);
            out_of_seen(s, &group_id, &member);
        }
    }
}

/// We are about to leave `group_id` ourselves.
pub(crate) fn leave_call(s: &mut Session, group_id: &str) {
    if s.account.is_some() && s.history.group(group_id).is_some_and(|g| !g.left) {
        end_ours(s, group_id, None);
    }
}

fn out_ourselves(s: &mut Session, group_id: &str, why: &str) {
    if end_ours(s, group_id, Some(why)) {
        crate::diag!("[group] not in the group any more: its call ends here");
    }
}

/// Hang up the call of `group_id`, on whatever way it is, or turn its ring down. `why`: what the
/// page says to it.
fn end_ours(s: &mut Session, group_id: &str, why: Option<&str>) -> bool {
    let ring = s.group_incoming.take_if(|ring| ring.group_id == group_id);
    let busy = super::group_seen::busy_with(s, group_id);
    if ring.is_none() && !busy {
        return false;
    }
    let ended = serde_json::json!({ "kind": "ended", "error": why });
    eng().emit("group_call", ended); // (first: what comes after it is about no call)
    let reason = CallTerminalReason::DeclinedHere;
    if let Some(client) = s.client.clone() {
        let kept = super::group_glare::dismiss(s, group_id, reason);
        for ring in kept.iter().chain(&ring) {
            super::group_end::say_declined(&client, s, ring);
        }
    }
    if let Some(ring) = ring {
        eng().cancel_ring(&ring.ring_handle, "");
        let _ = record_call_terminal(s, &ring.call_instance, &ring.ring_id, reason);
        super::group_seen::ring_over(s, &ring, false);
    }
    if super::group_seen::busy_with(s, group_id) {
        let _ = super::group_end::hang_up(s);
    }
    true
}

/// Rings and answers of ours: what `member` offered is no invitation any more.
fn out_of_ring(inner: &Arc<Mutex<Session>>, s: &mut Session, group_id: &str, member: &GroupMember) {
    let history = &s.history;
    let theirs = |key: &String| history.gone_with_device(group_id, key).as_ref() == Some(member);
    let mut nobody = None;
    let claimed = s.group_claiming.as_mut();
    let claimed = claimed.map(|claim| (claim.won.is_none(), &mut claim.offer));
    let ringing = s.group_incoming.as_mut().map(|ring| (true, ring));
    for (waits, ring) in [ringing, claimed].into_iter().flatten() {
        let had = ring.offers.len();
        if ring.group_id == group_id {
            ring.offers.retain(|key, _| !theirs(key));
        }
        if waits && ring.offers.is_empty() && had > 0 {
            nobody = Some((ring.call_instance.clone(), ring.ring_id.clone()));
        }
    }
    s.crossing.take_back(group_id, theirs);
    if let (Some((call, ring)), Some(client)) = (nobody, s.client.clone()) {
        super::group_nobody::arm(inner, &client, &call, &ring, now_secs());
    }
}

/// The call we are in: their legs end, and they are shown as somebody who left.
fn out_of_call(s: &mut Session, group_id: &str, member: &GroupMember) {
    let history = &s.history;
    let Some(gc) = s.group_call.as_mut().filter(|gc| gc.group_id == group_id) else {
        return;
    };
    let name = &member.username;
    let theirs = |key: &&String| history.gone_with_device(group_id, key).as_ref() == Some(member);
    let connected = gc.connected.lock().unwrap().clone();
    let held = gc.legs_added.iter().chain(gc.leg_ends.keys());
    let held = held.chain(gc.held_reoffers.keys());
    let held = held.chain(gc.caps_seen.keys()).chain(connected.keys());
    let mut keys: Vec<String> = held
        .chain(gc.recovering.keys())
        .filter(theirs)
        .cloned()
        .collect();
    keys.sort();
    keys.dedup();
    let rung = gc.my_tickets.remove(name).is_some();
    let has_leg = |key| gc.legs_added.contains(key) || gc.leg_ends.contains_key(key);
    let done = gc.departed.contains(name) && !keys.iter().any(has_leg);
    if !rung && (keys.is_empty() || done) {
        return;
    }
    crate::diag!("[group] {name} is not in the group any more: out of its call");
    gc.departed.insert(name.clone());
    gc.returning.remove(name);
    gc.reoffer_attempts.remove(name);
    gc.answer_arbiters.remove(&member.identity_key);
    for key in &keys {
        gc.legs_added.remove(key);
        gc.held_reoffers.remove(key);
        gc.refused.remove(key);
        gc.caps_owed.remove(key);
        if let Some(recovery) = gc.recovering.get(key) {
            recovery.supersede();
        }
        if let Some(end) = gc.leg_ends.remove(key) {
            let _ = end.send(true); // (the engine says that the leg is gone, and the pump the page)
        }
        super::group_pump::member_left(gc, key, name, false);
    }
    // Not heard yet: nothing above has told the page. (To it any word but "left" is a drop.)
    if !keys.iter().any(|key| gc.stage.was_heard(key)) {
        eng().emit(
            "group_call",
            serde_json::json!({ "kind": "peer_left", "username": name, "reason": "left" }),
        );
    }
    // Rung, and not in it: their devices stop, as at the end of any ring.
    let rings = keys.is_empty() && gc.deadline.ring_expires_at >= now_secs();
    let (call, ring, by) = (
        gc.call_instance.clone(),
        gc.ring_id.clone(),
        gc.coordinator.clone(),
    );
    let client = s.client.clone();
    if let Some(client) = client.filter(|_| rings && super::auth::local_group_coordinator(s, &by)) {
        let told = Told {
            gone: Some(member),
            ..Default::default()
        };
        let reason = CallTerminalReason::Expired;
        send_group_call_terminal_to(&client, s, group_id, &call, &ring, &by, reason, told);
    }
}

/// A call we are not in: they are not in it either.
fn out_of_seen(s: &mut Session, group_id: &str, member: &GroupMember) {
    let Some(seen) = s.group_seen.get(group_id) else {
        return;
    };
    let history = &s.history;
    let theirs = |key: &&String| history.gone_with_device(group_id, key).as_ref() == Some(member);
    let keys: Vec<String> = seen.present.keys().filter(theirs).cloned().collect();
    let call = seen.call_instance.clone();
    for key in keys {
        super::group_seen::terminal_seen(s, group_id, &call, &key, &member.username, false);
    }
}
