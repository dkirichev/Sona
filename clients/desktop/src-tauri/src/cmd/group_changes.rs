//! Changes to a group that any member may make: their own messages edited or deleted, its name and
//! picture, leaving it. Each is done here and told to everybody in it ([`super::group_news`]).
//! (Its timer, pins and reactions are beside those of a 1:1 chat.)

use client_core::history::GroupNews;

use super::group_news::{change, ours, tell};
use crate::*;

/// Edit one of our own group messages (5-minute window), for everyone.
#[tauri::command]
pub async fn edit_group_message(
    state: tauri::State<'_, AppState>,
    group_id: String,
    msg_id: String,
    text: String,
) -> Result<(), String> {
    edit_group_inner(&state.inner, &group_id, msg_id.trim(), text.trim()).await
}

pub(crate) async fn edit_group_inner(
    inner: &Arc<Mutex<Session>>,
    group_id: &str,
    msg_id: &str,
    text: &str,
) -> Result<(), String> {
    if text.is_empty() {
        return Err("empty message".into());
    }
    cmd::checks::ensure_fits(text)?;
    change(inner, group_id, |s| {
        // Nobody has it yet: it goes out as it reads now.
        if s.history.edit_unsealed(msg_id, text) {
            return Ok(());
        }
        ours(s, group_id)?;
        let m = ensure_own_group_msg(s, group_id, msg_id)?;
        if m.sticker.is_some() {
            return Err(cmd::stickers::NO_WORDS.into());
        }
        if now_secs().saturating_sub(m.sent_at) > EDIT_WINDOW_SECS {
            return Err("edit window (5 min) has passed".into());
        }
        let edit = s.history.new_group_edit(group_id, msg_id, text);
        let me = cmd::changes::this_device(s);
        s.history.edit_group_local(group_id, &edit, &me);
        tell(s, group_id, GroupNews::Edited(&edit));
        Ok(())
    })
    .await
}

/// Delete one of our own group messages for everyone.
#[tauri::command]
pub async fn delete_group_message_everyone(
    state: tauri::State<'_, AppState>,
    group_id: String,
    msg_id: String,
) -> Result<(), String> {
    delete_group_everyone_inner(&state.inner, &group_id, msg_id.trim()).await
}

pub(crate) async fn delete_group_everyone_inner(
    inner: &Arc<Mutex<Session>>,
    group_id: &str,
    msg_id: &str,
) -> Result<(), String> {
    change(inner, group_id, |s| {
        // Still on its way: what has not gone does not go. If a copy of it may have got to someone,
        // its deletion follows it; else there is nobody to tell.
        let taken_back = s.history.cancel_unsent(msg_id);
        let left = s.history.group(group_id).is_none_or(|g| g.left);
        if !(taken_back == Some(false) || (taken_back.is_some() && left)) {
            ours(s, group_id)?;
            ensure_own_group_msg(s, group_id, msg_id)?;
            tell(s, group_id, GroupNews::Deleted { msg_id });
        }
        s.history.delete_group_message(group_id, msg_id);
        Ok(())
    })
    .await
}

/// The stored message, which must be OURS (sent from this device or attributed to our account's
/// primary) — the ownership gate for group edit / delete-for-everyone.
fn ensure_own_group_msg<'a>(
    s: &'a Session,
    group_id: &str,
    msg_id: &str,
) -> Result<&'a StoredMessage, String> {
    let my_key = s.account.as_ref().map(|a| a.ratchet_ref().identity_key());
    let m = s.history.group_message(group_id, msg_id);
    let m = m.ok_or("no such message")?;
    let sender = m.sender.as_deref().ok_or("not your message")?;
    if my_key.as_deref() != Some(sender) && !s.history.is_ours(sender) {
        return Err("not your message".into());
    }
    Ok(m)
}

/// Rename a group for everyone (any member may — same trust model as the roster).
#[tauri::command]
pub async fn rename_group(
    state: tauri::State<'_, AppState>,
    group_id: String,
    name: String,
) -> Result<(), String> {
    rename_group_inner(&state.inner, &group_id, name.trim()).await
}

pub(crate) async fn rename_group_inner(
    inner: &Arc<Mutex<Session>>,
    group_id: &str,
    name: &str,
) -> Result<(), String> {
    if name.is_empty() {
        return Err("group needs a name".into());
    }
    change(inner, group_id, |s| {
        ours(s, group_id)?;
        s.history.rename_group(group_id, name);
        let line = format!("You renamed the group to \"{name}\"");
        s.history.record_group_system(group_id, &line, now_secs());
        tell(s, group_id, GroupNews::Renamed { name });
        Ok(())
    })
    .await
}

/// Set (or clear with `None`) a group's picture, for everyone. Recipients bound + format-check the
/// value. Any member may set it (same trust model as the name/roster).
#[tauri::command]
pub async fn set_group_avatar(
    state: tauri::State<'_, AppState>,
    group_id: String,
    avatar: Option<String>,
) -> Result<(), String> {
    set_group_avatar_inner(&state.inner, &group_id, avatar).await
}

pub(crate) async fn set_group_avatar_inner(
    inner: &Arc<Mutex<Session>>,
    group_id: &str,
    avatar: Option<String>,
) -> Result<(), String> {
    cmd::checks::ensure_picture_fits(avatar.as_deref())?;
    change(inner, group_id, |s| {
        ours(s, group_id)?;
        s.history.set_group_avatar(group_id, avatar);
        tell(s, group_id, GroupNews::Picture);
        Ok(())
    })
    .await
}

/// Leave a group: it is gone from here at once, with its thread. What was written to it before goes
/// out first, then every member hears that we left (their clients drop us from the roster).
#[tauri::command]
pub async fn leave_group(
    state: tauri::State<'_, AppState>,
    group_id: String,
) -> Result<(), String> {
    leave_group_inner(&state.inner, &group_id).await
}

pub(crate) async fn leave_group_inner(
    inner: &Arc<Mutex<Session>>,
    group_id: &str,
) -> Result<(), String> {
    // (While its members can still be told: every version takes that for a leave.)
    crate::call::outcall::leave_call(&mut *inner.lock().await, group_id);
    change(inner, group_id, |s| {
        let g = s.history.group(group_id).ok_or("no such group")?;
        if !g.left {
            let client = s.client.clone().ok_or("not configured")?;
            s.open_stickers();
            let (history, stickers) = (&mut s.history, &s.stickers);
            let with_picture = |m| stickers.with_picture(&m).into_owned();
            client.send_before_leaving(history, group_id, with_picture);
            tell(s, group_id, GroupNews::Left);
        }
        s.history.delete_group_here(group_id);
        Ok(())
    })
    .await?;
    super::own::tell(inner);
    Ok(())
}
