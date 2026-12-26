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
    match mark_seen_here(inner, &username, &peer).await? {
        Some(read) => send_seen(inner, read).await,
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
    if let Some(read) = mark_seen_here(inner, &username, &peer).await? {
        let inner = inner.clone();
        eng().spawn(async move {
            if let Err(e) = send_seen(&inner, read).await {
                crate::diag!("[receipts] a read receipt did not go out: {e}");
            }
        });
    }
    Ok(())
}

/// A conversation that was read here just now.
struct Read {
    snap: cmd::off_lock::Snapshot,
    contact: Contact,
    ids: Vec<String>,
    /// The receipts for the devices known here (`told`), sealed in the hold that marked it read.
    placed: client_core::Placed,
    told: Vec<(String, String)>,
    change: crate::saving::Change,
}

/// Clear this device's unread state of a conversation, and seal what the sender's devices and our
/// own others are to be told of that, if there is anything and the user lets receipts out. In one
/// hold and one write, with nothing asked of the relay: whatever becomes of it, of the vault and
/// of the process from here on, it is on record who is still to hear of it.
async fn mark_seen_here(
    inner: &Arc<Mutex<Session>>,
    username: &str,
    peer: &str,
) -> Result<Option<Read>, String> {
    let contact = contact_for(username.trim(), peer.trim());
    let mut s = inner.lock().await;
    let client = s.client.clone().ok_or("not configured")?;
    let ids = s.history.unseen_incoming_ids(peer.trim());
    if ids.is_empty() {
        return Ok(None);
    }
    // Clear THIS device's unread state first: the local badge must clear whether or not the
    // receipt gets anywhere.
    s.history.mark_seen_receipted(peer.trim(), &ids);
    // Privacy: read receipts off ⇒ who wrote it is sent NOTHING (no send-then-hide).
    if !s.prefs.send_receipts || s.account.is_none() {
        s.change_for_later().soon(inner, SEEN_SAVED_WITHIN);
        // Our own other devices show it as read all the same.
        only_our_others(inner, &mut s, peer.trim(), &ids);
        return Ok(None);
    }
    let snap = cmd::off_lock::Snapshot::take(&s)?;
    let sess = &mut *s;
    let account = sess.account.as_mut().ok_or("locked")?;
    // In the order sealed: behind anything the outbox still holds for the same devices (a
    // sent message on its way to theirs, its copy waiting out its jitter to ours), never
    // around it — see `Client::own_copies_in_order`.
    let placed = client.place_seen(account, &mut sess.history, &contact, &ids);
    let (placed, told) = placed.unwrap_or_else(|e| {
        crate::diag!("[receipts] a read receipt could not be sealed: {e}");
        Default::default()
    });
    Ok(Some(Read {
        snap,
        contact,
        ids,
        placed,
        told,
        // The ratchet advanced while encrypting — on the disk before hitting the network.
        change: s.change(),
    }))
}

/// Tell EVERY one of the sender's devices, and our own others: a phone of theirs that has only a
/// copy of what the laptop sent would sit on one tick for ever. Those known here at once; then
/// the relay is asked, with the session lock released (`off_lock`), for any that are not. (If it
/// cannot be, a device they have linked since they were last asked about misses this one.)
async fn send_seen(inner: &Arc<Mutex<Session>>, read: Read) -> Result<(), String> {
    let Read {
        snap,
        contact,
        ids,
        placed,
        told,
        change,
    } = read;
    let client = snap.client.clone();
    change.on_disk(inner).await?;
    if placed.queued {
        spawn_outbox_drain(inner.clone(), client.clone(), 0);
    }
    let rest = async {
        let reuse = client_core::Reuse::IfRecent;
        let found = cmd::off_lock::fan_routes(inner, &snap, &contact.username, reuse).await;
        let (routes, mut s) = match found {
            Ok(found) => found,
            Err(e) => {
                crate::diag!("[receipts] whether there are other devices to tell: {e}");
                return Ok(());
            }
        };
        if !s.prefs.send_receipts {
            return Ok(()); // turned off meanwhile: nothing goes out
        }
        let sess = &mut *s;
        let account = sess.account.as_mut().ok_or("locked")?;
        let history = &mut sess.history;
        let placed = client.place_seen_rest(&routes, account, history, &contact, &ids, &told);
        let (placed, told) = placed.map_err(|e| e.to_string())?;
        if told.is_empty() {
            return Ok(());
        }
        let sealed = s.change();
        drop(s);
        sealed.on_disk(inner).await?;
        if placed.queued {
            spawn_outbox_drain(inner.clone(), client.clone(), 0);
        }
        post(inner, &client, placed).await;
        Ok(())
    };
    let (_, rest) = tokio::join!(post(inner, &client, placed), rest);
    rest
}

/// Post receipts that were placed to go now, and are on the disk. One that does not get in goes by
/// the outbox, for as long as it takes; if the session is over by then, at the next unlock.
pub(crate) async fn post(
    inner: &Arc<Mutex<Session>>,
    client: &Arc<Client>,
    placed: client_core::Placed,
) {
    if placed.is_empty() {
        return;
    }
    let (mut got_in, mut lost) = (Vec::new(), Vec::new());
    for (id, went) in client.post_each(placed).await {
        match went {
            Ok(()) => got_in.push(id),
            Err(e) => {
                crate::diag!("[receipts] a post did not get through, it goes by the outbox: {e}");
                lost.push(id);
            }
        }
    }
    let mut s = inner.lock().await;
    s.history.receipts_in(&got_in);
    if !s.history.receipts_lost(&lost) {
        return;
    }
    if let Some(client) = s.client.clone().filter(|_| s.account.is_some()) {
        drop(s);
        spawn_outbox_drain(inner.clone(), client, 0);
    }
}

/// Our own other devices, and nobody else, are told that `ids` of `convo` were read, once that is
/// on the disk. An account with no other device is written no sooner for it.
fn only_our_others(inner: &Arc<Mutex<Session>>, s: &mut Session, convo: &str, ids: &[String]) {
    let (Some(client), true) = (s.client.clone(), s.history.has_other_devices()) else {
        return;
    };
    let Some(account) = s.account.as_mut() else {
        return;
    };
    let placed = match client.place_for_our_others(account, &mut s.history, convo, ids, true) {
        Ok(placed) => placed,
        Err(e) => return crate::diag!("[receipts] our other devices could not be told: {e}"),
    };
    let sealed = s.change();
    let inner = inner.clone();
    eng().spawn(async move {
        if sealed.on_disk(&inner).await.is_err() {
            return;
        }
        if placed.queued {
            spawn_outbox_drain(inner.clone(), client.clone(), 0);
        }
        post(&inner, &client, placed).await;
    });
}

/// Mark a group's messages as read, here and on our own other devices (no receipts for groups).
/// The page says so each time it has drawn an open group: mostly there is nothing new in it, and
/// nothing to write down.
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
    group_is_read(inner, &mut s, group_id);
}

/// Whoever opens a group, or writes in it, has read what is there.
pub(super) fn group_is_read(inner: &Arc<Mutex<Session>>, s: &mut Session, group_id: &str) {
    let ids = s.history.unseen_group_ids(group_id);
    if s.history.mark_group_seen(group_id) {
        s.change_for_later().soon(inner, SEEN_SAVED_WITHIN);
        only_our_others(inner, s, group_id, &ids);
    }
}

#[cfg(test)]
#[path = "receipts_tests.rs"]
mod tests;
