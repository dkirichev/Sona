//! What a held message is called: on the disk, and among others under the same id.
//!
//! An id is its sender's to choose, and one message can be posted under one id in two
//! forms: sealed again after a failure, it is another ciphertext, and only one of the two may
//! open at its recipient. So a repeat is **the same id with the same ciphertext**. Another
//! ciphertext under an id that is held, or was taken lately, is a message of its own: held
//! beside the first and handed over behind it, by the same bounds as any other. The
//! recipient knows a message it has opened by its id and shows it once.
//!
//! An acknowledgement names the id alone. Copies are handed over in the order they came and
//! acknowledged one by one, so each acknowledgement takes the oldest.

use std::ops::Deref;

use sha2::{Digest, Sha256};

/// Tells the copies under one id apart.
pub type CopyTag = [u8; 16];

/// The tag of an envelope with this ciphertext.
pub(crate) fn copy_tag(ciphertext: &str) -> CopyTag {
    let digest = Sha256::digest(ciphertext.as_bytes());
    let mut tag = CopyTag::default();
    tag.copy_from_slice(&digest[..16]);
    tag
}

/// A message's row in its mailbox. Reads as its id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowId {
    pub msg_id: String,
    /// `None`: nothing else was held under its id when it came; its row is named by mailbox and
    /// id alone, as every row was before copies were kept. `Some`: another was, and this one's
    /// row has its tag in the name.
    pub copy: Option<CopyTag>,
}

impl Deref for RowId {
    type Target = str;

    fn deref(&self) -> &str {
        &self.msg_id
    }
}

impl PartialEq<String> for RowId {
    fn eq(&self, id: &String) -> bool {
        self.msg_id == *id
    }
}

impl PartialEq<str> for RowId {
    fn eq(&self, id: &str) -> bool {
        self.msg_id == id
    }
}

impl PartialEq<&str> for RowId {
    fn eq(&self, id: &&str) -> bool {
        self.msg_id == *id
    }
}

#[cfg(test)]
mod tests {
    use protocol_types::{Envelope, IdentityHash, PayloadKind};

    use super::*;
    use crate::store::{MessageStore, MAX_MAILBOX_DEPTH, TAKEN_KEEP_SECS};

    fn sealed(id: &str, ciphertext: &str) -> Envelope {
        Envelope {
            to: IdentityHash::from_identifier("bob"),
            ciphertext: ciphertext.into(),
            kind: PayloadKind::Message,
            msg_id: id.into(),
            expires_at: None,
            wake: Default::default(),
            raw_identifier: None,
        }
    }

    fn held(store: &mut MessageStore, now: u64) -> Vec<String> {
        let bob = IdentityHash::from_identifier("bob");
        let all = store.fetch(&bob, now).into_iter();
        all.map(|env| env.ciphertext).collect()
    }

    /// Two ciphertexts under one id are two messages, a repeat of either is one: while they are
    /// held, and after they were taken. Each acknowledgement takes one, the oldest first.
    #[test]
    fn a_repeat_is_the_same_id_with_the_same_ciphertext() {
        let mut store = MessageStore::new();
        let bob = IdentityHash::from_identifier("bob");
        let post = |store: &mut MessageStore, ciphertext: &str, now: u64| {
            store.enqueue(sealed("m", ciphertext), now).unwrap().stored
        };
        assert!(post(&mut store, "first", 1000));
        assert!(post(&mut store, "again", 1000));
        assert!(!post(&mut store, "first", 1001));
        assert!(!post(&mut store, "again", 1001));
        assert_eq!(held(&mut store, 1001), ["first", "again"]);

        assert!(store.ack(&bob, "m", 1002));
        assert_eq!(held(&mut store, 1002), ["again"]);
        assert!(!post(&mut store, "first", 1003), "taken");
        assert!(!post(&mut store, "again", 1003), "held");
        assert!(store.ack(&bob, "m", 1004));
        assert!(!store.ack(&bob, "m", 1004));
        for taken in ["first", "again"] {
            assert!(!post(&mut store, taken, 1005));
        }
        assert!(post(&mut store, "a third time", 1005));
        assert_eq!(held(&mut store, 1005), ["a third time"]);
        store.prune(1004 + TAKEN_KEEP_SECS);
        assert!(post(&mut store, "first", 1004 + TAKEN_KEEP_SECS));
    }

