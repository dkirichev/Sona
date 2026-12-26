//! What all mailboxes hold together.
//!
//! Messages are held in memory, and there is a ceiling on them all ([`DEFAULT_MAX_QUEUE_BYTES`],
//! `MAX_QUEUE_BYTES`). Over it the store does what a full mailbox does: takes what is new, and
//! sheds the oldest — large envelopes first, anything else only once there are none.
//!
//! Half-way there the relay is **pressed** ([`MessageStore::pressed`]): it takes no more large
//! envelopes from an address than it always did (`crate::room`).

use std::collections::{HashMap, HashSet};

use protocol_types::Envelope;

use super::{MessageStore, RowId, LARGE_ENVELOPE, MAX_MAILBOX_BYTES};

/// The ceiling unless the operator, or the size of the machine, says another.
pub const DEFAULT_MAX_QUEUE_BYTES: usize = 512 * 1024 * 1024;
/// No ceiling is lower than this: two full mailboxes.
pub const LEAST_QUEUE_BYTES: usize = 2 * MAX_MAILBOX_BYTES;

/// What one envelope costs against every budget there is: at least the bytes of the frame it is
/// handed over in, so that a full mailbox is no more than [`MAX_MAILBOX_BYTES`] to a socket
/// whatever is in it (`http::ws::MAX_UNREAD_BYTES` relies on that). The relay takes any text for
/// a ciphertext, and JSON writes some characters longer than they are; the fixed part covers the
/// other fields and what an entry costs in memory. Kept with the held message, not worked out
/// again.
pub(crate) fn envelope_bytes(env: &Envelope) -> usize {
    in_json(&env.ciphertext) + in_json(&env.msg_id) + 256
}

/// The most bytes `text` takes inside a JSON string.
fn in_json(text: &str) -> usize {
    let more = |b: u8| match b {
        b'"' | b'\\' => 1,
        0..0x20 => 5,
        _ => 0,
    };
    text.len() + text.bytes().map(more).sum::<usize>()
}

#[derive(Debug)]
pub(super) struct Total {
    bytes: usize,
    max: usize,
    next: u64,
}

impl Default for Total {
    fn default() -> Self {
        Self {
            bytes: 0,
            max: DEFAULT_MAX_QUEUE_BYTES,
            next: 0,
        }
    }
}

impl Total {
    /// An envelope that costs `bytes` is held from now on. Its place in the order of arrival.
    pub(super) fn arrived(&mut self, bytes: usize) -> u64 {
        self.bytes += bytes;
        self.next += 1;
        self.next
    }

    /// What is held.
    #[cfg(test)]
    pub(super) fn bytes(&self) -> usize {
        self.bytes
    }

    /// What may be held.
    pub(super) fn most(&self) -> usize {
        self.max
    }

    /// `bytes` are held no longer.
    pub(super) fn less(&mut self, bytes: usize) {
        self.bytes = self.bytes.saturating_sub(bytes);
    }
}

impl MessageStore {
    /// A store that holds at most `bytes` over all mailboxes (`envelope_bytes`).
    pub fn holding_at_most(bytes: usize) -> Self {
        let mut store = Self::default();
        store.total.max = bytes.max(LEAST_QUEUE_BYTES);
        store
    }

    /// Does it hold more than half of what it may?
    pub fn pressed(&self) -> bool {
        self.total.bytes > self.total.max / 2
    }

    /// The sum afresh, from what is held.
    pub(super) fn count_again(&mut self) {
        let held = self.mailboxes.values().flatten();
        self.total.bytes = held.map(|m| m.bytes).sum();
    }

