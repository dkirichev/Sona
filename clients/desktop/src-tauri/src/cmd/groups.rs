use client_core::history::AdminKey;

use crate::*;

/// Refuse group actions after we left / were removed (the thread stays readable, but
/// nothing may be sent or changed anymore).
pub(crate) fn ensure_in_group(g: &client_core::GroupRecord) -> Result<(), String> {
    if g.left {
        return Err("you're no longer in this group".into());
    }
    Ok(())
}

/// A group's thread: roster display names + messages, oldest first. `limit`/`anchor`
/// window the messages exactly like the 1:1 `thread` command (newest N, extended to
/// the first unread and the anchor); pins are returned window-independently.
#[tauri::command]
pub async fn group_thread(
    state: tauri::State<'_, AppState>,
    group_id: String,
    limit: Option<usize>,
    anchor: Option<String>,
    have_avatar: Option<String>,
) -> Result<GroupThreadView, String> {
    let mut s = state.inner.lock().await;
    // Reap first — an expired group message must never render (same rule as `thread`).
    if s.account.is_some() && s.history.reap(now_secs()) > 0 {
        s.persist()?;
    }
    // A call that is over holds the members' names no longer, and there may be a list to sign.
    if let Some(client) = s.client.clone() {
        crate::group_list::kick(&state.inner, &client, &mut s);
    }
    let s = &*s;
    let my_key = s
        .account
        .as_ref()
        .map(|a| a.ratchet_ref().identity_key())
        .unwrap_or_default();
    // A group message is "ours" if its sender is this device's key OR our account's primary
    // key (a message we sent from another of our own devices, attributed to the primary), the one
    // it had before its primary role moved included.
    let ours = s.history.our_keys_in(&group_id);
    let is_mine = |sender: &str| sender == my_key || ours.contains(sender);
    let g = s.history.group(&group_id).ok_or("no such group")?;
    let name_of = |key: &str| -> String {
        s.history
            .name_in_group(&group_id, key)
            .unwrap_or_else(|| format!("{}…", &key[..key.len().min(8)]))
    };
    let to_view = |m: &StoredMessage| {
        let sender = m.sender.clone().unwrap_or_default();
        let mut reactions = group_reactions(&m.reactions);
        resolve_reactors(&mut reactions, &name_of);
        let mine = is_mine(&sender);
        let waiting = s.history.unsent_by_id(&m.msg_id);
        GroupMsgView {
            msg_id: m.msg_id.clone(),
            body: m.text().to_string(),
            sent_at: m.shown_at(),
            delete_at: m.delete_at,
            sender_name: name_of(&sender),
            mine,
            status: waiting.map_or("sent", unsent_status),
            failed: waiting.and_then(|w| w.failed.clone()),
            in_doubt: waiting.is_some_and(client_core::Unsent::in_doubt),
            reactions,
            system: m.system,
            attachment: m.attachment.is_some(),
            voice: m.attachment.as_ref().is_some_and(|a| a.voice),
            duration_secs: m.attachment.as_ref().map(|a| a.duration_secs).unwrap_or(0),
            caption: m.attachment.as_ref().and_then(|a| a.caption.clone()),
            peaks: m
                .attachment
                .as_ref()
                .map(|a| a.peaks.clone())
                .unwrap_or_default(),
            edited: m.edited,
            reply_to_id: m.answers().map(|r| r.msg_id.clone()),
            reply_preview: m.answers().map(quoted),
            unread: !mine && !m.seen_receipted && !m.system,
            pinned: m.pinned,
            forwarded: m.forwarded,
            sticker: m.sticker.as_ref().map(Into::into),
        }
    };
    // Ours that are only typed yet: placed as in a 1:1 thread.
    let typed = s.history.unsealed(&group_id).map(|m| {
        let row = MsgView::from(m);
        let row = GroupMsgView {
            msg_id: row.msg_id,
            body: row.body,
            sent_at: row.sent_at,
            delete_at: None,
            sender_name: name_of(&cmd::queue::own_sender_key(s)),
            mine: true,
            status: row.status,
            failed: row.failed,
            in_doubt: row.in_doubt,
            reactions: Vec::new(),
            system: false,
            attachment: row.attachment,
            voice: row.voice,
            duration_secs: row.duration_secs,
            caption: row.caption,
            peaks: row.peaks,
            edited: false,
            reply_to_id: row.reply_to_id,
            reply_preview: row.reply_preview,
            unread: false,
            pinned: false,
            forwarded: row.forwarded,
            sticker: row.sticker,
        };
        Typed {
            typed_at: m.typed_at,
            failed: m.failed.is_some(),
            row,
        }
    });
    let total = g.messages.len();
    let start = window_start(
        total,
        limit,
        g.messages.iter().position(|m| {
            !is_mine(m.sender.as_deref().unwrap_or_default()) && !m.seen_receipted && !m.system
        }),
        anchor
            .as_ref()
            .and_then(|a| g.messages.iter().position(|m| &m.msg_id == a)),
    );
    let start =
        first_for_failed(&s.history, &group_id, &g.messages).map_or(start, |i| start.min(i));
    // Admin-model groups: who the admin is, and whether THIS device can change the members.
    let admin = g.admin.as_ref().map(|a| a.admin_identity_key.clone());
    let admin = admin.filter(|key| g.members.iter().any(|m| m.identity_key == *key));
    let (avatar, avatar_tag) = cmd::pictures::unless_had(&g.avatar, have_avatar);
    Ok(GroupThreadView {
        name: g.name.clone(),
        members: g.members.iter().map(|m| m.username.clone()).collect(),
        keys: g.members.iter().map(|m| m.identity_key.clone()).collect(),
        former: s.history.former_names_in(&group_id, false),
        my_former: s.history.former_names_in(&group_id, true),
        messages: place_typed(
            g.messages[start..].iter().map(to_view).collect(),
            &g.messages[start..],
            start > 0,
            typed,
        ),
        timer_secs: g.disappearing_secs,
        avatar,
        avatar_tag,
        unseen: s.history.group_unread(&group_id) > 0,
        left: g.left,
        admin: admin.as_deref().map(name_of),
        admin_key: admin,
        is_admin: crate::group_list::admin_key(s, &group_id) == AdminKey::Here,
        admin_note: crate::group_list::admin_note(s, &group_id),
        total,
        more: start > 0,
        pinned: g
            .messages
            .iter()
            .filter(|m| m.pinned && !m.system)
            .map(to_view)
            .collect(),
        call_running: !g.left && crate::call::group_seen::running(s, &group_id).is_some(),
    })
}

