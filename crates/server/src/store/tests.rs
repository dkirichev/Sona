//! The store's rules, one by one.

use super::*;
use protocol_types::{PayloadKind, WakeClass};

fn env_for(to: &str, msg_id: &str, expires_at: Option<u64>) -> Envelope {
    Envelope {
        to: IdentityHash::from_identifier(to),
        ciphertext: "Y2lwaGVy".into(),
        kind: PayloadKind::Message,
        msg_id: msg_id.into(),
        expires_at,
        wake: Default::default(),
        raw_identifier: None,
    }
}

fn call_env(to: &str, msg_id: &str, expires_at: Option<u64>, wake: WakeClass) -> Envelope {
    Envelope {
        wake,
        ..env_for(to, msg_id, expires_at)
    }
}

#[test]
fn enqueue_and_fetch_round_trip() {
    let mut store = MessageStore::new();
    let bob = IdentityHash::from_identifier("bob");
    store.enqueue(env_for("bob", "m1", None), 1000).unwrap();
    let msgs = store.fetch(&bob, 1000);
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].msg_id, "m1");
}

#[test]
fn zk_violation_is_rejected() {
    let mut store = MessageStore::new();
    let mut bad = env_for("bob", "m1", None);
    bad.raw_identifier = Some("bob-real-uuid".into());
    assert_eq!(store.enqueue(bad, 1000), Err(RelayError::ZkViolation));
}

#[test]
fn duplicate_msg_id_is_idempotent() {
    let mut store = MessageStore::new();
    // First store is "newly stored"; a re-post of the same id is idempotent success
    // (Ok(false) = already held), NOT an error — an at-least-once retry of a message
    // the recipient already received must not surface to the sender as "Not sent".
    assert!(
        store
            .enqueue(env_for("bob", "m1", None), 1000)
            .unwrap()
            .stored
    );
    assert!(
        !store
            .enqueue(env_for("bob", "m1", None), 1000)
            .unwrap()
            .stored
    );
    // And it did not double-store.
    assert_eq!(
        store
            .fetch(&IdentityHash::from_identifier("bob"), 1000)
            .len(),
        1
    );
}

/// SP-03: a full mailbox must EVICT, never refuse. The count backstop and the byte
/// budget both shed oldest-first, and the newcomer always lands — the whole point is
/// that no amount of junk can make a mailbox reject a legitimate sender.
#[test]
fn an_over_full_mailbox_evicts_its_oldest_instead_of_refusing() {
    let mut store = MessageStore::new();
    let bob = IdentityHash::from_identifier("bob");
    for i in 0..MAX_MAILBOX_DEPTH {
        store
            .enqueue(env_for("bob", &format!("m{i}"), None), 1000)
            .unwrap();
    }
    let out = store
        .enqueue(env_for("bob", "legit", None), 1000)
        .expect("must not refuse");
    assert!(out.stored);
    assert_eq!(out.evicted, vec!["m0".to_string()], "oldest arrival goes");
    assert_eq!(store.depth(&bob), MAX_MAILBOX_DEPTH);
    let held = store.fetch(&bob, 1000);
    assert!(held.iter().any(|m| m.msg_id == "legit"));
    assert!(!held.iter().any(|m| m.msg_id == "m0"));
}

/// The byte budget is the real bound: a flood of large envelopes hits it long before
/// the count backstop, and still cannot block delivery.
#[test]
fn the_byte_budget_evicts_before_the_count_backstop() {
    let mut store = MessageStore::new();
    let bob = IdentityHash::from_identifier("bob");
    let big = |id: &str| Envelope {
        ciphertext: "A".repeat(512 * 1024),
        ..env_for("bob", id, None)
    };
    let junk = 32;
    let shed: usize = (0..junk)
        .map(|i| {
            store
                .enqueue(big(&format!("junk{i}")), 1000)
                .unwrap()
                .evicted
                .len()
        })
        .sum();
    assert!(
        shed > 0,
        "the byte budget must bind long before the count cap"
    );
    assert!(store.depth(&bob) < junk);
    assert!(
        store.depth(&bob) < MAX_MAILBOX_DEPTH,
        "count cap was never reached — bytes did the work"
    );
    // And a normal-sized message still lands, which is the whole point.
    assert!(
        store
            .enqueue(env_for("bob", "legit", None), 1000)
            .unwrap()
            .stored
    );
    assert!(store.fetch(&bob, 1000).iter().any(|m| m.msg_id == "legit"));
}

