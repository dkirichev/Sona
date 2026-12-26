//! Turning a call's own streams on and off: the camera and share buttons, and a capture
//! that stops by itself.
//!
//! A capture can end without anyone pressing anything: the camera cannot be opened (busy in
//! another application, unplugged, refused), the screen capture fails, the shared window is
//! closed. The switch used to stay on regardless — the button lit, the tile saying
//! "starting…" or holding a frozen picture, and on the desktop the engine respawning the
//! failed capture thread at every poll, for as long as the call lasted. Now the switch goes
//! off exactly as the user's own button turns it off ([`switch_camera`], [`switch_screen`]:
//! the share's audio and its chosen applications with it), and the page is told why.

use crate::*;

/// Start/stop the camera track. Capture starts only after this is set (the engine
/// polls the source only while on, and the capture thread releases the device — and
/// the camera LED — shortly after it's turned off). Unlike mute, a track toggle is
/// visible to the relay as a bandwidth change; see the media module's threat notes.
#[tauri::command]
pub async fn call_set_camera(state: tauri::State<'_, AppState>, on: bool) -> Result<(), String> {
    let s = state.inner.lock().await;
    switch_camera(super::group_share::camera_switches(&s)?, on);
    Ok(())
}

/// Which camera a phone shows, and whether there is another to switch to: `{ both, back }`.
/// Never two of them on the desktop, where the camera is chosen in the settings.
#[tauri::command]
pub async fn call_camera_facing() -> Result<serde_json::Value, String> {
    #[cfg(target_os = "android")]
    let (both, back) = android_media::camera_facing()?;
    #[cfg(not(target_os = "android"))]
    let (both, back) = (false, false);
    Ok(serde_json::json!({ "both": both, "back": back }))
}

/// Switch the call's camera, while it is on, to the back one of a phone or the front one. The
/// track stays on throughout: for the others the picture changes and nothing else does.
/// `camera_facing` says when the pictures of the other one arrive, or that it did not open.
#[tauri::command]
pub async fn call_flip_camera(state: tauri::State<'_, AppState>, back: bool) -> Result<(), String> {
    let s = state.inner.lock().await;
    let media = super::group_share::camera_switches(&s)?;
    if !media
        .toggles
        .camera_on
        .load(std::sync::atomic::Ordering::Relaxed)
    {
        return Err("your camera is off".into());
    }
    #[cfg(target_os = "android")]
    android_media::flip_camera(back)?;
    #[cfg(not(target_os = "android"))]
    let _ = back; // one camera at a time there, and none to turn to
    Ok(())
}

/// Start/stop the screen-share track.
///
/// `source` names what to share — `{"kind": "screen"|"window", "id": <platform id>}`
/// from [`screen_sources`]. Absent (and always on Android, where the MediaProjection
/// covers the whole device) means the primary monitor. Set *before* the toggle so the
/// capture thread's first frame is already of the right thing: starting on the primary
/// monitor and switching a frame later would flash whatever is on it to the peer.
#[tauri::command]
pub async fn call_set_screen(
    state: tauri::State<'_, AppState>,
    on: bool,
    source: Option<ScreenSourcePick>,
) -> Result<(), String> {
    let s = state.inner.lock().await;
    // The 1:1 call's switches — or a group call's, with group sharing on.
    let media = super::group_share::share_switches(&s)?;
    // Both ends may share at once. Each direction's Screen track has its own key,
    // sequence, encoder and uplink budget (see `client_core::media`), and the stage
    // shows every stream as a tile the viewer picks from — so whether the peer is
    // sharing has no say in whether we may. (There used to be a refusal here.)
    if on {
        let target = match source {
            Some(p) if p.kind == "screen" => media_shell::ScreenTarget::Screen(p.id),
            Some(p) if p.kind == "window" => media_shell::ScreenTarget::Window(p.id),
            _ => media_shell::ScreenTarget::Primary,
        };
        #[cfg(not(target_os = "android"))]
        media_shell::claim_source(target)?;
        media_shell::set_screen_target(target);
    }
    switch_screen(media, on);
    Ok(())
}

/// Have the user choose what to share in the desktop's own dialog — Wayland, where only
/// the desktop can list screens and windows (`screen_sources` says when that is so). The
/// answer is one source, with a preview, for [`call_set_screen`]; `null` when they closed
/// the dialog. Nothing is sent to anybody yet, but the desktop counts it as shared from
/// here on, so whatever ends the question must let go of it: [`screen_pick_cancel`], or
/// the call ending.
#[tauri::command]
pub async fn screen_pick(
    state: tauri::State<'_, AppState>,
) -> Result<Option<serde_json::Value>, String> {
    #[cfg(target_os = "linux")]
    {
        super::group_share::share_switches(&*state.inner.lock().await)?;
        let granted = media_shell::wayland::pick().await?;
        if super::group_share::share_switches(&*state.inner.lock().await).is_err() {
            media_shell::share_not_started(); // the call ended meanwhile
            return Ok(None);
        }
        Ok(granted.map(|g| serde_json::json!(g)))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = state;
        Err("this desktop has no share dialog of its own".into())
    }
}

/// The share dialog closed without sharing: the desktop's own dialog, if it is still up,
/// closes too, and what was chosen in it is let go of. A running share is not touched.
#[tauri::command]
pub fn screen_pick_cancel() {
    #[cfg(not(target_os = "android"))]
    media_shell::share_not_started();
}

