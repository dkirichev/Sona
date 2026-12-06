//! Ending a group call: declining the ring, and hanging up (or giving up on) a call
//! this device is in.
//!
//! Split from `group.rs` for size, but the grouping is real: these are the paths that
//! **drop** group-call state, and every one of them owes the same three things — the
//! terminal on the wire, the tombstone in the registry, and the system call taken down
//! (`internal/CALL_PLAN.md` §7.3).

use super::auth::local_group_coordinator;
use super::group_control::send_group_call_terminal_everywhere;
use crate::*;

/// Say in the log that the group call `gc` ended on this device, and why — every path that
/// ends one locally does. A call that vanished without a word was itself the defect once
/// (a member cut off early in a call was ended by its no-answer timeout, silently).
pub(crate) fn log_group_end(gc: &GroupCallCtl, why: &str) {
    let connected_at = gc.connected_at.load(std::sync::atomic::Ordering::Relaxed);
    crate::diag!(
        "[group] call {} ended here: {why} ({})",
        gc.call_instance.chars().take(8).collect::<String>(),
        if connected_at == 0 {
            "never connected".to_string()
        } else {
            format!("connected {} s", now_secs().saturating_sub(connected_at))
        }
    );
}

/// Decline the pending group ring: tell everyone already in the call (they offered us
/// a leg) that we're not coming.
#[tauri::command]
pub async fn group_call_decline(state: tauri::State<'_, AppState>) -> Result<(), String> {
    group_call_decline_inner(&state.inner).await
}

/// See [`call_decline_inner`] — group flavor, shared with the system-call path.
pub(crate) async fn group_call_decline_inner(inner: &Arc<Mutex<Session>>) -> Result<(), String> {
    let mut s = inner.lock().await;
    let offer = s.group_incoming.take().ok_or("no incoming group call")?;
    eng().cancel_ring(&offer.ring_handle, "");
    let client = s.client.clone().ok_or("not configured")?;
    let actor_device_id = s.history.self_device_id();
    let expires_at = now_secs().saturating_add(client_core::callstate::CALL_SIGNAL_TTL_SECS);
    let envelopes = {
        let sess = &mut *s;
        let mut envelopes = Vec::new();
        if let Some(account) = sess.account.as_mut() {
            for (peer_key, (username, _, _)) in &offer.offers {
                let contact = contact_for(username, peer_key);
                if let Ok(envelope) = client.prepare_group_call_terminal_v2(
                    account,
                    &contact,
                    &offer.group_id,
                    &offer.call_instance,
                    &offer.ring_id,
                    client_core::callstate::CallTerminalReason::DeclinedHere,
                    &actor_device_id,
                    &offer.coordinator.username,
                    &offer.coordinator.identity_key,
                    &offer.coordinator.device_id,
                    expires_at,
                ) {
                    envelopes.push(envelope);
                }
            }
        }
        envelopes
    };
    let _ = post_call_controls(&client, &mut s, &envelopes);
    ring_terminal_selfsync(
        &client,
        &mut s,
        &offer.call_instance,
        &offer.ring_id,
        client_core::callstate::CallTerminalReason::DeclinedElsewhere,
    );
    let _ = record_call_terminal(
        &mut s,
        &offer.call_instance,
        &offer.ring_id,
        client_core::callstate::CallTerminalReason::DeclinedHere,
    );
    log_group_call_event(&mut s, &offer.group_id, "📞 Declined group call");
    s.persist()
}

/// Leave the live group call. The stable coordinator ends the logical call globally;
/// other participants leave only their own pair legs.
#[tauri::command]
pub async fn group_call_hangup(state: tauri::State<'_, AppState>) -> Result<(), String> {
    group_call_hangup_inner(&state.inner).await
}

/// See [`call_hangup_inner`] — group flavor, shared with the system-call path.
pub(crate) async fn group_call_hangup_inner(inner: &Arc<Mutex<Session>>) -> Result<(), String> {
    let mut s = inner.lock().await;
    let Some(gc) = s.group_call.take() else {
        // Waiting on the coordinator's winner, or won and joining: the same button ends it,
        // so the state has a user-visible exit and not only a timer (see
        // `spawn_claim_timeout`). A call being joined is not installed after this — it is
        // installed only by taking the claim — and the join, which knows whether our
        // offers went out, tells the members we are not coming (`group_join`).
        if let Some(pending) = s.group_claiming.take() {
            // The coordinator knows of this answer, and nobody else yet: tell it, or it
            // waits for this device until the signal lifetime runs out. (Once our offers
            // are out, the join tells every member instead.)
            if let Some(client) = s.client.clone() {
                super::group_join::tell_coordinator(
                    &client,
                    &mut s,
                    &pending,
                    client_core::callstate::CallTerminalReason::DeclinedHere,
                );
            }
            eng().end_system_call(&pending.offer.ring_handle, telecom::cause::LOCAL);
            let _ = record_call_terminal(
                &mut s,
                &pending.offer.call_instance,
                &pending.offer.ring_id,
                client_core::callstate::CallTerminalReason::DeclinedHere,
            );
            log_group_call_event(&mut s, &pending.offer.group_id, "📞 Group call ended");
            eng().emit("group_call", serde_json::json!({ "kind": "ended" }));
            return s.persist();
        }
        // Ringing a call that is not installed yet: it ends here, for everyone it rang, and
        // is not installed after (`group_start`).
        if let Some(start) = s.group_starting.take() {
            let client = s.client.clone();
            super::group_start::end_start(
                client.as_ref(),
                &mut s,
                start,
                client_core::callstate::CallTerminalReason::CallerCancelled,
            );
            eng().emit("group_call", serde_json::json!({ "kind": "ended" }));
            return s.persist();
        }
        return Ok(());
    };
    log_group_end(&gc, "hung up");
    let _ = gc.stop.send(true);
    eng().end_system_call(&gc.ring_handle, telecom::cause::LOCAL);
    let client = s.client.clone().ok_or("not configured")?;
    let coordinator_here = local_group_coordinator(&s, &gc.coordinator);
    let reason = if coordinator_here {
        client_core::callstate::CallTerminalReason::CallerCancelled
    } else {
        client_core::callstate::CallTerminalReason::DeclinedHere
    };
    send_group_call_terminal_everywhere(
        &client,
        &mut s,
        &gc.group_id,
        &gc.call_instance,
        &gc.ring_id,
        &gc.coordinator,
        reason,
    );
    // A-23: through `record_call_terminal`, so the group hangup's tombstone lives as long as
    // the user asked rather than the anti-replay floor.
    let _ = record_call_terminal(&mut s, &gc.call_instance, &gc.ring_id, reason);
    log_group_call_event(
        &mut s,
        &gc.group_id,
        &call_end_label(
            "Group call",
            true,
            gc.connected_at.load(std::sync::atomic::Ordering::Relaxed),
        ),
    );
    s.persist()?;
    Ok(())
}

/// Mute/unmute the group-call microphone (wire cadence unchanged, like 1:1).
#[tauri::command]
pub async fn group_call_set_muted(
    state: tauri::State<'_, AppState>,
    muted: bool,
) -> Result<(), String> {
    let s = state.inner.lock().await;
    // A call still being joined has its mute already: what is pressed now is what it starts
    // with.
    let mute = s
        .group_call
        .as_ref()
        .map(|gc| &gc.mute)
        .or_else(|| s.group_claiming.as_ref().and_then(|c| c.won.as_ref()))
        .or_else(|| s.group_starting.as_ref().map(|start| &start.mute))
        .ok_or("no active group call")?;
    mute.set_user(muted);
    Ok(())
}
