//! Forwarding: re-send an existing message — text OR attachment — into another
//! conversation (1:1, group, or note-to-self). An attachment forward reuses the original
//! [`AttachmentRef`] (one relay blob, its key re-sealed under the new ratchet), so
//! nothing is re-uploaded. Every copy carries the wire `fwd` flag, so recipients render
//! the "Forwarded" tag.

use crate::*;
use client_core::NOTE_TO_SELF_PEER;

/// The source message to forward, snapshotted out of history.
struct ForwardSrc {
    body: String,
    attachment: Option<client_core::AttachmentRef>,
    /// The sticker's id.
    sticker: Option<String>,
}

fn snapshot_src(
    s: &Session,
    src_group: Option<&str>,
    src_peer: Option<&str>,
    msg_id: &str,
) -> Result<ForwardSrc, String> {
    let m = if let Some(gid) = src_group {
        s.history.group_message(gid, msg_id)
    } else {
        s.history.message(src_peer.unwrap_or_default(), msg_id)
    }
    .ok_or("no such message")?;
    if m.system {
        return Err("can't forward that".into());
    }
    Ok(ForwardSrc {
        body: m.body.clone(),
        attachment: m.attachment.clone(),
        sticker: m.sticker.as_ref().map(|s| s.hash.clone()),
    })
}

/// Forward `msg_id` (from a 1:1 `src_peer` or a group `src_group`) to `dst`:
/// `dst_group` = a group id, `dst_username` = a 1:1 contact, neither = note-to-self.
#[tauri::command]
pub async fn forward_message(
    state: tauri::State<'_, AppState>,
    src_peer: Option<String>,
    src_group: Option<String>,
    msg_id: String,
    dst_username: Option<String>,
    dst_group: Option<String>,
) -> Result<(), String> {
    let src = {
        let s = state.inner.lock().await;
        snapshot_src(&s, src_group.as_deref(), src_peer.as_deref(), msg_id.trim())?
    };
    // A forwarded attachment keeps its content (voice flag, waveform, caption) but is a
    // NEW message: fresh timestamp so it sorts at the destination's now.
    let attachment = src.attachment.map(|mut a| {
        a.ts = now_secs();
        a
    });

    match (dst_group, dst_username) {
        // ── Into a group ─────────────────────────────────────────────────────────
        (Some(gid), _) => {
            let draft = draft(gid, true, src.body, attachment, src.sticker);
            cmd::groups::send_to_group(&state.inner, draft).await?;
            Ok(())
        }
        // ── Into a 1:1 chat ──────────────────────────────────────────────────────
        (None, Some(username)) => {
            let draft = draft(String::new(), false, src.body, attachment, src.sticker);
            cmd::chat::send_to_contact(&state.inner, username.trim(), draft).await?;
            Ok(())
        }
        // ── Into note-to-self ────────────────────────────────────────────────────
        (None, None) => {
            if let Some(sticker) = src.sticker {
                return cmd::stickers::note(&state.inner, &sticker, None, true).await;
            }
            let mut s = state.inner.lock().await;
            let client = s.client.clone().ok_or("not configured")?;
            let new_id = local_msg_id();
            let sent_at = now_secs();
            match &attachment {
                Some(att) => s.history.record_attachment(
                    NOTE_TO_SELF_PEER,
                    Direction::Outgoing,
                    &new_id,
                    att.clone(),
                    sent_at,
                    None,
                ),
                None => s.history.record_full(
                    NOTE_TO_SELF_PEER,
                    Direction::Outgoing,
                    &new_id,
                    &src.body,
                    sent_at,
                    None,
                    None,
                ),
            }
            s.history.set_forwarded(NOTE_TO_SELF_PEER, &new_id);
            if s.multi_device {
                let sess = &mut *s;
                if let Some(account) = sess.account.as_mut() {
                    let envs = match &attachment {
                        Some(att) => {
                            client
                                .prepare_note_file_selfsync(
                                    account,
                                    &mut sess.history,
                                    &new_id,
                                    att.clone(),
                                    true,
                                )
                                .await
                        }
                        None => {
                            client
                                .prepare_note_text_selfsync(
                                    account,
                                    &mut sess.history,
                                    &new_id,
                                    &src.body,
                                    sent_at,
                                    None,
                                    true,
                                    None,
                                )
                                .await
                        }
                    };
                    if let Ok(envs) = envs {
                        if !envs.is_empty() {
                            sess.history.outbox_push(envs, 0);
                        }
                    }
                }
            }
            s.persist()?;
            drop(s);
            spawn_outbox_drain(state.inner.clone(), client, 0);
            Ok(())
        }
    }
}

/// A forward is sent as any message is (`cmd::queue`).
fn draft(
    convo: String,
    group: bool,
    body: String,
    attachment: Option<client_core::AttachmentRef>,
    sticker: Option<String>,
) -> cmd::queue::Draft {
    cmd::queue::Draft {
        convo,
        username: String::new(),
        group,
        body,
        reply_to: None,
        attachment,
        sticker,
        forwarded: true,
    }
}

/// A locally minted message id for paths that have no envelope to donate one.
fn local_msg_id() -> String {
    format!(
        "f{:x}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    )
}