/// Over the byte budget the large ones go, oldest first, and what is not large stays,
/// however old it is: hundreds of pictures do not push out one text.
#[test]
fn large_envelopes_go_before_older_small_ones() {
    let mut store = MessageStore::new();
    let bob = IdentityHash::from_identifier("bob");
    let sized = |id: String, len: usize| Envelope {
        ciphertext: "A".repeat(len),
        ..env_for("bob", &id, None)
    };
    let mut evicted = Vec::new();
    for i in 0..400 {
        for env in [
            sized(format!("text{i}"), LARGE_ENVELOPE / 8),
            sized(format!("picture{i}"), 40 * 1024),
        ] {
            evicted.extend(store.enqueue(env, 1000).unwrap().evicted);
        }
    }
    let gone: Vec<String> = (0..evicted.len()).map(|i| format!("picture{i}")).collect();
    assert_eq!(evicted, gone, "pictures only, oldest first");
    assert!(gone.len() > 200);
    let held = store.fetch(&bob, 1000);
    assert_eq!(held.len(), 800 - gone.len());
    let bytes: usize = held.iter().map(envelope_bytes).sum();
    assert!(bytes <= MAX_MAILBOX_BYTES);

    // With nothing large left to give, the oldest goes as ever.
    let mut store = MessageStore::new();
    let len = LARGE_ENVELOPE - 1;
    let mut evicted = Vec::new();
    while evicted.is_empty() {
        let id = format!("t{}", store.depth(&bob));
        evicted = store.enqueue(sized(id, len), 1000).unwrap().evicted;
    }
    assert_eq!(evicted, ["t0"]);
}

/// Eviction must never cost a mailbox a message on an at-least-once retry: the
/// duplicate check runs first, so a retry is idempotent success and evicts nothing.
#[test]
fn an_idempotent_retry_into_a_full_mailbox_evicts_nothing() {
    let mut store = MessageStore::new();
    let bob = IdentityHash::from_identifier("bob");
    for i in 0..MAX_MAILBOX_DEPTH {
        store
            .enqueue(env_for("bob", &format!("m{i}"), None), 1000)
            .unwrap();
    }
    let out = store.enqueue(env_for("bob", "m7", None), 1000).unwrap();
    assert!(!out.stored);
    assert!(out.evicted.is_empty());
    assert_eq!(store.depth(&bob), MAX_MAILBOX_DEPTH);
}

/// A single envelope larger than a whole mailbox budget is an honest client error,
/// not a flood — this is the only path left that refuses.
#[test]
fn one_oversized_envelope_is_still_refused() {
    let mut store = MessageStore::new();
    let huge = Envelope {
        ciphertext: "A".repeat(MAX_MAILBOX_BYTES + 1),
        ..env_for("bob", "huge", None)
    };
    assert_eq!(store.enqueue(huge, 1000), Err(RelayError::MailboxFull));
}

#[test]
fn expired_messages_are_pruned_on_fetch() {
    let mut store = MessageStore::new();
    let bob = IdentityHash::from_identifier("bob");
    store
        .enqueue(env_for("bob", "live", Some(2000)), 1000)
        .unwrap();
    store
        .enqueue(env_for("bob", "alsolive", None), 1000)
        .unwrap();
    let msgs = store.fetch(&bob, 2500);
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].msg_id, "alsolive");
}

#[test]
fn none_expiry_is_clamped_to_the_ttl_ceiling() {
    // A client that sets expires_at:None must not create an immortal message (M-3):
    // it lands with the default ceiling and prunes once past it.
    let mut store = MessageStore::new();
    let bob = IdentityHash::from_identifier("bob");
    store.enqueue(env_for("bob", "m1", None), 1000).unwrap();
    let stored = store.fetch(&bob, 1000);
    assert_eq!(stored[0].expires_at, Some(1000 + MAX_MESSAGE_TTL_SECS));
    // Past the ceiling it is gone.
    assert!(store
        .fetch(&bob, 1000 + MAX_MESSAGE_TTL_SECS + 1)
        .is_empty());
}

