//! Emoji reactions on 1:1 and group messages.
//!
//! A reaction is applied to this device's copy and synced to everyone else's. The rule
//! that shapes this file: the two must not come apart. 1:1 reactions are queued in the
//! durable outbox before anything is posted, so they survive being offline; where a send
//! can still fail outright, the local change is undone rather than left showing. A group's
//! are done and put down for everybody in one write ([`super::group_news`]).

use client_core::history::{GroupNews, Setting};

use super::group_news::{change, ours, tell};
use crate::*;

/// Toggle an emoji reaction on a 1:1 message: update our own copy and send the E2E
/// reaction so the peer's copy updates too. `add` sets it, `!add` removes it.
#[tauri::command]
pub async fn react(
    state: tauri::State<'_, AppState>,
    username: String,
    peer: String,
    msg_id: String,
    emoji: String,
    add: bool,
) -> Result<(), String> {
    let (username, peer) = (username.trim(), peer.trim());
    let (msg_id, emoji) = (msg_id.trim(), emoji.trim());
    react_inner(&state.inner, username, peer, msg_id, emoji, add).await
}

pub(crate) async fn react_inner(
    inner: &Arc<Mutex<Session>>,
    username: &str,
    peer: &str,
    msg_id: &str,
    emoji: &str,
    add: bool,
) -> Result<(), String> {
    if emoji.is_empty() || emoji.chars().count() > 8 {
        return Err("bad emoji".into());
    }
    let mut s = inner.lock().await;
    cmd::checks::ensure_out(&s, msg_id)?;
    cmd::checks::ensure_not_blocked(&s, username, peer)?;
    let client = s.client.clone().ok_or("not configured")?;
    // Did this toggle change anything? Needed to undo it exactly if the send below
    // cannot even be prepared — a reaction this device shows and nobody else will ever
    // receive is the failure this function exists to rule out.
    let changed = s
        .history
        .message(peer, msg_id)
        .map(|m| own_reaction(m, emoji) != add);
    if !s.history.react(peer, msg_id, "", emoji, add) {
        return Err("no such message".into());
    }
    let undo = |s: &mut Session| {
        if changed == Some(true) {
            s.history.react(peer, msg_id, "", emoji, !add);
        }
    };
    // Note-to-self: only our own other devices are told.
    if peer == client_core::NOTE_TO_SELF_PEER {
        s.history.tell_of_note_reaction(msg_id, emoji, add);
        return cmd::own::save_and_tell(inner, &mut s);
    }
    let contact = contact_for(username, peer);
    if s.multi_device {
        let sess = &mut *s;
        let account = sess.account.as_mut().ok_or("locked")?;
        let fan = match client
            .prepare_reaction_fanout(
                account,
                &mut sess.history,
                &contact,
                msg_id.to_string(),
                emoji.to_string(),
                add,
            )
            .await
        {
            Ok(fan) => fan,
            Err(e) => {
                undo(sess);
                return Err(e.to_string());
            }
        };
        // Every copy rides the durable outbox — the peer's as well as our own devices'.
        // The peer's copies used to be posted straight to the relay, after the local
        // reaction was already applied: one dropped connection and this device showed a
        // reaction the other side never got, with a "failed" toast that undid nothing.
        // Queued and persisted first, the reaction now survives being offline, a relay
        // hiccup or the app being closed, and goes out on the next drain (immediately,
        // on reconnect, or on the next wake).
        let what = Setting::reaction(msg_id, emoji);
        let history = &mut sess.history;
        history.outbox_push_setting(peer, &what, fan.immediate);
        sess.history.outbox_push(fan.deferred, 0);
        sess.persist()?;
        drop(s);
        spawn_outbox_drain(inner.clone(), client.clone(), 0);
    } else {
        let account = s.account.as_mut().ok_or("locked")?;
        if let Err(e) = client
            .send_reaction(account, &contact, msg_id, emoji, add)
            .await
        {
            undo(&mut s);
            return Err(e.to_string());
        }
        s.persist()?;
    }
    Ok(())
}

/// Whether this device's own user already has `emoji` on the message (our own
/// reactions are stored under the empty reactor).
fn own_reaction(m: &client_core::StoredMessage, emoji: &str) -> bool {
    m.reactions
        .iter()
        .any(|r| r.reactor.is_empty() && r.emoji == emoji)
}

/// Toggle an emoji reaction on a group message, for every device of every member and our own
/// others.
#[tauri::command]
pub async fn react_group(
    state: tauri::State<'_, AppState>,
    group_id: String,
    msg_id: String,
    emoji: String,
    add: bool,
) -> Result<(), String> {
    react_group_inner(&state.inner, &group_id, msg_id.trim(), emoji.trim(), add).await
}

pub(crate) async fn react_group_inner(
    inner: &Arc<Mutex<Session>>,
    group_id: &str,
    msg_id: &str,
    emoji: &str,
    add: bool,
) -> Result<(), String> {
    if emoji.is_empty() || emoji.chars().count() > 8 {
        return Err("bad emoji".into());
    }
    change(inner, group_id, |s| {
        cmd::checks::ensure_out(s, msg_id)?;
        ours(s, group_id)?;
        if !s.history.react_group(group_id, msg_id, "", emoji, add) {
            return Err("no such message".into());
        }
        tell(s, group_id, GroupNews::Reaction { msg_id, emoji, add });
        Ok(())
    })
    .await
}
