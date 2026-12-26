//! Two calls of one group that both have people in them.
//!
//! Members who call their group at the same moment end in one call (`group_glare`), and one who
//! rings while a call runs is shown into it (`group_redirect`). Nobody is taken out of a call they
//! talk in, though: when each of two calls had people before either heard of the other — half of
//! the group was cut off from the other half as they began, say — both go on, and nobody in them
//! knew why the others did not come.
//!
//! They are told now. Whoever gets into a call offers a leg to every member of the group, those in
//! another call of it included, and leaves are told the same way: a device in the other call keeps
//! what one in none would ([`rang_here`], `group_seen`). Whose offer it was hears back that we are
//! in this call — as somebody hears it who comes back into one: a `resume` offer, which rings
//! nowhere; the starter as before (`group_redirect`), for they may still come over.
//! The page shows who is over there and offers to join them ([`switch`]): the call here is left as
//! a hang-up leaves it, and the other is got into as the group's call button gets into one.
//!
//! Told of a call with two people at least who are not in ours: one alone is ringing still, or has
//! nobody left to talk to, and comes to us.

use std::collections::{BTreeSet, HashSet};

use super::auth::local_group_coordinator;
use super::group_seen::SeenCall;
use crate::*;

const GONE: &str = "The other call has ended";

/// The other call of the group whose call this device is in, and who is in it.
pub(crate) fn other(s: &Session) -> Option<(SeenCall, Vec<String>)> {
    let gc = s.group_call.as_ref()?;
    let call = s.group_seen.get(&gc.group_id)?;
    if call.call_instance == gc.call_instance || s.group_seen.is_over(&call.call_instance) {
        return None;
    }
    let me = s.account.as_ref()?.account_id();
    let here: HashSet<String> = gc.connected.lock().unwrap().values().cloned().collect();
    let there = call.present.values();
    let there = there.filter(|name| *name != me && !here.contains(*name));
    let there: BTreeSet<&String> = there.collect();
    (there.len() >= 2).then(|| (call.clone(), there.into_iter().cloned().collect()))
}

/// `ring`, of another call of the group whose call this device is in or getting into, was told
/// busy here: whoever offers it is in that call.
pub(super) fn rang_here(inner: &Arc<Mutex<Session>>, s: &mut Session, ring: &PendingGroupOffer) {
    for (key, (username, call_id, key_b64)) in &ring.offers {
        let seen = super::group_seen::OfferSeen {
            group_id: &ring.group_id,
            call_instance: &ring.call_instance,
            ring_id: &ring.ring_id,
            coordinator: ring.coordinator.clone(),
            sender_key: key,
            username: username.clone(),
            ticket: (call_id, key_b64),
            created_at: ring.deadline.created_at,
            expires_at: ring.deadline.expires_at,
            caps: &ring.peer_caps.get(key).unwrap_or_default(),
            deadline: Some(ring.deadline),
        };
        super::group_seen::offer_seen(s, seen);
        if *key != ring.coordinator.identity_key {
            say_where_we_are(inner, s, username);
        }
    }
}

/// `username` got into another call of the group than ours: that ours runs, and we are in it.
fn say_where_we_are(inner: &Arc<Mutex<Session>>, s: &mut Session, username: &str) {
    let gc = s.group_call.as_ref();
    let Some(gc) = gc.filter(|gc| !gc.connected.lock().unwrap().is_empty()) else {
        return;
    };
    let (group_id, call, ring_id) = (&gc.group_id, &gc.call_instance, &gc.ring_id);
    let (group_id, call, ring_id) = (group_id.clone(), call.clone(), ring_id.clone());
    let coordinator = gc.coordinator.clone();
    let Some(client) = s.client.clone() else {
        return;
    };
    // (A room nobody waits in: they are offered one we do when they come.)
    let room = client_core::call::CallTicket::mint();
    let room = (room.call_id, room.key_b64);
    let offers = super::group_recover::seal_group_offer(
        &client,
        s,
        &group_id,
        &call,
        &ring_id,
        &coordinator,
        username,
        &room,
    );
    let _ = s.persist();
    if let Some(offers) = offers {
        let inner = inner.clone();
        eng().spawn(async move { post_offers(&inner, &client, &offers).await });
    }
}

