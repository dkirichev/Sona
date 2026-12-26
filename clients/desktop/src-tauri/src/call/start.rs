//! Placing a 1:1 call: from the button to its room being up.
//!
//! The session is unlocked across every network wait, so a hang-up, or a call of theirs that
//! goes first (`glare`), can end the call at any point of its start. They take its reservation
//! away and write its terminal down; each step here looks before it does anything that could
//! be seen or heard.

use super::relay_busy;
use crate::*;

/// The reservation went while the call was being set up: whoever took it has ended the call.
const GONE: &str = "the call was given up while it was being set up";

/// Place a call to `username` under the reservation `slot`: ring their devices — as soon as the
/// relay takes the offers (`relay_busy`) — and join the room to wait.
pub(super) async fn start(
    inner: &Arc<Mutex<Session>>,
    username: &str,
    slot: &CallSlot,
) -> Result<(), String> {
    let client = {
        let s = inner.lock().await;
        s.client.clone().ok_or("not configured")?
    };
    let give_up = tokio::time::Instant::now() + relay_busy::GIVE_UP;
    let placed = loop {
        match place(inner, &client, username, slot).await {
            Err(error) if relay_busy::refused(&error) => {
                let wanted = || async { slot.held(&*inner.lock().await) };
                relay_busy::wait(&client, "call", give_up, wanted).await?;
            }
            placed => break placed?,
        }
    };
    bring_up(inner, &client, placed).await
}

/// A call whose offers are out.
struct Placed {
    call_instance_id: String,
    offer_id: String,
    ring_handle: String,
    ticket: client_core::call::CallTicket,
    contact: Contact,
    ring_expires_at: u64,
    ring_fanout: usize,
}

