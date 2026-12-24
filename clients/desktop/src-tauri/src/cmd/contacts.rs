use crate::*;

pub(crate) async fn edit_contact(
    state: &tauri::State<'_, AppState>,
    username: &str,
    f: impl FnOnce(&mut client_core::ContactPin),
) -> Result<(), String> {
    let mut s = state.inner.lock().await;
    if !s.history.with_contact_mut(username.trim(), f) {
        return Err("no such contact".into());
    }
    s.persist()
}

#[tauri::command]
pub async fn set_pinned(
    state: tauri::State<'_, AppState>,
    username: String,
    pinned: bool,
) -> Result<(), String> {
    edit_contact(&state, &username, |c| c.pinned = pinned).await
}

/// Archive/unarchive a chat (local-only). Archiving also clears any manual-unread mark.
#[tauri::command]
pub async fn set_archived(
    state: tauri::State<'_, AppState>,
    username: String,
    archived: bool,
) -> Result<(), String> {
    edit_contact(&state, &username, |c| {
        c.archived = archived;
        if archived {
            c.unread = false;
        }
    })
    .await
}

/// Manually mark a chat unread (or clear it). Local-only; the badge shows until opened.
#[tauri::command]
pub async fn set_unread(
    state: tauri::State<'_, AppState>,
    username: String,
    unread: bool,
) -> Result<(), String> {
    edit_contact(&state, &username, |c| {
        c.unread = unread;
        // Marking unread also un-archives, so the chat is visible with its badge.
        if unread {
            c.archived = false;
        }
    })
    .await
}

/// Clear a chat's manual-unread and archived flags when it's opened. Idempotent; no-op for
/// an unknown contact.
#[tauri::command]
pub async fn clear_unread_on_open(
    state: tauri::State<'_, AppState>,
    username: String,
) -> Result<(), String> {
    let mut s = state.inner.lock().await;
    let changed = s.history.with_contact_mut(username.trim(), |c| {
        c.unread = false;
        c.archived = false;
    });
    if changed {
        s.persist()
    } else {
        Ok(())
    }
}

/// `until` = unix seconds (u64::MAX-ish for "forever"); `None` unmutes.
#[tauri::command]
pub async fn set_muted(
    state: tauri::State<'_, AppState>,
    username: String,
    until: Option<u64>,
) -> Result<(), String> {
    edit_contact(&state, &username, |c| c.muted_until = until).await
}

#[tauri::command]
pub async fn set_nickname(
    state: tauri::State<'_, AppState>,
    username: String,
    nickname: Option<String>,
) -> Result<(), String> {
    let nickname = nickname
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty());
    edit_contact(&state, &username, |c| c.nickname = nickname).await
}

/// Our own profile picture as a `data:` image URI, or `None` if unset. Drives the settings
/// preview + our own avatar in the UI.
#[tauri::command]
pub async fn my_avatar(state: tauri::State<'_, AppState>) -> Result<Option<String>, String> {
    let s = state.inner.lock().await;
    Ok(s.history.my_avatar().map(str::to_string))
}

/// Set (or clear with `None`) our own profile picture, then broadcast it to every (non-blocked)
/// contact we share a session with so their client shows it, and durably self-sync it to our
/// own other devices so all of them show the same picture. Stored (sanitized) first, so the
/// picture sticks whatever becomes of the sends — those not told yet learn it with the next message
/// we send them. The value is bounded + format-checked in `History::set_my_avatar`.
#[tauri::command]
pub async fn set_my_avatar(
    state: tauri::State<'_, AppState>,
    avatar: Option<String>,
) -> Result<(), String> {
    set_my_avatar_inner(&state.inner, avatar).await
}

