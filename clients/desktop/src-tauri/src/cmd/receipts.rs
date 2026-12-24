//! Read receipts: telling a peer's devices, and our own, that a conversation was read.

use crate::*;

/// That a conversation was read is on the disk this soon, or with the receipt.
const SEEN_SAVED_WITHIN: std::time::Duration = std::time::Duration::from_secs(1);

/// The receipt logic itself, callable without a Tauri `State` — the mark-read
/// notification action (`notif_action`) goes through the exact same path as the UI.
pub(crate) async fn mark_seen_inner(
    inner: &Arc<Mutex<Session>>,
    username: String,
    peer: String,
) -> Result<(), String> {
    match mark_seen_here(inner, &peer).await? {
        Some((snap, ids)) => send_seen(inner, username, peer, snap, ids).await,
        None => Ok(()),
    }
}

/// [`mark_seen_inner`] for the page: returns once this device shows the conversation as read,
/// with the receipt on its way behind that — it may wait out a relay's refusals for minutes.
pub(crate) async fn mark_seen_first(
    inner: &Arc<Mutex<Session>>,
    username: String,
    peer: String,
) -> Result<(), String> {
    if let Some((snap, ids)) = mark_seen_here(inner, &peer).await? {
        let inner = inner.clone();
        eng().spawn(async move {
            if let Err(e) = send_seen(&inner, username, peer, snap, ids).await {
                crate::diag!("[receipts] a read receipt did not go out: {e}");
            }
        });
    }
    Ok(())
}

/// Clear this device's unread state of a conversation. What is left to tell others: the ids,
/// if there are any and the user lets receipts out.
async fn mark_seen_here(
    inner: &Arc<Mutex<Session>>,
    peer: &str,
) -> Result<Option<(cmd::off_lock::Snapshot, Vec<String>)>, String> {
    {
        let mut s = inner.lock().await;
        if s.client.is_none() {
            return Err("not configured".into());
        }
        let ids = s.history.unseen_incoming_ids(peer.trim());
        if ids.is_empty() {
            return Ok(None);
        }
        // Clear THIS device's unread state first. The receipt to the sender is
        // best-effort (reaching every one of their devices may need the network); the local
        // badge must clear whether or not that send succeeds.
        s.history.mark_seen_receipted(peer.trim(), &ids);
        s.change_for_later().soon(inner, SEEN_SAVED_WITHIN);
        // Privacy: read receipts off ⇒ send NOTHING over the wire (no send-then-hide).
        if !s.prefs.send_receipts {
            return Ok(None);
        }
        Ok(Some((cmd::off_lock::Snapshot::take(&s)?, ids)))
    }
}

async fn send_seen(
    inner: &Arc<Mutex<Session>>,
    username: String,
    peer: String,
    snap: cmd::off_lock::Snapshot,
    ids: Vec<String>,
) -> Result<(), String> {
    let contact = contact_for(username.trim(), peer.trim());
    // Fan the "seen" receipt to EVERY one of the SENDER's devices (roster-resolved),
    // plus a self-sync to our own devices. The old gate keyed this on OUR account being
    // multi-device — so a single-device reader sent a lone receipt to just the one
    // sender device it happened to hear from, and the sender's OTHER devices (e.g. a
    // phone that only self-synced the outgoing copy) sat on one tick forever. What
    // actually decides fan-out is whether the SENDER is multi-device, which the fan-out
    // resolves. If that resolve fails (offline / stale roster) fall back to a single
    // receipt over the live session, so it still reaches the device we have a session
    // with instead of failing the whole call. The rosters are asked of the relay with the
    // session lock released (`off_lock`).
    let reuse = client_core::Reuse::IfRecent;
    let (routes, mut s) =
        match cmd::off_lock::fan_routes(inner, &snap, &contact.username, reuse).await {
            Ok((routes, s)) => (Ok(routes), s),
            Err(e) => (Err(e), inner.lock().await),
        };
    let client = snap.client.clone();
    let (placed, sealed) = {
        snap.holds(&s)?;
        if !s.prefs.send_receipts {
            return Ok(()); // turned off meanwhile: nothing goes out
        }
        let sess = &mut *s;
        let account = sess.account.as_mut().ok_or("locked")?;
        // In the order sealed: behind anything the outbox still holds for the same devices (a
        // sent message on its way to theirs, its copy waiting out its jitter to ours), never
        // around it — see `Client::own_copies_in_order`.
        let placed = routes
            .and_then(|routes| {
                let (history, ids) = (&mut sess.history, ids.clone());
                let placed = client.place_seen(&routes, account, history, &contact, ids);
                placed.map_err(|e| e.to_string())
            })
            .or_else(|_| client.place_seen_alone(account, &mut sess.history, &contact, ids))
            .map_err(|e| e.to_string())?;
        // The ratchet advanced while encrypting — on the disk before hitting the network.
        (placed, sess.change())
    };
    drop(s);
    sealed.on_disk(inner).await?;
    if placed.queued {
        spawn_outbox_drain(inner.clone(), client.clone(), 0);
    }
    let posted = client.post_placed(placed).await;
    posted.map_err(|e| e.to_string())
}

/// Mark a group's messages as read, here (no receipts for groups). The page says so each time it
/// has drawn an open group: mostly there is nothing new in it, and nothing to write down.
#[tauri::command]
pub async fn mark_group_seen(
    state: tauri::State<'_, AppState>,
    group_id: String,
) -> Result<(), String> {
    mark_group_seen_inner(&state.inner, &group_id).await;
    Ok(())
}

pub(crate) async fn mark_group_seen_inner(inner: &Arc<Mutex<Session>>, group_id: &str) {
    let mut s = inner.lock().await;
    if s.history.mark_group_seen(group_id) {
        s.change_for_later().soon(inner, SEEN_SAVED_WITHIN);
    }
}

#[cfg(test)]
#[path = "receipts_tests.rs"]
mod tests;
