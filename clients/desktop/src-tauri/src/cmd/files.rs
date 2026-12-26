use crate::*;

/// Resolve the contact to send to, exactly like `send` does: fast path over the live
/// session, full KT-checked discovery only when needed. Errors with `KEY_CHANGED` so the
/// UI can route to the verify flow.
pub(crate) async fn resolve_send_contact(
    s: &mut Session,
    client: &Client,
    username: &str,
) -> Result<Contact, String> {
    // A revoked device must not send: recipients would discard the messages anyway
    // (this device is off the roster), which looks like silent delivery to the user.
    if s.history.revoked() {
        return Err("this device was unlinked from the account — relink to continue".into());
    }
    let known = s.history.pinned_contact_key(username).map(str::to_string);
    let account = s.account.as_mut().ok_or("locked")?;
    ensure_not_self(account, username, known.as_deref())?;
    let my_key = account.ratchet_ref().identity_key();
    match &known {
        Some(key) if account.ratchet_ref().has_session(key) => Ok(contact_for(username, key)),
        _ => match client
            .add_contact_checked(account, username, known.as_deref())
            .await
            .map_err(|e| e.to_string())?
        {
            ContactOutcome::New(c) | ContactOutcome::Unchanged(c) => {
                if c.identity_key == my_key {
                    return Err("that's your own account — you can't message yourself".into());
                }
                Ok(c)
            }
            ContactOutcome::KeyChanged { .. } => Err("KEY_CHANGED".into()),
        },
    }
}

/// What goes with a file besides its bytes and its name.
#[derive(Default)]
pub(crate) struct About {
    /// It is a voice message, this long.
    pub(crate) voice_secs: Option<u32>,
    pub(crate) caption: Option<String>,
    pub(crate) peaks: Vec<u8>,
    /// It is a picture, this large.
    pub(crate) px: Option<(u32, u32)>,
    /// It answers this message.
    pub(crate) reply_to: Option<String>,
}

impl About {
    pub(crate) fn put_on(self, attachment: &mut client_core::AttachmentRef) {
        if let Some(secs) = self.voice_secs {
            attachment.voice = true;
            attachment.duration_secs = secs;
        }
        attachment.caption = self.caption;
        attachment.peaks = self.peaks;
        attachment.px = self.px;
    }
}

/// Shared body of `send_file` / `send_voice`: encrypt + upload the blob (lock released —
/// uploads can be slow), then encrypt the reference over the ratchet and relay it.
pub(crate) async fn send_attachment_inner(
    state: &tauri::State<'_, AppState>,
    username: &str,
    group_id: Option<String>,
    filename: &str,
    data_b64: &str,
    mut about: About,
) -> Result<MsgView, String> {
    about.caption = about
        .caption
        .map(|c| c.trim().to_string())
        .filter(|c| !c.is_empty());
    cmd::checks::ensure_fits(about.caption.as_deref().unwrap_or_default())?;
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    let data = STANDARD
        .decode(data_b64.trim())
        .map_err(|_| "bad file data")?;
    if data.is_empty() {
        return Err("empty file".into());
    }
    if data.len() > MAX_ATTACHMENT_BYTES {
        return Err("file too large (max 10 MB)".into());
    }
    // Keep only the basename — no path segments inside the payload.
    let filename = filename
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("file")
        .to_string();

    // Group target: same blob pipeline, pairwise reference fan-out instead of a
    // single contact (`group_id` wins over `username` when both are set).
    if let Some(gid) = group_id.as_deref().map(str::trim).filter(|g| !g.is_empty()) {
        return send_group_attachment(state, gid, filename, data, about).await;
    }

    // Note-to-self: record + self-sync only (no recipient, no KT resolve).
    if username == client_core::NOTE_TO_SELF_PEER {
        return crate::cmd::notes::send_note_attachment(state, filename, data, about).await;
    }

    let (client, contact) = {
        let mut s = state.inner.lock().await;
        let client = s.client.clone().ok_or("not configured")?;
        let contact = resolve_send_contact(&mut s, &client, username).await?;
        (client, contact)
    };

    // Slow part (encrypt-to-blob + upload) with no lock held.
    let mut attachment = client
        .upload_attachment(&filename, &data)
        .await
        .map_err(|e| e.to_string())?;
    let reply_to = about.reply_to.take();
    about.put_on(&mut attachment);

    // The blob is at the relay; the reference to it is a message like any other: recorded, and
    // on its way in this conversation's order from here (the upload did not hold that up).
    let draft = cmd::queue::Draft {
        convo: String::new(),
        username: String::new(),
        group: false,
        body: attachment.filename.clone(),
        reply_to,
        attachment: Some(attachment),
        sticker: None,
        forwarded: false,
    };
    cmd::chat::send_to_contact(&state.inner, &contact.username, draft).await
}

