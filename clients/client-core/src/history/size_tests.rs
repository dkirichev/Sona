//! What a message costs in the stored history. All of it is written each time anything changes,
//! several times for each message of a busy chat: a byte per message here is megabytes there.

use super::sticker_tests::MessageV0173;
use super::*;

/// A thread of `n` short texts, half of them ours, all read.
fn thread(n: u64) -> History {
    let mut h = History::new();
    let bob = "Yx0J0dTqv5b8mV4m1xq0Yc2wQKpGm7m8sXb1N0a3bk8";
    h.pin_contact("bob", bob, true);
    for i in 0..n {
        let id = format!("{i:08x}-1111-4222-8333-444455556666");
        let body = format!("a text of some length, number {i}");
        if i % 2 == 0 {
            h.record(bob, Direction::Outgoing, &id, &body, 1_766_500_000 + i);
            h.mark_receipt_from(bob, bob, std::slice::from_ref(&id), true);
        } else {
            h.apply_at(
                &InboundEvent::Message {
                    sender_identity_key: bob.into(),
                    sender_username: "bob".into(),
                    msg_id: id.clone(),
                    body,
                    sent_at: 1_766_500_000 + i,
                    reply: None,
                    expire_secs: None,
                    forwarded: false,
                    sticker: None,
                },
                1_766_500_000 + i,
            );
            h.mark_seen_receipted(bob, &[id]);
        }
    }
    h
}

#[test]
fn a_plain_message_is_written_without_what_it_does_not_have() {
    let h = thread(2);
    let json = serde_json::to_value(&h).unwrap();
    let messages = json["conversations"]
        .as_object()
        .unwrap()
        .values()
        .next()
        .unwrap()["messages"]
        .clone();
    let keys = |i: usize| {
        let mut keys: Vec<String> = messages[i].as_object().unwrap().keys().cloned().collect();
        keys.sort();
        keys
    };
    let always = ["body", "direction", "msg_id", "received_at", "sent_at"];
    let with = |more: &[&'static str]| {
        let mut all: Vec<&str> = always.into_iter().chain(more.iter().copied()).collect();
        all.sort_unstable();
        all
    };
    assert_eq!(keys(0), with(&["status"]));
    assert_eq!(keys(1), with(&["from_device", "seen_receipted"]));
}

/// Nothing is lost by it: here, or in an earlier version (which writes it all down again).
#[test]
fn what_is_left_out_is_read_as_not_there() {
    let mut h = thread(4);
    let bob = h.pinned_contact_key("bob").unwrap().to_string();
    // One that has everything a text can have.
    let last = &mut h.conversations.get_mut(&bob).unwrap().messages[3];
    last.delete_at = Some(9);
    last.edited = true;
    last.pinned = true;
    last.forwarded = true;
    last.reply = Some(crate::ReplyRef {
        msg_id: "q".into(),
        preview: "quoted".into(),
    });
    last.reactions.push(Reaction {
        emoji: "👍".into(),
        reactor: String::new(),
    });
    let again = History::open(&[1; 32], &h.seal_with(&[1; 32], b"vault"));
    assert_eq!(again.messages(&bob), h.messages(&bob));

    let written = serde_json::to_string(h.messages(&bob)).unwrap();
    let old: Vec<MessageV0173> = serde_json::from_str(&written).unwrap();
    let back = serde_json::to_string(&old).unwrap();
    assert!(back.len() > 3 * written.len() / 2, "that is what it saves");
    let back: Vec<StoredMessage> = serde_json::from_str(&back).unwrap();
    assert_eq!(back, h.messages(&bob));
}

/// The size of the file, by the length of the history. (It is written whole.)
#[test]
fn what_a_history_weighs() {
    let mut h = thread(2);
    let bob = h.pinned_contact_key("bob").unwrap().to_string();
    let two = h.messages(&bob).to_vec();
    for n in [200, 5_000, 50_000] {
        // (Recorded one by one they are each looked for among all before.)
        let messages = (0..n).map(|i| StoredMessage {
            msg_id: format!("{i:08x}-1111-4222-8333-444455556666"),
            ..two[i as usize % 2].clone()
        });
        h.conversations.get_mut(&bob).unwrap().messages = messages.collect();
        let blob = h.seal_with(&[1; 32], b"vault");
        let each = blob.len() as u64 / n;
        println!("{n} messages: {} bytes, {each} each", blob.len());
        assert!(each < 230, "{each} bytes a message");
    }
}

/// The other file: every session with every device, whole each time too.
#[test]
fn what_a_vault_weighs() {
    let account = || {
        crypto_core::create_account("Correct-Horse-Battery-9")
            .unwrap()
            .0
    };
    let (mut us, mut them) = (account(), account());
    let alone = us.reseal().unwrap().len();
    let theirs = them.ratchet_ref().identity_key();
    for n in 1..=5 {
        let bundle = them.ratchet().create_bundle();
        us.ratchet().establish_outbound(&bundle).unwrap();
        for _ in 0..3 {
            us.ratchet().encrypt(&theirs, "hello").unwrap();
        }
        let size = us.reseal().unwrap().len();
        println!("{n} sessions: {size} bytes ({alone} without)");
    }
}
