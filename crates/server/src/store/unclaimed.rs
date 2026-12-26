//! Mailboxes the directory has no record for.
//!
//! A mailbox is **claimed** when the directory has a record of its hash: an account, a linked
//! device, a device's call mailbox. It is its owner's, who alone can read it.
//!
//! What is posted to another hash (a device that was removed from its account a moment ago, an
//! account that is gone, one this relay does not know yet) is taken like anything else: the answer
//! says nothing about who has an account. It is kept for a while, those written to last the
//! longest. One that gets a record meanwhile is its owner's, with everything in it.

use std::collections::HashMap;

use super::{MessageStore, RowId, MAX_MAILBOX_BYTES};

/// Mailboxes without a record that are kept.
pub const MAX_UNCLAIMED: usize = 10_000;

/// Whether the directory has a record of a hash.
pub(super) type Claimed<'a> = &'a dyn Fn(&str) -> bool;

/// The mailboxes that had no record when something was last posted to them.
#[derive(Default)]
pub(super) struct Unclaimed {
    /// With the place in the order of arrival of what came last.
    last: HashMap<String, u64>,
    /// What came to them since they were last counted, and was in them then: they hold no more.
    bytes: usize,
}

impl Unclaimed {
    /// `mailbox` is gone.
    pub(super) fn forget(&mut self, mailbox: &str) {
        self.last.remove(mailbox);
    }
}

impl MessageStore {
    /// The bytes that mailboxes without a record may hold together.
    fn unclaimed_bytes(&self) -> usize {
        (self.total.most() / 8).max(2 * MAX_MAILBOX_BYTES)
    }

    /// An envelope that costs `bytes` came to `mailbox`, `seq` in the order of arrival. Mailbox
    /// and row of everything that went for it.
    pub(super) fn arrived_in(
        &mut self,
        mailbox: &str,
        seq: u64,
        bytes: usize,
        claimed: Claimed,
    ) -> Vec<(String, RowId)> {
        if claimed(mailbox) {
            return Vec::new();
        }
        self.unclaimed.last.insert(mailbox.to_owned(), seq);
        self.unclaimed.bytes += bytes;
        let most = self.unclaimed_bytes();
        if self.unclaimed.last.len() <= MAX_UNCLAIMED && self.unclaimed.bytes <= most {
            return Vec::new();
        }
        // Which of them still are, and what is in them: a look over all, so an eighth more than
        // needed goes, and it is not made again for each one that comes.
        let mut there: Vec<(u64, String, usize)> = Vec::new();
        for (mailbox, seq) in self.unclaimed.last.drain() {
            let held = self.mailboxes.get(&mailbox).filter(|m| !m.is_empty());
            if let Some(held) = held.filter(|_| !claimed(&mailbox)) {
                there.push((seq, mailbox, held.iter().map(|m| m.bytes).sum()));
            }
        }
        there.sort_unstable();
        let mut count = there.len();
        let mut bytes: usize = there.iter().map(|(_, _, bytes)| bytes).sum();
        let over = count > MAX_UNCLAIMED || bytes > most;
        let mut gone = Vec::new();
        for (last, mailbox, holds) in there {
            let enough = count <= MAX_UNCLAIMED - MAX_UNCLAIMED / 8 && bytes <= most - most / 8;
            if !over || enough || last == seq {
                self.unclaimed.last.insert(mailbox, last);
                continue;
            }
            count -= 1;
            bytes -= holds;
            self.total.less(holds);
            for m in self.mailboxes.remove(&mailbox).unwrap_or_default() {
                gone.push((mailbox.clone(), m.row()));
            }
        }
        self.unclaimed.bytes = bytes;
        gone
    }
}

#[cfg(test)]
mod tests {
    use protocol_types::{Envelope, IdentityHash, PayloadKind};

    use super::*;
    use crate::store::{envelope_bytes, LEAST_QUEUE_BYTES};

    fn env(to: &str, len: usize) -> Envelope {
        Envelope {
            to: IdentityHash::from_identifier(to),
            ciphertext: "x".repeat(len),
            kind: PayloadKind::Message,
            msg_id: format!("to {to}"),
            expires_at: None,
            wake: Default::default(),
            raw_identifier: None,
        }
    }

