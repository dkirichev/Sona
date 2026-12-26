use super::group_control::{
    send_group_call_claim_to_coordinator, send_offers_for_group, spawn_group_no_answer_timeout,
};
use crate::*;

/// Establish the pair leg toward `peer_key`, once we know they are in the call.
///
/// The lexicographically smaller identity key owns each pair room.
///
/// A room key is used **once, ever** (`used_call_ids`): if we own the pair and our
/// current ticket was already consumed (their leg died and they are rejoining), the pair's
/// recovery mints fresh rooms, offers them and joins them (`group_recover`) — re-deriving a
/// consumed key would restart the seal counter and reuse nonces.
pub(crate) async fn establish_group_leg(
    inner: Arc<Mutex<Session>>,
    client: Arc<Client>,
    call_instance: String,
    peer_key: String,
    username: String,
    their_ticket: Option<(String, String)>,
) {
    {
        let mut s = inner.lock().await;
        // (Taken out of the group since they offered: no room of theirs, nor one of ours.)
        if super::outcall::gone(&s, &peer_key) {
            return;
        }
        let Some(gc) = s
            .group_call
            .as_mut()
            .filter(|g| g.call_instance == call_instance)
        else {
            return;
        };
        // Their other device has the call now (`group_takeover`): this one is not brought back.
        if super::group_recover::replaced(gc, &peer_key, &username) {
            return;
        }
        if gc.my_key.as_str() >= peer_key.as_str() {
            // They own the pair: the room is theirs, decided under this lock (held while
            // our leg to them is still up — `group_legs::owners_room`).
            let Some(ticket) = their_ticket else {
                return; // their offer hasn't arrived yet; it will
            };
            let Some((call_id, key_b64)) =
                super::group_legs::owners_room(gc, &peer_key, &username, ticket, 0)
            else {
                return;
            };
            drop(s);
            super::group_legs::join_leg(
                inner,
                client,
                call_instance,
                peer_key,
                call_id,
                key_b64,
                false,
            )
            .await;
            return;
        }
        // We own the pair: our room. Nothing to do while they are heard.
        if gc.connected.lock().unwrap().contains_key(&peer_key) {
            return;
        }
        let asked = their_ticket.is_some();
        // Not a member we rang, and they have not asked: nothing of ours to offer. One who
        // asks — a member's offer for this very call — is brought in all the same: we may
        // never have rung them (our ring's post to them failed, we came back to the call
        // owning no room of theirs), or it is another device of theirs coming in to take the
        // call over (`group_takeover`).
        if !gc.my_tickets.contains_key(&username) && !asked {
            return;
        }
        if !gc.legs_added.contains(&peer_key) {
            // The room we announced to them, if it is still unused: theirs to join, ours
            // to join now.
            let current = gc
                .my_tickets
                .get(&username)
                .filter(|(id, _)| !gc.used_call_ids.contains(id))
                .cloned();
            if let Some((call_id, key_b64)) = current {
                gc.used_call_ids.insert(call_id.clone());
                gc.legs_added.insert(peer_key.clone());
                drop(s);
                super::group_legs::join_leg(
                    inner,
                    client,
                    call_instance,
                    peer_key,
                    call_id,
                    key_b64,
                    true,
                )
                .await;
                return;
            }
        } else if !asked {
            return; // in a room for them already, or joining one
        }
        // Used once already: the pair dropped, or they ask again while not heard in the room
        // we sit in. Bring it back (`group_recover`) — one recovery per pair, or two rooms
        // go out and the two ends can each take a different one.
        let again = gc.recover_cadence.again;
        // The room we sit in for them (they ask while not heard in it): offered again
        // first — they may never have had it.
        let sitting_in = gc
            .legs_added
            .contains(&peer_key)
            .then(|| gc.my_tickets.get(&username).cloned())
            .flatten();
        let install = gc.install;
        let Some(recovery) = super::group_recover::register(gc, &peer_key) else {
            if asked {
                if let Some(recovery) = gc.recovering.get(&peer_key) {
                    recovery.asked(again);
                }
            }
            return;
        };
        let pair = super::group_recover::Pair {
            inner: inner.clone(),
            client: client.clone(),
            call_instance,
            install,
            peer_key,
            username,
        };
        drop(s);
        super::group_recover::run_owner(pair, recovery, sitting_in).await;
    }
}

