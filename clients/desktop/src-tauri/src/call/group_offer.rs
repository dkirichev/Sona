use super::auth::{
    valid_offer_shape, verified_group_coordinator, verified_group_member, verified_member_device,
};
use crate::*;
use client_core::groupshare::{local_group_caps, supports_group_share};

/// This device advertises `gshare1` (group sharing is on here).
fn we_can_share() -> bool {
    supports_group_share(&local_group_caps())
}

/// Whether an offer from `key` for the call in progress — stamped `created_at` by its
/// sender, naming room `call_id` — is that device's newest word on itself, to learn its caps
/// from. Not when an offer it stamped later has been learnt from already: a delayed copy of
/// an old one (an owner's re-offer of a room the pair has since moved on from, which
/// `group_legs::owners_room` refuses as older) would otherwise put back what the device said
/// before. Nor when its room was used here already (a replay). Equal stamps: this one, the
/// later delivery. A member who leaves starts afresh (`group_pump::member_left`).
pub(crate) fn caps_fresh(gc: &mut GroupCallCtl, key: &str, call_id: &str, created_at: u64) -> bool {
    if gc.used_call_ids.contains(call_id) {
        return false;
    }
    let newest = gc.caps_seen.entry(key.to_string()).or_insert(0);
    if created_at < *newest {
        return false;
    }
    *newest = created_at;
    true
}

/// Whether `call_instance` is the call we are in, ring for, answer or start, and that is one of
/// another group than `group_id`. A call is of one group, and who may be in it that group's
/// members: its number under another group is not that call.
fn of_another_group(s: &Session, call_instance: &str, group_id: &str) -> bool {
    let calls = [
        (s.group_call.as_ref()).map(|c| (&c.call_instance, &c.group_id)),
        (s.group_incoming.as_ref()).map(|o| (&o.call_instance, &o.group_id)),
        (s.group_claiming.as_ref()).map(|c| (&c.offer.call_instance, &c.offer.group_id)),
        (s.group_starting.as_ref()).map(|c| (&c.call_instance, &c.group_id)),
    ];
    let mut calls = calls.into_iter().flatten();
    calls.any(|(call, of)| call == call_instance && of != group_id)
}

