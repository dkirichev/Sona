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
        let Some(gc) = s
            .group_call
            .as_mut()
            .filter(|g| g.call_instance == call_instance)
        else {
            return;
        };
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
        if !gc.my_tickets.contains_key(&username) {
            return; // not a member we rang — refuse quietly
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
            peer_key,
            username,
        };
        drop(s);
        super::group_recover::run_owner(pair, recovery, sitting_in).await;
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
    let mute = super::group_join::starting_mute(&*inner.lock().await, &call_instance, &setup)?;
    #[cfg(target_os = "android")]
    android_media::ensure_mic_permission();
    let (audio, _aux_tx) = eng()
        .spawn_blocking(audio::start)
        .await
        .map_err(|e| e.to_string())??;

    let muted = mute.engine_flag();
    // Per-listener volumes, shared with the mixing engine. Seeded per member as their
    // leg connects (below) — that is the first moment the peer key can be resolved to a
    // username, and it lands with the first frames.
    let gains = client_core::groupcall::PeerGains::default();
    // Mute and shared-audio level are per-call; the saved per-contact levels are not.
    crate::call::volume::reset_for_new_call();
    let connected: Arc<std::sync::Mutex<std::collections::HashMap<String, String>>> =
        Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
    let connected_at = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let (leg_tx, leg_rx) = tokio::sync::mpsc::unbounded_channel();
    let (ev_tx, mut ev_rx) = tokio::sync::mpsc::unbounded_channel();

    {
        let muted = muted.clone();
        let gains = gains.clone();
        eng().spawn(async move {
            let _ =
                client_core::groupcall::run_group_call(leg_rx, audio, stop_rx, muted, gains, ev_tx)
                    .await;
        });
    }

    // Event pump: engine → UI; clears the session state when the engine ends.
    {
        use client_core::groupcall::GroupCallEvent;
        let inner = inner.clone();
        let client = client.clone();
        let connected = connected.clone();
        let call_instance = call_instance.clone();
        let ring_id = ring_id.clone();
        let gains = gains.clone();
        eng().spawn(async move {
            while let Some(ev) = ev_rx.recv().await {
                match ev {
                    GroupCallEvent::PeerConnected { peer_key } => {
                        {
                            let mut s = inner.lock().await;
                            let transition = s.calls().registry.transition(
                                &call_instance,
                                &ring_id,
                                client_core::callstate::CallPhase::Active,
                                now_secs(),
                            );
                            if !matches!(
                                transition,
                                client_core::callstate::TransitionDecision::Applied
                                    | client_core::callstate::TransitionDecision::Duplicate
                            ) {
                                if let Some(gc) =
                                    s.group_call.take_if(|g| g.call_instance == call_instance)
                                {
                                    super::group_end::log_group_end(
                                        &gc,
                                        "its ring is no longer active here",
                                    );
                                    let _ = gc.stop.send(true);
                                }
                                let _ = record_call_terminal(
                                    &mut s,
                                    &call_instance,
                                    &ring_id,
                                    client_core::callstate::CallTerminalReason::TransportError,
                                );
                                eng().emit("group_call", serde_json::json!({ "kind": "ended" }));
                                break;
                            }
                        }
                        // A working leg: the member's budget is whole again, any recovery
                        // of the pair stops, and it counts as connected (the first one: the
                        // call connected — `connected_at`).
                        let username = super::group_recover::mark_heard(
                            &mut *inner.lock().await,
                            &call_instance,
                            &peer_key,
                        );
                        // Apply this member's remembered volume now that the leg has a
                        // name to look it up by. Until this point they play as sent,
                        // which is a frame or two — the event lands with their audio.
                        {
                            let s = inner.lock().await;
                            let gain = s.history.voice_gain(&username);
                            if gain != client_core::call::GAIN_UNITY {
                                gains.set(&peer_key, gain);
                            }
                        }
                        eng().emit(
                            "group_call",
                            serde_json::json!({ "kind": "peer_connected", "username": username }),
                        );
                    }
                    GroupCallEvent::PeerLeft { peer_key } => {
                        let username = connected.lock().unwrap().remove(&peer_key);
                        super::group_recover::peer_left(
                            &inner,
                            &client,
                            &call_instance,
                            &peer_key,
                            username.clone(),
                        )
                        .await;
                        eng().emit(
                            "group_call",
                            serde_json::json!({
                                "kind": "peer_left",
                                "username": username.unwrap_or_default(),
                            }),
                        );
                    }
                    GroupCallEvent::Ended => {
                        let mut s = inner.lock().await;
                        if let Some(gc) = s.group_call.take_if(|g| g.call_instance == call_instance)
                        {
                            super::group_end::log_group_end(&gc, "the media engine stopped");
                            log_group_call_event(
                                &mut s,
                                &gc.group_id,
                                &call_end_label(
                                    "Group call",
                                    true,
                                    gc.connected_at.load(std::sync::atomic::Ordering::Relaxed),
                                ),
                            );
                            eng().emit("group_call", serde_json::json!({ "kind": "ended" }));
                        }
                        break;
                    }
                }
            }
        });
    }

    // The lock was released across audio start-up: a coordinator cancellation or our own
    // hangup may have ended this call in the meantime — the install refuses then.
    let call = GroupCallCtl {
        call_instance,
        ring_id,
        ring_handle,
        group_id,
        group_name,
        coordinator,
        deadline,
        my_key,
        mute,
        gains: gains.clone(),
        legs_added: std::collections::HashSet::new(),
        my_tickets,
        used_call_ids: std::collections::HashSet::new(),
        departed: std::collections::HashSet::new(),
        reoffer_attempts: std::collections::HashMap::new(),
        held_reoffers: std::collections::HashMap::new(),
        recovering: std::collections::HashMap::new(),
        leg_rooms: std::collections::HashMap::new(),
        recover_cadence: super::group_recover::CADENCE,
        answer_arbiters: std::collections::HashMap::new(),
        connected,
        connected_at,
        leg_tx,
        stop: stop_tx,
    };
    super::group_join::install_group_call(&mut *inner.lock().await, client, call, &setup)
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
    let inner = state.inner.clone();
    let slot = CallSlot::reserve(&inner).await?;
    let started = group_call_start_inner(&inner, &group_id).await;
    slot.release().await;
    started
}

