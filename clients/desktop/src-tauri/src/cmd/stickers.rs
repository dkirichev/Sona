//! Making stickers, keeping them, and sending them. What a sticker is: `client_core::sticker`;
//! where its picture is kept: `crate::stickers`; how one is cut out: `crate::cutout`.

use client_core::sticker::{StickerRef, FALLBACK, MADE_BYTES};
use client_core::NOTE_TO_SELF_PEER;
use tauri::http::HeaderMap;
use tauri::ipc::{InvokeBody, Request, Response};

use crate::cutout::{find_subject, find_within, make_sticker};
use crate::*;

/// Why a sticker cannot be edited.
pub(crate) const NO_WORDS: &str = "a sticker cannot be edited";

/// The longest side of a picture the page works on, and sends here.
const MAX_WORK_SIDE: u32 = 1280;

/// A picture from the page: `w` × `h` pixels, four bytes each.
struct Picture {
    w: u32,
    h: u32,
    rgba: Vec<u8>,
    /// One more byte for every pixel, if the page has something to say about each.
    drawn: Option<Vec<u8>>,
    /// A white border is wanted.
    outline: bool,
}

/// The pixels are the request's body as it is, the rest in headers. (Over the slower of a
/// webview's two ways of asking, the bytes come as a list of numbers.) A webview that has only
/// that one, Android's, sends an object instead, with the bytes in base64.
fn picture(body: &InvokeBody, headers: &HeaderMap) -> Result<Picture, String> {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use serde_json::Value;
    const BAD: &str = "that is not a picture";
    let side = |name: &str| headers.get(name)?.to_str().ok()?.parse::<u32>().ok();
    let (mut w, mut h) = (side("x-width"), side("x-height"));
    let mut outline = headers.contains_key("x-outline");
    let mut rgba = match body {
        InvokeBody::Raw(bytes) => bytes.clone(),
        InvokeBody::Json(Value::Array(numbers)) => {
            let byte = |n: &Value| n.as_u64().and_then(|n| u8::try_from(n).ok());
            let bytes: Option<Vec<u8>> = numbers.iter().map(byte).collect();
            bytes.ok_or(BAD)?
        }
        InvokeBody::Json(v) => {
            let side = |name: &str| u32::try_from(v.get(name)?.as_u64()?).ok();
            (w, h) = (side("w"), side("h"));
            outline = v.get("outline").and_then(Value::as_bool) == Some(true);
            let rgba = v.get("rgba").and_then(Value::as_str).ok_or(BAD)?;
            STANDARD.decode(rgba).map_err(|_| BAD)?
        }
    };
    let (w, h) = w.zip(h).ok_or(BAD)?;
    let sides = 1..=MAX_WORK_SIDE;
    if !sides.contains(&w) || !sides.contains(&h) {
        return Err(BAD.into());
    }
    let size = (w * h) as usize;
    let drawn = (rgba.len() == size * 5).then(|| rgba.split_off(size * 4));
    if rgba.len() != size * 4 {
        return Err(BAD.into());
    }
    Ok(Picture {
        w,
        h,
        rgba,
        drawn,
        outline,
    })
}

/// Run `f`, which takes its time, beside everything else.
async fn aside<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|_| "the picture could not be worked on".to_string())
}

/// What the picture is of — or, with a byte more for every pixel, what is there where that byte
/// is not 0: one byte (1: something was found), then how much of each pixel belongs to it.
#[tauri::command]
pub async fn sticker_find(request: Request<'_>) -> Result<Response, String> {
    let p = picture(request.body(), request.headers())?;
    let found = aside(move || match &p.drawn {
        Some(drawn) => find_within(&p.rgba, p.w, p.h, drawn),
        None => find_subject(&p.rgba, p.w, p.h),
    });
    let found = found.await?.map_err(|e| e.to_string())?;
    let mut out = Vec::with_capacity(found.alpha.len() + 1);
    out.push(u8::from(found.found));
    out.extend_from_slice(&found.alpha);
    Ok(Response::new(out))
}

