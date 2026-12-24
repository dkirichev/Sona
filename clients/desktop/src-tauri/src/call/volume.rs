//! Per-listener volume: how loud *this* device plays somebody's voice, and the shared
//! audio that comes with a screen share.
//!
//! All of it is local. Nothing here touches the wire, so the other side cannot tell they
//! have been turned down or muted — which is the point. A person whose microphone is
//! quiet, or whose desktop audio is drowning the conversation, is fixed at the listening
//! end without a negotiation.
//!
//! Two controls with deliberately different lifetimes:
//!
//! * **Voice gain is remembered per contact.** A voice that is too quiet is a property
//!   of someone's microphone and room, not of one call, so it lives in the encrypted
//!   history next to the other local contact preferences ([`ContactPin::voice_gain`])
//!   and applies to every future call with them — group calls included.
//!   A member of a group who is nobody's contact here has nowhere to keep one: their level
//!   is held in memory, for as long as the app runs.
//! * **Everything else is per-call.** Mute, and the shared-audio level, reset when the
//!   call ends. A share is a thing that happens *during* a call; a level left over from
//!   the last one would be a surprise the next time somebody shares.
//!
//! Mute is kept separate from the level rather than being "level 0", so that un-muting
//! returns to wherever the slider was rather than to the default.
//!
//! [`ContactPin::voice_gain`]: client_core::history::ContactPin::voice_gain

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use client_core::call::GAIN_MAX;
use serde::Serialize;
use tauri::State;

use crate::state::AppState;

/// Contacts this listener has muted, by username. In memory only: mute is per-call.
static MUTED: Mutex<Option<HashSet<String>>> = Mutex::new(None);

fn muted_set<T>(f: impl FnOnce(&mut HashSet<String>) -> T) -> T {
    let mut g = match MUTED.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    f(g.get_or_insert_with(HashSet::default))
}

pub(crate) fn is_muted(username: &str) -> bool {
    muted_set(|m| m.contains(username))
}

/// Levels of people who are not contacts, by username (see the module docs).
static STRANGERS: Mutex<Option<HashMap<String, u32>>> = Mutex::new(None);

fn strangers<T>(f: impl FnOnce(&mut HashMap<String, u32>) -> T) -> T {
    let mut g = match STRANGERS.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    f(g.get_or_insert_with(HashMap::default))
}

/// The level this device plays `username` at — the slider's, mute or not: their contact's
/// remembered one, else what was set for them since the app started.
pub(crate) fn level(history: &client_core::History, username: &str) -> u32 {
    // (A contact who changed their username while this call runs keeps their level.)
    let row = history.contact_called(username);
    if history.pinned_contact_key(&row).is_some() {
        return history.voice_gain(&row);
    }
    strangers(|s| s.get(username).copied()).unwrap_or(client_core::call::GAIN_UNITY)
}

/// The gain a call's engine starts `username`'s voice at: their level, or nothing at all
/// while they are muted for this call — a member who drops and comes back, or comes back on
/// another device, comes back as this listener left them.
pub(crate) fn starting_gain(history: &client_core::History, username: &str) -> u32 {
    effective(level(history, username), username)
}

/// Forget every per-call volume control. Called when a call ends, from both the 1:1 and
/// the group path — the saved per-contact levels are untouched.
pub(crate) fn reset_for_new_call() {
    muted_set(|m| m.clear());
    crate::audio::reset_share_audio();
}

/// What the UI needs to draw one person's volume row.
#[derive(Serialize)]
pub struct VoiceVolume {
    /// Saved level in percent — what the slider shows, unaffected by mute.
    pub gain: u32,
    pub muted: bool,
    /// The top of the slider, so the UI never has to hardcode it.
    pub max: u32,
    /// The level is remembered for the next call with them (they are a contact).
    pub saved: bool,
}

/// The same, for the peer's shared system audio.
#[derive(Serialize)]
pub struct ShareVolume {
    pub gain: u32,
    pub muted: bool,
    pub max: u32,
}

/// The gain the engines should actually be applying to this contact right now.
fn effective(gain: u32, username: &str) -> u32 {
    if is_muted(username) {
        0
    } else {
        gain
    }
}

