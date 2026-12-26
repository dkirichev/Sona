//! Message pinning. A pin is shared conversation metadata (both sides / all members
//! already hold the plaintext), so either side of a 1:1 and any group member may pin.
//! 1:1 pins fan out to the peer's devices + self-sync to our own (reaction-shaped);
//! group pins are told to the group as anything done to it is. Note-to-self pins are
//! told to our own other devices only.

use super::group_news::{change, ours, tell};
use crate::*;
use client_core::history::{GroupNews, Setting};
use client_core::NOTE_TO_SELF_PEER;

/// Pin (or unpin) a 1:1 message: flip it locally, then sync the peer (and our own
/// other devices) so every timeline shows the same pinned set.
#[tauri::command]
pub async fn set_msg_pinned(
    state: tauri::State<'_, AppState>,
    username: String,
    peer: String,
    msg_id: String,
    pin: bool,
) -> Result<(), String> {
    let mut s = state.inner.lock().await;
    cmd::checks::ensure_out(&s, msg_id.trim())?;
    cmd::checks::ensure_not_blocked(&s, username.trim(), peer.trim())?;
    let was = s
        .history
        .message(peer.trim(), msg_id.trim())
        .map(|m| m.pinned);
    if !s.history.set_msg_pinned(peer.trim(), msg_id.trim(), pin) {
        return Err("no such message".into());
    }
    // Note-to-self: no peer exists, only our own other devices.
    if peer.trim() == NOTE_TO_SELF_PEER {
        s.history.tell_of_note_pin(msg_id.trim(), pin);
        return cmd::own::save_and_tell(&state.inner, &mut s);
    }
    // Undo the local flip when the sync cannot be sent: a pin only one side has is
    // exactly what this command exists to prevent.
    let undo = |s: &mut Session| {
        if let Some(was) = was {
            s.history.set_msg_pinned(peer.trim(), msg_id.trim(), was);
        }
    };
    let client = s.client.clone().ok_or("not configured")?;
    let contact = contact_for(username.trim(), peer.trim());
    if s.multi_device {
        let sess = &mut *s;
        let account = sess.account.as_mut().ok_or("locked")?;
        let fan = match client
            .prepare_pin_fanout(
                account,
                &mut sess.history,
                &contact,
                msg_id.trim().to_string(),
                pin,
            )
            .await
        {
            Ok(fan) => fan,
            Err(e) => {
                undo(sess);
                return Err(e.to_string());
            }
        };
        // Same durability shape as reactions: every copy — the peer's and our own
        // devices' — is queued in the outbox and persisted before anything is posted,
        // so a pin made offline is delivered later rather than lost.
        let what = Setting::pin(msg_id.trim());
        let history = &mut sess.history;
        history.outbox_push_setting(peer.trim(), &what, fan.immediate);
        sess.history.outbox_push(fan.deferred, 0);
        sess.persist()?;
        drop(s);
        spawn_outbox_drain(state.inner.clone(), client.clone(), 0);
    } else {
        let account = s.account.as_mut().ok_or("locked")?;
        if let Err(e) = client
            .send_pin_msg(account, &contact, msg_id.trim(), pin)
            .await
        {
            undo(&mut s);
            return Err(e.to_string());
        }
        s.persist()?;
    }
    Ok(())
}

/// Pin (or unpin) a group message for every member (any member may — roster model).
#[tauri::command]
pub async fn set_group_msg_pinned(
    state: tauri::State<'_, AppState>,
    group_id: String,
    msg_id: String,
    pin: bool,
) -> Result<(), String> {
    pin_group_inner(&state.inner, &group_id, msg_id.trim(), pin).await
}

pub(crate) async fn pin_group_inner(
    inner: &Arc<Mutex<Session>>,
    group_id: &str,
    msg_id: &str,
    pin: bool,
) -> Result<(), String> {
    change(inner, group_id, |s| {
        cmd::checks::ensure_out(s, msg_id)?;
        ours(s, group_id)?;
        if !s.history.set_group_msg_pinned(group_id, msg_id, pin) {
            return Err("no such message".into());
        }
        tell(s, group_id, GroupNews::Pinned { msg_id, pin });
        Ok(())
    })
    .await
}