/// Whether a group call of the device `inner` has a media engine: always, but in a unit test only
/// if the test brought one.
pub(super) fn has_an_engine(inner: &Arc<Mutex<Session>>) -> bool {
    #[cfg(test)]
    return super::group_world::seat_of(inner).is_some();
    #[cfg(not(test))]
    {
        let _ = inner;
        true
    }
}

/// Start local audio + the mesh engine and install the [`GroupCallCtl`]. Legs are fed
/// in later as presence is learned (see [`start_group_leg`]). Returns what was held for the
/// call meanwhile (see `group_join::install_group_call`).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn spawn_group_call(
    inner: &Arc<Mutex<Session>>,
    client: &Arc<Client>,
    group_id: String,
    group_name: String,
    call_instance: String,
    ring_id: String,
    ring_handle: String,
    coordinator: GroupCoordinator,
    deadline: GroupRingDeadline,
    my_key: String,
    my_tickets: std::collections::HashMap<String, (String, String)>,
    setup: super::group_join::GroupSetup,
) -> Result<super::group_join::Installed, String> {
    // Before the microphone opens: a join whose call ended meanwhile stops here, and one
    // still going starts with the mute its claim has held since the win.
    // The caps its members' devices advertised are the ones its ring, claim and join
    // collected (a call we ring starts knowing none).
    let (mute, peer_caps) = {
        let mut s = inner.lock().await;
        let mute = super::group_join::starting_mute(&s, &call_instance, &setup)?;
        // (On from another call of the group: as it was there.)
        let carried = matches!(setup, super::group_join::GroupSetup::Rejoin { .. })
            .then(|| super::group_glare::take_mute(&mut s, &group_id));
        let mute = carried.flatten().unwrap_or(mute);
        (
            mute,
            super::group_join::starting_caps(&s, &call_instance, &setup),
        )
    };
    // A unit test never opens the machine's sound devices: its engine is the test's, if it has one.
    #[cfg(test)]
    if let Some(seat) = super::group_world::seat_of(inner) {
        let call = super::group_media::Setup {
            group_id,
            group_name,
            call_instance,
            ring_id,
            ring_handle,
            coordinator,
            deadline,
            my_key,
            my_tickets,
            media: crate::call::switches::CallMedia::inert_over_mute(mute),
            peer_caps,
        };
        return super::group_world::play(seat, inner, client, call, &setup).await;
    }
    if cfg!(test) {
        return Err("a unit test does not start a call's audio".into());
    }
    #[cfg(target_os = "android")]
    android_media::ensure_mic_permission();
    let (audio, aux_tx) = eng()
        .spawn_blocking(audio::start)
        .await
        .map_err(|e| e.to_string())??;

    // Mute and shared-audio level are per-call; the saved per-contact levels are not.
    crate::call::volume::reset_for_new_call();
    let call = super::group_media::Setup {
        group_id,
        group_name,
        call_instance,
        ring_id,
        ring_handle,
        coordinator,
        deadline,
        my_key,
        my_tickets,
        // The call's switches, a 1:1 call's kind: the mute the engine reads (the one held
        // since before the install), and the guard that ends whatever the call captures
        // when the call ends, however it ends.
        media: crate::call::switches::CallMedia::over_mute(mute),
        peer_caps,
    };
    // The voice-only engine with group sharing off (or not built yet), exactly as before —
    // its share-audio ring thrown away; the group media engine with it on.
    let assembled = match super::group_media::engine() {
        super::group_media::Engine::Voice => super::group_media::voice(inner, client, call, audio),
        super::group_media::Engine::Media => {
            let platform = super::group_media::platform(&call.media.toggles);
            super::group_media::media(
                inner,
                client,
                call,
                audio,
                aux_tx,
                platform,
                |legs, io, shared, stop, events| {
                    client_core::groupshare::run::run_group_media(legs, io, shared, stop, events)
                },
            )
        }
    };
    // The engine, and the pump that turns its events into the page's and clears the call
    // when it ends. The lock was released across audio start-up: a coordinator
    // cancellation or our own hangup may have ended this call in the meantime — the
    // install refuses then.
    super::group_media::launch(
        &mut *inner.lock().await,
        client,
        assembled,
        &setup,
        |task| {
            eng().spawn(task);
        },
    )
}