/// Push a contact's effective gain into whichever call engine is live.
///
/// Both are handled because a saved level has to mean the same thing in a 1:1 call and
/// in a group call — "remembered for future calls with this person" would be a lie if it
/// only worked in one of them.
async fn push_to_engine(state: &State<'_, AppState>, username: &str, effective: u32) {
    push_gain(&*state.inner.lock().await, username, effective);
}

/// [`push_to_engine`]'s work, under the session lock.
fn push_gain(s: &crate::state::Session, username: &str, effective: u32) {
    // The 1:1 call, reconnecting included: a resumed session keeps the gain its toggles
    // already hold, so a change made while it drops and comes back is still a change.
    if let Some((peer, media)) = crate::live_call(s) {
        if peer == username {
            media
                .toggles
                .voice_gain
                .store(effective, std::sync::atomic::Ordering::Relaxed);
        }
    }
    if let Some(g) = s.group_call.as_ref() {
        for key in member_leg_keys(s, g, username) {
            g.gains.set(&key, effective);
        }
    }
}

/// Every key a member's leg in this group call can be known by. The group engine keys a
/// leg by the identity key of the **device** on it (a leg exists before its username has
/// been resolved out of history), and only the device that won its account's answer joins
/// — so a member who answered on a linked device is in the call under that device's key,
/// not their account's. Setting the account's key alone (as this did) left such a member
/// at their old level, and audible after being muted for the call.
///
/// The account's pinned key, every device of their verified roster (a leg not up yet, or
/// re-joined from another device), and any connected leg named after them.
fn member_leg_keys(
    s: &crate::state::Session,
    g: &crate::state::GroupCallCtl,
    username: &str,
) -> HashSet<String> {
    let mut keys: HashSet<String> = s
        .history
        .pinned_contact_key(username)
        .map(str::to_string)
        .into_iter()
        .collect();
    if let Some(roster) = s.history.pinned_roster(username) {
        keys.extend(roster.devices.iter().map(|d| d.identity_key.clone()));
    }
    let connected = g.connected.lock().unwrap_or_else(|p| p.into_inner());
    keys.extend(
        connected
            .iter()
            .filter(|(_, name)| name.as_str() == username)
            .map(|(key, _)| key.clone()),
    );
    keys
}

/// This contact's saved voice level, and whether they are muted for this call.
#[tauri::command]
pub async fn call_voice_volume(
    state: State<'_, AppState>,
    username: String,
) -> Result<VoiceVolume, String> {
    let s = state.inner.lock().await;
    Ok(VoiceVolume {
        gain: level(&s.history, &username),
        muted: is_muted(&username),
        max: GAIN_MAX,
        saved: s
            .history
            .pinned_contact_key(&s.history.contact_called(&username))
            .is_some(),
    })
}

/// Set — and remember — how loud to play this contact.
#[tauri::command]
pub async fn call_set_voice_gain(
    state: State<'_, AppState>,
    username: String,
    percent: u32,
) -> Result<(), String> {
    let percent = percent.min(GAIN_MAX);
    {
        let mut s = state.inner.lock().await;
        // A volume for someone who is not a pinned contact has nowhere durable to live.
        // It is still theirs until the app closes — refusing to turn a stranger down would
        // be worse than forgetting it — but say so rather than pretending.
        let row = s.history.contact_called(&username);
        if s.history.set_voice_gain(&row, percent) {
            s.persist()?;
        } else {
            strangers(|s| s.insert(username.clone(), percent));
            crate::diag!(
                "[call] voice level for {username} is kept until the app closes \
                 (not a saved contact, so there is nowhere to remember it)"
            );
        }
    }
    push_to_engine(&state, &username, effective(percent, &username)).await;
    Ok(())
}

/// Mute or un-mute this contact for the rest of the call. Not remembered.
#[tauri::command]
pub async fn call_set_voice_muted(
    state: State<'_, AppState>,
    username: String,
    muted: bool,
) -> Result<(), String> {
    muted_set(|m| {
        if muted {
            m.insert(username.clone());
        } else {
            m.remove(&username);
        }
    });
    let gain = level(&state.inner.lock().await.history, &username);
    push_to_engine(&state, &username, effective(gain, &username)).await;
    Ok(())
}