#[allow(clippy::too_many_arguments)] // (each a field of the page's call)
#[tauri::command]
pub async fn send_file(
    state: tauri::State<'_, AppState>,
    username: String,
    group_id: Option<String>,
    filename: String,
    data_b64: String,
    caption: Option<String>,
    px: Option<(u32, u32)>,
    reply_to: Option<String>,
) -> Result<MsgView, String> {
    send_attachment_inner(
        &state,
        username.trim(),
        group_id,
        &filename,
        &data_b64,
        About {
            caption,
            px,
            reply_to,
            ..About::default()
        },
    )
    .await
}

/// Whether the configured relay proxies GIF search (`CAP_GIF_SEARCH`). An error means it
/// could not be asked, which is not a "no": the page asks again after one, not after a "no".
#[tauri::command]
pub async fn gif_available(state: tauri::State<'_, AppState>) -> Result<bool, String> {
    let client = {
        let s = state.inner.lock().await;
        s.client.clone().ok_or("not configured")?
    };
    client
        .server_capabilities()
        .await
        .map(|caps| caps.iter().any(|c| c == multidevice::CAP_GIF_SEARCH))
        .map_err(|e| e.to_string())
}

/// Search GIFs via the relay proxy. Returns the relay's slimmed JSON
/// (`{results: [{url, preview, width, height}], next}`) — the provider never sees us.
#[tauri::command]
pub async fn gif_search(
    state: tauri::State<'_, AppState>,
    query: String,
    pos: Option<String>,
) -> Result<serde_json::Value, String> {
    let client = {
        let s = state.inner.lock().await;
        s.client.clone().ok_or("not configured")?
    };
    client
        .gif_search(query.trim(), pos.as_deref())
        .await
        .map_err(|e| e.to_string())
}

/// Trending GIFs from the relay's pre-loaded cache — the GIF tab's default suggestions.
#[tauri::command]
pub async fn gif_trending(state: tauri::State<'_, AppState>) -> Result<serde_json::Value, String> {
    let client = {
        let s = state.inner.lock().await;
        s.client.clone().ok_or("not configured")?
    };
    client.gif_trending().await.map_err(|e| e.to_string())
}

/// Fetch a GIF preview through the relay proxy and hand it to the UI as a data URL
/// (the strict CSP forbids remote images, and the provider must never see the client).
#[tauri::command]
pub async fn gif_preview(state: tauri::State<'_, AppState>, url: String) -> Result<String, String> {
    let client = {
        let s = state.inner.lock().await;
        s.client.clone().ok_or("not configured")?
    };
    let bytes = client.gif_fetch(&url).await.map_err(|e| e.to_string())?;
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    Ok(format!("data:image/gif;base64,{}", STANDARD.encode(bytes)))
}

/// Send a picked GIF: fetch the full media through the relay proxy, then ship it as an
/// ordinary end-to-end-encrypted attachment (the recipient never contacts the provider).
#[tauri::command]
pub async fn send_gif(
    state: tauri::State<'_, AppState>,
    username: String,
    group_id: Option<String>,
    url: String,
    px: Option<(u32, u32)>,
    reply_to: Option<String>,
) -> Result<MsgView, String> {
    let client = {
        let s = state.inner.lock().await;
        s.client.clone().ok_or("not configured")?
    };
    let bytes = client.gif_fetch(&url).await.map_err(|e| e.to_string())?;
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    let data_b64 = STANDARD.encode(bytes);
    send_attachment_inner(
        &state,
        username.trim(),
        group_id,
        "gif.gif",
        &data_b64,
        About {
            px,
            reply_to,
            ..About::default()
        },
    )
    .await
}