/// What the camera button does to a call's switches.
pub(crate) fn switch_camera(media: &crate::call::switches::CallMedia, on: bool) {
    let was_on = media
        .toggles
        .camera_on
        .swap(on, std::sync::atomic::Ordering::Relaxed);
    if on && !was_on {
        let on = media.toggles.camera_on.clone();
        let still = move || on.load(std::sync::atomic::Ordering::Relaxed);
        super::sounds::ours_on(client_core::media::Track::Camera, still);
    }
    #[cfg(target_os = "android")]
    android_media::set_camera_capture(on);
}

/// What the share button does to a call's switches (starting a share also points the
/// capture at its source first; see [`call_set_screen`]).
pub(crate) fn switch_screen(media: &crate::call::switches::CallMedia, on: bool) {
    let was_on = media
        .toggles
        .screen_on
        .swap(on, std::sync::atomic::Ordering::Relaxed);
    // (Not when another screen or window is picked for a share that runs.)
    if on && !was_on {
        let on = media.toggles.screen_on.clone();
        let still = move || on.load(std::sync::atomic::Ordering::Relaxed);
        super::sounds::ours_on(client_core::media::Track::Screen, still);
    }
    // The UI applies its share-system-audio preference via `call_set_screen_audio`
    // right after enabling the share; here only the stop side is owned — sharing
    // system audio without a screen share is not a thing.
    if !on {
        media
            .toggles
            .screen_audio_on
            .store(false, std::sync::atomic::Ordering::Relaxed);
        // And nothing stays ticked for the next share to start sending unasked, nor a
        // desktop's grant held for a share that is over. (Not from the unit tests: both
        // are process-wide state another test drives.)
        #[cfg(not(target_os = "android"))]
        if !cfg!(test) {
            media_shell::appaudio::stopped();
            media_shell::share_over();
        }
    }
    #[cfg(target_os = "android")]
    {
        // Reset the bridge's audio intent with the projection so a stale "wanted"
        // can't attach AudioPlaybackCapture to the next share uninvited.
        if !on {
            android_media::set_screen_audio_capture(false);
        }
        android_media::set_screen_capture(on);
    }
}

/// Which of our own captures stopped by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Lost {
    Camera,
    Screen,
}

/// A capture of ours stopped by itself, for `reason` (`"failed"`, `"declined"`; `None` for
/// a shared window that was closed, which the page words on its own). Its switch on the
/// call in progress goes off as the user's button would turn it off, and the page is told
/// (`camera_lost` / `share_lost`), so neither claims any longer that it is on.
///
/// Called from capture threads: the session is taken on the engine's runtime.
pub(crate) fn capture_lost(what: Lost, reason: Option<&'static str>) {
    eng().spawn(async move {
        let event = lose_capture(&*eng().session.lock().await, what, reason);
        eng().emit("call", event);
    });
}

/// The switch-off itself, and the event that says so.
fn lose_capture(s: &Session, what: Lost, reason: Option<&str>) -> serde_json::Value {
    // With no call in progress (it ended while the capture was failing) there is no
    // switch left to turn off; the page is told all the same, and finds nothing on.
    if let Some(media) = super::group_share::capture_switches(s) {
        match what {
            Lost::Camera => switch_camera(media, false),
            Lost::Screen => switch_screen(media, false),
        }
    }
    let kind = match what {
        Lost::Camera => "camera_lost",
        Lost::Screen => "share_lost",
    };
    match reason {
        Some(reason) => serde_json::json!({ "kind": kind, "reason": reason }),
        None => serde_json::json!({ "kind": kind }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::call::system::tests::a_call;
    use std::sync::atomic::Ordering::Relaxed;

    #[test]
    fn a_capture_that_stops_by_itself_turns_its_switch_off_and_says_so() {
        let mut s = Session::default();
        let call = a_call("ring", "room");
        let t = call.media.toggles.clone();
        t.camera_on.store(true, Relaxed);
        t.screen_on.store(true, Relaxed);
        t.screen_audio_on.store(true, Relaxed);
        s.call = Some(call);
        // The camera could not be opened: the camera is off, the share untouched.
        let ev = lose_capture(&s, Lost::Camera, Some("failed"));
        assert_eq!(
            ev,
            serde_json::json!({ "kind": "camera_lost", "reason": "failed" })
        );
        assert!(!t.camera_on.load(Relaxed));
        assert!(t.screen_on.load(Relaxed));
        // The screen capture failed: the share is off, and its audio with it — as the
        // share button turns them off.
        let ev = lose_capture(&s, Lost::Screen, Some("failed"));
        assert_eq!(
            ev,
            serde_json::json!({ "kind": "share_lost", "reason": "failed" })
        );
        assert!(!t.screen_on.load(Relaxed) && !t.screen_audio_on.load(Relaxed));
        // The shared window was closed: the event the page has always had.
        t.screen_on.store(true, Relaxed);
        let ev = lose_capture(&s, Lost::Screen, None);
        assert_eq!(ev, serde_json::json!({ "kind": "share_lost" }));
        assert!(!t.screen_on.load(Relaxed));
        // While the call reconnects, the same switches.
        let call = s.call.take().unwrap();
        s.reconnect = Some(PendingReconnect::of(&call));
        t.camera_on.store(true, Relaxed);
        lose_capture(&s, Lost::Camera, Some("failed"));
        assert!(!t.camera_on.load(Relaxed));
        // No call at all: nothing to turn off, and the page told anyway.
        let ev = lose_capture(&Session::default(), Lost::Camera, Some("failed"));
        assert_eq!(ev["kind"], "camera_lost");
    }
}