/// Seal the offers of a new call and post them.
async fn place(
    inner: &Arc<Mutex<Session>>,
    client: &Arc<Client>,
    username: &str,
    slot: &CallSlot,
) -> Result<Placed, String> {
    // Off-lock: refresh the callee's verified device roster (so every linked device is
    // rung) and our own (so the terminal self-sync reaches our siblings), then resolve the
    // contact. Preparation below is network-free because of this.
    // Alongside it, make sure the reading of the relay's clock is good: the deadlines
    // stamped below leave this device in relay time, and a stale offset would mistime
    // every one of them. Normally there is nothing to do; when there is, it rides the
    // same wait as the roster refresh instead of adding to it.
    tokio::join!(
        warm_call_routes_with_self(inner, client, username),
        sync_call_clock(client, std::time::Duration::from_millis(2500)),
    );
    let contact = resolve_call_contact(inner, client, username).await?;

    let ticket = client_core::call::CallTicket::mint();
    // A fresh opaque handle for this device's system call: the media room id must never
    // be what the platform's call log is keyed by.
    let ring_handle = client_core::callstate::random_call_id();
    let call_instance_id = client_core::callstate::random_call_id();
    let offer_id = client_core::callstate::random_call_id();
    let created_at = now_secs();
    let ring_expires_at = created_at.saturating_add(client_core::callstate::CALL_RING_TIMEOUT_SECS);
    let expires_at = created_at.saturating_add(client_core::callstate::CALL_SIGNAL_TTL_SECS);
    let (offers, capsules, declined) = {
        let mut s = inner.lock().await;
        if !is_current(&s, client) {
            return Err("not configured".into());
        }
        // Hung up meanwhile, or they are calling us (`glare`): not one offer goes out.
        if !slot.held(&s) {
            return Err(GONE.into());
        }
        let declined = super::ring_kept::called_back(client, &mut s, &contact.identity_key);
        let caller_device_id = s.history.self_device_id();
        let multi = s.multi_device;
        let sess = &mut *s;
        let account = sess.account.as_mut().ok_or("locked")?;
        // Seal the direct copy and every verified-device copy before launching any post,
        // so the primary and linked-device requests enter the relay together.
        let mut offers = vec![client
            .prepare_call_offer_v2(
                account,
                &contact,
                &call_instance_id,
                &offer_id,
                &ticket.call_id,
                &ticket.key_b64,
                created_at,
                ring_expires_at,
                expires_at,
                &caller_device_id,
                "",
            )
            .map_err(|error| error.to_string())?];
        if multi {
            if let Ok(mut extras) = client.extra_call_offer_envelopes_v2(
                account,
                &sess.history,
                &contact,
                &call_instance_id,
                &offer_id,
                &ticket.call_id,
                &ticket.key_b64,
                created_at,
                ring_expires_at,
                expires_at,
                &caller_device_id,
                "",
            ) {
                offers.append(&mut extras);
            }
        }
        // The second delivery layer for the same ring: one minimal capsule per callee
        // device that published a call-control key, naming the same logical call and
        // offer id so a device that receives both rings once.
        let capsules = prepare_capsules(
            &mut s,
            client,
            username,
            &CapsuleBatch {
                kind: client_core::callcapsule::CapsuleKind::Offer,
                call_instance_id: &call_instance_id,
                offer_id: &offer_id,
                video: false,
                group: false,
                created_at,
                ring_expires_at,
                expires_at,
                reason: None,
            },
        );
        // E-6. Reserved BEFORE a single offer leaves this device, because the moment one
        // does a callee may answer, and its claim would otherwise arrive at a session with
        // no `s.call` yet — `spawn_call`'s mic open and room join are still ahead of us —
        // and be dropped with no retry.
        s.outgoing_setup = Some(OutgoingSetup {
            call_instance_id: call_instance_id.clone(),
            offer_id: offer_id.clone(),
            ring_handle: ring_handle.clone(),
            peer_username: contact.username.clone(),
            peer_key: contact.identity_key.clone(),
            claims: Vec::new(),
            busy: Vec::new(),
        });
        s.word.awaited();
        // Envelope preparation advances ratchets even if every relay post fails. And nothing is
        // posted that is not on the disk.
        s.persist().map_err(|error| {
            crate::diag!("[call] not placed, the vault could not be written: {error}");
            crate::outbox::NOT_SAVED.to_string()
        })?;
        (offers, capsules, declined)
    };
    // A call of theirs that is declined for this one is over before this one gets there.
    crate::outbox::until_taken(inner, &declined, std::time::Duration::from_secs(1)).await;
    // Not ahead of offers that the relay is likely to turn away: a locked phone would ring for a
    // call nobody can answer yet.
    let mut capsules = Some(capsules);
    if !client.under_rate_pressure() {
        spawn_capsule_posts(client, capsules.take().unwrap_or_default());
    }
    let results = post_offers(inner, client, &offers).await;
    let ring_fanout = results.iter().filter(|result| result.is_ok()).count();
    if ring_fanout == 0 {
        let may_ring = (results.iter()).any(|r| r.as_ref().is_err_and(|e| e.may_be_in()));
        let error = results
            .into_iter()
            .find_map(Result::err)
            .map(|error| error.to_string())
            .unwrap_or_else(|| "no call target could be reached".into());
        // This call never was. Any capsule of it that got in is told so; and so are their devices,
        // if an offer nobody answered for may have got in: they would ring for a call that is not
        // there, and be busy for the next one.
        let mut s = inner.lock().await;
        let ours = |setup: &mut OutgoingSetup| setup.call_instance_id == call_instance_id;
        let mut ended = Default::default();
        if s.outgoing_setup.take_if(ours).is_none() {
            // Whoever took it has ended the call.
        } else if may_ring {
            crate::diag!("[call] no answer to the offers: ended, in case one is in");
            let cancelled = client_core::callstate::CallTerminalReason::CallerCancelled;
            let (name, key) = (&contact.username, &contact.identity_key);
            (_, ended) = crate::outbox::sends(&mut s, |s| {
                let call = &call_instance_id;
                send_call_terminal_everywhere(client, s, name, key, call, &offer_id, cancelled)
            });
        } else if capsules.is_none() {
            send_terminal_capsules(
                &mut s,
                client,
                username,
                &call_instance_id,
                &offer_id,
                client_core::callstate::CallTerminalReason::Busy,
                expires_at,
            );
        }
        drop(s);
        // Before another one is placed.
        if relay_busy::refused(&error) {
            crate::outbox::until_taken(inner, &ended, std::time::Duration::from_secs(1)).await;
        }
        return Err(error);
    }
    spawn_capsule_posts(client, capsules.unwrap_or_default());
    // A callee whose vault is locked can only answer on the capsule layer, and that
    // mailbox is not the one the delivery socket subscribes to — so read it while this
    // call is ringing out.
    spawn_ringing_capsule_poll(inner, client, call_instance_id.clone(), expires_at);
    let refused: Vec<_> = offers
        .into_iter()
        .zip(results)
        .filter(|(_, result)| matches!(result, Err(client_core::ClientError::Status(429))))
        .map(|(offer, _)| offer)
        .collect();
    if !refused.is_empty() {
        eng().spawn(ring_the_rest(
            inner.clone(),
            client.clone(),
            call_instance_id.clone(),
            refused,
            ring_expires_at,
        ));
    }
    {
        let mut s = inner.lock().await;
        call_still_live(&s, client, &call_instance_id)?;
        // Read before the borrow: `s.calls()` takes the session mutably, which is the trap
        // A-9 documented and the reason a literal was reached for here (A-23).
        let retention = call_retention_secs(&s);
        let _ = s.calls().registry.receive_offer(
            &call_instance_id,
            &offer_id,
            created_at,
            ring_expires_at,
            created_at,
            retention,
        );
        // With the save that is due here anyway: one before the offers would have them wait for the
        // key store, and that can take longer than all the rest.
        let placed = client_core::keptring::KeptRing {
            call_instance_id: call_instance_id.clone(),
            offer_id: offer_id.clone(),
            ring_handle: ring_handle.clone(),
            convo: contact.identity_key.clone(),
            group: false,
            from: contact.username.clone(),
            name: contact.username.clone(),
            rang_at: created_at,
            ring_expires_at,
            starter: None,
        };
        super::placed::rings(&mut s, placed);
        // The last silent exit on this path. Everything else after the offers go out now
        // reports itself, and a round was already lost to an abort that wrote nothing down —
        // so this one says so too rather than being ruled out by argument next time.
        if let Err(error) = s.persist() {
            crate::diag!(
                "[call] outgoing call ABANDONED: persisting the offer failed: {error} — the \
                 devices already rung are still ringing"
            );
            return Err(error);
        }
        // The offer is out — tell the UI it's ringing now, while the (slower) mic init
        // and room join below finish. A spawn failure still surfaces as this command's
        // error and the UI tears the overlay down. Said under the lock: a call of theirs that
        // takes this one's place is announced under it too, and must come after.
        eng().emit(
            "call",
            serde_json::json!({ "kind": "outgoing", "username": contact.username }),
        );
        // Telecom knows an outgoing call is being placed, so audio focus, routing, and
        // other-call interaction behave like any other telephony app.
        eng().start_system_call(&ring_handle, &contact.username, false, false);
    }
    Ok(Placed {
        call_instance_id,
        offer_id,
        ring_handle,
        ticket,
        contact,
        ring_expires_at,
        ring_fanout,
    })
}