/// An inbound group-call OFFER: the ring itself, and every later member's leg for a call
/// already accepted. Split out of `signal.rs` (size ratchet) — the answer-side group
/// controls live in `group_signal.rs`, and everything here is the offer path.
pub(crate) async fn handle_group_call_offer(
    inner: &Arc<Mutex<Session>>,
    client: &Arc<Client>,
    event: InboundEvent,
) {
    match event {
        InboundEvent::GroupCallOfferedV2 {
            sender_identity_key,
            group_id,
            call_instance_id: call_instance,
            ring_id,
            offer_id,
            call_id,
            key_b64,
            created_at,
            ring_expires_at,
            expires_at,
            caller_device_id,
            coordinator_username,
            coordinator_identity_key,
            coordinator_device_id,
            coordinator_reply_to_mailbox,
            resume,
            caps,
            ..
        } => {
            let mut s = inner.lock().await;
            if !valid_offer_shape(
                &[&call_instance, &ring_id, &offer_id],
                &call_id,
                &key_b64,
                created_at,
                ring_expires_at,
                expires_at,
                now_secs(),
            ) {
                return;
            }
            // (Not in a group we were taken out of: its calls are not ours any more.)
            let group = s.history.group(&group_id).filter(|g| !g.left);
            let Some(group) = group.cloned() else {
                return;
            };
            if !verified_group_member(&s.history, &group, &sender_identity_key)
                || !verified_member_device(
                    &s.history,
                    &group,
                    &sender_identity_key,
                    &caller_device_id,
                )
                || (sender_identity_key == coordinator_identity_key
                    && caller_device_id != coordinator_device_id)
            {
                return;
            }
            if of_another_group(&s, &call_instance, &group_id) {
                crate::diag!("[group] an offer for a call of another group: passed over");
                return;
            }
            let claimed = GroupCoordinator {
                username: coordinator_username,
                identity_key: coordinator_identity_key.clone(),
                device_id: coordinator_device_id.clone(),
                reply_to_mailbox: coordinator_reply_to_mailbox,
            };
            let known = verified_group_coordinator(client, &s.history, &group_id, &group, &claimed);
            // (Such a call is one that runs: nothing rings in the name of somebody unknown.)
            let before_us = || super::auth::starter_before_us(client, &s.history, &claimed);
            let Some(coordinator) = known.or_else(|| resume.then(before_us).flatten()) else {
                return;
            };
            // Who it is, the key says: the name the group shows them under, not the one that came
            // along.
            let username =
                super::auth::member_username(&s.history, &group_id, &sender_identity_key)
                    .unwrap_or_default();
            // Sent before its sender left the call: not a return.
            if super::group_left::outdated(
                &s,
                &call_instance,
                &sender_identity_key,
                created_at,
                resume,
            ) {
                crate::diag!("[group] an offer older than its sender's leave: passed over");
                return;
            }
            if resume {
                let device = &sender_identity_key;
                super::group_left::came_back(&mut s, &call_instance, device, created_at);
            }
            let active_match = s.group_call.as_ref().is_some_and(|call| {
                call.call_instance == call_instance
                    && call.ring_id == ring_id
                    && call.coordinator.identity_key == coordinator_identity_key
                    && call.coordinator.device_id == coordinator_device_id
            });
            // A call another of our own devices started: our account is in it there. It does
            // not ring here when a member gets in; its button gets into it (`group_seen`).
            let my_key = s.account.as_ref().map(|a| a.ratchet_ref().identity_key());
            let started_elsewhere = my_key.as_ref() != Some(&coordinator_identity_key)
                && s.history.is_own_device(&coordinator_identity_key);
            if started_elsewhere && !resume && !active_match {
                // (A locked device may have rung for it: the wake says nothing of whose it is.)
                if let Some(ring) = adopt_capsule_ring(&mut s, &call_instance, &ring_id) {
                    eng().cancel_ring(&ring, "");
                }
                let answered = client_core::callstate::CallTerminalReason::AnsweredElsewhere;
                record_call_terminal(&mut s, &call_instance, &ring_id, answered);
            }
            // A `resume` offer never rings. For a call we are not in, it still says its
            // sender is in that call (a member coming back, a pair's owner bringing back a
            // pair our restart dropped): the call button joins it (`group_seen`).
            if resume && !active_match {
                super::group_seen::offer_seen(
                    &mut s,
                    super::group_seen::OfferSeen {
                        group_id: &group_id,
                        call_instance: &call_instance,
                        ring_id: &ring_id,
                        coordinator,
                        sender_key: &sender_identity_key,
                        username,
                        ticket: (&call_id, &key_b64),
                        created_at,
                        expires_at,
                        caps: &caps,
                        deadline: None,
                    },
                );
                // A ring of ours for this group, nobody in it yet, moves into that call.
                super::group_redirect::follow_if_ringing(inner, client, &s, &group_id);
                return;
            }
            // A group ring's registry record is keyed by `ring_id`, and so is the capsule
            // that may have announced it first — take that presentation over, exactly as
            // the 1:1 path does, or a locked phone that already showed the generic ring
            // gets a second one when the encrypted offer lands.
            let mut adopted = None;
            let retention = call_retention_secs(&s); // before `s.calls()` borrows mutably
            if !resume && !active_match {
                match s.calls().registry.receive_offer(
                    &call_instance,
                    &ring_id,
                    created_at,
                    ring_expires_at,
                    now_secs(),
                    retention,
                ) {
                    client_core::callstate::OfferDecision::Ring => {
                        adopted = adopt_capsule_ring(&mut s, &call_instance, &ring_id);
                    }
                    client_core::callstate::OfferDecision::Duplicate => {
                        adopted = adopt_capsule_ring(&mut s, &call_instance, &ring_id);
                        // A capsule made this a "duplicate": it is not one — this is the
                        // layer carrying the media capability, so it owns the ring now.
                        // Without a capsule to adopt, a real duplicate offer from a second
                        // member is still expected here (each member offers its own leg).
                    }
                    // Our ring of this call is over (we declined it, missed it, left the
                    // call): it does not ring again — and its sender, joining late, is in
                    // it (`group_seen`).
                    client_core::callstate::OfferDecision::Suppressed(_) => {
                        super::group_seen::offer_seen(
                            &mut s,
                            super::group_seen::OfferSeen {
                                group_id: &group_id,
                                call_instance: &call_instance,
                                ring_id: &ring_id,
                                coordinator,
                                sender_key: &sender_identity_key,
                                username,
                                ticket: (&call_id, &key_b64),
                                created_at,
                                expires_at,
                                caps: &caps,
                                deadline: Some(GroupRingDeadline {
                                    created_at,
                                    ring_expires_at,
                                    expires_at,
                                }),
                            },
                        );
                        super::group_redirect::follow_if_ringing(inner, client, &s, &group_id);
                        return;
                    }
                    client_core::callstate::OfferDecision::Expired
                    | client_core::callstate::OfferDecision::Invalid
                    | client_core::callstate::OfferDecision::Capacity => return,
                }
            }
            // Already in this call: the offer is presence + ticket — start the leg.
            // A fresh offer also un-marks a departed member (they are rejoining); and a
            // member's, to the pair's owner, gives the owner's offers of the way back their
            // budget again (`group_recover`). Not the owner's to the member: the member's
            // own asks are spent only on the pair being heard, or two ends whose voice never
            // meets would wake each other for as long as the call lasts.
            if let Some(gc) = s.group_call.as_mut().filter(|g| {
                g.call_instance == call_instance
                    && g.ring_id == ring_id
                    && g.coordinator.identity_key == coordinator_identity_key
                    && g.coordinator.device_id == coordinator_device_id
                    // (A call we came back to may not know its ring's deadlines.)
                    && (resume
                        || g.rejoin.is_some()
                        || (g.deadline.created_at == created_at
                            && g.deadline.ring_expires_at == ring_expires_at
                            && g.deadline.expires_at == expires_at))
            }) {
                // A device of theirs the call moved away from, back on its own (an old device
                // after a long outage): not taken back in while the other one is heard.
                if super::group_recover::replaced(gc, &sender_identity_key, &username) {
                    crate::diag!("[group] {username}: an old device of theirs is back; the call is on another: not taken in");
                    return;
                }
                // A device that left beside another of its member's is back.
                gc.takeover.left.remove(&sender_identity_key);
                let was_departed = gc.departed.remove(&username);
                if was_departed {
                    gc.returning.insert(username.clone());
                }
                // Somebody not heard yet has a tile from now on: the page asks who is here.
                if !gc
                    .connected
                    .lock()
                    .unwrap()
                    .values()
                    .any(|n| *n == username)
                {
                    eng().emit(
                        "group_call",
                        serde_json::json!({ "kind": "coming", "username": username }),
                    );
                }
                // A member's word since we came back: the call runs (`group_rejoin`).
                if let Some(rejoin) = gc.rejoin.as_mut() {
                    rejoin.evidence = true;
                }
                // Before the leg, owner or not: what a device says about itself holds
                // whichever side of glare its ticket falls on — a re-offer of a dropped pair
                // included (`client_core::groupshare::PeerCaps`) — unless it is not its
                // newest word.
                let fresh = caps_fresh(gc, &sender_identity_key, &call_id, created_at);
                if fresh {
                    gc.peer_caps.learn(&sender_identity_key, &caps);
                }
                let we_own = gc.my_key.as_str() < sender_identity_key.as_str();
                // An owner's `resume` room — a member coming back, or bringing back a pair
                // its restart dropped — gets no offer of ours in return: we take the room.
                // Then it would never learn what we can see, and would send us nothing but
                // voice: we tell it once the pair is heard.
                if fresh && resume && !we_own && supports_group_share(&caps) && we_can_share() {
                    gc.caps_owed.insert(sender_identity_key.clone());
                }
                if we_own {
                    gc.reoffer_attempts.remove(&username);
                    // They were busy when we offered them our room: they do not have it.
                    if gc.refused.remove(&sender_identity_key) {
                        super::group_legs::offer_again(inner, client, gc, &username);
                    }
                    // We own the pair: the offer is presence, the room is ours.
                    eng().spawn(establish_group_leg(
                        inner.clone(),
                        client.clone(),
                        call_instance,
                        sender_identity_key,
                        username,
                        Some((call_id, key_b64)),
                    ));
                } else {
                    // A member coming back into the call (a `resume` offer from one who left,
                    // or whose room we never took): see `ask_back`.
                    let returning = resume
                        && (was_departed || !gc.leg_rooms.contains_key(&sender_identity_key));
                    if let Some((call_id, key_b64)) = super::group_legs::owners_room(
                        gc,
                        &sender_identity_key,
                        &username,
                        (call_id, key_b64),
                        created_at,
                    ) {
                        let ask = returning
                            .then(|| ask_back(gc, &sender_identity_key))
                            .flatten();
                        // Their room, decided here and now, in the order the owner's offers
                        // are delivered and by the owner's own stamp on them — a spawned task
                        // could take two of them the other way round. Only the join waits.
                        eng().spawn(super::group_legs::join_leg(
                            inner.clone(),
                            client.clone(),
                            call_instance.clone(),
                            sender_identity_key.clone(),
                            call_id,
                            key_b64,
                            false,
                        ));
                        if let Some((recovery, after)) = ask {
                            eng().spawn(super::group_recover::run_member_paced(
                                super::group_recover::Pair {
                                    inner: inner.clone(),
                                    client: client.clone(),
                                    call_instance,
                                    install: gc.install,
                                    peer_key: sender_identity_key,
                                    username,
                                },
                                recovery,
                                vec![after],
                            ));
                        }
                    }
                }
                return;
            }
            if resume {
                return;
            }
            // Already ringing for this call: collect the ticket for the accept.
            if let Some(pending) = s.group_incoming.as_mut().filter(|o| {
                o.call_instance == call_instance
                    && o.ring_id == ring_id
                    && o.coordinator.identity_key == coordinator_identity_key
                    && o.coordinator.device_id == coordinator_device_id
                    && o.deadline.created_at == created_at
                    && o.deadline.ring_expires_at == ring_expires_at
                    && o.deadline.expires_at == expires_at
            }) {
                pending.peer_caps.learn(&sender_identity_key, &caps);
                pending
                    .offers
                    .insert(sender_identity_key, (username, call_id, key_b64));
                return;
            }
            // Claimed — or won and being joined (`group_join`): another member who joined at
            // the same moment offers its leg here, and it is held for the call, not rung.
            if let Some(pending) = s.group_claiming.as_mut().filter(|claim| {
                claim.offer.call_instance == call_instance
                    && claim.offer.ring_id == ring_id
                    && claim.offer.coordinator.identity_key == coordinator_identity_key
                    && claim.offer.coordinator.device_id == coordinator_device_id
                    && claim.offer.deadline.created_at == created_at
                    && claim.offer.deadline.ring_expires_at == ring_expires_at
                    && claim.offer.deadline.expires_at == expires_at
            }) {
                pending.offer.peer_caps.learn(&sender_identity_key, &caps);
                pending
                    .offer
                    .offers
                    .insert(sender_identity_key, (username, call_id, key_b64));
                return;
            }
            let peer_caps = client_core::groupshare::PeerCaps::default();
            peer_caps.learn(&sender_identity_key, &caps);
            let ring = PendingGroupOffer {
                call_instance,
                ring_id,
                ring_handle: adopted.unwrap_or_else(client_core::callstate::random_call_id),
                group_id,
                group_name: group.name,
                rang_by_username: username.clone(),
                coordinator,
                deadline: GroupRingDeadline {
                    created_at,
                    ring_expires_at,
                    expires_at,
                },
                offers: std::collections::HashMap::from([(
                    sender_identity_key,
                    (username, call_id, key_b64),
                )]),
                peer_caps,
            };
            // Another call of this group rings here, or is being started or joined: one of the
            // two goes on, and the other is not refused meanwhile (`group_glare`).
            if let Some(ring) = super::group_glare::takes_in(inner, client, &mut s, ring) {
                ring_or_busy(inner, client, &mut s, ring);
            }
        }
        _ => {}
    }
}

