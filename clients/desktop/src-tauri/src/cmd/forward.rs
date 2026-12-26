//! Forwarding: re-send an existing message — text OR attachment — into another
//! conversation (1:1, group, or note-to-self). An attachment forward reuses the original
//! [`AttachmentRef`] (one relay blob, its key re-sealed under the new ratchet), so
//! nothing is re-uploaded. Every copy carries the wire `fwd` flag, so recipients render
//! the "Forwarded" tag.

use super::notes::What;
use crate::*;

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
        a.reply = None; // (what it answered is not there)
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
            {
                let mut s = state.inner.lock().await;
                let what = match (src.sticker, attachment) {
                    (Some(id), _) => What::Sticker(cmd::stickers::held(&s, &id)?),
                    (None, Some(file)) => What::File(file),
                    (None, None) => What::Text(src.body),
                };
                cmd::notes::write(&mut s, what, None, true)?;
            }
            cmd::notes::tell(&state.inner);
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