async fn group_call_start_inner(inner: &Arc<Mutex<Session>>, group_id: &str) -> Result<(), String> {
    let (client, me, my_key, group_name, others) = {
        let s = inner.lock().await;
        let client = s.client.clone().ok_or("not configured")?;
        let account = s.account.as_ref().ok_or("locked")?;
        let me = account.account_id().to_string();
        let my_key = account.ratchet_ref().identity_key();
        let group = s.history.group(group_id).ok_or("unknown group")?;
        crate::cmd::groups::ensure_in_group(group)?;
        let others: Vec<client_core::GroupMember> = group
            .members
            .iter()
            .filter(|m| m.username != me)
            .cloned()
            .collect();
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
    for member in &others {
        warm_call_routes(inner, &client, &member.username).await;
    }
    warm_call_routes(inner, &client, &me).await;
    // The deadlines stamped below leave this device in the relay's time (see
    // `sync_call_clock`); normally a no-op.
    sync_call_clock(&client, std::time::Duration::from_millis(2500)).await;

    let call_instance = client_core::call::CallTicket::mint().call_id;
    let ring_id = client_core::callstate::random_call_id();
    let created_at = now_secs();
    let deadline = GroupRingDeadline {
        created_at,
        ring_expires_at: created_at.saturating_add(client_core::callstate::CALL_RING_TIMEOUT_SECS),
        expires_at: created_at.saturating_add(client_core::callstate::CALL_SIGNAL_TTL_SECS),
    };
    let coordinator = {
        let s = inner.lock().await;
        if !is_current(&s, &client) {
            return Err("not configured".into());
        }
        let coordinator_device_id = s.history.self_device_id();
        GroupCoordinator {
            username: me.clone(),
            identity_key: my_key.clone(),
            reply_to_mailbox: client
                .device_mailbox(&me, &coordinator_device_id)
                .map_err(|error| error.to_string())?,
            device_id: coordinator_device_id,
        }
    };

    // The call is the session's from before a single offer leaves: a member's claim that
    // beats the install is held for it, and a hang-up finds it (`group_start`).
    let ring_handle = client_core::callstate::random_call_id();
    super::group_start::begin_start(
        &mut *inner.lock().await,
        group_id,
        &call_instance,
        &ring_id,
        &ring_handle,
        &coordinator,
    );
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
            super::group_start::decide_held_claims(inner, &client, installed.claims).await;
            // Ring timeout: nobody joined → tear down and tell everyone we're gone.
            spawn_group_no_answer_timeout(inner.clone(), client, call_instance);
            Ok(())
        }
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
    let mut s = inner.lock().await;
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
    let answering_device_id = s.history.self_device_id();
    let my_username = s.account.as_ref().ok_or("locked")?.account_id().to_string();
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
            &mut s,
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
    send_group_call_claim_to_coordinator(
        &client,
        &mut s,
        &offer.coordinator,
        &offer.group_id,
        &offer.call_instance,
        &offer.ring_id,
        &claim_nonce,
        &answering_device_id,
        &reply_to_mailbox,
        expires_at,
    )?;
    s.persist()?;
    let call_instance = offer.call_instance.clone();
    s.group_claiming = Some(PendingGroupClaim {
        offer,
        claim_nonce: claim_nonce.clone(),
        answering_device_id,
        won: None,
        offers_out: false,
    });
    eng().emit("group_call", serde_json::json!({ "kind": "claiming" }));
    super::group_join::spawn_claim_timeout(inner, call_instance, claim_nonce, expires_at);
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
    let (me, my_key, others, target) = {
        let s = inner.lock().await;
        let offer = &won_claim(&s, call_instance, claim_nonce)
            .ok_or(JOIN_ENDED)?
            .offer;
        let account = s.account.as_ref().ok_or("locked")?;
        let me = account.account_id().to_string();
        let my_key = account.ratchet_ref().identity_key();
        let group = s.history.group(&offer.group_id).ok_or("unknown group")?;
        let others: Vec<client_core::GroupMember> = group
            .members
            .iter()
            .filter(|member| member.username != me)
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
        (me, my_key, others, target)
    };
    let (group_id, group_name, ring_id, ring_handle, coordinator, deadline) = target;
    // Announce ourselves to every member: warm their rosters off-lock first, exactly as
    // the coordinator did when it rang — within a bound, because the won claim keeps the
    // account busy meanwhile, and stopping as soon as the join is ended.
    let warmed = tokio::time::timeout(warm_up, async {
        for member in &others {
            warm_call_routes(inner, client, &member.username).await;
            if won_claim(&*inner.lock().await, call_instance, claim_nonce).is_none() {
                return false;
            }
        }
        warm_call_routes(inner, client, &me).await;
        true
    })
    .await;
    match warmed {
        Err(_) => return Err("the group call could not be prepared in time".into()),
        Ok(false) => return Err(JOIN_ENDED.into()),
        Ok(true) => {}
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
    let my_tickets = match send_offers_for_group(
        inner,
        client,
        &group_id,
        call_instance,
        &ring_id,
        &coordinator,
        deadline,
        &others,
    )
    .await
    {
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
    // Redundant self-terminal survives a reordered or lost coordinator winner.
    ring_terminal_selfsync(
        client,
        &mut *inner.lock().await,
        call_instance,
        &ring_id,
        client_core::callstate::CallTerminalReason::AnsweredElsewhere,
    );
    // Bound connecting if everyone left between the ring and our accept.
    spawn_group_no_answer_timeout(inner.clone(), client.clone(), call_instance.to_string());
    Ok(())
}
