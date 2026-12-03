//! Which audio a screen share carries: the commands behind the "share system audio"
//! switch and the list of apps to share sound from instead.
//!
//! The decisions live in [`media_shell::appaudio`]; these are the webview's way in.

use crate::*;

/// Toggle system-audio alongside an active screen share. No-ops (returns an error the
/// UI shows) when this platform has no loopback/monitor source.
#[tauri::command]
pub async fn call_set_screen_audio(
    state: tauri::State<'_, AppState>,
    on: bool,
) -> Result<(), String> {
    let s = state.inner.lock().await;
    let call = s.call.as_ref().ok_or("no active call")?;
    if on && !media_shell::screen_audio_available() {
        return Err("system audio capture is not available on this platform".into());
    }
    // Desktop: the audio track follows the selection as a whole — system audio, or
    // whichever applications are ticked — so switching system audio off with an
    // application ticked keeps the track up and changes what is on it.
    #[cfg(not(target_os = "android"))]
    {
        let _ = call;
        media_shell::appaudio::set_system(on);
    }
    #[cfg(target_os = "android")]
    {
        call.toggles
            .screen_audio_on
            .store(on, std::sync::atomic::Ordering::Relaxed);
        android_media::set_screen_audio_capture(on);
    }
    Ok(())
}

/// The applications whose audio can be shared on their own, and which are ticked.
///
/// Meaningful while "share system audio" is off: then the share carries exactly the
/// ticked applications and nothing else. `supported: false` comes with the reason, for
/// the UI to show in place of the list.
#[tauri::command]
pub async fn call_share_apps() -> Result<media_shell::ShareApps, String> {
    #[cfg(target_os = "android")]
    {
        Ok(media_shell::ShareApps {
            supported: false,
            reason: Some("Sharing a single app's audio is not available on Android.".into()),
            apps: Vec::new(),
        })
    }
    // Asking the sound server is a blocking exchange with a timeout on it.
    #[cfg(not(target_os = "android"))]
    eng()
        .spawn_blocking(media_shell::appaudio::list)
        .await
        .map_err(|e| e.to_string())
}

/// Tick exactly these applications. Takes effect at once, mid-share included: a newly
/// ticked application is being sent within a frame or two of this returning.
#[tauri::command]
pub async fn call_set_share_apps(
    state: tauri::State<'_, AppState>,
    ids: Vec<String>,
) -> Result<media_shell::ShareApps, String> {
    {
        let s = state.inner.lock().await;
        let call = s.call.as_ref().ok_or("no active call")?;
        // An app's sound rides a screen share; on its own it is not a thing, and a
        // tick must not be able to start sending audio with no share on screen.
        if !call
            .toggles
            .screen_on
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return Err("Start sharing your screen first".into());
        }
    }
    #[cfg(target_os = "android")]
    {
        let _ = ids;
        Err("Sharing a single app's audio is not available on Android.".into())
    }
    #[cfg(not(target_os = "android"))]
    eng()
        .spawn_blocking(move || media_shell::appaudio::set_apps(ids))
        .await
        .map_err(|e| e.to_string())?
}