/// Start a group call: ring every member and wait in the (per-pair) rooms we own.
///
/// Same lock discipline as [`call_start`]: member rosters are warmed, offers posted, and
/// pair rooms joined with the session mutex released.
#[tauri::command]
pub async fn group_call_start(
    state: tauri::State<'_, AppState>,
    group_id: String,
) -> Result<(), String> {
    call_pressed(&state.inner, &group_id)
        .await
        .map_err(super::relay_busy::in_words)
}

/// The press on the group's call button. Somebody else's ring of the group can have got here a
/// moment before it, and the page not have shown it yet: then the press answers that ring.
pub(crate) async fn call_pressed(
    inner: &Arc<Mutex<Session>>,
    group_id: &str,
) -> Result<(), String> {
    let slot = {
        let mut s = inner.lock().await;
        // (A call of its own, whatever an earlier way in left behind.)
        super::group_glare::keep_mute(&mut s, group_id, None);
        let rings = s.group_incoming.as_ref();
        if rings.is_some_and(|ring| ring.group_id == group_id) {
            let pressed = super::group_glare::Carried {
                mute: None,
                started: true,
            };
            return accept_shown(inner, &mut s, pressed);
        }
        CallSlot::reserve_locked(inner, &mut s).ok_or("already in a call")?
    };
    let started = group_call_start_inner(inner, group_id).await;
    // Hung up before it rang anybody: whatever it ran into on its way down is no news.
    match slot.release().await {
        true => started,
        false => Ok(()),
    }
}

/// What the group's call button does: get into the group's running call when this device
/// believes one runs (`group_rejoin`) — never a second call that rings everyone busy in
/// the first — else start one. A call found over by then is started afresh.
pub(crate) async fn group_call_start_inner(
    inner: &Arc<Mutex<Session>>,
    group_id: &str,
) -> Result<(), String> {
    let seen = super::group_seen::running(&*inner.lock().await, group_id);
    if let Some(seen) = seen {
        match super::group_rejoin::rejoin_group_call(inner, seen).await {
            Err(error) if error == super::group_rejoin::CALL_OVER => {}
            joined => return joined,
        }
    }
    start_fresh_group_call(inner, group_id).await
}

/// Ring every member: a new call of the group (`group_call_start_inner` once it found no
/// running call to join; `group_rejoin` when the one it went back to had ended) — as soon as
/// the relay takes the offers (`relay_busy`).
pub(crate) async fn start_fresh_group_call(
    inner: &Arc<Mutex<Session>>,
    group_id: &str,
) -> Result<(), String> {
    use super::relay_busy;
    let give_up = tokio::time::Instant::now() + relay_busy::GIVE_UP;
    loop {
        match ring_the_group(inner, group_id).await {
            Err(error) if relay_busy::refused(&error) => {
                super::group_start::wait_to_ring(inner, group_id, give_up).await?;
            }
            started => return started,
        }
    }
}

/// The members of `group_id` besides us, `me`.
pub(super) fn others_in(s: &Session, group_id: &str, me: &str) -> Vec<client_core::GroupMember> {
    let members = s.history.group(group_id).map(|g| g.members.iter());
    let others = members.into_iter().flatten();
    others
        .filter(|m| !s.history.is_me(m, me))
        .cloned()
        .collect()
}

/// Whose devices a call's offers go to: every member's, and our own others.
pub(super) fn whom_to_warm(others: &[client_core::GroupMember], me: &str) -> Vec<String> {
    let others = others.iter().map(|m| m.username.clone());
    others.chain([me.to_string()]).collect()
}