/// Send a recorded voice message: same E2E attachment pipeline (client-side encryption,
/// padded blob, key inside the ratchet — the server sees a voice note and a PDF as the
/// same opaque blob), plus the voice flag + duration for the recipient's player.
#[allow(clippy::too_many_arguments)] // (each a field of the page's call)
#[tauri::command]
pub async fn send_voice(
    state: tauri::State<'_, AppState>,
    username: String,
    group_id: Option<String>,
    data_b64: String,
    mime: String,
    duration_secs: u32,
    peaks: Option<Vec<u8>>,
    reply_to: Option<String>,
) -> Result<MsgView, String> {
    if duration_secs == 0 {
        return Err("recording too short".into());
    }
    // Extension only affects the fallback save-as filename; playback keys off `voice`.
    let ext = match mime.as_str() {
        m if m.contains("ogg") => "ogg",
        m if m.contains("wav") => "wav",
        m if m.contains("mp4") || m.contains("aac") => "m4a",
        _ => "webm",
    };
    let filename = format!("voice-{}.{ext}", now_secs());
    // Clamp waveform peaks to a sane bucket count (belt-and-suspenders; the UI sends ~60).
    let mut peaks = peaks.unwrap_or_default();
    peaks.truncate(128);
    send_attachment_inner(
        &state,
        username.trim(),
        group_id,
        &filename,
        &data_b64,
        About {
            voice_secs: Some(duration_secs),
            peaks,
            reply_to,
            ..About::default()
        },
    )
    .await
}

/// Download + verify + decrypt an attachment and return it as base64 (for inline
/// image previews). The download runs with no lock held. One that would take too much to draw stays
/// a file.
#[tauri::command]
pub async fn fetch_attachment(
    state: tauri::State<'_, AppState>,
    peer: String,
    msg_id: String,
) -> Result<String, String> {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    let (client, att) = attachment_ref(&state, peer.trim(), msg_id.trim()).await?;
    let bytes = client
        .download_attachment(&att)
        .await
        .map_err(|e| e.to_string())?;
    if is_shown_as_picture(&att.filename) && !client_core::picture::can_be_shown(&bytes) {
        return Err(NOT_SHOWN.into());
    }
    Ok(STANDARD.encode(bytes))
}

/// (The page tells it from a failure by this: `30-attview.js`.)
const NOT_SHOWN: &str = "this picture cannot be shown";

/// Does the page draw a file of this name? (`IMG_EXT` in `30-attview.js`.)
fn is_shown_as_picture(name: &str) -> bool {
    let end = name.rsplit('.').next().unwrap_or_default();
    let kinds = ["png", "jpg", "jpeg", "gif", "webp", "avif", "bmp"];
    kinds.iter().any(|kind| end.eq_ignore_ascii_case(kind))
}

/// Download + decrypt an attachment and let the user pick where to save it (native
/// "Save as" dialog, pre-filled with the original filename). `Ok(None)` = user cancelled.
#[tauri::command]
pub async fn save_attachment(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    peer: String,
    msg_id: String,
) -> Result<Option<String>, String> {
    use tauri_plugin_dialog::DialogExt;

    let (client, att) = attachment_ref(&state, peer.trim(), msg_id.trim()).await?;
    let bytes = client
        .download_attachment(&att)
        .await
        .map_err(|e| e.to_string())?;

    // Basename only — the sender must not steer the path.
    let safe = att
        .filename
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("attachment")
        .to_string();

    // Native async save dialog; resolve through a oneshot so this command stays async.
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .set_file_name(&safe)
        .save_file(move |path| {
            let _ = tx.send(path);
        });
    let Some(path) = rx.await.map_err(|_| "dialog closed")? else {
        return Ok(None); // user cancelled — not an error
    };
    let path = path.into_path().map_err(|e| e.to_string())?;
    std::fs::write(&path, &bytes).map_err(|e| e.to_string())?;
    Ok(Some(path.to_string_lossy().to_string()))
}

/// The system clipboard's image as `{"name","mime","b64"}` — the Android paste
/// fallback (WebView never exposes clipboard images to JS in a textarea). `null`
/// when the clipboard holds no readable image, and on desktop (whose webviews
/// deliver clipboard files to JS directly).
#[tauri::command]
pub fn clipboard_image() -> Option<serde_json::Value> {
    notifier::clipboard_image().and_then(|s| serde_json::from_str(&s).ok())
}
