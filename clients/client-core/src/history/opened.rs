//! Messages this device opened lately, kept with the history.
//!
//! A sealed message opens once: its keys are spent by the opening. A second copy of one is a
//! repeat — the relay hands a message out again until it hears that it was taken, and a kill,
//! or a socket that dies, can come between; a sender whose post got no answer makes it again,
//! after the first was taken and forgotten. That copy fails to open just like a message from a
//! desynced session, and must not be taken for one: the session is fine, and resetting it would
//! break it.
//!
//! Written in the same write as the ratchet that did the opening and what it opened, so a
//! message is known here exactly when it can no longer be opened again.

use base64::{engine::general_purpose::STANDARD_NO_PAD, Engine as _};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;

use super::*;

/// How many are remembered (oldest forgotten first). Repeats arrive within seconds to minutes
/// of the first copy; a late one of a message is known by the message itself, in its thread.
const KEPT: usize = 1024;

/// The latest messages opened, by a tag of their ids (an id is its sender's to choose, and may
/// be of any length).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub(super) struct Opened(VecDeque<u64>);

fn tag(id: &str) -> u64 {
    let hash = Sha256::digest(id.as_bytes());
    u64::from_le_bytes(hash[..8].try_into().expect("eight bytes"))
}

impl Opened {
    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl From<Opened> for String {
    fn from(o: Opened) -> Self {
        let bytes: Vec<u8> = o.0.iter().flat_map(|t| t.to_le_bytes()).collect();
        STANDARD_NO_PAD.encode(bytes)
    }
}

/// Never fails: a history that does not parse opens as an empty one.
impl From<String> for Opened {
    fn from(s: String) -> Self {
        let bytes = STANDARD_NO_PAD.decode(s).unwrap_or_default();
        let tags = bytes.chunks_exact(8);
        Opened(
            tags.map(|t| u64::from_le_bytes(t.try_into().expect("eight bytes")))
                .collect(),
        )
    }
}

impl History {
    /// The message in the envelope `id` was opened.
    pub fn note_opened(&mut self, id: &str) {
        let tag = tag(id);
        if self.opened.0.contains(&tag) {
            return;
        }
        self.opened.0.push_back(tag);
        while self.opened.0.len() > KEPT {
            self.opened.0.pop_front();
        }
    }

    /// Was the message in the envelope `id` opened here before?
    pub fn has_opened(&self, id: &str) -> bool {
        let shown = |thread: &[StoredMessage]| thread.iter().any(|m| m.msg_id == id);
        self.opened.0.contains(&tag(id))
            || self.waits(id)
            || self.conversations.values().any(|c| shown(&c.messages))
            || self.groups.values().any(|g| shown(&g.messages))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_repeat_is_known_also_after_a_restart_and_the_oldest_are_forgotten() {
        let mut h = History::new();
        assert!(!h.has_opened("first"));
        h.note_opened("first");
        h.note_opened("first");
        assert_eq!(h.opened.0.len(), 1);
        let h2 = History::open(&[7; 32], &h.seal(&[7; 32]));
        assert!(h2.has_opened("first") && !h2.has_opened("second"));
        for k in 0..KEPT {
            h.note_opened(&format!("filler-{k}"));
        }
        assert!(!h.has_opened("first"), "kept past its bound");
        assert_eq!(h.opened.0.len(), KEPT);
    }

    /// A message shown is one that was opened, however long ago.
    #[test]
    fn what_a_thread_shows_was_opened() {
        let mut h = History::new();
        h.record("bob", Direction::Incoming, "long-ago", "hi", 5);
        assert!(h.has_opened("long-ago") && !h.has_opened("other"));
    }

    /// Another device's history says nothing of what this one can open; and what cannot be read
    /// is no reason for the history not to open.
    #[test]
    fn it_stays_on_this_device_and_never_keeps_a_history_from_opening() {
        let mut h = History::new();
        h.note_opened("x");
        let theirs = History::import_plaintext(&h.export_plaintext()).unwrap();
        assert!(!theirs.has_opened("x"));
        let odd: History =
            serde_json::from_str(r#"{"conversations":{},"opened":"not base64!"}"#).unwrap();
        assert!(!odd.has_opened("x"));
        assert!(!serde_json::to_string(&odd).unwrap().contains("opened"));
    }
}