/// [`ring_every_member`], unless somebody else's ring of this group comes before our offers are
/// out: then we answer that one (`group_glare`).
async fn ring_the_group(inner: &Arc<Mutex<Session>>, group_id: &str) -> Result<(), String> {
    let reserved = {
        let mut s = inner.lock().await;
        let reserved = super::group_start::reserved(&s)?;
        super::group_glare::prepares(&mut s, Some(group_id));
        reserved
    };
    let rung = ring_every_member(inner, group_id, reserved).await;
    {
        let mut s = inner.lock().await;
        if super::group_start::given_up(&s, reserved).is_ok() {
            super::group_glare::prepares(&mut s, None);
        }
    }
    match rung {
        Err(gave_way) if gave_way == super::group_glare::GAVE_WAY => Ok(()),
        rung => rung,
    }
}

async fn ring_every_member(
    inner: &Arc<Mutex<Session>>,
    group_id: &str,
    reserved: u64,
) -> Result<(), String> {
    let (client, me, my_key, group_name, others) = {
        let s = inner.lock().await;
        let client = s.client.clone().ok_or("not configured")?;
        let account = s.account.as_ref().ok_or("locked")?;
        let me = account.account_id().to_string();
        let my_key = account.ratchet_ref().identity_key();
        let group = s.history.group(group_id).ok_or("unknown group")?;
        crate::cmd::groups::ensure_in_group(group)?;
        let others = others_in(&s, group_id, &me);
        (client, me, my_key, group.name.clone(), others)
    };
    if others.is_empty() {
        return Err("this group has no other members".into());
    }
    if others.len() + 1 > MAX_GROUP_CALL_MEMBERS {
        return Err(format!(
            "group calls support up to {MAX_GROUP_CALL_MEMBERS} members"
        ));
    }
    // Off-lock: every member's verified roster (so their linked devices are rung) and our
    // own (for the sibling terminal fan). Preparation below is then network-free.
    // The deadlines stamped below leave this device in the relay's time (see
    // `sync_call_clock`); normally a no-op.
    let clock = sync_call_clock(&client, std::time::Duration::from_millis(2500));
    let names = whom_to_warm(&others, &me);
    let warm = async {
        tokio::join!(
            super::warm::warm_routes_at_once(inner, &client, &names),
            clock
        );
        check_group_names(inner, &client, group_id).await;
    };
    // Somebody else's ring of this group meanwhile: there is nothing left to look up, ours will
    // not be (`before_ours` below).
    tokio::select! {
        () = warm => {}
        () = super::group_glare::until_another_rings(inner, group_id) => {}
    }

    let call_instance = client_core::call::CallTicket::mint().call_id;
    let ring_id = client_core::callstate::random_call_id();
    let created_at = now_secs();
    let deadline = GroupRingDeadline {
        created_at,
        ring_expires_at: created_at.saturating_add(client_core::callstate::CALL_RING_TIMEOUT_SECS),
        expires_at: created_at.saturating_add(client_core::callstate::CALL_SIGNAL_TTL_SECS),
    };
    // The call is the session's from before a single offer leaves: a member's claim that
    // beats the install is held for it, and a hang-up finds it (`group_start`). In one hold with
    // the names it begins with (who is who may have been learnt while the relay was asked):
    // from here on they stay.
    let ring_handle = client_core::callstate::random_call_id();
    let (coordinator, others) = {
        let mut s = inner.lock().await;
        if !is_current(&s, &client) {
            return Err("not configured".into());
        }
        // Hung up while the members were looked up: not one offer goes out.
        super::group_start::given_up(&s, reserved)?;
        if super::group_glare::before_ours(inner, &client, &mut s, group_id) {
            return Err(super::group_glare::GAVE_WAY.into());
        }
        let coordinator_device_id = s.history.self_device_id();
        let name = super::group_control::my_name(&s, group_id);
        let coordinator = GroupCoordinator {
            identity_key: my_key.clone(),
            reply_to_mailbox: client
                .device_mailbox(&name, &coordinator_device_id)
                .map_err(|error| error.to_string())?,
            username: name,
            device_id: coordinator_device_id,
        };
        super::group_start::begin_start(
            &mut s,
            group_id,
            &call_instance,
            &ring_id,
            &ring_handle,
            &coordinator,
        );
        crate::group_list::follow_calls(&mut s);
        (coordinator, others_in(&s, group_id, &me))
    };
    let started = super::group_start::start_offered_group_call(
        inner,
        &client,
        group_id,
        group_name,
        &call_instance,
        &ring_id,
        &ring_handle,
        coordinator,
        deadline,
        my_key,
        &others,
    )
    .await;
    match started {
        Ok(installed) => {
            // Another call of the group goes on instead: whoever has answered ours is told, and
            // answers that one.
            let gave_way = super::group_glare::give_way(
                inner,
                &client,
                &mut *inner.lock().await,
                &call_instance,
            );
            if gave_way {
                return Ok(());
            }
            super::group_start::decide_held_claims(inner, &client, installed.claims).await;
            // Ring timeout: nobody joined → tear down and tell everyone we're gone.
            spawn_group_no_answer_timeout(inner.clone(), client, call_instance);
            Ok(())
        }
        // Not one member was rung: the start waits for the relay (`wait_to_ring`).
        Err(error) if super::relay_busy::refused(&error) => Err(error),
        Err(gave_way) if gave_way == super::group_glare::GAVE_WAY => Err(gave_way),
        Err(error) => {
            super::group_start::abandon_start(&client, &mut *inner.lock().await, &call_instance);
            Err(error)
        }
    }
}