#[test]
fn oversized_expiry_is_pulled_back_to_the_ceiling() {
    let mut store = MessageStore::new();
    let bob = IdentityHash::from_identifier("bob");
    // Requested far past the ceiling → clamped.
    store
        .enqueue(env_for("bob", "m1", Some(u64::MAX)), 1000)
        .unwrap();
    assert_eq!(
        store.fetch(&bob, 1000)[0].expires_at,
        Some(1000 + MAX_MESSAGE_TTL_SECS)
    );
}

/// Call signaling sets a call-scale expiry (~65 s). The relay must keep it exactly:
/// clamping is a ceiling, never an extension, or a stale ring/terminal could be
/// served to a device that reconnects minutes later.
#[test]
fn a_call_scale_expiry_is_kept_exactly_and_never_extended() {
    let mut store = MessageStore::new();
    let bob = IdentityHash::from_identifier("bob");
    let deadline = 1000 + 65;
    store
        .enqueue(
            call_env("bob", "offer", Some(deadline), WakeClass::Call),
            1000,
        )
        .unwrap();
    assert_eq!(store.fetch(&bob, 1000)[0].expires_at, Some(deadline));
    // One second past its own deadline the offer is gone, long before the generic
    // 30-day ceiling — a late reconnect can never be rung by it.
    assert!(store.fetch(&bob, deadline + 1).is_empty());
    assert_eq!(store.depth(&bob), 0);
}

/// A duplicate control (an at-least-once outbox retry) is idempotent success, and
/// must not push the original's deadline out.
#[test]
fn a_duplicate_control_neither_double_stores_nor_extends_the_deadline() {
    let mut store = MessageStore::new();
    let bob = IdentityHash::from_identifier("bob");
    store
        .enqueue(
            call_env("bob", "terminal", Some(1065), WakeClass::CallControl),
            1000,
        )
        .unwrap();
    // Same msg_id, a much later expiry: accepted (the sender's ACK may have been
    // lost) but nothing changes.
    assert_eq!(
        store.enqueue(
            call_env("bob", "terminal", Some(9999), WakeClass::CallControl),
            1010,
        ),
        Ok(Stored::default())
    );
    assert_eq!(store.depth(&bob), 1);
    assert_eq!(store.fetch(&bob, 1010)[0].expires_at, Some(1065));
}

/// A control that arrives after its own deadline is accepted (the sender must not
/// show a failure for a call that is over anyway) and stored nowhere.
#[test]
fn an_already_expired_control_is_accepted_but_never_stored() {
    let mut store = MessageStore::new();
    let bob = IdentityHash::from_identifier("bob");
    assert_eq!(
        store.enqueue(
            call_env("bob", "late", Some(999), WakeClass::CallControl),
            1000,
        ),
        Ok(Stored::default())
    );
    assert_eq!(store.depth(&bob), 0);
}

#[test]
fn prune_drops_expired_and_empty_mailboxes() {
    let mut store = MessageStore::new();
    let bob = IdentityHash::from_identifier("bob");
    store
        .enqueue(env_for("bob", "gone", Some(2000)), 1000)
        .unwrap();
    store.prune(2500);
    assert_eq!(store.depth(&bob), 0);
    assert!(store.mailboxes.is_empty()); // empty mailbox reaped, not just emptied
}

#[test]
fn ack_removes_delivered_message() {
    let mut store = MessageStore::new();
    let bob = IdentityHash::from_identifier("bob");
    store.enqueue(env_for("bob", "m1", None), 1000).unwrap();
    store.ack(&bob, "m1", 1000);
    assert_eq!(store.depth(&bob), 0);
}

/// A copy of a message posted again after the recipient took the first (a sender's
/// attempt on a connection that died, transmitted when the network came back) is the
/// duplicate it is: success, nothing stored — not a second delivery that cannot open.
#[test]
fn a_late_copy_of_a_taken_message_is_not_delivered_again() {
    let mut store = MessageStore::new();
    let bob = IdentityHash::from_identifier("bob");
    store
        .enqueue(env_for("bob", "m1", Some(5000)), 1000)
        .unwrap();
    store.ack(&bob, "m1", 1010);
    let again = store
        .enqueue(env_for("bob", "m1", Some(5000)), 1020)
        .unwrap();
    assert!(!again.stored);
    assert!(store.fetch(&bob, 1020).is_empty());
    // Another mailbox's copy of the same logical message is its own.
    assert!(
        store
            .enqueue(env_for("carol", "m1", Some(5000)), 1020)
            .unwrap()
            .stored
    );
    // Forgotten after the keep (or the message's own expiry, whichever is first); an
    // ack of something never held names nothing.
    store.ack(&bob, "never-held", 1030);
    store.prune(1010 + TAKEN_KEEP_SECS);
    assert!(store.taken.is_empty());
    assert!(
        store
            .enqueue(env_for("bob", "m1", Some(9000)), 4700)
            .unwrap()
            .stored
    );
}

