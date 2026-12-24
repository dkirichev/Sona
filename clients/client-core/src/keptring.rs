//! A ring that was up when the process ended, kept for the next one.
//!
//! What makes a ring answerable — the offer, its room and key — lives in the memory of the
//! process it reached, and goes with it: Android ends the process with the app's screen (a
//! swipe out of recents), or for memory. The next process can not ring for that call again,
//! but it can still say that somebody called. This is what it needs for that: who, and until
//! when the call may yet be answered on another device, or be given up. No room and no key.
//!
//! It is part of the sealed [`CallStore`](crate::callstore::CallStore), which is written
//! whenever a ring starts or ends.

use serde::{Deserialize, Serialize};

use crate::callstate::valid_call_id;

/// Most kept at once: one is up at a time, and each is settled within a minute of the unlock.
pub const MAX_KEPT_RINGS: usize = 8;
/// Longest name or key kept, in bytes: a ring with a longer one is not.
pub const MAX_FIELD: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeptRing {
    pub call_instance_id: String,
    pub offer_id: String,
    /// What its notification was posted under.
    pub ring_handle: String,
    /// Whose conversation: the calling device's identity key, or the group's id.
    pub convo: String,
    pub group: bool,
    /// Who rang.
    pub from: String,
    /// The name the ring was shown under: the caller's, or the group's.
    pub name: String,
    /// When it began to ring here, and when the ring runs out (this device's clock).
    pub rang_at: u64,
    pub ring_expires_at: u64,
}

impl KeptRing {
    pub(crate) fn well_formed(&self) -> bool {
        valid_call_id(&self.call_instance_id)
            && valid_call_id(&self.offer_id)
            && valid_call_id(&self.ring_handle)
            && !self.convo.is_empty()
            && [&self.convo, &self.from, &self.name]
                .iter()
                .all(|field| field.len() <= MAX_FIELD)
    }
}