/// Accept the pending group ring: announce ourselves to every member (fresh pair
/// tickets) and join the legs of everyone already known to be in the call.
#[tauri::command]
pub async fn group_call_accept(state: tauri::State<'_, AppState>) -> Result<(), String> {
    group_call_accept_inner(&state.inner).await
}

/// See [`call_accept_inner`] — same rationale, group flavor.
pub(crate) async fn group_call_accept_inner(inner: &Arc<Mutex<Session>>) -> Result<(), String> {
    accept_shown(inner, &mut *inner.lock().await, Default::default())
}

fn accept_shown(
    inner: &Arc<Mutex<Session>>,
    s: &mut Session,
    carried: super::group_glare::Carried,
) -> Result<(), String> {
    let offer = s.group_incoming.take().ok_or("no incoming group call")?;
    eng().accept_ring(&offer.ring_handle, false);
    if s.call.is_some()
        || s.group_call.is_some()
        || s.claiming.is_some()
        || s.answering.is_some()
        || s.group_claiming.is_some()
        || s.call_setup
    {
        return Err("already in a call".into());
    }
    let client = s.client.clone().ok_or("not configured")?;
    let of = (offer.group_id.clone(), offer.ring_handle.clone());
    match claim_ring(inner, &client, s, offer, carried) {
        Ok(()) => eng().emit("group_call", serde_json::json!({ "kind": "claiming" })),
        // (Which tells the page, whoever pressed Answer.)
        Err(why) => super::group_answer::failed(s, (&of.0, &of.1), why),
    }
    Ok(())
}

