//! A history and the vault it was written with.
//!
//! The two are one state in two files: the vault has the ratchets, the history what they opened
//! and what they sealed. They are written beside the old ones and then renamed, the vault first
//! (a ratchet ahead of the history wastes a key, one behind it would use a key twice) — so a
//! process that dies between the two renames leaves a vault that has opened messages next to a
//! history without them, and the relay's second copy of those can never be opened. But the new
//! history is there: complete, beside the old one, under its other name. Each history names the
//! vault it was written with, so that the one that belongs to the vault can be told.

use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use base64::{engine::general_purpose::STANDARD_NO_PAD, Engine as _};
use sha2::{Digest, Sha256};

use super::*;

/// What a sealed vault is known by (each sealing of one is different).
pub fn vault_mark(vault: &[u8]) -> String {
    STANDARD_NO_PAD.encode(&Sha256::digest(vault)[..16])
}

#[derive(Serialize)]
struct WrittenWith<'a> {
    #[serde(flatten)]
    history: &'a History,
    written_with: &'a str,
}

impl History {
    /// [`seal`](Self::seal), to be written together with the sealed `vault`.
    pub fn seal_with(&self, data_key: &[u8; 32], vault: &[u8]) -> Vec<u8> {
        self.seal_beside(data_key, &vault_mark(vault))
    }

    /// [`seal_with`](Self::seal_with) for a vault that is on the disk already, by its
    /// [`vault_mark`].
    pub fn seal_beside(&self, data_key: &[u8; 32], vault: &str) -> Vec<u8> {
        let whole = WrittenWith {
            history: self,
            written_with: vault,
        };
        // It is about as long as the last time.
        static SIZE: AtomicUsize = AtomicUsize::new(0);
        let size = SIZE.load(Relaxed);
        let blob = crypto_core::localbox::seal_written(data_key, size + size / 32, |out| {
            serde_json::to_writer(out, &whole).expect("History serializes")
        });
        SIZE.store(blob.len(), Relaxed);
        blob
    }

    /// Open the history that belongs to `vault`, of the two there may be on the disk: under its
    /// own name, or `beside` it, where a write that was cut short left it. True if it was the
    /// latter: that one is to be put in its place before anything else is written.
    ///
    /// One under its own name that names no vault (written by an earlier version), or another
    /// one (the vault alone was written since, as a new password does), is as good as ever:
    /// only a history that names this very vault goes before it.
    pub fn open_with(
        data_key: &[u8; 32],
        vault: &[u8],
        own: Option<&[u8]>,
        beside: impl FnOnce() -> Option<Vec<u8>>,
    ) -> (Self, bool) {
        let mark = vault_mark(vault);
        let belongs = |h: &Self| h.written_with.as_deref() == Some(mark.as_str());
        let own = own.and_then(|blob| Self::read(data_key, blob));
        if !own.as_ref().is_some_and(belongs) {
            let beside = beside().and_then(|blob| Self::read(data_key, &blob));
            if let Some(newer) = beside.filter(belongs) {
                return (newer, true);
            }
        }
        (own.unwrap_or_default(), false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: [u8; 32] = [9; 32];

    fn with(id: &str) -> History {
        let mut h = History::new();
        h.record("bob", Direction::Incoming, id, "hi", 5);
        h
    }

    fn opened(vault: &[u8], own: Option<&[u8]>, beside: Option<Vec<u8>>) -> (bool, bool) {
        let (h, moved) = History::open_with(&KEY, vault, own, || beside);
        (h.message("bob", "new").is_some(), moved)
    }

    #[test]
    fn the_history_that_belongs_to_the_vault_is_opened() {
        let old = with("old").seal_with(&KEY, b"vault 1");
        let new = with("new").seal_with(&KEY, b"vault 2");
        // Between the renames, and on either side of them.
        assert_eq!(
            opened(b"vault 2", Some(&old), Some(new.clone())),
            (true, true)
        );
        assert_eq!(
            opened(b"vault 1", Some(&old), Some(new.clone())),
            (false, false)
        );
        assert_eq!(opened(b"vault 2", Some(&new), None), (true, false));
        // Cut off while it was written, or of no vault there is.
        assert_eq!(
            opened(b"vault 2", Some(&old), Some(new[..40].to_vec())),
            (false, false)
        );
        assert_eq!(
            opened(b"vault 3", Some(&old), Some(new.clone())),
            (false, false)
        );
        // The very first write: nothing there yet under its own name.
        assert_eq!(opened(b"vault 2", None, Some(new.clone())), (true, true));
        // Without a name for its vault, from an earlier version.
        let plain = with("new").seal(&KEY);
        assert_eq!(opened(b"vault 1", Some(&plain), None), (true, false));
        assert_eq!(opened(b"vault 1", Some(&plain), Some(old)), (false, true));
        assert_eq!(
            opened(b"vault 2", Some(&old_plain()), Some(plain)),
            (false, false)
        );
    }

    fn old_plain() -> Vec<u8> {
        with("old").seal(&KEY)
    }

    /// The name is for the file only: it is the same history, and does not come along when it is
    /// written again some other way.
    #[test]
    fn a_history_sealed_with_a_vault_is_the_same_history() {
        let h = with("a");
        let blob = h.seal_with(&KEY, b"vault");
        let again = History::open(&KEY, &blob);
        assert_eq!(
            serde_json::to_value(&again).unwrap(),
            serde_json::to_value(&h).unwrap()
        );
        assert!(again.written_with.is_some());
        assert!(!serde_json::to_string(&again)
            .unwrap()
            .contains("written_with"));
    }
}
