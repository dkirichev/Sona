//! Note-to-self: notes are ordinary history entries under the reserved
//! [`NOTE_TO_SELF_PEER`] key, synced ONLY to the account's own other devices. No recipient
//! ever exists, so there is no KT resolve of one, no session with one, no receipt, no typing.
//!
//! A note is recorded, and shows as any that is out: there is nobody it has to reach. That it
//! was written — or edited, or deleted, or the timer set — is recorded with it, for our other
//! devices (`client_core::history` `notes`), and told them by the conversation's task
//! ([`super::queue`]) once the relay has said which those are: at once, or whenever the network
//! is back.

use client_core::{AttachmentRef, ReplyRef, Reuse, NOTE_TO_SELF_PEER};

use super::off_lock::{fan_routes_to, knows_devices, Halt, Snapshot, To};
use super::queue::Round;
use crate::*;

/// What a note is.
pub(crate) enum What {
    Text(String),
    Sticker(client_core::sticker::StickerRef),
    /// Uploaded already.
    File(AttachmentRef),
}

/// The reference to the note `id` that a reply quotes.
fn quote(s: &Session, id: Option<String>) -> Option<ReplyRef> {
    let msg_id = id?;
    let text = s.history.message(NOTE_TO_SELF_PEER, &msg_id)?.text();
    let mut preview: String = text.chars().take(80).collect();
    if text.chars().count() > 80 {
        preview.push('…');
    }
    Some(ReplyRef { msg_id, preview })
}

/// Write a note, in answer to `reply_to` perhaps: it is on the disk when this returns. Its id;
/// the caller lets go of the session and calls [`tell`].
pub(crate) fn write(
    s: &mut Session,
    what: What,
    reply_to: Option<String>,
    forwarded: bool,
) -> Result<String, String> {
    if s.account.is_none() {
        return Err("locked".into());
    }
    let id = client_core::callstate::random_call_id();
    let reply = quote(s, reply_to);
    let (note, out, at) = (NOTE_TO_SELF_PEER, Direction::Outgoing, now_secs());
    let history = &mut s.history;
    match what {
        What::Text(text) => history.record_full(note, out, &id, &text, at, reply, None),
        What::Sticker(sticker) => history.record_sticker_note(&id, sticker, at, reply),
        What::File(file) => {
            let at = file.ts;
            history.record_attachment(note, out, &id, file, at, None);
        }
    }
    if forwarded {
        history.set_forwarded(note, &id);
    }
    history.tell_of_note(&id);
    s.persist()?;
    Ok(id)
}

/// Our other devices are to be told something of the notes, if there are any.
pub(crate) fn tell(inner: &Arc<Mutex<Session>>) {
    cmd::queue::kick(inner, NOTE_TO_SELF_PEER, false);
}

/// Send a note-to-self text.
#[tauri::command]
pub async fn send_note(
    state: tauri::State<'_, AppState>,
    text: String,
    reply_to: Option<String>,
) -> Result<(), String> {
    send_note_inner(&state.inner, &text, reply_to).await
}

pub(crate) async fn send_note_inner(
    inner: &Arc<Mutex<Session>>,
    text: &str,
    reply_to: Option<String>,
) -> Result<(), String> {
    let text = text.trim().to_string();
    if text.is_empty() {
        return Err("empty message".into());
    }
    cmd::checks::ensure_fits(&text)?;
    write(&mut *inner.lock().await, What::Text(text), reply_to, false)?;
    tell(inner);
    Ok(())
}

/// Set (or clear, with `None`) the disappearing-messages timer for note-to-self. Notes
/// have no peer — the timer is our own state, told to our other devices so every device
/// stamps the same deadlines on the copies it records.
#[tauri::command]
pub async fn set_note_disappearing(
    state: tauri::State<'_, AppState>,
    secs: Option<u64>,
) -> Result<(), String> {
    set_timer(&state.inner, secs).await
}