/// A ring this device has nothing of yet, by the member whose offer is its only one, or by
/// several (one kept beside another call of the group: `group_glare`): it rings, or this device
/// is busy.
pub(super) fn ring_or_busy(
    inner: &Arc<Mutex<Session>>,
    client: &Arc<Client>,
    s: &mut Session,
    ring: PendingGroupOffer,
) {
    // Busy with anything else, or the sender is blocked: silent decline for
    // this instance only (mirrors the 1:1 auto-decline).
    if call_slot_free(s) && !ring.offers.keys().any(|key| s.history.peer_blocked(key)) {
        start_ring(inner, s, ring);
        return;
    }
    let by = &ring.coordinator;
    let actor_device_id = s.history.self_device_id();
    let expires_at = now_secs().saturating_add(client_core::callstate::CALL_SIGNAL_TTL_SECS);
    let mut envelopes = Vec::new();
    for (key, (username, _, _)) in &ring.offers {
        let Some(account) = s.account.as_mut() else {
            return;
        };
        let contact = s.history.device_contact(username, key);
        envelopes.extend(client.prepare_group_call_terminal_v2(
            account,
            &contact,
            &ring.group_id,
            &ring.call_instance,
            &ring.ring_id,
            client_core::callstate::CallTerminalReason::Busy,
            &actor_device_id,
            &by.username,
            &by.identity_key,
            &by.device_id,
            expires_at,
        ));
    }
    let _ = post_call_controls(client, s, &envelopes);
    // Busy in a call of the same group: the ringer is shown into it as well.
    if let Some((key, (username, _, _))) = ring.offers.get_key_value(&by.identity_key) {
        super::group_redirect::redirect(
            inner,
            client,
            s,
            &super::group_redirect::Ring {
                group_id: &ring.group_id,
                call_instance: &ring.call_instance,
                sender_key: key,
                sender_device: &by.device_id,
                username,
                coordinator_key: &by.identity_key,
                coordinator_device: &by.device_id,
            },
        );
    }
    // And it leaves the trace a ring nobody took leaves, as a 1:1 call does.
    super::busy_ring::group_told_busy(inner, s, ring);
}