/// Make a sticker of a finished cut — the picture, its alpha what is kept of it — and put it
/// first in the collection. `outline`: on a white border.
#[tauri::command]
pub async fn sticker_save(
    state: tauri::State<'_, AppState>,
    request: Request<'_>,
) -> Result<StickerView, String> {
    let p = picture(request.body(), request.headers())?;
    let made = aside(move || make_sticker(p.rgba, p.w, p.h, p.outline, MADE_BYTES));
    let made = made.await?.map_err(|e| e.to_string())?;
    let s = state.inner.lock().await;
    let sticker = StickerRef {
        hash: s.keep_sticker(&made.webp)?,
        w: made.w,
        h: made.h,
    };
    if let Err(e) = s.add_my_sticker(sticker.clone()) {
        let _ = s.persist(); // which takes the picture away again
        return Err(e);
    }
    Ok((&sticker).into())
}

/// The collection, in the order it is shown.
#[tauri::command]
pub async fn stickers(state: tauri::State<'_, AppState>) -> Result<Vec<StickerView>, String> {
    let s = state.inner.lock().await;
    Ok(s.my_stickers()?.iter().map(Into::into).collect())
}

/// A sticker's picture, a WebP file. Nothing if it is not on this device (a chat handed to a
/// linked device names its stickers and does not bring them).
#[tauri::command]
pub async fn sticker_image(
    state: tauri::State<'_, AppState>,
    id: String,
) -> Result<Response, String> {
    let picture = state.inner.lock().await.sticker_picture(&id)?;
    Ok(Response::new(picture.read().unwrap_or_default()))
}

/// Put a sticker of a message in the collection.
#[tauri::command]
pub async fn sticker_add(state: tauri::State<'_, AppState>, id: String) -> Result<(), String> {
    let s = state.inner.lock().await;
    let sticker = held(&s, &id)?;
    s.add_my_sticker(sticker)
}

/// A sticker whose picture is on this device.
pub(super) fn held(s: &Session, id: &str) -> Result<StickerRef, String> {
    let mine = s.my_stickers()?.into_iter().find(|m| m.hash == id);
    if let Some(sticker) = mine {
        return Ok(sticker);
    }
    let webp = s.sticker_picture(id)?.read();
    webp.and_then(|webp| crate::stickers::reference_to(&webp))
        .ok_or_else(|| "this sticker's picture is not on this device".into())
}

#[tauri::command]
pub async fn sticker_front(state: tauri::State<'_, AppState>, id: String) -> Result<(), String> {
    state.inner.lock().await.raise_my_sticker(&id)
}

/// Take a sticker out of the collection. Messages that show it go on showing it.
#[tauri::command]
pub async fn sticker_delete(state: tauri::State<'_, AppState>, id: String) -> Result<(), String> {
    state.inner.lock().await.remove_my_sticker(&id)
}

/// Send a sticker to `username`, to a group (`group_id`), or to oneself. As for a text: it is
/// recorded at once, and on its way from then on.
#[tauri::command]
pub async fn send_sticker(
    state: tauri::State<'_, AppState>,
    username: String,
    group_id: Option<String>,
    id: String,
    reply_to: Option<String>,
) -> Result<(), String> {
    send_sticker_inner(&state.inner, username.trim(), group_id, &id, reply_to).await
}

pub(crate) async fn send_sticker_inner(
    inner: &Arc<Mutex<Session>>,
    username: &str,
    group_id: Option<String>,
    id: &str,
    reply_to: Option<String>,
) -> Result<(), String> {
    if group_id.is_none() && username == NOTE_TO_SELF_PEER {
        note(inner, id, reply_to, false).await?;
    } else {
        let draft = cmd::queue::Draft {
            convo: group_id.clone().unwrap_or_default(),
            username: String::new(),
            group: group_id.is_some(),
            body: FALLBACK.into(),
            reply_to,
            attachment: None,
            sticker: Some(id.into()),
            forwarded: false,
        };
        match group_id {
            Some(_) => cmd::groups::send_to_group(inner, draft).await?,
            None => cmd::chat::send_to_contact(inner, username, draft).await?,
        };
    }
    // The last one used comes first. (Sent all the same if that cannot be written down.)
    let _ = inner.lock().await.raise_my_sticker(id);
    Ok(())
}