/// Send a message to a group (pairwise fan-out over existing sessions). `reply_to`
/// quotes an earlier message in the same thread.
#[tauri::command]
pub async fn send_group_msg(
    state: tauri::State<'_, AppState>,
    group_id: String,
    text: String,
    reply_to: Option<String>,
) -> Result<MsgView, String> {
    send_group_inner(&state.inner, group_id, text, reply_to).await
}

/// The group send itself, callable without a Tauri `State` — the inline-reply
/// notification action (`notif_action`) sends through the exact same path as the UI.
pub(crate) async fn send_group_inner(
    inner: &Arc<Mutex<Session>>,
    group_id: String,
    text: String,
    reply_to: Option<String>,
) -> Result<MsgView, String> {
    if text.trim().is_empty() {
        return Err("empty message".into());
    }
    let draft = cmd::queue::Draft {
        convo: group_id,
        username: String::new(),
        group: true,
        body: text,
        reply_to,
        attachment: None,
        sticker: None,
        forwarded: false,
    };
    send_to_group(inner, draft).await
}

/// Send `draft` to the group it names, whatever it is: recorded at once, and on its way from
/// then on (`cmd::queue`). On a relay without multi-device: sealed here and now, for each member
/// over its one session, and posted once it is recorded.
pub(crate) async fn send_to_group(
    inner: &Arc<Mutex<Session>>,
    draft: cmd::queue::Draft,
) -> Result<MsgView, String> {
    let mut s = inner.lock().await;
    let client = s.client.clone().ok_or("not configured")?;
    if s.account.is_none() {
        return Err("locked".into());
    }
    let group_id = draft.convo.clone();
    let g = s.history.group(&group_id).ok_or("no such group")?;
    ensure_in_group(g)?;
    // (While the relay has not said whether it knows of devices, it waits for that.)
    if s.multi_device || s.prefs.relay_multi_device.is_none() {
        let recorded = cmd::queue::enqueue(&mut s, draft)?;
        cmd::receipts::group_is_read(inner, &mut s, &group_id);
        drop(s);
        return Ok(MsgView::from(&recorded.on_its_way(inner).await?));
    }
    if draft.sticker.is_some() {
        return Err("this relay cannot carry stickers to a group".into());
    }
    let mut m = cmd::queue::prepare(&s, draft)?;
    m.typed_at = m.attachment.as_ref().map_or_else(now_secs, |a| a.ts);
    let sess = &mut *s;
    let account = sess.account.as_mut().ok_or("locked")?;
    let sealed = client.seal_group_message_single(account, &sess.history, &m, m.typed_at);
    let sealed = sealed.await.map_err(|e| e.to_string())?;
    let sender = cmd::queue::own_sender_key(&s);
    match m.attachment.clone() {
        Some(a) => s
            .history
            .record_group_attachment(&group_id, &sender, &m.msg_id, a, m.typed_at, None),
        None => s.history.record_group_message(
            &group_id,
            &sender,
            &m.msg_id,
            &m.body,
            m.typed_at,
            None,
            m.reply.clone(),
        ),
    }
    if m.forwarded {
        s.history.set_group_forwarded(&group_id, &m.msg_id);
    }
    s.history.mark_group_seen(&group_id);
    s.history.outbox_push(sealed, 0);
    s.persist()?;
    drop(s);
    spawn_outbox_drain(inner.clone(), client, 0);
    let mut view = MsgView::from(&m);
    view.status = "sent";
    Ok(view)
}