    fn sum(store: &MessageStore) -> usize {
        let held = store.mailboxes.values().flatten();
        held.map(|m| envelope_bytes(&m.env)).sum()
    }

    fn holds(store: &MessageStore, name: &str) -> bool {
        store.depth(&IdentityHash::from_identifier(name)) > 0
    }

    /// Whoever has a record has a mailbox, and nothing goes from it for those without. Of these the
    /// ones last written to are kept.
    #[test]
    fn a_mailbox_with_a_record_is_its_owners() {
        let people: Vec<String> = (0..200).map(|i| format!("person{i}")).collect();
        let hash = |name: &str| IdentityHash::from_identifier(name).as_str().to_owned();
        let directory: std::collections::HashSet<String> = people.iter().map(|p| hash(p)).collect();
        let claimed = |hash: &str| directory.contains(hash);
        let mut store = MessageStore::new();
        for person in &people[..100] {
            store.enqueue_for(env(person, 100), 1, &claimed).unwrap();
        }
        let count = 3 * MAX_UNCLAIMED;
        let mut gone: Vec<usize> = Vec::new();
        for i in 0..count {
            let env = env(&format!("nobody{i}"), 100);
            let stored = store.enqueue_for(env, 1, &claimed).unwrap();
            assert!(stored.stored && stored.evicted.is_empty() && stored.shed.is_empty());
            gone.extend(stored.unclaimed.into_iter().map(|(mailbox, row)| {
                let name = row.strip_prefix("to ").unwrap().to_owned();
                assert_eq!(mailbox, hash(&name));
                name.strip_prefix("nobody")
                    .unwrap()
                    .parse::<usize>()
                    .unwrap()
            }));
            assert!(store.unclaimed.last.len() <= MAX_UNCLAIMED);
        }
        // The oldest, in their order; each is gone, and all the others are there.
        let oldest: Vec<usize> = (0..gone.len()).collect();
        assert_eq!(gone, oldest);
        assert!(count - gone.len() > MAX_UNCLAIMED / 2);
        for i in 0..count {
            assert_eq!(holds(&store, &format!("nobody{i}")), i >= gone.len());
        }
        assert_eq!(store.total.bytes(), sum(&store));
        for person in &people[100..] {
            let stored = store.enqueue_for(env(person, 100), 1, &claimed).unwrap();
            assert!(stored.stored && stored.unclaimed.is_empty());
        }
        assert!(people.iter().all(|person| holds(&store, person)));
    }

    /// The newest always has its place, and one that got a record meanwhile keeps what it has.
    #[test]
    fn mailboxes_without_a_record_have_their_share_of_the_room() {
        let mut store = MessageStore::holding_at_most(16 * LEAST_QUEUE_BYTES);
        let most = store.unclaimed_bytes();
        assert_eq!(most, 2 * LEAST_QUEUE_BYTES);
        store
            .enqueue_for(env("late", 60_000), 1, &|_| false)
            .unwrap();
        let late = IdentityHash::from_identifier("late");
        let claimed = |hash: &str| hash == late.as_str();
        let mut went = 0;
        for i in 0..2000 {
            let name = format!("nobody{i}");
            let stored = store.enqueue_for(env(&name, 60_000), 1, &claimed).unwrap();
            assert!(stored.shed.is_empty() && holds(&store, &name));
            went += stored.unclaimed.len();
            assert!(store.total.bytes() <= most + 100_000);
            if i % 100 == 0 {
                assert_eq!(store.total.bytes(), sum(&store));
            }
        }
        assert!(went > 1000 && holds(&store, "late"));
        assert!(!store.pressed());

        // One mailbox alone, full: what came last stays.
        let mut store = MessageStore::holding_at_most(0);
        for i in 0..600 {
            let mut env = env("nobody", 60_000);
            env.msg_id = format!("{i}");
            store.enqueue_for(env, 1, &|_| false).unwrap();
        }
        let nobody = IdentityHash::from_identifier("nobody");
        assert_eq!(store.fetch(&nobody, 1).last().unwrap().msg_id, "599");
        assert_eq!(store.total.bytes(), sum(&store));
    }
}