    /// Over the ceiling: shed the oldest, large ones first, but not `newest`, which has just
    /// come. An eighth of the ceiling more than it takes, so that a flood pays for the look
    /// over everything once in a while and not with each message. Mailbox and row of each.
    pub(super) fn shed(&mut self, newest: u64) -> Vec<(String, RowId)> {
        if self.total.bytes <= self.total.max {
            return Vec::new();
        }
        let mut held: Vec<(bool, u64, &str, usize)> = Vec::new();
        for (mailbox, messages) in &self.mailboxes {
            let messages = messages.iter().filter(|m| m.seq != newest);
            held.extend(messages.map(|m| {
                let small = m.env.ciphertext.len() < LARGE_ENVELOPE;
                (small, m.seq, mailbox.as_str(), m.bytes)
            }));
        }
        held.sort_unstable();
        let enough = self.total.max - self.total.max / 8;
        let mut left = self.total.bytes;
        let mut going: HashMap<String, HashSet<u64>> = HashMap::new();
        for (_, seq, mailbox, bytes) in held {
            if left <= enough {
                break;
            }
            left -= bytes;
            going.entry(mailbox.to_string()).or_default().insert(seq);
        }
        self.total.bytes = left;
        let mut shed = Vec::new();
        for (mailbox, seqs) in going {
            let Some(messages) = self.mailboxes.get_mut(&mailbox) else {
                continue;
            };
            messages.retain(|m| {
                let goes = seqs.contains(&m.seq);
                if goes {
                    shed.push((mailbox.clone(), m.row()));
                }
                !goes
            });
            if messages.is_empty() {
                self.mailboxes.remove(&mailbox);
            }
        }
        shed
    }
}

#[cfg(test)]
mod tests {
    use protocol_types::{IdentityHash, PayloadKind};

    use super::*;

    fn sized(to: &str, id: &str, len: usize) -> Envelope {
        Envelope {
            to: IdentityHash::from_identifier(to),
            ciphertext: "x".repeat(len),
            kind: PayloadKind::Message,
            msg_id: id.into(),
            expires_at: None,
            wake: Default::default(),
            raw_identifier: None,
        }
    }

    /// What the messages held cost together. The cost of each is noted when it comes and never
    /// changes: that of the last one is checked here, so asked after each one, that of them all.
    fn sum(store: &MessageStore) -> usize {
        let held = || store.mailboxes.values().flatten();
        if let Some(last) = held().max_by_key(|m| m.seq) {
            assert_eq!(last.bytes, envelope_bytes(&last.env));
        }
        held().map(|m| m.bytes).sum()
    }

    /// Large envelopes to ever new mailboxes: the store stays under its ceiling, takes every one,
    /// and what goes is the oldest of them — not the texts that were there before.
    #[test]
    fn a_flood_over_many_mailboxes_stays_under_the_ceiling_and_spares_the_texts() {
        let mut store = MessageStore::holding_at_most(LEAST_QUEUE_BYTES);
        for i in 0..500 {
            let text = sized(&format!("person{i}"), "text", 700);
            store.enqueue(text, 1000).unwrap();
        }
        let mut shed = Vec::new();
        for i in 0..2000 {
            let id = format!("flood{i}");
            let stored = store.enqueue(sized(&id, &id, 60_000), 1000).unwrap();
            assert!(stored.stored && stored.evicted.is_empty());
            shed.extend(stored.shed);
            assert_eq!(store.total.bytes, sum(&store));
            assert!(store.total.bytes <= LEAST_QUEUE_BYTES);
        }
        assert!(store.pressed());
        // The oldest, in their order, and each said with its mailbox.
        let mut gone: Vec<usize> = shed
            .iter()
            .map(|(mailbox, id)| {
                assert_eq!(*mailbox, IdentityHash::from_identifier(id).as_str());
                id.strip_prefix("flood").unwrap().parse().unwrap()
            })
            .collect();
        gone.sort_unstable();
        assert_eq!(gone, (0..gone.len()).collect::<Vec<_>>());
        assert!(gone.len() < 2000);
        for i in 0..500 {
            let person = IdentityHash::from_identifier(&format!("person{i}"));
            assert_eq!(store.depth(&person), 1);
        }
        // Not once per message: a flood does not have everything looked over each time.
        let last = store.enqueue(sized("p", "p", 60_000), 1000).unwrap();
        let next = store.enqueue(sized("q", "q", 60_000), 1000).unwrap();
        assert!(last.shed.is_empty() || next.shed.is_empty());
    }