/// Delete one group message for ourselves (any sender's message), on all our devices. One of ours
/// still on its way does not go out.
#[tauri::command]
pub async fn delete_group_message(
    state: tauri::State<'_, AppState>,
    group_id: String,
    msg_id: String,
) -> Result<(), String> {
    let mut s = state.inner.lock().await;
    cmd::own::delete_message(&mut s, &group_id, msg_id.trim());
    cmd::own::save_and_tell(&state.inner, &mut s)
}

/// Pin/unpin a group in the chat list.
#[tauri::command]
pub async fn set_group_pinned(
    state: tauri::State<'_, AppState>,
    group_id: String,
    pinned: bool,
) -> Result<(), String> {
    let mut s = state.inner.lock().await;
    if !s.history.set_group_pinned(&group_id, pinned) {
        return Err("no such group".into());
    }
    cmd::own::save_and_tell(&state.inner, &mut s)
}

/// Archive/unarchive a group.
#[tauri::command]
pub async fn set_group_archived(
    state: tauri::State<'_, AppState>,
    group_id: String,
    archived: bool,
) -> Result<(), String> {
    let mut s = state.inner.lock().await;
    if !s.history.set_group_archived(&group_id, archived) {
        return Err("no such group".into());
    }
    cmd::own::save_and_tell(&state.inner, &mut s)
}

/// Manually mark a group unread (or clear it), like a 1:1 chat.
#[tauri::command]
pub async fn set_group_unread(
    state: tauri::State<'_, AppState>,
    group_id: String,
    unread: bool,
) -> Result<(), String> {
    let mut s = state.inner.lock().await;
    if !s.history.set_group_manual_unread(&group_id, unread) {
        return Err("no such group".into());
    }
    cmd::own::save_and_tell(&state.inner, &mut s)
}

/// Clear a group's manual-unread and archived flags when it's opened (1:1 parity).
#[tauri::command]
pub async fn clear_group_unread_on_open(
    state: tauri::State<'_, AppState>,
    group_id: String,
) -> Result<(), String> {
    let mut s = state.inner.lock().await;
    let a = s.history.set_group_manual_unread(&group_id, false);
    let b = s.history.set_group_archived(&group_id, false);
    if a || b {
        cmd::own::save_and_tell(&state.inner, &mut s)
    } else {
        Ok(())
    }
}

/// Delete a group from our devices (the other members are not told, and keep their copies).
#[tauri::command]
pub async fn delete_group(
    state: tauri::State<'_, AppState>,
    group_id: String,
) -> Result<(), String> {
    let mut s = state.inner.lock().await;
    s.history.delete_group_here(&group_id);
    cmd::own::save_and_tell(&state.inner, &mut s)
}

#[tauri::command]
pub async fn my_groups(state: tauri::State<'_, AppState>) -> Result<Vec<GroupListItem>, String> {
    let s = state.inner.lock().await;
    Ok(s.history
        .group_records()
        .map(|(group_id, g)| GroupListItem {
            group_id: group_id.clone(),
            name: g.name.clone(),
            members: g.members.len(),
        })
        .collect())
}