/// The stage whose sharers' levels a share-volume command naming `username` reaches: a
/// group call's running the media engine. Without a name — a 1:1 call's page, which never
/// sends one — or with no such call, the one level of a 1:1 call, as always.
fn sharer_stage(
    username: Option<String>,
) -> Option<(crate::call::group_stage::GroupStage, String)> {
    let username = username?;
    crate::call::group_stage::live().map(|stage| (stage, username))
}

/// The peer's shared-audio level for this call — or, in a group call, `username`'s (each
/// sharer has their own, per call; see `call::group_stage`).
#[tauri::command]
pub fn call_share_volume(username: Option<String>) -> ShareVolume {
    use std::sync::atomic::Ordering;
    if let Some((stage, username)) = sharer_stage(username) {
        let (gain, muted) = stage.share_volume(&username);
        return ShareVolume {
            gain,
            muted,
            max: GAIN_MAX,
        };
    }
    ShareVolume {
        gain: crate::audio::SHARE_AUDIO_GAIN.load(Ordering::Relaxed),
        muted: crate::audio::SHARE_AUDIO_MUTED.load(Ordering::Relaxed),
        max: GAIN_MAX,
    }
}

/// Set the shared-audio level (in a group call, `username`'s). Per-call: it resets with the
/// call.
#[tauri::command]
pub fn call_set_share_gain(percent: u32, username: Option<String>) {
    let percent = percent.min(GAIN_MAX);
    match sharer_stage(username) {
        Some((stage, username)) => stage.set_share_gain(&username, percent),
        None => crate::audio::SHARE_AUDIO_GAIN.store(percent, std::sync::atomic::Ordering::Relaxed),
    }
}

/// Mute or un-mute the peer's shared audio (in a group call, `username`'s) without losing
/// the slider position.
#[tauri::command]
pub fn call_set_share_muted(muted: bool, username: Option<String>) {
    match sharer_stage(username) {
        Some((stage, username)) => stage.set_share_muted(&username, muted),
        None => crate::audio::SHARE_AUDIO_MUTED.store(muted, std::sync::atomic::Ordering::Relaxed),
    }
}

/// How deep the peer's shared audio is buffered before it is played, in milliseconds
/// (`0` = automatic), and the depths on offer.
///
/// The listener's own setting, about their own connection: a deeper buffer rides out a
/// worse link at the cost of the shared sound arriving that much later. It does not
/// touch the peer's voice, which keeps its own short buffer whatever this is set to.
/// Unlike the volume it is not per-call — a bad connection is still bad on the next
/// call — so the UI persists it and re-applies it when a call connects.
#[derive(Serialize)]
pub struct ShareBuffer {
    pub ms: u32,
    pub choices: [u32; 4],
}

#[tauri::command]
pub fn call_share_buffer() -> ShareBuffer {
    ShareBuffer {
        ms: crate::audio::SHARE_BUFFER_MS.load(std::sync::atomic::Ordering::Relaxed),
        choices: crate::audio::SHARE_BUFFER_CHOICES,
    }
}