    /// Nothing large to shed: the oldest of the small ones, and never what has just come.
    #[test]
    fn small_ones_go_only_when_there_are_no_large_ones_and_the_newcomer_stays() {
        let mut store = MessageStore::holding_at_most(LEAST_QUEUE_BYTES);
        let mut shed = Vec::new();
        for i in 0.. {
            let id = format!("s{i}");
            let stored = store.enqueue(sized(&id, &id, 16_000), 1000).unwrap();
            if !stored.shed.is_empty() {
                shed = stored.shed;
                break;
            }
        }
        assert!(shed.iter().any(|(_, id)| id == "s0"));
        while store.total.bytes + 20_000 < LEAST_QUEUE_BYTES {
            let id = format!("t{}", store.total.next);
            store.enqueue(sized(&id, &id, 16_000), 1000).unwrap();
        }
        // The only large one is the one that brings it over.
        let stored = store.enqueue(sized("big", "big", 60_000), 1000).unwrap();
        assert!(!stored.shed.is_empty());
        assert!(stored.shed.iter().all(|(_, id)| id != "big"));
        assert_eq!(store.depth(&IdentityHash::from_identifier("big")), 1);
    }

    /// The sum follows everything that takes a message away.
    #[test]
    fn the_sum_is_what_is_held_whatever_happened() {
        let mut store = MessageStore::holding_at_most(0);
        let bob = IdentityHash::from_identifier("bob");
        for i in 0..300 {
            let mut env = sized("bob", &format!("b{i}"), 40_000);
            env.expires_at = (i % 3 == 0).then_some(1500);
            store.enqueue(env, 1000).unwrap(); // sheds from the mailbox itself
            assert_eq!(store.total.bytes, sum(&store));
        }
        store.ack(&bob, "b299", 1000);
        assert_eq!(store.total.bytes, sum(&store));
        let lost = store.enqueue(sized("bob", "lost", 100), 1000).unwrap();
        let lost = lost.durable.unwrap();
        lost.settle(false);
        assert!(store.drop_lost(&bob, "lost", &lost));
        assert_eq!(store.total.bytes, sum(&store));
        store.fetch(&bob, 2000); // expired ones go
        assert_eq!(store.total.bytes, sum(&store));
        store.enqueue(sized("carol", "c", 100), 2000).unwrap();
        store.purge(bob.as_str());
        assert_eq!(store.total.bytes, sum(&store));
        assert!(store.total.bytes > 0);
        store.prune(u64::MAX);
        assert_eq!((store.total.bytes, sum(&store)), (0, 0));
        assert!(!store.pressed());
    }

    /// Read back from the disk by a relay that may hold less than before: never more than that is
    /// held on the way, and what goes is what would have gone had it all just come.
    #[test]
    fn loading_keeps_the_same_bounds_as_arriving() {
        let mut arriving = MessageStore::holding_at_most(LEAST_QUEUE_BYTES);
        let mut loading = MessageStore::holding_at_most(LEAST_QUEUE_BYTES);
        let (mut shed, mut gone) = (Vec::new(), Vec::new());
        for i in 0..1500 {
            let len = if i % 3 == 0 { 700 } else { 50_000 };
            let env = sized(&format!("box{}", i % 40), &format!("{i}"), len);
            let mut stored = arriving.enqueue(env.clone(), 1000).unwrap();
            shed.extend(stored.gone(env.to.as_str()));
            gone.extend(loading.reload(env, None, 1000, &|_| true));
            assert!(loading.total.bytes <= LEAST_QUEUE_BYTES);
            assert_eq!(loading.total.bytes, sum(&loading));
        }
        assert!(gone.len() > 500);
        let sorted = |mut rows: Vec<(String, RowId)>| {
            rows.sort_by(|a, b| (&a.0, &a.1.msg_id).cmp(&(&b.0, &b.1.msg_id)));
            rows
        };
        assert_eq!(sorted(gone), sorted(shed));
        assert_eq!(loading.waiting(), arriving.waiting());
    }

    /// What an envelope costs is never less than its frame, whatever its sender put into it.
    #[test]
    fn an_envelope_costs_at_least_its_frame() {
        let texts = [
            "Y2lwaGVy",
            "{\"message_type\":1}",
            "\u{1}\n\\\"",
            "é🖼\u{7f}",
        ];
        for text in texts {
            let mut env = sized("bob", &text.repeat(8), 0);
            env.ciphertext = text.repeat(2000);
            env.expires_at = Some(u64::MAX);
            env.kind = PayloadKind::ContactRequest;
            env.wake = protocol_types::WakeClass::CallControl;
            let frame = serde_json::json!({ "type": "message", "envelope": env }).to_string();
            assert!(frame.len() <= envelope_bytes(&env), "{text:?}");
        }
    }
}
