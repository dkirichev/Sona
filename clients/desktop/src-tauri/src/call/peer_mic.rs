//! Who else in the call is muted: what the peers' own voice frames say of their microphones
//! (`client_core::call::CallKeys::say_mic`), kept for the page.
//!
//! The page reads it two ways that always agree: `call_status` (`peer_muted`, for a page
//! that was not there) and a `peer_muted` event at every change. What is not known is not
//! there — a peer whose version does not say, or that has not been heard yet, is neither
//! muted nor unmuted — and a change to "not known" is said like any other, so the page never
//! has to forget anything by itself.
//!
//! Kept with the call's switches ([`super::switches::CallMedia`]), so a 1:1 call that drops
//! goes on showing what it last knew while it reconnects; the resumed session's first voice
//! frame replaces it. A group member's goes with their leg and is said again by the next.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::state::Session;

/// What the call's peers say of their microphones. One per call, shared by its holders.
#[derive(Clone, Default)]
pub(crate) struct PeerMics(Arc<Mutex<Known>>);

#[derive(Default)]
struct Known {
    /// A 1:1 call's peer.
    one: Option<bool>,
    /// A group call's member devices, by device key: only those that say.
    devices: HashMap<String, bool>,
    /// What the page was last told of each member, by username.
    told: HashMap<String, bool>,
}

impl PeerMics {
    fn lock(&self) -> MutexGuard<'_, Known> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    // ── 1:1 ──

    /// The 1:1 call that a session joining `call_id` resumes: its own (a new call starts
    /// with nothing known).
    pub(crate) fn of_resume(s: &Session, call_id: &str) -> PeerMics {
        s.resuming
            .as_ref()
            .filter(|r| r.call_id == call_id)
            .map(|r| r.rc.media.mics.clone())
            .unwrap_or_default()
    }

    /// The 1:1 peer is muted, or not; `None`: not known.
    pub(crate) fn one(&self) -> Option<bool> {
        self.lock().one
    }

    /// The 1:1 peer's word (`MediaEvent::PeerMic`: a session's first, and every change):
    /// the page's event. The first is told even when it is nothing new here — a page that was
    /// left with something from the call before is put right by it.
    pub(crate) fn heard_one(&self, muted: Option<bool>) -> serde_json::Value {
        let was = std::mem::replace(&mut self.lock().one, muted);
        super::sounds::mic(was, muted);
        serde_json::json!({ "kind": "peer_muted", "muted": muted })
    }

    // ── Group: `connected` is the call's device key → username map ──

    /// A member device's word (`GroupMediaEvent::PeerMic`), or its leg's end (`None`): the
    /// page's event, if that changes what is known of the member.
    pub(crate) fn heard(
        &self,
        connected: &HashMap<String, String>,
        peer_key: &str,
        username: &str,
        muted: Option<bool>,
    ) -> Option<serde_json::Value> {
        {
            let mut known = self.lock();
            match muted {
                Some(muted) => known.devices.insert(peer_key.to_string(), muted),
                None => known.devices.remove(peer_key),
            };
        }
        self.changed(connected, username)
    }

    /// The page's event if what is known of `username` is not what it was last told (a
    /// device of theirs came or went).
    pub(crate) fn changed(
        &self,
        connected: &HashMap<String, String>,
        username: &str,
    ) -> Option<serde_json::Value> {
        let mut known = self.lock();
        let now = known.member(connected, username);
        let was = match now {
            Some(muted) => known.told.insert(username.to_string(), muted),
            None => known.told.remove(username),
        };
        super::sounds::mic(was, now);
        (was != now).then(
            || serde_json::json!({ "kind": "peer_muted", "username": username, "muted": now }),
        )
    }

    /// `call_status`: `{username: muted}` for the members in the call who say.
    pub(crate) fn members(&self, connected: &HashMap<String, String>) -> BTreeMap<String, bool> {
        let known = self.lock();
        connected
            .values()
            .filter_map(|name| Some((name.clone(), known.member(connected, name)?)))
            .collect()
    }
}

impl Known {
    /// Whether a member is muted. One heard on two devices at once — the call moving from
    /// one to the other — is muted when both are, and not when either is not.
    fn member(&self, connected: &HashMap<String, String>, username: &str) -> Option<bool> {
        let mut muted = None;
        let mut unknown = false;
        for (key, _) in connected.iter().filter(|(_, name)| *name == username) {
            match self.devices.get(key) {
                Some(false) => return Some(false),
                Some(true) => muted = Some(true),
                None => unknown = true,
            }
        }
        muted.filter(|_| !unknown)
    }
}

#[cfg(test)]
mod tests;