/// An ack says whether it took a held message: only then is there a row to delete.
#[test]
fn an_ack_says_whether_it_took_a_held_message() {
    let mut store = MessageStore::new();
    let bob = IdentityHash::from_identifier("bob");
    store.enqueue(env_for("bob", "m1", None), 1000).unwrap();
    assert!(!store.ack(&bob, "never-held", 1000));
    assert!(!store.ack(&IdentityHash::from_identifier("carol"), "m1", 1000));
    assert!(store.ack(&bob, "m1", 1000));
    assert!(!store.ack(&bob, "m1", 1000), "taken already");
}

/// A held message whose write failed is dropped only once no write of it is in flight
/// and none was committed — and only that copy, not a later one under the same id. The
/// first write to commit is the one that hands it over; the backlog hands over only
/// what is committed.
#[test]
fn a_message_whose_write_failed_is_held_no_longer() {
    let mut store = MessageStore::new();
    let bob = IdentityHash::from_identifier("bob");
    let first = store.enqueue(env_for("bob", "m1", None), 1000).unwrap();
    let durable = first.durable.unwrap();
    assert!(!store.backlog(&bob, 1000)[0].1.is_stored());
    // A retry writes the held copy again while the first write is in flight.
    durable.rewrite();
    assert!(!durable.settle(false), "the first write failed");
    assert!(
        !store.drop_lost(&bob, "m1", &durable),
        "a write of it is still in flight"
    );
    assert!(durable.settle(true), "the retry's commit hands it over");
    assert!(!store.drop_lost(&bob, "m1", &durable), "it is on disk");
    assert!(store.backlog(&bob, 1000)[0].1.is_stored());
    durable.rewrite();
    assert!(!durable.settle(true), "handed over once");

    // Nothing else in flight, nothing committed: dropped, and the next copy is new.
    let lost = store.enqueue(env_for("bob", "m2", None), 1000).unwrap();
    let lost = lost.durable.unwrap();
    assert!(!lost.settle(false));
    assert!(store.drop_lost(&bob, "m2", &lost));
    assert_eq!(store.depth(&bob), 1);
    let again = store.enqueue(env_for("bob", "m2", None), 1000).unwrap();
    assert!(again.stored);
    assert!(
        !store.drop_lost(&bob, "m2", &lost),
        "a stale failure does not drop a later copy"
    );
    assert_eq!(store.depth(&bob), 2);
    // One nobody dropped goes with the reaper's prune.
    let orphan = store.enqueue(env_for("bob", "m3", None), 1000).unwrap();
    orphan.durable.unwrap().settle(false);
    store.prune(1000);
    assert_eq!(store.depth(&bob), 2);
}

#[test]
fn the_memory_of_taken_ids_is_bounded() {
    let mut store = MessageStore::new();
    let bob = IdentityHash::from_identifier("bob");
    for i in 0..(TAKEN_KEEP_PER_MAILBOX + 10) {
        let id = format!("m{i}");
        store.enqueue(env_for("bob", &id, None), 1000).unwrap();
        store.ack(&bob, &id, 1000);
    }
    assert_eq!(store.taken[bob.as_str()].len(), TAKEN_KEEP_PER_MAILBOX);
    assert_eq!(store.taken_total, TAKEN_KEEP_PER_MAILBOX);
    // The oldest are the ones forgotten.
    assert!(
        store
            .enqueue(env_for("bob", "m0", None), 1000)
            .unwrap()
            .stored
    );
    assert!(
        !store
            .enqueue(env_for("bob", "m20", None), 1000)
            .unwrap()
            .stored
    );
    // An id longer than any client's is not kept.
    let long = "x".repeat(TAKEN_ID_MAX + 1);
    store.enqueue(env_for("bob", &long, None), 1000).unwrap();
    store.ack(&bob, &long, 1000);
    assert_eq!(store.taken_total, TAKEN_KEEP_PER_MAILBOX);
    store.purge(bob.as_str());
    assert_eq!(store.taken_total, 0);
}