/// Answer the ring `offer`: this device's claim goes to its coordinator and waits in the session
/// for the winner. `carried`: what comes along from another call of the group this device was
/// getting into, or had started (`group_glare`).
pub(super) fn claim_ring(
    inner: &Arc<Mutex<Session>>,
    client: &Arc<Client>,
    s: &mut Session,
    offer: PendingGroupOffer,
    mut carried: super::group_glare::Carried,
) -> Result<(), String> {
    let answering_device_id = s.history.self_device_id();
    s.account.as_ref().ok_or("locked")?;
    let my_username = super::group_control::my_name(s, &offer.group_id);
    let reply_to_mailbox = client
        .device_mailbox(&my_username, &answering_device_id)
        .map_err(|error| error.to_string())?;
    let claim_nonce = client_core::callstate::random_call_id();
    let expires_at = offer
        .deadline
        .expires_at
        .min(now_secs().saturating_add(client_core::callstate::CALL_SIGNAL_TTL_SECS));
    if expires_at <= now_secs() {
        let _ = record_call_terminal(
            s,
            &offer.call_instance,
            &offer.ring_id,
            client_core::callstate::CallTerminalReason::Expired,
        );
        return Err("group call expired".into());
    }
    let _ = s.calls().registry.transition(
        &offer.call_instance,
        &offer.ring_id,
        client_core::callstate::CallPhase::Claiming,
        now_secs(),
    );
    let (sent, claim) = crate::outbox::sends(s, |s| {
        send_group_call_claim_to_coordinator(
            client,
            s,
            &offer.coordinator,
            &offer.group_id,
            &offer.call_instance,
            &offer.ring_id,
            &claim_nonce,
            &answering_device_id,
            &reply_to_mailbox,
            expires_at,
        )
    });
    if let Err(error) = sent.and_then(|()| s.persist()) {
        // Not on the disk, so not to be posted, now or later.
        super::group_answer::withdraw(s, &offer, &claim);
        return Err(match claim.is_empty() {
            true => error, // not even sealed
            false => crate::outbox::NOT_SAVED.into(),
        });
    }
    let call_instance = offer.call_instance.clone();
    // Muted by its user, or its audio taken by another call, before the winner is named.
    let mute = || super::switches::Mute::new(Arc::default());
    carried.mute.get_or_insert_with(mute);
    s.crossing.pressed = carried.started.then(|| call_instance.clone());
    // What our offers will need: asked for while the coordinator decides, not after it has.
    let me = s.account.as_ref().map(|a| a.account_id().to_string());
    let me = me.unwrap_or_default();
    let names = whom_to_warm(&others_in(s, &offer.group_id, &me), &me);
    let warming = super::warm::Warming::begin(inner, client, names);
    s.group_claiming = Some(PendingGroupClaim {
        offer,
        claim_nonce: claim_nonce.clone(),
        answering_device_id,
        won: None,
        offers_out: false,
        carried,
        warming,
    });
    // No winner within seconds (the starter's device off, locked, cut off): we get in by
    // ourselves (`group_fallback`), long before the claim's own deadline.
    let answer = (call_instance.as_str(), claim_nonce.as_str());
    super::group_fallback::arm(inner, client, answer, claim, expires_at);
    super::group_join::spawn_claim_timeout(inner, call_instance, claim_nonce, expires_at);
    s.word.awaited(); // the starter's, that this device is the one
    Ok(())
}

/// Complete a coordinator-approved group answer. Only the exact winning device reaches
/// this path. The call being joined is its won claim in `group_claiming` (see
/// `group_join`), which keeps collecting other members' offers until `spawn_group_call`
/// installs the call by taking it; `Err(JOIN_ENDED)` when something else ended it first.
pub(crate) async fn finish_group_call_accept(
    inner: &Arc<Mutex<Session>>,
    client: &Arc<Client>,
    call_instance: &str,
    claim_nonce: &str,
) -> Result<(), String> {
    finish_group_call_accept_within(
        inner,
        client,
        call_instance,
        claim_nonce,
        super::group_join::JOIN_WARM_UP_GIVEUP,
    )
    .await
}