/// A sticker as a note to oneself: recorded here, and copied to our own other devices.
pub(crate) async fn note(
    inner: &Arc<Mutex<Session>>,
    id: &str,
    reply_to: Option<String>,
    forwarded: bool,
) -> Result<(), String> {
    let mut s = inner.lock().await;
    let sticker = held(&s, id)?;
    let client = s.client.clone().ok_or("not configured")?;
    let webp = s.sticker_picture(&sticker.hash)?.read();
    let picture = webp.map(|webp| client_core::sticker::Sticker {
        w: sticker.w,
        h: sticker.h,
        webp,
    });
    let reply = super::notes::quote(&s, reply_to);
    let msg_id = super::notes::note_msg_id();
    let sent_at = now_secs();
    s.history
        .record_sticker_note(&msg_id, sticker, sent_at, reply.clone());
    if forwarded {
        s.history.set_forwarded(NOTE_TO_SELF_PEER, &msg_id);
    }
    if s.multi_device {
        let sess = &mut *s;
        if let Some(account) = sess.account.as_mut() {
            let copies = client.prepare_note_text_selfsync(
                account,
                &mut sess.history,
                &msg_id,
                FALLBACK,
                sent_at,
                reply,
                forwarded,
                picture,
            );
            if let Ok(copies) = copies.await {
                sess.history.outbox_push(copies, 0);
            }
        }
    }
    s.persist()?;
    drop(s);
    spawn_outbox_drain(inner.clone(), client, 0);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The three ways a webview may hand a picture over say the same, and none of them can say
    /// more than there is.
    #[test]
    fn a_picture_arrives_whichever_way_the_webview_can_send_it() {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        let bytes: Vec<u8> = (0..30).collect(); // 2 x 3 pixels, and a byte more for each
        let mut headers = HeaderMap::new();
        headers.insert("x-width", "2".parse().unwrap());
        headers.insert("x-height", "3".parse().unwrap());
        let list = serde_json::json!(bytes);
        let object = |outline: bool| serde_json::json!({ "w": 2, "h": 3, "outline": outline, "rgba": STANDARD.encode(&bytes) });
        let all = [
            (InvokeBody::Raw(bytes.clone()), &headers),
            (InvokeBody::Json(list), &headers),
            (InvokeBody::Json(object(false)), &HeaderMap::new()),
        ];
        for (body, headers) in &all {
            let p = picture(body, headers).unwrap();
            assert_eq!((p.w, p.h, p.outline), (2, 3, false));
            assert_eq!(
                (&p.rgba[..], &p.drawn.unwrap()[..]),
                (&bytes[..24], &bytes[24..])
            );
        }
        let plain = picture(&InvokeBody::Raw(bytes[..24].to_vec()), &headers).unwrap();
        assert_eq!((plain.rgba.len(), plain.drawn), (24, None));
        assert!(
            picture(&InvokeBody::Json(object(true)), &HeaderMap::new())
                .unwrap()
                .outline
        );
        headers.insert("x-outline", "1".parse().unwrap());
        assert!(
            picture(&InvokeBody::Raw(bytes.clone()), &headers)
                .unwrap()
                .outline
        );

        let bad = |body: InvokeBody, headers: &HeaderMap| picture(&body, headers).is_err();
        assert!(bad(InvokeBody::Raw(bytes[..23].to_vec()), &headers));
        assert!(bad(InvokeBody::Raw(bytes.clone()), &HeaderMap::new()));
        assert!(bad(InvokeBody::Json(serde_json::json!([1, 256])), &headers));
        assert!(bad(
            InvokeBody::Json(serde_json::json!({ "w": 2, "h": 3 })),
            &headers
        ));
        headers.insert("x-width", "4000000000".parse().unwrap());
        assert!(bad(InvokeBody::Raw(bytes), &headers));
    }
}
