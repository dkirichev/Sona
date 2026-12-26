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
use crate::history::RunningCallStarter;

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
    /// A group's: the device that started the call. While it rings on, the next process gets into
    /// the call by asking for a room there, as one does that left it. (Not in a store written
    /// before it was kept: then that call can only be missed.)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starter: Option<RunningCallStarter>,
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
            && self.starter.as_ref().is_none_or(|by| {
                [
                    &by.username,
                    &by.identity_key,
                    &by.device_id,
                    &by.reply_to_mailbox,
                ]
                .iter()
                .all(|field| field.len() <= MAX_FIELD)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::callstate::random_call_id;
    use crate::callstore::CallStore;

    /// As 0.1.75 writes one.
    const BEFORE: &str = concat!(
        r#"{"call_instance_id":"00112233445566778899aabbccddeeff","#,
        r#""offer_id":"ffeeddccbbaa99887766554433221100","#,
        r#""ring_handle":"0123456789abcdef0123456789abcdef","convo":"group:1","group":true,"#,
        r#""from":"bob","name":"Friends","rang_at":1000,"ring_expires_at":1045}"#
    );

    #[test]
    fn a_group_ring_kept_without_its_starter_opens_and_is_written_as_it_was() {
        let ring: KeptRing = serde_json::from_str(BEFORE).unwrap();
        assert!(ring.well_formed() && ring.starter.is_none());
        assert_eq!(serde_json::to_string(&ring).unwrap(), BEFORE);
    }

    #[test]
    fn the_starter_of_a_kept_group_ring_reads_back() {
        let starter = RunningCallStarter {
            username: "bob".into(),
            identity_key: "bob-key".into(),
            device_id: "1".into(),
            reply_to_mailbox: "ab".repeat(16),
        };
        let mut ring: KeptRing = serde_json::from_str(BEFORE).unwrap();
        ring.starter = Some(starter);
        let read: KeptRing = serde_json::from_str(&serde_json::to_string(&ring).unwrap()).unwrap();
        assert!(read.well_formed());
        assert_eq!(read, ring);
        ring.starter.as_mut().unwrap().username = "b".repeat(MAX_FIELD + 1);
        assert!(!ring.well_formed());
    }

    /// The call that was placed is in the file while it is nobody's yet, is nothing to a build that
    /// does not know of it, and never costs the store.
    #[test]
    fn a_placed_call_is_kept_beside_the_rings() {
        let key = [3; 32];
        let empty = CallStore::new("account-hash", &"a".repeat(32));
        let mut store = empty.clone();
        store.placed = Some(KeptRing {
            call_instance_id: random_call_id(),
            offer_id: random_call_id(),
            ring_handle: random_call_id(),
            convo: "bob's key".into(),
            group: false,
            from: "bob".into(),
            name: "bob".into(),
            rang_at: 1_000,
            ring_expires_at: 1_045,
            starter: None,
        });
        let blob = store.seal_with(None, &key);
        assert_eq!(CallStore::open(&key, &blob).unwrap(), store);
        // Without one the file is what an older build writes, and that opens here.
        let json = serde_json::to_value(&empty).unwrap();
        assert!(json.get("placed").is_none());
        assert_eq!(serde_json::from_value::<CallStore>(json).unwrap(), empty);
        store.placed.as_mut().unwrap().name = "x".repeat(MAX_FIELD + 1);
        let read = CallStore::open(&key, &store.seal_with(None, &key));
        assert_eq!(read.unwrap(), empty);
    }
}