/// What is known of the calls of `group_id` changed: the page is told what there is to show.
pub(super) fn tell(s: &Session, group_id: &str) {
    if s.group_call
        .as_ref()
        .is_some_and(|g| g.group_id == group_id)
    {
        let people = other(s).map_or(Vec::new(), |(_, people)| people);
        eng().emit(
            "group_call",
            serde_json::json!({ "kind": "another", "group_id": group_id, "people": people }),
        );
    }
}

/// Out of the call of `group_id` this device is in, and into the other one.
#[tauri::command]
pub async fn group_call_switch(
    state: tauri::State<'_, AppState>,
    group_id: String,
) -> Result<(), String> {
    switch(&state.inner, &group_id).await
}

pub(crate) async fn switch(inner: &Arc<Mutex<Session>>, group_id: &str) -> Result<(), String> {
    let of_group = |(to, _): &(SeenCall, Vec<String>)| to.group_id == group_id;
    // Looked up while we still talk here: what is asked for is not asked again on the way in.
    let (client, names) = {
        let s = inner.lock().await;
        other(&s).filter(of_group).ok_or(GONE)?;
        let me = s.account.as_ref().ok_or("locked")?.account_id();
        let others = super::group::others_in(&s, group_id, me);
        let names = super::group::whom_to_warm(&others, me);
        (s.client.clone().ok_or("not configured")?, names)
    };
    let warm = super::warm::warm_routes_at_once(inner, &client, &names);
    let _ = tokio::time::timeout(super::group_join::JOIN_WARM_UP_GIVEUP, warm).await;
    let (slot, to) = {
        let mut s = inner.lock().await;
        let (to, people) = other(&s).filter(of_group).ok_or(GONE)?;
        if s.call_setup {
            return Err("already in a call".into());
        }
        crate::diag!(
            "[group] over to the other call of the group, {} with {} in it",
            to.call_instance.chars().take(8).collect::<String>(),
            people.len()
        );
        let name = leave_for(&client, &mut s, &to.call_instance)?;
        eng().emit(
            "group_call",
            serde_json::json!({ "kind": "moving", "group_id": group_id, "name": name }),
        );
        let slot = CallSlot::reserve_locked(inner, &mut s).ok_or("already in a call")?;
        (slot, to)
    };
    let joined = super::group_rejoin::rejoin_group_call(inner, to).await;
    if !slot.release().await {
        return Ok(()); // hung up on the way: whoever did has ended it
    }
    joined.map_err(|error| match error == super::group_rejoin::CALL_OVER {
        true => GONE.into(),
        false => error,
    })
}

/// Leave the call we are in, its microphone mute kept for `to`; its group's name. Whoever we were
/// ringing all by ourselves hears where to.
fn leave_for(client: &Arc<Client>, s: &mut Session, to: &str) -> Result<String, String> {
    let gc = s.group_call.as_ref().ok_or(GONE)?;
    let (group_id, name) = (gc.group_id.clone(), gc.group_name.clone());
    let ours = gc.call_instance.clone();
    let mute = gc.media.mute.for_the_next_call();
    let ringing = local_group_coordinator(s, &gc.coordinator)
        && !super::group_leave::others_in(&s.history, gc);
    if ringing {
        let ended = super::group_redirect::cancel_ours(client, s, &ours, to);
        let handle = ended.map(|(handle, _)| handle).unwrap_or_default();
        eng().end_system_call(&handle, telecom::cause::LOCAL);
    } else {
        super::group_end::hang_up(s)?;
    }
    super::group_glare::keep_mute(s, &group_id, Some(mute));
    Ok(name)
}