/// Ring.
pub(super) fn start_ring(inner: &Arc<Mutex<Session>>, s: &mut Session, ring: PendingGroupOffer) {
    let (group_name, ring_handle) = (ring.group_name.clone(), ring.ring_handle.clone());
    let (from, call_instance) = (ring.rang_by_username.clone(), ring.call_instance.clone());
    let ring_expires_at = ring.deadline.ring_expires_at;
    // (Told busy before, it rings after all: how it ends is this ring's to say.)
    s.busy_group_rings
        .retain(|told| told.call_instance != ring.call_instance);
    s.group_incoming = Some(ring);
    eng().emit(
        "group_call",
        serde_json::json!({ "kind": "incoming", "name": group_name, "from": from }),
    );
    // Native group ring — identical path to 1:1 with the group name as the
    // display name; skipped when the app is on screen (in-app UI rings).
    // Headset-button session starts unconditionally, same as 1:1.
    let ring_name = ring_title(s, &group_name);
    eng().start_system_call(&ring_handle, &ring_name, false, true);
    if !eng().on_screen() {
        eng().show_ring(&ring_handle, &ring_name, true);
    }
    super::ring_kept::started(s);
    spawn_ring_timeout(inner, call_instance, ring_expires_at);
}

/// The ring of `call_instance`, if it still rings at its end, is missed.
pub(super) fn spawn_ring_timeout(
    inner: &Arc<Mutex<Session>>,
    call_instance: String,
    ring_expires_at: u64,
) {
    let inner = inner.clone();
    eng().spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(
            ring_expires_at.saturating_sub(now_secs()),
        ))
        .await;
        let mut s = inner.lock().await;
        if let Some(o) = s
            .group_incoming
            .take_if(|o| o.call_instance == call_instance)
        {
            let _ = record_call_terminal(
                &mut s,
                &o.call_instance,
                &o.ring_id,
                client_core::callstate::CallTerminalReason::Expired,
            );
            let Some(o) = super::group_glare::ring_over(&inner, &mut s, o, "") else {
                return;
            };
            let ring_name = ring_title(&s, &o.group_name);
            eng().cancel_ring(&o.ring_handle, &ring_name);
            // Missed, not over: the group's call button joins it (`group_seen`).
            super::group_seen::ring_over(&mut s, &o, false);
            log_group_call_event(
                &mut s,
                &o.group_id,
                &format!("📞 Missed group call from {}", o.rang_by_username),
            );
            eng().emit("group_call", serde_json::json!({ "kind": "missed" }));
        }
    });
}