pub(crate) async fn set_my_avatar_inner(
    inner: &Arc<Mutex<Session>>,
    avatar: Option<String>,
) -> Result<(), String> {
    cmd::checks::ensure_picture_fits(avatar.as_deref())?;
    let mut s = inner.lock().await;
    let client = s.client.clone().ok_or("not configured")?;
    s.history.set_my_avatar(avatar);
    // Re-read the sanitized value so recipients get exactly what we stored (never raw input).
    let stored = s.history.my_avatar().map(str::to_string);
    if s.multi_device {
        // Durable self-sync to our own other devices (retried across restarts via the outbox).
        let sess = &mut *s;
        if let Some(account) = sess.account.as_mut() {
            match client
                .prepare_profile_selfsync(account, &mut sess.history, stored)
                .await
            {
                Ok(envs) if !envs.is_empty() => sess.history.outbox_push(envs, 0),
                _ => {}
            }
        }
    }
    // Skip blocked contacts — we drop their traffic and refuse sends, so they get no
    // picture. Pending requests too: an unaccepted stranger is not someone to broadcast
    // a profile picture to, and their row is keyed by identity key, not a username the
    // send path could resolve (SP-02). (`profile_send_needed` says no for both.)
    let contacts = s.history.contacts().into_iter().map(|(name, _)| name);
    let notify: Vec<String> = contacts
        .filter(|name| s.history.profile_send_needed(name))
        .collect();
    s.persist()?;
    drop(s);
    spawn_outbox_drain(inner.clone(), client.clone(), 0);
    eng().spawn(broadcast_picture(inner.clone(), client, notify));
    Ok(())
}

/// How full the outbox may be (`History::outbox_load`) for another picture to go into it: they are
/// large, and a message written meanwhile stands behind them all.
const PICTURES_AT_ONCE: usize = 64;

/// Our picture, as it is, to those of `names` who have not been sent it: a few at a time.
async fn broadcast_picture(
    inner: Arc<Mutex<Session>>,
    client: Arc<Client>,
    mut names: Vec<String>,
) {
    let mut waited = std::time::Duration::from_secs(1);
    while !names.is_empty() {
        let sealed = {
            let mut s = inner.lock().await;
            if s.account.is_none() || !is_current(&s, &client) {
                return; // with the next message to each of them
            }
            let mut any = false;
            while s.history.outbox_load() < PICTURES_AT_ONCE {
                let Some(name) = names.pop() else { break };
                any |= queue_picture(&mut s, &client, &name);
            }
            any.then(|| s.change())
        };
        match sealed {
            Some(sealed) => {
                waited = std::time::Duration::from_secs(1);
                if sealed.on_disk(&inner).await.is_err() {
                    return;
                }
                drain_outbox(&inner, &client).await;
            }
            // No room yet.
            None => {
                tokio::select! {
                    () = tokio::time::sleep(waited) => {}
                    () = eng().network_back() => {}
                }
                waited = (waited * 2).min(std::time::Duration::from_secs(30));
            }
        }
    }
}

/// Our picture as it is now into the outbox, for every device of `username` there is a session
/// with, if they have not been sent it. The caller sees to it that it is on the disk
/// ([`Session::change`]). From then on it goes by itself, so it counts as sent.
fn queue_picture(s: &mut Session, client: &Client, username: &str) -> bool {
    if !s.history.profile_send_needed(username) {
        return false;
    }
    let Some(key) = s.history.pinned_contact_key(username).map(str::to_string) else {
        return false;
    };
    let picture = s.history.my_avatar().map(str::to_string);
    let sess = &mut *s;
    let Some(account) = sess.account.as_mut() else {
        return false;
    };
    let contact = contact_for(username, &key);
    match client.seal_profile(account, &sess.history, &contact, picture) {
        Ok(copies) if !copies.is_empty() => {
            sess.history.outbox_push_to(&key, copies);
            sess.history.mark_profile_sent(username);
            true
        }
        _ => false, // no session yet: with a later message to them
    }
}

#[tauri::command]
pub async fn set_blocked(
    state: tauri::State<'_, AppState>,
    username: String,
    blocked: bool,
) -> Result<(), String> {
    set_blocked_inner(&state.inner, username.trim(), blocked).await
}