pub(crate) async fn set_timer(
    inner: &Arc<Mutex<Session>>,
    secs: Option<u64>,
) -> Result<(), String> {
    {
        let mut s = inner.lock().await;
        if s.account.is_none() {
            return Err("locked".into());
        }
        s.history.set_timer(NOTE_TO_SELF_PEER, secs);
        s.history
            .record_system(NOTE_TO_SELF_PEER, &timer_label(secs), now_secs());
        s.history.tell_of_note_timer(secs);
        s.persist()?;
    }
    tell(inner);
    Ok(())
}

/// Note-to-self attachment: upload the (padded, encrypted) blob once so our other
/// devices can fetch it, and note the reference to it. Single-device
/// accounts still upload — the blob is the storage the fetch path expects.
pub(crate) async fn send_note_attachment(
    state: &tauri::State<'_, AppState>,
    filename: String,
    data: Vec<u8>,
    voice_secs: Option<u32>,
    caption: Option<String>,
    peaks: Vec<u8>,
) -> Result<MsgView, String> {
    let client = {
        let s = state.inner.lock().await;
        s.client.clone().ok_or("not configured")?
    };
    // Slow part (encrypt-to-blob + upload) with no lock held.
    let mut attachment = client
        .upload_attachment(&filename, &data)
        .await
        .map_err(|e| e.to_string())?;
    if let Some(secs) = voice_secs {
        attachment.voice = true;
        attachment.duration_secs = secs;
    }
    attachment.caption = caption;
    attachment.peaks = peaks;
    let view = {
        let mut s = state.inner.lock().await;
        let id = write(&mut s, What::File(attachment), None, false)?;
        let note = s.history.message(NOTE_TO_SELF_PEER, &id);
        MsgView::from(note.ok_or("no such message")?)
    };
    tell(&state.inner);
    Ok(view)
}

/// A round of the notes' task: which other devices of ours there are is asked of the relay, and
/// each is told what it has not been.
pub(super) async fn round(inner: &Arc<Mutex<Session>>) -> Round {
    let snap = {
        let mut s = inner.lock().await;
        let Ok(snap) = Snapshot::take(&s) else {
            return Round::Idle; // the next unlock starts again
        };
        s.owed.due.remove(NOTE_TO_SELF_PEER);
        if s.history.note_news().is_empty() {
            return Round::Idle;
        }
        if !s.multi_device && s.prefs.relay_multi_device.is_some() {
            // A relay that does not know of devices: there is nobody to tell.
            s.history.forget_note_news();
            let _ = s.persist();
            return Round::Idle;
        }
        (snap, s.multi_device)
    };
    let (snap, multi) = snap;
    if !multi {
        return match knows_devices(inner, &snap).await {
            Some(_) => Round::More,
            None => Round::Later("the relay's capabilities are not known yet".into()),
        };
    }
    let (routes, mut s) =
        match fan_routes_to(inner, &snap, &To::Ourselves, Reuse::IfUnchanged).await {
            Ok(answer) => answer,
            Err(Halt::Over(_)) => return Round::Idle,
            Err(Halt::Later(why)) => return Round::Later(why),
            Err(Halt::Never(why)) => {
                // The notes are here all the same. The next unlock asks again.
                crate::diag!("[notes] our other devices were not told: {why}");
                return Round::Idle;
            }
        };
    s.open_stickers();
    let sess = &mut *s;
    let Some(account) = sess.account.as_mut() else {
        return Round::Idle;
    };
    let stickers = &sess.stickers;
    let with_picture = |m| stickers.with_picture(&m).into_owned();
    let told = snap
        .client
        .seal_notes(&routes, account, &mut sess.history, with_picture);
    if let Err(e) = told {
        crate::diag!("[notes] one could not be sealed: {e}");
    }
    // (The mailboxes' tasks wait for that to be on the disk.)
    let sealed = s.change();
    drop(s);
    if let Err(e) = sealed.on_disk(inner).await {
        crate::diag!("[notes] the vault was not written: {e}");
    }
    spawn_outbox_drain(inner.clone(), snap.client.clone(), 0);
    Round::Idle
}

#[cfg(test)]
#[path = "notes_tests.rs"]
mod notes_tests;