    /// Only the first of an id has the plain name on the disk, and one that is named otherwise
    /// keeps its name when the first is gone, over a restart too.
    #[test]
    fn a_row_keeps_its_name() {
        let mut store = MessageStore::new();
        let bob = IdentityHash::from_identifier("bob");
        assert_eq!(store.enqueue(sealed("m", "one"), 1).unwrap().copy, None);
        let two = store.enqueue(sealed("m", "two"), 1).unwrap().copy;
        assert_eq!(two, Some(copy_tag("two")));
        assert_eq!(store.held(&sealed("m", "two")).unwrap().1, two);
        assert_eq!(store.take(&bob, "m", 1).unwrap().copy, None);

        let mut restarted = MessageStore::new();
        let gone = restarted.reload(sealed("m", "two"), two, 2, &|_| true);
        assert!(gone.is_empty());
        for store in [&mut store, &mut restarted] {
            assert_eq!(store.take(&bob, "m", 2).unwrap().copy, two);
        }
        // Nothing is held under it now: the plain name is free.
        assert_eq!(store.enqueue(sealed("m", "three"), 3).unwrap().copy, None);

        // A row that is on the disk twice over is held once, and the other one is to go.
        let mut twice = MessageStore::new();
        assert!(twice
            .reload(sealed("m", "x"), None, 1, &|_| true)
            .is_empty());
        let gone = twice.reload(sealed("m", "x"), Some(copy_tag("x")), 1, &|_| true);
        let row = RowId {
            msg_id: "m".into(),
            copy: Some(copy_tag("x")),
        };
        assert_eq!(gone, [(bob.as_str().to_owned(), row)]);
        assert_eq!(twice.depth(&bob), 1);
    }

    /// An acknowledgement is for what was handed over: not for a copy still on its way to the
    /// disk, if there is another.
    #[test]
    fn an_acknowledgement_takes_a_copy_that_was_handed_over() {
        let mut store = MessageStore::new();
        let bob = IdentityHash::from_identifier("bob");
        let one = store.enqueue(sealed("m", "one"), 1).unwrap();
        let two = store.enqueue(sealed("m", "two"), 1).unwrap();
        two.durable.unwrap().settle(true);
        assert!(store.ack(&bob, "m", 1));
        assert_eq!(held(&mut store, 1), ["one"]);
        one.durable.unwrap().settle(true);
        assert!(store.ack(&bob, "m", 1));
        assert_eq!(store.depth(&bob), 0);
    }

    /// Copies are bounded as everything in a mailbox is: by its depth, and the oldest goes.
    #[test]
    fn copies_have_no_more_room_than_other_messages() {
        let mut store = MessageStore::new();
        store.enqueue(sealed("other", "older"), 1).unwrap();
        for i in 0..MAX_MAILBOX_DEPTH {
            let stored = store.enqueue(sealed("m", &format!("{i}")), 1).unwrap();
            assert_eq!(
                stored.evicted.len(),
                usize::from(i + 1 == MAX_MAILBOX_DEPTH)
            );
        }
        let stored = store.enqueue(sealed("m", "one more"), 1).unwrap();
        assert_eq!(stored.evicted[0].copy, None, "the first of its id");
        let stored = store.enqueue(sealed("m", "and one"), 1).unwrap();
        assert_eq!(stored.evicted[0].copy, Some(copy_tag("1")));
        assert_eq!(held(&mut store, 1).len(), MAX_MAILBOX_DEPTH);
    }
}