pub(crate) async fn set_blocked_inner(
    inner: &Arc<Mutex<Session>>,
    username: &str,
    blocked: bool,
) -> Result<(), String> {
    let mut s = inner.lock().await;
    if !s
        .history
        .with_contact_mut(username, |c| c.blocked = blocked)
    {
        return Err("no such contact".into());
    }
    s.persist()?;
    let peer = s.history.pinned_contact_key(username).map(str::to_string);
    if let Some(peer) = peer.clone().filter(|_| blocked) {
        // Nor does anything still on its way to them go: what waits to be sent fails, and what
        // is sealed for them otherwise is taken back.
        let why = cmd::checks::blocked(username);
        cmd::queue::fail(inner, &mut s, &peer, false, &why);
        if let Some(client) = s.client.clone() {
            match client.stop_sending_to(&mut s.history, username, &peer) {
                Ok(untold) => {
                    // One word for all of them, and a deletion matters more.
                    let deletion = untold.iter().find(|c| c.body.is_none());
                    if let Some(change) = deletion.or(untold.first()) {
                        cmd::changes::say_untold(&peer, change, &why);
                    }
                }
                Err(e) => crate::diag!("[contacts] what waits for a blocked contact stays: {e}"),
            }
        }
        s.persist()?;
    } else if let Some(peer) = peer {
        // What they were owed goes now, and what was changed meanwhile.
        s.owed.changes = true;
        s.owed.due.insert(peer.clone());
        cmd::changes::kick(inner);
        cmd::queue::kick(inner, &peer, false);
        spawn_profile_reconcile(inner.clone(), username.to_string());
    }
    // A blocked caller must not be able to ring this device while it is locked either.
    refresh_call_screen(&mut s);
    Ok(())
}

/// Delete a conversation. `for_both` additionally sends an end-to-end delete request to every
/// device of the peer's, whose clients honor it (both sides already hold the plaintext —
/// cooperative hygiene, not a security boundary), and has our own other devices wipe it. Local
/// deletion always succeeds; the request goes out when the network allows.
#[tauri::command]
pub async fn delete_chat(
    state: tauri::State<'_, AppState>,
    username: String,
    peer: String,
    for_both: bool,
) -> Result<(), String> {
    delete_chat_inner(&state.inner, username.trim(), peer.trim(), for_both).await
}

pub(crate) async fn delete_chat_inner(
    inner: &Arc<Mutex<Session>>,
    username: &str,
    peer: &str,
    for_both: bool,
) -> Result<(), String> {
    let mut s = inner.lock().await;
    let client = match s.client.clone() {
        None if for_both => return Err("not configured".into()),
        client => client,
    };
    let upto = s.history.conversation_upto(peer, now_secs());
    // First: what still waits for them is part of what is deleted, and goes no more.
    s.history.delete_conversation(peer);
    if for_both {
        let whole = client_core::history::Change::delete_conversation(Some(upto));
        if s.history.peer_blocked(peer) {
            cmd::changes::say_untold(peer, &whole, &cmd::checks::blocked(username));
        }
        if let Err(e) = cmd::changes::say(&mut s, username, peer, whole) {
            crate::diag!("[contacts] deleting a chat for both could not be sealed: {e}");
        }
    }
    s.history.remove_contact(username);
    s.persist()?;
    drop(s);
    if let Some(client) = client.filter(|_| for_both) {
        cmd::changes::kick(inner);
        spawn_outbox_drain(inner.clone(), client, 0);
    }
    Ok(())
}

/// Best-effort profile reconcile: if this contact has never been sent our **current**
/// profile picture (new contact, or a broadcast that failed or skipped them for lack of
/// a session), send it now. Called after the moments a session provably exists — an
/// outgoing 1:1 send, or accepting their message request. Idempotent and cheap when
/// nothing is owed (one lock + a fingerprint compare, no network).
pub(crate) fn spawn_profile_reconcile(inner: Arc<Mutex<Session>>, username: String) {
    eng().spawn(async move {
        let (client, sealed) = {
            let mut s = inner.lock().await;
            let Some(client) = s.client.clone() else {
                return;
            };
            if !queue_picture(&mut s, &client, &username) {
                return;
            }
            (client, s.change())
        };
        if sealed.on_disk(&inner).await.is_ok() {
            drain_outbox(&inner, &client).await;
        }
    });
}

#[cfg(test)]
#[path = "contacts_tests.rs"]
mod tests;