/// [`finish_group_call_accept`], its warm-up bounded by `warm_up` (tests shorten it).
pub(crate) async fn finish_group_call_accept_within(
    inner: &Arc<Mutex<Session>>,
    client: &Arc<Client>,
    call_instance: &str,
    claim_nonce: &str,
    warm_up: std::time::Duration,
) -> Result<(), String> {
    use super::group_join::{won_claim, GroupSetup, JOIN_ENDED};
    let (me, my_key, others, target, warming) = {
        let s = inner.lock().await;
        let claim = won_claim(&s, call_instance, claim_nonce).ok_or(JOIN_ENDED)?;
        let (offer, warming) = (&claim.offer, claim.warming.clone());
        let account = s.account.as_ref().ok_or("locked")?;
        let me = account.account_id().to_string();
        let my_key = account.ratchet_ref().identity_key();
        let group = s.history.group(&offer.group_id).ok_or("unknown group")?;
        let others: Vec<client_core::GroupMember> = group
            .members
            .iter()
            .filter(|member| !s.history.is_me(member, &me))
            .cloned()
            .collect();
        let target = (
            offer.group_id.clone(),
            offer.group_name.clone(),
            offer.ring_id.clone(),
            offer.ring_handle.clone(),
            offer.coordinator.clone(),
            offer.deadline,
        );
        (me, my_key, others, target, warming)
    };
    let (group_id, group_name, ring_id, ring_handle, coordinator, deadline) = target;
    // Announce ourselves to every member: their rosters are warmed off-lock first, exactly as
    // the coordinator did when it rang (since our answer, as a rule: `claim_ring`) — within a
    // bound, because the won claim keeps the account busy meanwhile.
    let warmed = tokio::time::timeout(warm_up, async {
        let names = whom_to_warm(&others, &me);
        warming.finish(inner, client, &names).await;
        check_group_names(inner, client, &group_id).await;
    })
    .await;
    if warmed.is_err() {
        return Err("the group call could not be prepared in time".into());
    }
    // Still ours — and from this moment our offers may be out: an end of the join is told
    // to every member from here (`leave_unjoined`), not to the coordinator alone.
    {
        let mut s = inner.lock().await;
        let Some(claim) = s.group_claiming.as_mut().filter(|claim| {
            claim.won.is_some()
                && claim.claim_nonce == claim_nonce
                && claim.offer.call_instance == call_instance
        }) else {
            return Err(JOIN_ENDED.into());
        };
        claim.offers_out = true;
    }
    let offered = loop {
        let offered = send_offers_for_group(
            inner,
            client,
            &group_id,
            call_instance,
            &ring_id,
            &coordinator,
            deadline,
            &others,
        )
        .await;
        // The relay takes nothing from us just now, and said when it will.
        let refused = |error: &String| super::relay_busy::refused(error);
        if !offered.as_ref().is_err_and(refused) {
            break offered;
        }
        let wanted = || async {
            let s = inner.lock().await;
            won_claim(&s, call_instance, claim_nonce).is_some()
        };
        let until = deadline.expires_at;
        if !super::group_answer::until_relay_takes(client, until, wanted).await {
            break offered;
        }
    };
    let my_tickets = match offered {
        Ok(tickets) => tickets,
        Err(error) => {
            // Some may have got through before it failed (or timed out).
            super::group_join::leave_unjoined(
                client,
                &mut *inner.lock().await,
                &group_id,
                call_instance,
                &ring_id,
                &coordinator,
            );
            return Err(error);
        }
    };
    let held = match spawn_group_call(
        inner,
        client,
        group_id.clone(),
        group_name,
        call_instance.to_string(),
        ring_id.clone(),
        ring_handle,
        coordinator.clone(),
        deadline,
        my_key,
        my_tickets,
        GroupSetup::Join {
            claim_nonce: claim_nonce.to_string(),
        },
    )
    .await
    {
        Ok(installed) => installed.offers,
        Err(error) => {
            // Our offers are out and the call is not coming up here, whoever ended it.
            super::group_join::leave_unjoined(
                client,
                &mut *inner.lock().await,
                &group_id,
                call_instance,
                &ring_id,
                &coordinator,
            );
            return Err(error);
        }
    };
    // Join everyone whose offer arrived while we rang, claimed or joined.
    super::group_join::join_held_offers(inner, client, call_instance, held);
    // Redundant self-terminal survives a reordered or lost coordinator winner — and tells
    // another of our devices that is in this call that we have it now (`group_takeover`).
    // (Not if the call has already gone from here — handed over to another of our devices
    // that joined at the same moment, say: then it is that one's to say.)
    {
        let mut s = inner.lock().await;
        if s.group_call
            .as_ref()
            .is_some_and(|g| g.call_instance == call_instance)
        {
            let said_at = ring_terminal_selfsync(
                client,
                &mut s,
                call_instance,
                &ring_id,
                client_core::callstate::CallTerminalReason::AnsweredElsewhere,
            );
            super::group_takeover::took_over(&mut s, call_instance, said_at);
            // What another of ours said of this call while we were on our way in.
            super::group_takeover::weigh_kept(&mut s, call_instance);
        }
    }
    // Bound connecting if everyone left between the ring and our accept.
    spawn_group_no_answer_timeout(inner.clone(), client.clone(), call_instance.to_string());
    Ok(())
}