/// Set the shared-audio buffer depth. Applies to a share already playing at once.
/// Returns the depth actually set (a value not on offer is moved to the nearest).
#[tauri::command]
pub fn call_set_share_buffer(ms: u32) -> u32 {
    crate::audio::set_share_buffer(ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The mutes are the process's: the tests that set or clear them take turns.
    static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    /// Mute and level are independent: un-muting has to come back to the slider, not to
    /// the default, or every mute silently throws the setting away.
    #[test]
    fn muting_does_not_disturb_the_saved_level() {
        let _one = ONE.blocking_lock();
        muted_set(|m| m.clear());
        assert_eq!(effective(140, "bob"), 140);
        muted_set(|m| {
            m.insert("bob".into());
        });
        assert_eq!(effective(140, "bob"), 0, "muted plays nothing");
        assert_eq!(effective(140, "carol"), 140, "and only for that person");
        muted_set(|m| {
            m.remove("bob");
        });
        assert_eq!(effective(140, "bob"), 140, "un-mute returns to the slider");
    }

    /// A member in a group call on a linked device: their leg is keyed by that device's
    /// identity key, not their account's. A level set (or a mute) mid-call has to reach it.
    #[test]
    fn a_volume_change_reaches_a_member_on_a_linked_device() {
        let mut s = crate::state::Session::default();
        s.history.pin_contact("carol", "carol-phone", true);
        s.history
            .pin_roster(
                "carol",
                1,
                1,
                "carol-phone",
                [
                    ("0", "carol-phone"),
                    ("c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0", "carol-desktop"),
                ]
                .map(|(device_id, key)| client_core::history::RosterDevice {
                    device_id: device_id.into(),
                    identity_key: key.into(),
                    signing_key: String::new(),
                })
                .to_vec(),
            )
            .unwrap();
        let call = crate::call::system::switches_tests::a_group_call(
            "ring",
            crate::call::switches::CallMedia::inert(),
        );
        // Carol answered on her desktop: that is the leg in the call.
        call.connected
            .lock()
            .unwrap()
            .insert("carol-desktop".into(), "carol".into());
        s.group_call = Some(call);
        push_gain(&s, "carol", 40);
        let gains = &s.group_call.as_ref().unwrap().gains;
        assert_eq!(
            gains.get("carol-desktop"),
            40,
            "the leg in the call kept its level"
        );
        push_gain(&s, "carol", 0); // muted for this call
        assert_eq!(gains.get("carol-desktop"), 0, "muted, and still heard");
    }

    /// A member who drops and comes back — on the same device or another — comes back as this
    /// listener left them: silenced for the call, or at their level. (The engine starts every
    /// device it has not heard before as sent, and only a level other than 100 % used to be
    /// put on it: a member muted here came back heard.)
    #[tokio::test]
    async fn a_member_silenced_here_comes_back_silenced() {
        use crate::call::group_media_tests::settle;
        use crate::call::group_test_mesh::{CAROL, DAVE};
        use client_core::groupcall::GroupCallEvent::{PeerConnected, PeerLeft};
        let _one = ONE.lock().await;
        muted_set(|m| m.clear());
        let (dev, events) =
            crate::call::group_pump_tests::voice_call(true, std::time::Duration::from_secs(60))
                .await;
        let gains = {
            let mut s = dev.inner.lock().await;
            assert!(s.history.set_voice_gain("dave", 40));
            s.group_call.as_ref().unwrap().gains.clone()
        };
        let connected = |key: &str| {
            events
                .send(PeerConnected {
                    peer_key: key.into(),
                })
                .unwrap()
        };
        connected(CAROL);
        connected(DAVE);
        settle().await;
        assert_eq!((gains.get(CAROL), gains.get(DAVE)), (100, 40));
        muted_set(|m| m.insert("carol".into()));
        push_gain(&*dev.inner.lock().await, "carol", 0);
        assert_eq!(gains.get(CAROL), 0);
        // Whatever the map holds for her device by then, her return puts it right.
        events
            .send(PeerLeft {
                peer_key: CAROL.into(),
            })
            .unwrap();
        gains.set(CAROL, 100);
        connected(CAROL);
        settle().await;
        assert_eq!(gains.get(CAROL), 0, "back, and heard");
        muted_set(|m| m.clear());
        connected(CAROL);
        settle().await;
        assert_eq!(gains.get(CAROL), 100);
    }

    /// Somebody who is not a contact can be turned down too: for as long as the app runs.
    #[test]
    fn a_stranger_s_level_holds_without_a_contact_to_keep_it() {
        let history = client_core::History::default();
        assert_eq!(level(&history, "a-stranger"), 100);
        strangers(|s| s.insert("a-stranger".into(), 30));
        assert_eq!(starting_gain(&history, "a-stranger"), 30);
        {
            let _one = ONE.blocking_lock();
            reset_for_new_call();
        }
        assert_eq!(level(&history, "a-stranger"), 30);
        assert_eq!(level(&history, "another"), 100);
    }

    /// Ending a call clears mute but must not touch anything saved.
    #[test]
    fn a_new_call_starts_unmuted_with_share_audio_back_at_the_default() {
        let _one = ONE.blocking_lock();
        muted_set(|m| {
            m.insert("dave".into());
        });
        crate::audio::SHARE_AUDIO_GAIN.store(93, std::sync::atomic::Ordering::Relaxed);
        crate::audio::SHARE_AUDIO_MUTED.store(true, std::sync::atomic::Ordering::Relaxed);

        reset_for_new_call();

        assert!(!is_muted("dave"));
        assert_eq!(
            crate::audio::share_audio_gain(),
            crate::audio::SHARE_AUDIO_DEFAULT
        );
    }
}