/// The offers of a call that rings on some of the callee's devices already, turned away for rate
/// on their way to the others: posted again when the relay will take them, while the call still
/// rings.
async fn ring_the_rest(
    inner: Arc<Mutex<Session>>,
    client: Arc<Client>,
    call_instance_id: String,
    mut offers: Vec<client_core::Envelope>,
    ring_expires_at: u64,
) {
    while !offers.is_empty() {
        tokio::time::sleep(relay_busy::left(&client)).await;
        let still_rings = {
            let s = inner.lock().await;
            is_current(&s, &client)
                && s.call_store
                    .registry
                    .terminal_reason(&call_instance_id)
                    .is_none()
                && (s
                    .outgoing_setup
                    .as_ref()
                    .is_some_and(|o| o.call_instance_id == call_instance_id)
                    || s.call.as_ref().is_some_and(|call| {
                        call.call_instance_id == call_instance_id && super::glare::unanswered(call)
                    }))
        };
        if !still_rings || now_secs() >= ring_expires_at {
            return;
        }
        let results = post_offers(&inner, &client, &offers).await;
        let rung = results.iter().filter(|result| result.is_ok()).count();
        if let Some(call) = inner
            .lock()
            .await
            .call
            .as_mut()
            .filter(|call| call.call_instance_id == call_instance_id)
        {
            call.ring_fanout += rung;
        }
        offers = offers
            .into_iter()
            .zip(results)
            .filter(|(_, result)| matches!(result, Err(client_core::ClientError::Status(429))))
            .map(|(offer, _)| offer)
            .collect();
    }
}

/// Join the room of a call that rings, and wait there for the answer.
async fn bring_up(
    inner: &Arc<Mutex<Session>>,
    client: &Arc<Client>,
    placed: Placed,
) -> Result<(), String> {
    let Placed {
        call_instance_id,
        offer_id,
        ring_handle,
        ticket,
        contact,
        ring_expires_at,
        ring_fanout,
    } = placed;
    let started = spawn_call(
        inner,
        client,
        call_instance_id,
        offer_id,
        ring_handle.clone(),
        ticket.call_id,
        ticket.key_b64,
        contact.username.clone(),
        contact.identity_key.clone(),
        String::new(),
        true,
        false, // callee caps unknown until the answer arrives
        ring_fanout,
        Setup::Start { ring_expires_at },
    )
    .await;
    if let Err(error) = &started {
        // The room never came up (or a terminal landed while it was): the system call was
        // already handed over, so it has to come back rather than outlive the attempt.
        //
        // Said out loud, because this failure is **invisible from both ends**. `s.call` is
        // never installed and `CallSlot::release` clears `outgoing_setup` on the way out, so
        // a callee's claim then lands on a session holding neither and is refused with
        // "no outgoing call or setup matches it" — which reads on the caller's log like a
        // stale claim, and on the callee's screen like "establishing secure connection…"
        // until its own TTL. Measured 2026-08-01: the mic opened, the room did not, and
        // nothing between those two facts was written down.
        crate::diag!(
            "[call] outgoing call FAILED to start after the offers went out: {error} — \
             any claim for it will now be refused as matching no call"
        );
        eng().end_system_call(&ring_handle, telecom::cause::LOCAL);
        return started;
    }
    // The room is up and `s.call` exists, so any claim that raced it can be applied now
    // through the ordinary path (E-6). Before `CallSlot::release`, which clears the
    // reservation this reads.
    replay_buffered_claims(inner, client).await;
    started
}