/// The pair with `peer_key` is heard (`group_recover::mark_heard`, under the session lock):
/// if we owe its owner our word on what we can see (`GroupCallCtl::caps_owed`), it goes now
/// — a `resume` offer of a room nobody sits in, as a member's "I am here" is, carrying our
/// caps like every offer. To the owner, with the pair heard, it is presence and caps and
/// nothing more (`establish_group_leg`: nothing to do while they are heard).
///
/// Why it is needed: caps travel only in offers, and in the ring every member offers every
/// other one, so each side of each pair hears from the other. A member coming back
/// (`group_rejoin`), or an owner bringing back a pair its app's restart dropped, offers its
/// rooms, and the members it owns pairs with take them without offering anything back:
/// it never learnt they can see shares, and its share reached only members who happened to
/// offer it something (seen on real app instances). Only with group sharing on at both ends
/// (`caps_owed` is only marked then), so with it off nothing changes on the wire.
pub(crate) fn tell_caps(s: &mut Session, call_instance: &str, peer_key: &str, username: &str) {
    let Some(gc) = s
        .group_call
        .as_mut()
        .filter(|g| g.call_instance == call_instance)
    else {
        return;
    };
    if !gc.caps_owed.remove(peer_key) {
        return;
    }
    let (group_id, ring_id, coordinator, post) = (
        gc.group_id.clone(),
        gc.ring_id.clone(),
        gc.coordinator.clone(),
        gc.recover_cadence.post,
    );
    let Some(client) = s.client.clone().filter(|c| is_current(s, c)) else {
        return;
    };
    // Presence: never a room anyone joins.
    let presence = client_core::call::CallTicket::mint();
    let Some(offers) = super::group_recover::seal_group_offer(
        &client,
        s,
        &group_id,
        call_instance,
        &ring_id,
        &coordinator,
        username,
        &(presence.call_id, presence.key_b64),
    ) else {
        return;
    };
    let _ = s.persist();
    crate::diag!("[group] {username}: told we can see shares (their room, no offer of ours)");
    eng().spawn(async move {
        let inner = eng().session.clone();
        let _ = tokio::time::timeout(post, post_offers(&inner, &client, &offers)).await;
    });
}

/// A member coming back into the call has offered us its room, and we took it. Unless the
/// pair is heard within [`Cadence::rejoin_ask`](super::group_recover::Cadence) we say we are
/// here — it may not be sitting in that room, when it could not tell which of our devices
/// is in the call (`group_rejoin`): our word makes it join its room. Nothing when a recovery
/// of the pair already runs, or for a call that plays a 0.1.69 member.
fn ask_back(
    gc: &mut GroupCallCtl,
    peer_key: &str,
) -> Option<(super::group_recover::Recovery, std::time::Duration)> {
    let after = gc.recover_cadence.rejoin_ask?;
    if gc.connected.lock().unwrap().contains_key(peer_key) {
        return None;
    }
    super::group_recover::register(gc, peer_key).map(|recovery| (recovery, after))
}
